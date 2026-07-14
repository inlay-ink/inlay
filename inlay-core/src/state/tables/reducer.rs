use ubiquisync_core::hlc::Timestamp;
use ubiquisync_sql::db::{Db, DbBatch, DbStatementResult};
use ubiquisync_tables::error::TablesError;

use super::{event::ChangeEvent, op::Op};

pub struct Reducer {
    tables_reducer: ubiquisync_tables::reducer::Reducer,
}

#[async_trait::async_trait]
impl ubiquisync_sql::reducer::Reducer for Reducer {
    type Op = Op;
    type ReadState = ();
    type ApplyState = ApplyState;
    type Event = ChangeEvent;
    type Error = TablesError; // TODO custom error which includes usr errors

    async fn prepare(
        &mut self,
        db: &dyn Db,
        op: &Self::Op,
    ) -> Result<Self::ReadState, Self::Error> {
        match op {
            Op::Sys(op) => self.tables_reducer.prepare(db, op).await,
            Op::Usr(op) => todo!(),
        }
    }

    fn apply(
        &self,
        batch: &mut dyn DbBatch,
        timestamp: Timestamp,
        op: &Self::Op,
        read: Self::ReadState,
    ) -> Result<Self::ApplyState, Self::Error> {
        match op {
            Op::Sys(op) => self
                .tables_reducer
                .apply(batch, timestamp, op, read)
                .map(ApplyState::Sys),
            Op::Usr(op) => todo!(),
        }
    }

    fn post_apply(
        &self,
        apply_state: Self::ApplyState,
        batch_result: &[DbStatementResult],
    ) -> Result<Vec<Self::Event>, Self::Error> {
        match apply_state {
            ApplyState::Sys(apply_state) => self
                .tables_reducer
                .post_apply(apply_state, batch_result)
                .map(|e| todo!()),
            ApplyState::Usr(_) => todo!(),
        }
    }
}

pub enum ApplyState {
    Sys(ubiquisync_tables::reducer::ApplyState),
    Usr(()),
}
