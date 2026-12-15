use std::collections::BTreeSet;

use chrono::Utc;
use sea_orm::{
    sea_query::{Expr, OnConflict},
    ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, ExprTrait,
    QueryFilter, QueryOrder, QuerySelect, Statement, TransactionTrait,
};
use serde::{Deserialize, Serialize};

use crate::db::{
    entities::{
        automation, automation_run, conversation, group_chat_message as message,
        group_chat_room_state as room_state, personal_agent,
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
    TodoConversationPolicy, TodoGoalDetail, TodoPolicyEffect,
    TodoTrackingPolicy,
};
use crate::web::event_bridge::{emit_event, EventEmitter};

use super::{require_goal, save_goal, sync};

// A conversation can have other goal links for provenance. Only a deliberate
// selection in the assistant UI grants read-only prompt and header visibility.
pub(super) const ASSISTANT_SELECTION: &str = "assistant_selection";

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

pub async fn resolve_conversation(
    db: &impl ConnectionTrait,
    cid: i32,
    old: Option<&state::Model>,
) -> Result<TodoConversationPolicy, DbError> {
    let mut policy = TodoConversationPolicy {
        enabled: true,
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
    // An assistant-created worker is not a regular auto-tracked conversation.
    // Explicitly dispatched work keeps its own policy; it cannot pin the assistant's header.
    if personal || (!dispatched && row.source.as_deref() == Some(conversation::SOURCE_PERSONAL_AGENT)) {
        policy.can_add_message = true;
        let active = sea_orm::sea_query::Query::select()
            .column(goal::Column::Id)
            .from(goal::Entity)
            .and_where(
                Expr::col((goal::Entity, goal::Column::Id))
                    .equals((link::Entity, link::Column::GoalId)),
            )
            .and_where(goal::Column::Status.eq("active"))
            .to_owned();
        policy.active_goal_id = link::Entity::find()
            .filter(link::Column::ConversationId.eq(cid))
            .filter(link::Column::Role.eq(ASSISTANT_SELECTION))
            .filter(Expr::exists(active))
            .select_only()
            .column(link::Column::GoalId)
            .into_tuple::<String>()
            .one(db)
            .await?;
        if policy.active_goal_id.is_some() {
            policy.origin = ASSISTANT_SELECTION.into();
            policy.effect = TodoPolicyEffect::Reference;
        }
        return Ok(policy);
    }
    let ordinary = ordinary_conversation(&row);
    policy.can_add_message = ordinary;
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

pub async fn get_room_policy(
    db: &impl ConnectionTrait,
    id: &str,
) -> Result<TodoConversationPolicy, DbError> {
    let (ids, room) = load_room(db, id)
        .await?
        .ok_or_else(|| DbError::NotFound("Group chat room".into()))?;
    resolve_room(db, &ids, &room, true, None).await
}

#[codeg_macros::boxed_async]
pub async fn set_room_policy(
    db: &DatabaseConnection,
    emitter: &EventEmitter,
    req: SetTodoRoomPolicyRequest,
) -> Result<TodoConversationPolicy, DbError> {
    let tx = db.begin().await?;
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
        serde_json::json!({ "roomId": room.id }),
    );
    Ok(result)
}

/// Freeze the explicitly selected goal on the same transaction as dispatch linkage.
pub async fn mark_dispatch_tracking(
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
pub async fn group_turn_can_use_todo(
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
    db.query_one_raw(Statement::from_sql_and_values(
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

pub async fn room_dispatch_for_turn(
    db: &impl ConnectionTrait,
    cid: i32,
    turn_key: &str,
) -> Result<Option<(String, Option<i32>)>, DbError> {
    let row = db.query_one_raw(Statement::from_sql_and_values(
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

#[codeg_macros::boxed_async]
pub async fn assign_goals(
    db: &AppDatabase,
    emitter: &EventEmitter,
    req: AssignTodoGoalsRequest,
) -> Result<Vec<TodoGoalDetail>, DbError> {
    let ids: BTreeSet<_> = req.goal_ids.into_iter().collect();
    if ids.is_empty() || ids.len() > 100 {
        return Err(DbError::Validation("Select 1 to 100 TODO goals".into()));
    }
    let tx = db.conn.begin().await?;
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

#[codeg_macros::boxed_async]
pub async fn add_message(
    db: &AppDatabase,
    emitter: &EventEmitter,
    req: AddTodoMessageRequest,
) -> Result<TodoGoalDetail, DbError> {
    let tx = db.conn.begin().await?;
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
            // Saving a message creates a TODO, not a reference for the assistant.
            (row.body, None, None)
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
            let link_source = conversation.kind != conversation::ConversationKind::Personal;
            (req.text.unwrap_or_default(), link_source.then_some(cid), None)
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
    use crate::models::agent::AgentType;

    #[tokio::test]
    async fn personal_goal_reference_stays_in_its_conversation_and_prompt() {
        use crate::db::test_helpers::seed_conversation;

        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let folder = seed_folder(&db, dir.path().to_str().unwrap()).await;
        let regular = seed_conversation(&db, folder, AgentType::Codex).await;
        let first = seed_conversation(&db, folder, AgentType::Codex).await;
        let second = seed_conversation(&db, folder, AgentType::Codex).await;
        for cid in [first, second] {
            conversation::ActiveModel {
                id: Set(cid),
                kind: Set(conversation::ConversationKind::Personal),
                ..Default::default()
            }
            .update(&db.conn)
            .await
            .unwrap();
        }
        // A retired opt-out must not disable explicit binding or auto-bind history.
        app_metadata_service::upsert_value(&db.conn, "todo_policy_v2", "false")
            .await
            .unwrap();
        let goal = super::super::create_goal(
            &db,
            dir.path(),
            serde_json::from_value(serde_json::json!({
                "title": "Review rental decision", "descriptionMd": "Budget",
                "subgoalsMd": "- [x] Verify", "folderId": folder,
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        sync::ensure_link(&db.conn, regular, &goal.id, true)
            .await
            .unwrap();

        for cid in [first, second] {
            let ctx = sync::get_conversation_context(&db.conn, cid).await.unwrap();
            assert!(ctx.policy.can_add_message);
            assert_eq!(ctx.policy.effect, TodoPolicyEffect::Off);
            assert!(ctx.active_goal_id.is_none());
            assert!(ctx.linked_goals.is_empty());
            assert!(sync::build_personal_todo_reference(&db.conn, cid)
                .await
                .unwrap()
                .is_none());
        }

        // Saving a message is not consent to sharing the new goal with this assistant.
        let saved = add_message(
            &db,
            &EventEmitter::Noop,
            AddTodoMessageRequest {
                conversation_id: Some(first),
                text: Some("Saved for later".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(saved.linked_conversation_ids.is_empty());

        // An automatic/historical link must not be promoted to a reference.
        sync::ensure_link(&db.conn, first, &goal.id, false)
            .await
            .unwrap();
        let ctx = sync::get_conversation_context(&db.conn, first).await.unwrap();
        assert_eq!(ctx.policy.effect, TodoPolicyEffect::Off);
        assert!(ctx.active_goal_id.is_none());
        assert!(sync::build_personal_todo_reference(&db.conn, first).await.unwrap().is_none());
        let select = crate::models::todo::LinkConversationGoalRequest {
            conversation_id: first,
            goal_id: goal.id.clone(),
            set_active: Some(true),
        };
        let mut implicit = select.clone();
        implicit.set_active = None;
        assert!(sync::link_conversation_goal(&db.conn, implicit, None).await.is_err());
        let ctx = sync::link_conversation_goal(&db.conn, select.clone(), None).await.unwrap();
        let version = require_goal(&db.conn, &goal.id).await.unwrap().write_version;
        sync::link_conversation_goal(&db.conn, select.clone(), None).await.unwrap();
        assert_eq!(require_goal(&db.conn, &goal.id).await.unwrap().write_version, version);
        assert_eq!(ctx.policy.origin, "assistant_selection");
        assert_eq!(ctx.policy.effect, TodoPolicyEffect::Reference);
        assert!(!ctx.tracking_enabled && !ctx.eligible);
        assert_eq!(ctx.active_goal_id.as_ref(), Some(&goal.id));
        assert!(sync::build_personal_todo_reference(&db.conn, first)
            .await
            .unwrap()
            .unwrap()
            .contains(&goal.title));

        // A stale selection by itself is not proof of membership.
        state::ActiveModel {
            conversation_id: Set(second),
            tracking_enabled: Set(false),
            active_goal_id: Set(Some(goal.id.clone())),
            updated_at: Set(Utc::now()),
            ..Default::default()
        }
        .insert(&db.conn)
        .await
        .unwrap();
        let ctx = sync::get_conversation_context(&db.conn, second)
            .await
            .unwrap();
        assert!(ctx.active_goal_id.is_none());
        assert!(ctx.linked_goals.is_empty());
        assert!(sync::build_personal_todo_reference(&db.conn, second)
            .await
            .unwrap()
            .is_none());

        // Unlinking must neither delete the goal nor pick another linked goal.
        sync::ensure_link(&db.conn, first, &saved.id, false).await.unwrap();
        let ctx = sync::unlink_conversation_goal(
            &db.conn,
            crate::models::todo::UnlinkConversationGoalRequest {
                conversation_id: first,
                goal_id: goal.id.clone(),
            },
            None,
        ).await.unwrap();
        assert!(ctx.active_goal_id.is_none());
        assert!(sync::build_personal_todo_reference(&db.conn, first).await.unwrap().is_none());
        sync::link_conversation_goal(&db.conn, select.clone(), None).await.unwrap();
        goal::ActiveModel {
            id: Set(goal.id),
            status: Set("done".into()),
            ..Default::default()
        }
        .update(&db.conn)
        .await
        .unwrap();
        let ctx = sync::get_conversation_context(&db.conn, first)
            .await
            .unwrap();
        assert_eq!(ctx.policy.effect, TodoPolicyEffect::Off);
        assert!(ctx.active_goal_id.is_none());
        assert_eq!(ctx.linked_goals.len(), 2);
        assert!(sync::link_conversation_goal(&db.conn, select.clone(), None).await.is_err());
        assert!(sync::build_personal_todo_reference(&db.conn, first)
            .await
            .unwrap()
            .is_none());
        // Replacing an inactive target leaves no fallback if the old one reopens.
        let replacement = crate::models::todo::LinkConversationGoalRequest {
            goal_id: saved.id.clone(),
            ..select.clone()
        };
        let ctx = sync::link_conversation_goal(&db.conn, replacement, None).await.unwrap();
        assert_eq!(ctx.active_goal_id.as_ref(), Some(&saved.id));
        goal::ActiveModel {
            id: Set(select.goal_id),
            status: Set("active".into()),
            ..Default::default()
        }.update(&db.conn).await.unwrap();
        let ctx = sync::unlink_conversation_goal(
            &db.conn,
            crate::models::todo::UnlinkConversationGoalRequest { conversation_id: first, goal_id: saved.id },
            None,
        ).await.unwrap();
        assert!(ctx.active_goal_id.is_none());
        assert!(sync::build_personal_todo_reference(&db.conn, first).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn todo_policy_ignores_retired_release_flag_and_preserves_user_choices() {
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
        for saved in [None, Some("false"), Some("true")] {
            if let Some(saved) = saved {
                app_metadata_service::upsert_value(&db.conn, "todo_policy_v2", saved).await.unwrap();
            }
            let policy = resolve_conversation(&db.conn, chat.id, None).await.unwrap();
            assert!(policy.enabled, "stale release setting {saved:?}");
            assert_eq!(policy.effect, TodoPolicyEffect::Off);
        }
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
}
