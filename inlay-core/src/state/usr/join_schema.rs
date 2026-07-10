// Copyright (C) 2026 Insight Software Innovations LLC
// SPDX-License-Identifier: AGPL-3.0-only

//! Physical storage for a user-defined join table.
//!
//! A join table is a directional many-to-many link between two rows —
//! `(left_id, right_id)` within a `join_table_id`. Unlike a usr row table it
//! carries no user columns and never evolves: its shape is fixed at four columns,
//! so there is no `ensure_column`. Reconciliation only checks that shape is intact.
//!
//! The whole link is a single last-writer-wins register: `__ts` holds the
//! timestamp of the last winning write and `__deleted` its polarity (0 = live). A
//! delete is just a write, guarded on write by `excluded.__ts > __ts`. Because the
//! link is payload-less there is nothing to preserve across a delete, so a single
//! register — rather than the separate upsert/delete timestamps a row table needs
//! — is enough, and `NOT NULL DEFAULT 0` keeps liveness a bare comparison.

use ubiquisync_core::uuid::Uuid;
use ubiquisync_sql::{
    db::{Db, DbColumnDescription, DbTableDescriptor, DbType},
    dialect::SqlDialect,
    util::quote_ident,
};
use ubiquisync_tables::error::TablesError;

use super::col::{ColType, uuid_b64};

#[derive(Debug, Clone)]
pub struct JoinSchema {
    id: Uuid,
    quoted_name: String,
}

impl JoinSchema {
    /// Reconcile the physical table for `id` against `db`: validate its shape if it
    /// already exists, otherwise create it.
    pub async fn create_or_find(prefix: &str, id: &Uuid, db: &dyn Db) -> Result<Self, TablesError> {
        // `describe_table` takes the raw name; everything after this point splices
        // the quoted form into SQL.
        let name = join_table_name(prefix, id);

        if let Some(descriptor) = db.describe_table(&name).await? {
            Self::from_db_descriptor(id, descriptor)
        } else {
            let table = Self {
                id: *id,
                quoted_name: quote_ident(&name),
            };
            table.create_table(db).await?;
            Ok(table)
        }
    }

    /// The join table's ID.
    pub fn id(&self) -> &Uuid {
        &self.id
    }

    /// The table's `quote_ident`-ed SQL name, ready to splice into a statement.
    pub fn quoted_name(&self) -> &str {
        &self.quoted_name
    }

    async fn create_table(&self, db: &dyn Db) -> Result<(), TablesError> {
        let sql = create_join_table_sql(&self.quoted_name, db.dialect());
        db.exec(&sql, &[]).await?;
        Ok(())
    }

    /// Validate that an existing table has the fixed join shape this code can
    /// safely write to. Columns beyond the four we model are left in place and
    /// ignored, matching row-table reconciliation: a newer peer may have added
    /// them, and an old build must reconcile without destroying them.
    fn from_db_descriptor(id: &Uuid, db_table: DbTableDescriptor) -> Result<Self, TablesError> {
        let [left, right] = db_table.pk_cols.as_slice() else {
            return schema_mismatch(
                id,
                format!(
                    "expected exactly 2 primary key columns, got {}",
                    db_table.pk_cols.len()
                ),
            );
        };
        validate_pk_col(id, left, LEFT_COL_NAME)?;
        validate_pk_col(id, right, RIGHT_COL_NAME)?;

        validate_ts_col(id, &db_table, TS_COL_NAME)?;
        validate_ts_col(id, &db_table, DELETED_COL_NAME)?;

        Ok(Self {
            id: *id,
            quoted_name: quote_ident(&db_table.name),
        })
    }
}

/// A primary-key column must be named as expected, hold a UUID, and be
/// non-nullable. The two are ordered — `left_id` then `right_id` — so `(A,B)` and
/// `(B,A)` stay distinct links.
fn validate_pk_col(
    id: &Uuid,
    col: &DbColumnDescription,
    expected_name: &str,
) -> Result<(), TablesError> {
    if col.name != expected_name {
        return schema_mismatch(
            id,
            format!(
                "expected primary key column {expected_name}, got {}",
                col.name
            ),
        );
    }
    if !ColType::Uuid.accepts(col.db_type) {
        return schema_mismatch(
            id,
            format!(
                "primary key {expected_name} has db type {:?}, which can't hold a UUID",
                col.db_type
            ),
        );
    }
    if col.nullable {
        return schema_mismatch(
            id,
            format!("primary key {expected_name} shouldn't be nullable"),
        );
    }
    Ok(())
}

