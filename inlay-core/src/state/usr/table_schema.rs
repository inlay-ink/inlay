// Copyright (C) 2026 Insight Software Innovations LLC
// SPDX-License-Identifier: AGPL-3.0-only

//! Physical storage for a user-defined table.
//!
//! Mirrors `ubiquisync_tables::physical_schema::PhysicalTableSchema`, with two
//! differences. A usr table is always surrogate — there is no user-declared
//! schema and no VIEW, so column types are discovered from the first non-NULL
//! value written rather than declared up front. And it carries no
//! `__upsert_ts`/`__deleted_ts`: deletes are entity-scoped and live in
//! `{prefix}__entities`.

use std::collections::BTreeMap;

use ubiquisync_core::uuid::Uuid;
use ubiquisync_sql::{
    db::{Db, DbColumnDescription, DbTableDescriptor, DbType},
    dialect::SqlDialect,
    util::quote_ident,
};
use ubiquisync_tables::error::TablesError;

use super::col::{Col, ColType, ParsedCol, uuid_b64};

#[derive(Debug, Clone)]
pub struct TableSchema {
    id: Uuid,
    quoted_name: String,
    /// Each known value column mapped to its `(quoted value column, quoted lww
    /// column)` SQL names, built once so upserts never re-encode a UUID.
    cols: BTreeMap<Col, (String, String)>,
}

impl TableSchema {
    /// Reconcile the physical table for `id` against `db`: reconstruct its schema
    /// if it already exists, otherwise create it.
    pub async fn create_or_find(prefix: &str, id: &Uuid, db: &dyn Db) -> Result<Self, TablesError> {
        // `describe_table` takes the raw name; everything after this point splices
        // the quoted form into SQL.
        let name = table_name(prefix, id);

        if let Some(descriptor) = db.describe_table(&name).await? {
            Self::from_db_descriptor(id, descriptor)
        } else {
            let table = Self {
                id: *id,
                quoted_name: quote_ident(&name),
                cols: BTreeMap::new(),
            };
            table.create_table(db).await?;
            Ok(table)
        }
    }

    /// Add `col`'s value column and its LWW companion if they aren't present yet.
    pub async fn ensure_column(&mut self, db: &dyn Db, col: Col) -> Result<(), TablesError> {
        if self.cols.contains_key(&col) {
            return Ok(());
        }

        let dialect = db.dialect();
        let (quoted_value, quoted_lww) = col.quoted_names();
        let mut batch = db.new_batch();

        // Both ALTERs go in one batch: `from_db_descriptor` rejects a value
        // column whose LWW partner is missing, so a torn write would poison the
        // table for every later open.
        let value_sql = add_column_sql(
            &self.quoted_name,
            &quoted_value,
            col.col_type().db_type().sql_type(dialect),
            false,
        );
        batch.add_statement(&value_sql, &[]);

        let lww_sql = add_column_sql(
            &self.quoted_name,
            &quoted_lww,
            DbType::Integer.sql_type(dialect),
            true,
        );
        batch.add_statement(&lww_sql, &[]);

        batch.commit().await?;
        self.cols.insert(col, (quoted_value, quoted_lww));
        Ok(())
    }

    /// The usr table's ID.
    pub fn id(&self) -> &Uuid {
        &self.id
    }

    /// The table's `quote_ident`-ed SQL name, ready to splice into a statement.
    pub fn quoted_name(&self) -> &str {
        &self.quoted_name
    }

    /// The value columns this table currently tracks, each mapped to its
    /// `(quoted value column, quoted lww column)` SQL names.
    pub fn cols(&self) -> &BTreeMap<Col, (String, String)> {
        &self.cols
    }

    async fn create_table(&self, db: &dyn Db) -> Result<(), TablesError> {
        let sql = create_table_sql(&self.quoted_name, db.dialect());
        db.exec(&sql, &[]).await?;
        Ok(())
    }

