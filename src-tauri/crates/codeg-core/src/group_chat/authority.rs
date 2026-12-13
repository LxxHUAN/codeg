//! Room ownership and retirement, also used by conversation deletion.
use chrono::{DateTime, SecondsFormat, Utc};
use sea_orm::{ColumnTrait, ConnectionTrait, DbBackend, EntityTrait, QueryFilter, Statement, Value};
use crate::db::{entities::room_member_session as members, error::DbError, service::app_metadata_service::{get_value_conn, upsert_value}};
fn timestamp(time: DateTime<Utc>) -> String { time.to_rfc3339_opts(SecondsFormat::AutoSi, true) }
fn sql(text: &str, values: impl IntoIterator<Item = Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, text, values)
}
pub const EPOCH_KEY: &str = "group_chat.authority_epoch";
pub const PROJECTION_KEY: &str = "group_chat.projection_rev";

pub async fn is_authoritative(conn: &impl ConnectionTrait) -> Result<bool, DbError> {
    match get_value_conn(conn, EPOCH_KEY).await?.as_deref() {
        None => Ok(false),
        Some("1") => Ok(true),
        Some(_) => Err(DbError::Migration(
            "Unsupported group chat authority epoch".into(),
        )),
    }
}

pub fn owned_conversation_binding() -> sea_orm::sea_query::Expr {
    sea_orm::sea_query::Expr::cust(
        "EXISTS (SELECT 1 FROM room_member_session AS owned_binding
         WHERE owned_binding.conversation_id = conversation.id
           AND owned_binding.room_id = conversation.group_room_id
           AND owned_binding.ownership = 'owned')",
    )
}

pub async fn projection_revision(conn: &impl ConnectionTrait) -> Result<i64, DbError> {
    get_value_conn(conn, PROJECTION_KEY)
        .await?
        .map_or(Ok(0), |value| {
            value
                .parse()
                .map_err(|_| DbError::Migration("Invalid group chat projection revision".into()))
        })
}

pub async fn bump_projection(tx: &impl ConnectionTrait) -> Result<(), DbError> {
    let next = projection_revision(tx)
        .await?
        .checked_add(1)
        .ok_or_else(|| DbError::Migration("Group chat projection revision overflow".into()))?;
    upsert_value(tx, PROJECTION_KEY, &next.to_string()).await
}

pub async fn touch_room(conn: &impl ConnectionTrait, room_id: &str) -> Result<(), DbError> {
    conn.execute_raw(sql("UPDATE group_chat_room_state SET state_rev = state_rev + 1, updated_at = ? WHERE room_id = ?",
        [timestamp(Utc::now()).into(), room_id.into()])).await?;
    bump_projection(conn).await
}

pub async fn retire_binding(
    conn: &impl ConnectionTrait,
    binding: &members::Model,
    release: bool,
) -> Result<bool, DbError> {
    let result = conn
        .execute_raw(sql(
            "UPDATE room_member_session SET retired_at = COALESCE(retired_at, ?), ownership = ?
         WHERE binding_id = ? AND room_id = ? AND conversation_id = ? AND session_epoch = ?
           AND ownership = 'owned' AND (retired_at IS NULL OR ?)",
            [
                timestamp(Utc::now()).into(),
                (if release { "released" } else { "owned" }).into(),
                binding.binding_id.clone().into(),
                binding.room_id.clone().into(),
                binding.conversation_id.into(),
                binding.session_epoch.into(),
                release.into(),
            ],
        ))
        .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn retire_deleted(
    conn: &impl ConnectionTrait,
    conversation_id: i32,
) -> Result<(), DbError> {
    if !is_authoritative(conn).await? {
        return Ok(());
    }
    let entry = members::Entity::find()
        .filter(members::Column::ConversationId.eq(conversation_id))
        .filter(members::Column::Ownership.eq("owned"))
        .one(conn)
        .await?;
    if let Some(binding) = entry {
        if retire_binding(conn, &binding, true).await? {
            touch_room(conn, &binding.room_id).await?;
        }
    }
    Ok(())
}
