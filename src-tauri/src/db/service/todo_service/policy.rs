use std::collections::BTreeSet;

use chrono::Utc;
use sea_orm::{
    sea_query::{Expr, OnConflict},
    ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    QueryOrder, QuerySelect, Statement, TransactionTrait,
};
use serde::{Deserialize, Serialize};

use crate::db::{
    entities::{
        automation, automation_run, conversation, group_chat_message as message,
        group_chat_room_state as room_state, personal_agent, personal_agent_segment as segment,
        personal_agent_timeline as timeline, room_member_session as members,
        todo_conversation_state as state, todo_goal as goal, todo_goal_conversation as link,
        work_task,
    },
    error::DbError,
    service::{
        app_metadata_service, personal_agent_service,
        todo_ownership::{self, TodoOwnerSource},
    },
    AppDatabase,
};
use crate::models::group_chat::GroupChatRoom;
use crate::models::todo::{
    AddTodoMessageRequest, AssignTodoGoalsRequest, SetTodoRoomPolicyRequest,
    TodoConversationPolicy, TodoGoalDetail, TodoPolicyEffect, TodoPolicyV2Settings,
    TodoTrackingPolicy,
};
use crate::web::event_bridge::{emit_event, EventEmitter};

use super::{require_goal, save_goal, sync};

const FLAG: &str = "todo_policy_v2";

pub(crate) async fn enabled(db: &impl ConnectionTrait) -> Result<bool, DbError> {
    Ok(app_metadata_service::get_value_conn(db, FLAG)
        .await?
        .as_deref()
        == Some("true"))
}

pub(crate) async fn set_enabled(
    db: &DatabaseConnection,
    emitter: &EventEmitter,
    value: bool,
) -> Result<TodoPolicyV2Settings, DbError> {
    app_metadata_service::upsert_value(db, FLAG, if value { "true" } else { "false" }).await?;
    let settings = TodoPolicyV2Settings { enabled: value };
    emit_event(emitter, "todo://policy-changed", settings);
    Ok(settings)
}

pub(super) fn origin(row: Option<&state::Model>) -> &'static str {
    match row.and_then(|row| row.policy_origin.as_deref()) {
        Some("user") => "user",
        Some("room") => "room",
        Some("dispatch") => "dispatch",
        Some("fork") => "fork",
        Some("migration") => "migration",
        _ => "default",
    }
}

fn stored_mode(row: &state::Model) -> TodoTrackingPolicy {
    match row.policy.as_deref() {
        Some("inherit") => TodoTrackingPolicy::Inherit,
        Some("track") => TodoTrackingPolicy::Track,
        Some("off") => TodoTrackingPolicy::Off,
        _ => TodoTrackingPolicy::from_tracking(row.tracking_enabled),
    }
}

fn ordinary_conversation(row: &conversation::Model) -> bool {
    matches!(
        row.kind,
        conversation::ConversationKind::Regular | conversation::ConversationKind::Chat
    ) && row.parent_id.is_none()
        && row.delegation_call_id.is_none()
        && row.deleted_at.is_none()
}

async fn internal_work(db: &impl ConnectionTrait, cid: i32) -> Result<bool, DbError> {
    Ok(work_task::Entity::find()
        .filter(work_task::Column::ConversationId.eq(cid))
        .one(db)
        .await?
        .is_some()
        || automation_run::Entity::find()
            .filter(automation_run::Column::ConversationId.eq(cid))
            .one(db)
            .await?
            .is_some()
        || automation::Entity::find()
            .filter(automation::Column::LastRunConversationId.eq(cid))
            .one(db)
            .await?
            .is_some())
}

