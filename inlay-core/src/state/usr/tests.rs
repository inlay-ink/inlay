// Copyright (C) 2026 Insight Software Innovations LLC
// SPDX-License-Identifier: AGPL-3.0-only

//! Schema tests for usr tables, run against a real database.
//!
//! The suite takes a `&dyn Db`, so adding a backend to the matrix is one more
//! `#[test]` that opens its own database and calls [`run_usr_schema_suite`].
//! Every case uses a distinct table ID, so they all share one database without
//! colliding.
//!
//! Naming and parsing are pure functions with no backend to observe, so they're
//! unit-tested next to their definitions in `schema.rs` instead.

use ubiquisync_core::uuid::Uuid;
use ubiquisync_sql::{
    db::{Db, DbColumnDescription, DbTableDescriptor, DbType},
    dialect::SqlDialect,
    util::quote_ident,
};
use ubiquisync_sqlite::SqliteDb;
use ubiquisync_tables::error::TablesError;

use super::col::{Col, ColType, ParsedCol};
use super::join_schema::{
    DELETED_COL_NAME, JoinSchema, LEFT_COL_NAME, RIGHT_COL_NAME, TS_COL_NAME, join_table_name,
};
use super::table_schema::{PK_COL_NAME, TableSchema, table_name};

const PREFIX: &str = "app";

#[test]
fn usr_schema_suite_sqlite() {
    // SQLite's futures are synchronous, so any executor drives the suite to
    // completion; `pollster` is a minimal, wakeup-correct `block_on`.
    pollster::block_on(run_usr_schema_suite(&SqliteDb::open_in_memory().unwrap()));
}

/// Exercise [`TableSchema`] against a real backend: creation, introspection,
/// additive column evolution, and rejection of a table whose shape this code
/// can't safely write to.
async fn run_usr_schema_suite(db: &dyn Db) {
    creates_a_fresh_table(db).await;
    ensure_column_is_additive_and_idempotent(db).await;
    uuid_columns_use_the_backend_storage_class(db).await;
    rejects_a_value_column_without_its_lww_partner(db).await;
    ignores_columns_it_does_not_model(db).await;
}

/// A fresh table gets exactly one non-nullable UUID primary key and no value
/// columns.
async fn creates_a_fresh_table(db: &dyn Db) {
    let id = uuid(1);
    let schema = TableSchema::create_or_find(PREFIX, &id, db).await.unwrap();

    assert!(schema.cols().is_empty());
    assert_eq!(schema.quoted_name(), quote_ident(&table_name(PREFIX, &id)));

    let desc = describe(db, &id).await;
    assert_eq!(desc.pk_cols.len(), 1);
    assert_eq!(desc.pk_cols[0].name, PK_COL_NAME);
    assert_eq!(
        desc.pk_cols[0].db_type,
        stored_db_type(db.dialect(), ColType::Uuid)
    );
    assert!(!desc.pk_cols[0].nullable);
    assert!(desc.cols.is_empty());
}

/// `ensure_column` adds a value column and its LWW companion, is a no-op the
/// second time, and the pair survives a reopen through introspection.
async fn ensure_column_is_additive_and_idempotent(db: &dyn Db) {
    let id = uuid(2);
    let col = Col::new(ColType::Text, uuid(20));

    let mut schema = TableSchema::create_or_find(PREFIX, &id, db).await.unwrap();
    schema.ensure_column(db, col).await.unwrap();
    assert_eq!(schema.cols().len(), 1);

    // A second call must short-circuit. If it re-issued the ALTERs the backend
    // would reject them as duplicate columns, so this asserts more than the
    // cardinality below.
    schema.ensure_column(db, col).await.unwrap();
    assert_eq!(schema.cols().len(), 1);

    let desc = describe(db, &id).await;
    let value = find(&desc, ParsedCol::Value(col));
    assert_eq!(value.db_type, DbType::Text);
    assert!(value.nullable, "value columns are always nullable");

    let lww = find(&desc, ParsedCol::Lww(col));
    assert_eq!(lww.db_type, DbType::Integer);
    assert!(!lww.nullable, "lww columns are NOT NULL DEFAULT 0");

    // Reconstructing from the live table recovers the same column set.
    let reopened = TableSchema::create_or_find(PREFIX, &id, db).await.unwrap();
    assert_eq!(reopened.cols(), schema.cols());
}

/// A `Uuid` column lands in whatever storage class the backend uses for one —
/// `BLOB` on SQLite, native `UUID` on Postgres. This is precisely the asymmetry
/// `ColType::accepts` exists to absorb, so reconciliation must round-trip it.
async fn uuid_columns_use_the_backend_storage_class(db: &dyn Db) {
    let id = uuid(3);
    let col = Col::new(ColType::Uuid, uuid(30));

    let mut schema = TableSchema::create_or_find(PREFIX, &id, db).await.unwrap();
    schema.ensure_column(db, col).await.unwrap();

    let desc = describe(db, &id).await;
    let value = find(&desc, ParsedCol::Value(col));
    assert_eq!(value.db_type, stored_db_type(db.dialect(), ColType::Uuid));
    assert!(value.nullable);
    assert!(ColType::Uuid.accepts(value.db_type));

    let reopened = TableSchema::create_or_find(PREFIX, &id, db).await.unwrap();
    assert!(reopened.cols().contains_key(&col));
}

