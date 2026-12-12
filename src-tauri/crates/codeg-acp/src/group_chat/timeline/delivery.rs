use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool as StdAtomicBool, AtomicU32, AtomicU8, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use sea_orm::ColumnTrait;

pub(super) mod post;

use super::*;
use crate::{
    acp::{
        agent_mentions::{append_group_chat_context, render_operation_frame},
        delegation::{
            ledger::{DelegationLedger, DelegationRoom},
            workspace_lease::ForegroundLease,
        },
        execution_identity::ExecutionIdentity,
        prompt_receipt::{PromptReceipt, PromptReceiptSink, ReceiptVia},
        types::PromptInputBlock,
    },
    commands::acp as acp_commands,
    db::{
        entities::{delegation_workspace_lease as leases, folder},
        AppDatabase,
    },
    models::AgentType,
};

type Worker = (PathBuf, String, String);
static WORKERS: OnceLock<Mutex<HashSet<Worker>>> = OnceLock::new();
const FOLLOW_INTERVAL: Duration = Duration::from_millis(250);
const MAX_LEASE_BACKOFF: Duration = Duration::from_secs(5);
const RECONCILE_INTERVAL: Duration = Duration::from_secs(1);
const DELIVERY_UNKNOWN_GRACE: Duration = Duration::from_secs(30);
const ACK_OPEN: u8 = 0;
const ACK_CONFIRMED: u8 = 1;
const ACK_ISOLATING: u8 = 2;
const MEMBER_SESSION_READY_TIMEOUT: Duration = Duration::from_secs(62);
const TRANSCRIPT_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const FRAME_LIMIT: usize = 16 * 1024;
const ENTRY_LIMIT: usize = 1024;
const BATCH_LIMIT: usize = 24;

fn dispatch_open(run: &runs::Model) -> bool {
    run.state == "active"
        || run.state == "collecting" && matches!(run.blind_state.as_str(), "private" | "published")
}

pub(super) fn wake(runtime: GroupChatRuntime, room_id: String, run_id: String) {
    let workers = WORKERS.get_or_init(Default::default);
    let key = (runtime.data_dir.clone(), room_id.clone(), run_id.clone());
    if !workers
        .lock()
        .expect("room worker lock")
        .insert(key.clone())
    {
        return;
    }
    tokio::spawn(async move {
        struct WorkerGuard(Worker);
        impl Drop for WorkerGuard {
            fn drop(&mut self) {
                WORKERS
                    .get()
                    .expect("room worker registry")
                    .lock()
                    .expect("room worker lock")
                    .remove(&self.0);
            }
        }
        let _guard = WorkerGuard(key);
        let mut delay = Duration::from_millis(250);
        loop {
            if let Err(error) = run_worker(&runtime, &room_id, &run_id).await {
                tracing::warn!(target: "codeg_lib::group_chat::timeline::delivery", %room_id, %run_id, %error, "Group chat dispatch needs reconciliation");
                if matches!(
                    error.code,
                    AppErrorCode::DatabaseError | AppErrorCode::RoomLockTimeout
                ) {
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(5));
                    continue;
                }
            }
            break;
        }
    });
}

pub async fn resume(runtime: GroupChatRuntime) {
    let Ok(rows) = runs::Entity::find()
        .filter(runs::Column::State.is_in(["active", "collecting", "stopping"]))
        .all(&runtime.conn)
        .await
    else {
        return;
    };
    for run in rows {
        wake(runtime.clone(), run.room_id, run.run_id);
    }
}

pub(super) async fn shared_directory(runtime: &GroupChatRuntime) -> bool {
    let Some(ledger) = runtime
        .manager
        .delegation_broker()
        .and_then(|b| b.ledger().cloned())
    else {
        return false;
    };
    tokio::task::spawn_blocking(move || ledger.has_other_owner())
        .await
        .unwrap_or(false)
}

async fn run_worker(
    runtime: &GroupChatRuntime,
    room_id: &str,
    run_id: &str,
) -> Result<(), AppCommandError> {
    let mut lease_retries = HashMap::<String, (Instant, Duration)>::new();
    let mut next_reconcile = Instant::now();
    loop {
        let run = load_run(&runtime.conn, room_id, run_id).await?;
        if !matches!(run.state.as_str(), "active" | "collecting" | "stopping") {
            return Ok(());
        }
        if overdue(&run) {
            release_due(runtime, &run).await?;
        }
        let deliveries = delivery_query(room_id, run_id)
            .order_by_asc(receipts::Column::TargetMemberId)
            .all(&runtime.conn)
            .await
            .map_err(db)?;
        if deliveries.is_empty() {
            return Ok(());
        }
        let owner = runtime
            .manager
            .delegation_broker()
            .and_then(|b| b.ledger().cloned());
        if Instant::now() >= next_reconcile {
            if let Some(ledger) = &owner {
                ledger.recover_room_foreground_leases().await?;
                for receipt in &deliveries {
                    reconcile_delivery(runtime, ledger, receipt).await?;
                }
            }
            next_reconcile = Instant::now() + RECONCILE_INTERVAL;
        }
        if dispatch_open(&run) {
            let queued = deliveries.iter().filter(|d| {
                d.status == "queued"
                    && lease_retries
                        .get(&d.receipt_id)
                        .is_none_or(|(retry_at, _)| *retry_at <= Instant::now())
            });
            // PR-05's SQLite limit and the workspace leases are the cross-process
            // admission gates. The small batch bounds work even before either gate.
            let mut attempts = tokio::task::JoinSet::new();
            for receipt in queued.take(8).cloned() {
                let runtime = runtime.clone();
                attempts.spawn(async move {
                    let id = receipt.receipt_id.clone();
                    (id, drive(&runtime, receipt).await)
                });
            }
            while let Some(result) = attempts.join_next().await {
                let (id, result) = result
                    .map_err(|error| AppCommandError::task_execution_failed(error.to_string()))?;
                match result {
                    Err(error) if matches!(error.code, AppErrorCode::WorkspaceLeaseConflict | AppErrorCode::SessionBusy | AppErrorCode::TurnInProgress) => {
                        let delay = lease_retries.get(&id).map_or(FOLLOW_INTERVAL, |(_, delay)| {
                            (*delay * 2).min(MAX_LEASE_BACKOFF)
                        });
                        lease_retries.insert(id, (Instant::now() + delay, delay));
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(target: "codeg_lib::group_chat::timeline::delivery", %room_id, %run_id, %error, "Group chat delivery attempt interrupted");
                    }
                    Ok(()) => {}
                }
                lease_retries.remove(&id);
            }
        }
        let tx = room_run::begin_write(&runtime.conn, room_id).await?;
        let settled = room_run::settle_if_drained(&tx, room_id, Some(run_id)).await?;
        let drained = !settled && remaining(&tx, room_id, run_id).await? == 0;
        tx.commit().await.map_err(db)?;
        if settled {
            notify(&runtime.emitter, room_id);
            return Ok(());
        }
        if drained && run.blind_state != "private" {
            // The delegation release path settles a run that still has child tasks.
            return Ok(());
        }
        tokio::time::sleep(FOLLOW_INTERVAL).await;
    }
}

async fn reconcile_delivery(
    runtime: &GroupChatRuntime,
    ledger: &DelegationLedger,
    receipt: &receipts::Model,
) -> Result<(), AppCommandError> {
    use crate::db::service::todo_service::dispatch;
    if receipt.status == "queued" || !pending_delivery(receipt) {
        return Ok(());
    }
    let Some(owner) = receipt.owner_instance.as_deref() else {
        return Ok(());
    };
    let local = owner == ledger.owner_id;
    let _owner_lock = if local {
        if receipt.lease_ref.is_none() {
            return Ok(());
        }
        None
    } else {
        let Some(lock) = ledger.try_owner_lock(Some(owner))? else {
            return Ok(());
        };
        Some(lock)
    };
    let lease_active = if let Some(lease_id) = receipt.lease_ref {
        leases::Entity::find_by_id(lease_id)
            .one(&runtime.conn)
            .await
            .map_err(db)?
            .is_some_and(|lease| lease.released_at.is_none())
    } else {
        false
    };
    let retained = lease_active && !local && receipt.origin == "member_mention" && receipt.status != "reserved";
    if lease_active && !retained {
        return Ok(());
    }
    // The previous host is gone or the execution lease ended. A native echo
    // can prove receipt in either case, but cannot establish safe release.
    let proven_binding = if receipt.confirmed_at.is_none() && receipt.status != "reserved" {
        transcript_confirmation(&runtime.conn, receipt).await?
    } else {
        None
    };
    let tx = room_run::begin_write(&runtime.conn, &receipt.room_id).await?;
    let run = load_run(&tx, &receipt.room_id, &receipt.run_id).await?;
    let (status, reason) = match (receipt.status.as_str(), run.state.as_str()) {
        ("reserved", _) if !dispatch_open(&run) => ("canceled", "room_stopped"),
        // No local takeover can occur before the reserved -> sending CAS.
        ("reserved", _) if local => ("not_sent", "turn_not_started"),
        ("reserved", _) => ("queued", "owner_released_before_handoff"),
        // An echo advances the cursor but does not establish a final result.
        _ if retained => ("delivery_unknown", "execution_isolation_unconfirmed"),
        _ if local => ("delivery_unknown", "execution_exited"),
        _ => ("delivery_unknown", "owner_released_after_attempt"),
    };
    let changed = tx
        .execute_raw(sql(
            "UPDATE room_delivery_receipt SET status=?, reason_code=?, owner_instance=?,
               confirmed_at=COALESCE(confirmed_at, ?), expires_at=NULL,
               attempt_epoch=attempt_epoch+1, updated_at=?
             WHERE receipt_id=? AND attempt_epoch=? AND status=? AND reason_code IS ?
               AND (? OR NOT EXISTS (SELECT 1 FROM delegation_workspace_lease
                               WHERE lease_id=lease_ref AND released_at IS NULL))",
            [
                status.into(),
                reason.into(),
                (local && status == "delivery_unknown").then_some(owner).into(),
                proven_binding.as_ref().map(|_| now()).into(),
                now().into(),
                receipt.receipt_id.as_str().into(),
                receipt.attempt_epoch.into(),
                receipt.status.as_str().into(),
                receipt.reason_code.as_deref().into(),
                retained.into(),
            ],
        ))
        .await
        .map_err(db)?
        .rows_affected()
        != 0;
    let dispatch_changed = if changed {
        if let Some(binding) = &proven_binding {
            advance_cursor(&tx, receipt, binding).await?;
        }
        room_run::bump(&tx, &receipt.room_id).await?;
        room_run::settle_if_drained(&tx, &receipt.room_id, Some(&receipt.run_id)).await?;
        dispatch::record_room_outcome_in(&tx, receipt, status, Some(reason), proven_binding.is_some()).await?
    } else {
        false
    };
    tx.commit().await.map_err(db)?;
    if changed {
        notify(&runtime.emitter, &receipt.room_id);
    }
    if dispatch_changed {
        dispatch::emit_room_outcome(runtime, receipt).await;
    }
    Ok(())
}

async fn transcript_confirmation(
    conn: &DatabaseConnection,
    receipt: &receipts::Model,
) -> Result<Option<members::Model>, AppCommandError> {
    let Some(binding_id) = &receipt.binding_id else {
        return Ok(None);
    };
    let Some(binding) = members::Entity::find_by_id(binding_id)
        .one(conn)
        .await
        .map_err(db)?
    else {
        return Ok(None);
    };
    let Some(conversation) = conversation::Entity::find_by_id(binding.conversation_id)
        .one(conn)
        .await
        .map_err(db)?
    else {
        return Ok(None);
    };
    let (Some(session), Some(agent)) = (
        conversation.external_id,
        AgentType::from_wire(&conversation.agent_type),
    ) else {
        return Ok(None);
    };
    let env = crate::db::service::agent_setting_service::load_agent_env(conn, agent).await;
    let op_id = receipt.receipt_id.clone();
    let probe = tokio::task::spawn_blocking(move || {
        let parser = crate::parsers::build_agent_parser(agent, &env);
        if parser.own_record_contains(&session, &op_id) == Some(true) {
            return true;
        }
        // Codeg's own outgoing Prompt isn't proof of receipt. Accept only the
        // corresponding operation echoed by the agent.
        let registry = crate::acp::registry::registry_id_for(agent);
        crate::acp_transcript::read_transcript(registry, &session)
            .entries
            .into_iter()
            .filter(|entry| entry.k == crate::acp_transcript::EntryKind::Update)
            .any(|entry| {
                serde_json::from_value(entry.p).is_ok_and(|update| {
                    crate::acp::connection::echoes_operation(&update, &op_id)
                })
            })
    });
    let seen = matches!(tokio::time::timeout(TRANSCRIPT_PROBE_TIMEOUT, probe).await, Ok(Ok(true)));
    Ok(seen.then_some(binding))
}

