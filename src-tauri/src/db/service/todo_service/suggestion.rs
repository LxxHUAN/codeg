use std::collections::{BTreeMap, BTreeSet};

use chrono::{SecondsFormat, Utc};
use sea_orm::{
    sea_query::{Expr, OnConflict},
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect,
};

use crate::db::{
    entities::{room_member_session, todo_goal as goal, todo_suggestion as suggestion},
    error::DbError,
};
use crate::models::todo::TodoSuggestion;
use crate::todo_sync::{AgentTodoPatch, PendingTodoTurnMeta};
use crate::web::event_bridge::{emit_event, EventEmitter};
use serde::{Deserialize, Serialize};

pub(crate) const CHANGED_EVENT: &str = "todo://suggestion-changed";

#[derive(Serialize, Deserialize)]
struct Admission {
    meta: PendingTodoTurnMeta,
    versions: BTreeMap<String, i64>,
}

pub(super) fn item(row: suggestion::Model) -> TodoSuggestion {
    TodoSuggestion {
        id: row.id,
        conversation_id: row.conversation_id,
        room_id: row.room_id,
        member_id: row.member_id,
        turn_key: row.turn_key,
        goal_id: row.goal_id,
        relation: row.relation,
        summary: row.summary,
        status: row.status,
        created_at: row.created_at,
        resolved_at: row.resolved_at,
    }
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn public_turn() -> sea_orm::sea_query::SimpleExpr {
    Expr::cust(
        "EXISTS (SELECT 1 FROM group_chat_message m JOIN group_chat_room_state r ON r.room_id = m.room_id
            WHERE m.room_id = todo_suggestion.room_id
              AND m.member_id = todo_suggestion.member_id AND m.visibility = 'public'
              AND m.source_conversation_id = todo_suggestion.conversation_id
              AND m.source_turn_key = todo_suggestion.turn_key AND r.lifecycle = 'active')",
    )
}

pub(crate) async fn list(
    db: &DatabaseConnection,
    goal_id: Option<&str>,
    room_id: Option<&str>,
) -> Result<Vec<TodoSuggestion>, DbError> {
    let mut query = suggestion::Entity::find().filter(public_turn());
    if let Some(id) = goal_id {
        query = query.filter(suggestion::Column::GoalId.eq(id));
    }
    if let Some(id) = room_id {
        query = query.filter(suggestion::Column::RoomId.eq(id));
    }
    Ok(query
        .order_by_desc(suggestion::Column::CreatedAt)
        .order_by_desc(suggestion::Column::Id)
        .limit(200)
        .all(db)
        .await?
        .into_iter()
        .map(item)
        .collect())
}

pub(crate) async fn get(db: &impl ConnectionTrait, id: &str) -> Result<suggestion::Model, DbError> {
    suggestion::Entity::find_by_id(id)
        .filter(public_turn())
        .one(db)
        .await?
        .ok_or_else(|| DbError::NotFound("TODO suggestion".into()))
}

