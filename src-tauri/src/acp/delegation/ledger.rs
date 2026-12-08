//! Durable task state shared by Desktop IPC and the Web runtime.

#[cfg(test)]
mod tests {
    use super::*;

    async fn reserve_test_child(
        ledger: &Arc<DelegationLedger>,
        parent_id: i32,
    ) -> Arc<DelegationAttempt> {
        let request = DelegationRequest {
            parent_connection_id: "parent".into(),
            parent_conversation_id: parent_id,
            parent_tool_use_id: "tool".into(),
            agent_type: AgentType::Codex,
            task: "test task".into(),
            working_dir: None,
            requested_working_dir: None,
            external_handle: None,
            assistant: None,
            asked: None,
        };
        let turn = ParentTurn {
            conversation_id: parent_id,
            key: Some("turn".into()),
            room: None,
        };
        let Reservation::New(attempt) = ledger
            .reserve(
                uuid::Uuid::new_v4().to_string(),
                &request,
                Some(&turn),
                None,
            )
            .await
            .unwrap()
        else {
            panic!("fresh delegation");
        };
        attempt
    }

    #[tokio::test]
    async fn nested_delegations_inherit_the_original_root_task_id() {
        use crate::acp::delegation::spawner::DelegationLink;
        use crate::db::{service::conversation_service, test_helpers};

        let db = test_helpers::fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let folder = test_helpers::seed_folder(&db, &dir.path().to_string_lossy()).await;
        let root = test_helpers::seed_conversation(&db, folder, AgentType::Codex).await;
        let ledger = Arc::new(DelegationLedger::new(
            db.conn.clone(),
            dir.path().to_owned(),
        ));
        let mut parent = root;
        let mut root_task = None;
        let mut parent_task = None;
        for _ in 0..3 {
            let attempt = reserve_test_child(&ledger, parent).await;
            let row = ledger.get(&attempt.id).await.unwrap().unwrap();
            assert_eq!(row.parent_task_id, parent_task);
            assert_eq!(
                row.root_task_id,
                *root_task.get_or_insert_with(|| attempt.id.clone())
            );
            let child = conversation_service::create_with_delegation(
                &db.conn,
                folder,
                AgentType::Codex,
                None,
                None,
                Some(DelegationLink {
                    parent_conversation_id: parent,
                    parent_tool_use_id: "tool".into(),
                    delegation_call_id: attempt.id.clone(),
                    assistant: None,
                }),
            )
            .await
            .unwrap();
            attempt
                .mark_running(child.id, Some("turn".into()))
                .await
                .unwrap();
            parent = child.id;
            parent_task = Some(attempt.id.clone());
        }
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn delegated_process_identity_is_committed_before_session_new_and_prompt() {
        use crate::acp::agent_process::{AcpAgent, LineDirection};
        use crate::db::test_helpers;
        use agent_client_protocol::{Agent, Client, ConnectionTo, UntypedMessage};

        let db = test_helpers::fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let folder = test_helpers::seed_folder(&db, &dir.path().to_string_lossy()).await;
        let parent = test_helpers::seed_conversation(&db, folder, AgentType::Codex).await;
        let ledger = Arc::new(DelegationLedger::new(
            db.conn.clone(),
            dir.path().to_owned(),
        ));
        let attempt = reserve_test_child(&ledger, parent).await;
        // A local ACP peer echoes the method it receives. It has no model or network access.
        let script = r#"
const input = require('node:readline').createInterface({input: process.stdin});
input.on('line', line => {
  const request = JSON.parse(line);
  process.stdout.write(JSON.stringify({jsonrpc: '2.0', id: request.id,
    result: {method: request.method}}) + '\n');
});
"#;
        let script_path = dir.path().join("identity-peer.cjs");
        std::fs::write(&script_path, script).unwrap();
        let node = crate::commands::acp::resolve_command_on_path("node")
            .expect("the local ACP fixture uses Node.js");
        let spawn_attempt = attempt.clone();
        let (captured, capture_started) = tokio::sync::oneshot::channel();
        let (allow_write, write_allowed) = tokio::sync::oneshot::channel();
        let (wire, mut frames) = tokio::sync::mpsc::unbounded_channel();
        let identity_committed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let agent = AcpAgent::from_args([node.to_str().unwrap(), script_path.to_str().unwrap()])
            .unwrap()
            .with_debug({
                let identity_committed = identity_committed.clone();
                move |line, direction| {
                    if direction == LineDirection::Stdin {
                        let _ = wire.send((
                            line.to_owned(),
                            identity_committed.load(Ordering::Acquire),
                        ));
                    }
                }
            })
            .on_spawn(move |pid| async move {
                let identity = ExecutionIdentity::capture(pid).unwrap().unwrap();
                captured.send(pid).unwrap();
                write_allowed.await.unwrap();
                spawn_attempt
                    .persist_captured_execution(identity)
                    .await
                    .map_err(agent_client_protocol::Error::into_internal_error)?;
                identity_committed.store(true, Ordering::Release);
                Ok(())
            });
        let id = attempt.id.clone();
        let connect = tokio::spawn(Client.builder().connect_with(
            agent,
            async move |cx: ConnectionTo<Agent>| {
                for method in ["session/new", "session/prompt"] {
                    let reply = cx
                        .send_request_to(Agent, UntypedMessage::new(method, serde_json::json!({}))?)
                        .block_task()
                        .await?;
                    assert_eq!(reply["method"], method);
                }
                Ok(())
            },
        ));
        let pid = tokio::time::timeout(Duration::from_secs(5), capture_started)
            .await
            .unwrap()
            .unwrap();
        // ACP can queue requests on its client before establishing stdio.
        // Observe the transport writes while the identity commit is on hold.
        let early_frame = tokio::time::timeout(Duration::from_millis(60), frames.recv()).await;
        assert!(
            early_frame.is_err(),
            "unexpected transport frame: {early_frame:?}"
        );
        assert!(ledger
            .get(&id)
            .await
            .unwrap()
            .unwrap()
            .execution_identity_json
            .is_none());
        allow_write.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), connect)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let row = ledger.get(&id).await.unwrap().unwrap();
        let identity: serde_json::Value =
            serde_json::from_str(row.execution_identity_json.as_deref().unwrap()).unwrap();
        assert_eq!(identity["pid"], pid);
        for method in ["session/new", "session/prompt"] {
            let (line, recorded) = frames.try_recv().unwrap();
            let request: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], method);
            assert!(recorded, "{method} reached stdio before the identity commit");
        }
    }

    #[tokio::test]
    async fn stale_attempt_and_late_disconnect_cannot_replace_a_result() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let ledger = DelegationLedger::new(db.conn, dir.path().to_path_buf());
        let id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        let row = task::ActiveModel {
            task_id: Set(id.clone()),
            parent_conversation_id: Set(23),
            parent_turn_key: Set("parent-turn".into()),
            agent_type: Set("codex".into()),
            root_task_id: Set(id.clone()),
            status: Set("running".into()),
            attempt_epoch: Set(2),
            owner_instance: Set(Some(ledger.owner_id.clone())),
            created_at: Set(now.clone()),
            updated_at: Set(now),
            ..Default::default()
        };
        row.insert(&ledger.conn).await.unwrap();
        let canceled = Terminal::canceled("Disconnected", None);
        assert!(ledger.finish(&id, 1, &canceled).await.unwrap().is_none());
        let body = "中".repeat(100_000);
        let completed = Terminal {
            status: TaskStatus::Completed,
            stop_reason: "end_turn".into(),
            child_turn_key: Some("child-turn".into()),
            child_conversation_id: Some(42),
            body: Some(body.clone()),
            error_code: None,
            error_message: None,
            progress: None,
            restored: None,
        };
        assert!(ledger.finish(&id, 2, &completed).await.unwrap().is_some());
        assert!(ledger.finish(&id, 2, &canceled).await.unwrap().is_none());
        let row = ledger.get(&id).await.unwrap().unwrap();
        assert_eq!(row.status, "completed");
        assert_eq!(row.stop_reason.as_deref(), Some("end_turn"));
        assert_eq!(row.child_turn_key.as_deref(), Some("child-turn"));
        assert_eq!(row.result_bytes, Some(body.len() as i64));
        assert_eq!(row.result_state, "truncated");
        assert!(row.truncated);
        assert!(row.result_text.unwrap().ends_with('…'));
        assert!(row.finished_at.is_some());
        assert_eq!(ledger.unreleased_tasks(None, None).await.unwrap().len(), 1);
        assert!(!ledger.release(&id, 1).await.unwrap());
        assert!(ledger.release(&id, 2).await.unwrap());
        assert!(ledger
            .unreleased_tasks(None, None)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn opening_the_same_data_directory_preserves_live_owner_and_recovers_released_owner() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let writer = DelegationLedger::new(db.conn.clone(), dir.path().to_path_buf());
        let reader = DelegationLedger::new(db.conn, dir.path().to_path_buf());
        writer.ensure_owner().unwrap();
        let owner = writer.owner_id.clone();
        assert!(reader.try_owner_lock(Some(&owner)).unwrap().is_none());
        drop(writer);
        assert!(reader.try_owner_lock(Some(&owner)).unwrap().is_some());
    }

    #[tokio::test]
    async fn cancellation_waits_for_the_synchronous_task_handoff_fence() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let ledger = Arc::new(DelegationLedger::new(db.conn, dir.path().to_owned()));
        let id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Utc::now().to_rfc3339();
        task::ActiveModel {
            task_id: Set(id.clone()),
            parent_conversation_id: Set(23),
            parent_turn_key: Set("parent-turn".into()),
            agent_type: Set("codex".into()),
            root_task_id: Set(id.clone()),
            status: Set("reserved".into()),
            created_at: Set(now.clone()),
            updated_at: Set(now),
            ..Default::default()
        }
        .insert(&ledger.conn)
        .await
        .unwrap();
        let guard = ledger.task_gate(&id).await.unwrap();
        let request = ledger.request_cancel(&id, 1, "stop");
        tokio::pin!(request);
        assert!(
            tokio::time::timeout(Duration::from_millis(80), &mut request)
                .await
                .is_err()
        );
        assert!(ledger
            .get(&id)
            .await
            .unwrap()
            .unwrap()
            .stop_reason
            .is_none());
        drop(guard);
        request.await.unwrap();
        assert_eq!(
            ledger
                .get(&id)
                .await
                .unwrap()
                .unwrap()
                .stop_reason
                .as_deref(),
            Some("stop")
        );
    }

    #[tokio::test]
    async fn reservation_serializes_with_the_transaction_that_closes_the_round() {
        use crate::{
            db::test_helpers,
            group_chat::{self, room_run::RoomRunSource},
            web::event_bridge::EventEmitter,
        };

        let temp = tempfile::tempdir().unwrap();
        let data = temp.path();
        let db = test_helpers::fresh_wal_pool(data).await;
        let room = group_chat::test_prompt_room(data, None, None);
        let binding = group_chat::ensure_group_chat_binding(
            db.conn.clone(),
            EventEmitter::Noop,
            data.to_owned(),
            room.id.clone(),
        )
        .await
        .unwrap();
        let source = RoomRunSource {
            conn: db.conn.clone(),
            data_dir: data.to_owned(),
            room_id: room.id.clone(),
        };
        let run = source.begin(EventEmitter::Noop, None, None).await.unwrap();
        let ledger = Arc::new(DelegationLedger::new(db.conn.clone(), data.to_owned()));
        let request = DelegationRequest {
            parent_connection_id: "lead".into(),
            parent_conversation_id: binding.conversation_id,
            parent_tool_use_id: "tool".into(),
            agent_type: AgentType::Codex,
            task: "Read the room notes".into(),
            working_dir: None,
            requested_working_dir: None,
            external_handle: None,
            assistant: None,
            asked: None,
        };
        let turn = ParentTurn {
            conversation_id: binding.conversation_id,
            key: Some("turn".into()),
            room: Some(DelegationRoom {
                room_id: room.id.clone(),
                run_id: run.run_id.clone(),
                generation: run.generation,
            }),
        };
        let Reservation::New(_first) = ledger
            .reserve("first-child".into(), &request, Some(&turn), None)
            .await
            .unwrap()
        else {
            panic!("expected a new reservation");
        };
        run.finish("end_turn").await;

        let closing = db.conn.begin().await.unwrap();
        closing
            .execute_unprepared(
                "UPDATE delegation_task SET status = 'completed', released_at = updated_at
                 WHERE task_id = 'first-child'",
            )
            .await
            .unwrap();
        assert!(
            group_chat::room_run::settle_if_drained(&closing, &room.id, Some(&run.run_id))
                .await
                .unwrap()
        );

        // WAL readers still see an active round while its closing writer has
        // the write slot. Registration must wait and read the committed state.
        let reserving = ledger.reserve("late-child".into(), &request, Some(&turn), None);
        tokio::pin!(reserving);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), &mut reserving)
                .await
                .is_err()
        );
        closing.commit().await.unwrap();

        let error = reserving
            .await
            .err()
            .expect("closed round rejects registration");
        assert!(matches!(error.code, AppErrorCode::RoomStopping));
        assert!(ledger.get("late-child").await.unwrap().is_none());
    }
}
use std::collections::HashMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, Condition, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, DbBackend, DbErr, EntityTrait, QueryFilter, Set, Statement,
    TransactionTrait,
};
use sha2::{Digest, Sha256};

