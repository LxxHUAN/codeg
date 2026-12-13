//! SQLite arbitration for group chat rounds and controls.

use std::{
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::Duration,
};

use sea_orm::{
    ActiveModelTrait, Condition, DatabaseTransaction, DbErr, PaginatorTrait, QueryOrder, Set,
};
use serde::{Deserialize, Serialize};

use super::*;
use crate::{
    acp::{
        delegation::workspace_lease::{LAUNCHING, PRE_HANDOFF},
        error::AcpError,
        execution_identity::ExecutionIdentity,
        manager::ConnectionManager,
    },
    db::entities::{delegation_task, group_chat_room_state as anchor, room_run as runs},
    db::service::todo_service::dispatch,
    models::group_chat::{GroupChatRunControlRequest, GroupChatRunState, GroupChatRunStatus},
    web::event_bridge::emit_event,
};

const OPEN: [&str; 3] = ["active", "collecting", "stopping"];
const LIVE_TASKS: [&str; 2] = ["reserved", "running"];
const OBSERVE_INTERVAL: Duration = Duration::from_millis(400);
const CANCEL_GRACE: Duration = Duration::from_secs(5);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(18);

pub struct GroupChatRuntime {
    pub conn: DatabaseConnection,
    pub emitter: EventEmitter,
    pub manager: ConnectionManager,
    pub data_dir: PathBuf,
    pub web: bool,
}

impl Clone for GroupChatRuntime {
    fn clone(&self) -> Self {
        Self {
            conn: self.conn.clone(),
            emitter: self.emitter.clone(),
            manager: self.manager.clone_ref(),
            data_dir: self.data_dir.clone(),
            web: self.web,
        }
    }
}

impl GroupChatRuntime {
    pub fn for_web(state: &impl RoomContext) -> Self {
        Self {
            web: true,
            ..state.room_runtime()
        }
    }
}

async fn control_room(
    runtime: &GroupChatRuntime,
    room_id: &str,
) -> Result<(PathBuf, GroupChatRoom), AppCommandError> {
    let room = super::timeline::authorized_room(runtime, room_id).await?;
    let root = runtime.data_dir.clone();
    let id = room_id.to_owned();
    let dir = run_blocking(move || existing_rooms_dir(&root, &id)).await?;
    Ok((dir, room))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Collect,
    Stop,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum OutboxEntry {
    Foreground {
        settled: Option<String>,
        #[serde(default)]
        steering_delivered: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        execution: Option<ExecutionIdentity>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_lease_group_id: Option<String>,
    },
    Request {
        request_id: String,
        action: Action,
        receipt: GroupChatRunStatus,
    },
}

type Outbox = Vec<OutboxEntry>;

fn decode(run: &runs::Model) -> Result<Outbox, AppCommandError> {
    serde_json::from_str(&run.control_outbox_json).map_err(|error| {
        let mut error = AppCommandError::db(DbError::Migration(error.to_string()));
        error.retryable = Some(false);
        error
    })
}

fn encode(entries: &Outbox) -> Result<String, AppCommandError> {
    serde_json::to_string(entries)
        .map_err(|error| AppCommandError::db(DbError::Migration(error.to_string())))
}

fn database(error: DbErr) -> AppCommandError {
    AppCommandError::db(error.into())
}

fn sql(query: &str, values: impl IntoIterator<Item = sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, query, values)
}

fn notify(emitter: &EventEmitter, room_id: &str) {
    super::timeline::notify(emitter, room_id);
    emit_event(
        emitter,
        "group-chat://run-changed",
        serde_json::json!({ "roomId": room_id }),
    );
}

pub async fn open_run<C: ConnectionTrait>(
    conn: &C,
    room_id: &str,
) -> Result<Option<runs::Model>, DbErr> {
    runs::Entity::find()
        .filter(runs::Column::RoomId.eq(room_id))
        .filter(runs::Column::State.is_in(OPEN))
        .one(conn)
        .await
}

pub(super) async fn latest<C: ConnectionTrait>(conn: &C, room_id: &str) -> Result<Option<runs::Model>, DbErr> {
    runs::Entity::find()
        .filter(runs::Column::RoomId.eq(room_id))
        .order_by_desc(runs::Column::Generation)
        .one(conn)
        .await
}

async fn load<C: ConnectionTrait>(
    conn: &C,
    room_id: &str,
    run_id: &str,
) -> Result<Option<runs::Model>, AppCommandError> {
    runs::Entity::find_by_id((room_id.to_owned(), run_id.to_owned()))
        .one(conn)
        .await
        .map_err(database)
}

async fn remaining<C: ConnectionTrait>(
    conn: &C,
    room_id: &str,
    run_id: &str,
) -> Result<u64, AppCommandError> {
    let tasks = delegation_task::Entity::find()
        .filter(delegation_task::Column::RoomId.eq(room_id))
        .filter(delegation_task::Column::RunId.eq(run_id))
        .filter(in_flight())
        .count(conn)
        .await
        .map_err(database)?;
    Ok(tasks + super::timeline::remaining(conn, room_id, run_id).await?)
}

pub(super) async fn timeline_status(conn: &impl ConnectionTrait, run: &runs::Model, rev: i64) -> Result<GroupChatRunStatus, AppCommandError> {
    status(run, rev, &decode(run)?, remaining(conn, &run.room_id, &run.run_id).await?)
}

