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

        let mut cols = BTreeSet::new();
        for (col, value) in values {
            let Some(lww) = lww_cols.get(&col) else {
                return schema_mismatch(id, format!("missing lww column for {}", value.name));
            };

            if !col.col_type.accepts(value.db_type) {
                return schema_mismatch(
                    id,
                    format!(
                        "column {} db type {:?} doesn't match column type {:?}",
                        value.name, value.db_type, col.col_type,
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
            if !lww.nullable {
                return schema_mismatch(id, format!("lww column {} is not nullable", lww.name));
            }

            cols.insert(col);
        }

        Ok(Self {
            id: *id,
            quoted_name: quote_ident(&db_table.name),
            cols,
        })
    }
}

impl Col {
    pub(super) const fn new(col_type: ColType, id: Uuid) -> Self {
        Self { col_type, id }
    }

    pub(super) const fn col_type(&self) -> ColType {
        self.col_type
    }

    /// `"{tag}{b64}"`, quoted and ready to splice into SQL.
    pub(super) fn push_quoted_name(&self, out: &mut String) {
        self.push_quoted(out, false);
    }

    /// `"{tag}{b64}_lww"`, this column's LWW-timestamp companion.
    pub(super) fn push_quoted_lww_name(&self, out: &mut String) {
        self.push_quoted(out, true);
    }

    /// A generated column name is drawn entirely from the base64url alphabet
    /// plus a tag byte and `_lww`, so it can never contain a quote to escape and
    /// doesn't need `quote_ident`.
    fn push_quoted(&self, out: &mut String, lww: bool) {
        out.push('"');
        self.push_name(out, lww);
        out.push('"');
    }

    /// The unquoted name, as `describe_table` reports it. Only reconciliation
    /// sees unquoted column names, and it recovers them by parsing rather than by
    /// rebuilding, so this stays private.
    fn push_name(&self, out: &mut String, lww: bool) {
        out.reserve(COL_NAME_LEN + if lww { LWW_SUFFIX.len() } else { 0 });
        out.push(self.col_type.tag() as char);
        push_uuid_b64(out, &self.id);
        if lww {
            out.push_str(LWW_SUFFIX);
        }
    }

    fn parse_name(name: &str) -> Option<Self> {
        if name.len() != COL_NAME_LEN {
            return None;
        }
        let (&tag, b64) = name.as_bytes().split_first()?;
        let col_type = ColType::from_tag(tag)?;

        let mut id: Uuid = [0; 16];
        match BASE64_URL_SAFE_NO_PAD.decode_slice(b64, &mut id) {
            Ok(len) if len == id.len() => Some(Self { col_type, id }),
            _ => None,
        }
    }
}

impl ColType {
    /// The generic SQL storage class this column type materializes to.
    pub(super) const fn db_type(self) -> DbType {
        match self {
            Self::Text => DbType::Text,
            Self::Uuid => DbType::Uuid,
        }
    }

    /// Whether an existing database column of type `db` can hold values of this
    /// column type. `Uuid` accepts a raw `Blob` because that is how backends
    /// without a native UUID type (SQLite) store it.
    pub(super) const fn accepts(self, db: DbType) -> bool {
        match self {
            Self::Text => matches!(db, DbType::Text),
            Self::Uuid => matches!(db, DbType::Uuid | DbType::Blob),
        }
    }

    /// The leading byte of a column name of this type.
    const fn tag(self) -> u8 {
        match self {
            Self::Text => b't',
            Self::Uuid => b'u',
        }
    }

    /// Inverse of [`tag`](Self::tag).
    const fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            b't' => Some(Self::Text),
            b'u' => Some(Self::Uuid),
            _ => None,
        }
    }
}

impl ParsedCol {
    /// Classify an unquoted column name, or `None` if it isn't one this build
    /// models.
    pub(super) fn parse(name: &str) -> Option<Self> {
        // Detect columns by length, not just suffix because the suffix itself is
        // valide base64
        match name.strip_suffix(LWW_SUFFIX) {
            Some(base) if base.len() == COL_NAME_LEN => Col::parse_name(base).map(Self::Lww),
            _ => Col::parse_name(name).map(Self::Value),
        }
    }
}

fn schema_mismatch<T>(id: &Uuid, detail: String) -> Result<T, TablesError> {
    let mut name = String::new();
    push_uuid_b64(&mut name, id);
    Err(TablesError::SchemaError(format!(
        "usr table {name}: {detail}"
    )))
}

fn push_uuid_b64(out: &mut String, id: &Uuid) {
    BASE64_URL_SAFE_NO_PAD.encode_string(id, out);
}

/// The unquoted table name
pub(super) fn push_table_name(out: &mut String, prefix: &str, id: &Uuid) {
    out.reserve(prefix.len() + TABLE_INFIX.len() + B64_UUID_LEN);
    out.push_str(prefix);
    out.push_str(TABLE_INFIX);
    push_uuid_b64(out, id);
}

