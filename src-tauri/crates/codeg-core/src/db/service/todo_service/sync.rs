use std::collections::{HashMap, HashSet};

use chrono::Utc;
use sea_orm::ExprTrait;
use sea_orm::{sea_query::{Expr, OnConflict}, ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, TransactionTrait};
use serde::{Deserialize, Serialize};

use crate::db::entities::{conversation, folder, todo_attachment, todo_conversation_state as state, todo_conversation_turn_event as event, todo_conversation_turn_receipt as receipt, todo_goal as goal, todo_goal_conversation as link, todo_goal_tombstone as tombstone};
use crate::db::error::DbError;
use crate::db::AppDatabase;
use crate::models::todo::*;
use crate::todo_sync::{self, FrozenTodoTurnPolicy, PendingTodoTurnMeta};
use crate::web::event_bridge::{emit_event, EventEmitter};
use super::{audit, goal_write_error, markdown, policy, save_goal, subgoals, suggestion};

mod undo;
pub use undo::undo_conversation_turn_event;

fn json<T: Serialize>(value: &T) -> Result<String, DbError> {
    serde_json::to_string(value).map_err(|e| DbError::Validation(e.to_string()))
}
pub(super) fn parse_locked_fields(raw: &str) -> Vec<String> {
    serde_json::from_str(raw).unwrap_or_else(|_| vec!["title".into(), "description_md".into(), "subgoals_md".into(), "status".into()])
}
fn summary(row: &goal::Model, ids: Vec<i32>) -> TodoGoalSummary {
    TodoGoalSummary { id: row.id.clone(), title: row.title.clone(), description_md: row.description_md.clone(), subgoals_md: row.subgoals_md.clone(), status: row.status.clone(), folder_id: row.folder_id, origin: row.origin.clone(), locked_fields: parse_locked_fields(&row.locked_fields_json), rev: row.rev, write_version: row.write_version, linked_conversation_ids: ids }
}
fn item(row: event::Model, title: Option<String>) -> TodoConversationTurnEventItem {
    let signature = audit::signature(&row);
    let before = serde_json::from_str::<BeforeSnapshot>(&row.before_snapshot_json).ok();
    let before_snapshot = before.as_ref().map(BeforeSnapshot::review_view);
    let after_snapshot = row.after_snapshot_json.as_deref().and_then(|raw| serde_json::from_str::<TodoAuditSnapshot>(raw).ok());
    let context_omitted = row.context_omitted_json.as_deref().and_then(|raw| serde_json::from_str(raw).ok());
    let skipped_locked: Vec<String> = serde_json::from_str(&row.skipped_locked_json).unwrap_or_default();
    let frozen_goal = row.goal_id_snapshot.as_ref().or(row.goal_id.as_ref()).and_then(|id| {
        after_snapshot.as_ref()?.goals.iter().find(|snapshot| snapshot.id == *id)
    });
    let risk_flags = audit_risks(before.as_ref(), after_snapshot.as_ref(), &row, context_omitted.is_some(), !skipped_locked.is_empty());
    TodoConversationTurnEventItem {
        id: row.id, conversation_id: row.conversation_id, conversation_title: None,
        turn_key: row.turn_key, goal_id: row.goal_id, goal_title: frozen_goal.map(|goal| goal.title.clone()).or(title),
        relation: row.relation, source: row.source, summary: row.summary,
        ops: serde_json::from_str(&row.ops_json).unwrap_or_default(), skipped_locked,
        omitted_count: row.omitted_count, reverted_at: row.reverted_at, created_at: row.created_at,
        schema_version: row.schema_version, before_snapshot, context_omitted,
        skipped_locked_preview: row.skipped_locked_preview_json.as_deref().and_then(|raw| serde_json::from_str(raw).ok()).unwrap_or_default(),
        source_turn_key: row.source_turn_key, review_state: TodoReviewState::from_stored(&row.review_state),
        reviewed_at: row.reviewed_at, reviewed_by: row.reviewed_by, review_signature: row.review_signature,
        signature, goal_id_snapshot: row.goal_id_snapshot, folder_id: frozen_goal.and_then(|goal| goal.folder_id),
        folder_name: None, room_id: None, after_snapshot, risk_flags,
    }
}

fn audit_risks(
    before: Option<&BeforeSnapshot>,
    after: Option<&TodoAuditSnapshot>,
    row: &event::Model,
    omitted: bool,
    locked: bool,
) -> Vec<TodoAuditRisk> {
    use TodoAuditRisk::*;
    let mut flags = Vec::new();
    if after.is_some_and(|after| {
        after.goals.iter().any(|new| {
            let old = before.and_then(|snapshot| snapshot.touched_goals.iter().find(|old| old.id == new.id));
            if let Some(old) = old {
                (old.status == "done") != (new.status == "done")
            } else {
                new.status == "done" && after.created_goal_ids.contains(&new.id)
            }
        })
    }) {
        flags.push(CompletedOrReopened);
    }
    if before.is_some_and(|before| before.previous_active_goal_id.is_some()
        && before.previous_active_goal_id != before.after_active_goal_id) {
        flags.push(SwitchedPrimaryGoal);
    }
    if let Some(expected) = before.and_then(|snapshot| snapshot.owner_folder_id) {
        if after.is_some_and(|snapshot| snapshot.goals.iter().any(|goal| {
            goal.folder_id.is_some_and(|actual| actual != expected)
        })) {
            flags.push(PossibleWrongProject);
        }
    }
    if locked { flags.push(LockedSkipped); }
    if omitted || row.omitted_count > 0 { flags.push(VersionConflictOrOmitted); }
    flags
}
fn emit(emitter: Option<&EventEmitter>, cid: i32, active: Option<String>, event_id: Option<String>) {
    if let Some(emitter) = emitter { emit_event(emitter, "todo://conversation-sync", TodoConversationSyncEventPayload { conversation_id: cid, active_goal_id: active, event_id, reason: None }); }
}
pub fn emit_turn_sync_status(emitter: &EventEmitter, conversation_id: i32, reason: &str) {
    emit_event(emitter, "todo://conversation-sync", TodoConversationSyncEventPayload {
        conversation_id, active_goal_id: None, event_id: None, reason: Some(reason.to_owned()),
    });
}
pub async fn linked_goal_conversation_ids(db: &AppDatabase, goal_id: &str) -> Result<Vec<i32>, DbError> {
    Ok(link::Entity::find().filter(link::Column::GoalId.eq(goal_id)).all(&db.conn).await?
        .into_iter().map(|row| row.conversation_id).collect())
}
pub fn emit_goal_changed_sync_for_conversations(emitter: Option<&EventEmitter>, goal_id: &str, reason: &str, conversation_ids: &[i32]) {
    let Some(emitter) = emitter else { return; };
    for &conversation_id in conversation_ids.iter().chain(conversation_ids.is_empty().then_some(&0)) {
        emit_event(emitter, "todo://conversation-sync", TodoConversationSyncEventPayload {
            conversation_id, active_goal_id: Some(goal_id.to_owned()), event_id: None, reason: Some(reason.to_owned()),
        });
    }
}
#[codeg_macros::boxed_async]
pub async fn emit_goal_changed_sync(db: &AppDatabase, emitter: Option<&EventEmitter>, goal_id: &str, reason: &str) {
    match linked_goal_conversation_ids(db, goal_id).await {
        Ok(ids) => emit_goal_changed_sync_for_conversations(emitter, goal_id, reason, &ids),
        Err(error) => tracing::warn!(target: "codeg_lib::db::service::todo_service::sync", goal_id, error = %error, "TODO goal sync lookup failed"),
    }
}
pub async fn is_conversation_todo_eligible<C: ConnectionTrait>(db: &C, conversation_id: i32) -> Result<bool, DbError> {
    let state = state::Entity::find_by_id(conversation_id).one(db).await?;
    Ok(policy::resolve_conversation(db, conversation_id, state.as_ref()).await?.can_track)
}
async fn linked_rows<C: ConnectionTrait>(db: &C, cid: i32) -> Result<Vec<goal::Model>, DbError> {
    let links = link::Entity::find().filter(link::Column::ConversationId.eq(cid)).order_by_asc(link::Column::CreatedAt).all(db).await?;
    if links.is_empty() { return Ok(Vec::new()); }
    let goal_ids: Vec<String> = links.iter().map(|l| l.goal_id.clone()).collect();
    let mut goals: HashMap<_, _> = goal::Entity::find()
        .filter(goal::Column::Id.is_in(goal_ids))
        .all(db).await?.into_iter().map(|row| (row.id.clone(), row)).collect();
    Ok(links.into_iter().filter_map(|l| goals.remove(&l.goal_id)).collect())
}

pub(super) async fn conversation_ids_by_goal<C: ConnectionTrait>(db: &C, ids: &[String]) -> Result<HashMap<String, Vec<i32>>, DbError> {
    let mut linked: HashMap<_, Vec<_>> = HashMap::new();
    if ids.is_empty() { return Ok(linked); }
    for row in link::Entity::find().filter(link::Column::GoalId.is_in(ids.iter().cloned())).all(db).await? {
        linked.entry(row.goal_id).or_default().push(row.conversation_id);
    }
    Ok(linked)
}

async fn fill_event_metadata<C: ConnectionTrait>(db: &C, events: &mut [TodoConversationTurnEventItem]) -> Result<(), DbError> {
    if events.is_empty() { return Ok(()); }
    let ids = events.iter().filter_map(|e| e.goal_id.clone()).collect::<HashSet<_>>();
    let live: HashMap<_, _> = if ids.is_empty() { HashMap::new() } else {
        goal::Entity::find().select_only()
            .columns([goal::Column::Id, goal::Column::Title, goal::Column::FolderId])
            .filter(goal::Column::Id.is_in(ids)).into_tuple::<(String, String, Option<i32>)>().all(db).await?
            .into_iter().map(|(id, title, folder)| (id, (title, folder))).collect()
    };
    let deleted_ids = events.iter().filter(|e| e.goal_id.is_none() && e.goal_title.is_none())
        .filter_map(|e| e.goal_id_snapshot.as_deref()).collect::<HashSet<_>>();
    let deleted: HashMap<_, _> = if deleted_ids.is_empty() { HashMap::new() } else {
        tombstone::Entity::find().select_only()
            .columns([tombstone::Column::GoalId, tombstone::Column::Title, tombstone::Column::FolderId])
            .filter(tombstone::Column::GoalId.is_in(deleted_ids))
            .filter(tombstone::Column::ExpiresAt.gt(Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)))
            .into_tuple::<(String, String, Option<i32>)>().all(db).await?
            .into_iter().map(|(id, title, folder)| (id, (title, folder))).collect()
    };
    let ids = events.iter().map(|e| e.conversation_id).collect::<HashSet<_>>();
    let conversations: HashMap<_, _> = conversation::Entity::find().select_only()
        .columns([conversation::Column::Id, conversation::Column::Title, conversation::Column::GroupRoomId, conversation::Column::FolderId])
        .filter(conversation::Column::Id.is_in(ids))
        .into_tuple::<(i32, Option<String>, Option<String>, i32)>().all(db).await?
        .into_iter().map(|(id, title, room, folder)| (id, (title, room, folder))).collect();
    let folder_ids = events.iter().filter_map(|ev| ev.folder_id)
        .chain(live.values().chain(deleted.values()).filter_map(|(_, folder)| *folder))
        .chain(conversations.values().map(|(_, _, folder)| *folder)).collect::<HashSet<_>>();
    let folders: HashMap<i32, String> = if folder_ids.is_empty() { HashMap::new() } else {
        folder::Entity::find().select_only().columns([folder::Column::Id, folder::Column::Name])
            .filter(folder::Column::Kind.eq(folder::FolderKind::Regular)).filter(folder::Column::Id.is_in(folder_ids))
            .into_tuple().all(db).await?.into_iter().collect()
    };
    for ev in events {
        let known = ev.goal_id.as_ref().and_then(|id| live.get(id))
            .or_else(|| ev.goal_id_snapshot.as_ref().and_then(|id| deleted.get(id)));
        let frozen_goal = ev.goal_id_snapshot.as_ref().or(ev.goal_id.as_ref()).and_then(|id| {
            ev.after_snapshot.as_ref()?.goals.iter().find(|goal| goal.id == *id)
        });
        if let Some((title, goal_folder)) = known {
            ev.goal_title.get_or_insert_with(|| title.clone());
            if frozen_goal.is_none() { ev.folder_id = *goal_folder; }
        }
        if let Some((title, room, folder)) = conversations.get(&ev.conversation_id) {
            ev.conversation_title = title.clone();
            ev.room_id = room.clone();
            if frozen_goal.is_none() && known.is_none() && folders.contains_key(folder) { ev.folder_id = Some(*folder); }
        }
        ev.folder_name = ev.folder_id.and_then(|id| folders.get(&id).cloned());
    }
    Ok(())
}

#[codeg_macros::boxed_async]
pub async fn list_turn_events(db: &DatabaseConnection, query: Option<TodoTurnEventListQuery>) -> Result<Vec<TodoConversationTurnEventItem>, DbError> {
    list_turn_events_filtered(db, query, |_| std::future::ready(Ok(true))).await
}

pub async fn list_turn_events_filtered<E, F>(
    db: &DatabaseConnection,
    query: Option<TodoTurnEventListQuery>,
    mut authorize: impl FnMut(i32) -> F,
) -> Result<Vec<TodoConversationTurnEventItem>, E>
where
    E: From<DbError>,
    F: std::future::Future<Output = Result<bool, E>>,
{
    let query = query.unwrap_or_default();
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    let mut select = event::Entity::find().order_by_desc(event::Column::CreatedAt).order_by_desc(event::Column::Id);
    if let Some(gid) = query.goal_id.as_deref().map(str::trim).filter(|id| !id.is_empty()) {
        // Guard legacy malformed JSON before asking SQLite to expand the operations.
        let op_match = sea_orm::sea_query::Expr::cust_with_values(
            "EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid(ops_json) THEN ops_json ELSE '[]' END) AS op WHERE CASE WHEN op.type = 'object' THEN json_extract(op.value, '$.goalId') END = ?)",
            [gid.to_owned()],
        );
        select = select.filter(sea_orm::Condition::any().add(event::Column::GoalId.eq(gid)).add(event::Column::GoalIdSnapshot.eq(gid)).add(op_match));
    }
    let mut cursor = query.before_created_at.zip(query.before_id);
    let mut decisions = HashMap::new();
    let mut events = Vec::new();
    // Read bounded batches and fill the requested page with visible events.
    while events.len() < limit as usize {
        let mut batch = select.clone();
        if let Some((time, id)) = cursor.take() {
            batch = batch.filter(sea_orm::Condition::any()
                .add(event::Column::CreatedAt.lt(time))
                .add(sea_orm::Condition::all().add(event::Column::CreatedAt.eq(time)).add(event::Column::Id.lt(id))));
        }
        let rows = batch.limit(limit).all(db).await.map_err(DbError::from)?;
        cursor = rows.last().map(|row| (row.created_at, row.id.clone()));
        let exhausted = rows.len() < limit as usize;
        for row in rows {
            let allowed = match decisions.entry(row.conversation_id) {
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
                std::collections::hash_map::Entry::Vacant(entry) =>
                    *entry.insert(authorize(row.conversation_id).await?),
            };
            if allowed {
                events.push(item(row, None));
                if events.len() == limit as usize { break; }
            }
        }
        if exhausted { break; }
    }
    fill_event_metadata(db, &mut events).await?;
    Ok(events)
}

#[codeg_macros::boxed_async]
pub async fn get_conversation_context(db: &DatabaseConnection, conversation_id: i32) -> Result<TodoConversationContext, DbError> {
    let txn = db.begin().await?;
    let (context, _) = read_conversation_context(&txn, conversation_id, true).await?;
    txn.commit().await?;
    Ok(context)
}

async fn read_conversation_context<C: ConnectionTrait>(db: &C, conversation_id: i32, include_events: bool) -> Result<(TodoConversationContext, i64), DbError> {
    let state_row = state::Entity::find_by_id(conversation_id).one(db).await?;
    let policy = policy::resolve_conversation(db, conversation_id, state_row.as_ref()).await?;
    let eligible = policy.can_track;
    let lineage_epoch = state_row.as_ref().map_or(1, |r| r.lineage_epoch);
    let mut rows = linked_rows(db, conversation_id).await?;
    if let Some(id) = policy.active_goal_id.as_deref().filter(|id| !rows.iter().any(|r| r.id == *id)) {
        if let Some(row) = goal::Entity::find_by_id(id).one(db).await? {
            rows.push(row);
        }
    }
    let goal_ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
    let mut ids = conversation_ids_by_goal(db, &goal_ids).await?;
    let linked_goals = rows.iter().map(|row| summary(row, ids.remove(&row.id).unwrap_or_default())).collect();
    let mut recent_events = Vec::new();
    if include_events {
        recent_events = event::Entity::find().filter(event::Column::ConversationId.eq(conversation_id))
            // Diagnostic receipts are reviewable in the audit, while the
            // conversation context lists the turn's TODO writes.
            .filter(event::Column::Source.ne("system"))
            .order_by_desc(event::Column::CreatedAt).order_by_desc(event::Column::Id)
            .limit(20).all(db).await?.into_iter().map(|r| item(r, None)).collect();
        fill_event_metadata(db, &mut recent_events).await?;
    }
    let tracking_enabled = matches!(policy.effect, TodoPolicyEffect::Sync | TodoPolicyEffect::Suggest);
    Ok((TodoConversationContext {
        conversation_id, eligible, tracking_enabled, active_goal_id: policy.active_goal_id.clone(),
        linked_goals, recent_events, policy,
    }, lineage_epoch))
}
#[codeg_macros::boxed_async]
pub async fn update_conversation_state(db: &DatabaseConnection, req: UpdateConversationTodoStateRequest, emitter: Option<&EventEmitter>) -> Result<TodoConversationContext, DbError> {
    let txn = db.begin().await?;
    let cid = req.conversation_id;
    let active = save_conversation_state(&txn, req).await?;
    txn.commit().await?;
    emit(emitter, cid, active, None);
    get_conversation_context(db, cid).await
}