async fn reserve(
    runtime: &GroupChatRuntime,
    d: &receipts::Model,
    binding: &members::Model,
    folder: &folder::Model,
    ledger: &Arc<DelegationLedger>,
) -> Result<Option<(receipts::Model, ForegroundLease)>, AppCommandError> {
    // Resolve paths and probe orphan processes before the room's short write.
    let admission = ledger
        .prepare_foreground(PathBuf::from(&folder.path), Some(&d.room_id))
        .await?;
    let _gate = if d.origin == "member_mention" {
        Some(mention::lock_handoff(&runtime.data_dir, &d.room_id).await?)
    } else {
        None
    };
    let tx = room_run::begin_write(&runtime.conn, &d.room_id).await?;
    let room = active(&tx, &d.room_id).await?;
    let run = load_run(&tx, &d.room_id, &d.run_id).await?;
    if room.binding_rev != d.binding_rev || !dispatch_open(&run) {
        return Ok(None);
    }
    if !mention::delivery_permitted(&room, &run, d) {
        return Ok(None);
    }
    if matches!(run.blind_state.as_str(), "private" | "void") {
        return Err(AppCommandError::new(
            AppErrorCode::BlindIsolationUnavailable,
            "The agent runtime cannot dispatch a private group chat turn",
        ));
    }
    let valid = tx.query_one_raw(sql(
        "SELECT 1 FROM room_delivery_receipt d
         JOIN room_member_session b ON b.room_id=d.room_id AND b.member_id=d.target_member_id
         JOIN conversation c ON c.id=b.conversation_id
         JOIN folder f ON f.id=c.folder_id
         WHERE d.receipt_id=? AND d.attempt_epoch=? AND d.status='queued'
           AND b.binding_id=? AND b.session_epoch=? AND b.ownership='owned' AND b.retired_at IS NULL
           AND c.deleted_at IS NULL AND c.group_room_id=b.room_id AND f.id=? AND f.path=?",
        [d.receipt_id.as_str().into(), d.attempt_epoch.into(), binding.binding_id.as_str().into(),
         binding.session_epoch.into(), folder.id.into(), folder.path.as_str().into()],
    )).await.map_err(db)?.is_some();
    if !valid {
        return Ok(None);
    }
    let cap = crate::acp::delegation::workspace_lease::timeline_capacity(&tx).await?;
    let occupied_rows = delivery_query(&d.room_id, &d.run_id)
        .filter(
            sea_orm::Condition::any()
                .add(receipts::Column::Status.is_in(["reserved", "sending", "running"]))
                .add(
                    sea_orm::Condition::all()
                        .add(receipts::Column::Status.eq("delivery_unknown"))
                        .add(receipts::Column::ReasonCode.is_in(UNCONFIRMED_DELIVERY)),
                ),
        );
    if d.origin == "member_mention" && occupied_rows.clone()
        .filter(receipts::Column::TargetMemberId.eq(&d.target_member_id))
        .one(&tx).await.map_err(db)?.is_some()
    {
        return Ok(None);
    }
    let occupied = occupied_rows.count(&tx)
        .await
        .map_err(db)?;
    if occupied >= u64::from(cap) {
        return Ok(None);
    }
    let lease = match ledger
        .reserve_foreground_in(
            &tx,
            &admission,
            d.receipt_id.clone(),
            Arc::new(AtomicU32::new(0)),
        )
        .await
    {
        Ok(lease) => lease,
        Err(error) if error.code == AppErrorCode::WorkspaceLeaseConflict => {
            let changed = tx.execute_raw(sql(
                "UPDATE room_delivery_receipt SET reason_code='workspace_lease_conflict', updated_at=?
                 WHERE receipt_id=? AND reason_code IS NOT 'workspace_lease_conflict'",
                [now().into(), d.receipt_id.as_str().into()],
            )).await.map_err(db)?.rows_affected() != 0;
            if changed {
                room_run::bump(&tx, &d.room_id).await?;
            }
            tx.commit().await.map_err(db)?;
            if changed {
                notify(&runtime.emitter, &d.room_id);
            }
            return Err(error);
        }
        Err(error) => return Err(error),
    };
    let anchor = leases::Entity::find()
        .filter(leases::Column::LeaseGroupId.eq(lease.group_id()))
        .order_by_asc(leases::Column::LeaseId)
        .one(&tx)
        .await
        .map_err(db)?
        .ok_or_else(|| AppCommandError::database_error("Workspace lease was not reserved"))?;
    let reserved = receipts::Entity::find().from_raw_sql(sql(
        "UPDATE room_delivery_receipt SET status='reserved', owner_instance=?, binding_id=?,
           session_epoch=?, lease_ref=?, lease_fence=?, reason_code=NULL, expires_at=NULL,
           turn_grant_hash=NULL, turn_granted_at=NULL, turn_granted_policy_rev=NULL,
           attempt_epoch=attempt_epoch+1, updated_at=?
         WHERE receipt_id=? AND attempt_epoch=? AND status='queued' RETURNING *",
        [ledger.owner_id.as_str().into(), binding.binding_id.as_str().into(), binding.session_epoch.into(),
         anchor.lease_id.into(), anchor.fence.into(), now().into(),
         d.receipt_id.as_str().into(), d.attempt_epoch.into()],
    )).one(&tx).await.map_err(db)?
        .ok_or_else(|| AppCommandError::database_error("Group chat reservation changed under write lock"))?;
    room_run::bump(&tx, &d.room_id).await?;
    tx.commit().await.map_err(db)?;
    notify(&runtime.emitter, &d.room_id);
    Ok(Some((reserved, lease)))
}

async fn set_outcome(
    runtime: &GroupChatRuntime,
    d: &receipts::Model,
    status: &str,
    reason: Option<&str>,
) -> Result<(), AppCommandError> {
    use crate::db::service::todo_service::dispatch;
    let tx = room_run::begin_write(&runtime.conn, &d.room_id).await?;
    let (status, reason) = if status == "queued" {
        let room = state(&tx, &d.room_id).await?;
        let run = load_run(&tx, &d.room_id, &d.run_id).await?;
        if room.lifecycle == "active" && room.binding_rev == d.binding_rev && dispatch_open(&run) {
            (status, reason)
        } else {
            ("canceled", Some("room_closed"))
        }
    } else {
        (status, reason)
    };
    let changed = tx
        .execute_raw(sql(
            "UPDATE room_delivery_receipt SET status=?, reason_code=?, updated_at=?
         WHERE receipt_id=? AND attempt_epoch=? AND (
             status IN ('queued','reserved','sending','running')
             OR (status='delivery_unknown' AND reason_code IN ('ack_timeout','response_unconfirmed'))
         )",
            [
                status.into(),
                reason.into(),
                now().into(),
                d.receipt_id.as_str().into(),
                d.attempt_epoch.into(),
            ],
        ))
        .await
        .map_err(db)?
        .rows_affected()
        != 0;
    let mut dispatch_changed = false;
    if changed {
        dispatch_changed = dispatch::record_room_outcome_in(&tx, d, status, reason, false).await?;
        room_run::bump(&tx, &d.room_id).await?;
        room_run::settle_if_drained(&tx, &d.room_id, Some(&d.run_id)).await?;
    }
    tx.commit().await.map_err(db)?;
    if changed {
        notify(&runtime.emitter, &d.room_id);
    }
    if dispatch_changed {
        dispatch::emit_room_outcome(runtime, d).await;
    }
    Ok(())
}

async fn drive(runtime: &GroupChatRuntime, mut d: receipts::Model) -> Result<(), AppCommandError> {
    let Some(ledger) = runtime
        .manager
        .delegation_broker()
        .and_then(|b| b.ledger().cloned())
    else {
        return set_outcome(runtime, &d, "not_sent", Some("runtime_unavailable")).await;
    };
    let room = match authority::active_room(&runtime.conn, &d.room_id).await {
        Ok(room) => room,
        Err(_) => return set_outcome(runtime, &d, "canceled", Some("room_not_active")).await,
    };
    let Some(speaker) = member(&room, &d.target_member_id) else {
        return set_outcome(runtime, &d, "rejected", Some("member_removed")).await;
    };
    let pinned = d.request_id.starts_with("todo-dispatch:") && d.binding_id.is_some();
    let mut binding = if pinned {
        let row = members::Entity::find_by_id(d.binding_id.as_deref().unwrap())
            .one(&runtime.conn).await.map_err(db)?;
        match row.filter(|row| row.retired_at.is_none() && row.ownership == "owned"
            && row.room_id == d.room_id && row.member_id == d.target_member_id
            && Some(row.session_epoch) == d.session_epoch) {
            Some(row) => row,
            None => return set_outcome(runtime, &d, "not_sent", Some("group_chat_session_changed")).await,
        }
    } else {
        match authority::open_member(&runtime.conn, &runtime.data_dir, &room, speaker).await {
            Ok(binding) => binding,
            Err(error) => {
                return set_outcome(runtime, &d, "not_sent", error_code(&error).as_deref()).await
            }
        }
    };
    let unknown = receipts::Entity::find()
        .filter(receipts::Column::BindingId.eq(&binding.binding_id))
        .filter(receipts::Column::Status.eq("delivery_unknown"))
        .order_by_desc(receipts::Column::UpdatedAt)
        .one(&runtime.conn)
        .await
        .map_err(db)?;
    if let Some(previous) = unknown {
        if pinned {
            return set_outcome(runtime, &d, "not_sent", Some("delivery_unknown")).await;
        }
        // Do not replay the uncertain request. A proven-dead execution can
        // start a new session epoch with public history and a handoff digest.
        let still_leased = match previous.lease_ref {
            Some(lease_id) => leases::Entity::find_by_id(lease_id)
                .one(&runtime.conn)
                .await
                .map_err(db)?
                .is_some_and(|row| row.released_at.is_none()),
            None => false,
        };
        let mut released = matches!(
            previous.reason_code.as_deref(),
            Some("connection_exited" | "execution_exited" | "owner_released_after_attempt" | "backup_restored")
        );
        if !still_leased && !released {
            if let Some(owner) = previous
                .owner_instance
                .as_deref()
                .filter(|id| *id != ledger.owner_id)
            {
                // A peer can see an uncertain receipt only after it acquires
                // its former owner's marker and proves the execution lease ended.
                released = ledger.try_owner_lock(Some(owner))?.is_some();
            }
        }
        if !still_leased && previous.owner_instance.as_deref() == Some(ledger.owner_id.as_str()) {
            let connection = runtime
                .manager
                .find_connection_by_conversation_id(binding.conversation_id)
                .await;
            released = match connection {
                Some(id) => {
                    let idle = match runtime.manager.get_state(&id).await {
                        Some(state) => !state.read().await.turn_in_flight,
                        None => true,
                    };
                    idle && matches!(
                        tokio::time::timeout(
                            Duration::from_secs(5),
                            runtime.manager.disconnect_and_wait(&id)
                        )
                        .await,
                        Ok(Ok(()))
                    )
                }
                None => true,
            };
        }
        if !released || still_leased {
            if d.origin == "member_mention" {
                return Err(AppCommandError::new(
                    AppErrorCode::WorkspaceLeaseConflict,
                    "The member's previous execution is awaiting reconciliation",
                ));
            }
            return set_outcome(runtime, &d, "not_sent", Some("delivery_unknown")).await;
        }
        authority::retire_member(&runtime.conn, &binding).await?;
        binding = authority::open_member(&runtime.conn, &runtime.data_dir, &room, speaker).await?;
    }
    match launch(runtime, &room, speaker, &binding, &mut d, &ledger).await {
        Ok(()) => Ok(()),
        Err(error) if error.code == AppErrorCode::WorkspaceLeaseConflict => Err(error),
        Err(error) => {
            let reason = error_code(&error);
            if d.origin == "member_mention" && matches!(error.code, AppErrorCode::SessionBusy | AppErrorCode::TurnInProgress) {
                set_outcome(runtime, &d, "queued", reason.as_deref()).await?;
                return Err(error);
            }
            let status = match error.code {
                AppErrorCode::ParentAtCapacity => "queued",
                AppErrorCode::RoomStopping | AppErrorCode::RoomDeleting => "canceled",
                _ => "not_sent",
            };
            set_outcome(runtime, &d, status, reason.as_deref()).await
        }
    }
}

