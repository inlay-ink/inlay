// Copyright (C) 2026 Insight Software Innovations LLC
// SPDX-License-Identifier: AGPL-3.0-only

use ubiquisync_core::uuid::Uuid;

pub enum Op {
    /// Insert or merge a user-defined table row.
    Upsert(Upsert),
    /// Set entity→table affinity. Used for entity creation and move-row.
    SetTable(SetTable),
    /// Soft-delete an entity.
    Delete(Delete),
    /// Set or delete a user-defined join table entry.
    UpdateJoin(UpdateJoin),
}

#[derive(Debug, Clone)]
pub struct Upsert {
    pub table_id: Uuid,
    pub id: Uuid,
    pub values: Vec<ColValue>,
}

#[derive(Debug, Clone)]
pub struct ColValue {
    pub col_id: Uuid,
    pub value: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Text(String),
    Uuid(Uuid),
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::Text(s.to_string())
    }
}

impl PartialEq<&str> for Value {
    fn eq(&self, other: &&str) -> bool {
        matches!(self, Value::Text(s) if s == *other)
    }
}

#[derive(Debug, Clone)]
pub struct UpdateJoin {
    pub join_table_id: Uuid,
    pub left_row_id: Uuid,
    pub right_row_id: Uuid,
    pub delete: bool,
}

#[derive(Debug, Clone)]
pub struct SetTable {
    pub entity_id: Uuid,
    pub table_id: Uuid,
}

#[derive(Debug, Clone)]
pub struct Delete {
    pub entity_id: Uuid,
}