fn in_flight() -> Condition {
    Condition::any()
        .add(delegation_task::Column::Status.is_in(LIVE_TASKS))
        .add(
            Condition::all()
                .add(delegation_task::Column::OwnerInstance.is_not_null())
                .add(delegation_task::Column::ReleasedAt.is_null()),
        )
}

async fn state_rev<C: ConnectionTrait>(conn: &C, room_id: &str) -> Result<i64, AppCommandError> {
    anchor::Entity::find_by_id(room_id.to_owned())
        .one(conn)
        .await
        .map_err(database)?
        .map(|row| row.state_rev)
        .ok_or_else(|| AppCommandError::db(DbError::Migration("Missing room state anchor".into())))
}

// Acquire SQLite's write slot before reading the protected state. Delegation
// terminal writes can race this transaction independently of the .room lock.
pub async fn begin_write(
    conn: &DatabaseConnection,
    room_id: &str,
) -> Result<DatabaseTransaction, AppCommandError> {
    let tx = conn.begin().await.map_err(database)?;
    tx.execute_raw(sql(
        "UPDATE group_chat_room_state SET state_rev = state_rev WHERE room_id = ?",
        [room_id.into()],
    ))
    .await
    .map_err(database)?;
    Ok(tx)
}

pub(super) async fn bump(tx: &DatabaseTransaction, room_id: &str) -> Result<i64, AppCommandError> {
    tx.execute_raw(sql(
        "UPDATE group_chat_room_state SET state_rev = state_rev + 1, updated_at = ?
         WHERE room_id = ?",
        [timestamp(Utc::now()).into(), room_id.into()],
    ))
    .await
    .map_err(database)?;
    state_rev(tx, room_id).await
}

fn state(run: &runs::Model) -> Result<GroupChatRunState, AppCommandError> {
    match run.state.as_str() {
        "active" => Ok(GroupChatRunState::Active),
        "collecting" => Ok(GroupChatRunState::Collecting),
        "stopping" => Ok(GroupChatRunState::Stopping),
        "completed" => Ok(GroupChatRunState::Completed),
        "stopped" => Ok(GroupChatRunState::Stopped),
        _ => Err(AppCommandError::db(DbError::Migration(
            "Unknown room run state".into(),
        ))),
    }
}

fn status(
    run: &runs::Model,
    rev: i64,
    outbox: &Outbox,
    unreleased: u64,
) -> Result<GroupChatRunStatus, AppCommandError> {
    let remaining_count = if OPEN.contains(&run.state.as_str()) {
        unreleased + u64::from(foreground_pending(outbox))
    } else {
        0
    };
    Ok(GroupChatRunStatus {
        run_id: run.run_id.clone(),
        generation: run.generation.to_string(),
        state_rev: rev.to_string(),
        state: state(run)?,
        remaining_count,
    })
}

pub(super) fn closing_error(run: &runs::Model) -> AppCommandError {
    let (code, message) = match run.state.as_str() {
        "collecting" => (
            AppErrorCode::RoomCollecting,
            "This group chat round is collecting results",
        ),
        "stopping" => (
            AppErrorCode::RoomStopping,
            "This group chat round is stopping",
        ),
        _ => (
            AppErrorCode::SessionBusy,
            "This group chat already has an open round",
        ),
    };
    AppCommandError::new(code, message)
}

async fn update(
    tx: &DatabaseTransaction,
    run: runs::Model,
    outbox: &Outbox,
) -> Result<runs::Model, AppCommandError> {
    let mut row: runs::ActiveModel = run.clone().into();
    row.state = Set(run.state);
    row.close_reason = Set(run.close_reason);
    row.finished_at = Set(run.finished_at);
    row.control_outbox_json = Set(encode(outbox)?);
    row.update(tx).await.map_err(database)
}

fn foreground_pending(outbox: &Outbox) -> bool {
    outbox
        .iter()
        .any(|entry| matches!(entry, OutboxEntry::Foreground { settled: None, .. }))
}

fn complete(run: &mut runs::Model, state: &str, reason: &str) {
    run.state = state.into();
    run.close_reason = Some(reason.into());
    run.finished_at = Some(timestamp(Utc::now()));
}

fn complete_if_drained(run: &mut runs::Model, outbox: &Outbox, unreleased: u64) -> bool {
    if unreleased != 0 || foreground_pending(outbox) {
        return false;
    }
    match run.state.as_str() {
        "stopping" => {
            let reason = run
                .close_reason
                .clone()
                .unwrap_or_else(|| "room_stopped".into());
            complete(run, "stopped", &reason);
            true
        }
        "active" | "collecting" => {
            let reason = outbox.iter().find_map(|entry| match entry {
                OutboxEntry::Foreground {
                    settled: Some(reason),
                    ..
                } => Some(reason),
                _ => None,
            });
            if let Some(reason) = reason {
                complete(run, "completed", reason);
                true
            } else {
                false
            }
        }
        _ => false,
    }
}

