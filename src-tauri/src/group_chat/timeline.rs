use std::collections::HashSet;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction,
    DbBackend, DbErr, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Set,
    Statement, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{authority, binding, room_run, timestamp, GroupChatRoom, GroupMemberSpec};
use crate::{
    acp::delegation::types::DelegationRoomPost,
    app_error::{AppCommandError, AppErrorCode},
    db::entities::{
        conversation, delegation_task, group_chat_message as messages,
        group_chat_room_state as rooms, room_delivery_receipt as receipts,
        room_member_session as members, room_run as runs,
    },
    db::service::todo_service::dispatch,
    models::{group_chat::*, DbConversationDetail},
    web::event_bridge::{emit_event, EventEmitter},
};

mod delivery;
pub(crate) mod mention;
pub(super) use mention::revoke_pending as revoke_mentions;
use room_run::GroupChatRuntime;

const LIVE_DELIVERY: [&str; 4] = ["queued", "reserved", "sending", "running"];
const MAX_PREVIEW_BYTES: usize = 256 * 1024;
const UNCONFIRMED_DELIVERY: [&str; 2] = ["ack_timeout", "response_unconfirmed"];

/// Restoring a database snapshot cannot restore its process ownership.
/// Even a queued receipt might have gone out after the snapshot was made.
pub(super) async fn quarantine_restored_execution(
    conn: &DatabaseConnection,
) -> Result<(), AppCommandError> {
    let tx = authority::writer(conn).await?;
    tx.execute(sql(
        "UPDATE group_chat_room_state SET state_rev=state_rev+1, updated_at=?
         WHERE room_id IN (SELECT room_id FROM room_run
                           WHERE state IN ('active','collecting','stopping') OR blind_state='private')",
        [now().into()],
    )).await.map_err(db)?;
    tx.execute(sql(
        "UPDATE delegation_workspace_lease SET released_at=?, process_identity_json=NULL
         WHERE released_at IS NULL AND (
             holder_task_id IN (SELECT task_id FROM delegation_task WHERE room_id IS NOT NULL)
             OR lease_group_id IN (
                 SELECT l.lease_group_id FROM delegation_workspace_lease l
                 JOIN room_delivery_receipt d ON l.lease_id=d.lease_ref
             )
             OR lease_group_id IN (
                 SELECT json_extract(e.value,'$.workspace_lease_group_id') FROM room_run r, json_each(r.control_outbox_json) e
             )
         )",
        [now().into()],
    )).await.map_err(db)?;
    tx.execute_unprepared(
        "UPDATE group_chat_message SET visibility='void' WHERE visibility='private';
         UPDATE room_run SET blind_state='void' WHERE blind_state='private';
         DELETE FROM app_metadata WHERE key GLOB 'group_chat.wiki_use.*';",
    )
    .await
    .map_err(db)?;
    tx.execute(sql(
        "UPDATE room_run SET state='stopped', close_reason='backup_restored', finished_at=?
         WHERE state IN ('active','collecting','stopping')",
        [now().into()],
    ))
    .await
    .map_err(db)?;
    tx.execute(sql(
        "UPDATE room_delivery_receipt SET status='delivery_unknown', reason_code='backup_restored',
             owner_instance=NULL, lease_ref=NULL, lease_fence=NULL, expires_at=NULL, updated_at=?
         WHERE status IN ('queued','reserved','sending','running')
            OR (status='delivery_unknown' AND reason_code IN ('ack_timeout','response_unconfirmed'))",
        [now().into()],
    ))
    .await
    .map_err(db)?;
    tx.execute(sql(
        "UPDATE delegation_task SET status='canceled', stop_reason='backup_restored', error_code='canceled',
             owner_instance=NULL, execution_identity_json=NULL, released_at=?, finished_at=?, updated_at=?
         WHERE room_id IS NOT NULL AND status IN ('reserved','running','stopping')",
        [now().into(), now().into(), now().into()],
    )).await.map_err(db)?;
    tx.execute(sql(
        "UPDATE delegation_task SET owner_instance=NULL, execution_identity_json=NULL,
             released_at=COALESCE(released_at, ?) WHERE room_id IS NOT NULL AND owner_instance IS NOT NULL",
        [now().into()],
    )).await.map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(())
}

fn pending_delivery(row: &receipts::Model) -> bool {
    LIVE_DELIVERY.contains(&row.status.as_str())
        || row.status == "delivery_unknown"
            && row.reason_code.as_deref().is_some_and(|reason| UNCONFIRMED_DELIVERY.contains(&reason))
}

/// Peer startup is event-driven. A focused first client can enable its
/// incremental pull when a second runtime opens the same directory.
pub(crate) fn observe_peer_starts(data_dir: &std::path::Path, emitter: EventEmitter) {
    use notify::{EventKind, RecursiveMode, Watcher};
    use std::{
        collections::HashMap,
        path::PathBuf,
        sync::{Mutex, OnceLock},
    };

    static WATCHERS: OnceLock<Mutex<HashMap<PathBuf, notify::RecommendedWatcher>>> =
        OnceLock::new();
    let dir = data_dir.join("delegation-owners");
    let projection_dir = data_dir.join("group-chats");
    let owner_dir = dir.clone();
    let mut watchers = WATCHERS
        .get_or_init(Default::default)
        .lock()
        .expect("group chat peer watchers");
    if watchers.contains_key(&dir) {
        return;
    }
    let handle = tokio::runtime::Handle::current();
    let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else {
            return;
        };
        if matches!(event.kind, EventKind::Create(_) | EventKind::Modify(_))
            && event.paths.iter().any(|path| path.file_name().is_some_and(|name| name == "rooms.json"))
        {
            // The file only wakes the existing Sidecar subscription. Its
            // response is based exclusively on the live SQLite capability.
            crate::acp::delegation::listener::notify_tools_changed();
        }
        if matches!(event.kind, EventKind::Create(_))
            && event.paths.iter().any(|path| path.parent() == Some(owner_dir.as_path()))
        {
            let emitter = emitter.clone();
            handle.spawn(async move {
                // The owner obtains its lock immediately after creating the
                // marker. Coalesce visibility with that acquisition.
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                emit_event(&emitter, "group-chat://peer", json!({}));
            });
        }
    });
    match watcher.and_then(|mut watcher| {
        watcher.watch(&dir, RecursiveMode::NonRecursive)?;
        if projection_dir.is_dir() {
            watcher.watch(&projection_dir, RecursiveMode::NonRecursive)?;
        }
        Ok(watcher)
    }) {
        Ok(watcher) => {
            watchers.insert(dir, watcher);
        }
        Err(error) => tracing::debug!(%error, "Could not watch group chat runtime markers"),
    }
}

fn sql(query: &str, values: impl IntoIterator<Item = sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, query, values)
}

fn db(error: DbErr) -> AppCommandError {
    AppCommandError::from(crate::db::error::DbError::from(error))
}

fn invalid(message: &str) -> AppCommandError {
    AppCommandError::invalid_input(message)
}

fn revision(value: &str) -> Result<i64, AppCommandError> {
    value
        .parse::<i64>()
        .ok()
        .filter(|x| *x >= 0 && x.to_string() == value)
        .ok_or_else(|| invalid("Expected a nonnegative decimal string"))
}

fn id(value: &str) -> Result<(), AppCommandError> {
    if value.is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
        return Err(invalid("Invalid group chat identifier"));
    }
    Ok(())
}

fn digest(value: &impl serde::Serialize) -> String {
    let bytes = serde_json::to_vec(value).expect("timeline payload serializes");
    format!("{:x}", Sha256::digest(bytes))
}

fn now() -> String {
    timestamp(chrono::Utc::now())
}

fn member<'a>(room: &'a GroupChatRoom, member_id: &str) -> Option<&'a GroupMemberSpec> {
    std::iter::once(&room.lead)
        .chain(&room.members)
        .find(|m| m.id == member_id)
}

pub(crate) async fn authorized_room(
    runtime: &GroupChatRuntime,
    room_id: &str,
) -> Result<GroupChatRoom, AppCommandError> {
    authority::ensure(&runtime.conn, &runtime.data_dir).await?;
    let room = authority::room(&runtime.conn, room_id).await?;
    if runtime.web {
        binding::authorize_web_room(&runtime.conn, &runtime.data_dir, &room).await?;
    }
    Ok(room)
}

async fn state(
    conn: &impl ConnectionTrait,
    room_id: &str,
) -> Result<rooms::Model, AppCommandError> {
    rooms::Entity::find_by_id(room_id.to_owned())
        .one(conn)
        .await
        .map_err(db)?
        .ok_or_else(|| AppCommandError::not_found("Group chat room not found"))
}