    /// Rebuild the schema of a table that already exists, validating that its
    /// shape is one this code can safely write to.
    fn from_db_descriptor(id: &Uuid, db_table: DbTableDescriptor) -> Result<Self, TablesError> {
        let [pk] = db_table.pk_cols.as_slice() else {
            return schema_mismatch(
                id,
                format!(
                    "expected exactly 1 primary key column, got {}",
                    db_table.pk_cols.len()
                ),
            );
        };
        if pk.name != PK_COL_NAME {
            return schema_mismatch(
                id,
                format!("expected primary key column {PK_COL_NAME}, got {}", pk.name),
            );
        }
        if !ColType::Uuid.accepts(pk.db_type) {
            return schema_mismatch(
                id,
                format!(
                    "primary key {PK_COL_NAME} has db type {:?}, which can't hold a UUID",
                    pk.db_type
                ),
            );
        }
        if pk.nullable {
            return schema_mismatch(
                id,
                format!("primary key {PK_COL_NAME} shouldn't be nullable"),
            );
        }

        // Columns that aren't a recognized value or LWW column are left in place
        // and ignored: a newer peer may have added columns this build doesn't
        // model yet, and an old build must reconcile such a table without
        // destroying them. An LWW column with no value partner falls in the same
        // bucket — only a *known* value column missing its LWW partner is a hard
        // error.
        let mut values: Vec<(Col, &DbColumnDescription)> = Vec::new();
        let mut lww_cols: BTreeMap<Col, &DbColumnDescription> = BTreeMap::new();
        for desc in &db_table.cols {
            match ParsedCol::parse(&desc.name) {
                Some(ParsedCol::Value(col)) => values.push((col, desc)),
                Some(ParsedCol::Lww(col)) => {
                    lww_cols.insert(col, desc);
                }
                None => {}
            }
        }

        let mut cols = BTreeMap::new();
        for (col, value) in values {
            let Some(lww) = lww_cols.get(&col) else {
                return schema_mismatch(id, format!("missing lww column for {}", value.name));
            };

            if !col.col_type().accepts(value.db_type) {
                return schema_mismatch(
                    id,
                    format!(
                        "column {} db type {:?} doesn't match column type {:?}",
                        value.name,
                        value.db_type,
                        col.col_type(),
                    ),
                );
            }
            if !value.nullable {
                return schema_mismatch(id, format!("column {} is not nullable", value.name));
            }
            if lww.db_type != DbType::Integer {
                return schema_mismatch(
                    id,
                    format!(
                        "lww column {} db type {:?} doesn't match {:?}",
                        lww.name,
                        lww.db_type,
                        DbType::Integer,
                    ),
                );
            }
            if lww.nullable {
                return schema_mismatch(
                    id,
                    format!("lww column {} should not be nullable", lww.name),
                );
            }

            cols.insert(col, col.quoted_names());
        }

        Ok(Self {
            id: *id,
            quoted_name: quote_ident(&db_table.name),
            cols,
        })
    }
}

fn schema_mismatch<T>(id: &Uuid, detail: String) -> Result<T, TablesError> {
    Err(TablesError::SchemaError(format!(
        "usr table {}: {detail}",
        uuid_b64(id)
    )))
}

/// The unquoted table name, `{prefix}__u{b64}`.
pub(super) fn table_name(prefix: &str, id: &Uuid) -> String {
    format!("{prefix}{TABLE_INFIX}{}", uuid_b64(id))
}

/// The `CREATE TABLE` DDL for a fresh usr row table: a single UUID primary key;
/// value columns arrive later via `ensure_column`. Standalone so a unit test can
/// pin the exact SQL against a readable literal.
fn create_table_sql(quoted_name: &str, dialect: SqlDialect) -> String {
    let mut sql = String::from("CREATE TABLE ");
    sql.push_str(quoted_name);
    sql.push_str(" (\"");
    sql.push_str(PK_COL_NAME);
    sql.push_str("\" ");
    sql.push_str(DbType::Uuid.sql_type(dialect));
    sql.push_str(" NOT NULL PRIMARY KEY)");
    sql.push_str(dialect.without_rowid());
    sql.push(';');
    sql
}

fn add_column_sql(quoted_table: &str, quoted_col: &str, sql_type: &str, lww: bool) -> String {
    let mut sql = String::from("ALTER TABLE ");
    sql.push_str(quoted_table);
    sql.push_str(" ADD COLUMN ");
    sql.push_str(quoted_col);
    sql.push(' ');
    sql.push_str(sql_type);
    // The LWW timestamp is a `0 = never written` sentinel, never NULL, so its
    // merge comparison needs no COALESCE — existing rows get 0 for the new column.
    // The value column stays nullable: it holds real data, including NULL.
    if lww {
        sql.push_str(" NOT NULL DEFAULT 0");
    }
    sql.push(';');
    sql
}

/// The sole primary-key column of every usr table.
pub(super) const PK_COL_NAME: &str = "id";
/// Separates the prefix from the base64url table UUID: `{prefix}__u{b64}`.
const TABLE_INFIX: &str = "__u";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_table_sql_is_a_single_uuid_primary_key() {
        assert_eq!(
            create_table_sql("\"u\"", SqlDialect::Sqlite),
            r#"CREATE TABLE "u" ("id" BLOB NOT NULL PRIMARY KEY) WITHOUT ROWID;"#
        );
    }

    #[test]
    fn add_column_sql_appends_the_type_to_the_name() {
        assert_eq!(
            add_column_sql("\"u\"", "\"tXY\"", "TEXT", false),
            r#"ALTER TABLE "u" ADD COLUMN "tXY" TEXT;"#
        );

        assert_eq!(
            add_column_sql("\"u\"", "\"tXY_lww\"", "INTEGER", true),
            r#"ALTER TABLE "u" ADD COLUMN "tXY_lww" INTEGER NOT NULL DEFAULT 0;"#
        );
    }

    #[test]
    fn table_name_is_prefixed_and_its_prefix_is_escaped_when_quoted() {
        let id = [5; 16];

        let plain = table_name("app", &id);
        assert!(plain.starts_with("app__u"));
        assert_eq!(
            plain.len(),
            "app".len() + TABLE_INFIX.len() + uuid_b64(&id).len()
        );

        // The prefix is caller-supplied and so must survive `quote_ident`.
        let hostile = table_name("a\"b", &id);
        assert_eq!(
            quote_ident(&hostile),
            format!("\"a\"\"b__u{}\"", &plain["app".len() + TABLE_INFIX.len()..])
        );
    }
}