/// The transaction must hold SQLite's write slot, either from a task release
/// or from begin_write. Repeated calls leave the terminal revision intact.
pub async fn settle_if_drained(
    tx: &DatabaseTransaction,
    room_id: &str,
    run_id: Option<&str>,
) -> Result<bool, AppCommandError> {
    let Some(mut run) = open_run(tx, room_id)
        .await
        .map_err(database)?
        .filter(|run| run_id.is_none_or(|id| id == run.run_id))
    else {
        return Ok(false);
    };
    let outbox = decode(&run)?;
    let count = remaining(tx, room_id, &run.run_id).await?;
    if count == 0 && !foreground_pending(&outbox) && super::timeline::settle_direct(tx, &run).await? {
        complete(&mut run, "completed", "deliveries_settled");
    } else if !complete_if_drained(&mut run, &outbox, count) {
        return Ok(false);
    }
    update(tx, run, &outbox).await?;
    bump(tx, room_id).await?;
    Ok(true)
}

pub(super) async fn reconcile_drained_run(
    conn: &DatabaseConnection,
    emitter: &EventEmitter,
    room_id: &str,
    run_id: Option<&str>,
) -> Result<(), AppCommandError> {
    let tx = begin_write(conn, room_id).await?;
    let changed = settle_if_drained(&tx, room_id, run_id).await?;
    tx.commit().await.map_err(database)?;
    if changed {
        notify(emitter, room_id);
    }
    Ok(())
}

fn check_id(value: &str) -> Result<(), AppCommandError> {
    if value.is_empty()
        || value.len() > 256
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return Err(AppCommandError::invalid_input(
            "Invalid group chat identifier",
        ));
    }
    Ok(())
}

fn check_room_id(id: &str) -> Result<(), AppCommandError> {
    check_id(id)?;
    single_component(id).map(drop).map_err(command_error)
}

pub fn parse_control_request(
    request: Option<serde_json::Value>,
) -> Result<GroupChatRunControlRequest, AppCommandError> {
    request
        .and_then(|request| serde_json::from_value(request).ok())
        .ok_or_else(|| {
            AppCommandError::invalid_input(
                "Expected a group chat run control request with a decimal generation string",
            )
        })
}

pub async fn group_chat_get_room_run_core(
    runtime: impl Into<GroupChatRuntime>,
    room_id: String,
) -> Result<Option<GroupChatRunStatus>, AppCommandError> {
    check_room_id(&room_id)?;
    let runtime = runtime.into();
    let (dir, _) = control_room(&runtime, &room_id).await?;
    super::timeline::active(&runtime.conn, &room_id).await?;
    let open = open_run(&runtime.conn, &room_id).await.map_err(database)?;
    if let Some(run) = open {
        recover_run_foreground(
            &RoomRunSource {
                conn: runtime.conn.clone(),
                data_dir: runtime.data_dir.clone(),
                room_id: room_id.clone(),
            },
            &dir,
            &runtime.emitter,
            &run,
        )
        .await?;
        // A different runtime may have exited since our last startup even
        // after its foreground had finished. Probe only this room's tasks.
        if let Some(broker) = runtime.manager.delegation_broker() {
            broker.reconcile_room_tasks(&room_id, &run.run_id).await?;
        }
    }
    let (_, room) = control_room(&runtime, &room_id).await?;
    let tx = begin_write(&runtime.conn, &room_id).await?;
    if super::timeline::active(&tx, &room_id).await?.binding_rev != room.binding_rev {
        return Err(DbError::GroupChatSessionChanged.into());
    }
    let changed = settle_if_drained(&tx, &room_id, None).await?;
    let Some(run) = latest(&tx, &room_id).await.map_err(database)? else {
        return Ok(None);
    };
    let rev = state_rev(&tx, &room_id).await?;
    let count = remaining(&tx, &room_id, &run.run_id).await?;
    let response = status(&run, rev, &decode(&run)?, count)?;
    tx.commit().await.map_err(database)?;
    if changed {
        notify(&runtime.emitter, &room_id);
    }
    Ok(Some(response))
}

pub async fn group_chat_collect_core(
    runtime: impl Into<GroupChatRuntime>,
    request: GroupChatRunControlRequest,
) -> Result<GroupChatRunStatus, AppCommandError> {
    change(runtime.into(), request, Action::Collect).await
}

pub async fn group_chat_stop_round_core(
    runtime: impl Into<GroupChatRuntime>,
    request: GroupChatRunControlRequest,
) -> Result<GroupChatRunStatus, AppCommandError> {
    let runtime = runtime.into();
    // Once the write commits the drain must start even if the requester
    // closes its window before receiving the response.
    tokio::spawn(async move {
        let room_id = request.room_id.clone();
        let receipt = change(runtime.clone(), request, Action::Stop).await?;
        if receipt.state == GroupChatRunState::Stopping {
            launch_stop(runtime, room_id, receipt.run_id.clone());
        }
        Ok(receipt)
    })
    .await
    .map_err(|error| AppCommandError::task_execution_failed(error.to_string()))?
}

pub async fn group_chat_delete_room_core(
    runtime: impl Into<GroupChatRuntime>,
    id: String,
) -> Result<(), AppCommandError> {
    check_room_id(&id)?;
    deletion::delete_room(runtime.into(), id).await
}