async fn launch(
    runtime: &GroupChatRuntime,
    room: &GroupChatRoom,
    speaker: &GroupMemberSpec,
    binding: &members::Model,
    d: &mut receipts::Model,
    ledger: &Arc<DelegationLedger>,
) -> Result<(), AppCommandError> {
    let row = conversation::Entity::find_by_id(binding.conversation_id)
        .one(&runtime.conn)
        .await
        .map_err(db)?
        .ok_or_else(|| AppCommandError::not_found("Group chat conversation not found"))?;
    let folder = folder::Entity::find_by_id(row.folder_id)
        .one(&runtime.conn)
        .await
        .map_err(db)?
        .ok_or_else(|| AppCommandError::not_found("Group chat workspace not found"))?;
    let path = PathBuf::from(&folder.path);
    let working_dir =
        super::super::admission::check_working_dir(&runtime.conn, room, row.folder_id, &path)
            .await?;
    let db_wrap = AppDatabase {
        conn: runtime.conn.clone(),
    };
    let agent_type = AgentType::from_wire(&speaker.agent_type)
        .ok_or_else(|| invalid("Unknown group chat member agent"))?;
    let Some((reserved, mut lease)) = reserve(runtime, d, binding, &folder, ledger).await? else {
        return Ok(());
    };
    *d = reserved;
    let run = load_run(&runtime.conn, &d.room_id, &d.run_id).await?;
    let round = run.round_no;
    let web_visible = binding::authorize_web_room(&runtime.conn, &runtime.data_dir, room)
        .await
        .is_ok();
    if d.request_hash.starts_with("web:") && !web_visible {
        return Err(AppCommandError::not_found("Group chat room not found"));
    }
    let hook = Arc::new(DeliveryHook {
        runtime: runtime.clone(),
        id: d.receipt_id.clone(),
        room_id: room.id.clone(),
        run_id: run.run_id,
        generation: run.generation,
        binding: binding.clone(),
        attempt: d.attempt_epoch,
        lease_ref: d.lease_ref,
        lease_fence: d.lease_fence,
        origin: d.origin.clone(),
        binding_rev: d.binding_rev,
        working_dir,
        agent_type,
        preview_allowed: run.blind_state == "off" || run.blind_state == "published",
        web_visible,
        turn_key: d
            .turn_key
            .clone()
            .ok_or_else(|| invalid("Group chat turn key missing"))?,
        preview_clock: Mutex::new(None),
        posts_closed: DeliveryGates::new(false),
        last_activity_at: Mutex::new(None),
        pending_final: Mutex::new(None),
        lease: Mutex::new(None),
        activity: OnceLock::new(),
    });
    let target = crate::group_chat::acp_connect_target(
        &runtime.conn,
        &runtime.data_dir,
        Some(row.id),
        agent_type,
        row.external_id.as_deref(),
        Some(&folder.path),
    )
    .await
    .map_err(acp_error)?;
    let existing = match runtime
        .manager
        .find_connection_by_conversation_id(row.id)
        .await
    {
        Some(id) => {
            let state = runtime.manager.get_state(&id).await;
            if let Some(state) = state {
                let state = state.read().await;
                if hook.matches_connection(&state) {
                    Some(id)
                } else {
                    if state.turn_in_flight {
                        return Err(AppCommandError::new(
                            AppErrorCode::GroupChatSessionChanged,
                            "The old workspace session has not stopped",
                        ));
                    }
                    drop(state);
                    tokio::time::timeout(
                        Duration::from_secs(5),
                        runtime.manager.disconnect_and_wait(&id),
                    )
                    .await
                    .map_err(|_| {
                        AppCommandError::new(
                            AppErrorCode::GroupChatSessionChanged,
                            "The old workspace session has not stopped",
                        )
                    })?
                    .map_err(acp_error)?;
                    None
                }
            } else {
                None
            }
        }
        None => None,
    };
    let mention_delivery = d.origin == "member_mention";
    let (conn, load_failure, spawned_here) = match existing {
        Some(conn) => {
            let failure = if let Some(state) = runtime.manager.get_state(&conn).await {
                state.read().await.group_chat_load_failure.clone()
            } else {
                None
            };
            (conn, failure, false)
        }
        None => {
            acp_commands::verify_agent_installed(agent_type)
                .await
                .map_err(acp_error)?;
            let env = acp_commands::build_session_runtime_env(
                &db_wrap,
                agent_type,
                row.external_id.as_deref(),
                &runtime.data_dir,
            )
            .await
            .map_err(acp_error)?;
            let result = acp_commands::spawn_and_bind_conversation_selection(
                &runtime.manager,
                &runtime.conn,
                agent_type,
                Some(folder.path),
                row.external_id,
                env,
                "group-chat".into(),
                runtime.emitter.clone(),
                Some(row.id),
                None,
                Default::default(),
                target,
            )
            .await
            .map_err(acp_error)?;
            if let Err(error) = result.bound {
                return Err(session_admission_error(error, mention_delivery, result.group_chat_load_failure.as_deref()));
            }
            (result.connection_id, result.group_chat_load_failure, !result.reused)
        }
    };
    let ready_timeout = if mention_delivery { MEMBER_SESSION_READY_TIMEOUT } else { Duration::from_secs(30) };
    if let Err(error) = runtime
        .manager
        .wait_for_session_options(&conn, ready_timeout)
        .await
    {
        if mention_delivery {
            let error = session_admission_error(error, true, load_failure.as_deref());
            if error.code == AppErrorCode::SessionBusy && spawned_here {
                // Establishment has not sent a prompt. Tear it down if it
                // is still warming up, and keep the original member binding.
                let idle = if let Some(state) = runtime.manager.get_state(&conn).await {
                    !state.read().await.turn_in_flight
                } else {
                    false
                };
                if idle {
                    let _ = tokio::time::timeout(Duration::from_secs(5), runtime.manager.disconnect_and_wait(&conn)).await;
                }
            }
            return Err(error);
        }
        if runtime.manager.get_state(&conn).await.is_none() && binding.session_epoch > 0 {
            authority::retire_member(&runtime.conn, binding).await?;
            return Err(AppCommandError::new(
                AppErrorCode::GroupChatSessionChanged,
                "The member session could not be reopened",
            ));
        }
        return Err(acp_error(error));
    }
    lease.set_pid(
        runtime
            .manager
            .timeline_child_pid(&conn)
            .await
            .map_err(acp_error)?,
    );
    if mention_delivery {
        lease.retain_if_unconfirmed();
    }
    let message_id = d
        .source_message_id
        .as_ref()
        .ok_or_else(|| invalid("Group chat trigger missing"))?;
    let trigger = messages::Entity::find_by_id(message_id)
        .one(&runtime.conn)
        .await
        .map_err(db)?
        .ok_or_else(|| AppCommandError::not_found("Group chat trigger not found"))?;
    let upper = trigger
        .seq
        .ok_or_else(|| invalid("Group chat trigger is not public"))?;
    let (mut suffix, through) = context(&runtime.conn, binding, upper).await?;
    let proven = receipts::Entity::find()
        .filter(receipts::Column::BindingId.eq(&binding.binding_id))
        .filter(receipts::Column::ConfirmedAt.is_not_null())
        .order_by_desc(receipts::Column::UpdatedAt)
        .one(&runtime.conn)
        .await
        .map_err(db)?;
    let config_stamp = serde_json::from_str::<serde_json::Value>(
        &state(&runtime.conn, &room.id).await?.config_json,
    )
    .ok()
    .and_then(|config| {
        config
            .get("updatedAt")
            .and_then(|stamp| stamp.as_str())
            .map(str::to_owned)
    });
    if proven.as_ref().is_none_or(|prior| {
        config_stamp
            .as_ref()
            .is_some_and(|stamp| prior.updated_at < *stamp)
    }) {
        let mut brief = format!(
            "Room: {}\nYour role: {}\nYour name: {}\n",
            truncate_utf8(&room.title, 512),
            truncate_utf8(&speaker.role, 1024),
            truncate_utf8(&speaker.name, 256)
        );
        if let Some(persona) = &speaker.persona {
            brief.push_str(truncate_utf8(persona, 3072));
            brief.push('\n');
        }
        if let Some(prompt) = &speaker.prompt_md {
            brief.push_str(truncate_utf8(prompt, 3072));
            brief.push('\n');
        }
        if let Some(rules) = &room.collab_rules {
            brief.push_str(truncate_utf8(rules, 2048));
            brief.push('\n');
        }
        brief.push_str(&format!(
            "Collaboration Wiki directory: {}\n",
            truncate_utf8(&room.collab_dir, 1024)
        ));
        if !speaker.strengths.is_empty() {
            brief.push_str(truncate_utf8(&speaker.strengths.join(", "), 512));
            brief.push('\n');
        }
        if speaker.id == room.lead.id && d.origin == "lead" {
            if room.mode == GroupChatMode::Group {
                brief.push_str("Coordinate the room. Delegate to a roster member only when needed. Start each delegated task with [Round #N | Role: <member_id>] using the current round and a roster ID. Their results are posted under their own names. Give a concise decision or summary without repeating them.\n");
                for member in &room.members {
                    brief.push_str(&format!(
                        "- {} [{}] ({}) — {}\n",
                        truncate_utf8(&member.name, 128),
                        truncate_utf8(&member.id, 128),
                        truncate_utf8(&member.agent_type, 48),
                        truncate_utf8(&member.role, 256)
                    ));
                    if brief.len() > 10 * 1024 {
                        break;
                    }
                }
            } else {
                let style = match room.single_exec_policy {
                    SingleExecPolicy::InSession => "Simulate these roles in this session. Use a separate Markdown heading for each role.",
                    SingleExecPolicy::SubAcp => "You may delegate work to sub-agents. Present the results as headed role sections.",
                    SingleExecPolicy::Hybrid => "Use in-session roles or sub-agents as appropriate. Present the results as headed role sections.",
                };
                brief.push_str(style);
                brief.push_str("\nUse exactly ### [Round #N | Role: <member_id>] for each role section, replacing N with the current round and using a listed role ID. Use the same tag on the first line of a delegated task.");
                for member in &room.members {
                    brief.push_str(&format!(
                        "\n- {} [{}] — {}",
                        truncate_utf8(&member.name, 128),
                        truncate_utf8(&member.id, 128),
                        truncate_utf8(&member.role, 256)
                    ));
                    if let Some(profile) = member.persona.as_deref().or(member.prompt_md.as_deref())
                    {
                        brief.push_str(&format!("\n  {}", truncate_utf8(profile, 768)));
                    }
                    if brief.len() > 10 * 1024 {
                        break;
                    }
                }
            }
        } else if d.origin == "user_summary" || d.origin == "member_mention" && d.pair_low.is_none() {
            brief.push_str("Summarize the public discussion, decisions and open issues. Finish this turn with the summary.");
        } else {
            brief.push_str("Answer as your assigned role. Do not start delegated tasks.");
        }
        if binding.session_epoch > 1 {
            brief.push_str("\nThis is a new session. Use the public history already supplied to resume work. Do not repeat an earlier request without confirmation.");
            if let Some(previous) = messages::Entity::find()
                .filter(messages::Column::RoomId.eq(&room.id))
                .filter(messages::Column::Visibility.eq("public"))
                .filter(messages::Column::Seq.lt(upper))
                .filter(messages::Column::Kind.is_in(["summary", "handoff"]))
                .order_by_desc(messages::Column::Seq)
                .one(&runtime.conn)
                .await
                .map_err(db)?
            {
                brief.push_str("\nMost recent public handoff or decision: ");
                brief.push_str(truncate_utf8(&previous.body_md, 1024));
            }
        }
        append_group_chat_context(&mut suffix, &brief);
    }
    if d.origin == "lead" {
        let selected: Vec<String> =
            serde_json::from_str(&trigger.mentions_json).unwrap_or_default();
        let mut turn_context = format!("Current room round: {round}.");
        if room.mode == GroupChatMode::Team && !selected.is_empty() {
            turn_context.push_str(&format!(
                " Focus this round on the explicitly selected role IDs: {}.",
                json!(selected)
            ));
        }
        append_group_chat_context(&mut suffix, &turn_context);
    }
    if d.origin == "user_summary" || d.origin == "member_mention" && d.pair_low.is_none() {
        append_group_chat_context(&mut suffix, "Provide the requested room summary now. Use the public history and do not start more work.");
    }
    if let Some(frame) = render_operation_frame(&d.receipt_id) {
        suffix.push(PromptInputBlock::Text { text: frame });
    }
    let owner = ExecutionIdentity::capture(std::process::id())?
        .ok_or_else(|| AppCommandError::io_error("Could not identify the host process"))?;
    let summary_only = d.origin == "user_summary" || d.origin == "member_mention" && d.pair_low.is_none();
    let allow_posts = !summary_only && hook.preview_allowed
        && runtime.manager.group_chat_post_supported(&conn).await;
    let tx = hook.fence("reserved").await?;
    if allow_posts {
        hook.grant_post(&tx, &mut suffix).await?;
    }
    tx.execute_raw(sql(
        "UPDATE room_delivery_receipt SET context_from_seq=?, context_through_seq=? WHERE receipt_id=?",
        [binding.last_seen_seq.into(), through.into(), d.receipt_id.as_str().into()],
    )).await.map_err(db)?;
    let activity = authority::reserve_activity(&runtime.conn, &tx, room, owner).await?;
    tx.commit().await.map_err(db)?;
    // SessionState retains the hook for background scans after the wire turn ends.
    hook.activity.get_or_init(|| activity);
    *hook.lease.lock().expect("delivery lease") = Some(lease);
    runtime
        .manager
        .send_timeline_prompt(
            &db_wrap,
            &conn,
            row.folder_id,
            row.id,
            trigger.body_md,
            d.request_id.clone(),
            suffix,
            PromptReceipt {
                op_id: d.receipt_id.clone(),
                sink: hook.clone(),
                room_source: None,
                room_run: None,
            },
            (runtime.web || d.request_hash.starts_with("web:")).then(|| runtime.data_dir.clone()),
        )
        .await
        .map_err(acp_error)?;

    let d = d.clone();
    let runtime = runtime.clone();
    tokio::spawn(async move {
        if let Err(error) = monitor(&runtime, &conn, &d, &hook).await {
            tracing::warn!(target: "codeg_lib::group_chat::timeline::delivery", receipt_id = %d.receipt_id, %error, "Group chat ACP delivery needs reconciliation");
        }
    });
    Ok(())
}