pub(super) async fn active(
    conn: &impl ConnectionTrait,
    room_id: &str,
) -> Result<rooms::Model, AppCommandError> {
    let row = state(conn, room_id).await?;
    match row.lifecycle.as_str() {
        "active" => Ok(row),
        "rebinding" => Err(AppCommandError::new(
            AppErrorCode::RoomRebinding,
            "The group chat workspace is changing",
        )),
        "deleting" => Err(AppCommandError::new(
            AppErrorCode::RoomDeleting,
            "The group chat room is being deleted",
        )),
        _ => Err(AppCommandError::not_found("Group chat room not found")),
    }
}

fn unchanged(before: &GroupChatRoom, after: &rooms::Model) -> Result<(), AppCommandError> {
    if before.binding_rev == after.binding_rev {
        Ok(())
    } else {
        Err(AppCommandError::new(
            AppErrorCode::BindingRevConflict,
            "The group chat workspace changed",
        ))
    }
}

pub(crate) fn notify(emitter: &EventEmitter, room_id: &str) {
    emit_event(emitter, "group-chat://timeline", json!({"roomId": room_id}));
}

async fn next_seq(tx: &DatabaseTransaction, room_id: &str) -> Result<i64, AppCommandError> {
    tx.query_one(sql(
        "UPDATE group_chat_room_state SET last_public_seq = last_public_seq + 1
         WHERE room_id = ? AND last_public_seq < 9223372036854775807 RETURNING last_public_seq",
        [room_id.into()],
    ))
    .await
    .map_err(db)?
    .ok_or_else(|| AppCommandError::task_execution_failed("Group chat sequence exhausted"))?
    .try_get("", "last_public_seq")
    .map_err(db)
}

fn delivery(d: receipts::Model) -> GroupChatDelivery {
    GroupChatDelivery {
        receipt_id: d.receipt_id,
        run_id: d.run_id,
        target_member_id: d.target_member_id,
        request_id: d.request_id,
        status: d.status,
        reason_code: d.reason_code,
        turn_key: d.turn_key,
        binding_rev: d.binding_rev.to_string(),
        session_epoch: d.session_epoch.map(|x| x.to_string()),
        context_from_seq: d.context_from_seq.map(|x| x.to_string()),
        context_through_seq: d.context_through_seq.map(|x| x.to_string()),
        trigger_seq: d.trigger_seq.map(|x| x.to_string()),
        mention_source_message_id: (d.origin == "member_mention").then_some(d.source_message_id).flatten(),
        mention_free_summary: d.origin == "member_mention" && d.pair_low.is_none(),
        connection_id: None,
        blocking_prompts: None,
    }
}

fn message(m: messages::Model) -> GroupChatTimelineMessage {
    let mention_rejections = mention::StoredFeedback::from_message(&m)
        .map(|feedback| feedback.rejections).unwrap_or_default();
    let client_message_id = if m.sender_kind == "user" {
        serde_json::from_str::<(String, String)>(&m.idempotency_key)
            .ok()
            .map(|(_, id)| id)
    } else {
        None
    };
    let post_id = if m.sender_kind == "member" {
        serde_json::from_str::<(String, String, String)>(&m.idempotency_key)
            .ok()
            .filter(|(origin, sender, _)| {
                origin == "mcp" && m.member_id.as_ref() == Some(sender)
            })
            .map(|(_, _, id)| id)
    } else {
        None
    };
    GroupChatTimelineMessage {
        message_id: m.message_id,
        room_id: m.room_id,
        run_id: m.run_id,
        round_no: m.round_no.to_string(),
        seq: m.seq.expect("public page has a sequence").to_string(),
        visibility: m.visibility,
        sender_kind: m.sender_kind,
        member_id: m.member_id,
        sender_snapshot: serde_json::from_str(&m.sender_snapshot_json)
            .unwrap_or_else(|_| json!({})),
        agent_type: m.agent_type,
        kind: m.kind,
        body_md: m.body_md,
        mention_member_ids: serde_json::from_str(&m.mentions_json).unwrap_or_default(),
        source_conversation_id: m.source_conversation_id,
        source_turn_key: m.source_turn_key,
        reply_to_seq: m.reply_to_seq.map(|x| x.to_string()),
        artifact_ref: m.artifact_ref,
        task_id: m.task_id,
        client_message_id,
        post_id,
        mention_relay: None,
        mention_rejections,
        mention_deliveries: Vec::new(),
        created_at: m.created_at,
        published_at: m.published_at,
    }
}

fn delivery_query(room_id: &str, run_id: &str) -> sea_orm::Select<receipts::Entity> {
    receipts::Entity::find()
        .filter(receipts::Column::RoomId.eq(room_id))
        .filter(receipts::Column::RunId.eq(run_id))
        // Delegation receipts authorize posts. The broker owns their turns.
        .filter(receipts::Column::Origin.ne("delegation"))
}

pub(crate) async fn get_deliveries(
    runtime: GroupChatRuntime,
    room_id: String,
    run_id: String,
    client_message_id: Option<String>,
) -> Result<Vec<GroupChatDelivery>, AppCommandError> {
    authorized_room(&runtime, &room_id).await?;
    id(&run_id)?;
    let mut query = delivery_query(&room_id, &run_id);
    if let Some(req) = client_message_id {
        id(&req)?;
        query = query.filter(receipts::Column::RequestId.eq(req));
    }
    let mut rows = query
        .order_by_asc(receipts::Column::TargetMemberId)
        .all(&runtime.conn)
        .await
        .map_err(db)?
        .into_iter()
        .map(delivery)
        .collect::<Vec<_>>();
    attach_blocking_prompts(&runtime, &room_id, &mut rows).await?;
    Ok(rows)
}

async fn attach_blocking_prompts(
    runtime: &GroupChatRuntime,
    room_id: &str,
    deliveries: &mut [GroupChatDelivery],
) -> Result<(), AppCommandError> {
    for delivery in deliveries.iter_mut().filter(|row| {
        matches!(row.status.as_str(), "sending" | "running")
            || row.status == "delivery_unknown" && row.reason_code.as_deref() == Some("ack_timeout")
    }) {
        let row = runtime.conn.query_one(sql(
            "SELECT b.conversation_id FROM room_delivery_receipt d
             JOIN room_member_session b ON b.binding_id=d.binding_id
             JOIN room_run r ON r.room_id=d.room_id AND r.run_id=d.run_id
             JOIN group_chat_room_state s ON s.room_id=d.room_id
             JOIN conversation c ON c.id=b.conversation_id
             WHERE d.receipt_id=? AND d.room_id=? AND d.binding_rev=s.binding_rev
               AND (d.status IN ('sending','running') OR (d.status='delivery_unknown' AND d.reason_code='ack_timeout'))
               AND r.blind_state IN ('off','published')
               AND s.lifecycle='active' AND b.ownership='owned' AND b.retired_at IS NULL
               AND c.group_room_id=d.room_id AND c.deleted_at IS NULL",
            [delivery.receipt_id.as_str().into(), room_id.into()],
        )).await.map_err(db)?;
        let Some(row) = row else {
            continue;
        };
        let conversation_id = row.try_get("", "conversation_id").map_err(db)?;
        if session_read_blocked(&runtime.conn, conversation_id).await? {
            continue;
        }
        let Some(connection_id) = runtime
            .manager
            .find_connection_by_conversation_id(conversation_id)
            .await
        else {
            continue;
        };
        let Some(snapshot) = runtime.manager.get_state(&connection_id).await else {
            continue;
        };
        let snapshot = snapshot.read().await;
        if !snapshot
            .group_chat_activity
            .as_ref()
            .is_some_and(|receipt| receipt.op_id == delivery.receipt_id)
        {
            continue;
        }
        if snapshot.pending_permission.is_some()
            || snapshot.pending_question.is_some()
            || snapshot.pending_plan_approval.is_some()
        {
            delivery.connection_id = Some(connection_id);
            let mut prompts = json!({
                "pending_permission": snapshot.pending_permission,
                "pending_question": snapshot.pending_question,
                "pending_plan_approval": snapshot.pending_plan_approval,
            });
            redact_grant_values(&mut prompts);
            delivery.blocking_prompts = Some(prompts);
        }
    }
    Ok(())
}

async fn control(
    conn: &impl ConnectionTrait,
    run: &runs::Model,
    rev: i64,
) -> Result<GroupChatTimelineControl, AppCommandError> {
    let deliveries = delivery_query(&run.room_id, &run.run_id)
        .all(conn)
        .await
        .map_err(db)?;
    let participants: Vec<String> = serde_json::from_str(&run.blind_participants_json)
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    let done = deliveries
        .iter()
        .filter(|d| {
            participants.contains(&d.target_member_id)
                && !LIVE_DELIVERY.contains(&d.status.as_str())
                && d.status != "delivery_unknown"
        })
        .count();
    Ok(GroupChatTimelineControl {
        round: room_run::timeline_status(conn, run, rev).await?,
        blind_state: run.blind_state.clone(),
        blind_deadline_at: run.blind_deadline_at.clone(),
        blind_completed: done as u64,
        blind_total: participants.len() as u64,
        deliveries: deliveries.into_iter().map(delivery).collect(),
    })
}