async fn change(
    runtime: GroupChatRuntime,
    request: GroupChatRunControlRequest,
    action: Action,
) -> Result<GroupChatRunStatus, AppCommandError> {
    let GroupChatRunControlRequest {
        room_id,
        run_id,
        generation,
        request_id,
    } = request;
    for id in [&run_id, &request_id] {
        check_id(id)?;
    }
    check_room_id(&room_id)?;
    let version = generation
        .parse::<i64>()
        .ok()
        .filter(|value| *value > 0 && value.to_string() == generation)
        .ok_or_else(|| {
            AppCommandError::invalid_input("generation must be a positive decimal string")
        })?;

    let (_, room) = control_room(&runtime, &room_id).await?;
    let gate = super::timeline::mention::lock_handoff(&runtime.data_dir, &room_id).await?;
    let tx = begin_write(&runtime.conn, &room_id).await?;
    if super::timeline::active(&tx, &room_id).await?.binding_rev != room.binding_rev {
        return Err(DbError::GroupChatSessionChanged.into());
    }
    // Request IDs are scoped to the room, including earlier generations.
    if let Some(prior) = runs::Entity::find()
        .from_raw_sql(sql(
            "SELECT run.* FROM room_run AS run, json_each(run.control_outbox_json) AS entry
         WHERE run.room_id = ? AND json_extract(entry.value, '$.kind') = 'request'
           AND json_extract(entry.value, '$.request_id') = ? LIMIT 1",
            [room_id.as_str().into(), request_id.as_str().into()],
        ))
        .one(&tx)
        .await
        .map_err(database)?
    {
        let entry = decode(&prior)?.into_iter().find_map(|entry| match entry {
            OutboxEntry::Request {
                request_id: id,
                action,
                receipt,
            } if id == request_id => Some((action, receipt)),
            _ => None,
        });
        let Some((prior_action, receipt)) = entry else {
            return Err(AppCommandError::db(DbError::Migration(
                "Missing control outbox receipt".into(),
            )));
        };
        if prior_action != action || prior.run_id != run_id || prior.generation != version {
            return Err(AppCommandError::new(
                AppErrorCode::IdempotencyConflict,
                "This request ID already names another room control",
            ));
        }
        tx.commit().await.map_err(database)?;
        return Ok(receipt);
    }
    let mut run = load(&tx, &room_id, &run_id)
        .await?
        .filter(|run| run.generation == version)
        .ok_or_else(|| AppCommandError::not_found("Group chat round not found"))?;
    let mut outbox = decode(&run)?;
    let mut count = remaining(&tx, &room_id, &run_id).await?;
    let previous_state = run.state.clone();
    let mut canceled = Vec::new();
    match (action, run.state.as_str()) {
        (Action::Collect, "stopping") => return Err(closing_error(&run)),
        (Action::Collect, "active") => {
            run.state = "collecting".into();
            super::timeline::revoke_mentions(&tx, &room_id, Some(&run_id), "room_collecting").await?;
            canceled = super::timeline::cancel_queued(&tx, &room_id, &run_id, "room_collecting").await?;
            count = remaining(&tx, &room_id, &run_id).await?;
        }
        (Action::Stop, "active" | "collecting" | "stopping") => {
            run.state = "stopping".into();
            super::timeline::revoke_mentions(&tx, &room_id, Some(&run_id), "room_stopped").await?;
            canceled = super::timeline::cancel(&tx, &room_id, &run_id).await?;
            count = remaining(&tx, &room_id, &run_id).await?;
            complete_if_drained(&mut run, &outbox, count);
        }
        _ => {}
    }
    let changed = previous_state != run.state;
    let rev = if changed {
        bump(&tx, &room_id).await?
    } else {
        state_rev(&tx, &room_id).await?
    };
    let receipt = status(&run, rev, &outbox, count)?;
    outbox.push(OutboxEntry::Request {
        request_id,
        action,
        receipt: receipt.clone(),
    });
    update(&tx, run, &outbox).await?;
    tx.commit().await.map_err(database)?;
    drop(gate);
    for delivery in canceled {
        dispatch::emit_room_outcome(&runtime, &delivery).await;
    }
    if changed {
        crate::acp::delegation::listener::notify_tools_changed();
        notify(&runtime.emitter, &room_id);
    }
    Ok(receipt)
}

#[derive(Clone)]
pub struct RoomRunSource {
    pub conn: DatabaseConnection,
    pub data_dir: PathBuf,
    pub room_id: String,
}

pub struct RoomRunHandle {
    source: RoomRunSource,
    pub room_id: String,
    pub run_id: String,
    pub generation: i64,
    emitter: EventEmitter,
    // Own the lease until the actual prompt reply or runtime teardown. A
    // different process never declares that our turn has stopped based on time.
    lease: Mutex<Option<File>>,
    lease_path: PathBuf,
    child_pid: Option<Arc<AtomicU32>>,
    ended: OnceLock<String>,
    handed_off: AtomicBool,
}

fn lease_path(dir: &Path, room_id: &str, run_id: &str) -> PathBuf {
    dir.join(format!(
        ".round-{}-{}.lock",
        room_key(room_id),
        room_key(run_id)
    ))
}