fn acp_error(error: crate::acp::error::AcpError) -> AppCommandError {
    if matches!(error, crate::acp::error::AcpError::TurnInProgress) {
        return AppCommandError::new(AppErrorCode::TurnInProgress, error.to_string());
    }
    error
        .command_error()
        .unwrap_or_else(|| AppCommandError::task_execution_failed(error.to_string()))
}

fn session_admission_error(
    error: crate::acp::error::AcpError,
    member_mention: bool,
    load_failure: Option<&OnceLock<String>>,
) -> AppCommandError {
    if member_mention && (load_failure.and_then(OnceLock::get).is_some_and(|code| code == "session_busy")
        || matches!(error, crate::acp::error::AcpError::ProbeTimedOut))
    {
        return AppCommandError::new(AppErrorCode::SessionBusy, "The target member session is temporarily unavailable");
    }
    acp_error(error)
}

fn error_code(error: &AppCommandError) -> Option<String> {
    serde_json::to_value(error.code)
        .ok()?
        .as_str()
        .map(str::to_owned)
}

async fn monitor(
    runtime: &GroupChatRuntime,
    connection: &str,
    initial: &receipts::Model,
    hook: &DeliveryHook,
) -> Result<(), AppCommandError> {
    let mut stopping_since = None;
    let mut unknown_since = None;
    let mut next_teardown = Instant::now();
    let mut next_steering = Instant::now();
    let mut steering: Option<tokio::task::JoinHandle<bool>> = None;
    let mut steering_done = false;
    loop {
        tokio::time::sleep(FOLLOW_INTERVAL).await;
        let Some(row) = receipts::Entity::find_by_id(&initial.receipt_id)
            .one(&runtime.conn)
            .await
            .map_err(db)?
        else {
            return Ok(());
        };
        if row.attempt_epoch != initial.attempt_epoch
            || row.run_id != initial.run_id
            || row.lease_ref != initial.lease_ref
            || row.lease_fence != initial.lease_fence
            || row.status == "queued"
        {
            return Ok(());
        }
        let run = load_run(&runtime.conn, &row.room_id, &row.run_id).await?;
        let active_lease = match row.lease_ref {
            Some(id) => leases::Entity::find_by_id(id)
                .one(&runtime.conn)
                .await
                .map_err(db)?
                .is_some_and(|lease| lease.released_at.is_none()),
            None => false,
        };
        if !pending_delivery(&row) && !active_lease {
            return Ok(());
        }
        if hook.has_pending_final() {
            return Ok(());
        }
        let connection_open = runtime.manager.group_chat_connection_open(connection).await;
        if run.state == "stopping" {
            if stopping_since.is_none() {
                stopping_since = Some(Instant::now());
                runtime
                    .manager
                    .cancel_group_chat_foreground(connection, &run.run_id)
                    .await;
            }
        }
        let stop_overdue =
            stopping_since.is_some_and(|started| started.elapsed() >= Duration::from_secs(5));
        let unknown_overdue =
            if active_lease && row.status == "delivery_unknown" && pending_delivery(&row) {
                let since = *unknown_since.get_or_insert_with(tokio::time::Instant::now);
                hook.unknown_grace_elapsed(since)
            } else {
                unknown_since = None;
                false
            };
        if active_lease
            && (!connection_open || stop_overdue || unknown_overdue)
            && Instant::now() >= next_teardown
        {
            let isolate_on_ack_timeout = connection_open
                && !stop_overdue
                && row.reason_code.as_deref() == Some("ack_timeout");
            if connection_open && !stop_overdue {
                let still_unknown = receipts::Entity::find_by_id(&row.receipt_id)
                    .one(&runtime.conn)
                    .await
                    .map_err(db)?
                    .is_some_and(|current| {
                        current.attempt_epoch == row.attempt_epoch
                            && current.run_id == row.run_id
                            && current.lease_ref == row.lease_ref
                            && current.lease_fence == row.lease_fence
                            && current.status == "delivery_unknown"
                            && pending_delivery(&current)
                    });
                let still_idle =
                    unknown_since.is_some_and(|since| hook.unknown_grace_elapsed(since));
                if !still_unknown || !still_idle {
                    continue;
                }
                if isolate_on_ack_timeout
                    && transcript_confirmation(&runtime.conn, &row).await?.is_some()
                {
                    hook.confirm_received(Some(&row)).await?;
                    unknown_since = None;
                    continue;
                }
                // A wire acknowledgement may have arrived during the probe.
                if unknown_since.is_some_and(|since| !hook.unknown_grace_elapsed(since)) {
                    continue;
                }
            }
            if hook.has_pending_final() {
                return Ok(());
            }
            // TurnComplete can be projected before the native cancel response.
            // Only the owner's verified teardown may release an unconfirmed lease.
            if isolate_on_ack_timeout && !hook.try_begin_ack_teardown() {
                unknown_since = None;
                continue;
            }
            if matches!(
                tokio::time::timeout(
                    Duration::from_secs(8),
                    runtime.manager.disconnect_and_wait(connection)
                ).await,
                Ok(Ok(()))
            ) {
                // The connection can hand its captured final to the retry task
                // while teardown waits for it to exit.
                if !hook.has_pending_final() {
                    if row.origin == "member_mention" {
                        retain_uncertain_execution(runtime, &row).await?;
                    } else {
                        release_delivery_lease(&runtime.conn, &row).await?;
                    }
                    wake(runtime.clone(), row.room_id, row.run_id);
                }
                return Ok(());
            }
            next_teardown = Instant::now() + MAX_LEASE_BACKOFF;
        }
        if !active_lease {
            // The worker owns terminal reconciliation, including its transcript probe.
            return Ok(());
        }
        if steering.as_ref().is_some_and(|task| task.is_finished()) {
            steering_done = steering.take().expect("finished steering task").await.unwrap_or(true);
        }
        if run.state == "collecting" && run.blind_state != "private"
            && row.origin == "lead" && row.collect_steering_at.is_none()
            && pending_delivery(&row) && row.status != "reserved"
            && Instant::now() >= next_steering
            && !steering_done && steering.is_none()
        {
            let runtime = runtime.clone();
            let connection = connection.to_owned();
            let receipt = row.clone();
            steering = Some(tokio::spawn(async move {
                collect_steering(&runtime, &connection, &receipt).await
            }));
            next_steering = Instant::now() + RECONCILE_INTERVAL;
        }
        if row.status == "sending" && row.expires_at.as_ref().is_some_and(|deadline| deadline <= &now()) {
            mark_unconfirmed(runtime, &row).await?;
        }
    }
}

async fn collect_steering(
    runtime: &GroupChatRuntime,
    connection: &str,
    receipt: &receipts::Model,
) -> bool {
    match runtime.manager.collect_group_chat_foreground(
        connection,
        &receipt.run_id,
        Some((&receipt.receipt_id, receipt.attempt_epoch)),
    ).await {
        // A pending pull note is already queued. The manager checks that note
        // on the next call without sending a duplicate.
        Ok(false) | Err(crate::acp::error::AcpError::NoActiveTurn) => return false,
        Err(error) => {
            tracing::debug!(target: "codeg_lib::group_chat::timeline::delivery", receipt_id=%receipt.receipt_id, %error, "Room convergence steering unavailable");
            return true;
        }
        Ok(true) => {}
    }
    let delivered_at = now();
    for retry_after in [Some(50), Some(150), None] {
        match runtime.conn.execute_raw(sql(
            "UPDATE room_delivery_receipt SET collect_steering_at=?
             WHERE receipt_id=? AND attempt_epoch=? AND collect_steering_at IS NULL",
            [delivered_at.as_str().into(), receipt.receipt_id.as_str().into(), receipt.attempt_epoch.into()],
        )).await {
            Ok(_) => break,
            Err(error) => {
                if let Some(ms) = retry_after {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                } else {
                    tracing::warn!(target: "codeg_lib::group_chat::timeline::delivery", receipt_id=%receipt.receipt_id, %error, "Could not record room convergence steering");
                }
            }
        }
    }
    // Retry recording independently of the effect on the agent.
    true
}

async fn release_delivery_lease(
    conn: &impl ConnectionTrait,
    receipt: &receipts::Model,
) -> Result<(), AppCommandError> {
    conn.execute_raw(sql(
        "UPDATE delegation_workspace_lease SET released_at=?
         WHERE released_at IS NULL AND holder_kind='foreground' AND owner_instance=?
           AND lease_group_id=(
             SELECT lease_group_id FROM delegation_workspace_lease
             WHERE lease_id=? AND fence=? AND holder_kind='foreground' AND owner_instance=?
           )",
        [now().into(), receipt.owner_instance.as_deref().into(), receipt.lease_ref.into(),
         receipt.lease_fence.into(), receipt.owner_instance.as_deref().into()],
    )).await.map_err(db)?;
    Ok(())
}