pub(crate) async fn list(
    runtime: GroupChatRuntime,
    request: GroupChatListMessagesRequest,
) -> Result<GroupChatTimelinePage, AppCommandError> {
    let visible = authorized_room(&runtime, &request.room_id).await?;
    let after = request
        .after_seq
        .as_deref()
        .map(revision)
        .transpose()?
        .unwrap_or(0);
    let known = request
        .known_state_rev
        .as_deref()
        .map(revision)
        .transpose()?;
    let limit = u64::from(request.limit.unwrap_or(100).clamp(1, 200));
    let room_id = &request.room_id;
    if let Some(run) = room_run::open_run(&runtime.conn, room_id)
        .await
        .map_err(db)?
    {
        if overdue(&run) {
            release_due(&runtime, &run).await?;
        }
        delivery::wake(runtime.clone(), room_id.clone(), run.run_id);
    }
    let tx = runtime.conn.begin().await.map_err(db)?;
    let room = state(&tx, room_id).await?;
    let reset_required =
        after > room.last_public_seq || known.is_some_and(|rev| rev > room.state_rev);
    unchanged(&visible, &room)?;
    if room.lifecycle == "deleted" {
        return Err(AppCommandError::not_found("Group chat room not found"));
    }
    let mut rows = messages::Entity::find()
        .filter(messages::Column::RoomId.eq(room_id.as_str()))
        .filter(messages::Column::Visibility.eq("public"))
        .filter(messages::Column::Seq.gt(after))
        .order_by_asc(messages::Column::Seq)
        .limit(limit + 1)
        .all(&tx)
        .await
        .map_err(db)?;
    let has_more = rows.len() as u64 > limit;
    rows.truncate(limit as usize);
    let next = rows.last().and_then(|x| x.seq).unwrap_or(after);
    let mut control_state = match room_run::latest(&tx, room_id).await.map_err(db)? {
        Some(run) => Some(control(&tx, &run, room.state_rev).await?),
        None => None,
    };
    let items = mention::project_messages(&tx, room_id, rows).await?;
    tx.commit().await.map_err(db)?;
    if let Some(control) = &mut control_state {
        attach_blocking_prompts(&runtime, room_id, &mut control.deliveries).await?;
    }
    Ok(GroupChatTimelinePage {
        items,
        next_after_seq: next.to_string(),
        has_more,
        last_public_seq: room.last_public_seq.to_string(),
        state_rev: room.state_rev.to_string(),
        binding_rev: room.binding_rev.to_string(),
        mention_policy: mention::snapshot(&room),
        member_mentions_available: visible.mode == GroupChatMode::Group
            && runtime.manager.delegation_broker().is_some()
            && crate::acp::connection::locate_codeg_mcp_binary().is_some(),
        control_state,
        legacy_history_ref: room
            .legacy_history_ref_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?,
        shared_directory: delivery::shared_directory(&runtime).await,
        reset_required,
    })
}

async fn found_send(
    tx: &DatabaseTransaction,
    room_id: &str,
    key: &str,
    request_hash: &str,
    request_id: &str,
) -> Result<Option<GroupChatSendResult>, AppCommandError> {
    if let Some(receipt) = super::send::compatibility_receipt(tx, room_id, request_id).await? {
        return Err(AppCommandError::new(
            AppErrorCode::IdempotencyConflict,
            "This message ID belongs to a legacy send. Check its saved receipt to reconcile delivery.",
        )
        .with_data(json!({ "clientMessageId": request_id, "status": receipt.status })));
    }
    let Some(m) = messages::Entity::find()
        .filter(messages::Column::RoomId.eq(room_id))
        .filter(messages::Column::IdempotencyKey.eq(key))
        .one(tx)
        .await
        .map_err(db)?
    else {
        return Ok(None);
    };
    if m.request_hash != request_hash {
        return Err(AppCommandError::new(
            AppErrorCode::IdempotencyConflict,
            "This message ID already names another request",
        ));
    }
    let run = load_run(tx, room_id, &m.run_id).await?;
    let rev = state(tx, room_id).await?.state_rev;
    let deliveries = delivery_query(room_id, &run.run_id)
        .filter(receipts::Column::RequestId.eq(request_id))
        .order_by_asc(receipts::Column::TargetMemberId)
        .all(tx)
        .await
        .map_err(db)?;
    Ok(Some(send_result(&m, &run, rev, deliveries)))
}

fn send_result(
    m: &messages::Model,
    run: &runs::Model,
    rev: i64,
    deliveries: Vec<receipts::Model>,
) -> GroupChatSendResult {
    GroupChatSendResult {
        message_id: m.message_id.clone(),
        seq: m.seq.expect("user messages are public").to_string(),
        run_id: run.run_id.clone(),
        generation: run.generation.to_string(),
        state_rev: rev.to_string(),
        deliveries: deliveries.into_iter().map(delivery).collect(),
    }
}