/// A bookkeeping column (`__ts` / `__deleted`) must be present, a non-nullable
/// integer.
fn validate_ts_col(id: &Uuid, db_table: &DbTableDescriptor, name: &str) -> Result<(), TablesError> {
    let Some(col) = db_table.cols.iter().find(|c| c.name == name) else {
        return schema_mismatch(id, format!("missing {name} column"));
    };
    if col.db_type != DbType::Integer {
        return schema_mismatch(
            id,
            format!(
                "column {name} db type {:?} doesn't match {:?}",
                col.db_type,
                DbType::Integer,
            ),
        );
    }
    if col.nullable {
        return schema_mismatch(id, format!("column {name} is not nullable"));
    }
    Ok(())
}

fn schema_mismatch<T>(id: &Uuid, detail: String) -> Result<T, TablesError> {
    Err(TablesError::SchemaError(format!(
        "usr join table {}: {detail}",
        uuid_b64(id)
    )))
}

/// The `CREATE TABLE` DDL for a join table's fixed four-column shape. Kept a
/// standalone builder so a unit test can pin the exact SQL against a readable
/// literal — the `push_str` assembly is otherwise hard to eyeball.
fn create_join_table_sql(quoted_name: &str, dialect: SqlDialect) -> String {
    let uuid_type = DbType::Uuid.sql_type(dialect);
    let int_type = DbType::Integer.sql_type(dialect);

    let mut sql = String::from("CREATE TABLE ");
    sql.push_str(quoted_name);
    sql.push_str(" (\"");
    sql.push_str(LEFT_COL_NAME);
    sql.push_str("\" ");
    sql.push_str(uuid_type);
    sql.push_str(" NOT NULL, \"");
    sql.push_str(RIGHT_COL_NAME);
    sql.push_str("\" ");
    sql.push_str(uuid_type);
    sql.push_str(" NOT NULL, \"");
    sql.push_str(TS_COL_NAME);
    sql.push_str("\" ");
    sql.push_str(int_type);
    sql.push_str(" NOT NULL DEFAULT 0, \"");
    sql.push_str(DELETED_COL_NAME);
    sql.push_str("\" ");
    sql.push_str(int_type);
    sql.push_str(" NOT NULL DEFAULT 0, PRIMARY KEY (\"");
    sql.push_str(LEFT_COL_NAME);
    sql.push_str("\", \"");
    sql.push_str(RIGHT_COL_NAME);
    sql.push_str("\"))");
    sql.push_str(dialect.without_rowid());
    sql.push(';');
    sql
}

/// The unquoted join-table name, `{prefix}__j{b64}`.
pub(super) fn join_table_name(prefix: &str, id: &Uuid) -> String {
    format!("{prefix}{JOIN_TABLE_INFIX}{}", uuid_b64(id))
}

/// The left-hand row of a link; the first primary-key column.
pub(super) const LEFT_COL_NAME: &str = "left_id";
/// The right-hand row of a link; the second primary-key column.
pub(super) const RIGHT_COL_NAME: &str = "right_id";
/// The link's last-writer-wins timestamp.
pub(super) const TS_COL_NAME: &str = "__ts";
/// Whether the link's last winning write was a delete (0 = live).
pub(super) const DELETED_COL_NAME: &str = "__deleted";
/// Separates the prefix from the base64url table UUID: `{prefix}__j{b64}`.
const JOIN_TABLE_INFIX: &str = "__j";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_table_sql_is_the_fixed_join_shape() {
        assert_eq!(
            create_join_table_sql("\"j\"", SqlDialect::Sqlite),
            r#"CREATE TABLE "j" ("left_id" BLOB NOT NULL, "right_id" BLOB NOT NULL, "__ts" INTEGER NOT NULL DEFAULT 0, "__deleted" INTEGER NOT NULL DEFAULT 0, PRIMARY KEY ("left_id", "right_id")) WITHOUT ROWID;"#
        );
    }

    #[test]
    fn join_table_name_is_prefixed_and_its_prefix_is_escaped_when_quoted() {
        let id = [7; 16];

        let plain = join_table_name("app", &id);
        assert!(plain.starts_with("app__j"));
        assert_eq!(
            plain.len(),
            "app".len() + JOIN_TABLE_INFIX.len() + uuid_b64(&id).len()
        );

        // The prefix is caller-supplied and so must survive `quote_ident`.
        let hostile = join_table_name("a\"b", &id);
        assert_eq!(
            quote_ident(&hostile),
            format!(
                "\"a\"\"b__j{}\"",
                &plain["app".len() + JOIN_TABLE_INFIX.len()..]
            )
        );
    }
}