pub(super) async fn legacy_eligible(
    db: &impl ConnectionTrait,
    row: &conversation::Model,
) -> Result<bool, DbError> {
    Ok(ordinary_conversation(row)
        && row.source.as_deref() != Some(conversation::SOURCE_PERSONAL_AGENT)
        && !internal_work(db, row.id).await?)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct RoomSetting {
    mode: TodoTrackingPolicy,
    goal_id: Option<String>,
}

fn room_key(room_id: &str) -> String {
    format!("todo_room_policy:{room_id}")
}

async fn load_room(
    db: &impl ConnectionTrait,
    id: &str,
) -> Result<Option<(room_state::Model, GroupChatRoom)>, DbError> {
    let Some(row) = room_state::Entity::find_by_id(id)
        .filter(room_state::Column::Lifecycle.eq("active"))
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    let room = serde_json::from_str(&row.config_json)
        .map_err(|err| DbError::Validation(format!("Invalid group chat configuration: {err}")))?;
    Ok(Some((row, room)))
}

async fn load_room_setting(db: &impl ConnectionTrait, id: &str) -> Result<RoomSetting, DbError> {
    let raw = app_metadata_service::get_value_conn(db, &room_key(id)).await?;
    raw.map(|value| {
        serde_json::from_str(&value)
            .map_err(|err| DbError::Validation(format!("Invalid room TODO policy: {err}")))
    })
    .unwrap_or_else(|| {
        Ok(RoomSetting {
            mode: TodoTrackingPolicy::Inherit,
            goal_id: None,
        })
    })
}

pub(super) async fn room_member(
    db: &impl ConnectionTrait,
    cid: i32,
) -> Result<Option<members::Model>, DbError> {
    Ok(members::Entity::find()
        .filter(members::Column::ConversationId.eq(cid))
        .filter(members::Column::Ownership.eq("owned"))
        .filter(members::Column::RetiredAt.is_null())
        .one(db)
        .await?)
}

async fn linked_goal(
    db: &impl ConnectionTrait,
    cid: i32,
    active: Option<&str>,
) -> Result<Option<goal::Model>, DbError> {
    let id = match active {
        Some(id) => Some(id.to_owned()),
        None => {
            link::Entity::find()
                .filter(link::Column::ConversationId.eq(cid))
                .order_by_asc(link::Column::CreatedAt)
                .order_by_asc(link::Column::GoalId)
                .select_only()
                .column(link::Column::GoalId)
                .into_tuple::<String>()
                .one(db)
                .await?
        }
    };
    match id {
        Some(id) => Ok(goal::Entity::find_by_id(id).one(db).await?),
        None => Ok(None),
    }
}

async fn resolve_room(
    db: &impl ConnectionTrait,
    ids: &room_state::Model,
    room: &GroupChatRoom,
    is_lead: bool,
    member_state: Option<&state::Model>,
) -> Result<TodoConversationPolicy, DbError> {
    let setting = load_room_setting(db, &room.id).await?;
    let owner = todo_ownership::resolve(db, None, ids.folder_id, None).await?;
    let regular = owner.folder_id.is_some();
    let mut lead_state = None;
    let mut fallback_goal = None;
    if regular {
        if let Some(lead) = members::Entity::find()
            .filter(members::Column::RoomId.eq(&room.id))
            .filter(members::Column::MemberId.eq(&room.lead.id))
            .filter(members::Column::Ownership.eq("owned"))
            .filter(members::Column::RetiredAt.is_null())
            .one(db)
            .await?
        {
            lead_state = state::Entity::find_by_id(lead.conversation_id)
                .one(db)
                .await?;
            fallback_goal = linked_goal(
                db,
                lead.conversation_id,
                lead_state
                    .as_ref()
                    .and_then(|row| row.active_goal_id.as_deref()),
            )
            .await?;
        }
    }
    let bound_goal = match setting.goal_id {
        Some(id) => goal::Entity::find_by_id(id).one(db).await?,
        None => fallback_goal,
    };
    let active_goal = bound_goal.filter(|goal| {
        regular
            && (goal.folder_id.is_none() || goal.folder_id == owner.folder_id)
            && goal.status != "archived"
    });
    let lead_setting = if origin(lead_state.as_ref()) == "user" {
        lead_state.as_ref().map(stored_mode)
    } else {
        None
    };
    let tracking = regular
        && setting.mode != TodoTrackingPolicy::Off
        && lead_setting != Some(TodoTrackingPolicy::Off)
        && (active_goal.is_some()
            || setting.mode == TodoTrackingPolicy::Track
            || lead_setting == Some(TodoTrackingPolicy::Track));
    let explicit = member_state
        .filter(|row| row.owner_source.as_deref() == Some(TodoOwnerSource::ExplicitUser.as_str()))
        .and_then(|row| row.owner_folder_id);
    let owner = todo_ownership::resolve(
        db,
        explicit,
        ids.folder_id,
        active_goal.as_ref().and_then(|row| row.folder_id),
    )
    .await?;
    Ok(TodoConversationPolicy {
        enabled: true,
        mode: if tracking {
            TodoTrackingPolicy::Inherit
        } else {
            TodoTrackingPolicy::Off
        },
        origin: "room".into(),
        owner_folder_id: owner.folder_id,
        owner_source: owner.source,
        active_goal_id: active_goal.map(|row| row.id),
        effect: if !tracking {
            TodoPolicyEffect::Off
        } else if is_lead {
            TodoPolicyEffect::Sync
        } else {
            TodoPolicyEffect::Suggest
        },
        can_track: regular && is_lead,
        can_add_message: true,
    })
}

pub(super) async fn resolve_conversation(
    db: &impl ConnectionTrait,
    cid: i32,
    old: Option<&state::Model>,
) -> Result<TodoConversationPolicy, DbError> {
    let v2 = enabled(db).await?;
    resolve_conversation_for_release(db, cid, old, v2).await
}

pub(super) async fn resolve_conversation_for_release(
    db: &impl ConnectionTrait,
    cid: i32,
    old: Option<&state::Model>,
    v2: bool,
) -> Result<TodoConversationPolicy, DbError> {
    let mut policy = TodoConversationPolicy {
        enabled: v2,
        origin: origin(old).into(),
        active_goal_id: old.and_then(|row| row.active_goal_id.clone()),
        ..Default::default()
    };
    let Some(row) = conversation::Entity::find_by_id(cid)
        .filter(conversation::Column::DeletedAt.is_null())
        .one(db)
        .await?
    else {
        return Ok(policy);
    };
    if !v2 {
        policy.can_track = legacy_eligible(db, &row).await?;
        let tracking = old.map_or(policy.can_track, |row| row.tracking_enabled);
        policy.effect = if policy.can_track && tracking {
            TodoPolicyEffect::Sync
        } else {
            TodoPolicyEffect::Off
        };
        policy.mode = TodoTrackingPolicy::from_tracking(tracking);
        return Ok(policy);
    }
    if let Some(room_id) = row.group_room_id.as_deref() {
        if let (Some((ids, room)), Some(member)) =
            (load_room(db, room_id).await?, room_member(db, cid).await?)
        {
            if member.room_id == room.id && ids.folder_id.is_none_or(|id| id == row.folder_id) {
                return resolve_room(db, &ids, &room, member.member_id == room.lead.id, old).await;
            }
        }
        return Ok(policy);
    }

    let dispatched = origin(old) == "dispatch"
        && old.is_some_and(|row| stored_mode(row) == TodoTrackingPolicy::Track);
    let personal = row.kind == conversation::ConversationKind::Personal;
    if personal && !dispatched {
        policy.can_add_message = true;
        let active = match linked_goal(db, cid, policy.active_goal_id.as_deref()).await? {
            Some(goal) if goal.status == "active" => Some(goal),
            _ => {
                goal::Entity::find()
                    .filter(goal::Column::Status.eq("active"))
                    .order_by_desc(goal::Column::UpdatedAt)
                    .order_by_asc(goal::Column::Id)
                    .one(db)
                    .await?
            }
        };
        policy.active_goal_id = active.as_ref().map(|goal| goal.id.clone());
        if active.is_some() {
            policy.effect = TodoPolicyEffect::Reference;
        }
        return Ok(policy);
    }
    let ordinary = ordinary_conversation(&row);
    policy.can_add_message = ordinary || personal;
    if !dispatched && (!ordinary || internal_work(db, cid).await?) {
        return Ok(policy);
    }
    policy.can_track = true;
    policy.mode = old.map_or_else(
        || {
            if row.kind == conversation::ConversationKind::Chat {
                TodoTrackingPolicy::Off
            } else {
                TodoTrackingPolicy::Inherit
            }
        },
        stored_mode,
    );
    policy.effect = if policy.mode == TodoTrackingPolicy::Off {
        TodoPolicyEffect::Off
    } else {
        TodoPolicyEffect::Sync
    };
    let active = linked_goal(db, cid, policy.active_goal_id.as_deref()).await?;
    let explicit = old
        .filter(|row| row.owner_source.as_deref() == Some(TodoOwnerSource::ExplicitUser.as_str()))
        .and_then(|row| row.owner_folder_id);
    let dispatch_folder = old
        .filter(|row| origin(Some(row)) == "dispatch")
        .and_then(|row| row.owner_folder_id);
    let owner = todo_ownership::resolve(
        db,
        explicit,
        dispatch_folder,
        active.as_ref().and_then(|goal| goal.folder_id),
    )
    .await?;
    policy.owner_folder_id = owner.folder_id;
    policy.owner_source = owner.source;
    Ok(policy)
}

pub(crate) async fn get_room_policy(
    db: &impl ConnectionTrait,
    id: &str,
) -> Result<TodoConversationPolicy, DbError> {
    let (ids, room) = load_room(db, id)
        .await?
        .ok_or_else(|| DbError::NotFound("Group chat room".into()))?;
    if !enabled(db).await? {
        return Ok(TodoConversationPolicy::default());
    }
    resolve_room(db, &ids, &room, true, None).await
}

pub(crate) async fn set_room_policy(
    db: &DatabaseConnection,
    emitter: &EventEmitter,
    req: SetTodoRoomPolicyRequest,
) -> Result<TodoConversationPolicy, DbError> {
    let tx = db.begin().await?;
    require_enabled(&tx).await?;
    let (ids, room) = load_room(&tx, &req.room_id)
        .await?
        .ok_or_else(|| DbError::NotFound("Group chat room".into()))?;
    let owner = todo_ownership::resolve(&tx, None, ids.folder_id, None).await?;
    let mut setting = load_room_setting(&tx, &room.id).await?;
    setting.mode = req.mode;
    if let Some(goal_id) = req.goal_id {
        setting.goal_id = goal_id;
    }
    if setting.mode != TodoTrackingPolicy::Off {
        let Some(project) = owner.folder_id else {
            return Err(DbError::Validation(
                "A regular project is required for group TODO tracking".into(),
            ));
        };
        if let Some(id) = &setting.goal_id {
            let goal = require_goal(&tx, id).await?;
            if goal.status == "archived" || goal.folder_id.is_some_and(|id| id != project) {
                return Err(DbError::Validation(
                    "The goal is outside this active room project".into(),
                ));
            }
        }
    }
    let encoded =
        serde_json::to_string(&setting).map_err(|error| DbError::Validation(error.to_string()))?;
    app_metadata_service::upsert_value(&tx, &room_key(&room.id), &encoded).await?;
    let result = resolve_room(&tx, &ids, &room, true, None).await?;
    tx.commit().await?;
    emit_event(
        emitter,
        "todo://policy-changed",
        TodoPolicyV2Settings { enabled: true },
    );
    Ok(result)
}

pub(super) async fn require_enabled(db: &impl ConnectionTrait) -> Result<(), DbError> {
    if enabled(db).await? {
        Ok(())
    } else {
        Err(DbError::Validation("TODO policy v2 is disabled".into()))
    }
}

/// Freeze the explicitly selected goal on the same transaction as dispatch linkage.
pub(crate) async fn mark_dispatch_tracking(
    db: &impl ConnectionTrait,
    cid: i32,
    goal_id: &str,
    folder_id: Option<i32>,
) -> Result<(), DbError> {
    let linked = require_goal(db, goal_id).await?.folder_id;
    let explicit = state::Entity::find_by_id(cid)
        .one(db)
        .await?
        .filter(|row| row.owner_source.as_deref() == Some(TodoOwnerSource::ExplicitUser.as_str()))
        .and_then(|row| row.owner_folder_id);
    let owner = todo_ownership::resolve(db, explicit, folder_id, linked).await?;
    state::Entity::insert(state::ActiveModel {
        conversation_id: Set(cid),
        active_goal_id: Set(Some(goal_id.into())),
        tracking_enabled: Set(true),
        policy: Set(Some("track".into())),
        policy_origin: Set(Some("dispatch".into())),
        owner_folder_id: Set(owner.folder_id),
        owner_source: Set(Some(owner.source.as_str().into())),
        updated_at: Set(Utc::now()),
        ..Default::default()
    })
    .on_conflict(
        OnConflict::column(state::Column::ConversationId)
            .update_columns([
                state::Column::ActiveGoalId,
                state::Column::TrackingEnabled,
                state::Column::Policy,
                state::Column::PolicyOrigin,
                state::Column::OwnerFolderId,
                state::Column::OwnerSource,
                state::Column::UpdatedAt,
            ])
            .to_owned(),
    )
    .exec_without_returning(db)
    .await?;
    Ok(())
}

/// A room delivery proves both its member-session identity and its visibility.
/// Never inject through a legacy/ordinary room prompt without this evidence.
pub(crate) async fn group_turn_can_use_todo(
    db: &impl ConnectionTrait,
    cid: i32,
    turn_key: &str,
) -> Result<bool, DbError> {
    Ok(room_turn_request_id(db, cid, turn_key).await?.is_some())
}

pub(super) async fn room_turn_request_id(
    db: &impl ConnectionTrait,
    cid: i32,
    turn_key: &str,
) -> Result<Option<String>, DbError> {
    db.query_one(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT d.request_id FROM room_member_session b
         JOIN room_delivery_receipt d ON d.binding_id = b.binding_id AND d.session_epoch = b.session_epoch
         JOIN group_chat_room_state s ON s.room_id = b.room_id AND s.binding_rev = d.binding_rev
         JOIN room_run r ON r.room_id = d.room_id AND r.run_id = d.run_id
         WHERE b.conversation_id = ? AND d.turn_key = ? AND b.ownership = 'owned'
           AND b.retired_at IS NULL AND s.lifecycle = 'active' AND r.blind_state IN ('off', 'published')
           AND d.status IN ('reserved', 'sending', 'running', 'completed')",
        [cid.into(), turn_key.into()],
    )).await?.map(|row| row.try_get("", "request_id").map_err(DbError::from)).transpose()
}