pub(crate) async fn send(
    runtime: GroupChatRuntime,
    request: GroupChatSendRequest,
    previous: Option<(String, String)>,
) -> Result<GroupChatSendResult, AppCommandError> {
    let room = authorized_room(&runtime, &request.room_id).await?;
    // Native ACP adapters can write transcripts and shared files outside
    // Codeg's event filter. Reserve a blind round only with an attested
    // execution boundary, which the current production adapters lack.
    let result = reserve_send(&runtime.conn, &room, request, previous, false, runtime.web).await?;
    notify(&runtime.emitter, &room.id);
    delivery::wake(runtime, room.id, result.run_id.clone());
    Ok(result)
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TodoContinuationRoom {
    pub(crate) room_id: String,
    member_id: String,
    binding_id: String,
    binding_rev: String,
    session_epoch: String,
    conversation_id: i32,
}

pub(crate) async fn todo_continuation_room(
    conn: &impl ConnectionTrait,
    room_id: &str,
    conversation_id: i32,
) -> Result<TodoContinuationRoom, AppCommandError> {
    let anchor = active(conn, room_id).await?;
    let room = authority::room(conn, room_id).await?;
    let binding = authority::live_binding(conn, room_id, conversation_id).await?;
    if member(&room, &binding.member_id).is_none()
        || (room.mode == GroupChatMode::Team && binding.member_id != room.lead.id)
    {
        return Err(AppCommandError::new(
            AppErrorCode::GroupChatSessionChanged,
            "The original conversation no longer receives messages in this room",
        ));
    }
    if let Some(run) = room_run::open_run(conn, room_id).await.map_err(db)? {
        return Err(room_run::closing_error(&run));
    }
    Ok(TodoContinuationRoom {
        room_id: room_id.to_owned(),
        member_id: binding.member_id,
        binding_id: binding.binding_id,
        binding_rev: anchor.binding_rev.to_string(),
        session_epoch: binding.session_epoch.to_string(),
        conversation_id,
    })
}

pub(crate) async fn send_todo_continuation(
    runtime: GroupChatRuntime,
    target: &TodoContinuationRoom,
    dispatch_id: &str,
    text: String,
) -> Result<(), AppCommandError> {
    let room = authorized_room(&runtime, &target.room_id).await?;
    let request = GroupChatSendRequest {
        room_id: target.room_id.clone(),
        client_message_id: crate::db::service::todo_service::dispatch::dispatch_ref(dispatch_id),
        text,
        mention_member_ids: vec![target.member_id.clone()],
        blind: None,
        expected_binding_rev: target.binding_rev.clone(),
    };
    let result = reserve_send_inner(&runtime.conn, &room, request, None, false, runtime.web, Some(target), None).await?;
    notify(&runtime.emitter, &room.id);
    delivery::wake(runtime, room.id, result.run_id);
    Ok(())
}

async fn reserve_send(
    db_conn: &DatabaseConnection,
    authorized: &GroupChatRoom,
    request: GroupChatSendRequest,
    previous: Option<(String, String)>,
    isolated: bool,
    web: bool,
) -> Result<GroupChatSendResult, AppCommandError> {
    reserve_send_inner(db_conn, authorized, request, previous, isolated, web, None, None).await
}

#[allow(clippy::too_many_arguments)]
async fn reserve_send_inner(
    db_conn: &DatabaseConnection,
    authorized: &GroupChatRoom,
    mut request: GroupChatSendRequest,
    previous: Option<(String, String)>,
    isolated: bool,
    web: bool,
    todo_source: Option<&TodoContinuationRoom>,
    summary_for: Option<&str>,
) -> Result<GroupChatSendResult, AppCommandError> {
    id(&request.room_id)?;
    id(&request.client_message_id)?;
    if todo_source.is_none() && request.client_message_id.starts_with(dispatch::DISPATCH_REF_PREFIX) {
        return Err(invalid("Reserved TODO dispatch request ID"));
    }
    let expected_binding = revision(&request.expected_binding_rev)?;
    let expected_state = previous
        .as_ref()
        .map(|(run, rev)| {
            id(run)?;
            revision(rev)
        })
        .transpose()?;
    if request.text.trim().is_empty() {
        return Err(invalid("Group chat text must be nonempty"));
    }
    if request.mention_member_ids.len() > 64 {
        return Err(invalid("Too many group chat recipients"));
    }
    let mut mentions = HashSet::new();
    request
        .mention_member_ids
        .retain(|member_id| mentions.insert(member_id.clone()));
    request.mention_member_ids.sort_unstable();
    let key = json!(["user", request.client_message_id]).to_string();
    let hash = match summary_for {
        Some(run) => digest(&(&request, run)),
        None => digest(&(&request, &previous)),
    };
    let tx = room_run::begin_write(db_conn, &request.room_id).await?;
    let anchor = active(&tx, &request.room_id).await?;
    unchanged(authorized, &anchor)?;
    if let Some(result) = found_send(
        &tx,
        &request.room_id,
        &key,
        &hash,
        &request.client_message_id,
    )
    .await?
    {
        tx.commit().await.map_err(db)?;
        return Ok(result);
    }
    if anchor.binding_rev != expected_binding {
        return Err(AppCommandError::new(
            AppErrorCode::BindingRevConflict,
            "The group chat workspace changed",
        ));
    }
    let room = authority::room(&tx, &request.room_id).await?;
    if let Some(source) = todo_source {
        let current = todo_continuation_room(&tx, &room.id, source.conversation_id).await?;
        if &current != source {
            return Err(AppCommandError::new(
                AppErrorCode::GroupChatSessionChanged,
                "The original conversation segment changed",
            ));
        }
        let dispatch_id = request.client_message_id.strip_prefix(dispatch::DISPATCH_REF_PREFIX)
            .ok_or_else(|| invalid("Missing TODO dispatch operation"))?;
        dispatch::check_room_delivery_in(
            &tx, dispatch_id, source.conversation_id,
        ).await?;
    }
    for member_id in &request.mention_member_ids {
        if member(&room, member_id).is_none() {
            return Err(invalid("A group chat member was removed")
                .with_i18n(MENTION_MEMBERS_REMOVED_KEY, Default::default()));
        }
    }
    let blind = request.blind.unwrap_or(room.blind_default);
    if blind && !isolated {
        return Err(AppCommandError::new(
            AppErrorCode::BlindIsolationUnavailable,
            "This agent runtime cannot isolate blind review transcripts and workspace output",
        ));
    }
    if let Some(run) = room_run::open_run(&tx, &room.id).await.map_err(db)? {
        return Err(room_run::closing_error(&run));
    }
    let latest = room_run::latest(&tx, &room.id).await.map_err(db)?;
    if summary_for.is_some_and(|id| latest.as_ref().is_none_or(|run| run.run_id != id)) {
        return Err(AppCommandError::new(AppErrorCode::GroupChatSessionChanged, "The group chat round changed"));
    }
    let run_id = Uuid::new_v4().to_string();
    let (cycle, round, max_rounds) = match &previous {
        Some((previous_run, _)) => {
            let prior = latest
                .as_ref()
                .filter(|r| r.run_id == *previous_run && expected_state == Some(anchor.state_rev))
                .ok_or_else(|| {
                    AppCommandError::new(
                        AppErrorCode::GroupChatSessionChanged,
                        "The previous round or its revision changed",
                    )
                })?;
            if prior.round_no >= prior.max_rounds {
                return Err(AppCommandError::new(
                    AppErrorCode::RoomBudgetExhausted,
                    "The group chat round limit was reached",
                ));
            }
            (
                prior.cycle_root_id.clone(),
                prior.round_no + 1,
                prior.max_rounds,
            )
        }
        None => (run_id.clone(), 1, i64::from(room.max_rounds)),
    };
    let generation = latest
        .map_or(0, |r| r.generation)
        .checked_add(1)
        .ok_or_else(|| AppCommandError::task_execution_failed("Group chat generation exhausted"))?;
    let lead_only = room.mode == GroupChatMode::Team || request.mention_member_ids.is_empty();
    let targets = if lead_only {
        vec![room.lead.id.clone()]
    } else {
        request.mention_member_ids.clone()
    };
    let ts = now();
    let run = runs::ActiveModel {
        room_id: Set(room.id.clone()),
        run_id: Set(run_id.clone()),
        generation: Set(generation),
        cycle_root_id: Set(cycle),
        round_no: Set(round),
        max_rounds: Set(max_rounds),
        state: Set(if blind { "collecting" } else { "active" }.into()),
        blind_state: Set(if blind { "private" } else { "off" }.into()),
        blind_deadline_at: Set(
            blind.then(|| timestamp(chrono::Utc::now() + chrono::Duration::seconds(180)))
        ),
        blind_participants_json: Set(if blind {
            json!(targets).to_string()
        } else {
            "[]".into()
        }),
        created_at: Set(ts.clone()),
        ..Default::default()
    }
    .insert(&tx)
    .await
    .map_err(db)?;
    if targets.len() >= run.max_posts as usize {
        return Err(AppCommandError::new(
            AppErrorCode::RoomBudgetExhausted,
            "The group chat message limit was reached",
        ));
    }
    let seq = next_seq(&tx, &room.id).await?;
    let m = messages::ActiveModel {
        message_id: Set(Uuid::new_v4().to_string()),
        room_id: Set(room.id.clone()),
        run_id: Set(run_id.clone()),
        round_no: Set(round),
        seq: Set(Some(seq)),
        visibility: Set("public".into()),
        sender_kind: Set("user".into()),
        kind: Set("chat".into()),
        body_md: Set(request.text),
        mentions_json: Set(json!(request.mention_member_ids).to_string()),
        idempotency_key: Set(key),
        request_hash: Set(hash.clone()),
        created_at: Set(ts.clone()),
        published_at: Set(Some(ts.clone())),
        ..Default::default()
    }
    .insert(&tx)
    .await
    .map_err(db)?;
    let mut deliveries = Vec::with_capacity(targets.len());
    for member_id in targets {
        deliveries.push(
            receipts::ActiveModel {
                receipt_id: Set(Uuid::new_v4().to_string()),
                room_id: Set(room.id.clone()),
                run_id: Set(run_id.clone()),
                round_no: Set(round),
                target_member_id: Set(member_id),
                request_id: Set(request.client_message_id.clone()),
                request_hash: Set(if web {
                    format!("web:{hash}")
                } else {
                    hash.clone()
                }),
                origin: Set(if summary_for.is_some() { "user_summary" } else if lead_only { "lead" } else { "user_direct" }.into()),
                binding_rev: Set(anchor.binding_rev),
                binding_id: Set(todo_source.map(|source| source.binding_id.clone())),
                session_epoch: Set(todo_source.map(|source| revision(&source.session_epoch)).transpose()?),
                source_message_id: Set(Some(m.message_id.clone())),
                trigger_seq: Set(Some(seq)),
                turn_key: Set(Some(Uuid::new_v4().to_string())),
                created_at: Set(ts.clone()),
                updated_at: Set(ts.clone()),
                ..Default::default()
            }
            .insert(&tx)
            .await
            .map_err(db)?,
        );
    }
    let rev = room_run::bump(&tx, &room.id).await?;
    tx.commit().await.map_err(db)?;
    Ok(send_result(&m, &run, rev, deliveries))
}

pub(crate) async fn request_summary(
    runtime: GroupChatRuntime,
    request: GroupChatRunControlRequest,
) -> Result<GroupChatDelivery, AppCommandError> {
    let room_id = &request.room_id;
    let visible = authorized_room(&runtime, room_id).await?;
    id(&request.run_id)?;
    id(&request.request_id)?;
    let generation = revision(&request.generation)?;
    let request_id = format!("user-summary:{}", request.run_id);
    let tx = room_run::begin_write(&runtime.conn, room_id).await?;
    let anchor = active(&tx, room_id).await?;
    unchanged(&visible, &anchor)?;
    if visible.mode != GroupChatMode::Group {
        return Err(AppCommandError::new(AppErrorCode::NotSupportedInTeamMode, "Team rooms use their existing role summary"));
    }
    let run = load_run(&tx, room_id, &request.run_id).await?;
    if run.generation != generation {
        return Err(AppCommandError::new(AppErrorCode::GroupChatSessionChanged, "The group chat round changed"));
    }
    if let Some(d) = receipts::Entity::find().filter(receipts::Column::RoomId.eq(room_id))
        .filter(receipts::Column::Origin.eq("user_summary"))
        .filter(receipts::Column::RequestId.eq(&request_id))
        .one(&tx).await.map_err(db)?
    {
        tx.commit().await.map_err(db)?;
        delivery::wake(runtime, room_id.clone(), d.run_id.clone());
        return Ok(delivery(d));
    }
    if matches!(run.state.as_str(), "completed" | "stopped") {
        // An explicit user action may start a summary-only run after the
        // prior run ends. It does not reopen or advance that run's cycle.
        tx.commit().await.map_err(db)?;
        let send = GroupChatSendRequest {
            room_id: room_id.clone(), client_message_id: request_id,
            text: "Please summarize the room discussion.".into(),
            mention_member_ids: Vec::new(), blind: Some(false),
            expected_binding_rev: anchor.binding_rev.to_string(),
        };
        let mut sent = reserve_send_inner(&runtime.conn, &visible, send, None, false, runtime.web, None, Some(&run.run_id)).await?;
        notify(&runtime.emitter, room_id);
        delivery::wake(runtime, room_id.clone(), sent.run_id);
        return sent.deliveries.pop().ok_or_else(|| invalid("Missing summary receipt"));
    }
    if run.state != "active" || run.blind_state == "private" {
        return Err(room_run::closing_error(&run));
    }
    if !mention::has_final_capacity(&tx, &run, &visible.lead.id).await? {
        return Err(AppCommandError::new(AppErrorCode::RoomBudgetExhausted, "The group chat message limit was reached"));
    }
    let source = messages::Entity::find().filter(messages::Column::RoomId.eq(room_id))
        .filter(messages::Column::RunId.eq(&run.run_id))
        .filter(messages::Column::Visibility.eq("public"))
        .order_by_desc(messages::Column::Seq).one(&tx).await.map_err(db)?
        .ok_or_else(|| invalid("The group chat has no public discussion to summarize"))?;
    let ts = now();
    let d = receipts::ActiveModel {
        receipt_id: Set(Uuid::new_v4().to_string()),
        room_id: Set(room_id.clone()),
        run_id: Set(run.run_id.clone()),
        round_no: Set(run.round_no),
        target_member_id: Set(visible.lead.id),
        request_id: Set(request_id),
        request_hash: Set(if runtime.web { "web:user-summary".into() } else { "user-summary".into() }),
        origin: Set("user_summary".into()),
        binding_rev: Set(anchor.binding_rev),
        source_message_id: Set(Some(source.message_id)),
        trigger_seq: Set(source.seq),
        turn_key: Set(Some(Uuid::new_v4().to_string())),
        created_at: Set(ts.clone()),
        updated_at: Set(ts),
        ..Default::default()
    }.insert(&tx).await.map_err(db)?;
    room_run::bump(&tx, room_id).await?;
    tx.commit().await.map_err(db)?;
    notify(&runtime.emitter, room_id);
    delivery::wake(runtime, room_id.clone(), run.run_id);
    Ok(delivery(d))
}

async fn load_run(
    conn: &impl ConnectionTrait,
    room: &str,
    run: &str,
) -> Result<runs::Model, AppCommandError> {
    runs::Entity::find_by_id((room.to_owned(), run.to_owned()))
        .one(conn)
        .await
        .map_err(db)?
        .ok_or_else(|| AppCommandError::not_found("Group chat round not found"))
}

fn overdue(run: &runs::Model) -> bool {
    run.blind_state == "private"
        && run
            .blind_deadline_at
            .as_ref()
            .is_some_and(|value| value <= &now())
}

async fn release_due(runtime: &GroupChatRuntime, run: &runs::Model) -> Result<(), AppCommandError> {
    let tx = room_run::begin_write(&runtime.conn, &run.room_id).await?;
    let current = load_run(&tx, &run.room_id, &run.run_id).await?;
    let changed = if overdue(&current) {
        let published = publish(&tx, &current, true).await?;
        if published {
            room_run::settle_if_drained(&tx, &run.room_id, Some(&run.run_id)).await?;
        }
        published
    } else {
        false
    };
    tx.commit().await.map_err(db)?;
    if changed {
        notify(&runtime.emitter, &run.room_id);
    }
    Ok(())
}

pub(crate) async fn publish_blind(
    runtime: GroupChatRuntime,
    request: GroupChatRunControlRequest,
) -> Result<GroupChatTimelineControl, AppCommandError> {
    let visible = authorized_room(&runtime, &request.room_id).await?;
    id(&request.request_id)?;
    id(&request.run_id)?;
    let generation = revision(&request.generation)?;
    let tx = room_run::begin_write(&runtime.conn, &request.room_id).await?;
    unchanged(&visible, &active(&tx, &request.room_id).await?)?;
    let run = load_run(&tx, &request.room_id, &request.run_id).await?;
    if run.generation != generation {
        return Err(AppCommandError::not_found("Group chat round not found"));
    }
    if run.blind_state == "off" {
        return Err(invalid("The group chat round does not use blind review"));
    }
    let key = format!(
        "group_chat.blind_publish.{}",
        digest(&(&request.room_id, &request.request_id))
    );
    let value = json!([request.run_id, request.generation]).to_string();
    let old = crate::db::service::app_metadata_service::get_value_conn(&tx, &key).await?;
    if old.as_ref().is_some_and(|old| old != &value) {
        return Err(AppCommandError::new(
            AppErrorCode::IdempotencyConflict,
            "This request ID already names another blind round",
        ));
    }
    let changed = publish(&tx, &run, false).await?;
    if old.is_none() {
        crate::db::service::app_metadata_service::upsert_value(&tx, &key, &value).await?;
    }
    let run = load_run(&tx, &request.room_id, &request.run_id).await?;
    let room = state(&tx, &request.room_id).await?;
    let mut result = control(&tx, &run, room.state_rev).await?;
    tx.commit().await.map_err(db)?;
    attach_blocking_prompts(&runtime, &request.room_id, &mut result.deliveries).await?;
    if changed {
        notify(&runtime.emitter, &request.room_id);
    }
    Ok(result)
}

async fn publish(
    tx: &DatabaseTransaction,
    run: &runs::Model,
    timeout: bool,
) -> Result<bool, AppCommandError> {
    if run.blind_state != "private" || !matches!(run.state.as_str(), "active" | "collecting") {
        return Ok(false);
    }
    active(tx, &run.room_id).await?;
    let rows = messages::Entity::find()
        .filter(messages::Column::RoomId.eq(&run.room_id))
        .filter(messages::Column::RunId.eq(&run.run_id))
        .filter(messages::Column::Visibility.eq("private"))
        .order_by_asc(messages::Column::CreatedAt)
        .order_by_asc(messages::Column::MessageId)
        .all(tx)
        .await
        .map_err(db)?;
    for row in rows {
        let seq = next_seq(tx, &run.room_id).await?;
        let mut update: messages::ActiveModel = row.into();
        update.seq = Set(Some(seq));
        update.visibility = Set("public".into());
        update.published_at = Set(Some(now()));
        update.update(tx).await.map_err(db)?;
    }
    tx.execute(sql(
        "UPDATE room_run SET blind_state = 'published' WHERE room_id = ? AND run_id = ?",
        [run.room_id.as_str().into(), run.run_id.as_str().into()],
    ))
    .await
    .map_err(db)?;
    if timeout {
        tx.execute(sql(
            "UPDATE room_delivery_receipt SET status='failed', reason_code='blind_deadline',
               expires_at=NULL, updated_at=?
             WHERE room_id=? AND run_id=? AND (
                status IN ('queued','reserved','sending','running')
                OR (status='delivery_unknown' AND reason_code IN ('ack_timeout','response_unconfirmed'))
             )",
            [now().into(), run.room_id.as_str().into(), run.run_id.as_str().into()],
        )).await.map_err(db)?;
    }
    room_run::bump(tx, &run.room_id).await?;
    Ok(true)
}

pub(super) async fn cancel(
    tx: &DatabaseTransaction,
    room_id: &str,
    run_id: &str,
) -> Result<Vec<receipts::Model>, AppCommandError> {
    tx.execute(sql(
        "UPDATE room_run SET blind_state = 'void' WHERE room_id = ? AND run_id = ? AND blind_state = 'private'",
        [room_id.into(), run_id.into()],
    )).await.map_err(db)?;
    tx.execute(sql(
        "UPDATE group_chat_message SET visibility = 'void' WHERE room_id = ? AND run_id = ? AND visibility = 'private'",
        [room_id.into(), run_id.into()],
    )).await.map_err(db)?;
    cancel_queued(tx, room_id, run_id, "room_stopped").await
}

pub(super) async fn cancel_queued(
    tx: &DatabaseTransaction,
    room_id: &str,
    run_id: &str,
    reason: &str,
) -> Result<Vec<receipts::Model>, AppCommandError> {
    let canceled = receipts::Entity::find().from_raw_sql(sql(
        "UPDATE room_delivery_receipt SET status = 'canceled', reason_code = ?, updated_at = ?
         WHERE room_id = ? AND run_id = ? AND status = 'queued' RETURNING *",
        [reason.into(), now().into(), room_id.into(), run_id.into()],
    )).all(tx).await.map_err(db)?;
    let mut changed = Vec::new();
    for delivery in canceled {
        if dispatch::record_room_outcome_in(tx, &delivery, "canceled", Some(reason), false).await? {
            changed.push(delivery);
        }
    }
    Ok(changed)
}

pub(super) async fn remaining(
    conn: &impl ConnectionTrait,
    room: &str,
    run: &str,
) -> Result<u64, AppCommandError> {
    remaining_finals(conn, room, run, None).await
}

async fn remaining_finals(
    conn: &impl ConnectionTrait,
    room: &str,
    run: &str,
    member: Option<&str>,
) -> Result<u64, AppCommandError> {
    let row = conn
        .query_one(sql(
            "SELECT COUNT(*) AS pending FROM room_delivery_receipt d
         WHERE d.room_id=? AND d.run_id=? AND (? IS NULL OR d.target_member_id=?) AND (
             d.status IN ('queued','reserved','sending','running')
             OR (d.status='delivery_unknown' AND d.reason_code IN ('ack_timeout','response_unconfirmed'))
             OR (d.reason_code IS NOT 'blind_deadline' AND EXISTS (
                 SELECT 1 FROM delegation_workspace_lease l
                 WHERE l.lease_id=d.lease_ref AND l.released_at IS NULL))
         )",
            [room.into(), run.into(), member.into(), member.into()],
        ))
        .await
        .map_err(db)?
        .ok_or_else(|| AppCommandError::database_error("Missing group chat delivery count"))?;
    row.try_get::<i64>("", "pending")
        .map(|count| count as u64)
        .map_err(db)
}

pub(super) async fn settle_direct(
    tx: &DatabaseTransaction,
    run: &runs::Model,
) -> Result<bool, AppCommandError> {
    if !matches!(run.state.as_str(), "active" | "collecting") {
        return Ok(false);
    }
    let rows = delivery_query(&run.room_id, &run.run_id)
        .filter(receipts::Column::Origin.is_in(["user_direct", "lead", "user_summary"]))
        .all(tx)
        .await
        .map_err(db)?;
    if rows.is_empty() || rows.iter().any(pending_delivery) {
        return Ok(false);
    }
    if run.blind_state == "private" {
        if rows.iter().any(|r| r.status == "delivery_unknown") && !overdue(run) {
            return Ok(false);
        }
        publish(tx, run, overdue(run)).await?;
    }
    Ok(true)
}

struct MemberPost<'a> {
    room: &'a GroupChatRoom,
    run: &'a runs::Model,
    speaker: &'a GroupMemberSpec,
    kind: &'a str,
    body: &'a str,
    source: Option<i32>,
    turn: Option<&'a str>,
    task: Option<&'a str>,
    reply: Option<i64>,
    key: String,
    proactive_hash: Option<&'a str>,
    after_blind_deadline: bool,
}