use crate::acp::execution_identity::ExecutionIdentity;
use crate::acp::prompt_receipt::DelegationHandoffGuard;
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::db::entities::{conversation, delegation_task as task, room_run};
use crate::group_chat::{lock_delegation_room, room_run::begin_write};
use crate::models::AgentType;

use super::broker::{cap_completed_text, COMPLETED_TEXT_CAP};
use super::types::{
    DelegationAssistant, DelegationOutcome, DelegationProgress, DelegationRequest,
    DelegationTaskReport, TaskStatus,
};

const ACTIVE: [&str; 2] = ["reserved", "running"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DelegationRoom {
    pub room_id: String,
    pub run_id: String,
    pub generation: i64,
}

impl DelegationRoom {
    pub(super) fn from_row(row: &task::Model) -> Option<Self> {
        Some(Self {
            room_id: row.room_id.clone()?,
            run_id: row.run_id.clone()?,
            generation: row.generation?,
        })
    }

    async fn lock_active(
        &self,
        conn: &DatabaseConnection,
        data_dir: &Path,
    ) -> Result<File, AppCommandError> {
        let lock = lock_delegation_room(data_dir, &self.room_id).await?;
        self.require_active(conn).await?;
        Ok(lock)
    }

    async fn begin_active(
        &self,
        conn: &DatabaseConnection,
    ) -> Result<DatabaseTransaction, AppCommandError> {
        let tx = begin_write(conn, &self.room_id).await?;
        self.require_active(&tx).await?;
        Ok(tx)
    }

    async fn require_active(&self, conn: &impl ConnectionTrait) -> Result<(), AppCommandError> {
        let run = room_run::Entity::find_by_id((self.room_id.clone(), self.run_id.clone()))
            .one(conn)
            .await
            .map_err(db_error)?;
        match run.as_ref() {
            Some(run) if run.generation == self.generation && run.state == "active" => Ok(()),
            Some(run) if run.generation == self.generation && run.state == "collecting" => {
                Err(AppCommandError::new(
                    AppErrorCode::RoomCollecting,
                    "The group chat is collecting results",
                ))
            }
            _ => Err(AppCommandError::new(
                AppErrorCode::RoomStopping,
                "The group chat round is closed to new delegations",
            )),
        }
    }
}

#[derive(Debug)]
pub struct ParentTurn {
    pub(crate) conversation_id: i32,
    pub(crate) key: Option<String>,
    pub(crate) room: Option<DelegationRoom>,
}

pub(super) struct ParentExecution {
    pub id: String,
    pub epoch: i64,
}

pub(crate) struct DelegationLedger {
    pub conn: DatabaseConnection,
    data_dir: PathBuf,
    pub owner_id: String,
    // Held across the whole lifetime of this runtime, independently of ACP
    // handshakes, prompts and the SQLite pool. Never unlink these files: a
    // second opener must contend on the very same OS lock.
    owner_lease: OnceLock<Result<File, AppCommandError>>,
    child_attempts: Mutex<HashMap<i32, ChildAttempt>>,
}

struct ChildAttempt {
    task_id: String,
    epoch: i64,
    connection_id: String,
}

pub struct DelegationAttempt {
    ledger: Arc<DelegationLedger>,
    pub(super) id: String,
    pub(super) epoch: i64,
    pub(super) room: Option<DelegationRoom>,
    parent_execution: Option<ParentExecution>,
    execution: OnceLock<DelegationExecution>,
    setup_canceled: OnceLock<Arc<Mutex<bool>>>,
    child_conversation: OnceLock<i32>,
    handoff_failure: OnceLock<AppCommandError>,
}

struct DelegationExecution {
    connection_id: String,
    commands: tokio::sync::mpsc::Sender<crate::acp::connection::ConnectionCommand>,
    pid: Arc<AtomicU32>,
}

impl std::fmt::Debug for DelegationAttempt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DelegationAttempt")
            .field("id", &self.id)
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

impl DelegationAttempt {
    pub(super) fn bind_setup_cancel(&self, canceled: Arc<Mutex<bool>>) {
        let _ = self.setup_canceled.set(canceled);
    }

    pub(crate) fn spawn_canceled(&self) -> Option<Arc<Mutex<bool>>> {
        self.setup_canceled.get().cloned()
    }

    pub(crate) fn register_execution(
        &self,
        connection_id: String,
        commands: tokio::sync::mpsc::Sender<crate::acp::connection::ConnectionCommand>,
        pid: Arc<AtomicU32>,
    ) {
        let _ = self.execution.set(DelegationExecution {
            connection_id,
            commands,
            pid,
        });
    }

    pub(super) fn child_connection(&self) -> Option<&str> {
        self.execution
            .get()
            .map(|execution| execution.connection_id.as_str())
    }

    pub(super) async fn wait_for_release(&self) -> Result<(), crate::acp::error::AcpError> {
        if let Some(execution) = self.execution.get() {
            crate::acp::manager::wait_for_connection_release(&execution.commands, &execution.pid)
                .await?;
        }
        Ok(())
    }

    pub(super) fn handoff_failure(&self) -> Option<&AppCommandError> {
        self.handoff_failure.get()
    }

    pub(crate) async fn persist_captured_execution(
        &self,
        identity: ExecutionIdentity,
    ) -> Result<(), AppCommandError> {
        let encoded = serde_json::to_string(&identity)
            .map_err(|error| AppCommandError::io_error(error.to_string()))?;
        let written = task::Entity::update_many()
            .col_expr(
                task::Column::ExecutionIdentityJson,
                sea_orm::sea_query::Expr::value(encoded),
            )
            .filter(task::Column::TaskId.eq(&self.id))
            .filter(task::Column::AttemptEpoch.eq(self.epoch))
            .filter(task::Column::Status.is_in(ACTIVE))
            .exec(&self.ledger.conn)
            .await
            .map_err(db_error)?;
        if written.rows_affected != 1 {
            return Err(AppCommandError::new(
                AppErrorCode::RoomStopping,
                "The delegation was canceled before recording its process",
            ));
        }
        Ok(())
    }

    pub(super) async fn lock_for_finish(&self) -> Result<File, AppCommandError> {
        self.ledger.task_gate(&self.id).await
    }

    pub(crate) fn receipt(self: &Arc<Self>) -> crate::acp::prompt_receipt::PromptReceipt {
        crate::acp::prompt_receipt::PromptReceipt {
            op_id: self.id.clone(),
            sink: self.clone(),
            room_source: None,
            room_run: None,
        }
    }

    /// Acquire the room's short admission lock *before* touching the DB.
    /// Callers keep it through the synchronous local handoff only.
    pub(crate) async fn lock_for_handoff(
        &self,
        child_turn: Option<(i32, String)>,
    ) -> Result<DelegationHandoffGuard, AppCommandError> {
        let room = match &self.room {
            Some(room) => Some(
                room.lock_active(&self.ledger.conn, &self.ledger.data_dir)
                    .await?,
            ),
            None => None,
        };
        let task = self.ledger.task_gate(&self.id).await?;
        if let Some(parent) = &self.parent_execution {
            self.ledger
                .check_room_parent(parent, self.room.as_ref())
                .await?;
        }
        let row = self.ledger.get(&self.id).await.map_err(db_error)?;
        let setup_canceled = self
            .setup_canceled
            .get()
            .is_some_and(|canceled| *canceled.lock().expect("delegation spawn gate"));
        if setup_canceled
            || !row.as_ref().is_some_and(|row| {
                row.attempt_epoch == self.epoch
                    && row.owner_instance.as_deref() == Some(&self.ledger.owner_id)
                    && is_active(row)
                    && row.stop_reason.is_none()
            })
        {
            return Err(AppCommandError::new(
                AppErrorCode::RoomStopping,
                "The delegation was canceled",
            ));
        }
        let wire_gate = child_turn.is_none() && self.execution.get().is_some();
        if let Some((child_id, turn_key)) = child_turn {
            self.mark_running(child_id, Some(turn_key))
                .await
                .map_err(db_error)?;
        }
        if wire_gate
            && row.is_some_and(|row| row.execution_identity_json.is_none())
            && self
                .execution
                .get()
                .is_some_and(|execution| execution.pid.load(Ordering::SeqCst) != 0)
        {
            return Err(AppCommandError::io_error(
                "The ACP execution identity is unavailable",
            ));
        }
        Ok(DelegationHandoffGuard {
            _room: room,
            _task: Some(task),
        })
    }

    pub(super) async fn mark_running(
        &self,
        child_conversation_id: i32,
        child_turn_key: Option<String>,
    ) -> Result<(), DbErr> {
        let now = now();
        let mut update = task::Entity::update_many()
            .col_expr(
                task::Column::Status,
                sea_orm::sea_query::Expr::value("running"),
            )
            .col_expr(
                task::Column::ChildConversationId,
                sea_orm::sea_query::Expr::value(child_conversation_id),
            )
            .col_expr(
                task::Column::StartedAt,
                sea_orm::sea_query::Expr::cust_with_values(
                    "COALESCE(started_at, ?)",
                    [now.clone()],
                ),
            )
            .col_expr(
                task::Column::UpdatedAt,
                sea_orm::sea_query::Expr::value(now),
            )
            .filter(task::Column::TaskId.eq(&self.id))
            .filter(task::Column::AttemptEpoch.eq(self.epoch))
            .filter(task::Column::Status.is_in(ACTIVE));
        if let Some(key) = child_turn_key {
            update = update.col_expr(
                task::Column::ChildTurnKey,
                sea_orm::sea_query::Expr::value(key),
            );
        }
        if update.exec(&self.ledger.conn).await?.rows_affected == 1 {
            if let Some(connection_id) = self.child_connection() {
                let _ = self.child_conversation.set(child_conversation_id);
                self.ledger
                    .child_attempts
                    .lock()
                    .expect("delegation child index")
                    .insert(
                        child_conversation_id,
                        ChildAttempt {
                            task_id: self.id.clone(),
                            epoch: self.epoch,
                            connection_id: connection_id.to_owned(),
                        },
                    );
            }
        }
        Ok(())
    }
}

impl Drop for DelegationAttempt {
    fn drop(&mut self) {
        if let Some(child) = self.child_conversation.get() {
            let mut routes = self
                .ledger
                .child_attempts
                .lock()
                .expect("delegation child index");
            if routes
                .get(child)
                .is_some_and(|route| route.task_id == self.id && route.epoch == self.epoch)
            {
                routes.remove(child);
            }
        }
    }
}

#[async_trait::async_trait]
impl crate::acp::prompt_receipt::PromptReceiptSink for DelegationAttempt {
    async fn attempted(&self, _op_id: &str) -> Result<(), String> {
        Ok(())
    }

    async fn received(&self, _op_id: &str, _via: crate::acp::prompt_receipt::ReceiptVia) {}

    async fn delegation_handoff(
        &self,
        child_turn: Option<(i32, String)>,
    ) -> Result<DelegationHandoffGuard, AppCommandError> {
        let final_publication = child_turn.is_none();
        let outcome = self.lock_for_handoff(child_turn).await;
        if final_publication {
            if let Err(error) = &outcome {
                let _ = self.handoff_failure.set(error.clone());
            }
        }
        outcome
    }
}

pub(super) enum Reservation {
    New(Arc<DelegationAttempt>),
    Existing(Box<task::Model>),
}

pub(super) struct Terminal {
    pub status: TaskStatus,
    pub stop_reason: String,
    pub child_turn_key: Option<String>,
    pub child_conversation_id: Option<i32>,
    pub body: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub progress: Option<DelegationProgress>,
    restored: Option<StoredResult>,
}

struct StoredResult {
    bytes: Option<i64>,
    state: String,
    truncated: bool,
    started_at: Option<String>,
    finished_at: Option<String>,
}

impl Terminal {
    pub fn new(outcome: &DelegationOutcome) -> Self {
        match outcome {
            DelegationOutcome::Ok(ok) => Self {
                status: TaskStatus::Completed,
                stop_reason: "end_turn".into(),
                child_turn_key: None,
                child_conversation_id: Some(ok.child_conversation_id),
                body: Some(ok.text.clone()),
                error_code: None,
                error_message: None,
                progress: None,
                restored: None,
            },
            DelegationOutcome::Err {
                code,
                message,
                child_conversation_id,
            } => Self {
                status: if code == "canceled" {
                    TaskStatus::Canceled
                } else {
                    TaskStatus::Failed
                },
                stop_reason: message
                    .strip_prefix("canceled: ")
                    .filter(|_| code == "canceled")
                    .unwrap_or(code)
                    .to_string(),
                child_turn_key: None,
                child_conversation_id: *child_conversation_id,
                body: None,
                error_code: Some(code.clone()),
                error_message: Some(message.clone()),
                progress: None,
                restored: None,
            },
        }
    }

    pub fn canceled(reason: &str, child_conversation_id: Option<i32>) -> Self {
        Self {
            status: TaskStatus::Canceled,
            stop_reason: reason.into(),
            child_turn_key: None,
            child_conversation_id,
            body: None,
            error_code: Some("canceled".into()),
            error_message: Some(format!("canceled: {reason}")),
            progress: None,
            restored: None,
        }
    }

    pub fn interrupted(row: &task::Model) -> Self {
        Self {
            status: TaskStatus::Canceled,
            stop_reason: row
                .stop_reason
                .clone()
                .unwrap_or_else(|| "runtime_interrupted".into()),
            child_turn_key: row.child_turn_key.clone(),
            child_conversation_id: row.child_conversation_id,
            body: row.result_text.clone(),
            error_code: row.error_code.clone(),
            error_message: row.error_message.clone(),
            progress: row
                .result_progress_json
                .as_deref()
                .and_then(|json| serde_json::from_str(json).ok()),
            restored: Some(StoredResult {
                bytes: row.result_bytes,
                state: row.result_state.clone(),
                truncated: row.truncated,
                started_at: row.started_at.clone(),
                finished_at: row.finished_at.clone(),
            }),
        }
    }
}

impl DelegationLedger {
    pub fn new(conn: DatabaseConnection, data_dir: PathBuf) -> Self {
        Self {
            conn,
            data_dir,
            owner_id: uuid::Uuid::new_v4().to_string(),
            owner_lease: OnceLock::new(),
            child_attempts: Mutex::new(HashMap::new()),
        }
    }

    pub(super) fn child_attempt(&self, child: i32, connection_id: &str) -> Option<(String, i64)> {
        self.child_attempts
            .lock()
            .expect("delegation child index")
            .get(&child)
            .filter(|route| route.connection_id == connection_id)
            .map(|route| (route.task_id.clone(), route.epoch))
    }

    fn owner_dir(&self) -> PathBuf {
        self.data_dir.join("delegation-owners")
    }

    fn ensure_owner(&self) -> Result<(), AppCommandError> {
        let result = self.owner_lease.get_or_init(|| {
            let dir = self.owner_dir();
            std::fs::create_dir_all(&dir).map_err(AppCommandError::io)?;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(dir.join(&self.owner_id))
                .map_err(AppCommandError::io)?;
            file.try_lock()
                .map_err(|error| AppCommandError::io_error(error.to_string()))?;
            Ok(file)
        });
        result.as_ref().map(|_| ()).map_err(Clone::clone)
    }

    async fn task_gate(&self, task_id: &str) -> Result<File, AppCommandError> {
        if uuid::Uuid::parse_str(task_id).is_err() {
            return Err(AppCommandError::invalid_input(
                "Invalid delegation task identifier",
            ));
        }
        let dir = self.data_dir.join("delegation-handoffs");
        // A task gate is shared by this task's attempts and by other runtime
        // instances. As with owner locks, never unlink a live gate.
        std::fs::create_dir_all(&dir).map_err(AppCommandError::io)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join(task_id))
            .map_err(AppCommandError::io)?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(AppCommandError::new(
                        AppErrorCode::RoomLockTimeout,
                        "Timed out waiting for the delegation handoff",
                    ));
                }
                Err(TryLockError::Error(error)) => return Err(AppCommandError::io(error)),
            }
        }
    }

    pub fn try_owner_lock(&self, owner: Option<&str>) -> Result<Option<File>, AppCommandError> {
        let Some(owner) = owner.filter(|id| uuid::Uuid::parse_str(id).is_ok()) else {
            return Ok(None);
        };
        if owner == self.owner_id {
            return Ok(None);
        }
        // Absence is not proof that a runtime has released its lease.
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.owner_dir().join(owner))
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(AppCommandError::io(error)),
        };
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(AppCommandError::io(error)),
        }
    }

    pub async fn get(&self, id: &str) -> Result<Option<task::Model>, DbErr> {
        task::Entity::find_by_id(id).one(&self.conn).await
    }

    async fn parent_scope(
        &self,
        parent_conversation_id: i32,
        current_room: Option<&DelegationRoom>,
    ) -> Result<(Option<DelegationRoom>, Option<task::Model>), AppCommandError> {
        let parent = conversation::Entity::find_by_id(parent_conversation_id)
            .filter(conversation::Column::DeletedAt.is_null())
            .one(&self.conn)
            .await
            .map_err(db_error)?
            .ok_or_else(|| {
                AppCommandError::not_found("The delegation's parent conversation is gone")
            })?;
        if let Some(room_id) = parent.group_room_id.as_deref() {
            let current = current_room
                .filter(|room| room.room_id == room_id)
                .ok_or_else(|| {
                    AppCommandError::new(
                        AppErrorCode::GroupChatSessionChanged,
                        "The parent has no active group chat round",
                    )
                })?;
            return Ok((Some(current.clone()), None));
        }
        if parent.kind != conversation::ConversationKind::Delegate {
            return Ok((None, None));
        }
        let old_task_id = parent.delegation_call_id.as_deref();
        if let Some(task_id) = old_task_id {
            if let Some(row) = self.get(task_id).await.map_err(db_error)? {
                if row.child_conversation_id == Some(parent_conversation_id) {
                    return Ok((DelegationRoom::from_row(&row), Some(row)));
                }
            }
        }
        // A legacy child has no trustworthy room generation. It may still
        // delegate in ordinary conversations, but cannot re-enter a room.
        let ancestor = Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "WITH RECURSIVE ancestry(id,parent_id,group_room_id) AS (
              SELECT id,parent_id,group_room_id FROM conversation WHERE id = ?
              UNION
              SELECT c.id,c.parent_id,c.group_room_id FROM conversation c
              JOIN ancestry a ON c.id = a.parent_id
             ) SELECT id FROM ancestry WHERE group_room_id IS NOT NULL LIMIT 1",
            [parent_conversation_id.into()],
        );
        if sea_orm::ConnectionTrait::query_one(&self.conn, ancestor)
            .await
            .map_err(db_error)?
            .is_some()
        {
            return Err(AppCommandError::new(
                AppErrorCode::GroupChatSessionChanged,
                "The historical delegation has no active group chat round",
            ));
        }
        Ok((None, None))
    }

    async fn check_room_parent(
        &self,
        parent: &ParentExecution,
        room: Option<&DelegationRoom>,
    ) -> Result<(), AppCommandError> {
        let row = self.get(&parent.id).await.map_err(db_error)?;
        if row.as_ref().is_some_and(|row| {
            row.attempt_epoch == parent.epoch
                && row.owner_instance.as_deref() == Some(&self.owner_id)
                && is_active(row)
                && row.stop_reason.is_none()
                && DelegationRoom::from_row(row).as_ref() == room
        }) {
            return Ok(());
        }
        Err(AppCommandError::new(
            AppErrorCode::RoomStopping,
            "The parent delegation is no longer active",
        ))
    }

    async fn validate_room_parent(
        &self,
        room: Option<&DelegationRoom>,
        parent_id: Option<&str>,
        parent_execution: Option<ParentExecution>,
    ) -> Result<Option<ParentExecution>, AppCommandError> {
        let (Some(room), Some(parent_id)) = (room, parent_id) else {
            return Ok(None);
        };
        let parent = parent_execution
            .filter(|execution| execution.id == parent_id)
            .ok_or_else(|| {
                AppCommandError::new(
                    AppErrorCode::RoomStopping,
                    "The caller does not own the parent delegation execution",
                )
            })?;
        self.check_room_parent(&parent, Some(room)).await?;
        Ok(Some(parent))
    }

    pub(super) async fn reserve(
        self: &Arc<Self>,
        id: String,
        req: &DelegationRequest,
        turn: Option<&ParentTurn>,
        parent_execution: Option<ParentExecution>,
    ) -> Result<Reservation, AppCommandError> {
        let turn_key = turn
            .filter(|turn| turn.conversation_id == req.parent_conversation_id)
            .and_then(|turn| turn.key.as_deref())
            .ok_or_else(|| {
                AppCommandError::invalid_input("The parent has no active delegation turn")
            })?;
        self.ensure_owner()?;
        let (room, parent_task) = self
            .parent_scope(
                req.parent_conversation_id,
                turn.and_then(|turn| turn.room.as_ref()),
            )
            .await?;
        let root_task_id = parent_task
            .as_ref()
            .map_or_else(|| id.clone(), |parent| parent.root_task_id.clone());
        let parent_task_id = parent_task.map(|parent| parent.task_id);
        let _guard = match &room {
            Some(room) => Some(lock_delegation_room(&self.data_dir, &room.room_id).await?),
            None => None,
        };
        let parent_execution = self
            .validate_room_parent(room.as_ref(), parent_task_id.as_deref(), parent_execution)
            .await?;
        let task_spec_json = serde_json::json!({
            "agent_type": req.agent_type,
            "task": req.task,
            "working_dir": req.working_dir,
            "requested_working_dir": req.requested_working_dir,
            "assistant": req.assistant,
        })
        .to_string();
        let request_id = req.external_handle.clone();
        let request_hash = request_id
            .as_ref()
            .map(|_| format!("{:x}", Sha256::digest(task_spec_json.as_bytes())));
        let now = now();
        let row = task::ActiveModel {
            task_id: Set(id.clone()),
            parent_conversation_id: Set(req.parent_conversation_id),
            parent_turn_key: Set(turn_key.to_string()),
            parent_tool_use_id: Set(Some(req.parent_tool_use_id.clone())),
            agent_type: Set(req.agent_type.as_wire().into_owned()),
            assistant_snapshot: Set(req
                .assistant
                .as_ref()
                .and_then(|a| serde_json::to_string(a).ok())),
            room_id: Set(room.as_ref().map(|room| room.room_id.clone())),
            run_id: Set(room.as_ref().map(|room| room.run_id.clone())),
            generation: Set(room.as_ref().map(|room| room.generation)),
            workspace_key: Set(req.working_dir.clone()),
            root_task_id: Set(root_task_id),
            status: Set("reserved".into()),
            request_id: Set(request_id.clone()),
            request_hash: Set(request_hash.clone()),
            created_at: Set(now.clone()),
            updated_at: Set(now),
            parent_scope_id: Set(Some(
                room.as_ref()
                    .map_or_else(|| turn_key.to_string(), |room| room.run_id.clone()),
            )),
            task_spec_json: Set(Some(task_spec_json)),
            auth_scope_json: Set(Some(
                serde_json::json!({
                    "parent_conversation_id": req.parent_conversation_id,
                    "room_id": room.as_ref().map(|room| &room.room_id),
                    "run_id": room.as_ref().map(|room| &room.run_id),
                })
                .to_string(),
            )),
            parent_task_id: Set(parent_task_id),
            owner_instance: Set(Some(self.owner_id.clone())),
            ..Default::default()
        };
        let inserted = if let Some(room) = &room {
            let tx = room.begin_active(&self.conn).await?;
            let inserted = row.insert(&tx).await;
            if inserted.is_ok() {
                tx.commit().await.map_err(db_error)?;
            } else {
                tx.rollback().await.map_err(db_error)?;
            }
            inserted
        } else {
            row.insert(&self.conn).await
        };
        match inserted {
            Ok(row) => Ok(Reservation::New(self.attempt(row, parent_execution))),
            Err(error) => {
                if let Some(request_id) = request_id {
                    let existing = task::Entity::find()
                        .filter(task::Column::ParentConversationId.eq(req.parent_conversation_id))
                        .filter(task::Column::RequestId.eq(request_id))
                        .one(&self.conn)
                        .await
                        .map_err(db_error)?;
                    if let Some(row) = existing {
                        if row.request_hash == request_hash && row.parent_turn_key == turn_key {
                            return Ok(Reservation::Existing(Box::new(row)));
                        }
                        return Err(AppCommandError::invalid_input(
                            "This delegation request id already belongs to a different call",
                        ));
                    }
                }
                Err(db_error(error))
            }
        }
    }

    pub(super) async fn resume(
        self: &Arc<Self>,
        row: &task::Model,
        parent_execution: Option<ParentExecution>,
    ) -> Result<Option<Arc<DelegationAttempt>>, AppCommandError> {
        self.ensure_owner()?;
        let room = DelegationRoom::from_row(row);
        let _guard = match &room {
            Some(room) => Some(lock_delegation_room(&self.data_dir, &room.room_id).await?),
            None => None,
        };
        let parent_execution = self
            .validate_room_parent(
                room.as_ref(),
                row.parent_task_id.as_deref(),
                parent_execution,
            )
            .await?;
        let now = now();
        let statement = Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE delegation_task SET attempt_epoch = attempt_epoch + 1, status = 'reserved',
               owner_instance = ?, stop_reason = NULL, error_code = NULL, error_message = NULL,
               child_turn_key = NULL, result_text = NULL, result_state = 'pending',
               result_bytes = NULL, truncated = 0, result_progress_json = NULL,
               started_at = NULL, finished_at = NULL, released_at = NULL,
               execution_identity_json = NULL, updated_at = ?
             WHERE task_id = ? AND attempt_epoch = ? AND status = 'canceled'
               AND released_at IS NOT NULL
               AND error_code = 'canceled' AND result_state <> 'legacy_missing' RETURNING *",
            [
                self.owner_id.clone().into(),
                now.into(),
                row.task_id.clone().into(),
                row.attempt_epoch.into(),
            ],
        );
        let transaction = match &room {
            Some(room) => room.begin_active(&self.conn).await?,
            None => self.conn.begin().await.map_err(db_error)?,
        };
        let row = task::Entity::find()
            .from_raw_sql(statement)
            .one(&transaction)
            .await
            .map_err(db_error)?;
        transaction.commit().await.map_err(db_error)?;
        Ok(row.map(|row| self.attempt(row, parent_execution)))
    }

    fn attempt(
        self: &Arc<Self>,
        row: task::Model,
        parent_execution: Option<ParentExecution>,
    ) -> Arc<DelegationAttempt> {
        Arc::new(DelegationAttempt {
            ledger: self.clone(),
            room: DelegationRoom::from_row(&row),
            parent_execution,
            id: row.task_id,
            epoch: row.attempt_epoch,
            execution: OnceLock::new(),
            setup_canceled: OnceLock::new(),
            child_conversation: OnceLock::new(),
            handoff_failure: OnceLock::new(),
        })
    }

    /// A single conditional SQLite statement commits the entire terminal
    /// payload and returns the winning snapshot. Notifications are sent by
    /// the broker after the commit.
    pub(super) async fn finish(
        &self,
        task_id: &str,
        epoch: i64,
        outcome: &Terminal,
    ) -> Result<Option<task::Model>, DbErr> {
        let (truncated, result_bytes, result_state, started_at, finished_at) =
            match &outcome.restored {
                Some(original) => (
                    original.truncated,
                    original.bytes,
                    original.state.as_str(),
                    original.started_at.clone(),
                    original.finished_at.clone(),
                ),
                None => {
                    let truncated = outcome
                        .body
                        .as_ref()
                        .is_some_and(|text| text.len() > COMPLETED_TEXT_CAP);
                    (
                        truncated,
                        outcome.body.as_ref().map(|text| text.len() as i64),
                        if truncated { "truncated" } else { "available" },
                        None,
                        None,
                    )
                }
            };
        let result_text = outcome.body.as_deref().map(cap_completed_text);
        let progress = outcome
            .progress
            .as_ref()
            .and_then(|p| serde_json::to_string(p).ok());
        let status = match outcome.status {
            TaskStatus::Completed => "completed",
            TaskStatus::Canceled => "canceled",
            _ => "failed",
        };
        let now = now();
        let statement = Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE delegation_task
             SET status = CASE WHEN stop_reason IS NULL THEN ? ELSE 'canceled' END,
                 error_code = CASE WHEN stop_reason IS NULL THEN ? ELSE 'canceled' END,
                 error_message = CASE WHEN stop_reason IS NULL THEN ? ELSE 'canceled: ' || stop_reason END,
                 stop_reason = COALESCE(stop_reason, ?),
                 child_conversation_id = COALESCE(?, child_conversation_id),
                 child_turn_key = COALESCE(?, child_turn_key),
                 result_text = ?, result_state = ?, result_bytes = ?, truncated = ?,
                 result_progress_json = ?, started_at = COALESCE(?, started_at),
                 finished_at = ?, updated_at = ?
             WHERE task_id = ? AND attempt_epoch = ? AND status IN ('reserved', 'running') RETURNING *",
            [
                status.into(),
                outcome.error_code.clone().into(),
                outcome.error_message.clone().into(),
                outcome.stop_reason.clone().into(),
                outcome.child_conversation_id.into(),
                outcome.child_turn_key.clone().into(),
                result_text.into(),
                result_state.into(),
                result_bytes.into(),
                truncated.into(),
                progress.into(),
                started_at.into(),
                finished_at.unwrap_or_else(|| now.clone()).into(),
                now.into(),
                task_id.into(),
                epoch.into(),
            ],
        );
        let transaction = self.conn.begin().await?;
        let finished = task::Entity::find()
            .from_raw_sql(statement)
            .one(&transaction)
            .await?;
        transaction.commit().await?;
        Ok(finished)
    }

    pub async fn unreleased_tasks(
        &self,
        room_id: Option<&str>,
        run_id: Option<&str>,
    ) -> Result<Vec<task::Model>, DbErr> {
        let mut query = task::Entity::find().filter(
            Condition::any()
                .add(task::Column::Status.is_in(ACTIVE))
                .add(
                    Condition::all()
                        .add(task::Column::OwnerInstance.is_not_null())
                        .add(task::Column::ReleasedAt.is_null()),
                ),
        );
        if let Some(room_id) = room_id {
            query = query.filter(task::Column::RoomId.eq(room_id));
        }
        if let Some(run_id) = run_id {
            query = query.filter(task::Column::RunId.eq(run_id));
        }
        query.all(&self.conn).await
    }

    pub async fn request_cancel(
        &self,
        task_id: &str,
        epoch: i64,
        reason: &str,
    ) -> Result<(), AppCommandError> {
        let _gate = self.task_gate(task_id).await?;
        task::Entity::update_many()
            .col_expr(
                task::Column::StopReason,
                sea_orm::sea_query::Expr::value(reason),
            )
            .col_expr(
                task::Column::UpdatedAt,
                sea_orm::sea_query::Expr::value(now()),
            )
            .filter(task::Column::TaskId.eq(task_id))
            .filter(task::Column::AttemptEpoch.eq(epoch))
            .filter(task::Column::Status.is_in(ACTIVE))
            .filter(task::Column::StopReason.is_null())
            .exec(&self.conn)
            .await
            .map_err(db_error)?;
        Ok(())
    }

    pub async fn request_room_cancel(
        &self,
        room_id: &str,
        run_id: Option<&str>,
        reason: &str,
    ) -> Result<(), DbErr> {
        let mut update = task::Entity::update_many()
            .col_expr(
                task::Column::StopReason,
                sea_orm::sea_query::Expr::value(reason),
            )
            .col_expr(
                task::Column::UpdatedAt,
                sea_orm::sea_query::Expr::value(now()),
            )
            .filter(task::Column::RoomId.eq(room_id))
            .filter(task::Column::Status.is_in(ACTIVE))
            .filter(task::Column::StopReason.is_null());
        if let Some(run_id) = run_id {
            update = update.filter(task::Column::RunId.eq(run_id));
        }
        update.exec(&self.conn).await?;
        Ok(())
    }

    pub async fn release(&self, task_id: &str, epoch: i64) -> Result<bool, DbErr> {
        let now = now();
        let tx = self.conn.begin().await?;
        let row = tx
            .query_one(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "UPDATE delegation_task SET released_at = ?, updated_at = ?
             WHERE task_id = ? AND attempt_epoch = ? AND released_at IS NULL
               AND status NOT IN ('reserved', 'running')
             RETURNING room_id, run_id",
                [now.clone().into(), now.into(), task_id.into(), epoch.into()],
            ))
            .await?;
        if let Some(row) = &row {
            let room_id: Option<String> = row.try_get("", "room_id")?;
            let run_id: Option<String> = row.try_get("", "run_id")?;
            if let (Some(room_id), Some(run_id)) = (room_id, run_id) {
                crate::group_chat::room_run::settle_if_drained(&tx, &room_id, Some(&run_id))
                    .await
                    .map_err(|error| DbErr::Custom(error.to_string()))?;
            }
        }
        tx.commit().await?;
        Ok(row.is_some())
    }
}