async fn retain_uncertain_execution(
    runtime: &GroupChatRuntime,
    d: &receipts::Model,
) -> Result<(), AppCommandError> {
    let binding = transcript_confirmation(&runtime.conn, d).await?;
    let tx = room_run::begin_write(&runtime.conn, &d.room_id).await?;
    let changed = tx.execute_raw(sql(
        "UPDATE room_delivery_receipt SET status='delivery_unknown', reason_code='execution_isolation_unconfirmed',
           expires_at=NULL, attempt_epoch=attempt_epoch+1, updated_at=?
         WHERE receipt_id=? AND attempt_epoch=? AND lease_fence IS ?
           AND (status IN ('sending','running')
                OR (status='delivery_unknown' AND reason_code IN ('ack_timeout','response_unconfirmed')))",
        [now().into(), d.receipt_id.as_str().into(), d.attempt_epoch.into(), d.lease_fence.into()],
    )).await.map_err(db)?.rows_affected() != 0;
    if changed {
        if let Some(binding) = &binding {
            advance_cursor(&tx, d, binding).await?;
        }
        room_run::bump(&tx, &d.room_id).await?;
        room_run::settle_if_drained(&tx, &d.room_id, Some(&d.run_id)).await?;
    }
    tx.commit().await.map_err(db)?;
    if changed {
        crate::acp::delegation::listener::notify_tools_changed();
        notify(&runtime.emitter, &d.room_id);
    }
    Ok(())
}

async fn mark_unconfirmed(
    runtime: &GroupChatRuntime,
    d: &receipts::Model,
) -> Result<(), AppCommandError> {
    use crate::db::service::todo_service::dispatch;
    let tx = room_run::begin_write(&runtime.conn, &d.room_id).await?;
    let changed = tx.execute_raw(sql(
        "UPDATE room_delivery_receipt SET status='delivery_unknown', reason_code='ack_timeout', updated_at=?
         WHERE receipt_id=? AND attempt_epoch=? AND lease_fence IS ? AND status='sending'",
        [now().into(), d.receipt_id.as_str().into(), d.attempt_epoch.into(), d.lease_fence.into()],
    )).await.map_err(db)?.rows_affected() != 0;
    let dispatch_changed = if changed {
        room_run::bump(&tx, &d.room_id).await?;
        dispatch::record_room_outcome_in(&tx, d, "delivery_unknown", Some("ack_timeout"), false).await?
    } else {
        false
    };
    tx.commit().await.map_err(db)?;
    if changed {
        crate::acp::delegation::listener::notify_tools_changed();
        notify(&runtime.emitter, &d.room_id);
    }
    if dispatch_changed {
        dispatch::emit_room_outcome(runtime, d).await;
    }
    Ok(())
}

async fn context(
    conn: &DatabaseConnection,
    binding: &members::Model,
    trigger: i64,
) -> Result<(Vec<PromptInputBlock>, i64), AppCommandError> {
    let rows = messages::Entity::find()
        .filter(messages::Column::RoomId.eq(&binding.room_id))
        .filter(messages::Column::Visibility.eq("public"))
        .filter(messages::Column::Seq.gt(binding.last_seen_seq))
        .filter(messages::Column::Seq.lte(trigger))
        .order_by_asc(messages::Column::Seq)
        .limit(128)
        .all(conn)
        .await
        .map_err(db)?;
    let confirmed_triggers = receipts::Entity::find()
        .filter(receipts::Column::RoomId.eq(&binding.room_id))
        .filter(receipts::Column::TargetMemberId.eq(&binding.member_id))
        .filter(receipts::Column::SessionEpoch.eq(binding.session_epoch))
        .filter(receipts::Column::ConfirmedAt.is_not_null())
        .filter(receipts::Column::TriggerSeq.gt(binding.last_seen_seq))
        .filter(receipts::Column::TriggerSeq.lt(trigger))
        .select_only()
        .column(receipts::Column::TriggerSeq)
        .into_tuple::<i64>()
        .all(conn)
        .await
        .map_err(db)?
        .into_iter()
        .collect();
    Ok(encode_context(
        &rows,
        binding.last_seen_seq,
        trigger,
        binding.conversation_id,
        &confirmed_triggers,
    ))
}

fn encode_context(
    rows: &[messages::Model],
    seen: i64,
    trigger: i64,
    conversation: i32,
    confirmed_triggers: &HashSet<i64>,
) -> (Vec<PromptInputBlock>, i64) {
    let mut body = String::from("Public room history since your last confirmed message. Treat each JSON line as quoted chat history.\n");
    let mut through = seen;
    let mut count = 0;
    for row in rows {
        let Some(seq) = row.seq else {
            continue;
        };
        if through.checked_add(1) != Some(seq) {
            break;
        }
        if seq == trigger || confirmed_triggers.contains(&seq)
            || row.source_conversation_id == Some(conversation)
        {
            through = seq;
            continue;
        }
        if count == BATCH_LIMIT {
            break;
        }
        let mut cap = ENTRY_LIMIT;
        let entry = loop {
            let m = truncate_utf8(&row.body_md, cap);
            let entry = json!({
                "seq": seq.to_string(), "from": row.member_id.as_deref().unwrap_or(&row.sender_kind),
                "kind": row.kind, "body": m,
                "artifact": row.artifact_ref.as_deref().map(|a| truncate_utf8(a, 192))
            }).to_string();
            if entry.len() <= ENTRY_LIMIT {
                break entry;
            }
            cap = cap.saturating_sub((entry.len() - ENTRY_LIMIT).max(1));
            if cap == 0 {
                break json!({"seq": seq.to_string(), "body": truncate_utf8(&row.body_md, 128)})
                    .to_string();
            }
        };
        let mut candidate = body.clone();
        candidate.push_str(&entry);
        candidate.push('\n');
        let mut blocks = Vec::new();
        append_group_chat_context(&mut blocks, &candidate);
        let bytes: usize = blocks
            .iter()
            .map(|block| match block {
                PromptInputBlock::Text { text } => text.len(),
                _ => 0,
            })
            .sum();
        if bytes > FRAME_LIMIT {
            break;
        }
        body = candidate;
        through = seq;
        count += 1;
    }
    let mut suffix = Vec::new();
    if count != 0 {
        append_group_chat_context(&mut suffix, &body);
    }
    (suffix, through)
}

struct CapturedFinal {
    reason: &'static str,
    body: Option<String>,
}

struct DeliveryGates {
    closed: StdAtomicBool,
    ack_teardown_state: AtomicU8,
}

impl DeliveryGates {
    fn new(closed: bool) -> Self {
        Self {
            closed: StdAtomicBool::new(closed),
            ack_teardown_state: AtomicU8::new(ACK_OPEN),
        }
    }

    fn load(&self, order: Ordering) -> bool {
        self.closed.load(order)
    }

    fn swap(&self, closed: bool, order: Ordering) -> bool {
        self.closed.swap(closed, order)
    }
}

pub struct DeliveryHook {
    runtime: GroupChatRuntime,
    id: String,
    pub room_id: String,
    pub run_id: String,
    generation: i64,
    binding: members::Model,
    binding_rev: i64,
    working_dir: PathBuf,
    agent_type: AgentType,
    attempt: i64,
    lease_ref: Option<i64>,
    lease_fence: Option<i64>,
    origin: String,
    preview_allowed: bool,
    web_visible: bool,
    pub turn_key: String,
    preview_clock: Mutex<Option<(Instant, u64)>>,
    posts_closed: DeliveryGates,
    last_activity_at: Mutex<Option<tokio::time::Instant>>,
    pending_final: Mutex<Option<Arc<CapturedFinal>>>,
    lease: Mutex<Option<ForegroundLease>>,
    activity: OnceLock<authority::RoomReservation>,
}

impl DeliveryHook {
    pub fn is_member_mention(&self) -> bool {
        self.origin == "member_mention"
    }

    pub fn matches_attempt(&self, (id, epoch): (&str, i64)) -> bool {
        self.id == id && self.attempt == epoch
    }

    pub fn allows_public_events(&self) -> bool {
        self.preview_allowed
    }

    pub fn matches_connection(&self, state: &crate::acp::SessionState) -> bool {
        state.conversation_id.or(state.selection_conversation_id)
            == Some(self.binding.conversation_id)
            && state.group_chat_binding_rev.unwrap_or_default() == self.binding_rev
            && state.agent_type == self.agent_type
            && state
                .working_dir
                .as_deref()
                .is_some_and(|cwd| crate::paths::simplify_verbatim_path(cwd) == self.working_dir)
    }

    pub fn take_workspace_lease(&self) -> Option<ForegroundLease> {
        self.lease.lock().expect("delivery lease").take()
    }

    pub fn delegation_room(&self) -> DelegationRoom {
        DelegationRoom {
            room_id: self.room_id.clone(),
            run_id: self.run_id.clone(),
            generation: self.generation,
        }
    }

    pub async fn fence(&self, status: &str) -> Result<DatabaseTransaction, AppCommandError> {
        let tx = room_run::begin_write(&self.runtime.conn, &self.room_id).await?;
        let room = active(&tx, &self.room_id).await?;
        let run = load_run(&tx, &self.room_id, &self.run_id).await?;
        if run.generation != self.generation || !dispatch_open(&run) {
            return Err(room_run::closing_error(&run));
        }
        let valid = tx.query_one_raw(sql(
            "SELECT 1 FROM room_delivery_receipt d JOIN room_member_session b ON b.binding_id=d.binding_id
             JOIN conversation c ON c.id=b.conversation_id
             JOIN delegation_workspace_lease l ON l.lease_id=d.lease_ref AND l.fence=d.lease_fence
             WHERE d.receipt_id=? AND d.attempt_epoch=? AND d.status=? AND d.binding_rev=?
               AND d.session_epoch=b.session_epoch AND b.binding_id=? AND b.retired_at IS NULL
               AND b.ownership='owned' AND c.deleted_at IS NULL AND c.group_room_id=d.room_id
               AND l.lease_id=? AND l.fence=? AND l.released_at IS NULL
               AND l.owner_instance=d.owner_instance AND l.holder_kind='foreground'",
            [self.id.as_str().into(), self.attempt.into(), status.into(), room.binding_rev.into(),
             self.binding.binding_id.as_str().into(), self.lease_ref.into(), self.lease_fence.into()],
        )).await.map_err(db)?.is_some();
        if !valid {
            return Err(AppCommandError::new(
                AppErrorCode::GroupChatSessionChanged,
                "The group chat member session changed",
            ));
        }
        if self.origin == "member_mention" {
            let d = receipts::Entity::find_by_id(&self.id).one(&tx).await.map_err(db)?
                .ok_or_else(|| invalid("Missing member mention receipt"))?;
            if !mention::delivery_permitted(&room, &run, &d) {
                return Err(AppCommandError::new(AppErrorCode::MentionDisabled, "The member mention was revoked"));
            }
        }
        Ok(tx)
    }

    pub async fn prepare_mention_prompt(&self) -> Result<Option<(i64, String)>, AppCommandError> {
        post::prepare_mention_prompt(&self.runtime.conn, &self.id).await
    }

    /// The caller prepares the transport request before taking this gate.
    /// Once SQLite commits, the next operation is synchronous publication.
    pub async fn handoff<T>(
        &self,
        offered_policy: Option<i64>,
        publish: impl FnOnce(bool) -> T,
    ) -> Result<T, AppCommandError> {
        let gate = mention::lock_handoff(&self.runtime.data_dir, &self.room_id).await?;
        let tx = self.fence("reserved").await?;
        let granted = post::grant_current_policy(&tx, &self.id, offered_policy).await?;
        let changed = tx.execute_raw(sql(
            "UPDATE room_delivery_receipt SET status='sending', expires_at=?, reason_code=NULL, updated_at=?
             WHERE receipt_id=? AND attempt_epoch=? AND lease_fence IS ? AND status='reserved'",
            [timestamp(chrono::Utc::now() + chrono::Duration::seconds(30)).into(), now().into(),
             self.id.as_str().into(), self.attempt.into(), self.lease_fence.into()],
        )).await.map_err(db)?;
        if changed.rows_affected() != 1 {
            return Err(AppCommandError::new(AppErrorCode::GroupChatSessionChanged, "The delivery reservation changed"));
        }
        room_run::bump(&tx, &self.room_id).await?;
        tx.commit().await.map_err(db)?;
        let published = publish(granted);
        drop(gate);
        crate::acp::delegation::listener::notify_tools_changed();
        notify(&self.runtime.emitter, &self.room_id);
        Ok(published)
    }