async fn insert_post(
    tx: &DatabaseTransaction,
    post: MemberPost<'_>,
) -> Result<Option<DelegationRoomPost>, AppCommandError> {
    let open = matches!(post.run.state.as_str(), "active" | "collecting");
    let late_public = post.after_blind_deadline
        && post.run.blind_state == "published"
        && post.run.state == "completed";
    if post.body.trim().is_empty() || post.run.blind_state == "void" || !(open || late_public) {
        return Ok(None);
    }
    let query = messages::Entity::find()
        .filter(messages::Column::RoomId.eq(&post.room.id))
        .filter(messages::Column::RunId.eq(&post.run.run_id));
    if messages::Entity::find()
        .filter(messages::Column::RoomId.eq(&post.room.id))
        .filter(messages::Column::IdempotencyKey.eq(&post.key))
        .one(tx)
        .await
        .map_err(db)?
        .is_some()
    {
        return Ok(None);
    }
    let count = query.clone().count(tx).await.map_err(db)?;
    let per_member = query
        .filter(messages::Column::MemberId.eq(&post.speaker.id))
        .count(tx)
        .await
        .map_err(db)?;
    // Reserve the final replies of admitted turns before allocating a mid-turn post.
    let provisional = post.task.is_some() || post.proactive_hash.is_some();
    let (outstanding, member_outstanding) = if provisional {
        (
            remaining(tx, &post.room.id, &post.run.run_id).await?,
            remaining_finals(tx, &post.room.id, &post.run.run_id, Some(&post.speaker.id)).await?,
        )
    } else {
        (0, 0)
    };
    let limit = if count + outstanding >= post.run.max_posts as u64 {
        Some(("round_post_cap", AppErrorCode::RoomBudgetExhausted))
    } else if per_member + member_outstanding >= post.run.max_posts_per_member as u64 {
        Some(("member_post_cap", AppErrorCode::RateLimited))
    } else {
        None
    };
    if let Some((reason_code, code)) = limit {
        tracing::info!(
            room_id = %post.room.id,
            run_id = %post.run.run_id,
            member_id = %post.speaker.id,
            task_id = ?post.task,
            kind = post.kind,
            reason_code,
            "Group chat post skipped"
        );
        return Ok(Some(DelegationRoomPost::Rejected { reason_code: code }));
    }
    let private = post.run.blind_state == "private";
    let (seq, visibility) = if private {
        (None, "private")
    } else {
        (Some(next_seq(tx, &post.room.id).await?), "public")
    };
    let ts = now();
    let body = redact_turn_grants(post.body);
    messages::ActiveModel {
        message_id: Set(Uuid::new_v4().to_string()),
        room_id: Set(post.room.id.clone()),
        run_id: Set(post.run.run_id.clone()),
        round_no: Set(post.run.round_no),
        seq: Set(seq),
        visibility: Set(visibility.into()),
        sender_kind: Set("member".into()),
        member_id: Set(Some(post.speaker.id.clone())),
        sender_snapshot_json: Set(
            json!({"name": post.speaker.name, "role": post.speaker.role}).to_string(),
        ),
        agent_type: Set(Some(post.speaker.agent_type.clone())),
        kind: Set(post.kind.into()),
        body_md: Set(body.into_owned()),
        source_conversation_id: Set(post.source),
        source_turn_key: Set(post.turn.map(str::to_owned)),
        task_id: Set(post.task.map(str::to_owned)),
        reply_to_seq: Set(post.reply),
        request_hash: Set(
            post.proactive_hash
                .map(str::to_owned)
                .unwrap_or_else(|| digest(&post.body)),
        ),
        idempotency_key: Set(post.key),
        created_at: Set(ts.clone()),
        published_at: Set((!private).then_some(ts)),
        ..Default::default()
    }
    .insert(tx)
    .await
    .map_err(db)?;
    Ok(Some(DelegationRoomPost::Posted))
}