pub(super) fn db_error(error: DbErr) -> AppCommandError {
    AppCommandError::database_error("Delegation ledger operation failed")
        .with_detail(error.to_string())
}

pub(super) fn is_active(row: &task::Model) -> bool {
    ACTIVE.contains(&row.status.as_str())
}

pub(super) fn status(row: &task::Model) -> TaskStatus {
    match row.status.as_str() {
        "reserved" | "running" => TaskStatus::Running,
        "completed" => TaskStatus::Completed,
        "canceled" => TaskStatus::Canceled,
        "failed" => TaskStatus::Failed,
        _ => TaskStatus::Unknown,
    }
}

pub(super) fn report(row: &task::Model) -> DelegationTaskReport {
    let status = status(row);
    let assistant = row
        .assistant_snapshot
        .as_deref()
        .and_then(|json| serde_json::from_str::<DelegationAssistant>(json).ok())
        .map(|assistant| assistant.identity());
    let duration_ms = row
        .started_at
        .as_deref()
        .zip(row.finished_at.as_deref())
        .and_then(|(start, end)| {
            let start = chrono::DateTime::parse_from_rfc3339(start).ok()?;
            let end = chrono::DateTime::parse_from_rfc3339(end).ok()?;
            Some((end - start).num_milliseconds().max(0) as u64)
        });
    DelegationTaskReport {
        task_id: Some(row.task_id.clone()),
        status,
        child_conversation_id: row.child_conversation_id,
        agent_type: AgentType::from_wire(&row.agent_type),
        text: if status == TaskStatus::Completed {
            row.result_text.clone()
        } else {
            None
        },
        error_code: if row.result_state == "legacy_missing" {
            Some("legacy_missing".into())
        } else {
            row.error_code.clone()
        },
        message: match (status, row.result_state.as_str()) {
            (_, "legacy_missing") => {
                Some("Historical outcome unknown. This task cannot be resumed.".into())
            }
            (TaskStatus::Running, _) => Some("Running.".into()),
            (_, "truncated") if status == TaskStatus::Completed => {
                Some("Result truncated. Open the child session for the full output.".into())
            }
            (_, "expired") => {
                Some("Result expired. Open the child session for the original output.".into())
            }
            _ => row.error_message.clone(),
        },
        duration_ms,
        blocked_on: None,
        assistant_id: None,
        assistant_name: None,
        bot: None,
        progress: row
            .result_progress_json
            .as_deref()
            .and_then(|json| serde_json::from_str(json).ok()),
    }
    .with_assistant(assistant.as_ref())
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