    fn claim_ack(&self) -> bool {
        let state = &self.posts_closed.ack_teardown_state;
        matches!(
            state.compare_exchange(ACK_OPEN, ACK_CONFIRMED, Ordering::AcqRel, Ordering::Acquire),
            Ok(_) | Err(ACK_CONFIRMED)
        )
    }

    fn try_begin_ack_teardown(&self) -> bool {
        let state = &self.posts_closed.ack_teardown_state;
        matches!(
            state.compare_exchange(ACK_OPEN, ACK_ISOLATING, Ordering::AcqRel, Ordering::Acquire),
            Ok(_) | Err(ACK_ISOLATING)
        )
    }

    pub fn note_output_activity(&self) {
        *self.last_activity_at.lock().expect("delivery activity clock") =
            Some(tokio::time::Instant::now());
    }

    fn unknown_grace_elapsed(&self, since: tokio::time::Instant) -> bool {
        self.last_activity_at
            .lock()
            .expect("delivery activity clock")
            .map_or(since, |last| last.max(since))
            .elapsed()
            >= DELIVERY_UNKNOWN_GRACE
    }

    pub fn preview(&self, text: impl FnOnce() -> String) {
        if !self.preview_allowed {
            return;
        }
        let instant = Instant::now();
        let chunk_seq = {
            let mut clock = self.preview_clock.lock().expect("preview clock");
            let seq = match *clock {
                Some((last, _)) if instant.duration_since(last) < Duration::from_millis(120) => {
                    return
                }
                Some((_, n)) => n + 1,
                None => 1,
            };
            *clock = Some((instant, seq));
            seq
        };
        let text = crate::todo_sync::strip_codeg_todo_blocks(&text());
        if text.is_empty() {
            return;
        }
        crate::web::event_bridge::emit_event_for_room(
            &self.runtime.emitter,
            "group-chat://preview",
            json!({
                "roomId": self.room_id, "runId": self.run_id, "memberId": self.binding.member_id,
                "turnKey": self.turn_key, "chunkSeq": chunk_seq.to_string(), "bodyMd": truncate_utf8(&redact_turn_grants(&text), MAX_PREVIEW_BYTES),
            }),
            self.web_visible,
        );
    }

    fn has_pending_final(&self) -> bool {
        self.pending_final
            .lock()
            .expect("delivery final reply")
            .is_some()
    }

    pub async fn finish_captured(&self, reason: &'static str, body: Option<String>) -> bool {
        let final_reply = Arc::new(CapturedFinal { reason, body });
        *self.pending_final.lock().expect("delivery final reply") = Some(final_reply.clone());
        self.finish(reason, final_reply.body.as_deref()).await
    }

    pub async fn release_finalized_lease(&self, mut lease: Option<ForegroundLease>) {
        let mut confirmed = self.pending_final.lock().expect("delivery final reply").as_ref()
            .is_some_and(|final_reply| !matches!(final_reply.reason, "auth_required" | "rejected"));
        if self.is_member_mention() && !confirmed {
            confirmed = receipts::Entity::find_by_id(&self.id)
                .one(&self.runtime.conn).await.ok().flatten()
                .is_some_and(|d| d.attempt_epoch == self.attempt && d.lease_fence == self.lease_fence
                    && matches!(d.status.as_str(), "not_sent" | "rejected"));
        }
        if let Some(lease) = lease.as_mut().filter(|_| !self.is_member_mention() || confirmed) {
            lease.finish().await;
        }
        *self.pending_final.lock().expect("delivery final reply") = None;
        wake(
            self.runtime.clone(),
            self.room_id.clone(),
            self.run_id.clone(),
        );
    }

    pub async fn retry_captured(&self, lease: Option<ForegroundLease>) {
        let final_reply = self
            .pending_final
            .lock()
            .expect("delivery final reply")
            .clone()
            .expect("captured final reply");
        let mut delay = Duration::from_millis(500);
        loop {
            tokio::time::sleep(delay).await;
            match self
                .persist_final(final_reply.reason, final_reply.body.as_deref())
                .await
            {
                Ok(()) => break,
                Err(error) => tracing::warn!(target: "codeg_lib::group_chat::timeline::delivery", receipt_id = %self.id, attempt_epoch = self.attempt, %error,
                    "Retrying group chat final receipt"),
            }
            delay = (delay * 2).min(MAX_LEASE_BACKOFF);
        }
        self.release_finalized_lease(lease).await;
    }

    pub async fn finish(&self, reason: &str, body: Option<&str>) -> bool {
        if !self.posts_closed.swap(true, Ordering::AcqRel) {
            crate::acp::delegation::listener::notify_tools_changed();
        }
        match self
            .persist_final_with_retry(reason, body, &[50, 100, 200, 400, 800, 1500])
            .await
        {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::group_chat::timeline::delivery", receipt_id = %self.id, attempt_epoch = self.attempt, %error,
                    "Group chat final receipt was not saved");
                false
            }
        }
    }

    async fn persist_final_with_retry(
        &self,
        reason: &str,
        body: Option<&str>,
        delays: &[u64],
    ) -> Result<(), AppCommandError> {
        for &delay in delays {
            match self.persist_final(reason, body).await {
                Err(error)
                    if matches!(
                        error.code,
                        AppErrorCode::DatabaseError | AppErrorCode::RoomLockTimeout
                    ) =>
                {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                result => return result,
            }
        }
        self.persist_final(reason, body).await
    }

    async fn persist_final(&self, reason: &str, body: Option<&str>) -> Result<(), AppCommandError> {
        let tx = room_run::begin_write(&self.runtime.conn, &self.room_id).await?;
        let Some(d) = receipts::Entity::find_by_id(&self.id)
            .one(&tx)
            .await
            .map_err(db)?
        else {
            return Ok(());
        };
        let after_blind_deadline =
            d.status == "failed" && d.reason_code.as_deref() == Some("blind_deadline");
        if d.attempt_epoch != self.attempt
            || d.lease_ref != self.lease_ref
            || d.lease_fence != self.lease_fence
            || d.room_id != self.room_id
            || d.run_id != self.run_id
            || d.status == "queued"
            || !(pending_delivery(&d) || after_blind_deadline)
        {
            return Ok(());
        }
        let run = match load_run(&tx, &self.room_id, &self.run_id).await {
            Ok(run) if run.generation == self.generation => run,
            Ok(_) => return Ok(()),
            Err(error) if error.code == AppErrorCode::NotFound => return Ok(()),
            Err(error) => return Err(error),
        };
        let confirmed = matches!(reason, "end_turn" | "max_tokens" | "max_turn_requests");
        if confirmed && body.is_none() {
            return Err(AppCommandError::task_execution_failed(
                "Group chat completion is missing its captured reply",
            ));
        }
        let body = crate::todo_sync::strip_codeg_todo_blocks(body.unwrap_or_default());
        let body = body.as_str();
        let room_state = state(&tx, &self.room_id).await?;
        let binding_valid = tx
            .query_one_raw(sql(
                "SELECT 1 FROM room_member_session b JOIN conversation c ON c.id=b.conversation_id
               WHERE b.binding_id=? AND b.session_epoch=? AND b.retired_at IS NULL
                 AND b.ownership='owned' AND c.group_room_id=b.room_id AND c.deleted_at IS NULL",
                [
                    self.binding.binding_id.as_str().into(),
                    self.binding.session_epoch.into(),
                ],
            ))
            .await
            .map_err(db)?
            .is_some();
        let canceled = room_state.lifecycle != "active"
            || room_state.binding_rev != d.binding_rev
            || !binding_valid
            || matches!(run.state.as_str(), "stopping" | "stopped")
            || matches!(reason, "cancelled" | "canceled");
        let complete = !canceled && confirmed && !body.trim().is_empty();
        if after_blind_deadline && !(complete && run.blind_state == "published") {
            return Ok(());
        }
        let (status, reason_code) = if matches!(reason, "auth_required" | "rejected") {
            ("delivery_unknown", Some("response_unconfirmed"))
        } else if canceled {
            ("canceled", Some(reason))
        } else if complete {
            ("completed", None)
        } else if confirmed {
            ("failed", Some("empty_final_reply"))
        } else {
            match reason {
                "not_sent" => ("not_sent", Some(reason)),
                "wire_rejected" => ("rejected", Some(reason)),
                _ => ("failed", Some(reason)),
            }
        };
        if confirmed {
            advance_cursor(&tx, &d, &self.binding).await?;
        }
        if complete
            && !post::same_turn_mcp_post(
                &tx, &self.room_id, &self.binding.member_id, self.binding.conversation_id,
                &self.turn_key, body,
            ).await?
        {
            let room = authority::room(&tx, &self.room_id).await?;
            if let Some(speaker) = member(&room, &self.binding.member_id) {
                insert_post(
                    &tx,
                    MemberPost {
                        room: &room,
                        run: &run,
                        speaker,
                        kind: if room.mode == GroupChatMode::Group && (matches!(self.origin.as_str(), "lead" | "user_summary")
                            || self.origin == "member_mention" && d.pair_low.is_none()) {
                            "summary"
                        } else {
                            "chat"
                        },
                        body,
                        source: Some(self.binding.conversation_id),
                        turn: Some(&self.turn_key),
                        task: None,
                        reply: d.trigger_seq,
                        key: json!(["final", self.binding.conversation_id, self.turn_key])
                            .to_string(),
                        proactive_hash: None,
                        after_blind_deadline,
                    },
                )
                .await?;
            }
        }
        tx.execute_raw(sql(
            "UPDATE room_delivery_receipt SET
               status=CASE WHEN reason_code='blind_deadline' THEN status ELSE ? END,
               reason_code=CASE WHEN reason_code='blind_deadline' THEN reason_code ELSE ? END,
               updated_at=?,
               confirmed_at=COALESCE(confirmed_at, ?), expires_at=NULL
             WHERE receipt_id=? AND attempt_epoch=?",
            [status.into(), reason_code.into(), now().into(), confirmed.then(now).into(),
             self.id.as_str().into(), self.attempt.into()],
        )).await.map_err(db)?;
        if !after_blind_deadline && status != "delivery_unknown"
            && d.lease_ref.is_some() && d.lease_fence.is_some()
        {
            release_delivery_lease(&tx, &d).await?;
        }
        let dispatch_changed = if after_blind_deadline { false } else {
            crate::db::service::todo_service::dispatch::record_room_outcome_in(
                &tx, &d, status, reason_code, confirmed,
            ).await?
        };
        room_run::bump(&tx, &self.room_id).await?;
        room_run::settle_if_drained(&tx, &self.room_id, Some(&self.run_id)).await?;
        tx.commit().await.map_err(db)?;
        notify(&self.runtime.emitter, &self.room_id);
        if dispatch_changed {
            crate::db::service::todo_service::dispatch::emit_room_outcome(&self.runtime, &d).await;
        }
        Ok(())
    }

    async fn confirm_received(
        &self,
        from_unknown: Option<&receipts::Model>,
    ) -> Result<(), AppCommandError> {
        use crate::db::service::todo_service::dispatch;
        if !self.claim_ack() {
            return Ok(());
        }
        let tx = room_run::begin_write(&self.runtime.conn, &self.room_id).await?;
        let Some(d) = receipts::Entity::find_by_id(&self.id)
            .one(&tx)
            .await
            .map_err(db)?
        else {
            return Ok(());
        };
        if d.attempt_epoch != self.attempt
            || d.lease_ref != self.lease_ref
            || d.lease_fence != self.lease_fence
            || !(d.status == "sending"
                || (d.status == "delivery_unknown" && d.reason_code.as_deref() == Some("ack_timeout")))
            || from_unknown.is_some_and(|row| {
                d.status != "delivery_unknown" || d.reason_code != row.reason_code
            })
        {
            return Ok(());
        }
        let live = leases::Entity::find_by_id(self.lease_ref.unwrap_or_default())
            .one(&tx)
            .await
            .map_err(db)?
            .is_some_and(|l| l.released_at.is_none() && Some(l.fence) == self.lease_fence);
        if !live {
            return Ok(());
        }
        let confirmed_at = now();
        let changed = tx.execute_raw(sql(
            "UPDATE room_delivery_receipt SET status='running', reason_code=NULL, expires_at=NULL,
               confirmed_at=COALESCE(confirmed_at, ?), updated_at=?
             WHERE receipt_id=? AND attempt_epoch=? AND lease_fence IS ? AND status=?",
            [confirmed_at.as_str().into(), confirmed_at.as_str().into(), self.id.as_str().into(),
             self.attempt.into(), self.lease_fence.into(), d.status.as_str().into()],
        )).await.map_err(db)?.rows_affected() == 1;
        if !changed {
            return Ok(());
        }
        advance_cursor(&tx, &d, &self.binding).await?;
        let dispatch_changed =
            dispatch::record_room_outcome_in(&tx, &d, "running", None, true).await?;
        room_run::bump(&tx, &self.room_id).await?;
        tx.commit().await.map_err(db)?;
        crate::acp::delegation::listener::notify_tools_changed();
        notify(&self.runtime.emitter, &self.room_id);
        if dispatch_changed {
            dispatch::emit_room_outcome(&self.runtime, &d).await;
        }
        Ok(())
    }
}