pub(crate) async fn room_dispatch_for_turn(
    db: &impl ConnectionTrait,
    cid: i32,
    turn_key: &str,
) -> Result<Option<(String, Option<i32>)>, DbError> {
    let row = db.query_one(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT t.goal_id, t.folder_id AS target_folder, g.folder_id AS goal_folder, s.folder_id AS room_folder
         FROM room_member_session b
         JOIN room_delivery_receipt d ON d.binding_id = b.binding_id AND d.session_epoch = b.session_epoch
         JOIN group_chat_room_state s ON s.room_id = b.room_id AND s.binding_rev = d.binding_rev
         JOIN room_run r ON r.room_id = d.room_id AND r.run_id = d.run_id
         JOIN todo_dispatch t ON d.request_id = 'todo-dispatch:' || t.dispatch_id
         JOIN todo_dispatch_receipt x ON x.dispatch_id = t.dispatch_id AND x.conversation_id = b.conversation_id
          JOIN todo_goal_conversation l ON l.goal_id = t.goal_id AND l.conversation_id = b.conversation_id
         JOIN todo_goal g ON g.id = t.goal_id
         WHERE b.conversation_id = ? AND d.turn_key = ? AND b.ownership = 'owned'
           AND b.retired_at IS NULL AND s.lifecycle = 'active' AND r.blind_state IN ('off', 'published')
           AND d.status IN ('reserved', 'sending', 'running', 'completed')
           AND t.channel = 'continue_conversation' AND x.status IN ('sending', 'sent')
           AND (s.folder_id IS NULL OR g.folder_id IS NULL OR s.folder_id = g.folder_id)",
        [cid.into(), turn_key.into()],
    )).await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let room: Option<i32> = row.try_get("", "room_folder")?;
    let target: Option<i32> = row.try_get("", "target_folder")?;
    let linked: Option<i32> = row.try_get("", "goal_folder")?;
    let explicit = state::Entity::find_by_id(cid)
        .one(db)
        .await?
        .filter(|row| row.owner_source.as_deref() == Some(TodoOwnerSource::ExplicitUser.as_str()))
        .and_then(|row| row.owner_folder_id);
    let folder = todo_ownership::resolve(db, explicit, room.or(target), linked)
        .await?
        .folder_id;
    Ok(Some((row.try_get("", "goal_id")?, folder)))
}

