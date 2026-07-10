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

use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use ubiquisync_core::uuid::Uuid;
use ubiquisync_sql::{
    db::{Db, DbColumnDescription, DbTableDescriptor, DbType},
    util::quote_ident,
};
use ubiquisync_tables::error::TablesError;

#[derive(Debug, Clone)]
pub struct TableSchema {
    id: Uuid,
    quoted_name: String,
    cols: BTreeSet<Col>,
}

/// A wrapper around a usr column identified uniquely by type and name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Col {
    col_type: ColType,
    id: Uuid,
}

/// The type of a usr column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ColType {
    Text,
    Uuid,
}

/// A recognized usr column name: either a value column or its LWW companion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ParsedCol {
    Value(Col),
    Lww(Col),
}

impl TableSchema {
    /// Reconcile the physical table for `id` against `db`: reconstruct its schema
    /// if it already exists, otherwise create it.
    pub async fn create_or_find(prefix: &str, id: &Uuid, db: &dyn Db) -> Result<Self, TablesError> {
        // `describe_table` takes the raw name; everything after this point splices
        // the quoted form into SQL.
        let mut table_name = String::new();
        push_table_name(&mut table_name, prefix, id);

        if let Some(descriptor) = db.describe_table(&table_name).await? {
            Self::from_db_descriptor(id, descriptor)
        } else {
            let table = Self {
                id: *id,
                quoted_name: quote_ident(&table_name),
                cols: BTreeSet::new(),
            };
            table.create_table(db).await?;
            Ok(table)
        }
    }

    /// Add `col`'s value column and its LWW companion if they aren't present yet.
    pub async fn ensure_column(&mut self, db: &dyn Db, col: Col) -> Result<(), TablesError> {
        if self.cols.contains(&col) {
            return Ok(());
        }

        let dialect = db.dialect();
        let mut sql = String::new();
        let mut batch = db.new_batch();

        // Both ALTERs go in one batch: `from_db_descriptor` rejects a value
        // column whose LWW partner is missing, so a torn write would poison the
        // table for every later open.
        push_add_column(
            &mut sql,
            &self.quoted_name,
            col,
            false,
            col.col_type.db_type().sql_type(dialect),
        );
        batch.add_statement(&sql, &[]);

        sql.clear();
        push_add_column(
            &mut sql,
            &self.quoted_name,
            col,
            true,
            DbType::Integer.sql_type(dialect),
        );
        batch.add_statement(&sql, &[]);

        batch.commit().await?;
        self.cols.insert(col);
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

    /// The value columns this table currently tracks.
    pub fn cols(&self) -> &BTreeSet<Col> {
        &self.cols
    }

    async fn create_table(&self, db: &dyn Db) -> Result<(), TablesError> {
        let dialect = db.dialect();

        let mut sql = String::from("CREATE TABLE ");
        sql.push_str(&self.quoted_name);
        sql.push_str(" (\"");
        sql.push_str(PK_COL_NAME);
        sql.push_str("\" ");
        sql.push_str(DbType::Uuid.sql_type(dialect));
        sql.push_str(" NOT NULL PRIMARY KEY)");
        sql.push_str(dialect.without_rowid());
        sql.push(';');

        db.exec(&sql, &[]).await?;
        Ok(())
    }
}

fn fmt_table_name(prefix: &str, id: &Uuid) -> String {
    let id_b64 = uuid_to_b64(id);
    format!("{prefix}__u{id_b64}")
}

fn uuid_to_b64(uuid: &Uuid) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(&uuid)
}