fn push_add_column(out: &mut String, quoted_table: &str, col: Col, lww: bool, sql_type: &str) {
    out.push_str("ALTER TABLE ");
    out.push_str(quoted_table);
    out.push_str(" ADD COLUMN ");
    col.push_quoted(out, lww);
    out.push(' ');
    out.push_str(sql_type);
    out.push(';');
}

/// Length of a 16-byte UUID in unpadded base64url.
const B64_UUID_LEN: usize = 22;
/// A value column's name: a type tag byte followed by a base64url UUID.
const COL_NAME_LEN: usize = 1 + B64_UUID_LEN;
/// Suffix of a value column's companion LWW-timestamp column.
const LWW_SUFFIX: &str = "_lww";
/// The sole primary-key column of every usr table.
pub(super) const PK_COL_NAME: &str = "id";
/// Separates the prefix from the base64url table UUID: `{prefix}__u{b64}`.
const TABLE_INFIX: &str = "__u";

#[cfg(test)]
mod tests {
    use super::*;

    fn col(col_type: ColType, n: u8) -> Col {
        let mut id = [n; 16];
        id[0] = n.wrapping_mul(31).wrapping_add(7);
        Col::new(col_type, id)
    }

    fn name(col: Col, lww: bool) -> String {
        let mut out = String::new();
        col.push_name(&mut out, lww);
        out
    }

    #[test]
    fn col_names_round_trip() {
        for col_type in [ColType::Text, ColType::Uuid] {
            for n in 0..8u8 {
                let col = col(col_type, n);
                assert_eq!(
                    ParsedCol::parse(&name(col, false)),
                    Some(ParsedCol::Value(col))
                );
                assert_eq!(
                    ParsedCol::parse(&name(col, true)),
                    Some(ParsedCol::Lww(col))
                );
            }
        }
    }

    #[test]
    fn parse_rejects_names_it_does_not_model() {
        // The primary key.
        assert_eq!(ParsedCol::parse(PK_COL_NAME), None);

        // An unknown type tag.
        let mut unknown = name(col(ColType::Text, 1), false);
        unknown.replace_range(0..1, "z");
        assert_eq!(ParsedCol::parse(&unknown), None);

        // A bare suffix.
        assert_eq!(ParsedCol::parse(LWW_SUFFIX), None);
    }

    #[test]
    fn a_value_column_whose_payload_ends_in_lww_is_not_an_lww_column() {
        // base64url includes `_`, `l` and `w`, so a value column's payload can end
        // in `_lww` while still being COL_NAME_LEN long. Classifying on the suffix
        // alone would misread it as its own LWW companion.
        let mut payload = String::new();
        push_uuid_b64(&mut payload, &[3; 16]);
        payload.replace_range(B64_UUID_LEN - LWW_SUFFIX.len().., LWW_SUFFIX);

        let name = format!("t{payload}");
        assert_eq!(name.len(), COL_NAME_LEN);
        assert!(name.ends_with(LWW_SUFFIX));

        match ParsedCol::parse(&name) {
            Some(ParsedCol::Value(col)) => assert_eq!(col.col_type(), ColType::Text),
            other => panic!("expected a value column, got {other:?}"),
        }
    }

    #[test]
    fn generated_column_names_never_need_escaping() {
        let mut quoted = String::new();
        col(ColType::Text, 5).push_quoted_name(&mut quoted);
        assert_eq!(
            quoted,
            format!("\"{}\"", name(col(ColType::Text, 5), false))
        );
        assert_eq!(quoted.matches('"').count(), 2);
    }

    #[test]
    fn table_name_is_prefixed_and_its_prefix_is_escaped_when_quoted() {
        let id = [5; 16];

        let mut plain = String::new();
        push_table_name(&mut plain, "app", &id);
        assert!(plain.starts_with("app__u"));
        assert_eq!(plain.len(), "app".len() + TABLE_INFIX.len() + B64_UUID_LEN);

        // The prefix is caller-supplied and so must survive `quote_ident`.
        let mut hostile = String::new();
        push_table_name(&mut hostile, "a\"b", &id);
        assert_eq!(
            quote_ident(&hostile),
            format!("\"a\"\"b__u{}\"", &plain["app".len() + TABLE_INFIX.len()..])
        );
    }

    #[test]
    fn col_type_accepts_matches_storage_class() {
        assert!(ColType::Text.accepts(DbType::Text));
        assert!(!ColType::Text.accepts(DbType::Blob));

        // SQLite has no native UUID type and stores one as a raw BLOB.
        assert!(ColType::Uuid.accepts(DbType::Uuid));
        assert!(ColType::Uuid.accepts(DbType::Blob));
        assert!(!ColType::Uuid.accepts(DbType::Text));

        // `Other` names a type the engine doesn't model; nothing accepts it.
        assert!(!ColType::Text.accepts(DbType::Other));
        assert!(!ColType::Uuid.accepts(DbType::Other));
    }
}
