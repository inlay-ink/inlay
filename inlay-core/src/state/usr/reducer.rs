use std::collections::HashMap;

use ubiquisync_core::uuid::Uuid;
use ubiquisync_sql::{
    db::{Db, DbType},
    util::quote_ident,
};
use ubiquisync_tables::error::TablesError;

use crate::state::usr::table_schema::TableSchema;

pub struct Reducer {
    prefix: String,
    entities_table_name: String,
    tables: HashMap<Uuid, TableSchema>,
}

impl Reducer {
    pub async fn new(prefix: &str, db: &dyn Db) -> Result<Self, TablesError> {
        let entities_table_name = quote_ident(&format!("{prefix}__entities"));
        let dialect = db.dialect();
        let uuid_type = DbType::Uuid.sql_type(dialect);
        let int_type = DbType::Integer.sql_type(dialect);

        let create_sql = format!(
            "CREATE TABLE IF NOT EXISTS {entities_table_name} (
                entity_id {uuid_type} PRIMARY KEY,
                table_id  {uuid_type},
                table_id_ts {int_type},
                deleted_ts {int_type}
            );"
        );

        db.exec(&create_sql, &[]).await?;

        Ok(Self {
            entities_table_name,
            prefix: prefix.into(),
            tables: Default::default(),
        })
        // TODO original code had: CREATE INDEX IF NOT EXISTS idx_entities_table_id ON __entities(table_id, entity_id, deleted_ts, __table_id_ts) - do we need??
    }
}
