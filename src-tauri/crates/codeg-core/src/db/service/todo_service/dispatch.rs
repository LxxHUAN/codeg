//! Receipt updates which must commit in the same transaction as a work task.
//! Dispatches involving a live runtime are in codeg-acp.
use chrono::{SecondsFormat, Utc};
use sea_orm::{ConnectionTrait, DbBackend, Statement, Value};

use crate::db::error::DbError;

pub const DISPATCH_REF_PREFIX: &str = "todo-dispatch:";

pub fn dispatch_ref(dispatch_id: &str) -> String {
    format!("{DISPATCH_REF_PREFIX}{dispatch_id}")
}

fn sql(text: &str, values: impl IntoIterator<Item = Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, text, values)
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(crate) async fn record_work_task_in(
    db: &impl ConnectionTrait,
    dispatch_id: &str,
    task_id: i32,
) -> Result<(), DbError> {
    let result = db
        .execute_raw(sql(
            "UPDATE todo_dispatch_receipt SET status='sent',work_task_id=?,updated_at=?
         WHERE dispatch_id=? AND status='sending'",
            [task_id.into(), now().into(), dispatch_id.into()],
        ))
        .await?;
    if result.rows_affected() != 1 {
        return Err(DbError::Conflict(
            "TODO dispatch no longer owns work-task delivery".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn record_work_task_web_source(
    db: &impl ConnectionTrait,
    dispatch_id: &str,
) -> Result<(), DbError> {
    db.execute_raw(sql(
        "UPDATE todo_dispatch SET snapshot_json=json_set(snapshot_json, '$.web', json('true')) WHERE dispatch_id=?",
        [dispatch_id.into()],
    )).await?;
    Ok(())
}