fn try_lease(path: &Path) -> Result<Option<File>, DbError> {
    let file = open_lock_file(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

impl RoomRunSource {
    pub async fn begin(
        &self,
        emitter: EventEmitter,
        execution: Option<ExecutionIdentity>,
        child_pid: Option<Arc<AtomicU32>>,
        workspace_lease_group_id: Option<&str>,
    ) -> Result<Arc<RoomRunHandle>, AppCommandError> {
        let data_dir = self.data_dir.clone();
        let room_id = self.room_id.clone();
        let dir = run_blocking(move || existing_rooms_dir(&data_dir, &room_id)).await?;
        // Reconciliation and creating the legacy execution marker can touch
        // the filesystem. Keep both outside SQLite's short writer.
        recover_foreground(self, &dir, &emitter).await?;
        authority::ensure(&self.conn, &self.data_dir).await?;
        let run_id = Uuid::new_v4().to_string();
        let lease_path = lease_path(&dir, &self.room_id, &run_id);
        let path = lease_path.clone();
        let lease = run_blocking(move || try_lease(&path))
            .await?
            .ok_or_else(|| {
                AppCommandError::task_execution_failed("Could not own group chat round")
            })?;
        let tx = begin_write(&self.conn, &self.room_id).await?;
        let room = authority::active_room(&tx, &self.room_id).await?;
        settle_if_drained(&tx, &self.room_id, None).await?;
        if let Some(run) = open_run(&tx, &self.room_id).await.map_err(database)? {
            drop(tx);
            drop(lease);
            let _ = fs::remove_file(&lease_path);
            return Err(closing_error(&run));
        }
        let generation = latest(&tx, &self.room_id)
            .await
            .map_err(database)?
            .map_or(0, |run| run.generation)
            .checked_add(1)
            .ok_or_else(|| AppCommandError::task_execution_failed("Room generation exhausted"))?;
        let outbox = vec![OutboxEntry::Foreground {
            settled: None,
            steering_delivered: false,
            execution,
            workspace_lease_group_id: workspace_lease_group_id.map(str::to_owned),
        }];
        runs::ActiveModel {
            room_id: Set(self.room_id.clone()),
            run_id: Set(run_id.clone()),
            generation: Set(generation),
            cycle_root_id: Set(run_id.clone()),
            round_no: Set(1),
            state: Set("active".into()),
            max_rounds: Set(i64::from(room.max_rounds)),
            control_outbox_json: Set(encode(&outbox)?),
            created_at: Set(timestamp(Utc::now())),
            ..Default::default()
        }
        .insert(&tx)
        .await
        .map_err(database)?;
        bump(&tx, &self.room_id).await?;
        tx.commit().await.map_err(database)?;
        notify(&emitter, &self.room_id);
        Ok(Arc::new(RoomRunHandle {
            source: self.clone(),
            room_id: self.room_id.clone(),
            run_id,
            generation,
            emitter,
            lease: Mutex::new(Some(lease)),
            lease_path,
            child_pid,
            ended: OnceLock::new(),
            handed_off: AtomicBool::new(false),
        }))
    }
}

impl RoomRunHandle {
    pub async fn lock_handoff(&self) -> Result<DatabaseTransaction, AppCommandError> {
        let tx = begin_write(&self.source.conn, &self.room_id).await?;
        super::timeline::active(&tx, &self.room_id).await?;
        let run = load(&tx, &self.room_id, &self.run_id)
            .await?
            .ok_or_else(|| AppCommandError::not_found("Group chat round not found"))?;
        if !matches!(run.state.as_str(), "active" | "collecting") {
            return Err(closing_error(&run));
        }
        Ok(tx)
    }

    pub fn handed_off(&self) {
        self.handed_off.store(true, Ordering::Release);
    }

    fn pending(&self) -> bool {
        self.lease.lock().expect("room run lease mutex").is_some()
    }

    pub fn needs_release(&self) -> bool {
        self.ended.get().is_none() && self.pending()
    }

    fn child_reaped(&self) -> bool {
        self.child_pid
            .as_ref()
            .is_none_or(|pid| pid.load(Ordering::Acquire) == 0)
    }

    pub async fn finish(&self, reason: &str) {
        if !self.pending() {
            return;
        }
        let reason = self.ended.get_or_init(|| reason.to_owned());
        match settle_foreground(&self.source, &self.run_id, reason, &self.emitter).await {
            Ok(()) => {
                let lease = self.lease.lock().expect("room run lease mutex").take();
                if lease.is_some() {
                    drop(lease);
                    let _ = fs::remove_file(&self.lease_path);
                }
            }
            Err(error) => {
                tracing::warn!(target: "codeg_lib::group_chat::room_run", run_id = %self.run_id, %error, "Could not settle room foreground")
            }
        }
    }

    pub fn watch(self: &Arc<Self>, manager: ConnectionManager, connection_id: String) {
        let handle = Arc::clone(self);
        tokio::spawn(async move {
            let mut cancel_started = None;
            let mut cancel_sent = false;
            let mut steering: Option<tokio::task::JoinHandle<()>> = None;
            loop {
                tokio::time::sleep(OBSERVE_INTERVAL).await;
                if !handle.pending() {
                    break;
                }
                if let Some(reason) = handle.ended.get() {
                    handle.finish(reason).await;
                    continue;
                }
                if !manager.group_chat_connection_open(&connection_id).await {
                    if matches!(
                        manager
                            .disconnect_group_chat_foreground(&connection_id, &handle)
                            .await,
                        Ok(true)
                    ) && handle.child_reaped()
                    {
                        handle.finish("disconnected").await;
                    }
                    continue;
                }
                let Ok(Some(run)) =
                    load(&handle.source.conn, &handle.room_id, &handle.run_id).await
                else {
                    continue;
                };
                match run.state.as_str() {
                    "collecting" if handle.handed_off.load(Ordering::Acquire) => {
                        if steering.as_ref().is_none_or(|task| task.is_finished())
                            && decode(&run).is_ok_and(|outbox| {
                                outbox.iter().any(|entry| {
                                    matches!(
                                        entry,
                                        OutboxEntry::Foreground {
                                            settled: None,
                                            steering_delivered: false,
                                            ..
                                        }
                                    )
                                })
                            })
                        {
                            let manager = manager.clone_ref();
                            let connection_id = connection_id.clone();
                            let handle = handle.clone();
                            steering = Some(tokio::spawn(async move {
                                match manager
                                    .collect_group_chat_foreground(&connection_id, &handle.run_id, None)
                                    .await
                                {
                                    Ok(true) => handle.record_steering_delivery().await,
                                    Ok(false) | Err(AcpError::NoActiveTurn) => {}
                                    Err(error) => {
                                        tracing::debug!(target: "codeg_lib::group_chat::room_run", run_id = %handle.run_id, %error, "Room convergence steering unavailable");
                                    }
                                }
                            }));
                        }
                    }
                    "stopping" => {
                        let started = cancel_started.get_or_insert_with(tokio::time::Instant::now);
                        if started.elapsed() >= CANCEL_GRACE {
                            // The agent has not acknowledged session/cancel. Break
                            // the connection and wait for its actual teardown.
                            if matches!(
                                manager
                                    .disconnect_group_chat_foreground(&connection_id, &handle)
                                    .await,
                                Ok(true)
                            ) && handle.child_reaped()
                            {
                                handle.finish("disconnected").await;
                            }
                        } else if !cancel_sent {
                            cancel_sent = manager
                                .cancel_group_chat_foreground(&connection_id, &handle.run_id)
                                .await;
                        }
                    }
                    "completed" | "stopped" => break,
                    _ => {}
                }
            }
        });
    }

    async fn record_steering_delivery(&self) {
        loop {
            match mark_steering_delivered(&self.source, &self.run_id).await {
                Ok(()) => return,
                Err(error) => {
                    tracing::warn!(target: "codeg_lib::group_chat::room_run", run_id = %self.run_id, %error, "Could not record delivered room steering")
                }
            }
            if !self.pending() {
                return;
            }
            // Keep the successful delivery in this task while retrying the write.
            tokio::time::sleep(OBSERVE_INTERVAL).await;
        }
    }
}

impl Drop for RoomRunHandle {
    fn drop(&mut self) {
        let Ok(lease) = self.lease.get_mut() else {
            return;
        };
        let Some(lease) = lease.take() else { return };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let source = self.source.clone();
        let run_id = self.run_id.clone();
        let emitter = self.emitter.clone();
        let path = self.lease_path.clone();
        runtime.spawn(async move {
            if let Err(error) = settle_foreground(&source, &run_id, "disconnected", &emitter).await
            {
                tracing::warn!(target: "codeg_lib::group_chat::room_run", %run_id, %error, "Could not settle a released room foreground");
            }
            drop(lease);
            let _ = fs::remove_file(path);
        });
    }
}

async fn mark_steering_delivered(
    source: &RoomRunSource,
    run_id: &str,
) -> Result<(), AppCommandError> {
    let tx = begin_write(&source.conn, &source.room_id).await?;
    let Some(run) = load(&tx, &source.room_id, run_id).await? else {
        return Ok(());
    };
    let mut outbox = decode(&run)?;
    let Some(delivered) = outbox.iter_mut().find_map(|entry| match entry {
        OutboxEntry::Foreground {
            steering_delivered, ..
        } if !*steering_delivered => Some(steering_delivered),
        _ => None,
    }) else {
        return Ok(());
    };
    *delivered = true;
    update(&tx, run, &outbox).await?;
    tx.commit().await.map_err(database)?;
    Ok(())
}

async fn settle_foreground(
    source: &RoomRunSource,
    run_id: &str,
    reason: &str,
    emitter: &EventEmitter,
) -> Result<(), AppCommandError> {
    let tx = begin_write(&source.conn, &source.room_id).await?;
    let Some(mut run) = load(&tx, &source.room_id, run_id).await? else {
        return Ok(());
    };
    let mut outbox = decode(&run)?;
    let Some(settled) = outbox.iter_mut().find_map(|entry| match entry {
        OutboxEntry::Foreground { settled, .. } if settled.is_none() => Some(settled),
        _ => None,
    }) else {
        return Ok(());
    };
    *settled = Some(reason.to_owned());
    let count = remaining(&tx, &source.room_id, run_id).await?;
    complete_if_drained(&mut run, &outbox, count);
    update(&tx, run, &outbox).await?;
    bump(&tx, &source.room_id).await?;
    tx.commit().await.map_err(database)?;
    notify(emitter, &source.room_id);
    Ok(())
}

pub async fn delegation_changed(
    conn: &DatabaseConnection,
    emitter: &EventEmitter,
    room_id: &str,
    run_id: &str,
) -> Result<(), AppCommandError> {
    let tx = begin_write(conn, room_id).await?;
    let Some(run) = load(&tx, room_id, run_id).await? else {
        return Ok(());
    };
    if OPEN.contains(&run.state.as_str()) && !settle_if_drained(&tx, room_id, Some(run_id)).await? {
        bump(&tx, room_id).await?;
    }
    tx.commit().await.map_err(database)?;
    notify(emitter, room_id);
    Ok(())
}

async fn recover_foreground(
    source: &RoomRunSource,
    dir: &Path,
    emitter: &EventEmitter,
) -> Result<(), AppCommandError> {
    let Some(run) = open_run(&source.conn, &source.room_id)
        .await
        .map_err(database)?
    else {
        return Ok(());
    };
    recover_run_foreground(source, dir, emitter, &run).await
}

async fn recover_run_foreground(
    source: &RoomRunSource,
    dir: &Path,
    emitter: &EventEmitter,
    run: &runs::Model,
) -> Result<(), AppCommandError> {
    if run.finished_at.is_some() || !foreground_pending(&decode(run)?) {
        return Ok(());
    }
    let path = lease_path(dir, &source.room_id, &run.run_id);
    let probe = path.clone();
    let Some(lease) = run_blocking(move || try_lease(&probe)).await? else {
        return Ok(());
    };
    // The prior owner may have finished and reused the driver before we
    // acquired the lease. Only the state read under this lease is actionable.
    if let Some(latest) = load(&source.conn, &source.room_id, &run.run_id)
        .await?
        .filter(|latest| latest.finished_at.is_none())
    {
        let pending = decode(&latest)?.into_iter().find_map(|entry| match entry {
            OutboxEntry::Foreground {
                settled: None,
                execution,
                workspace_lease_group_id,
                ..
            } => Some((execution, workspace_lease_group_id)),
            _ => None,
        });
        if let Some((execution, group)) = pending {
            if !foreground_execution_released(&source.conn, execution, group.as_deref()).await? {
                return Ok(());
            }
            settle_foreground(source, &latest.run_id, "runtime_restarted", emitter).await?;
        }
    }
    drop(lease);
    let _ = fs::remove_file(path);
    Ok(())
}

async fn foreground_execution_released(
    conn: &DatabaseConnection,
    execution: Option<ExecutionIdentity>,
    workspace_lease_group_id: Option<&str>,
) -> Result<bool, AppCommandError> {
    if let Some(group) = workspace_lease_group_id {
        // The room can register before it has a PID. Follow its exact lease
        // group to the identity later persisted by the ACP command.
        let row = conn.query_one_raw(sql(
            "SELECT process_identity_json FROM delegation_workspace_lease
             WHERE holder_kind = 'foreground' AND released_at IS NULL
               AND lease_group_id = ? LIMIT 1",
            [group.into()],
        )).await.map_err(database)?;
        let Some(row) = row else {
            return Ok(true);
        };
        let identity: Option<String> = row.try_get("", "process_identity_json").map_err(database)?;
        return match identity.as_deref() {
            None | Some(PRE_HANDOFF) => Ok(true),
            Some(LAUNCHING) => Ok(false),
            Some(identity) => serde_json::from_str::<ExecutionIdentity>(identity)
                .map_err(|error| AppCommandError::io_error(error.to_string()))?
                .reconcile_release()
                .await,
        };
    }
    let Some(execution) = execution else {
        return Ok(true);
    };
    // Older outboxes have only the process identity. Never reap an identity
    // that is still covered by a foreground lease.
    let leased = conn.query_one_raw(sql(
        "SELECT 1 FROM delegation_workspace_lease
         WHERE holder_kind = 'foreground' AND released_at IS NULL
           AND process_identity_json = ? LIMIT 1",
        [serde_json::json!(execution).to_string().into()],
    )).await.map_err(database)?.is_some();
    if leased {
        execution.reconcile_release().await
    } else {
        execution.reap_unleased_orphan().await
    }
}

fn launch_stop(runtime: GroupChatRuntime, room_id: String, run_id: String) {
    tokio::spawn(async move {
        let path = runtime.data_dir.clone();
        let room = room_id.clone();
        let run = run_id.clone();
        let guard = run_blocking(move || {
            let dir = existing_rooms_dir(&path, &room)?;
            let path = dir.join(format!(".stop-{}-{}.lock", room_key(&room), room_key(&run)));
            try_lease(&path).map(|lease| lease.map(|lease| (path, lease)))
        })
        .await;
        let (path, lease) = match guard {
            Ok(Some(guard)) => guard,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(target: "codeg_lib::group_chat::room_run", %room_id, %run_id, %error, "Could not open room stop worker lease");
                return;
            }
        };
        let mut backoff = OBSERVE_INTERVAL;
        loop {
            if matches!(
                load(&runtime.conn, &room_id, &run_id).await,
                Ok(None)
                    | Ok(Some(runs::Model {
                        finished_at: Some(_),
                        ..
                    }))
            ) {
                break;
            }
            match drain(&runtime, &room_id, Some(&run_id), "room_stopped").await {
                Ok(()) => break,
                Err(error) => {
                    tracing::warn!(target: "codeg_lib::group_chat::room_run", %room_id, %run_id, %error, "Group chat round still needs stop reconciliation");
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(Duration::from_secs(5));
                }
            }
        }
        drop(lease);
        let _ = fs::remove_file(path);
    });
}

pub(super) async fn drain_deleted_room(
    runtime: &GroupChatRuntime,
    room_id: &str,
) -> Result<(), AppCommandError> {
    let tx = begin_write(&runtime.conn, room_id).await?;
    let mut changed = false;
    let mut canceled = Vec::new();
    if let Some(mut run) = open_run(&tx, room_id).await.map_err(database)? {
        canceled = super::timeline::cancel(&tx, room_id, &run.run_id).await?;
        if run.state != "stopping" || run.close_reason.as_deref() != Some("room_deleted") {
            let outbox = decode(&run)?;
            run.state = "stopping".into();
            run.close_reason = Some("room_deleted".into());
            update(&tx, run, &outbox).await?;
            bump(&tx, room_id).await?;
            changed = true;
        }
    }
    tx.commit().await.map_err(database)?;
    for delivery in canceled {
        dispatch::emit_room_outcome(runtime, &delivery).await;
    }
    if changed {
        notify(&runtime.emitter, room_id);
    }
    drain(runtime, room_id, None, "room_deleted").await
}

async fn drain(
    runtime: &GroupChatRuntime,
    room_id: &str,
    run_id: Option<&str>,
    reason: &str,
) -> Result<(), AppCommandError> {
    let source = RoomRunSource {
        conn: runtime.conn.clone(),
        data_dir: runtime.data_dir.clone(),
        room_id: room_id.into(),
    };
    // Neither branch needs the caller's .room lock. The owning runtime
    // observes the persistent stopping state and cancels its own foreground.
    let cancel_tasks = async {
        if let Some(broker) = runtime.manager.delegation_broker() {
            broker.cancel_room_tasks(room_id, run_id, reason).await?;
        }
        Ok::<_, AppCommandError>(())
    };
    let wait_foreground = async {
        loop {
            let Some(run) = open_run(&runtime.conn, room_id)
                .await
                .map_err(database)?
                .filter(|run| run_id.is_none_or(|id| id == run.run_id))
            else {
                return Ok(());
            };
            if super::timeline::remaining(&runtime.conn, room_id, &run.run_id).await? != 0 {
                super::timeline::resume(runtime.clone()).await;
                tokio::time::sleep(OBSERVE_INTERVAL).await;
                continue;
            }
            if !foreground_pending(&decode(&run)?) {
                return Ok(());
            }
            let root = runtime.data_dir.clone();
            let id = room_id.to_owned();
            let dir = run_blocking(move || existing_rooms_dir(&root, &id)).await?;
            recover_foreground(&source, &dir, &runtime.emitter).await?;
            tokio::time::sleep(OBSERVE_INTERVAL).await;
        }
    };
    tokio::time::timeout(DRAIN_TIMEOUT, async {
        tokio::try_join!(cancel_tasks, wait_foreground)
    })
    .await
    .map_err(|_| {
        AppCommandError::new(
            AppErrorCode::RoomStopping,
            "Waiting for group chat work to stop",
        )
    })??;

    let tx = begin_write(&runtime.conn, room_id).await?;
    if run_id.is_none() {
        let count = delegation_task::Entity::find()
            .filter(delegation_task::Column::RoomId.eq(room_id))
            .filter(in_flight())
            .count(&tx)
            .await
            .map_err(database)?;
        if count > 0 {
            return Err(AppCommandError::new(
                AppErrorCode::RoomStopping,
                "Waiting for room delegations to stop",
            ));
        }
    }
    let settled = settle_if_drained(&tx, room_id, run_id).await?;
    if let Some(run) = open_run(&tx, room_id)
        .await
        .map_err(database)?
        .filter(|run| run_id.is_none_or(|id| id == run.run_id))
    {
        return Err(closing_error(&run));
    }
    tx.commit().await.map_err(database)?;
    if settled {
        notify(&runtime.emitter, room_id);
    }
    Ok(())
}

pub async fn resume_open_runs(runtime: GroupChatRuntime) {
    let result = runs::Entity::find()
        .filter(runs::Column::State.is_in(OPEN))
        .all(&runtime.conn)
        .await;
    let open = match result {
        Ok(open) => open,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::group_chat::room_run", %error, "Could not list open group chat rounds");
            return;
        }
    };
    for run in open {
        let reconciled = async {
            let (dir, _) = control_room(&runtime, &run.room_id).await?;
            super::timeline::active(&runtime.conn, &run.room_id).await?;
            recover_foreground(
                &RoomRunSource {
                    conn: runtime.conn.clone(),
                    data_dir: runtime.data_dir.clone(),
                    room_id: run.room_id.clone(),
                },
                &dir,
                &runtime.emitter,
            )
            .await?;
            reconcile_drained_run(
                &runtime.conn,
                &runtime.emitter,
                &run.room_id,
                Some(&run.run_id),
            )
            .await?;
            if run.state == "stopping" {
                launch_stop(runtime.clone(), run.room_id.clone(), run.run_id.clone());
            }
            Ok::<_, AppCommandError>(())
        }
        .await;
        if let Err(error) = reconciled {
            tracing::debug!(target: "codeg_lib::group_chat::room_run", room_id = %run.room_id, %error, "Room round reconciliation deferred");
        }
    }
}

pub trait RoomContext {
    fn room_runtime(&self) -> GroupChatRuntime;
}

impl<T: RoomContext> RoomContext for std::sync::Arc<T> {
    fn room_runtime(&self) -> GroupChatRuntime {
        self.as_ref().room_runtime()
    }
}

#[cfg(test)]
#[path = "room_run_tests.rs"]
mod tests;