/// A recognized value column with no `_lww` partner means a torn schema write.
/// Writing to it would silently lose LWW merges, so opening it is a hard error.
async fn rejects_a_value_column_without_its_lww_partner(db: &dyn Db) {
    let id = uuid(4);
    let col = Col::new(ColType::Text, uuid(40));

    create_raw_table(db, &id, &[col_def(ParsedCol::Value(col), "TEXT")]).await;

    let err = TableSchema::create_or_find(PREFIX, &id, db)
        .await
        .expect_err("a value column without its lww partner must be rejected");
    match err {
        TablesError::SchemaError(msg) => assert!(
            msg.contains("missing lww column"),
            "unexpected message: {msg}"
        ),
        other => panic!("expected SchemaError, got {other:?}"),
    }
}

/// Columns this build doesn't model are left in place and ignored: a newer peer
/// may have added them, and an old build must reconcile without destroying them.
/// An LWW column with no value partner falls in the same bucket.
async fn ignores_columns_it_does_not_model(db: &dyn Db) {
    let id = uuid(5);
    let known = Col::new(ColType::Text, uuid(50));
    let orphan = Col::new(ColType::Uuid, uuid(51));

    create_raw_table(
        db,
        &id,
        &[
            col_def(ParsedCol::Value(known), "TEXT"),
            col_def(ParsedCol::Lww(known), "INTEGER"),
            // An LWW column whose value partner does not exist.
            col_def(ParsedCol::Lww(orphan), "INTEGER"),
            // Not a usr column name at all.
            r#""zzz" TEXT"#.to_string(),
        ],
    )
    .await;

    let schema = TableSchema::create_or_find(PREFIX, &id, db).await.unwrap();
    assert_eq!(schema.cols().len(), 1);
    assert!(schema.cols().contains_key(&known));

    // The unmodeled columns are still there — reconciliation didn't drop them.
    let desc = describe(db, &id).await;
    find(&desc, ParsedCol::Lww(orphan));
    assert!(desc.cols.iter().any(|c| c.name == "zzz"));
}

#[test]
fn usr_join_schema_suite_sqlite() {
    pollster::block_on(run_usr_join_schema_suite(
        &SqliteDb::open_in_memory().unwrap(),
    ));
}

/// Exercise [`JoinSchema`] against a real backend: creation of the fixed link
/// shape, reopening an existing table, and rejection of a malformed one.
async fn run_usr_join_schema_suite(db: &dyn Db) {
    creates_a_fresh_join_table(db).await;
    create_or_find_reopens_an_existing_join_table(db).await;
    rejects_a_join_table_missing_its_ts_column(db).await;
}

/// A fresh join table is the fixed four-column shape: an ordered composite PK of
/// two non-nullable UUID rows, plus the two non-nullable integer LWW columns.
async fn creates_a_fresh_join_table(db: &dyn Db) {
    let id = uuid(1);
    let schema = JoinSchema::create_or_find(PREFIX, &id, db).await.unwrap();
    assert_eq!(
        schema.quoted_name(),
        quote_ident(&join_table_name(PREFIX, &id))
    );

    let desc = describe_join(db, &id).await;

    // Composite primary key `(left_id, right_id)`, in order, so `(A,B)` and
    // `(B,A)` are distinct links.
    assert_eq!(desc.pk_cols.len(), 2);
    assert_eq!(desc.pk_cols[0].name, LEFT_COL_NAME);
    assert_eq!(desc.pk_cols[1].name, RIGHT_COL_NAME);
    for pk in &desc.pk_cols {
        assert_eq!(pk.db_type, stored_db_type(db.dialect(), ColType::Uuid));
        assert!(!pk.nullable);
    }

    for name in [TS_COL_NAME, DELETED_COL_NAME] {
        let col = desc
            .cols
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("column {name} not found"));
        assert_eq!(col.db_type, DbType::Integer);
        assert!(!col.nullable);
    }
}

/// A second `create_or_find` reconciles the live table instead of re-creating it,
/// and recovers the same handle.
async fn create_or_find_reopens_an_existing_join_table(db: &dyn Db) {
    let id = uuid(2);
    let created = JoinSchema::create_or_find(PREFIX, &id, db).await.unwrap();

    // If this re-issued the `CREATE TABLE` the backend would reject it as a
    // duplicate, so reaching the assertions proves it took the reconcile path.
    let reopened = JoinSchema::create_or_find(PREFIX, &id, db).await.unwrap();
    assert_eq!(reopened.id(), created.id());
    assert_eq!(reopened.quoted_name(), created.quoted_name());
}