pub(crate) async fn assign_goals(
    db: &AppDatabase,
    emitter: &EventEmitter,
    req: AssignTodoGoalsRequest,
) -> Result<Vec<TodoGoalDetail>, DbError> {
    let ids: BTreeSet<_> = req.goal_ids.into_iter().collect();
    if ids.is_empty() || ids.len() > 100 {
        return Err(DbError::Validation("Select 1 to 100 TODO goals".into()));
    }
    let tx = db.conn.begin().await?;
    require_enabled(&tx).await?;
    let owner = todo_ownership::resolve(&tx, Some(req.folder_id), None, None).await?;
    let Some(folder_id) = owner.folder_id else {
        return Err(DbError::NotFound("Regular project".into()));
    };
    for id in &ids {
        let old = require_goal(&tx, id).await?;
        if old.folder_id == Some(folder_id) {
            continue;
        }
        if todo_ownership::resolve(&tx, None, None, old.folder_id)
            .await?
            .folder_id
            .is_some()
        {
            return Err(DbError::TodoVersionConflict(id.clone()));
        }
        let version = old.write_version;
        let mut next: goal::ActiveModel = old.into();
        next.folder_id = Set(Some(folder_id));
        next.updated_at = Set(Utc::now());
        save_goal(&tx, id, version, next).await?;
        state::Entity::update_many()
            .filter(state::Column::ActiveGoalId.eq(id))
            .col_expr(state::Column::OwnerFolderId, Expr::value(folder_id))
            .col_expr(
                state::Column::OwnerSource,
                Expr::value(TodoOwnerSource::ExplicitUser.as_str()),
            )
            .col_expr(state::Column::UpdatedAt, Expr::value(Utc::now()))
            .exec(&tx)
            .await?;
    }
    tx.commit().await?;
    let mut result = Vec::with_capacity(ids.len());
    for id in ids {
        result.push(super::get_goal(db, &id).await?);
        sync::emit_goal_changed_sync(db, Some(emitter), &id, "manual_goal_change").await;
    }
    Ok(result)
}