fn truncate_utf8(text: &str, size: usize) -> &str {
    let mut end = size.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub(crate) async fn previous_member_session(
    conn: &DatabaseConnection,
    conversation_id: i32,
    agent_type: crate::models::AgentType,
) -> Result<Option<String>, AppCommandError> {
    let Some(binding) = members::Entity::find()
        .filter(members::Column::ConversationId.eq(conversation_id))
        .filter(members::Column::Ownership.eq("owned"))
        .filter(members::Column::RetiredAt.is_null())
        .one(conn)
        .await
        .map_err(db)?
    else {
        return Ok(None);
    };
    authority::previous_native_session(conn, &binding, agent_type)
        .await
        .map_err(AppCommandError::from)
}

pub(crate) fn resolve_delegation_member<'a>(
    room: &'a GroupChatRoom,
    round_no: i64,
    agent: &str,
    task: &str,
    assistant_name: Option<&str>,
) -> Option<&'a GroupMemberSpec> {
    let tagged_member = task
        .trim_start()
        .lines()
        .next()
        .and_then(|line| line.trim().strip_prefix("[Round #"))
        .and_then(|line| line.strip_suffix(']'))
        .and_then(|line| line.split_once(" | Role: "))
        .filter(|(round, _)| round.parse::<i64>() == Ok(round_no))
        .map(|(_, id)| id);
    let mut eligible = room.members.iter().filter(|member| {
        member.agent_type == agent
            && tagged_member.map_or_else(
                || assistant_name.is_none_or(|name| name == member.name),
                |id| id == member.id,
            )
    });
    let speaker = eligible.next()?;
    eligible.next().is_none().then_some(speaker)
}

