use ubiquisync_core::{event::RoutableEvent, uuid::Uuid};

use crate::state::usr::op::ColValue;

#[derive(Debug, Clone)]
pub enum ChangeEvent {
    Upsert(UpsertResult),
    Join(JoinResult),
    TableChanged(SetTableResult),
    Deleted(DeleteResult),
}

#[derive(Clone, Eq, PartialEq, Hash)]
pub enum WatchTarget {
    Table(Uuid),
    Entity(Uuid),
    JoinTable(Uuid),
    JoinTableLeft(Uuid, Uuid),
    JoinTableRight(Uuid, Uuid),
}

#[derive(Debug, Clone)]
pub struct UpsertResult {
    pub table_id: Uuid,
    pub id: Uuid,
    pub changed_columns: Vec<ColValue>,
}

#[derive(Debug, Clone)]
pub struct JoinResult {
    pub join_table_id: Uuid,
    pub left_row_id: Uuid,
    pub right_row_id: Uuid,
    pub deleted: bool,
}

#[derive(Debug, Clone)]
pub struct SetTableResult {
    pub entity_id: Uuid,
    pub table_id: Uuid,
    pub previous_table_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct DeleteResult {
    pub entity_id: Uuid,
    pub table_id: Option<Uuid>,
}

impl RoutableEvent for ChangeEvent {
    type Target = WatchTarget;

    fn targets(&self) -> impl Iterator<Item = Self::Target> {
        // let (table_id, primary_key) = match self {
        //     ChangeEvent::Upsert(e) => (e.table_id, e.primary_key.clone()),
        //     ChangeEvent::Delete(e) => (e.table_id, e.primary_key.clone()),
        // };
        // [
        //     WatchTarget::All,
        //     WatchTarget::Table(table_id),
        //     WatchTarget::TableRow(table_id, primary_key),
        // ]
        // .into_iter()
        let targets: Vec<Self::Target> = match self {
            ChangeEvent::Upsert(upsert_result) => {
                todo!()
            }
            ChangeEvent::Join(join_result) => todo!(),
            ChangeEvent::TableChanged(set_table_result) => todo!(),
            ChangeEvent::Deleted(delete_result) => todo!(),
        };
        targets.into_iter()
    }
}