pub(super) async fn record(
    db: &impl ConnectionTrait,
    member: room_member_session::Model,
    goal_id: Option<String>,
    meta: &PendingTodoTurnMeta,
    patch: AgentTodoPatch,
) -> Result<Option<TodoSuggestion>, DbError> {
    if patch.ops.is_empty() {
        return Ok(None);
    }
    let ops_json =
        serde_json::to_string(&patch.ops).map_err(|err| DbError::Validation(err.to_string()))?;
    if ops_json.len() > 64 * 1024 {
        return Err(DbError::Validation(
            "TODO suggestion exceeds the operation budget".into(),
        ));
    }
    let goal_ids = patch
        .ops
        .iter()
        .filter(|op| op.op != "create_goal")
        .filter_map(|op| match &op.goal_ref {
            Some(reference) => meta.goal_ref_map.get(reference),
            None => meta.frozen_active_goal_id.as_ref(),
        })
        .collect::<BTreeSet<_>>();
    let mut versions: BTreeMap<String, i64> = goal::Entity::find()
        .select_only()
        .columns([goal::Column::Id, goal::Column::WriteVersion])
        .filter(goal::Column::Id.is_in(goal_ids.into_iter().cloned()))
        .into_tuple()
        .all(db)
        .await?
        .into_iter()
        .collect();
    if let (Some(id), Some(version)) =
        (&meta.frozen_active_goal_id, meta.frozen_active_goal_version)
    {
        if let Some(current) = versions.get_mut(id) {
            *current = version;
        }
    }
    let admission_json = serde_json::to_string(&Admission {
        meta: meta.clone(),
        versions,
    })
    .map_err(|err| DbError::Validation(err.to_string()))?;
    let id = uuid::Uuid::new_v4().to_string();
    let inserted = suggestion::Entity::insert(suggestion::ActiveModel {
        id: Set(id.clone()),
        conversation_id: Set(meta.conversation_id),
        room_id: Set(member.room_id),
        member_id: Set(member.member_id),
        turn_key: Set(meta.turn_key.clone()),
        goal_id: Set(goal_id),
        relation: Set(patch.relation.chars().take(40).collect()),
        summary: Set(patch.summary.chars().take(400).collect()),
        ops_json: Set(ops_json),
        admission_json: Set(admission_json),
        status: Set("pending".into()),
        created_at: Set(now()),
        resolved_at: Set(None),
    })
    .on_conflict(
        OnConflict::columns([
            suggestion::Column::ConversationId,
            suggestion::Column::TurnKey,
        ])
        .do_nothing()
        .to_owned(),
    )
    .exec_without_returning(db)
    .await?;
    if inserted == 0 {
        return Ok(None);
    }
    Ok(suggestion::Entity::find_by_id(id).one(db).await?.map(item))
}

pub(super) async fn decode(
    db: &impl ConnectionTrait,
    row: &suggestion::Model,
) -> Result<(PendingTodoTurnMeta, AgentTodoPatch), DbError> {
    let invalid =
        |err: serde_json::Error| DbError::Validation(format!("Invalid TODO suggestion: {err}"));
    let admission: Admission = serde_json::from_str(&row.admission_json).map_err(invalid)?;
    for (id, version) in &admission.versions {
        if !goal::Entity::find_by_id(id)
            .one(db)
            .await?
            .is_some_and(|row| row.write_version == *version)
        {
            return Err(DbError::TodoVersionConflict(id.clone()));
        }
    }
    let ops = serde_json::from_str(&row.ops_json).map_err(invalid)?;
    Ok((
        admission.meta,
        AgentTodoPatch {
            relation: row.relation.clone(),
            summary: row.summary.clone(),
            goal_ref: None,
            ops,
        },
    ))
}

pub(super) async fn resolve_status(
    db: &impl ConnectionTrait,
    row: &suggestion::Model,
    adopt: bool,
) -> Result<TodoSuggestion, DbError> {
    let resolved = if adopt { "adopted" } else { "dismissed" };
    if row.status == "pending" {
        let changed = suggestion::Entity::update_many()
            .filter(suggestion::Column::Id.eq(&row.id))
            .filter(suggestion::Column::Status.eq("pending"))
            .col_expr(suggestion::Column::Status, Expr::value(resolved))
            .col_expr(suggestion::Column::ResolvedAt, Expr::value(now()))
            .exec(db)
            .await?;
        if changed.rows_affected != 1 {
            return Err(DbError::Conflict(
                "TODO suggestion was already resolved".into(),
            ));
        }
    } else if row.status != resolved {
        return Err(DbError::Conflict(
            "TODO suggestion was already resolved".into(),
        ));
    }
    get(db, &row.id).await.map(item)
}

pub(super) fn emit(emitter: &EventEmitter, suggestion: &TodoSuggestion) {
    emit_event(
        emitter,
        CHANGED_EVENT,
        serde_json::json!({
            "roomId": suggestion.room_id,
            "conversationId": suggestion.conversation_id,
            "goalId": suggestion.goal_id,
        }),
    );
}