fn delegation_speaker<'a>(
    room: &'a GroupChatRoom,
    round_no: i64,
    task: &delegation_task::Model,
) -> Option<&'a GroupMemberSpec> {
    let scope = task
        .auth_scope_json
        .as_deref()
        .map(serde_json::from_str::<serde_json::Map<String, serde_json::Value>>)
        .transpose()
        .ok()?;
    if let Some(pinned) = scope.as_ref().and_then(|scope| scope.get("member_id")) {
        // An explicit null records that reservation could not identify a member.
        let id = pinned.as_str()?;
        return room
            .members
            .iter()
            .find(|member| member.id == id && member.agent_type == task.agent_type);
    }

    // Earlier ledger rows have no reservation-time member assignment.
    let spec = task
        .task_spec_json
        .as_deref()
        .and_then(|p| serde_json::from_str::<serde_json::Value>(p).ok());
    let task_text = spec
        .as_ref()
        .and_then(|value| value.get("task"))
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let profile = task
        .assistant_snapshot
        .as_deref()
        .and_then(|p| serde_json::from_str::<serde_json::Value>(p).ok());
    let name = profile
        .as_ref()
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str());
    resolve_delegation_member(room, round_no, &task.agent_type, task_text, name)
}

pub(crate) async fn finish_delegation(
    tx: &DatabaseTransaction,
    task: &delegation_task::Model,
) -> Result<Option<DelegationRoomPost>, AppCommandError> {
    if task.room_id.is_some() {
        tx.execute(sql(
            "UPDATE room_delivery_receipt SET status=?, updated_at=?
             WHERE receipt_id=? AND origin='delegation' AND status='running'",
            [
                task.status.as_str().into(),
                now().into(),
                delegation_post_receipt_id(&task.task_id, task.attempt_epoch).into(),
            ],
        ))
        .await
        .map_err(db)?;
    }
    let (Some(room_id), Some(run_id), Some(body)) = (
        task.room_id.as_deref(),
        task.run_id.as_deref(),
        task.result_text.as_deref(),
    ) else {
        return Ok(None);
    };
    if task.status != "completed" {
        return Ok(None);
    }
    let Some(anchor) = rooms::Entity::find_by_id(room_id.to_owned())
        .one(tx)
        .await
        .map_err(db)?
    else {
        return Ok(None);
    };
    if anchor.lifecycle != "active" || anchor.config_json == "{}" {
        return Ok(None);
    }
    let Some(run) = runs::Entity::find_by_id((room_id.to_owned(), run_id.to_owned()))
        .one(tx)
        .await
        .map_err(db)?
    else {
        return Ok(None);
    };
    if task.generation != Some(run.generation) {
        return Ok(None);
    }
    let room = authority::room(tx, room_id).await?;
    let Some(origin) = delegation_origin(tx, &room, &run, task.parent_conversation_id).await? else {
        return Ok(None);
    };
    let Some(speaker) = delegation_speaker(&room, run.round_no, task) else {
        tracing::info!(
            room_id,
            run_id,
            task_id = %task.task_id,
            agent_type = %task.agent_type,
            reason_code = "delegation_member_unresolved",
            "Group chat delegation result skipped"
        );
        return Ok(None);
    };
    if let (Some(child_id), Some(turn_key)) = (task.child_conversation_id, &task.child_turn_key) {
        if delivery::post::same_turn_mcp_post(tx, room_id, &speaker.id, child_id, turn_key, body).await? {
            return Ok(Some(DelegationRoomPost::Posted));
        }
    }
    let result = insert_post(
        tx,
        MemberPost {
            room: &room,
            run: &run,
            speaker,
            kind: "chat",
            body,
            source: task.child_conversation_id,
            turn: task.child_turn_key.as_deref(),
            task: Some(&task.task_id),
            reply: origin.trigger_seq,
            key: json!(["delegation", task.task_id]).to_string(),
            proactive_hash: None,
            after_blind_deadline: false,
        },
    )
    .await?;
    if matches!(result, Some(DelegationRoomPost::Posted)) {
        room_run::bump(tx, room_id).await?;
    }
    Ok(result)
}

fn delegation_post_receipt_id(task_id: &str, attempt: i64) -> String {
    format!("delegation-post:{task_id}:{attempt}")
}

async fn delegation_origin(
    conn: &impl ConnectionTrait,
    room: &GroupChatRoom,
    run: &runs::Model,
    parent_id: i32,
) -> Result<Option<receipts::Model>, AppCommandError> {
    if room.mode != GroupChatMode::Group {
        return Ok(None);
    }
    let origin = delivery_query(&room.id, &run.run_id)
        .filter(receipts::Column::Origin.eq("lead"))
        .filter(receipts::Column::BindingRev.eq(room.binding_rev))
        .one(conn)
        .await
        .map_err(db)?;
    if origin.is_none() {
        return Ok(None);
    }
    let lead = members::Entity::find()
        .filter(members::Column::RoomId.eq(&room.id))
        .filter(members::Column::MemberId.eq(&room.lead.id))
        .filter(members::Column::ConversationId.eq(parent_id))
        .filter(members::Column::RetiredAt.is_null())
        .one(conn)
        .await
        .map_err(db)?;
    Ok(origin.filter(|_| lead.is_some()))
}

async fn authorize_transcript(
    runtime: &GroupChatRuntime,
    row: &conversation::Model,
) -> Result<(), AppCommandError> {
    if !runtime.web {
        return Ok(());
    }
    let folder = crate::db::service::folder_service::get_folder_by_id(&runtime.conn, row.folder_id)
        .await?
        .ok_or_else(|| AppCommandError::not_found("Group chat session not found"))?;
    let paths = std::iter::once(std::path::PathBuf::from(folder.path))
        .chain(row.origin_cwd.as_deref().map(std::path::PathBuf::from))
        .collect::<Vec<_>>();
    let roots = super::registered_workspace_paths(&runtime.conn).await?;
    super::project::authorize_web_projects(&roots, paths, Some(&runtime.data_dir))
        .await
        .map_err(|_| AppCommandError::not_found("Group chat session not found"))
}

pub(crate) async fn authorize_web_conversation(
    app: &crate::app_state::AppState,
    cid: i32,
) -> Result<(), AppCommandError> {
    let runtime = GroupChatRuntime::for_web(app);
    if session_read_blocked(&runtime.conn, cid).await? {
        return Err(AppCommandError::not_found("Conversation not found"));
    }
    let Some(row) = conversation::Entity::find_by_id(cid)
        .one(&runtime.conn)
        .await
        .map_err(db)?
    else {
        return Ok(());
    };
    let room_id = match &row.group_room_id {
        Some(room_id) => Some(room_id.clone()),
        None if row.kind == conversation::ConversationKind::Delegate => {
            delegation_task::Entity::find()
                .filter(delegation_task::Column::ChildConversationId.eq(cid))
                .filter(delegation_task::Column::RoomId.is_not_null())
                .order_by_desc(delegation_task::Column::UpdatedAt)
                .one(&runtime.conn)
                .await
                .map_err(db)?
                .and_then(|task| task.room_id)
        }
        None => None,
    };
    if let Some(room) = room_id {
        authorized_room(&runtime, &room).await?;
        authorize_transcript(&runtime, &row).await?;
    }
    Ok(())
}

pub(crate) async fn authorize_web_native_session(
    app: &crate::app_state::AppState,
    agent: crate::models::AgentType,
    session: &str,
) -> Result<(), AppCommandError> {
    let ids = conversation::Entity::find()
        .filter(conversation::Column::AgentType.eq(agent.as_wire().into_owned()))
        .filter(conversation::Column::ExternalId.eq(session))
        .select_only()
        .column(conversation::Column::Id)
        .into_tuple::<i32>()
        .all(&app.db.conn)
        .await
        .map_err(db)?;
    for id in ids {
        authorize_web_conversation(app, id).await?;
    }
    Ok(())
}

pub(crate) async fn authorize_web_connection(
    app: &crate::app_state::AppState,
    connection_id: &str,
) -> Result<(), AppCommandError> {
    let Some(state) = app.connection_manager.get_state(connection_id).await else {
        return Ok(());
    };
    let (cid, agent, external) = {
        let state = state.read().await;
        (
            state.conversation_id.or(state.selection_conversation_id),
            state.agent_type,
            state.external_id.clone(),
        )
    };
    if let Some(cid) = cid {
        authorize_web_conversation(app, cid).await?;
    } else if let Some(external) = external {
        authorize_web_native_session(app, agent, &external).await?;
    }
    Ok(())
}

async fn require_legacy_transcript_read(
    conn: &DatabaseConnection,
    conversation_id: i32,
    agent: crate::models::AgentType,
    external_id: &str,
) -> Result<(), AppCommandError> {
    if session_read_blocked(conn, conversation_id).await?
        || native_session_read_blocked(conn, agent, external_id).await?
    {
        return Err(AppCommandError::not_found("Group chat session not found"));
    }
    Ok(())
}

