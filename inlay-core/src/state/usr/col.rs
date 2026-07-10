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

    /// This column's quoted SQL names: `("{tag}{b64}", "{tag}{b64}_lww")`.
    /// Usually generated once then cached.`.
    pub(super) fn quoted_names(&self) -> (String, String) {
        let tag = self.col_type.tag() as char;
        let b64 = uuid_b64(&self.id);
        (
            format!("\"{tag}{b64}\""),
            format!("\"{tag}{b64}{LWW_SUFFIX}\""),
        )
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
/// column via [`Col::quoted_names`], a table in `table_schema` — is built from one.
pub(super) fn uuid_b64(id: &Uuid) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(id)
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

    /// The unquoted name, as `describe_table` reports it — the quoted name with its
    /// wrapping quotes stripped.
    fn name(col: Col, lww: bool) -> String {
        let (value, lww_name) = col.quoted_names();
        let quoted = if lww { lww_name } else { value };
        quoted.trim_matches('"').to_string()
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
        let mut payload = uuid_b64(&[3; 16]);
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
    fn quoted_names_are_tag_b64_and_lww_suffix() {
        // A zero UUID is 22 base64url `A`s; Text tags with `t`.
        let (value, lww) = Col::new(ColType::Text, [0; 16]).quoted_names();
        assert_eq!(value, r#""tAAAAAAAAAAAAAAAAAAAAAA""#);
        assert_eq!(lww, r#""tAAAAAAAAAAAAAAAAAAAAAA_lww""#);
    }

    #[test]
    fn generated_column_names_never_need_escaping() {
        let (value, lww) = col(ColType::Text, 5).quoted_names();
        // Only the two wrapping quotes, nothing inside to escape.
        assert_eq!(value.matches('"').count(), 2);
        assert!(value.starts_with('"') && value.ends_with('"'));
        assert!(lww.ends_with("_lww\""));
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