async fn save_conversation_state<C: ConnectionTrait>(db: &C, req: UpdateConversationTodoStateRequest) -> Result<Option<String>, DbError> {
    let old = state::Entity::find_by_id(req.conversation_id).one(db).await?;
    let policy = policy::resolve_conversation(db, req.conversation_id, old.as_ref()).await?;
    if !policy.can_track { return Err(DbError::Validation("Conversation is not eligible for TODO tracking".into())); }
    let active = req.active_goal_id.unwrap_or_else(|| old.as_ref().and_then(|r| r.active_goal_id.clone()));
    if let Some(id) = &active {
        if link::Entity::find().filter(link::Column::ConversationId.eq(req.conversation_id)).filter(link::Column::GoalId.eq(id.clone())).one(db).await?.is_none() {
            return Err(DbError::Validation("Active goal must be linked to this conversation".into()));
        }
    }
    let tracking = req.tracking_enabled.unwrap_or(policy.mode != TodoTrackingPolicy::Off);
    if let Some(old) = old {
        let mut m: state::ActiveModel = old.into();
        m.active_goal_id = Set(active.clone());
        if req.tracking_enabled.is_some() {
            m.tracking_enabled = Set(tracking);
            m.policy = Set(Some(TodoTrackingPolicy::from_tracking(tracking).as_str().into()));
            m.policy_origin = Set(Some("user".into()));
        }
        m.owner_folder_id = Set(policy.owner_folder_id);
        m.owner_source = Set(Some(policy.owner_source.as_str().into()));
        m.updated_at = Set(Utc::now());
        m.update(db).await?;
    } else {
        state::ActiveModel {
            conversation_id: Set(req.conversation_id),
            tracking_enabled: Set(tracking),
            active_goal_id: Set(active.clone()),
            policy: Set(if req.tracking_enabled.is_some() {
                Some(TodoTrackingPolicy::from_tracking(tracking).as_str().into())
            } else {
                Some(policy.mode.as_str().into())
            }),
            policy_origin: Set(Some(if req.tracking_enabled.is_some() { "user" } else { &policy.origin }.into())),
            owner_folder_id: Set(policy.owner_folder_id),
            owner_source: Set(Some(policy.owner_source.as_str().into())),
            updated_at: Set(Utc::now()),
            ..Default::default()
        }.insert(db).await?;
    }
    Ok(active)
}

async fn bump_goal_for_link<C: ConnectionTrait>(db: &C, id: &str) -> Result<(), DbError> {
    goal::Entity::update_many().filter(goal::Column::Id.eq(id))
        .col_expr(goal::Column::WriteVersion, Expr::col(goal::Column::WriteVersion).add(1))
        .exec(db).await.map_err(|error| goal_write_error(error, id))?;
    Ok(())
}

pub async fn ensure_link<C: ConnectionTrait>(db: &C, cid: i32, goal_id: &str, primary: bool) -> Result<Option<CreatedLinkSnapshot>, DbError> {
    if link::Entity::find().filter(link::Column::ConversationId.eq(cid)).filter(link::Column::GoalId.eq(goal_id)).one(db).await?.is_some() { return Ok(None); }
    let now = Utc::now();
    let id = uuid::Uuid::new_v4().to_string();
    link::ActiveModel { id: Set(id.clone()), goal_id: Set(goal_id.into()), conversation_id: Set(cid), role: Set(if primary { "primary" } else { "participant" }.into()), created_at: Set(now), updated_at: Set(now) }.insert(db).await.map_err(|error| goal_write_error(error, goal_id))?;
    bump_goal_for_link(db, goal_id).await?;
    Ok(Some(CreatedLinkSnapshot::Exact { goal_id: goal_id.into(), conversation_id: cid, link_id: id }))
}
// Runs under the same SQLite write lock as validation. Never promote a
// historical participant or a dispatch link just because a goal is active.
async fn select_assistant_reference(
    db: &sea_orm::DatabaseTransaction, cid: i32, goal_id: &str,
) -> Result<(), DbError> {
    let selected = link::Entity::find()
        .filter(link::Column::ConversationId.eq(cid))
        .filter(link::Column::Role.eq(policy::ASSISTANT_SELECTION))
        .all(db).await?;
    for prior in selected {
        if prior.goal_id != goal_id {
            link::Entity::delete_by_id(prior.id).exec(db).await?;
            bump_goal_for_link(db, &prior.goal_id).await?;
        }
    }
    let inserted = ensure_link(db, cid, goal_id, false).await?.is_some();
    let updated = link::Entity::update_many()
        .filter(link::Column::ConversationId.eq(cid))
        .filter(link::Column::GoalId.eq(goal_id))
        .filter(link::Column::Role.ne(policy::ASSISTANT_SELECTION))
        .col_expr(link::Column::Role, Expr::value(policy::ASSISTANT_SELECTION))
        .col_expr(link::Column::UpdatedAt, Expr::value(Utc::now()))
        .exec(db).await?;
    if !inserted && updated.rows_affected > 0 {
        bump_goal_for_link(db, goal_id).await?;
    }
    Ok(())
}

#[codeg_macros::boxed_async]
pub async fn link_conversation_goal(db: &DatabaseConnection, req: LinkConversationGoalRequest, emitter: Option<&EventEmitter>) -> Result<TodoConversationContext, DbError> {
    let txn = begin_turn_write(db).await?;
    let cid = req.conversation_id;
    let personal = conversation::Entity::find_by_id(cid)
        .filter(conversation::Column::DeletedAt.is_null())
        .filter(conversation::Column::GroupRoomId.is_null())
        .filter(conversation::Column::Kind.eq(conversation::ConversationKind::Personal))
        .one(&txn).await?.is_some();
    if personal {
        if req.set_active != Some(true) {
            return Err(DbError::Validation("An explicit assistant goal selection is required".into()));
        }
        if goal::Entity::find_by_id(&req.goal_id)
            .filter(goal::Column::Status.eq("active")).one(&txn).await?.is_none()
        {
            return Err(DbError::NotFound("Active TODO goal".into()));
        }
        select_assistant_reference(&txn, cid, &req.goal_id).await?;
        txn.commit().await?;
        let context = get_conversation_context(db, cid).await?;
        emit(emitter, cid, context.active_goal_id.clone(), None);
        return Ok(context);
    }
    if !is_conversation_todo_eligible(&txn, cid).await? { return Err(DbError::Validation("Conversation is not eligible".into())); }
    if goal::Entity::find_by_id(&req.goal_id).one(&txn).await?.is_none() { return Err(DbError::NotFound(format!("TODO goal {}", req.goal_id))); }
    let primary = linked_rows(&txn, cid).await?.is_empty();
    ensure_link(&txn, cid, &req.goal_id, primary).await?;
    if req.set_active.unwrap_or(primary) {
        let inherits_fork_goal = state::Entity::find_by_id(cid).one(&txn).await?
            .is_some_and(|row| row.policy_origin.as_deref() == Some("fork"));
        save_conversation_state(&txn, UpdateConversationTodoStateRequest { conversation_id: cid, tracking_enabled: inherits_fork_goal.then_some(true), active_goal_id: Some(Some(req.goal_id)) }).await?;
    }
    txn.commit().await?;
    let context = get_conversation_context(db, cid).await?;
    emit(emitter, cid, context.active_goal_id.clone(), None);
    Ok(context)
}
#[codeg_macros::boxed_async]
pub async fn unlink_conversation_goal(db: &DatabaseConnection, req: UnlinkConversationGoalRequest, emitter: Option<&EventEmitter>) -> Result<TodoConversationContext, DbError> {
    let txn = db.begin().await?;
    let removed = link::Entity::delete_many().filter(link::Column::ConversationId.eq(req.conversation_id)).filter(link::Column::GoalId.eq(req.goal_id.clone())).exec(&txn).await.map_err(|error| goal_write_error(error, &req.goal_id))?;
    if removed.rows_affected > 0 { bump_goal_for_link(&txn, &req.goal_id).await?; }
    if let Some(old) = state::Entity::find_by_id(req.conversation_id).one(&txn).await? {
        if old.active_goal_id.as_deref() == Some(&req.goal_id) { let mut m: state::ActiveModel = old.into(); m.active_goal_id = Set(None); m.updated_at = Set(Utc::now()); m.update(&txn).await?; }
    }
    txn.commit().await?;
    let context = get_conversation_context(db, req.conversation_id).await?;
    emit(emitter, req.conversation_id, context.active_goal_id.clone(), None);
    Ok(context)
}
#[cfg(test)]
async fn prepare_conversation_turn_todo_injection(
    db: &DatabaseConnection,
    emitter: Option<&EventEmitter>,
    cid: i32,
    track_todo_goal: Option<bool>,
    turn_key: String,
    first_prompt_title: Option<String>,
    user_prompt_preview: Option<String>,
) -> Result<Option<(String, PendingTodoTurnMeta)>, DbError> {
    let epoch = conversation_lineage_epoch(db, cid).await?;
    if configure_turn_tracking(db, emitter, cid, track_todo_goal, epoch).await? != Some(true) {
        return Ok(None);
    }
    build_turn_injection(db, cid, turn_key, first_prompt_title, user_prompt_preview).await
}

pub async fn should_wait_for_turn_tracking(
    db: &DatabaseConnection,
    cid: i32,
    requested: Option<bool>,
) -> Result<bool, DbError> {
    if requested == Some(false) { return Ok(false); }
    let state = state::Entity::find_by_id(cid).one(db).await?;
    let policy = policy::resolve_conversation(db, cid, state.as_ref()).await?;
    Ok(matches!(policy.effect, TodoPolicyEffect::Sync | TodoPolicyEffect::Suggest)
        || requested == Some(true) && policy.can_track)
}

pub async fn conversation_lineage_epoch<C: ConnectionTrait>(db: &C, cid: i32) -> Result<i64, DbError> {
    Ok(state::Entity::find_by_id(cid).one(db).await?.map_or(1, |row| row.lineage_epoch))
}

/// A missing request inherits the current setting. A missing result means
/// this turn belongs to an ineligible conversation or a superseded lineage.
pub async fn configure_turn_tracking<C: ConnectionTrait>(
    db: &C,
    emitter: Option<&EventEmitter>,
    cid: i32,
    track_todo_goal: Option<bool>,
    lineage_epoch: i64,
) -> Result<Option<bool>, DbError> {
    let old = state::Entity::find_by_id(cid).one(db).await?;
    let policy = policy::resolve_conversation(db, cid, old.as_ref()).await?;
    if policy.effect == TodoPolicyEffect::Reference { return Ok(Some(true)); }
    if !policy.can_track && policy.effect != TodoPolicyEffect::Suggest { return Ok(None); }
    let requested = track_todo_goal.filter(|_| policy.can_track);
    let tracking = requested.unwrap_or(matches!(policy.effect, TodoPolicyEffect::Sync | TodoPolicyEffect::Suggest));
    let mode = requested.map(TodoTrackingPolicy::from_tracking)
        .or(Some(policy.mode));
    match old {
        Some(existing) if existing.lineage_epoch != lineage_epoch => return Ok(None),
        Some(existing) if requested.is_some()
            && (existing.tracking_enabled != tracking || existing.policy_origin.as_deref() != Some("user")
                || existing.policy.as_deref() != mode.map(TodoTrackingPolicy::as_str)) =>
        {
            let updated = state::Entity::update_many()
                .filter(state::Column::ConversationId.eq(cid))
                .filter(state::Column::LineageEpoch.eq(lineage_epoch))
                .col_expr(state::Column::TrackingEnabled, Expr::value(tracking))
                .col_expr(state::Column::Policy, Expr::value(mode.map(TodoTrackingPolicy::as_str)))
                .col_expr(state::Column::PolicyOrigin, Expr::value("user"))
                .col_expr(state::Column::UpdatedAt, Expr::value(Utc::now()))
                .exec(db).await?;
            if updated.rows_affected == 0 { return Ok(None); }
            emit(emitter, cid, existing.active_goal_id, None);
        }
        None => {
            if lineage_epoch != 1 { return Ok(None); }
            let inserted = state::Entity::insert(state::ActiveModel {
                conversation_id: Set(cid),
                tracking_enabled: Set(tracking),
                policy: Set(mode.map(|mode| mode.as_str().into())),
                policy_origin: Set(Some(if requested.is_some() { "user" } else { &policy.origin }.into())),
                owner_folder_id: Set(policy.owner_folder_id),
                owner_source: Set(Some(policy.owner_source.as_str().into())),
                updated_at: Set(Utc::now()),
                ..Default::default()
            }).on_conflict(OnConflict::column(state::Column::ConversationId).do_nothing().to_owned())
                .exec_without_returning(db).await?;
            if inserted == 0 { return Ok(None); }
            if !tracking { emit(emitter, cid, None, None); }
        }
        _ => {}
    }
    Ok(Some(tracking))
}

pub async fn build_turn_injection(
    db: &DatabaseConnection,
    cid: i32,
    turn_key: String,
    first_prompt_title: Option<String>,
    user_prompt_preview: Option<String>,
) -> Result<Option<(String, PendingTodoTurnMeta)>, DbError> {
    let txn = db.begin().await?;
    let injection = build_turn_injection_in(&txn, cid, turn_key, first_prompt_title, user_prompt_preview).await?;
    txn.commit().await?;
    Ok(injection)
}

pub async fn build_turn_injection_in(
    txn: &impl ConnectionTrait,
    cid: i32,
    turn_key: String,
    first_prompt_title: Option<String>,
    user_prompt_preview: Option<String>,
) -> Result<Option<(String, PendingTodoTurnMeta)>, DbError> {
    let (context, lineage_epoch) = read_conversation_context(txn, cid, false).await?;
    let reference_only = context.policy.effect == TodoPolicyEffect::Reference;
    let Some(conversation) = conversation::Entity::find_by_id(cid).one(txn).await? else { return Ok(None); };
    let dispatch = if conversation.group_room_id.is_some() {
        let Some(request_id) = policy::room_turn_request_id(txn, cid, &turn_key).await? else {
            return Ok(None);
        };
        let dispatch = policy::room_dispatch_for_turn(txn, cid, &turn_key).await?;
        if dispatch.is_none() && request_id.starts_with(super::dispatch::DISPATCH_REF_PREFIX) {
            return Ok(None);
        }
        dispatch
    } else { None };
    if dispatch.is_none() && !reference_only && !context.tracking_enabled { return Ok(None); }
    let suggestion_only = if dispatch.is_some() { !context.policy.can_track } else { context.policy.effect == TodoPolicyEffect::Suggest };
    let mut linked = context.linked_goals;
    let active = if let Some((id, _)) = &dispatch {
        let Some(goal) = goal::Entity::find_by_id(id).one(txn).await? else { return Ok(None); };
        linked.clear();
        Some(summary(&goal, Vec::new()))
    } else {
        context.active_goal_id.as_ref().and_then(|id| linked.iter().position(|g| &g.id == id)).map(|idx| linked.remove(idx))
    };
    let folder_id = if reference_only || dispatch.is_some() { None } else { context.policy.owner_folder_id };
    let mut recent = Vec::new();
    if let Some(folder_id) = folder_id {
        for row in goal::Entity::find().filter(goal::Column::FolderId.eq(folder_id)).filter(goal::Column::Status.ne("archived")).order_by_desc(goal::Column::UpdatedAt).limit(12).all(txn).await? {
            recent.push(summary(&row, vec![]));
        }
    }
    let ids = if !reference_only {
        match &active {
            Some(goal) => subgoals::active_identities(txn, &goal.id, &goal.subgoals_md).await?,
            None => Vec::new(),
        }
    } else { Vec::new() };
    let (suffix, refs) = if reference_only {
        let Some(goal) = &active else { return Ok(None); };
        todo_sync::build_todo_reference_suffix(goal)
    } else {
        todo_sync::build_budgeted_todo_prompt_suffix(active.as_ref(), &linked, &recent, &ids)
    };
    Ok(Some((
        suffix,
        PendingTodoTurnMeta {
            conversation_id: cid,
            lineage_epoch,
            turn_key,
            first_prompt_title,
            user_prompt_preview,
            goal_ref_map: refs.goal_ref_map,
            subgoal_ref_map: refs.subgoal_ref_map,
            legacy_subgoal_ref_map: refs.legacy_subgoal_ref_map,
            subgoal_title_map: refs.subgoal_title_map,
            omitted_count: refs.omitted_count,
            reference_only,
            suggestion_only,
            web_data_dir: None,
            frozen_active_goal_id: active.as_ref().map(|goal| goal.id.clone()),
            frozen_active_goal_version: active.as_ref().map(|goal| goal.write_version),
            frozen_policy: Some(FrozenTodoTurnPolicy {
                effect: if reference_only { TodoPolicyEffect::Reference }
                    else if suggestion_only { TodoPolicyEffect::Suggest }
                    else { TodoPolicyEffect::Sync },
                owner_folder_id: dispatch.as_ref().map_or(folder_id, |(_, folder)| *folder),
                room_dispatch: dispatch.is_some(),
                room_id: conversation.group_room_id,
            }),
        },
    )))
}