pub(crate) async fn add_message(
    db: &AppDatabase,
    emitter: &EventEmitter,
    req: AddTodoMessageRequest,
) -> Result<TodoGoalDetail, DbError> {
    let tx = db.conn.begin().await?;
    require_enabled(&tx).await?;
    let (body, cid, room_folder) = match (
        req.room_id.as_deref(),
        req.message_id.as_deref(),
        req.personal_row_id,
    ) {
        (Some(room_id), Some(message_id), None) => {
            let (room, _) = load_room(&tx, room_id)
                .await?
                .ok_or_else(|| DbError::NotFound("Group chat room".into()))?;
            let row = message::Entity::find_by_id(message_id)
                .filter(message::Column::RoomId.eq(room_id))
                .filter(message::Column::Visibility.eq("public"))
                .one(&tx)
                .await?
                .ok_or_else(|| DbError::NotFound("Group chat message".into()))?;
            (row.body_md, row.source_conversation_id, room.folder_id)
        }
        (None, None, Some(row_id)) => {
            let mut bot =
                personal_agent::Entity::find().filter(personal_agent::Column::DeletedAt.is_null());
            bot = match req.assistant_id {
                Some(id) => bot.filter(personal_agent::Column::Id.eq(id)),
                None => {
                    bot.filter(personal_agent::Column::Kind.eq(personal_agent::BotKind::Primary))
                }
            };
            let bot = bot
                .one(&tx)
                .await?
                .ok_or_else(|| DbError::NotFound("Assistant".into()))?;
            let row = timeline::Entity::find_by_id(row_id)
                .filter(timeline::Column::BotId.eq(bot.id))
                .one(&tx)
                .await?
                .filter(|row| !personal_agent_service::is_discarded(row))
                .ok_or_else(|| DbError::NotFound("Assistant message".into()))?;
            let cid = match row.segment_id {
                Some(id) => segment::Entity::find_by_id(id)
                    .one(&tx)
                    .await?
                    .and_then(|row| row.conversation_id),
                None => None,
            };
            (row.body, cid, None)
        }
        (None, None, None) => {
            let cid = req
                .conversation_id
                .ok_or_else(|| DbError::Validation("A message source is required".into()))?;
            let conversation = conversation::Entity::find_by_id(cid)
                .filter(conversation::Column::DeletedAt.is_null())
                .filter(conversation::Column::GroupRoomId.is_null())
                .one(&tx)
                .await?
                .ok_or_else(|| DbError::NotFound("Conversation".into()))?;
            if !ordinary_conversation(&conversation)
                && conversation.kind != conversation::ConversationKind::Personal
            {
                return Err(DbError::Validation("Conversation cannot add a TODO".into()));
            }
            (req.text.unwrap_or_default(), Some(cid), None)
        }
        _ => return Err(DbError::Validation("Invalid TODO message source".into())),
    };
    let body = crate::todo_sync::strip_codeg_todo_blocks(&body);
    if body.trim().is_empty() || body.len() > 256 * 1024 {
        return Err(DbError::Validation(
            "TODO message is empty or too large".into(),
        ));
    }
    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .or_else(|| body.lines().map(str::trim).find(|line| !line.is_empty()))
        .unwrap_or_default()
        .chars()
        .take(80)
        .collect::<String>();
    let mut linked_folder = None;
    let mut dispatch_folder = None;
    if let Some(cid) = cid {
        let current = state::Entity::find_by_id(cid).one(&tx).await?;
        linked_folder = linked_goal(
            &tx,
            cid,
            current
                .as_ref()
                .and_then(|row| row.active_goal_id.as_deref()),
        )
        .await?
        .and_then(|row| row.folder_id);
        if origin(current.as_ref()) == "dispatch" {
            dispatch_folder = current.and_then(|row| row.owner_folder_id);
        }
    }
    let owner = todo_ownership::resolve(
        &tx,
        req.folder_id,
        room_folder.or(dispatch_folder),
        linked_folder,
    )
    .await?;
    if req.folder_id.is_some() && owner.source != TodoOwnerSource::ExplicitUser {
        return Err(DbError::NotFound("Regular project".into()));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now();
    goal::ActiveModel {
        id: Set(id.clone()),
        title: Set(title),
        description_md: Set(body),
        subgoals_md: Set(String::new()),
        status: Set("active".into()),
        origin: Set("user".into()),
        locked_fields_json: Set("[]".into()),
        rev: Set(1),
        write_version: Set(1),
        priority: Set("medium".into()),
        folder_id: Set(owner.folder_id),
        color: Set("#3b82f6".into()),
        due_date: Set(None),
        pinned: Set(false),
        tags_json: Set("[]".into()),
        md_sync_enabled: Set(false),
        md_sync_path: Set(None),
        md_last_synced_at: Set(None),
        sort_order: Set(0),
        created_at: Set(now),
        updated_at: Set(now),
    }
    .insert(&tx)
    .await?;
    if let Some(cid) = cid {
        if conversation::Entity::find_by_id(cid)
            .one(&tx)
            .await?
            .is_some()
        {
            sync::ensure_link(&tx, cid, &id, false).await?;
        }
    }
    tx.commit().await?;
    sync::emit_goal_changed_sync(db, Some(emitter), &id, "manual_goal_change").await;
    super::get_goal(db, &id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::service::conversation_service;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_folder};
    use crate::group_chat::{authority, test_prompt_room};
    use crate::models::agent::AgentType;

    #[tokio::test]
    async fn todo_policy_defaults_and_dual_reads() {
        let data = tempfile::tempdir().unwrap();
        let db = fresh_in_memory_db().await;
        let chat = conversation_service::create_chat(
            &db.conn,
            seed_folder(&db, data.path().to_str().unwrap()).await,
            AgentType::Codex,
            None,
            None,
        )
        .await
        .unwrap();
        let old = resolve_conversation(&db.conn, chat.id, None).await.unwrap();
        assert!(!old.enabled);
        assert_eq!(old.effect, TodoPolicyEffect::Sync);
        set_enabled(&db.conn, &EventEmitter::Noop, true)
            .await
            .unwrap();
        let new = resolve_conversation(&db.conn, chat.id, None).await.unwrap();
        assert_eq!(new.mode, TodoTrackingPolicy::Off);
        assert!(new.can_add_message);
        let legacy = state::ActiveModel {
            conversation_id: Set(chat.id),
            tracking_enabled: Set(true),
            updated_at: Set(Utc::now()),
            ..Default::default()
        }
        .insert(&db.conn)
        .await
        .unwrap();
        assert_eq!(
            resolve_conversation(&db.conn, chat.id, Some(&legacy))
                .await
                .unwrap()
                .effect,
            TodoPolicyEffect::Sync
        );
        let mut explicit: state::ActiveModel = legacy.into();
        explicit.policy = Set(Some("off".into()));
        explicit.policy_origin = Set(Some("user".into()));
        let explicit = explicit.update(&db.conn).await.unwrap();
        assert_eq!(
            resolve_conversation(&db.conn, chat.id, Some(&explicit))
                .await
                .unwrap()
                .effect,
            TodoPolicyEffect::Off
        );
    }

    #[tokio::test]
    async fn todo_policy_group_default_requires_real_project_and_explicit_opt_in() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let project = temp.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, project.to_str().unwrap()).await;
        let group = test_prompt_room(&data, Some(folder), Some(&project));
        let folderless = test_prompt_room(&data, None, None);
        authority::ensure(&db.conn, &data).await.unwrap();
        set_enabled(&db.conn, &EventEmitter::Noop, true)
            .await
            .unwrap();
        let room = authority::room(&db.conn, &group.id).await.unwrap();
        let lead = authority::open_member(&db.conn, &data, &room, &room.lead)
            .await
            .unwrap();
        let member = authority::open_member(&db.conn, &data, &room, &room.members[0])
            .await
            .unwrap();
        let off = get_room_policy(&db.conn, &room.id).await.unwrap();
        assert!(off.can_track);
        assert_eq!(off.mode, TodoTrackingPolicy::Off);
        let no_project = get_room_policy(&db.conn, &folderless.id).await.unwrap();
        assert!(!no_project.can_track);
        assert!(no_project.can_add_message);
        assert_eq!(no_project.owner_folder_id, None);
        set_room_policy(
            &db.conn,
            &EventEmitter::Noop,
            SetTodoRoomPolicyRequest {
                room_id: room.id,
                mode: TodoTrackingPolicy::Track,
                goal_id: None,
            },
        )
        .await
        .unwrap();
        let policy = resolve_conversation(&db.conn, lead.conversation_id, None)
            .await
            .unwrap();
        assert_eq!(policy.mode, TodoTrackingPolicy::Inherit);
        assert_eq!(policy.effect, TodoPolicyEffect::Sync);
        assert_eq!(policy.owner_folder_id, Some(folder));
        let policy = resolve_conversation(&db.conn, member.conversation_id, None)
            .await
            .unwrap();
        assert_eq!(policy.effect, TodoPolicyEffect::Suggest);
        assert!(!policy.can_track);
    }

    #[tokio::test]
    async fn todo_suggestion_keeps_its_admitted_effect_and_adopts_once_public() {
        use crate::db::service::todo_service::{
            build_turn_injection, commit_conversation_turn_todo, resolve_suggestion,
        };

        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let project = temp.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, project.to_str().unwrap()).await;
        let room = test_prompt_room(&data, Some(folder), Some(&project));
        authority::ensure(&db.conn, &data).await.unwrap();
        set_enabled(&db.conn, &EventEmitter::Noop, true)
            .await
            .unwrap();
        let room = authority::room(&db.conn, &room.id).await.unwrap();
        let binding = authority::open_member(&db.conn, &data, &room, &room.members[0])
            .await
            .unwrap();
        let original = super::super::create_goal(
            &db,
            &data,
            serde_json::from_value(serde_json::json!({
                "title":"Original", "folderId":folder,
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        set_room_policy(
            &db.conn,
            &EventEmitter::Noop,
            SetTodoRoomPolicyRequest {
                room_id: room.id.clone(),
                mode: TodoTrackingPolicy::Inherit,
                goal_id: Some(Some(original.id.clone())),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            sync::configure_turn_tracking(&db.conn, None, binding.conversation_id, None, 1)
                .await
                .unwrap(),
            Some(true)
        );
        let now = Utc::now().to_rfc3339();
        db.conn
            .execute(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO room_run(room_id,run_id,generation,cycle_root_id,created_at)
             VALUES (?,'run',1,'run',?)",
                [room.id.clone().into(), now.clone().into()],
            ))
            .await
            .unwrap();
        db.conn.execute(Statement::from_sql_and_values(DbBackend::Sqlite,
            "INSERT INTO room_delivery_receipt(receipt_id,room_id,run_id,round_no,target_member_id,request_id,request_hash,origin,status,binding_rev,binding_id,session_epoch,turn_key,created_at,updated_at)
             VALUES ('receipt',?,'run',1,?,'request','hash','user_direct','running',?,?,?,'turn',?,?)",
            [room.id.clone().into(), binding.member_id.clone().into(), room.binding_rev.into(), binding.binding_id.into(),
                binding.session_epoch.into(), now.clone().into(), now.clone().into()]
        )).await.unwrap();
        let (_, meta) =
            build_turn_injection(&db.conn, binding.conversation_id, "turn".into(), None, None)
                .await
                .unwrap()
                .unwrap();
        let proposed = r#"<codeg-todo>{"relation":"continue","summary":"Rename","ops":[{"op":"update_goal","title":"Improved"}]}</codeg-todo>"#;
        set_enabled(&db.conn, &EventEmitter::Noop, false)
            .await
            .unwrap();
        assert!(
            commit_conversation_turn_todo(&db.conn, &meta, Some(proposed))
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            commit_conversation_turn_todo(&db.conn, &meta, Some(proposed))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            require_goal(&db.conn, &original.id).await.unwrap().title,
            "Original"
        );
        assert!(
            super::super::suggestion::list(&db.conn, Some(&original.id), None)
                .await
                .unwrap()
                .is_empty()
        );
        db.conn.execute(Statement::from_sql_and_values(DbBackend::Sqlite,
            "INSERT INTO group_chat_message(message_id,room_id,run_id,round_no,seq,visibility,sender_kind,member_id,kind,body_md,source_conversation_id,source_turn_key,idempotency_key,request_hash,created_at)
             VALUES ('message',?,'run',1,1,'public','member',?,'chat','A visible proposal',?,'turn','message','hash',?)",
            [room.id.clone().into(), binding.member_id.into(), binding.conversation_id.into(), now.into()]
        )).await.unwrap();
        let suggestions = super::super::suggestion::list(&db.conn, Some(&original.id), None)
            .await
            .unwrap();
        assert_eq!(suggestions.len(), 1);
        set_enabled(&db.conn, &EventEmitter::Noop, true)
            .await
            .unwrap();
        let id = &suggestions[0].id;
        assert_eq!(
            resolve_suggestion(&db.conn, &EventEmitter::Noop, id, true, None)
                .await
                .unwrap()
                .status,
            "adopted"
        );
        let updated = require_goal(&db.conn, &original.id).await.unwrap();
        assert_eq!(updated.title, "Improved");
        resolve_suggestion(&db.conn, &EventEmitter::Noop, id, true, None)
            .await
            .unwrap();
        assert_eq!(
            require_goal(&db.conn, &original.id)
                .await
                .unwrap()
                .write_version,
            updated.write_version
        );
    }
}
