use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use ubiquisync_core::uuid::Uuid;
use ubiquisync_sql::db::Db;
use ubiquisync_tables::error::TablesError;

pub struct TableSchema {
    table_name: String,
    cols: BTreeSet<(ColType, Uuid)>,
}

enum ColType {
    Text,
    Uuid,
}

impl TableSchema {
    pub async fn create_or_find(prefix: &str, id: &Uuid, db: &dyn Db) -> Result<Self, TablesError> {
        let table_name = fmt_table_name(prefix, id);
        if let Some(existing) = db.describe_table(&table_name).await? {
            todo!()
        } else {
            todo!()
        }
    }

    pub async fn ensure_column(&mut self, id: &Uuid, col_type: ColType) -> Result<(), TablesError> {
        todo!()
    }
}

fn fmt_table_name(prefix: &str, id: &Uuid) -> String {
    let id_b64 = uuid_to_b64(id);
    format!("{prefix}__u{id_b64}")
}

fn uuid_to_b64(uuid: &Uuid) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(&uuid)
}
