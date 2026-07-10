// Copyright (C) 2026 Insight Software Innovations LLC
// SPDX-License-Identifier: AGPL-3.0-only

//! A usr column: its identity, its type, and the SQL names it materializes to.
//!
//! Shared by every usr table concern — schema reconciliation names columns to
//! create them, upserts name them to write them.

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use ubiquisync_core::uuid::Uuid;
use ubiquisync_sql::db::DbType;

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
    pub(super) fn push_quoted(&self, out: &mut String, lww: bool) {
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

/// A UUID as an unpadded base64url identifier fragment. Every usr SQL name — a
/// column here, a table in `table_schema` — is built from one.
pub(super) fn push_uuid_b64(out: &mut String, id: &Uuid) {
    BASE64_URL_SAFE_NO_PAD.encode_string(id, out);
}

/// Length of a 16-byte UUID in unpadded base64url.
pub(super) const B64_UUID_LEN: usize = 22;
/// A value column's name: a type tag byte followed by a base64url UUID.
const COL_NAME_LEN: usize = 1 + B64_UUID_LEN;
/// Suffix of a value column's companion LWW-timestamp column.
const LWW_SUFFIX: &str = "_lww";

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
        // A usr table's primary key.
        assert_eq!(ParsedCol::parse("id"), None);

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