pub async fn build_personal_todo_reference(db: &DatabaseConnection, cid: i32) -> Result<Option<String>, DbError> {
    let txn = db.begin().await?;
    let Some(row) = conversation::Entity::find_by_id(cid).filter(conversation::Column::DeletedAt.is_null()).one(&txn).await? else { return Ok(None); };
    if row.group_room_id.is_some() || (row.kind != conversation::ConversationKind::Personal
        && row.source.as_deref() != Some(conversation::SOURCE_PERSONAL_AGENT)) { return Ok(None); }
    let (context, _) = read_conversation_context(&txn, cid, false).await?;
    if context.policy.effect != TodoPolicyEffect::Reference
        || context.policy.origin != policy::ASSISTANT_SELECTION {
        return Ok(None);
    }
    let Some(active) = context.active_goal_id.as_ref().and_then(|id| context.linked_goals.iter().find(|goal| &goal.id == id)) else { return Ok(None); };
    let (suffix, _) = todo_sync::build_todo_reference_suffix(active);
    txn.commit().await?;
    Ok(Some(suffix))
}

pub async fn mark_conversation_turn_skipped(db: &DatabaseConnection, conversation_id: i32, turn_key: &str, lineage_epoch: i64) -> Result<(), DbError> {
    mark_conversation_turn_omitted(db, conversation_id, turn_key, lineage_epoch, TodoContextOmission::TrackingDisabled, true).await.map(|_| ())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TodoContextOmission {
    TrackingDisabled,
    ContextUnavailable,
    PreviousTurnFailed,
    TimedOut,
}

impl TodoContextOmission {
    fn receipt(self) -> (&'static str, &'static str) {
        match self {
            Self::TrackingDisabled => ("skipped", "tracking_disabled"),
            Self::ContextUnavailable => ("failed", "context_unavailable"),
            Self::PreviousTurnFailed => ("failed", "previous_turn_failed"),
            Self::TimedOut => ("timeout", "context_wait_500ms"),
        }
    }
}

// Completion and the timeout receipt can run concurrently. In WAL mode
// a deferred reader cannot promote a stale snapshot to a writer. Take
// the SQLite writer slot before reading state, as persist_enable does,
// without changing any row or holding the lock while parsing the reply.
async fn begin_turn_write(db: &DatabaseConnection) -> Result<sea_orm::DatabaseTransaction, DbError> {
    let txn = db.begin().await?;
    txn.execute_unprepared(
        "UPDATE todo_conversation_state SET tracking_enabled = tracking_enabled WHERE 0",
    )
    .await?;
    Ok(txn)
}

pub async fn mark_conversation_turn_omitted(db: &DatabaseConnection, conversation_id: i32, turn_key: &str, lineage_epoch: i64, cause: TodoContextOmission, advance: bool) -> Result<Option<CommittedTodoTurn>, DbError> {
    let txn = begin_turn_write(db).await?;
    if cause == TodoContextOmission::TrackingDisabled && !is_conversation_todo_eligible(&txn, conversation_id).await? { return Ok(None); }
    let current = state::Entity::find_by_id(conversation_id).one(&txn).await?;
    if current.as_ref().map_or(1, |row| row.lineage_epoch) != lineage_epoch
        || (cause == TodoContextOmission::TrackingDisabled && current.as_ref().is_some_and(|row| row.policy_origin.as_deref() == Some("fork")))
        || (current.is_none() && conversation::Entity::find_by_id(conversation_id).one(&txn).await?.is_none()) {
        return Ok(None);
    }
    let meta = PendingTodoTurnMeta { conversation_id, lineage_epoch, turn_key: turn_key.to_owned(), ..Default::default() };
    let (outcome, reason) = cause.receipt();
    let inserted = insert_turn_receipt(&txn, &meta, outcome, Some(reason)).await?;
    let audit = if inserted && cause != TodoContextOmission::TrackingDisabled {
        Some(record_turn_diagnostic(&txn, &meta, current.as_ref(), reason).await?)
    } else { None };
    if advance && (inserted || cause == TodoContextOmission::TimedOut) {
        state::Entity::update_many().filter(state::Column::ConversationId.eq(conversation_id))
            .filter(state::Column::LineageEpoch.eq(lineage_epoch))
            .filter(state::Column::LastSyncedTurnKey.is_null())
            .col_expr(state::Column::LastSyncedTurnKey, Expr::value(format!("skipped:{turn_key}")))
            .col_expr(state::Column::UpdatedAt, Expr::value(Utc::now()))
            .exec(&txn).await?;
    }
    txn.commit().await?;
    Ok(audit)
}

pub async fn mark_conversation_turn_failed(db: &DatabaseConnection, meta: &PendingTodoTurnMeta, reason: &str) -> Result<Option<CommittedTodoTurn>, DbError> {
    let txn = begin_turn_write(db).await?;
    let current = state::Entity::find_by_id(meta.conversation_id).one(&txn).await?;
    let audit = if current.as_ref().is_some_and(|row| row.lineage_epoch == meta.lineage_epoch)
        // The shared insert keeps the first outcome, including context_wait_500ms.
        && insert_turn_receipt(&txn, meta, "failed", Some(reason)).await? {
        Some(record_turn_diagnostic(&txn, meta, current.as_ref(), reason).await?)
    } else { None };
    txn.commit().await?;
    Ok(audit)
}

pub(super) async fn insert_turn_receipt<C: ConnectionTrait>(db: &C, meta: &PendingTodoTurnMeta, outcome: &str, reason: Option<&str>) -> Result<bool, DbError> {
    let inserted = receipt::Entity::insert(receipt::ActiveModel {
        conversation_id: Set(meta.conversation_id),
        turn_key: Set(meta.turn_key.clone()),
        lineage_epoch: Set(meta.lineage_epoch),
        outcome: Set(Some(outcome.to_owned())),
        reason: Set(reason.map(str::to_owned)),
        omitted_count: Set(meta.omitted_count),
        subgoal_map_json: Set(meta.subgoal_ref_map.as_ref().map(json).transpose()?),
    }).on_conflict(OnConflict::columns([receipt::Column::ConversationId, receipt::Column::TurnKey])
        .do_nothing().to_owned()).exec_without_returning(db).await?;
    Ok(inserted != 0)
}

/// Called within the transaction that re-points the current row and preserves
/// its former session. Link IDs ride with history so undo still owns them.
pub async fn fork_conversation_todo<C: ConnectionTrait>(db: &C, cid: i32, sibling: i32) -> Result<(), sea_orm::DbErr> {
    let previous = state::Entity::find_by_id(cid).one(db).await?;
    let next_epoch = previous.as_ref().map_or(1, |row| row.lineage_epoch)
        .checked_add(1).ok_or_else(|| sea_orm::DbErr::Custom("TODO lineage exhausted".into()))?;
    if let Some(previous) = previous {
        state::ActiveModel {
            conversation_id: Set(sibling),
            tracking_enabled: Set(previous.tracking_enabled),
            active_goal_id: Set(previous.active_goal_id),
            last_synced_turn_key: Set(previous.last_synced_turn_key),
            lineage_epoch: Set(previous.lineage_epoch),
            policy: Set(previous.policy),
            policy_origin: Set(previous.policy_origin),
            owner_folder_id: Set(previous.owner_folder_id),
            owner_source: Set(previous.owner_source),
            updated_at: Set(previous.updated_at),
        }.insert(db).await?;
    }
    event::Entity::update_many().filter(event::Column::ConversationId.eq(cid))
        .col_expr(event::Column::ConversationId, Expr::value(sibling)).exec(db).await?;
    receipt::Entity::update_many().filter(receipt::Column::ConversationId.eq(cid))
        .col_expr(receipt::Column::ConversationId, Expr::value(sibling)).exec(db).await?;
    link::Entity::update_many().filter(link::Column::ConversationId.eq(cid))
        .col_expr(link::Column::ConversationId, Expr::value(sibling)).exec(db).await?;
    state::Entity::insert(state::ActiveModel {
        conversation_id: Set(cid),
        tracking_enabled: Set(false),
        active_goal_id: Set(None),
        last_synced_turn_key: Set(None),
        lineage_epoch: Set(next_epoch),
        policy: Set(Some("off".into())),
        policy_origin: Set(Some("fork".into())),
        owner_folder_id: Set(None),
        owner_source: Set(None),
        updated_at: Set(Utc::now()),
    }).on_conflict(OnConflict::column(state::Column::ConversationId).update_columns([
        state::Column::TrackingEnabled, state::Column::ActiveGoalId, state::Column::LastSyncedTurnKey,
        state::Column::LineageEpoch, state::Column::Policy, state::Column::PolicyOrigin,
        state::Column::OwnerFolderId, state::Column::OwnerSource, state::Column::UpdatedAt,
    ]).to_owned()).exec_without_returning(db).await?;
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BeforeGoalSnapshot { id: String, title: String, description_md: String, subgoals_md: String, status: String, locked_fields_json: String, #[serde(default)] before_rev: Option<i32>, after_rev: i32, #[serde(default)] priority: Option<String>, #[serde(default)] folder_id: Option<i32> }
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CreatedGoalSnapshot { goal_id: String, final_turn_rev: i32 }
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct BeforeSnapshot { previous_active_goal_id: Option<String>, after_active_goal_id: Option<String>, touched_goals: Vec<BeforeGoalSnapshot>, created_goals: Vec<CreatedGoalSnapshot>, created_links: Vec<CreatedLinkSnapshot>, #[serde(default)] owner_folder_id: Option<i32> }

impl BeforeGoalSnapshot {
    fn restore(&self, row: goal::Model) -> goal::ActiveModel {
        let mut goal: goal::ActiveModel = row.into();
        goal.title = Set(self.title.clone());
        goal.description_md = Set(self.description_md.clone());
        goal.subgoals_md = Set(self.subgoals_md.clone());
        goal.status = Set(self.status.clone());
        goal.locked_fields_json = Set(self.locked_fields_json.clone());
        goal.rev = Set(self.before_rev.unwrap_or_else(|| self.after_rev.saturating_sub(1)));
        goal.updated_at = Set(Utc::now());
        goal
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CreatedLinkSnapshot {
    Exact { goal_id: String, conversation_id: i32, link_id: String },
    Legacy(String, i32),
}

impl CreatedLinkSnapshot {
    fn goal_id(&self) -> &str {
        match self {
            Self::Exact { goal_id, .. } | Self::Legacy(goal_id, _) => goal_id,
        }
    }

    fn owns(&self, live: &link::Model, event: &event::Model) -> bool {
        // A fork moves the exact link with its event. The event row is the
        // current owner; the snapshot's conversation ID is historical.
        event.conversation_id == live.conversation_id && self.goal_id() == live.goal_id && match self {
            Self::Exact { link_id, .. } => live.id == *link_id,
            // A tie cannot establish which operation created the live row.
            Self::Legacy(..) => live.created_at < event.created_at,
        }
    }
}

impl BeforeSnapshot {
    fn goal_ids(&self) -> impl Iterator<Item = &str> {
        self.touched_goals.iter().map(|goal| goal.id.as_str())
            .chain(self.created_goals.iter().map(|goal| goal.goal_id.as_str()))
            .chain(self.created_links.iter().map(CreatedLinkSnapshot::goal_id))
    }

    fn review_view(&self) -> TodoAuditSnapshot {
        TodoAuditSnapshot {
            active_goal_id: self.previous_active_goal_id.clone(),
            goals: self.touched_goals.iter().map(|goal| TodoAuditGoalSnapshot {
                id: goal.id.clone(), title: goal.title.clone(), description_md: goal.description_md.clone(),
                subgoals_md: goal.subgoals_md.clone(), status: goal.status.clone(),
                locked_fields: parse_locked_fields(&goal.locked_fields_json), priority: goal.priority.clone(),
                folder_id: goal.folder_id, ..Default::default()
            }).collect(),
            created_goal_ids: self.created_goals.iter().map(|goal| goal.goal_id.clone()).collect(),
        }
    }
}

type UndoVersions = HashMap<String, i64>;
fn snapshot_goal(snapshot: &mut BeforeSnapshot, row: &goal::Model) {
    if snapshot.created_goals.iter().any(|g| g.goal_id == row.id) { return; }
    if !snapshot.touched_goals.iter().any(|g| g.id == row.id) { snapshot.touched_goals.push(BeforeGoalSnapshot { id: row.id.clone(), title: row.title.clone(), description_md: row.description_md.clone(), subgoals_md: row.subgoals_md.clone(), status: row.status.clone(), locked_fields_json: row.locked_fields_json.clone(), before_rev: Some(row.rev), after_rev: row.rev, priority: Some(row.priority.clone()), folder_id: row.folder_id }); }
}

fn locked_preview(goal_id: &str, field: &str, value: &str) -> TodoLockedFieldPreview {
    let bounded = value.char_indices().nth(240).map_or_else(|| value.to_owned(), |(index, _)| {
        format!("{}…", &value[..index])
    });
    TodoLockedFieldPreview { goal_id: goal_id.to_owned(), field: field.to_owned(), value: bounded }
}
fn resolve_goal(reference: Option<&str>, active: &Option<String>, refs: &HashMap<String, String>, linked_ids: &HashSet<String>) -> Option<String> {
    let Some(reference) = reference.map(str::trim).filter(|r| !r.is_empty()) else { return active.clone(); };
    refs.get(reference).cloned().or_else(|| linked_ids.contains(reference).then(|| reference.to_owned()))
}
fn trim_title(text: &str) -> String { text.trim().chars().take(24).collect::<String>().trim().to_owned() }
fn spawn_markdown(db: &DatabaseConnection, ids: HashSet<String>, emitter: Option<&EventEmitter>, web_data_dir: Option<std::path::PathBuf>) {
    if ids.is_empty() { return; }
    let db = db.clone();
    let emitter = emitter.cloned();
    tokio::spawn(async move {
        for id in ids {
            markdown::publish_best_effort(&db, &id, emitter.as_ref(), web_data_dir.as_deref()).await;
        }
    });
}

pub enum CommittedTodoTurn {
    Goal {
        event: Box<TodoConversationTurnEventItem>,
        changed: HashSet<String>,
        web_data_dir: Option<std::path::PathBuf>,
    },
    Suggestion(TodoSuggestion),
}

impl CommittedTodoTurn {
    pub fn after_commit(self, db: &DatabaseConnection, emitter: &EventEmitter) {
        match self {
            Self::Goal { event, changed, web_data_dir } => {
                emit(Some(emitter), event.conversation_id, event.goal_id, Some(event.id));
                spawn_markdown(db, changed, Some(emitter), web_data_dir);
            }
            Self::Suggestion(row) => suggestion::emit(emitter, &row),
        }
    }
}

async fn record_turn_diagnostic(
    txn: &sea_orm::DatabaseTransaction,
    meta: &PendingTodoTurnMeta,
    state: Option<&state::Model>,
    reason: &str,
) -> Result<CommittedTodoTurn, DbError> {
    let active = state.and_then(|row| row.active_goal_id.clone());
    let before = BeforeSnapshot {
        previous_active_goal_id: active.clone(), after_active_goal_id: active.clone(),
        owner_folder_id: state.and_then(|row| row.owner_folder_id), ..Default::default()
    };
    let after = TodoAuditSnapshot { active_goal_id: active.clone(), ..Default::default() };
    let row = event::ActiveModel {
        id: Set(uuid::Uuid::new_v4().to_string()), conversation_id: Set(meta.conversation_id),
        lineage_epoch: Set(meta.lineage_epoch), turn_key: Set(meta.turn_key.clone()),
        source_turn_key: Set(Some(meta.turn_key.clone())), goal_id: Set(active.clone()),
        goal_id_snapshot: Set(active), schema_version: Set(audit::AUDIT_VERSION),
        review_state: Set(TodoReviewState::Pending.as_str().into()),
        relation: Set("none".into()), source: Set("system".into()),
        before_snapshot_json: Set(json(&before)?), after_snapshot_json: Set(Some(json(&after)?)),
        context_omitted_json: Set(Some(json(&TodoAuditOmission { reason: reason.into(), count: meta.omitted_count })?)),
        omitted_count: Set(meta.omitted_count), created_at: Set(Utc::now()),
        ..Default::default()
    }.insert(txn).await?;
    Ok(CommittedTodoTurn::Goal { event: Box::new(item(row, None)), changed: HashSet::new(), web_data_dir: None })
}

#[cfg(test)]
async fn apply_conversation_turn_todo_sync(db: &DatabaseConnection, meta: PendingTodoTurnMeta, assistant_text: Option<&str>, emitter: &EventEmitter) -> Result<Option<TodoConversationTurnEventItem>, DbError> {
    Ok(commit_conversation_turn_todo(db, &meta, assistant_text).await?.and_then(|committed| {
        let item = match &committed {
            CommittedTodoTurn::Goal { event, .. } => Some(event.as_ref().clone()),
            CommittedTodoTurn::Suggestion(_) => None,
        };
        committed.after_commit(db, emitter);
        item
    }))
}

pub async fn commit_conversation_turn_todo(db: &DatabaseConnection, meta: &PendingTodoTurnMeta, assistant_text: Option<&str>) -> Result<Option<CommittedTodoTurn>, DbError> {
    // A malformed or quoted control block is not an ordinary untagged first turn.
    let patch = assistant_text.and_then(todo_sync::extract_codeg_todo_block);
    let allow_fallback = !assistant_text.is_some_and(todo_sync::has_todo_marker);
    let txn = begin_turn_write(db).await?;
    let result = commit_turn_in(&txn, meta, patch, false, allow_fallback).await?;
    txn.commit().await?;
    Ok(result)
}

#[codeg_macros::boxed_async]
pub async fn resolve_suggestion(
    db: &DatabaseConnection, emitter: &EventEmitter, id: &str, adopt: bool,
    web_data_dir: Option<std::path::PathBuf>,
) -> Result<TodoSuggestion, DbError> {
    let txn = db.begin().await?;
    txn.execute_unprepared("UPDATE todo_suggestion SET status = status WHERE 0").await?;
    let row = suggestion::get(&txn, id).await?;
    let event = if adopt && row.status == "pending" {
        let (mut meta, patch) = suggestion::decode(&txn, &row).await?;
        meta.turn_key = format!("suggestion:{}", row.id);
        meta.web_data_dir = web_data_dir.or(meta.web_data_dir);
        let applied = commit_turn_in(&txn, &meta, Some(patch), true, false).await?;
        if !matches!(&applied, Some(CommittedTodoTurn::Goal { event, .. }) if !event.ops.is_empty()) {
            return Err(DbError::TodoVersionConflict(row.goal_id.clone().unwrap_or(id.into())));
        }
        applied
    } else {
        None
    };
    let result = suggestion::resolve_status(&txn, &row, adopt).await?;
    txn.commit().await?;
    if let Some(event) = event { event.after_commit(db, emitter); }
    suggestion::emit(emitter, &result);
    Ok(result)
}

async fn commit_turn_in(
    txn: &sea_orm::DatabaseTransaction,
    meta: &PendingTodoTurnMeta,
    patch: Option<todo_sync::AgentTodoPatch>,
    adopting: bool,
    allow_fallback: bool,
) -> Result<Option<CommittedTodoTurn>, DbError> {
    if meta.reference_only {
        insert_turn_receipt(txn, meta, "skipped", Some("reference_only")).await?;
        return Ok(None);
    }
    let mut state_row = state::Entity::find_by_id(meta.conversation_id).one(txn).await?;
    let Some(conv) = conversation::Entity::find_by_id(meta.conversation_id).one(txn).await? else { return Ok(None); };
    let in_room = conv.group_room_id.is_some();
    if meta.frozen_policy.as_ref().is_some_and(|policy| policy.room_id != conv.group_room_id) {
        return Ok(None);
    }
    let dispatch = if in_room && !adopting
        && meta.frozen_policy.as_ref().is_none_or(|policy| policy.room_dispatch)
    {
        policy::room_dispatch_for_turn(txn, meta.conversation_id, &meta.turn_key).await?
    } else { None };
    if !adopting && meta.frozen_policy.as_ref().is_some_and(|policy| policy.room_dispatch)
        && dispatch.as_ref().map(|(id, _)| id) != meta.frozen_active_goal_id.as_ref()
    {
        return Ok(None);
    }
    if state_row.is_none() && dispatch.is_some() && meta.lineage_epoch == 1 {
        state_row = Some(state::ActiveModel {
            conversation_id: Set(meta.conversation_id),
            tracking_enabled: Set(false),
            policy_origin: Set(Some("room".into())),
            updated_at: Set(Utc::now()),
            ..Default::default()
        }.insert(txn).await?);
    }
    let Some(state_row) = state_row else { return Ok(None); };
    if state_row.lineage_epoch != meta.lineage_epoch { return Ok(None); }
    if event::Entity::find().filter(event::Column::ConversationId.eq(meta.conversation_id)).filter(event::Column::TurnKey.eq(meta.turn_key.clone())).one(txn).await?.is_some() { return Ok(None); }
    // Only a turn admitted with a TODO context has metadata. A later toggle
    // controls future turns and must not discard this queued turn's patch.
    if state_row.last_synced_turn_key.as_deref() == Some(format!("skipped:{}", meta.turn_key).as_str()) { return Ok(None); }
    if state_row.last_synced_turn_key.as_deref() == Some(meta.turn_key.as_str())
        || receipt::Entity::find_by_id((meta.conversation_id, meta.turn_key.clone()))
            .one(txn).await?.is_some() {
        return Ok(None);
    }
    let is_first_synced_turn = state_row.last_synced_turn_key.is_none();
    let access = policy::resolve_conversation(txn, meta.conversation_id, Some(&state_row)).await?;
    let owner_folder = if let Some((_, folder)) = &dispatch { *folder } else { access.owner_folder_id };
    if !adopting && meta.frozen_policy.as_ref().is_some_and(|policy| policy.owner_folder_id != owner_folder) {
        if insert_turn_receipt(txn, meta, "skipped", Some("owner_folder_changed")).await? {
            return Ok(Some(record_turn_diagnostic(txn, meta, Some(&state_row), "owner_folder_changed").await?));
        }
        return Ok(None);
    }
    let effect = meta.frozen_policy.as_ref().map_or_else(
        || if meta.suggestion_only || !access.can_track { TodoPolicyEffect::Suggest } else { access.effect },
        |policy| policy.effect,
    );
    if in_room {
        if !access.can_add_message
            || dispatch.is_none() && !adopting && !matches!(access.effect, TodoPolicyEffect::Sync | TodoPolicyEffect::Suggest)
            || !adopting && !policy::group_turn_can_use_todo(txn, meta.conversation_id, &meta.turn_key).await?
        {
            return Ok(None);
        }
        if !adopting && effect == TodoPolicyEffect::Suggest {
            let Some(member) = policy::room_member(txn, meta.conversation_id).await? else { return Ok(None); };
            if !insert_turn_receipt(txn, meta, "synced", Some("suggestion")).await? { return Ok(None); }
            let proposed = match patch {
                Some(patch) => suggestion::record(txn, member, meta.frozen_active_goal_id.clone(), meta, patch).await?,
                None => None,
            };
            return Ok(proposed.map(CommittedTodoTurn::Suggestion));
        }
        if !adopting && (effect != TodoPolicyEffect::Sync || !access.can_track) { return Ok(None); }
    } else if !access.can_track || adopting {
        return Ok(None);
    }
    if !in_room && (meta.frozen_policy.is_some() || meta.subgoal_ref_map.is_some())
        && state_row.active_goal_id != meta.frozen_active_goal_id
    {
        if insert_turn_receipt(txn, meta, "skipped", Some("active_goal_changed")).await? {
            return Ok(Some(record_turn_diagnostic(txn, meta, Some(&state_row), "active_goal_changed").await?));
        }
        return Ok(None);
    }
    let existing_event_count = event::Entity::find().filter(event::Column::ConversationId.eq(meta.conversation_id))
        .filter(event::Column::Source.ne("system")).count(txn).await?;
    let mut relation = patch.as_ref().map(|p| p.relation.clone()).unwrap_or_else(|| "none".into());
    let mut source = if adopting { "suggestion" } else { "agent" }.to_owned();
    let mut summary_text = patch.as_ref().map(|p| p.summary.clone()).unwrap_or_default();
    let mut active = if in_room || meta.frozen_policy.is_some() { meta.frozen_active_goal_id.clone() } else { state_row.active_goal_id.clone() };
    let mut snapshot = BeforeSnapshot { previous_active_goal_id: state_row.active_goal_id.clone(), owner_folder_id: owner_folder, ..Default::default() };
    let mut changed: HashSet<String> = HashSet::new();
    let mut ops = Vec::new();
    let mut skipped_locked = Vec::new();
    let mut skipped_previews = Vec::new();
    let refs = &meta.goal_ref_map;
    let mut linked_ids: HashSet<String> = link::Entity::find().filter(link::Column::ConversationId.eq(meta.conversation_id)).all(txn).await?.into_iter().map(|row| row.goal_id).collect();
    let mut added_budget = 6;
    let mut created_budget = 2;
    if let Some(patch) = patch {
        for op in patch.ops {
            match op.op.as_str() {
                "create_goal" => {
                    if created_budget == 0 { continue; }
                    let Some(title) = op.title.as_deref().map(trim_title).filter(|s| !s.is_empty()) else { continue; };
                    created_budget -= 1;
                    let now = Utc::now();
                    let id = uuid::Uuid::new_v4().to_string();
                    let mut blocks = Vec::new();
                    todo_sync::append_subgoals(&mut blocks, &id, None, &op.subgoals, &HashMap::new(), &HashMap::new(), &mut added_budget);
                    let row = goal::ActiveModel { id: Set(id.clone()), title: Set(title.clone()), description_md: Set(op.description_md.unwrap_or_default()), subgoals_md: Set(todo_sync::serialize_subgoals_md(&blocks)), status: Set("active".into()), origin: Set("agent".into()), locked_fields_json: Set("[]".into()), rev: Set(1), write_version: Set(1), priority: Set("medium".into()), folder_id: Set(owner_folder), color: Set("#3b82f6".into()), due_date: Set(None), pinned: Set(false), tags_json: Set("[]".into()), md_sync_enabled: Set(false), md_sync_path: Set(None), md_last_synced_at: Set(None), sort_order: Set(0), created_at: Set(now), updated_at: Set(now) }.insert(txn).await?;
                    subgoals::active_identities(txn, &id, &row.subgoals_md).await?;
                    let primary = link::Entity::find().filter(link::Column::ConversationId.eq(meta.conversation_id)).one(txn).await?.is_none();
                    snapshot.created_links.extend(ensure_link(txn, meta.conversation_id, &id, primary).await?);
                    snapshot.created_goals.push(CreatedGoalSnapshot { goal_id: id.clone(), final_turn_rev: row.rev });
                    linked_ids.insert(id.clone());
                    active = Some(id.clone());
                    changed.insert(id.clone());
                    ops.push(TodoTurnOpSummary { op: "create_goal".into(), goal_id: Some(id), goal_title: Some(title), detail: String::new() });
                }
                "switch_goal" => {
                    let Some(id) = resolve_goal(op.goal_ref.as_deref(), &None, refs, &linked_ids) else { continue; };
                    let Some(target) = goal::Entity::find_by_id(id.clone()).one(txn).await? else { continue; };
                    if in_room && target.folder_id.is_some_and(|folder| folder != conv.folder_id) { continue; }
                    if let Some(created) = ensure_link(txn, meta.conversation_id, &id, false).await? { snapshot.created_links.push(created); linked_ids.insert(id.clone()); }
                    if active.as_deref() != Some(&id) { active = Some(id.clone()); }
                    let title = goal::Entity::find_by_id(id.clone()).one(txn).await?.map(|r| r.title);
                    ops.push(TodoTurnOpSummary { op: "switch_goal".into(), goal_id: Some(id), goal_title: title, detail: String::new() });
                }
                "update_goal" | "add_subgoals" | "split_subgoal" | "toggle_subgoal" => {
                    let Some(id) = resolve_goal(op.goal_ref.as_deref(), &active, refs, &linked_ids) else { continue; };
                    let Some(old) = goal::Entity::find_by_id(id.clone()).one(txn).await? else { continue; };
                    if in_room && old.folder_id.is_some_and(|folder| folder != conv.folder_id) { continue; }
                    if !linked_ids.contains(&id)
                        && !(in_room && (adopting || meta.frozen_active_goal_id.as_deref() == Some(id.as_str()))) {
                        continue;
                    }
                    let locked = parse_locked_fields(&old.locked_fields_json);
                    let mut row: goal::ActiveModel = old.clone().into();
                    let mut modified = false;
                    let mut fields = Vec::new();
                    if op.op == "update_goal" {
                        for (field, value) in [("title", op.title), ("description_md", op.description_md), ("status", op.status)] {
                            let Some(value) = value else { continue; };
                            if locked.iter().any(|f| f == field) {
                                skipped_locked.push(format!("{}:{}", id, field));
                                skipped_previews.push(locked_preview(&id, field, &value));
                                continue;
                            }
                            match field {
                                "title" if !value.trim().is_empty() => { let title = value.trim().chars().take(80).collect::<String>(); if old.title != title { row.title = Set(title); fields.push(field); } }
                                "description_md" if old.description_md != value => { row.description_md = Set(value); fields.push(field); }
                                "status" if ["active", "done", "paused"].contains(&value.as_str()) && old.status != value => { row.status = Set(value); fields.push(field); }
                                _ => {}
                            }
                        }
                        modified = !fields.is_empty();
                    } else {
                        if locked.iter().any(|f| f == "subgoals_md") {
                            skipped_locked.push(format!("{}:subgoals_md", id));
                            let value = json(&serde_json::json!({
                                "targetRef": op.target_ref, "parentRef": op.parent_ref,
                                "subgoals": op.subgoals, "checked": op.checked,
                            }))?;
                            skipped_previews.push(locked_preview(&id, "subgoals_md", &value));
                            continue;
                        }
                        let mut blocks = todo_sync::parse_subgoals_md(&old.subgoals_md);
                        if let Some(refs) = &meta.subgoal_ref_map {
                            let reference = if op.op == "add_subgoals" { op.parent_ref.as_deref() } else { op.target_ref.as_deref() };
                            let index = if let Some(reference) = reference {
                                let Some(frozen) = refs.get(reference).filter(|frozen| frozen.goal_id == id) else { continue; };
                                let identities = subgoals::active_identities(txn, &id, &old.subgoals_md).await?;
                                let Some(task) = identities.into_iter().find(|task| task.id == frozen.subgoal_id) else { continue; };
                                let Some((index, _)) = blocks.iter().enumerate().filter(|(_, block)| matches!(block, todo_sync::SubgoalBlock::Task { .. })).nth(task.ordinal as usize) else { continue; };
                                Some(index)
                            } else if op.op == "add_subgoals" { None } else { continue; };
                            modified = if op.op == "toggle_subgoal" {
                                index.zip(op.checked).is_some_and(|(index, checked)| todo_sync::toggle_subgoal_at(&mut blocks, index, checked))
                            } else {
                                todo_sync::append_subgoals_at(&mut blocks, index, &op.subgoals, &mut added_budget) > 0
                            };
                        } else if op.op == "toggle_subgoal" {
                            if let (Some(reference), Some(checked)) = (op.target_ref.as_deref(), op.checked) { modified = todo_sync::toggle_subgoal(&mut blocks, &id, reference, checked, &meta.legacy_subgoal_ref_map, &meta.subgoal_title_map); }
                        } else if op.op == "split_subgoal" {
                            if let Some(reference) = op.target_ref.as_deref() { modified = todo_sync::split_subgoal(&mut blocks, &id, reference, &op.subgoals, &meta.legacy_subgoal_ref_map, &meta.subgoal_title_map, &mut added_budget) > 0; }
                        } else { modified = todo_sync::append_subgoals(&mut blocks, &id, op.parent_ref.as_deref(), &op.subgoals, &meta.legacy_subgoal_ref_map, &meta.subgoal_title_map, &mut added_budget) > 0; }
                        if modified { row.subgoals_md = Set(todo_sync::serialize_subgoals_md(&blocks)); }
                    }
                    if modified {
                        snapshot_goal(&mut snapshot, &old);
                        row.rev = Set(old.rev + 1); row.updated_at = Set(Utc::now());
                        save_goal(txn, &id, old.write_version, row).await?;
                        if !linked_ids.contains(&id) {
                            snapshot.created_links.extend(ensure_link(txn, meta.conversation_id, &id, false).await?);
                            linked_ids.insert(id.clone());
                        }
                        changed.insert(id.clone());
                        ops.push(TodoTurnOpSummary { op: op.op.clone(), goal_id: Some(id), goal_title: Some(old.title), detail: if fields.is_empty() { op.target_ref.or(op.parent_ref).unwrap_or_default() } else { fields.join(", ") } });
                    }
                }
                _ => {}
            }
        }
    }
    let linked_count = link::Entity::find().filter(link::Column::ConversationId.eq(meta.conversation_id)).count(txn).await?;
    if allow_fallback && active.is_none() && ops.is_empty() && is_first_synced_turn && linked_count == 0 && existing_event_count == 0 {
        let seed = meta.first_prompt_title.as_deref().or(meta.user_prompt_preview.as_deref()).unwrap_or("会话目标");
        let title = trim_title(seed);
        let title = if title.is_empty() { "会话目标".to_owned() } else { title };
        let id = uuid::Uuid::new_v4().to_string(); let now = Utc::now();
        goal::ActiveModel { id: Set(id.clone()), title: Set(title.clone()), description_md: Set(meta.user_prompt_preview.clone().unwrap_or_default()), subgoals_md: Set(String::new()), status: Set("active".into()), origin: Set("system".into()), locked_fields_json: Set("[]".into()), rev: Set(1), write_version: Set(1), priority: Set("medium".into()), folder_id: Set(owner_folder), color: Set("#3b82f6".into()), due_date: Set(None), pinned: Set(false), tags_json: Set("[]".into()), md_sync_enabled: Set(false), md_sync_path: Set(None), md_last_synced_at: Set(None), sort_order: Set(0), created_at: Set(now), updated_at: Set(now) }.insert(txn).await?;
        snapshot.created_links.extend(ensure_link(txn, meta.conversation_id, &id, true).await?);
        snapshot.created_goals.push(CreatedGoalSnapshot { goal_id: id.clone(), final_turn_rev: 1 });
        linked_ids.insert(id.clone());
        active = Some(id.clone()); changed.insert(id.clone());
        relation = "fallback_create".into(); source = "fallback".into(); summary_text = title.clone();
        ops.push(TodoTurnOpSummary { op: "create_goal".into(), goal_id: Some(id), goal_title: Some(title), detail: "Turn 1 fallback".into() });
    }
    if in_room && active.as_ref().is_some_and(|id| !linked_ids.contains(id)) {
        active = state_row.active_goal_id.clone();
    }
    if ops.is_empty() && skipped_locked.is_empty() && active == state_row.active_goal_id && meta.omitted_count == 0 {
        if !insert_turn_receipt(txn, meta, "skipped", Some("no_todo_changes")).await? { return Ok(None); }
        let mut m: state::ActiveModel = state_row.into();
        m.last_synced_turn_key = Set(Some(meta.turn_key.clone()));
        m.updated_at = Set(Utc::now());
        m.update(txn).await?;
        return Ok(None);
    }
    if !insert_turn_receipt(txn, meta, "synced", (meta.omitted_count > 0).then_some("context_truncated")).await? {
        return Err(DbError::Conflict("TODO turn already has a receipt".into()));
    }
    {
        let mut m: state::ActiveModel = state_row.into();
        m.active_goal_id = Set(active.clone());
        if dispatch.is_none() {
            m.owner_folder_id = Set(access.owner_folder_id);
            m.owner_source = Set(Some(access.owner_source.as_str().into()));
        }
        m.last_synced_turn_key = Set(Some(meta.turn_key.clone()));
        m.updated_at = Set(Utc::now());
        m.update(txn).await?;
    }
    snapshot.after_active_goal_id = active.clone();
    let undo_ids = snapshot.goal_ids().map(str::to_owned).collect::<HashSet<_>>();
    let ids = undo_ids.iter().map(String::as_str).chain(active.as_deref())
        .chain(ops.iter().filter_map(|op| op.goal_id.as_deref()))
        .chain(skipped_previews.iter().map(|preview| preview.goal_id.as_str())).collect::<HashSet<_>>();
    let final_goals = if ids.is_empty() { Vec::new() } else {
        goal::Entity::find().filter(goal::Column::Id.is_in(ids)).order_by_asc(goal::Column::Id).all(txn).await?
    };
    let revisions: HashMap<&str, i32> = final_goals.iter().map(|row| (row.id.as_str(), row.rev)).collect();
    for created in &mut snapshot.created_goals {
        if let Some(&rev) = revisions.get(created.goal_id.as_str()) { created.final_turn_rev = rev; }
    }
    for before in &mut snapshot.touched_goals {
        if let Some(&rev) = revisions.get(before.id.as_str()) { before.after_rev = rev; }
    }
    let versions: UndoVersions = final_goals.iter().filter(|row| undo_ids.contains(&row.id))
        .map(|row| (row.id.clone(), row.write_version)).collect();
    let after = TodoAuditSnapshot {
        active_goal_id: active.clone(), goals: audit::capture_goals(txn, &final_goals).await?,
        created_goal_ids: snapshot.created_goals.iter().map(|goal| goal.goal_id.clone()).collect(),
    };
    let omitted = (meta.omitted_count > 0).then(|| TodoAuditOmission { reason: "context_truncated".into(), count: meta.omitted_count });
    let row = event::ActiveModel {
        id: Set(uuid::Uuid::new_v4().to_string()),
        conversation_id: Set(meta.conversation_id),
        turn_key: Set(meta.turn_key.clone()),
        goal_id: Set(active.clone()),
        goal_id_snapshot: Set(active),
        schema_version: Set(audit::AUDIT_VERSION),
        after_snapshot_json: Set(Some(json(&after)?)),
        context_omitted_json: Set(omitted.as_ref().map(json).transpose()?),
        skipped_locked_preview_json: Set((!skipped_previews.is_empty()).then(|| json(&skipped_previews)).transpose()?),
        source_turn_key: Set(Some(meta.turn_key.clone())),
        review_state: Set(TodoReviewState::Pending.as_str().into()),
        relation: Set(relation),
        source: Set(source),
        summary: Set(summary_text),
        ops_json: Set(json(&ops)?),
        skipped_locked_json: Set(json(&skipped_locked)?),
        before_snapshot_json: Set(json(&snapshot)?),
        lineage_epoch: Set(meta.lineage_epoch),
        omitted_count: Set(meta.omitted_count),
        undo_after_versions_json: Set(Some(json(&versions)?)),
        reverted_at: Set(None),
        created_at: Set(Utc::now()),
        ..Default::default()
    }.insert(txn).await?;
    Ok(Some(CommittedTodoTurn::Goal { event: Box::new(item(row, None)), changed, web_data_dir: meta.web_data_dir.clone() }))
}

struct SettledMutations {
    changed: HashSet<String>,
    deleted: HashSet<String>,
    remaining_touched_goals: Vec<BeforeGoalSnapshot>,
    remaining_created_goals: Vec<CreatedGoalSnapshot>,
    remaining_created_links: Vec<CreatedLinkSnapshot>,
}

async fn only_owned_links<C: ConnectionTrait>(db: &C, id: &str, owner: &event::Model, snapshot: &BeforeSnapshot) -> Result<bool, DbError> {
    let links = link::Entity::find().filter(link::Column::GoalId.eq(id)).all(db).await?;
    // Check every surviving link before allowing the goal's cascading delete.
    Ok(links.iter().all(|live| snapshot.created_links.iter().any(|created| created.owns(live, owner))))
}

async fn settle_turn_mutations(db: &sea_orm::DatabaseTransaction, row: &event::Model, snapshot: &BeforeSnapshot) -> Result<SettledMutations, DbError> {
    let cid = row.conversation_id;
    let other_events = event::Entity::find().filter(event::Column::ConversationId.eq(cid)).filter(event::Column::Id.ne(row.id.clone())).filter(event::Column::RevertedAt.is_null()).filter(event::Column::Source.ne("system")).all(db).await?;
    let mut other_referenced_goals = HashSet::new();
    for other in &other_events {
        if let Some(id) = &other.goal_id { other_referenced_goals.insert(id.clone()); }
        if let Ok(ops) = serde_json::from_str::<Vec<TodoTurnOpSummary>>(&other.ops_json) {
            for op in ops { if let Some(id) = op.goal_id { other_referenced_goals.insert(id); } }
        }
        if let Ok(before) = serde_json::from_str::<BeforeSnapshot>(&other.before_snapshot_json) {
            for goal in before.touched_goals { other_referenced_goals.insert(goal.id); }
            for goal in before.created_goals { other_referenced_goals.insert(goal.goal_id); }
            for link in before.created_links { other_referenced_goals.insert(link.goal_id().to_owned()); }
        }
    }
    let mut changed = HashSet::new();
    let mut remaining_touched_goals = Vec::new();
    for before in &snapshot.touched_goals {
        if let Some(current) = goal::Entity::find_by_id(before.id.clone()).one(db).await? {
            // A later manual edit increments rev. Preserve it during undo.
            if current.rev != before.after_rev { remaining_touched_goals.push(before.clone()); continue; }
            save_goal(db, &before.id, current.write_version, before.restore(current)).await?;
            changed.insert(before.id.clone());
        }
    }
    let mut remaining_created_goals = Vec::new();
    let mut deleted = HashSet::new();
    for created in &snapshot.created_goals {
        let id = &created.goal_id;
        if let Some(current) = goal::Entity::find_by_id(id.clone()).one(db).await? {
            let attachment_count = todo_attachment::Entity::find().filter(todo_attachment::Column::GoalId.eq(id.clone())).count(db).await?;
            if current.rev == created.final_turn_rev && attachment_count == 0
                && !other_referenced_goals.contains(id) && only_owned_links(db, id, row, snapshot).await? {
                audit::freeze_deleted_goal(db, &current, None).await?;
                goal::Entity::delete_by_id(id.clone()).exec(db).await.map_err(|error| goal_write_error(error, id))?;
                deleted.insert(id.clone());
            } else {
                remaining_created_goals.push(created.clone());
            }
        }
    }
    let mut remaining_created_links = Vec::new();
    for created in &snapshot.created_links {
        let id = created.goal_id();
        if other_referenced_goals.contains(id) {
            remaining_created_links.push(created.clone());
        } else if let Some(live) = link::Entity::find().filter(link::Column::ConversationId.eq(cid)).filter(link::Column::GoalId.eq(id)).one(db).await? {
            if created.owns(&live, row) {
                link::Entity::delete_by_id(live.id).exec(db).await.map_err(|error| goal_write_error(error, id))?;
                bump_goal_for_link(db, id).await?;
                changed.insert(id.to_owned());
            }
        }
    }
    Ok(SettledMutations { changed, deleted, remaining_touched_goals, remaining_created_goals, remaining_created_links })
}

async fn delete_deferred_reverted_goals(db: &sea_orm::DatabaseTransaction, row: &event::Model, snapshot: &BeforeSnapshot, keep: Option<&str>, deleted: &mut HashSet<String>) -> Result<(), DbError> {
    let cid = row.conversation_id;
    let mut referenced = HashSet::new();
    if let Some(id) = &row.goal_id { referenced.insert(id.clone()); }
    referenced.extend(snapshot.touched_goals.iter().map(|g| g.id.clone()));
    referenced.extend(snapshot.created_links.iter().map(|link| link.goal_id().to_owned()));
    if let Some(id) = keep { referenced.remove(id); }
    let events = event::Entity::find().filter(event::Column::ConversationId.eq(cid)).filter(event::Column::Source.ne("system")).all(db).await?;
    for earlier in events.iter().filter(|e| e.reverted_at.is_some() && e.undo_after_versions_json.is_none() && e.id != row.id) {
        let Ok(before) = serde_json::from_str::<BeforeSnapshot>(&earlier.before_snapshot_json) else { continue; };
        for created in before.created_goals.iter().filter(|g| referenced.contains(&g.goal_id)) {
            let id = &created.goal_id;
            let Some(current) = goal::Entity::find_by_id(id.clone()).one(db).await? else { continue; };
            if current.rev != created.final_turn_rev { continue; }
            if todo_attachment::Entity::find().filter(todo_attachment::Column::GoalId.eq(id.clone())).count(db).await? != 0 { continue; }
            let referenced_by_live_event = events.iter().filter(|e| e.reverted_at.is_none() && e.id != row.id).any(|e| {
                e.goal_id.as_deref() == Some(id.as_str())
                    || serde_json::from_str::<Vec<TodoTurnOpSummary>>(&e.ops_json).map(|ops| ops.iter().any(|op| op.goal_id.as_deref() == Some(id.as_str()))).unwrap_or(true)
                    || serde_json::from_str::<BeforeSnapshot>(&e.before_snapshot_json).map(|snap| snap.goal_ids().any(|goal_id| goal_id == id)).unwrap_or(true)
            });
            if referenced_by_live_event || !only_owned_links(db, id, earlier, &before).await? { continue; }
            audit::freeze_deleted_goal(db, &current, None).await?;
            goal::Entity::delete_by_id(id.clone()).exec(db).await.map_err(|error| goal_write_error(error, id))?;
            deleted.insert(id.clone());
        }
    }
    Ok(())
}

#[codeg_macros::boxed_async]
pub async fn rebind_conversation_turn_event(db: &DatabaseConnection, req: RebindConversationTurnEventRequest, emitter: Option<&EventEmitter>) -> Result<TodoConversationContext, DbError> {
    let txn = db.begin().await?;
    let row = event::Entity::find_by_id(req.event_id.clone()).one(&txn).await?.ok_or_else(|| DbError::NotFound(format!("TODO event {}", req.event_id)))?;
    if row.source == "system" { return Err(DbError::Validation("A TODO diagnostic has no changes to rebind".into())); }
    if row.reverted_at.is_some() { return Err(DbError::Validation("cannot rebind a reverted turn event".into())); }
    if row.goal_id.as_deref() == Some(req.target_goal_id.as_str()) {
        let cid = row.conversation_id;
        txn.rollback().await?;
        return get_conversation_context(db, cid).await;
    }
    let target = goal::Entity::find_by_id(req.target_goal_id.clone()).one(&txn).await?.ok_or_else(|| DbError::NotFound(format!("TODO goal {}", req.target_goal_id)))?;
    let cid = row.conversation_id;
    let mut snapshot: BeforeSnapshot = serde_json::from_str(&row.before_snapshot_json).map_err(|e| DbError::Validation(e.to_string()))?;
    let mut versions = row.undo_after_versions_json.as_deref()
        .and_then(|raw| serde_json::from_str::<UndoVersions>(raw).ok());
    if snapshot.created_goals.iter().any(|created| created.goal_id == req.target_goal_id) {
        return Err(DbError::Validation("cannot rebind to a goal created by the same turn".into()));
    }
    let mut settled = settle_turn_mutations(&txn, &row, &snapshot).await?;
    delete_deferred_reverted_goals(&txn, &row, &snapshot, Some(&req.target_goal_id), &mut settled.deleted).await?;
    snapshot.touched_goals = settled.remaining_touched_goals;
    snapshot.created_goals = settled.remaining_created_goals;
    snapshot.created_links = settled.remaining_created_links;
    if let Some(versions) = &mut versions {
        let remaining = snapshot.goal_ids().collect::<HashSet<_>>();
        versions.retain(|id, _| remaining.contains(id.as_str()));
    }
    if let Some(created_link) = ensure_link(&txn, cid, &req.target_goal_id, false).await? {
        if let Some(std::collections::hash_map::Entry::Vacant(version)) =
            versions.as_mut().map(|versions| versions.entry(req.target_goal_id.clone()))
        {
            // Record the new link's version without refreshing a stale fence.
            version.insert(super::require_goal(&txn, &req.target_goal_id).await?.write_version);
        }
        snapshot.created_links.push(created_link);
    }
    settled.changed.insert(req.target_goal_id.clone());
    snapshot.after_active_goal_id = Some(req.target_goal_id.clone());
    let ops = vec![TodoTurnOpSummary { op: "rebind".into(), goal_id: Some(req.target_goal_id.clone()), goal_title: Some(target.title.clone()), detail: String::new() }];
    let schema_version = row.schema_version;
    let mut m: event::ActiveModel = row.into(); m.goal_id = Set(Some(req.target_goal_id.clone())); m.relation = Set("rebind".into()); m.source = Set("manual".into()); m.summary = Set(format!("Rebound to {}", target.title)); m.before_snapshot_json = Set(json(&snapshot)?); m.ops_json = Set(json(&ops)?); m.skipped_locked_json = Set("[]".into());
    m.goal_id_snapshot = Set(Some(req.target_goal_id.clone()));
    m.skipped_locked_preview_json = Set(None);
    audit::reset_review(&mut m);
    if schema_version == audit::AUDIT_VERSION {
        let ids = snapshot.goal_ids().chain(std::iter::once(req.target_goal_id.as_str())).collect::<HashSet<_>>();
        let rows = goal::Entity::find().filter(goal::Column::Id.is_in(ids)).order_by_asc(goal::Column::Id).all(&txn).await?;
        m.after_snapshot_json = Set(Some(json(&TodoAuditSnapshot {
            active_goal_id: Some(req.target_goal_id.clone()),
            goals: audit::capture_goals(&txn, &rows).await?,
            created_goal_ids: snapshot.created_goals.iter().map(|goal| goal.goal_id.clone()).collect(),
        })?));
    }
    if let Some(versions) = versions { m.undo_after_versions_json = Set(Some(json(&versions)?)); }
    m.update(&txn).await?;
    if let Some(current) = state::Entity::find_by_id(cid).one(&txn).await? { let mut m: state::ActiveModel = current.into(); m.active_goal_id = Set(Some(req.target_goal_id.clone())); m.updated_at = Set(Utc::now()); m.update(&txn).await?; }
    txn.commit().await?;
    for id in settled.deleted { emit_goal_changed_sync_for_conversations(emitter, &id, "goal_deleted", &[cid]); }
    spawn_markdown(db, settled.changed, emitter, None);
    emit(emitter, cid, Some(req.target_goal_id), Some(req.event_id));
    get_conversation_context(db, cid).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::db::entities::{automation, automation_run, automation_run::AutomationRunStatus, work_task, work_task::WorkTaskStatus};
    use crate::models::agent::AgentType;
    use crate::web::event_bridge::WebEventBroadcaster;
    use std::sync::Arc;

    #[tokio::test]
    async fn turn_write_reserves_the_wal_writer_before_reading_any_turn() {
        let temp = tempfile::tempdir().unwrap();
        let db = crate::db::test_helpers::fresh_wal_pool(temp.path()).await;
        let first = begin_turn_write(&db.conn).await.unwrap();
        let other = db.conn.begin().await.unwrap();
        other.execute_unprepared("PRAGMA busy_timeout = 0").await.unwrap();
        let probe = "UPDATE todo_conversation_state SET tracking_enabled = tracking_enabled WHERE 0";
        let busy = other.execute_unprepared(probe).await.unwrap_err();
        assert_eq!(crate::db::error::sqlite_extended_code(&busy).map(|n| n & 0xff), Some(5));
        first.rollback().await.unwrap();
        other.execute_unprepared(probe).await.unwrap();
        other.rollback().await.unwrap();
    }

    fn meta(cid: i32, key: &str, refs: HashMap<String, String>) -> PendingTodoTurnMeta {
        PendingTodoTurnMeta { conversation_id: cid, lineage_epoch: 1, turn_key: key.into(), first_prompt_title: Some("Fallback".into()), goal_ref_map: refs, ..Default::default() }
    }

    async fn setup() -> (crate::db::AppDatabase, i32) {
        let db = fresh_in_memory_db().await;
        let folder = seed_folder(&db, "/tmp/todo-sync-acceptance").await;
        let cid = seed_conversation(&db, folder, AgentType::Codex).await;
        state::ActiveModel { conversation_id: Set(cid), tracking_enabled: Set(true), updated_at: Set(Utc::now()), ..Default::default() }.insert(&db.conn).await.unwrap();
        (db, cid)
    }

    async fn turn(db: &crate::db::AppDatabase, meta: PendingTodoTurnMeta, patch: &str) -> TodoConversationTurnEventItem {
        apply_conversation_turn_todo_sync(&db.conn, meta, Some(patch), &EventEmitter::Noop).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn todo_failed_completion_preserves_the_timeout_receipt_and_reason() {
        let (db, cid) = setup().await;
        let turn = meta(cid, "timeout-first", HashMap::new());
        mark_conversation_turn_omitted(
            &db.conn, cid, &turn.turn_key, 1, TodoContextOmission::TimedOut, true,
        ).await.unwrap();
        mark_conversation_turn_failed(&db.conn, &turn, "turn_sync_failed").await.unwrap();
        let row = receipt::Entity::find_by_id((cid, turn.turn_key))
            .one(&db.conn).await.unwrap().unwrap();
        assert_eq!(row.outcome.as_deref(), Some("timeout"));
        assert_eq!(row.reason.as_deref(), Some("context_wait_500ms"));
        let events = list_turn_events(&db.conn, None).await.unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].schema_version, 2);
        assert_eq!(events[0].source_turn_key.as_deref(), Some("timeout-first"));
        assert_eq!(events[0].context_omitted.as_ref().unwrap().reason, "context_wait_500ms");
        assert_eq!(events[0].risk_flags, [TodoAuditRisk::VersionConflictOrOmitted]);
        assert!(events[0].ops.is_empty());
        let context = get_conversation_context(&db.conn, cid).await.unwrap();
        assert!(context.recent_events.is_empty());
    }

    #[tokio::test]
    async fn v2_frozen_subgoal_targets_survive_a_reorder_and_receipts_report_omissions() {
        let (db, cid) = setup().await;
        let path = std::path::Path::new(".");
        let created = super::super::create_goal(&db, path, serde_json::from_value(serde_json::json!({
            "title": "Checklist", "descriptionMd": "界".repeat(401), "subgoalsMd": "- [ ] First\n- [ ] Second",
        })).unwrap()).await.unwrap();
        link_conversation_goal(&db.conn, LinkConversationGoalRequest {
            conversation_id: cid, goal_id: created.id.clone(), set_active: Some(true),
        }, None).await.unwrap();
        let (suffix, admitted) = build_turn_injection(&db.conn, cid, "stable-ref".into(), None, None).await.unwrap().unwrap();
        assert!(suffix.contains("omitted_count=1"));
        assert_eq!(admitted.subgoal_ref_map.as_ref().unwrap()["S1"].subgoal_id, created.subgoals[0].id);

        super::super::update_goal(&db, &created.id, UpdateTodoGoalRequest {
            subgoals_md: Some("- [ ] Second\n- [ ] First".into()), ..Default::default()
        }, None, None).await.unwrap();
        let event = turn(&db, admitted, r#"<codeg-todo>{"relation":"continue","ops":[{"op":"toggle_subgoal","target_ref":"S1","checked":true}]}</codeg-todo>"#).await;
        assert_eq!(event.omitted_count, 1);
        assert_eq!(event.context_omitted.as_ref().unwrap().count, 1);
        assert_eq!(event.before_snapshot.as_ref().unwrap().goals[0].subgoals_md, "- [ ] Second\n- [ ] First");
        assert_eq!(event.after_snapshot.as_ref().unwrap().goals[0].subgoals_md, "- [ ] Second\n- [x] First");
        assert_eq!(super::super::get_goal(&db, &created.id).await.unwrap().subgoals_md, "- [ ] Second\n- [x] First");
        let receipt = receipt::Entity::find_by_id((cid, "stable-ref".into())).one(&db.conn).await.unwrap().unwrap();
        assert_eq!((receipt.outcome.as_deref(), receipt.omitted_count), (Some("synced"), 1));
        let persisted: std::collections::BTreeMap<String, todo_sync::FrozenSubgoalRef> = serde_json::from_str(receipt.subgoal_map_json.as_deref().unwrap()).unwrap();
        assert_eq!(persisted["S1"].subgoal_id, created.subgoals[0].id);
    }

    #[tokio::test]
    async fn v2_audit_freezes_applied_fields_and_original_locked_values() {
        let (db, cid) = setup().await;
        let created = turn(&db, meta(cid, "create-audit", HashMap::new()), "fallback").await;
        let id = created.goal_id.unwrap();
        super::super::update_goal(&db, &id, UpdateTodoGoalRequest {
            locked_fields: Some(vec!["title".into()]), ..Default::default()
        }, None, None).await.unwrap();
        let event = turn(&db, meta(cid, "finish-audit", HashMap::new()), r#"<codeg-todo>{"relation":"continue","ops":[{"op":"update_goal","title":"Proposed title","description_md":"Final text","status":"done"}]}</codeg-todo>"#).await;
        let before = &event.before_snapshot.as_ref().unwrap().goals[0];
        let after = &event.after_snapshot.as_ref().unwrap().goals[0];
        assert_eq!(event.schema_version, 2);
        assert_eq!(event.goal_id_snapshot.as_deref(), Some(id.as_str()));
        assert_eq!(event.source_turn_key.as_deref(), Some("finish-audit"));
        assert_eq!(event.review_state, TodoReviewState::Pending);
        assert_eq!(before.description_md, "");
        assert_eq!(before.status, "active");
        assert_eq!(after.title, "Fallback");
        assert_eq!(after.description_md, "Final text");
        assert_eq!(after.status, "done");
        assert_eq!(after.linked_conversation_ids, [cid]);
        assert_eq!(event.skipped_locked_preview[0].value, "Proposed title");
        assert_eq!(event.risk_flags, [TodoAuditRisk::CompletedOrReopened, TodoAuditRisk::LockedSkipped]);
        let row = event::Entity::find_by_id(event.id).one(&db.conn).await.unwrap().unwrap();
        assert_eq!(row.schema_version, 2);
        assert!(row.after_snapshot_json.is_some());
        assert!(row.skipped_locked_preview_json.is_some());
    }

    async fn assert_undo_conflict(db: &crate::db::AppDatabase, event_id: &str, reason: &str) {
        let error = undo_conversation_turn_event(&db.conn, event_id, None).await.unwrap_err();
        let DbError::UndoConflict(conflicts) = error else { panic!("expected undo conflict, got {error}"); };
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].reason, reason);
        let saved = event::Entity::find_by_id(event_id).one(&db.conn).await.unwrap().unwrap();
        assert_eq!(saved.reverted_at, None);
        assert_eq!(saved.undo_result_json, None);
    }

    #[tokio::test]
    async fn undo_version_conflict_on_second_goal_rolls_back_first_goal() {
        let (db, cid) = setup().await;
        let first = turn(&db, meta(cid, "create-1", HashMap::new()), r#"<codeg-todo>{"relation":"new","ops":[{"op":"create_goal","title":"First"}]}</codeg-todo>"#).await.goal_id.unwrap();
        let second = turn(&db, meta(cid, "create-2", HashMap::new()), r#"<codeg-todo>{"relation":"new","ops":[{"op":"create_goal","title":"Second"}]}</codeg-todo>"#).await.goal_id.unwrap();
        let edit = turn(&db, meta(cid, "update-pair", HashMap::from([("G1".into(), first.clone()), ("G2".into(), second.clone())])),
            r#"<codeg-todo>{"relation":"continue","ops":[{"op":"update_goal","goal_ref":"G1","title":"Edited first"},{"op":"update_goal","goal_ref":"G2","title":"Edited second"}]}</codeg-todo>"#).await;
        let first_before = goal::Entity::find_by_id(&first).one(&db.conn).await.unwrap().unwrap();
        let mut second_before = goal::Entity::find_by_id(&second).one(&db.conn).await.unwrap().unwrap();
        let expected = second_before.write_version;
        // A link or attachment edit can change write_version without changing rev.
        bump_goal_for_link(&db.conn, &second).await.unwrap();
        second_before.write_version += 1;

        let error = undo_conversation_turn_event(&db.conn, &edit.id, None).await.unwrap_err();
        let wire = serde_json::to_value(crate::app_error::AppCommandError::db(error)).unwrap();
        assert_eq!(wire["code"], "undo_conflict");
        assert_eq!(wire["data"]["conflicts"], serde_json::json!([{
            "goalId": second, "reason": "version_mismatch",
            "expectedRev": expected, "currentRev": expected + 1,
        }]));
        assert_eq!(goal::Entity::find_by_id(&first).one(&db.conn).await.unwrap(), Some(first_before));
        assert_eq!(goal::Entity::find_by_id(&second).one(&db.conn).await.unwrap(), Some(second_before));
        let event = event::Entity::find_by_id(edit.id).one(&db.conn).await.unwrap().unwrap();
        assert_eq!(event.reverted_at, None);
        assert_eq!(event.undo_result_json, None);
    }

    #[tokio::test]
    async fn undo_persists_the_same_result_for_retries_after_subsequent_changes() {
        let (db, cid) = setup().await;
        let created = turn(&db, meta(cid, "created", HashMap::new()), r#"<codeg-todo>{"relation":"new","ops":[{"op":"create_goal","title":"Original"}]}</codeg-todo>"#).await;
        let id = created.goal_id.unwrap();
        let event = turn(&db, meta(cid, "edited", HashMap::new()), r#"<codeg-todo>{"relation":"continue","ops":[{"op":"update_goal","title":"Edited"}]}</codeg-todo>"#).await;
        let result = undo_conversation_turn_event(&db.conn, &event.id, None).await.unwrap();
        let saved = event::Entity::find_by_id(&event.id).one(&db.conn).await.unwrap().unwrap();
        assert!(saved.reverted_at.is_some());
        assert_eq!(goal::Entity::find_by_id(&id).one(&db.conn).await.unwrap().unwrap().title, "Original");
        let payload = serde_json::to_value(result).unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&saved.undo_result_json.unwrap()).unwrap(), payload);
        turn(&db, meta(cid, "later", HashMap::new()), r#"<codeg-todo>{"relation":"continue","ops":[{"op":"update_goal","title":"Later"}]}</codeg-todo>"#).await;

        let retry = undo_conversation_turn_event(&db.conn, &event.id, None).await.unwrap();
        assert_eq!(serde_json::to_value(retry).unwrap(), payload);
        assert_eq!(goal::Entity::find_by_id(&id).one(&db.conn).await.unwrap().unwrap().title, "Later");
    }

    #[tokio::test]
    async fn turn_event_list_filters_primary_or_operation_before_limit_and_resolves_titles() {
        let (db, cid) = setup().await;
        conversation::Entity::update_many().filter(conversation::Column::Id.eq(cid))
            .col_expr(conversation::Column::Title, sea_orm::sea_query::Expr::value("Review chat"))
            .exec(&db.conn).await.unwrap();
        let original = turn(&db, meta(cid, "primary", HashMap::new()), "fallback").await;
        let gid = original.goal_id.unwrap();
        let mut row = event::Entity::find_by_id(original.id).one(&db.conn).await.unwrap().unwrap();
        event::Entity::update_many().filter(event::Column::Id.eq(&row.id))
            .col_expr(event::Column::OpsJson, sea_orm::sea_query::Expr::value("[]")).exec(&db.conn).await.unwrap();
        row.goal_id = None;
        row.goal_id_snapshot = None;
        row.created_at += chrono::Duration::seconds(1);
        for id in ["a-related", "z-unrelated"] {
            row.id = id.into();
            row.turn_key = id.into();
            if id == "z-unrelated" { row.ops_json = "invalid".into(); }
            event::Entity::insert(event::ActiveModel::from(row.clone())).exec(&db.conn).await.unwrap();
        }
        let all = list_turn_events(&db.conn, None).await.unwrap();
        assert_eq!(all.iter().map(|e| e.turn_key.as_str()).collect::<Vec<_>>(), ["z-unrelated", "a-related", "primary"]);
        assert!(all.iter().all(|e| e.conversation_title.as_deref() == Some("Review chat")));
        assert_eq!(all[2].goal_title.as_deref(), Some("Fallback"));
        let filter = |limit| Some(TodoTurnEventListQuery { goal_id: Some(format!(" {gid} ")), limit: Some(limit), ..Default::default() });
        let matched = list_turn_events(&db.conn, filter(200)).await.unwrap();
        assert_eq!(matched.iter().map(|e| e.turn_key.as_str()).collect::<Vec<_>>(), ["a-related", "primary"]);
        let one = list_turn_events(&db.conn, filter(0)).await.unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].id, "a-related");
        let context = get_conversation_context(&db.conn, cid).await.unwrap();
        assert_eq!(context.linked_goals[0].linked_conversation_ids, [cid]);
        assert_eq!(context.recent_events.last().unwrap().goal_title.as_deref(), Some("Fallback"));
    }

    #[tokio::test]
    async fn turn_event_cursor_pages_across_equal_timestamps() {
        let (db, cid) = setup().await;
        let first = turn(&db, meta(cid, "oldest", HashMap::new()), "fallback").await;
        let mut row = event::Entity::find_by_id(first.id).one(&db.conn).await.unwrap().unwrap();
        row.created_at += chrono::Duration::seconds(1);
        for id in ["a", "b", "c"] {
            row.id = id.into();
            row.turn_key = id.into();
            event::Entity::insert(event::ActiveModel::from(row.clone())).exec(&db.conn).await.unwrap();
        }
        let query = TodoTurnEventListQuery { limit: Some(2), ..Default::default() };
        let page = list_turn_events(&db.conn, Some(query.clone())).await.unwrap();
        assert_eq!(page.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["c", "b"]);
        let cursor = page.last().unwrap();
        let next = list_turn_events(&db.conn, Some(TodoTurnEventListQuery {
            before_created_at: Some(cursor.created_at), before_id: Some(cursor.id.clone()), ..query
        })).await.unwrap();
        assert_eq!(next.iter().map(|e| e.turn_key.as_str()).collect::<Vec<_>>(), ["a", "oldest"]);
    }

    #[tokio::test]
    async fn internal_work_task_and_automation_run_never_track_goals() {
        let (db, task_cid) = setup().await;
        let folder = conversation::Entity::find_by_id(task_cid).one(&db.conn).await.unwrap().unwrap().folder_id;
        work_task::ActiveModel {
            folder_id: Set(folder), title: Set("Task".into()), config: Set("{}".into()),
            status: Set(WorkTaskStatus::Todo), run_seq: Set(0), sort_order: Set(0),
            conversation_id: Set(Some(task_cid)), created_at: Set(Utc::now()), updated_at: Set(Utc::now()),
            ..Default::default()
        }.insert(&db.conn).await.unwrap();
        assert!(!is_conversation_todo_eligible(&db.conn, task_cid).await.unwrap());
        assert!(prepare_conversation_turn_todo_injection(&db.conn, None, task_cid, None, "task".into(), None, None).await.unwrap().is_none());

        let run_cid = seed_conversation(&db, folder, AgentType::Codex).await;
        let auto = automation::ActiveModel {
            name: Set("Automation".into()), enabled: Set(true), trigger_kind: Set(automation::TriggerKind::Manual),
            timezone: Set("UTC".into()), agent_type: Set("codex".into()), isolation: Set(automation::IsolationMode::SharedInRoot),
            is_remote_branch: Set(false), config: Set("{}".into()), unseen_failures: Set(0),
            created_at: Set(Utc::now()), updated_at: Set(Utc::now()), ..Default::default()
        }.insert(&db.conn).await.unwrap();
        automation_run::ActiveModel {
            automation_id: Set(auto.id), status: Set(AutomationRunStatus::Running), trigger: Set("manual".into()),
            conversation_id: Set(Some(run_cid)), created_at: Set(Utc::now()), ..Default::default()
        }.insert(&db.conn).await.unwrap();
        assert!(!is_conversation_todo_eligible(&db.conn, run_cid).await.unwrap());
        assert!(prepare_conversation_turn_todo_injection(&db.conn, None, run_cid, None, "run".into(), None, None).await.unwrap().is_none());
        let last_run_cid = seed_conversation(&db, folder, AgentType::Codex).await;
        let mut auto_update: automation::ActiveModel = auto.into();
        auto_update.last_run_conversation_id = Set(Some(last_run_cid));
        auto_update.update(&db.conn).await.unwrap();
        assert!(!is_conversation_todo_eligible(&db.conn, last_run_cid).await.unwrap());
    }

    #[tokio::test]
    async fn explicit_tracking_opt_out_persists_without_injection() {
        let (db, cid) = setup().await;
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut receiver = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster);
        assert!(prepare_conversation_turn_todo_injection(&db.conn, Some(&emitter), cid, Some(false), "opt-out".into(), None, None).await.unwrap().is_none());
        assert!(!state::Entity::find_by_id(cid).one(&db.conn).await.unwrap().unwrap().tracking_enabled);
        let sync = receiver.try_recv().expect("tracking change should emit sync");
        assert_eq!(sync.channel, "todo://conversation-sync");
        assert_eq!(sync.payload["conversationId"], cid);
        assert!(prepare_conversation_turn_todo_injection(&db.conn, Some(&emitter), cid, Some(false), "repeat".into(), None, None).await.unwrap().is_none());
        assert!(receiver.try_recv().is_err(), "unchanged tracking should not emit sync");
    }

    #[tokio::test]
    async fn initial_tracking_opt_out_emits_conversation_sync() {
        let (db, cid) = setup().await;
        state::Entity::delete_by_id(cid).exec(&db.conn).await.unwrap();
        let broadcaster = Arc::new(WebEventBroadcaster::new());
        let mut receiver = broadcaster.subscribe();
        let emitter = EventEmitter::test_web_only(broadcaster);

        assert!(prepare_conversation_turn_todo_injection(&db.conn, Some(&emitter), cid, Some(false), "first".into(), None, None).await.unwrap().is_none());
        assert!(!state::Entity::find_by_id(cid).one(&db.conn).await.unwrap().unwrap().tracking_enabled);
        let sync = receiver.try_recv().expect("initial opt-out should emit sync");
        assert_eq!(sync.channel, "todo://conversation-sync");
        assert_eq!(sync.payload["conversationId"], cid);
    }

    #[tokio::test]
    async fn skipped_first_turn_does_not_create_fallback_after_tracking_resumes() {
        let (db, cid) = setup().await;
        assert!(prepare_conversation_turn_todo_injection(&db.conn, None, cid, Some(false), "turn-1".into(), Some("First request".into()), None).await.unwrap().is_none());
        assert_eq!(state::Entity::find_by_id(cid).one(&db.conn).await.unwrap().unwrap().last_synced_turn_key, None);
        let (_, meta) = prepare_conversation_turn_todo_injection(&db.conn, None, cid, Some(true), "turn-1-retry".into(), Some("First request".into()), None).await.unwrap().unwrap();
        assert_eq!(apply_conversation_turn_todo_sync(&db.conn, meta, Some("No todo block"), &EventEmitter::Noop).await.unwrap().unwrap().source, "fallback");

        let (db, cid) = setup().await;
        assert!(prepare_conversation_turn_todo_injection(&db.conn, None, cid, Some(false), "turn-1".into(), None, None).await.unwrap().is_none());
        mark_conversation_turn_skipped(&db.conn, cid, "turn-1", 1).await.unwrap();
        assert_eq!(state::Entity::find_by_id(cid).one(&db.conn).await.unwrap().unwrap().last_synced_turn_key.as_deref(), Some("skipped:turn-1"));
        let (_, meta) = prepare_conversation_turn_todo_injection(&db.conn, None, cid, Some(true), "turn-2".into(), None, None).await.unwrap().unwrap();
        assert!(apply_conversation_turn_todo_sync(&db.conn, meta, Some("No todo block"), &EventEmitter::Noop).await.unwrap().is_none());
        assert!(linked_rows(&db.conn, cid).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn explicit_none_marks_first_turn_and_suppresses_later_fallback() {
        let (db, cid) = setup().await;
        assert!(apply_conversation_turn_todo_sync(&db.conn, meta(cid, "none", HashMap::new()), Some(r#"<codeg-todo>{"relation":"none","ops":[]}</codeg-todo>"#), &EventEmitter::Noop).await.unwrap().is_none());
        assert!(linked_rows(&db.conn, cid).await.unwrap().is_empty());
        assert_eq!(state::Entity::find_by_id(cid).one(&db.conn).await.unwrap().unwrap().last_synced_turn_key.as_deref(), Some("none"));
        assert!(apply_conversation_turn_todo_sync(&db.conn, meta(cid, "missing", HashMap::new()), Some("no block"), &EventEmitter::Noop).await.unwrap().is_none());
        assert!(linked_rows(&db.conn, cid).await.unwrap().is_empty());
        for (n, input) in [
            "<codeg-todo>{bad json}</codeg-todo>",
            "Example\n~~~json\n<codeg-todo>{\"relation\":\"create_goal\",\"ops\":[{\"op\":\"create_goal\",\"title\":\"Example\"}]}</codeg-todo>\n~~~",
            "<codeg-todo>{\"relation\":\"none\",\"ops\":[]}</codeg-todo>\nmore prose",
            "<codeg-todo>",
        ].iter().enumerate() {
            let (db, cid) = setup().await;
            let change = apply_conversation_turn_todo_sync(&db.conn, meta(cid, "malformed", HashMap::new()), Some(input), &EventEmitter::Noop).await.unwrap();
            assert!(change.is_none(), "invalid candidate {n}");
            assert!(linked_rows(&db.conn, cid).await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn todo_later_tracking_toggle_does_not_discard_an_admitted_turn() {
        let (db, cid) = setup().await;
        let (_, admitted) = prepare_conversation_turn_todo_injection(&db.conn, None, cid, Some(true), "admitted".into(), None, None)
            .await.unwrap().unwrap();
        configure_turn_tracking(&db.conn, None, cid, Some(false), 1).await.unwrap();
        let committed = apply_conversation_turn_todo_sync(&db.conn, admitted, None, &EventEmitter::Noop).await.unwrap().unwrap();
        assert_eq!(committed.turn_key, "admitted");
        assert!(!get_conversation_context(&db.conn, cid).await.unwrap().tracking_enabled);
        mark_conversation_turn_skipped(&db.conn, cid, "skipped-later", 1).await.unwrap();
        configure_turn_tracking(&db.conn, None, cid, Some(true), 1).await.unwrap();
        let create = r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"Duplicate"}]}</codeg-todo>"#;
        assert!(apply_conversation_turn_todo_sync(&db.conn, meta(cid, "skipped-later", HashMap::new()), Some(create), &EventEmitter::Noop).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn invalid_first_turn_ops_do_not_create_fallback_goal() {
        let (db, cid) = setup().await;
        let result = apply_conversation_turn_todo_sync(
            &db.conn,
            meta(cid, "invalid", HashMap::new()),
            Some(r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal"}]}</codeg-todo>"#),
            &EventEmitter::Noop,
        ).await.unwrap();
        assert!(result.is_none());
        assert!(linked_rows(&db.conn, cid).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn undo_rolls_back_if_a_created_goal_has_attachments_or_outside_references() {
        for reason in ["has_attachments", "link_not_exclusive", "goal_referenced", "goal_missing"] {
            let (db, cid) = setup().await;
            let first = turn(&db, meta(cid, "seed", HashMap::new()), "fallback").await.goal_id.unwrap();
            let change = turn(&db, meta(cid, "edit-and-create", HashMap::new()),
                r#"<codeg-todo>{"relation":"continue","ops":[{"op":"update_goal","title":"Keep edit"},{"op":"create_goal","title":"New goal"}]}</codeg-todo>"#).await;
            let created = change.goal_id.as_ref().unwrap();
            let before = goal::Entity::find_by_id(&first).one(&db.conn).await.unwrap().unwrap();
            let dir = tempfile::tempdir().unwrap();
            let other_folder = seed_folder(&db, "/tmp/other-goal-reference").await;
            let other = seed_conversation(&db, other_folder, AgentType::Codex).await;
            match reason {
                "has_attachments" => {
                    super::super::upload_attachment_files(&db, dir.path(), created, UploadTodoAttachmentsRequest {
                        files: vec![TodoUploadFile { relative_path: "note.txt".into(), content_base64: "aGVsbG8=".into() }], root_folder_name: None,
                    }).await.unwrap();
                }
                "link_not_exclusive" => {
                    link_conversation_goal(&db.conn, LinkConversationGoalRequest {
                        conversation_id: other, goal_id: created.clone(), set_active: Some(false),
                    }, None).await.unwrap();
                }
                "goal_referenced" => {
                    // An audit reference can exist without owning a goal link.
                    let mut reference: event::ActiveModel = event::Entity::find_by_id(&change.id)
                        .one(&db.conn).await.unwrap().unwrap().into();
                    reference.id = Set("outside-event".into());
                    reference.conversation_id = Set(other);
                    reference.goal_id = Set(None);
                    reference.before_snapshot_json = Set("{}".into());
                    reference.insert(&db.conn).await.unwrap();
                }
                "goal_missing" => {
                    goal::Entity::delete_by_id(created).exec(&db.conn).await.unwrap();
                }
                _ => unreachable!(),
            }
            let before_creation = goal::Entity::find_by_id(created).one(&db.conn).await.unwrap();
            assert_undo_conflict(&db, &change.id, reason).await;
            assert_eq!(goal::Entity::find_by_id(&first).one(&db.conn).await.unwrap(), Some(before));
            assert_eq!(goal::Entity::find_by_id(created).one(&db.conn).await.unwrap(), before_creation);
        }
    }

    #[test]
    fn unknown_explicit_goal_ref_never_uses_active_goal() {
        let refs = HashMap::from([("G1".into(), "goal-1".into())]);
        let linked = HashSet::from(["goal-1".into()]);
        let active = Some("goal-1".into());
        assert_eq!(resolve_goal(Some("G99"), &active, &refs, &linked), None);
        assert_eq!(resolve_goal(Some("  G99  "), &active, &refs, &linked), None);
        assert_eq!(resolve_goal(Some(" "), &active, &refs, &linked), active);
        assert_eq!(resolve_goal(None, &active, &refs, &linked), active);
    }

    #[tokio::test]
    async fn same_turn_create_and_update_is_deleted_by_undo() {
        let (db, cid) = setup().await;
        let event = turn(&db, meta(cid, "one", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"Original"},{"op":"update_goal","title":"Updated"},{"op":"add_subgoals","subgoals":[{"title":"Child"}]}]}</codeg-todo>"#).await;
        let id = event.goal_id.unwrap();
        assert_eq!(goal::Entity::find_by_id(id.clone()).one(&db.conn).await.unwrap().unwrap().rev, 3);
        undo_conversation_turn_event(&db.conn, &event.id, None).await.unwrap();
        assert!(goal::Entity::find_by_id(id.clone()).one(&db.conn).await.unwrap().is_none());
        assert!(link::Entity::find().filter(link::Column::GoalId.eq(id)).one(&db.conn).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn undo_older_turn_preserves_newer_active_goal_and_link() {
        let (db, cid) = setup().await;
        let first = turn(&db, meta(cid, "one", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"First"}]}</codeg-todo>"#).await;
        let first_id = first.goal_id.clone().unwrap();
        let second = turn(&db, meta(cid, "two", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"Second"}]}</codeg-todo>"#).await;
        let second_id = second.goal_id.clone().unwrap();
        let context = undo_conversation_turn_event(&db.conn, &first.id, None).await.unwrap();
        assert_eq!(context.active_goal_id.as_deref(), Some(second_id.as_str()));
        assert!(link::Entity::find().filter(link::Column::GoalId.eq(second_id)).filter(link::Column::ConversationId.eq(cid)).one(&db.conn).await.unwrap().is_some());
        assert!(goal::Entity::find_by_id(first_id).one(&db.conn).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn undo_preserves_manually_selected_linked_goal() {
        let (db, cid) = setup().await;
        let first = turn(&db, meta(cid, "one", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"First"}]}</codeg-todo>"#).await;
        let first_id = first.goal_id.clone().unwrap();
        let mut second: goal::ActiveModel = goal::Entity::find_by_id(first_id).one(&db.conn).await.unwrap().unwrap().into();
        let second_id = uuid::Uuid::new_v4().to_string();
        second.id = Set(second_id.clone());
        second.origin = Set("user".into());
        second.insert(&db.conn).await.unwrap();
        link_conversation_goal(&db.conn, LinkConversationGoalRequest { conversation_id: cid, goal_id: second_id.clone(), set_active: Some(false) }, None).await.unwrap();
        update_conversation_state(&db.conn, UpdateConversationTodoStateRequest { conversation_id: cid, tracking_enabled: None, active_goal_id: Some(Some(second_id.clone())) }, None).await.unwrap();
        let context = undo_conversation_turn_event(&db.conn, &first.id, None).await.unwrap();
        assert_eq!(context.active_goal_id.as_deref(), Some(second_id.as_str()));
    }

    #[tokio::test]
    async fn undo_creation_preserves_goal_used_by_later_turn() {
        let (db, cid) = setup().await;
        let first = turn(&db, meta(cid, "one", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"First"}]}</codeg-todo>"#).await;
        let id = first.goal_id.clone().unwrap();
        let second = turn(&db, meta(cid, "two", HashMap::from([("G1".into(), id.clone())])), r#"<codeg-todo>{"relation":"continue","ops":[{"op":"update_goal","goal_ref":"G1","title":"Revised"}]}</codeg-todo>"#).await;
        assert_eq!(second.ops[0].detail, "title");
        assert_eq!(second.goal_id.as_deref(), Some(id.as_str()));
        assert_undo_conflict(&db, &first.id, "goal_referenced").await;
        assert_eq!(goal::Entity::find_by_id(id.clone()).one(&db.conn).await.unwrap().unwrap().title, "Revised");
        assert!(link::Entity::find().filter(link::Column::GoalId.eq(id)).filter(link::Column::ConversationId.eq(cid)).one(&db.conn).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn rebind_undo_removes_only_the_rebind_added_link() {
        let (db, cid) = setup().await;
        let first = turn(&db, meta(cid, "one", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"First"}]}</codeg-todo>"#).await;
        let old_id = first.goal_id.clone().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target = super::super::create_goal(&db, dir.path(),
            serde_json::from_value(serde_json::json!({ "title": "Second" })).unwrap()).await.unwrap().id;
        rebind_conversation_turn_event(&db.conn, RebindConversationTurnEventRequest { event_id: first.id.clone(), target_goal_id: target.clone() }, None).await.unwrap();
        let rebound = event::Entity::find_by_id(first.id.clone()).one(&db.conn).await.unwrap().unwrap();
        let rebound_ops: Vec<TodoTurnOpSummary> = serde_json::from_str(&rebound.ops_json).unwrap();
        assert_eq!(rebound_ops.len(), 1);
        assert_eq!(rebound_ops[0].op, "rebind");
        assert_eq!(rebound_ops[0].goal_id.as_deref(), Some(target.as_str()));
        assert!(goal::Entity::find_by_id(old_id.clone()).one(&db.conn).await.unwrap().is_none());
        assert!(link::Entity::find().filter(link::Column::GoalId.eq(old_id)).one(&db.conn).await.unwrap().is_none());
        assert!(link::Entity::find().filter(link::Column::GoalId.eq(target.clone())).filter(link::Column::ConversationId.eq(cid)).one(&db.conn).await.unwrap().is_some());
        undo_conversation_turn_event(&db.conn, &first.id, None).await.unwrap();
        assert!(link::Entity::find().filter(link::Column::GoalId.eq(target.clone())).filter(link::Column::ConversationId.eq(cid)).one(&db.conn).await.unwrap().is_none());
        assert!(rebind_conversation_turn_event(&db.conn, RebindConversationTurnEventRequest { event_id: first.id, target_goal_id: target }, None).await.is_err());
    }

    #[tokio::test]
    async fn restoring_a_rev_does_not_restore_its_older_write_version() {
        let (db, cid) = setup().await;
        let first = turn(&db, meta(cid, "create", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"Original"}]}</codeg-todo>"#).await;
        let id = first.goal_id.clone().unwrap();
        let second = turn(&db, meta(cid, "update", HashMap::from([("G1".into(), id.clone())])), r#"<codeg-todo>{"relation":"continue","ops":[{"op":"update_goal","goal_ref":"G1","title":"Second"}]}</codeg-todo>"#).await;
        undo_conversation_turn_event(&db.conn, &second.id, None).await.unwrap();
        assert_eq!(goal::Entity::find_by_id(id.clone()).one(&db.conn).await.unwrap().unwrap().title, "Original");
        assert_undo_conflict(&db, &first.id, "version_mismatch").await;

        let (db, cid) = setup().await;
        let seed = turn(&db, meta(cid, "seed", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"Before"}]}</codeg-todo>"#).await;
        let id = seed.goal_id.unwrap();
        let refs = HashMap::from([("G1".into(), id.clone())]);
        let first = turn(&db, meta(cid, "first", refs.clone()), r#"<codeg-todo>{"relation":"continue","ops":[{"op":"update_goal","goal_ref":"G1","title":"First"}]}</codeg-todo>"#).await;
        let second = turn(&db, meta(cid, "second", refs), r#"<codeg-todo>{"relation":"continue","ops":[{"op":"update_goal","goal_ref":"G1","title":"Second"}]}</codeg-todo>"#).await;
        let latest = goal::Entity::find_by_id(&id).one(&db.conn).await.unwrap().unwrap();
        undo_conversation_turn_event(&db.conn, &second.id, None).await.unwrap();
        let once = goal::Entity::find_by_id(&id).one(&db.conn).await.unwrap().unwrap();
        assert_eq!(once.rev, latest.rev - 1);
        assert_eq!(once.write_version, latest.write_version + 1);
        assert_undo_conflict(&db, &first.id, "version_mismatch").await;
        assert_eq!(goal::Entity::find_by_id(id).one(&db.conn).await.unwrap(), Some(once));
    }

    #[tokio::test]
    async fn todo_undo_and_rebind_keep_manually_recreated_links() {
        for action in ["undo", "rebind"] {
            let (db, cid) = setup().await;
            let created = turn(&db, meta(cid, "original", HashMap::new()), "fallback").await;
            let id = created.goal_id.clone().unwrap();
            let target = if action == "rebind" {
                turn(&db, meta(cid, "other", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"Other"}]}</codeg-todo>"#).await.goal_id
            } else { None };
            let original = link::Entity::find().filter(link::Column::GoalId.eq(&id)).one(&db.conn).await.unwrap().unwrap();
            let initial_version = goal::Entity::find_by_id(&id).one(&db.conn).await.unwrap().unwrap().write_version;
            unlink_conversation_goal(&db.conn, UnlinkConversationGoalRequest { conversation_id: cid, goal_id: id.clone() }, None).await.unwrap();
            link_conversation_goal(&db.conn, LinkConversationGoalRequest { conversation_id: cid, goal_id: id.clone(), set_active: Some(false) }, None).await.unwrap();
            let recreated = link::Entity::find().filter(link::Column::GoalId.eq(&id)).one(&db.conn).await.unwrap().unwrap();
            assert_ne!(recreated.id, original.id);
            assert_eq!(goal::Entity::find_by_id(&id).one(&db.conn).await.unwrap().unwrap().write_version, initial_version + 2);
            // Equal creation times would fool pair-and-time matching. The
            // new snapshot identifies the original row by its actual id.
            let mut link: link::ActiveModel = recreated.clone().into();
            link.created_at = Set(original.created_at);
            link.update(&db.conn).await.unwrap();

            if let Some(target_goal_id) = target {
                rebind_conversation_turn_event(&db.conn, RebindConversationTurnEventRequest { event_id: created.id, target_goal_id }, None).await.unwrap();
            } else {
                assert_undo_conflict(&db, &created.id, "link_not_exclusive").await;
            }
            assert!(goal::Entity::find_by_id(&id).one(&db.conn).await.unwrap().is_some(), "{action}");
            assert!(link::Entity::find_by_id(recreated.id).one(&db.conn).await.unwrap().is_some(), "{action}");
        }
    }

    #[tokio::test]
    async fn todo_agent_undo_and_rebind_publish_markdown_and_advance_goal_versions() {
        use std::time::Duration;
        let (db, cid) = setup().await;
        let dir = tempfile::tempdir().unwrap();
        let source_path = dir.path().join("source.md");
        let target_path = dir.path().join("target.md");
        let create = |title: &str, path: &std::path::Path| serde_json::from_value::<CreateTodoGoalRequest>(serde_json::json!({
            "title": title, "mdSyncEnabled": true, "mdSyncPath": path,
        })).unwrap();
        let source = super::super::create_goal(&db, dir.path(), create("Original", &source_path)).await.unwrap();
        let target = super::super::create_goal(&db, dir.path(), create("Target", &target_path)).await.unwrap();
        link_conversation_goal(&db.conn, LinkConversationGoalRequest {
            conversation_id: cid, goal_id: source.id.clone(), set_active: Some(true),
        }, None).await.unwrap();
        let ready = |path: std::path::PathBuf, title: &'static str| async move {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !std::fs::read_to_string(&path).is_ok_and(|content| content.contains(title)) {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            }).await.unwrap();
        };
        let agent_change = r#"<codeg-todo>{"relation":"continue","ops":[{"op":"update_goal","goal_ref":"G1","title":"Agent change"}]}</codeg-todo>"#;
        let refs = HashMap::from([("G1".into(), source.id.clone())]);
        let edit = turn(&db, meta(cid, "one", refs.clone()), agent_change).await;
        ready(source_path.clone(), "Agent change").await;
        let modified = super::super::get_goal(&db, &source.id).await.unwrap();
        assert_eq!(modified.write_version, source.write_version + 2);
        undo_conversation_turn_event(&db.conn, &edit.id, None).await.unwrap();
        ready(source_path.clone(), "Original").await;
        let restored = super::super::get_goal(&db, &source.id).await.unwrap();
        assert_eq!(restored.rev, source.rev);
        assert_eq!(restored.write_version, modified.write_version + 1);
        assert!(restored.md_last_synced_at > source.md_last_synced_at);

        let edit = turn(&db, meta(cid, "two", refs), agent_change).await;
        ready(source_path.clone(), "Agent change").await;
        rebind_conversation_turn_event(&db.conn, RebindConversationTurnEventRequest {
            event_id: edit.id, target_goal_id: target.id.clone(),
        }, None).await.unwrap();
        ready(source_path, "Original").await;
        let new_linked = super::super::get_goal(&db, &target.id).await.unwrap();
        assert_eq!(new_linked.write_version, target.write_version + 1);
        assert_eq!(new_linked.linked_conversation_ids, [cid]);
        let after = super::super::get_goal(&db, &source.id).await.unwrap();
        assert_eq!(after.rev, restored.rev);
        assert_eq!(after.write_version, restored.write_version + 2);
    }

    #[tokio::test]
    async fn todo_legacy_undo_links_require_a_strictly_earlier_creation_time() {
        for ambiguous in [false, true] {
            let (db, cid) = setup().await;
            let created = turn(&db, meta(cid, "legacy", HashMap::new()), "fallback").await;
            let id = created.goal_id.unwrap();
            let original = event::Entity::find_by_id(&created.id).one(&db.conn).await.unwrap().unwrap();
            let mut snapshot: BeforeSnapshot = serde_json::from_str(&original.before_snapshot_json).unwrap();
            snapshot.created_links = vec![CreatedLinkSnapshot::Legacy(id.clone(), cid)];
            let row = link::Entity::find().filter(link::Column::GoalId.eq(&id)).one(&db.conn).await.unwrap().unwrap();
            let mut row: link::ActiveModel = row.into();
            row.created_at = Set(if ambiguous { original.created_at } else { original.created_at - chrono::TimeDelta::seconds(1) });
            row.update(&db.conn).await.unwrap();
            let mut event: event::ActiveModel = original.into();
            event.before_snapshot_json = Set(json(&snapshot).unwrap());
            event.update(&db.conn).await.unwrap();
            if ambiguous {
                assert_undo_conflict(&db, &created.id, "link_not_exclusive").await;
            } else {
                undo_conversation_turn_event(&db.conn, &created.id, None).await.unwrap();
            }
            assert_eq!(goal::Entity::find_by_id(&id).one(&db.conn).await.unwrap().is_some(), ambiguous);
            assert_eq!(link::Entity::find().filter(link::Column::GoalId.eq(&id)).one(&db.conn).await.unwrap().is_some(), ambiguous);
        }
    }

    #[tokio::test]
    async fn rebind_preserves_the_original_fence_for_a_blocked_edit() {
        let (db, cid) = setup().await;
        let first = turn(&db, meta(cid, "t1", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"Original"}]}</codeg-todo>"#).await;
        let g = first.goal_id.unwrap();
        let refs = HashMap::from([("G1".into(), g.clone())]);
        let second = turn(&db, meta(cid, "t2", refs.clone()), r#"<codeg-todo>{"relation":"continue","ops":[{"op":"update_goal","goal_ref":"G1","title":"Second"}]}</codeg-todo>"#).await;
        let third = turn(&db, meta(cid, "t3", refs), r#"<codeg-todo>{"relation":"continue","ops":[{"op":"update_goal","goal_ref":"G1","title":"Third"}]}</codeg-todo>"#).await;
        let g2 = turn(&db, meta(cid, "t4", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"Other"}]}</codeg-todo>"#).await.goal_id.unwrap();
        rebind_conversation_turn_event(&db.conn, RebindConversationTurnEventRequest { event_id: second.id.clone(), target_goal_id: g2 }, None).await.unwrap();
        assert_eq!(goal::Entity::find_by_id(g.clone()).one(&db.conn).await.unwrap().unwrap().title, "Third");
        undo_conversation_turn_event(&db.conn, &third.id, None).await.unwrap();
        assert_eq!(goal::Entity::find_by_id(g.clone()).one(&db.conn).await.unwrap().unwrap().title, "Second");
        assert_undo_conflict(&db, &second.id, "version_mismatch").await;
        assert_eq!(goal::Entity::find_by_id(g).one(&db.conn).await.unwrap().unwrap().title, "Second");
    }

    #[tokio::test]
    async fn rebind_then_reverse_undo_leaves_no_orphan_goals() {
        let (db, cid) = setup().await;
        let first = turn(&db, meta(cid, "first", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"G1"}]}</codeg-todo>"#).await;
        let g1 = first.goal_id.clone().unwrap();
        let second = turn(&db, meta(cid, "second", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"G2"}]}</codeg-todo>"#).await;
        let g2 = second.goal_id.clone().unwrap();
        rebind_conversation_turn_event(&db.conn, RebindConversationTurnEventRequest { event_id: first.id.clone(), target_goal_id: g2.clone() }, None).await.unwrap();
        assert_undo_conflict(&db, &second.id, "goal_referenced").await;
        undo_conversation_turn_event(&db.conn, &first.id, None).await.unwrap();
        undo_conversation_turn_event(&db.conn, &second.id, None).await.unwrap();
        assert!(goal::Entity::find_by_id(g1).one(&db.conn).await.unwrap().is_none());
        assert!(goal::Entity::find_by_id(g2).one(&db.conn).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn rebinding_away_releases_a_reverted_creation() {
        let (db, cid) = setup().await;
        let first = turn(&db, meta(cid, "one", HashMap::new()), "fallback").await;
        let second = turn(&db, meta(cid, "two", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"G2"}]}</codeg-todo>"#).await;
        let third = turn(&db, meta(cid, "three", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"G3"}]}</codeg-todo>"#).await;
        let g2 = second.goal_id.unwrap();
        let rebind = |id| RebindConversationTurnEventRequest { event_id: first.id.clone(), target_goal_id: id };
        rebind_conversation_turn_event(&db.conn, rebind(g2.clone()), None).await.unwrap();
        // Simulate an already-reverted event from the old partial implementation.
        let mut older: event::ActiveModel = event::Entity::find_by_id(second.id).one(&db.conn).await.unwrap().unwrap().into();
        older.reverted_at = Set(Some(Utc::now()));
        older.undo_after_versions_json = Set(None);
        older.update(&db.conn).await.unwrap();
        assert!(goal::Entity::find_by_id(g2.clone()).one(&db.conn).await.unwrap().is_some());
        let g3 = third.goal_id.unwrap();
        let context = rebind_conversation_turn_event(&db.conn, rebind(g3.clone()), None).await.unwrap();
        assert_eq!(context.active_goal_id, Some(g3));
        assert!(goal::Entity::find_by_id(g2).one(&db.conn).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn undo_restores_active_goal_none() {
        let (db, cid) = setup().await;
        let created = turn(&db, meta(cid, "create", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"Linked"}]}</codeg-todo>"#).await;
        let id = created.goal_id.unwrap();
        let current = state::Entity::find_by_id(cid).one(&db.conn).await.unwrap().unwrap();
        let mut state_model: state::ActiveModel = current.into();
        state_model.active_goal_id = Set(None);
        state_model.update(&db.conn).await.unwrap();
        let switched = turn(&db, meta(cid, "switch", HashMap::from([("G1".into(), id)])), r#"<codeg-todo>{"relation":"continue","ops":[{"op":"switch_goal","goal_ref":"G1"}]}</codeg-todo>"#).await;
        assert!(undo_conversation_turn_event(&db.conn, &switched.id, None).await.unwrap().active_goal_id.is_none());
    }

    #[tokio::test]
    async fn corrupt_locks_fail_closed_and_agent_cannot_archive() {
        let (db, cid) = setup().await;
        let created = turn(&db, meta(cid, "create", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"Original"}]}</codeg-todo>"#).await;
        let id = created.goal_id.unwrap();
        let current = goal::Entity::find_by_id(id.clone()).one(&db.conn).await.unwrap().unwrap();
        let mut model: goal::ActiveModel = current.into();
        model.locked_fields_json = Set("{bad".into());
        model.update(&db.conn).await.unwrap();
        let locks = get_conversation_context(&db.conn, cid).await.unwrap().linked_goals[0].locked_fields.clone();
        assert_eq!(locks, vec!["title", "description_md", "subgoals_md", "status"]);
        let updated = turn(&db, meta(cid, "locked", HashMap::from([("G1".into(), id.clone())])), r#"<codeg-todo>{"relation":"continue","ops":[{"op":"update_goal","goal_ref":"G1","title":"Wrong","description_md":"Wrong","status":"done"},{"op":"add_subgoals","goal_ref":"G1","subgoals":[{"title":"Wrong"}]},{"op":"split_subgoal","goal_ref":"G1","target_ref":"S1","subgoals":[{"title":"Wrong"}]},{"op":"toggle_subgoal","goal_ref":"G1","target_ref":"S1","checked":true}]}</codeg-todo>"#).await;
        assert!(updated.skipped_locked.iter().any(|f| f == &format!("{id}:title")));
        assert!(updated.skipped_locked.iter().any(|f| f == &format!("{id}:description_md")));
        assert!(updated.skipped_locked.iter().any(|f| f == &format!("{id}:status")));
        assert_eq!(updated.skipped_locked.iter().filter(|f| *f == &format!("{id}:subgoals_md")).count(), 3);
        let row = goal::Entity::find_by_id(id).one(&db.conn).await.unwrap().unwrap();
        assert_eq!(row.title, "Original");
        assert_eq!(row.description_md, "");
        assert_eq!(row.subgoals_md, "");
        assert_eq!(row.status, "active");
    }

    #[tokio::test]
    async fn manual_update_preserves_fail_closed_locks() {
        let (db, cid) = setup().await;
        let created = turn(&db, meta(cid, "create", HashMap::new()), r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"Original"}]}</codeg-todo>"#).await;
        let id = created.goal_id.unwrap();
        let current = goal::Entity::find_by_id(id.clone()).one(&db.conn).await.unwrap().unwrap();
        let mut model: goal::ActiveModel = current.into();
        model.locked_fields_json = Set("{bad".into());
        model.update(&db.conn).await.unwrap();

        let updated = super::super::update_goal(&db, &id, UpdateTodoGoalRequest {
            pinned: Some(true), ..Default::default()
        }, None, None).await.unwrap();
        assert_eq!(updated.locked_fields, vec!["title", "description_md", "subgoals_md", "status"]);
        let persisted = goal::Entity::find_by_id(id).one(&db.conn).await.unwrap().unwrap();
        assert_eq!(parse_locked_fields(&persisted.locked_fields_json), updated.locked_fields);
        assert_ne!(persisted.locked_fields_json, "[]");
    }

    #[tokio::test]
    async fn soft_deleted_conversation_cannot_apply_sync() {
        let (db, cid) = setup().await;
        let current = conversation::Entity::find_by_id(cid).one(&db.conn).await.unwrap().unwrap();
        let mut model: conversation::ActiveModel = current.into();
        model.deleted_at = Set(Some(Utc::now()));
        model.update(&db.conn).await.unwrap();
        assert!(apply_conversation_turn_todo_sync(&db.conn, meta(cid, "deleted", HashMap::new()), Some(r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"Wrong"}]}</codeg-todo>"#), &EventEmitter::Noop).await.unwrap().is_none());
        assert!(linked_rows(&db.conn, cid).await.unwrap().is_empty());
    }
}