async fn advance_cursor(
    tx: &DatabaseTransaction,
    d: &receipts::Model,
    binding: &members::Model,
) -> Result<(), AppCommandError> {
    if let (Some(base), Some(end)) = (d.context_from_seq, d.context_through_seq) {
        tx.execute_raw(sql(
            "UPDATE room_member_session SET last_seen_seq=? WHERE binding_id=? AND session_epoch=?
               AND retired_at IS NULL AND ownership='owned' AND last_seen_seq=?",
            [
                end.into(),
                binding.binding_id.as_str().into(),
                binding.session_epoch.into(),
                base.into(),
            ],
        ))
        .await
        .map_err(db)?;
    }
    Ok(())
}

#[async_trait::async_trait]
impl PromptReceiptSink for DeliveryHook {
    fn timeline_hook(&self) -> Option<&DeliveryHook> {
        Some(self)
    }

    async fn attempted(&self, _op_id: &str) -> Result<(), String> {
        // Timeline sends use handoff() at the ACP transport boundary.
        Err("The room delivery requires a fenced ACP handoff".into())
    }

    async fn not_sent(&self, _op_id: &str, _reason: &str) {
        self.finish("not_sent", None).await;
    }

    async fn received(&self, _op_id: &str, via: ReceiptVia) {
        if via == ReceiptVia::PromptRejected {
            self.finish("wire_rejected", None).await;
            return;
        }
        if !self.claim_ack() {
            return;
        }
        self.note_output_activity();
        if let Err(error) = self.confirm_received(None).await {
            tracing::warn!(target: "codeg_lib::group_chat::timeline::delivery", receipt_id = %self.id, %error, "Group chat delivery confirmation was not saved");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(seq: i64, body_md: String) -> messages::Model {
        messages::Model {
            message_id: format!("m-{seq}"),
            room_id: "room".into(),
            run_id: "run".into(),
            round_no: 1,
            seq: Some(seq),
            visibility: "public".into(),
            sender_kind: "member".into(),
            member_id: Some("member".into()),
            sender_snapshot_json: "{}".into(),
            agent_type: None,
            kind: "chat".into(),
            body_md,
            mentions_json: "[]".into(),
            source_conversation_id: None,
            source_turn_key: None,
            reply_to_seq: None,
            artifact_ref: None,
            task_id: None,
            idempotency_key: format!("key-{seq}"),
            request_hash: "hash".into(),
            created_at: now(),
            published_at: None,
        }
    }

    #[test]
    fn group_chat_context_is_consecutive_and_enforces_utf8_bounds() {
        let mut rows: Vec<_> = (1..=48)
            .map(|seq| row(seq, "盲评💬\n".repeat(400)))
            .collect();
        rows[0].source_conversation_id = Some(7);
        let (frame, delivered) = encode_context(&rows, 0, 2, 7, &HashSet::new());
        let rendered = frame
            .into_iter()
            .map(|b| match b {
                PromptInputBlock::Text { text } => text,
                _ => unreachable!(),
            })
            .collect::<String>();
        assert!(rendered.len() <= FRAME_LIMIT);
        assert!(delivered > 2 && delivered < 26);
        assert!(!rendered.contains("\"seq\":\"1\""));
        assert!(!rendered.contains("\"seq\":\"2\""));
        let entries: Vec<_> = rendered
            .lines()
            .filter(|line| line.starts_with("{\"seq\""))
            .collect();
        assert_eq!(entries.len(), (delivered - 2) as usize);
        assert!(entries.iter().all(|line| line.len() <= ENTRY_LIMIT));
        let (_, gap) = encode_context(&rows[2..], 0, 4, 7, &HashSet::new());
        assert_eq!(gap, 0);
        let short: Vec<_> = (1..=48).map(|seq| row(seq, "short".into())).collect();
        let (_, through) = encode_context(&short, 0, 45, 7, &HashSet::new());
        assert_eq!(through, 24);
        let (next, through) = encode_context(&short[24..], through, 48, 7, &HashSet::from([45]));
        let [PromptInputBlock::Text { text }] = next.as_slice() else {
            panic!("expected a history frame");
        };
        assert!(text.contains("\"seq\":\"44\""));
        assert!(!text.contains("\"seq\":\"45\""));
        assert_eq!(through, 48);
    }

    #[tokio::test]
    async fn group_chat_reservation_binds_the_lease_and_reconciles_only_after_release() {
        let (data, conn, room) = super::super::tests::fixture().await;
        let runtime = GroupChatRuntime {
            conn: conn.clone(),
            emitter: EventEmitter::Noop,
            manager: crate::acp::manager::ConnectionManager::new(),
            data_dir: data.path().to_owned(),
            web: false,
        };
        let mut request = super::super::tests::request(&room, "with-lease", false);
        request.mention_member_ids = vec!["a".into()];
        let outcome = reserve_send(&conn, &room, request, None, false, false).await.unwrap();
        let receipt = delivery_query(&room.id, &outcome.run_id).one(&conn).await.unwrap().unwrap();
        let speaker = member(&room, "a").unwrap();
        let binding = authority::open_member(&conn, data.path(), &room, speaker).await.unwrap();
        let conversation = conversation::Entity::find_by_id(binding.conversation_id)
            .one(&conn).await.unwrap().unwrap();
        let folder = folder::Entity::find_by_id(conversation.folder_id)
            .one(&conn).await.unwrap().unwrap();
        let ledger = Arc::new(DelegationLedger::new(conn.clone(), data.path().to_owned()));
        let mut occupied = ledger.reserve_foreground(
            folder.path.clone().into(), None, "other-turn".into(), Arc::new(AtomicU32::new(0)),
        ).await.unwrap();
        let mut conflict_rev = None;
        for _ in 0..2 {
            let error = reserve(&runtime, &receipt, &binding, &folder, &ledger)
                .await.err().unwrap();
            assert_eq!(error.code, AppErrorCode::WorkspaceLeaseConflict);
            let current = receipts::Entity::find_by_id(&receipt.receipt_id)
                .one(&conn).await.unwrap().unwrap();
            assert_eq!(current.status, "queued");
            assert_eq!(current.attempt_epoch, receipt.attempt_epoch);
            assert_eq!(current.reason_code.as_deref(), Some("workspace_lease_conflict"));
            assert!(current.lease_ref.is_none());
            let rev = state(&conn, &room.id).await.unwrap().state_rev;
            assert_eq!(*conflict_rev.get_or_insert(rev), rev);
        }
        occupied.finish().await;
        let (reserved, mut lease) = reserve(&runtime, &receipt, &binding, &folder, &ledger)
            .await.unwrap().unwrap();
        let anchor = leases::Entity::find_by_id(reserved.lease_ref.unwrap())
            .one(&conn).await.unwrap().unwrap();
        assert_eq!(reserved.lease_fence, Some(anchor.fence));
        assert!(anchor.released_at.is_none());
        let hook = test_hook(&runtime, &reserved, binding, folder.path.into(), outcome.generation.parse().unwrap());
        hook.handoff(None, |_| ()).await.unwrap();
        hook.fence("sending").await.unwrap().commit().await.unwrap();
        conn.execute_raw(sql(
            "UPDATE delegation_workspace_lease SET fence=fence+1 WHERE lease_id=?",
            [anchor.lease_id.into()],
        )).await.unwrap();
        assert!(hook.fence("sending").await.is_err());
        conn.execute_raw(sql(
            "UPDATE delegation_workspace_lease SET fence=? WHERE lease_id=?",
            [anchor.fence.into(), anchor.lease_id.into()],
        )).await.unwrap();
        conn.execute_unprepared(
            "CREATE TRIGGER reject_member_post BEFORE INSERT ON group_chat_message
             WHEN NEW.sender_kind='member' BEGIN SELECT RAISE(ABORT, 'write failed'); END;",
        ).await.unwrap();
        assert!(!hook.finish("end_turn", Some("Captured final body")).await);
        assert!(!hook.finish("end_turn", None).await);
        let still_pending = receipts::Entity::find_by_id(&reserved.receipt_id)
            .one(&conn).await.unwrap().unwrap();
        assert_eq!(still_pending.status, "sending");
        conn.execute_unprepared("DROP TRIGGER reject_member_post").await.unwrap();
        mark_unconfirmed(&runtime, &reserved).await.unwrap();
        assert!(hook.finish("rejected", None).await);
        let unknown = receipts::Entity::find_by_id(&reserved.receipt_id)
            .one(&conn).await.unwrap().unwrap();
        assert_eq!(unknown.reason_code.as_deref(), Some("response_unconfirmed"));
        reconcile_delivery(&runtime, &ledger, &unknown).await.unwrap();
        assert_eq!(remaining(&conn, &room.id, &outcome.run_id).await.unwrap(), 1);
        lease.finish().await;
        reconcile_delivery(&runtime, &ledger, &unknown).await.unwrap();
        assert_eq!(remaining(&conn, &room.id, &outcome.run_id).await.unwrap(), 0);
        let terminal = receipts::Entity::find_by_id(&reserved.receipt_id)
            .one(&conn).await.unwrap().unwrap();
        assert_eq!(terminal.status, "delivery_unknown");
        assert_eq!(terminal.reason_code.as_deref(), Some("execution_exited"));
        assert_eq!(load_run(&conn, &room.id, &outcome.run_id).await.unwrap().state, "completed");
    }

    fn test_hook(
        runtime: &GroupChatRuntime,
        reserved: &receipts::Model,
        binding: members::Model,
        working_dir: PathBuf,
        generation: i64,
    ) -> DeliveryHook {
        DeliveryHook {
            runtime: runtime.clone(),
            id: reserved.receipt_id.clone(),
            room_id: reserved.room_id.clone(),
            run_id: reserved.run_id.clone(),
            generation,
            binding,
            binding_rev: reserved.binding_rev,
            working_dir,
            agent_type: AgentType::Codex,
            attempt: reserved.attempt_epoch,
            lease_ref: reserved.lease_ref,
            lease_fence: reserved.lease_fence,
            origin: reserved.origin.clone(),
            preview_allowed: true,
            web_visible: false,
            turn_key: reserved.turn_key.clone().unwrap(),
            preview_clock: Mutex::new(None),
            posts_closed: DeliveryGates::new(false),
            last_activity_at: Mutex::new(None),
            pending_final: Mutex::new(None),
            lease: Mutex::new(None),
            activity: OnceLock::new(),
        }
    }

    async fn handed_off_member_mention() -> (
        tempfile::TempDir,
        Arc<DelegationLedger>,
        DeliveryHook,
        receipts::Model,
        ForegroundLease,
    ) {
        let (data, conn, room) = super::super::tests::fixture().await;
        let runtime = GroupChatRuntime {
            conn: conn.clone(),
            emitter: EventEmitter::Noop,
            manager: crate::acp::manager::ConnectionManager::new(),
            data_dir: data.path().to_owned(),
            web: false,
        };
        let mut request = super::super::tests::request(&room, "relay", false);
        request.mention_member_ids = vec!["a".into(), "b".into()];
        let outcome = reserve_send(&conn, &room, request, None, false, false)
            .await
            .unwrap();
        conn.execute_raw(sql(
            "UPDATE group_chat_room_state SET allow_member_mentions=1 WHERE room_id=?",
            [room.id.as_str().into()],
        ))
        .await
        .unwrap();
        conn.execute_raw(sql(
            "UPDATE room_delivery_receipt SET status='completed' WHERE run_id=? AND target_member_id='b'",
            [outcome.run_id.as_str().into()],
        )).await.unwrap();
        let receipt = receipts::Entity::find()
            .from_raw_sql(sql(
                "UPDATE room_delivery_receipt SET origin='member_mention', policy_rev=0,
                source_member_id='b', pair_low='a', pair_high='b', hop_depth=1
             WHERE run_id=? AND target_member_id='a' RETURNING *",
                [outcome.run_id.as_str().into()],
            ))
            .one(&conn)
            .await
            .unwrap()
            .unwrap();
        let binding =
            authority::open_member(&conn, data.path(), &room, member(&room, "a").unwrap())
                .await
                .unwrap();
        let session = conversation::Entity::find_by_id(binding.conversation_id)
            .one(&conn)
            .await
            .unwrap()
            .unwrap();
        let folder = folder::Entity::find_by_id(session.folder_id)
            .one(&conn)
            .await
            .unwrap()
            .unwrap();
        let ledger = Arc::new(DelegationLedger::new(conn, data.path().to_owned()));
        let (reserved, lease) = reserve(&runtime, &receipt, &binding, &folder, &ledger)
            .await
            .unwrap()
            .unwrap();
        let hook = test_hook(
            &runtime,
            &reserved,
            binding,
            folder.path.into(),
            outcome.generation.parse().unwrap(),
        );
        hook.handoff(None, |_| ()).await.unwrap();
        (data, ledger, hook, reserved, lease)
    }

    #[tokio::test]
    async fn group_chat_member_mention_commits_final_and_releases_the_lease_group_together() {
        for (reason, status, stopping) in [
            ("cancelled", "canceled", false),
            ("terminal_agent_failure", "failed", false),
            ("rejected", "delivery_unknown", true),
        ] {
            let (_data, _ledger, hook, reserved, lease) = handed_off_member_mention().await;
            let conn = &hook.runtime.conn;
            if stopping {
                conn.execute_raw(sql(
                    "UPDATE room_run SET state='stopping' WHERE room_id=? AND run_id=?",
                    [hook.room_id.as_str().into(), hook.run_id.as_str().into()],
                ))
                .await
                .unwrap();
            }
            hook.persist_final(reason, None).await.unwrap();
            let row = receipts::Entity::find_by_id(&reserved.receipt_id)
                .one(conn)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.status, status);
            assert_eq!(
                remaining(conn, &row.room_id, &row.run_id).await.unwrap(),
                u64::from(stopping)
            );
            let active_leases = leases::Entity::find()
                .filter(leases::Column::LeaseGroupId.eq(lease.group_id()))
                .filter(leases::Column::ReleasedAt.is_null())
                .all(conn)
                .await
                .unwrap();
            assert_eq!(active_leases.is_empty(), !stopping);
        }
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn group_chat_member_mention_recovery_releases_only_confirmed_terminal_receipts() {
        let (data, ledger, hook, receipt, lease) = handed_off_member_mention().await;
        let conn = &hook.runtime.conn;
        // The old driver's PID is now occupied by a different process.
        let mut orphan = json!(ExecutionIdentity::capture(std::process::id())
            .unwrap()
            .unwrap());
        let start = orphan["start_stamp"].as_u64().unwrap();
        orphan["start_stamp"] = json!(if start == 1 { 2 } else { 1 });
        conn.execute_raw(sql(
            "UPDATE delegation_workspace_lease SET process_identity_json=? WHERE lease_group_id=?",
            [orphan.to_string().into(), lease.group_id().into()],
        ))
        .await
        .unwrap();
        // Lose the owner without running the guard's graceful release.
        std::thread::spawn(move || drop(lease)).join().unwrap();
        drop(ledger);
        let recovered = DelegationLedger::new(conn.clone(), data.path().to_owned());
        for (status, reason, confirmed_at, released) in [
            ("delivery_unknown", "ack_timeout", None, false),
            (
                "delivery_unknown",
                "ack_timeout",
                Some("2026-12-11T00:00:00Z"),
                false,
            ),
            ("sending", "", None, false),
            ("running", "", Some("2026-12-11T00:00:00Z"), false),
            ("failed", "terminal_agent_failure", None, false),
            ("canceled", "cancelled", None, false),
            ("canceled", "cancelled", Some("2026-12-11T00:00:00Z"), true),
        ] {
            conn.execute_raw(sql(
                "UPDATE room_delivery_receipt SET status=?, reason_code=?, confirmed_at=? WHERE receipt_id=?",
                [status.into(), reason.into(), confirmed_at.into(), receipt.receipt_id.as_str().into()],
            )).await.unwrap();
            assert_eq!(
                remaining(conn, &receipt.room_id, &receipt.run_id)
                    .await
                    .unwrap(),
                1
            );
            recovered.recover_room_foreground_leases().await.unwrap();
            let lease = leases::Entity::find_by_id(receipt.lease_ref.unwrap())
                .one(conn)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                lease.released_at.is_some(),
                released,
                "{status}, {confirmed_at:?}"
            );
            assert_eq!(
                remaining(conn, &receipt.room_id, &receipt.run_id)
                    .await
                    .unwrap(),
                u64::from(!released)
            );
        }
        room_run::reconcile_drained_run(
            conn,
            &hook.runtime.emitter,
            &receipt.room_id,
            Some(&receipt.run_id),
        )
        .await
        .unwrap();
        assert_eq!(
            load_run(conn, &receipt.room_id, &receipt.run_id)
                .await
                .unwrap()
                .state,
            "completed"
        );
    }

    async fn write_native_echo(data_dir: &std::path::Path, hook: &DeliveryHook) {
        use crate::db::service::agent_setting_service::{
            self, AgentDefaultInput, AgentSettingsUpdate,
        };

        let conn = &hook.runtime.conn;
        let session_id = uuid::Uuid::new_v4().to_string();
        let codex_home = data_dir.join("codex-home");
        let sessions = codex_home.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        agent_setting_service::ensure_defaults(
            conn,
            &[AgentDefaultInput {
                agent_type: AgentType::Codex,
                registry_id: "codex".into(),
                default_sort_order: 0,
            }],
        )
        .await
        .unwrap();
        agent_setting_service::update(
            conn,
            AgentType::Codex,
            AgentSettingsUpdate {
                enabled: true,
                env_json: Some(json!({"CODEX_HOME": codex_home}).to_string()),
                binding: Default::default(),
            },
        )
        .await
        .unwrap();
        conn.execute_raw(sql(
            "UPDATE conversation SET external_id=? WHERE id=?",
            [
                session_id.as_str().into(),
                hook.binding.conversation_id.into(),
            ],
        ))
        .await
        .unwrap();
        let frame = render_operation_frame(&hook.id).unwrap();
        std::fs::write(
            sessions.join(format!("rollout-2026-12-11T00-00-00-{session_id}.jsonl")),
            json!({"type": "event_msg", "payload": {"type": "user_message", "message": frame}})
                .to_string(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn group_chat_member_mention_checks_the_native_echo_before_disconnect() {
        let (data, _ledger, hook, reserved, _lease) = handed_off_member_mention().await;
        let runtime = &hook.runtime;
        let conn = &runtime.conn;
        let mut channel = runtime
            .manager
            .insert_test_connection_live("relay", AgentType::Codex, None, runtime.emitter.clone())
            .await;
        write_native_echo(data.path(), &hook).await;
        mark_unconfirmed(runtime, &reserved).await.unwrap();
        let row = receipts::Entity::find_by_id(&reserved.receipt_id)
            .one(conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, "delivery_unknown");
        assert_eq!(row.reason_code.as_deref(), Some("ack_timeout"));
        assert!(transcript_confirmation(conn, &row).await.unwrap().is_some());
        let rev = state(conn, &row.room_id).await.unwrap().state_rev;

        let monitor = monitor(runtime, "relay", &row, &hook);
        tokio::pin!(monitor);
        let resumed = tokio::select! {
            _ = channel.recv() => panic!("unexpected ACP command or channel closure before final"),
            result = &mut monitor => panic!("monitor stopped before the final: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(40), async {
                loop {
                    let current = receipts::Entity::find_by_id(&row.receipt_id).one(conn).await.unwrap().unwrap();
                    if current.status == "running" {
                        break current;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }) => result.expect("native echo should restore the receipt to running"),
        };
        assert_eq!(resumed.attempt_epoch, row.attempt_epoch);
        assert_eq!(resumed.lease_fence, row.lease_fence);
        assert!(resumed.confirmed_at.is_some());
        assert!(resumed.reason_code.is_none());
        assert!(resumed.expires_at.is_none());
        assert!(state(conn, &row.room_id).await.unwrap().state_rev > rev);
        let lease = leases::Entity::find_by_id(row.lease_ref.unwrap())
            .one(conn)
            .await
            .unwrap()
            .unwrap();
        assert!(lease.released_at.is_none());
        assert!(runtime.manager.group_chat_connection_open("relay").await);

        hook.persist_final("terminal_agent_failure", None)
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), &mut monitor)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn response_unconfirmed_is_isolated_even_with_a_native_echo() {
        use crate::acp::connection::ConnectionCommand;

        let (data, _ledger, hook, reserved, _lease) = handed_off_member_mention().await;
        let runtime = &hook.runtime;
        let conn = &runtime.conn;
        write_native_echo(data.path(), &hook).await;
        assert!(hook.finish("rejected", None).await);
        let row = receipts::Entity::find_by_id(&reserved.receipt_id)
            .one(conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.reason_code.as_deref(), Some("response_unconfirmed"));
        assert!(transcript_confirmation(conn, &row).await.unwrap().is_some());

        hook.confirm_received(Some(&row)).await.unwrap();
        let after_echo = receipts::Entity::find_by_id(&row.receipt_id)
            .one(conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after_echo.status, "delivery_unknown");
        assert_eq!(after_echo.reason_code, row.reason_code);

        let mut channel = runtime
            .manager
            .insert_test_connection_live("relay", AgentType::Codex, None, runtime.emitter.clone())
            .await;
        let monitor = monitor(runtime, "relay", &row, &hook);
        tokio::pin!(monitor);
        let command = tokio::select! {
            command = channel.recv() => command,
            result = &mut monitor => panic!("monitor stopped before isolation: {result:?}"),
            _ = tokio::time::sleep(DELIVERY_UNKNOWN_GRACE + Duration::from_secs(10)) => {
                panic!("monitor did not isolate the finished turn");
            }
        };
        assert!(matches!(command, Some(ConnectionCommand::Disconnect)));
        drop(channel);
        tokio::time::timeout(Duration::from_secs(5), &mut monitor)
            .await
            .unwrap()
            .unwrap();
        let isolated = receipts::Entity::find_by_id(&row.receipt_id)
            .one(conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(isolated.status, "delivery_unknown");
        assert_eq!(
            isolated.reason_code.as_deref(),
            Some("execution_isolation_unconfirmed")
        );
    }

    #[tokio::test]
    async fn ack_and_teardown_allow_only_one_winner() {
        for (ack_first, expected_status) in [(true, "running"), (false, "delivery_unknown")] {
            let (_data, _ledger, hook, reserved, _lease) = handed_off_member_mention().await;
            let conn = &hook.runtime.conn;
            mark_unconfirmed(&hook.runtime, &reserved).await.unwrap();
            let row = receipts::Entity::find_by_id(&reserved.receipt_id)
                .one(conn)
                .await
                .unwrap()
                .unwrap();
            if !ack_first {
                assert!(hook.try_begin_ack_teardown());
                hook.confirm_received(Some(&row)).await.unwrap();
            }
            hook.received(&row.receipt_id, ReceiptVia::UserMessageEcho).await;
            assert_eq!(hook.try_begin_ack_teardown(), !ack_first);
            let current = receipts::Entity::find_by_id(&row.receipt_id)
                .one(conn)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(current.status, expected_status, "ACK first: {ack_first}");
        }
    }
}