pub(crate) async fn read_legacy(
    runtime: GroupChatRuntime,
    room_id: String,
) -> Result<Option<DbConversationDetail>, AppCommandError> {
    let authorized = authorized_room(&runtime, &room_id).await?;
    require_public_room_reads(&runtime.conn, &room_id).await?;
    let row = state(&runtime.conn, &room_id).await?;
    let Some(reference) = row.legacy_history_ref_json else {
        return Ok(None);
    };
    let anchor: authority::LegacyHistory = serde_json::from_str(&reference)
        .map_err(|e| AppCommandError::task_execution_failed(e.to_string()))?;
    let Some(mut remaining) = anchor.message_count.filter(|count| *count > 0) else {
        return Ok(None);
    };
    let Some(row) = conversation::Entity::find_by_id(anchor.conversation_id)
        .one(&runtime.conn)
        .await
        .map_err(db)?
    else {
        return Ok(None);
    };
    let Some(eid) = anchor.external_id else {
        return Ok(None);
    };
    if row.deleted_at.is_some() {
        return Ok(None);
    }
    authorize_transcript(&runtime, &row).await?;
    let mut summary =
        crate::db::service::conversation_service::get_by_id(&runtime.conn, anchor.conversation_id)
            .await?;
    let agent = summary.agent_type;
    require_legacy_transcript_read(&runtime.conn, anchor.conversation_id, agent, &eid).await?;
    let env = crate::db::service::agent_setting_service::load_agent_env(&runtime.conn, agent).await;
    let lookup_id = eid.clone();
    let parsed = tokio::task::spawn_blocking(move || {
        crate::parsers::build_agent_parser(agent, &env).get_conversation(&lookup_id)
    })
    .await
    .map_err(|error| AppCommandError::task_execution_failed(error.to_string()))?;
    unchanged(&authorized, &active(&runtime.conn, &room_id).await?)?;
    require_legacy_transcript_read(&runtime.conn, anchor.conversation_id, agent, &eid).await?;
    require_public_room_reads(&runtime.conn, &room_id).await?;
    let Ok(mut parsed) = parsed else {
        return Ok(None);
    };
    if parsed.summary.id != eid {
        return Ok(None);
    }
    let cutoff = parsed
        .turns
        .iter()
        .position(|turn| {
            if remaining == 0 {
                return true;
            }
            remaining -= crate::parsers::message_turn_count(std::slice::from_ref(turn));
            false
        })
        .unwrap_or(parsed.turns.len());
    parsed.turns.truncate(cutoff);
    redact_grant_turns(&mut parsed.turns);
    summary.external_id = Some(eid);
    summary.message_count = crate::parsers::message_turn_count(&parsed.turns);
    Ok(Some(DbConversationDetail {
        summary,
        turns: parsed.turns,
        session_stats: None,
        transcript_watermark: None,
        in_flight_user_turn_id: None,
        turns_offset: None,
        turns_total: None,
        assistant_turns_before_offset: None,
        user_turns_before_offset: None,
        prefix_hash: None,
        uncovered_prefix_max_ts: None,
    }))
}

async fn visible_source(
    conn: &DatabaseConnection,
    room: &str,
    message_id: &str,
) -> Result<Option<i32>, AppCommandError> {
    let m = messages::Entity::find_by_id(message_id.to_owned())
        .filter(messages::Column::RoomId.eq(room))
        .filter(messages::Column::Visibility.eq("public"))
        .one(conn)
        .await
        .map_err(db)?
        .ok_or_else(|| AppCommandError::not_found("Group chat message not found"))?;
    let Some(cid) = m.source_conversation_id else {
        return Ok(None);
    };
    let row = conversation::Entity::find_by_id(cid)
        .one(conn)
        .await
        .map_err(db)?
        .filter(|c| c.deleted_at.is_none())
        .ok_or_else(|| AppCommandError::not_found("Group chat session not found"))?;
    let matching = if let Some(task_id) = m.task_id {
        delegation_task::Entity::find_by_id(task_id)
            .one(conn)
            .await
            .map_err(db)?
            .is_some_and(|t| {
                t.room_id.as_deref() == Some(room)
                    && t.run_id.as_deref() == Some(m.run_id.as_str())
                    && t.child_conversation_id == Some(cid)
                    && row.parent_id == Some(t.parent_conversation_id)
            })
    } else if let Some(member_id) = m.member_id {
        row.group_room_id.as_deref() == Some(room)
            && members::Entity::find()
                .filter(members::Column::RoomId.eq(room))
                .filter(members::Column::ConversationId.eq(cid))
                .filter(members::Column::MemberId.eq(member_id))
                .filter(members::Column::Ownership.eq("owned"))
                .one(conn)
                .await
                .map_err(db)?
                .is_some()
    } else {
        false
    };
    if matching && !session_read_blocked(conn, cid).await? {
        Ok(Some(cid))
    } else {
        Err(AppCommandError::not_found("Group chat session not found"))
    }
}

pub(crate) async fn read_message_session(
    runtime: GroupChatRuntime,
    room_id: String,
    message_id: String,
) -> Result<Option<DbConversationDetail>, AppCommandError> {
    let authorized = authorized_room(&runtime, &room_id).await?;
    id(&message_id)?;
    let Some(cid) = visible_source(&runtime.conn, &room_id, &message_id).await? else {
        return Ok(None);
    };
    let source = conversation::Entity::find_by_id(cid)
        .one(&runtime.conn)
        .await
        .map_err(db)?
        .ok_or_else(|| AppCommandError::not_found("Group chat session not found"))?;
    authorize_transcript(&runtime, &source).await?;
    let (mut detail, _) =
        crate::commands::conversations::get_folder_conversation_core(&runtime.conn, cid).await?;
    unchanged(&authorized, &active(&runtime.conn, &room_id).await?)?;
    if visible_source(&runtime.conn, &room_id, &message_id).await? != Some(cid) {
        return Err(AppCommandError::not_found("Group chat session not found"));
    }
    redact_grant_turns(&mut detail.turns);
    Ok(Some(detail))
}

pub(crate) async fn require_public_room_reads(
    conn: &impl ConnectionTrait,
    room_id: &str,
) -> Result<(), AppCommandError> {
    if runs::Entity::find()
        .filter(runs::Column::RoomId.eq(room_id))
        .filter(runs::Column::BlindState.eq("private"))
        .one(conn)
        .await
        .map_err(db)?
        .is_some()
    {
        return Err(AppCommandError::not_found("Group chat content is private"));
    }
    Ok(())
}

/// Void rounds are also protected. A previous public bubble may share the
/// native transcript that contains an unpublished turn.
pub(crate) async fn session_read_blocked(
    conn: &impl ConnectionTrait,
    conversation_id: i32,
) -> Result<bool, AppCommandError> {
    Ok(conn.query_one(sql(
        "SELECT 1 FROM room_run AS run
         WHERE run.blind_state IN ('private', 'void') AND (
            EXISTS (SELECT 1 FROM room_delivery_receipt AS d JOIN room_member_session AS b ON b.binding_id=d.binding_id
                    WHERE d.room_id=run.room_id AND d.run_id=run.run_id AND b.conversation_id=?)
            OR EXISTS (SELECT 1 FROM delegation_task AS t WHERE t.room_id=run.room_id AND t.run_id=run.run_id AND t.child_conversation_id=?)
            OR EXISTS (SELECT 1 FROM group_chat_message AS m WHERE m.room_id=run.room_id AND m.run_id=run.run_id
                       AND m.source_conversation_id=? AND m.visibility<>'public')
         ) LIMIT 1",
        [conversation_id.into(), conversation_id.into(), conversation_id.into()],
    )).await.map_err(db)?.is_some())
}

pub(crate) async fn native_session_read_blocked(
    conn: &DatabaseConnection,
    agent: crate::models::AgentType,
    session: &str,
) -> Result<bool, AppCommandError> {
    let ids = conversation::Entity::find()
        .filter(conversation::Column::AgentType.eq(agent.as_wire().as_ref()))
        .filter(conversation::Column::ExternalId.eq(session))
        .select_only()
        .column(conversation::Column::Id)
        .into_tuple::<i32>()
        .all(conn)
        .await
        .map_err(db)?;
    for cid in ids {
        if session_read_blocked(conn, cid).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) async fn delegation_body_private(
    conn: &impl ConnectionTrait,
    task_id: &str,
) -> Result<bool, AppCommandError> {
    Ok(conn.query_one(sql(
        "SELECT 1 FROM delegation_task AS t JOIN room_run AS run ON run.room_id=t.room_id AND run.run_id=t.run_id
         WHERE t.task_id=? AND run.blind_state IN ('private','void')",
        [task_id.into()],
    )).await.map_err(db)?.is_some())
}

pub(crate) use delivery::{resume, DeliveryHook};
pub(crate) use delivery::post::{
    redact_grant_turns, redact_grant_values, redact_turn_grants, DelegationPostGrant,
    GrantDeltaRedactor,
};

#[cfg(test)]
mod tests;