/// A link table with no `__ts` can't order writes, so writing to it would silently
/// lose last-writer-wins merges. Opening it is a hard error.
async fn rejects_a_join_table_missing_its_ts_column(db: &dyn Db) {
    let id = uuid(3);
    create_raw_join_table(db, &id, false).await;

    let err = JoinSchema::create_or_find(PREFIX, &id, db)
        .await
        .expect_err("a join table missing __ts must be rejected");
    match err {
        TablesError::SchemaError(msg) => {
            assert!(msg.contains(TS_COL_NAME), "unexpected message: {msg}")
        }
        other => panic!("expected SchemaError, got {other:?}"),
    }
}

/// The concrete storage class `describe_table` reports for a column of type `ct`
/// on `dialect`. We need the concrete type (not [`ColType::accepts`]) to assert
/// an equality. The only dialect-dependent case is `Uuid`: Postgres stores it in
/// its native `UUID` type, while SQLite has none and falls back to a raw `Blob`.
fn stored_db_type(dialect: SqlDialect, ct: ColType) -> DbType {
    match (dialect, ct) {
        (_, ColType::Text) => DbType::Text,
        (SqlDialect::Sqlite, ColType::Uuid) => DbType::Blob,
        (SqlDialect::Postgres, ColType::Uuid) => DbType::Uuid,
    }
}

fn uuid(n: u8) -> Uuid {
    let mut id = [n; 16];
    id[0] = n.wrapping_mul(31).wrapping_add(7);
    id
}

async fn describe(db: &dyn Db, id: &Uuid) -> DbTableDescriptor {
    db.describe_table(&table_name(PREFIX, id))
        .await
        .unwrap()
        .expect("table should exist")
}

async fn describe_join(db: &dyn Db, id: &Uuid) -> DbTableDescriptor {
    db.describe_table(&join_table_name(PREFIX, id))
        .await
        .unwrap()
        .expect("join table should exist")
}

/// Build a join table by hand, optionally omitting `__ts`, so reconciliation can
/// be pointed at a shape it would never itself produce.
async fn create_raw_join_table(db: &dyn Db, id: &Uuid, with_ts: bool) {
    let dialect = db.dialect();
    let uuid_type = DbType::Uuid.sql_type(dialect);
    let int_type = DbType::Integer.sql_type(dialect);

    let mut sql = format!(
        "CREATE TABLE {} (\"{LEFT_COL_NAME}\" {uuid_type} NOT NULL, \"{RIGHT_COL_NAME}\" {uuid_type} NOT NULL",
        quote_ident(&join_table_name(PREFIX, id)),
    );
    if with_ts {
        sql.push_str(&format!(
            ", \"{TS_COL_NAME}\" {int_type} NOT NULL DEFAULT 0"
        ));
    }
    sql.push_str(&format!(
        ", \"{DELETED_COL_NAME}\" {int_type} NOT NULL DEFAULT 0"
    ));
    sql.push_str(&format!(
        ", PRIMARY KEY (\"{LEFT_COL_NAME}\", \"{RIGHT_COL_NAME}\"))"
    ));
    sql.push_str(dialect.without_rowid());
    db.exec(&sql, &[]).await.unwrap();
}

/// Locate a column by identity rather than by rebuilding its name: parse what the
/// backend reports and compare. Panics if it isn't there.
fn find<'a>(desc: &'a DbTableDescriptor, want: ParsedCol) -> &'a DbColumnDescription {
    desc.cols
        .iter()
        .find(|c| ParsedCol::parse(&c.name) == Some(want))
        .unwrap_or_else(|| panic!("column {want:?} not found"))
}

/// A `CREATE TABLE` column definition for [`create_raw_table`]. LWW columns carry
/// `NOT NULL DEFAULT 0`, matching the shape `ensure_column` produces.
fn col_def(col: ParsedCol, sql_type: &str) -> String {
    match col {
        ParsedCol::Value(col) => {
            let (value, _) = col.quoted_names();
            format!("{value} {sql_type}")
        }
        ParsedCol::Lww(col) => {
            let (_, lww) = col.quoted_names();
            format!("{lww} {sql_type} NOT NULL DEFAULT 0")
        }
    }
}

/// Build a usr table by hand, bypassing `TableSchema`, so reconciliation can be
/// pointed at a shape it would never itself produce.
async fn create_raw_table(db: &dyn Db, id: &Uuid, extra_cols: &[String]) {
    let dialect = db.dialect();
    let mut sql = format!(
        "CREATE TABLE {} (\"{PK_COL_NAME}\" {} NOT NULL PRIMARY KEY",
        quote_ident(&table_name(PREFIX, id)),
        DbType::Uuid.sql_type(dialect),
    );
    for col in extra_cols {
        sql.push_str(", ");
        sql.push_str(col);
    }
    sql.push(')');
    sql.push_str(dialect.without_rowid());
    db.exec(&sql, &[]).await.unwrap();
}
