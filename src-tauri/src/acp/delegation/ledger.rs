//! Durable task state shared by Desktop IPC and the Web runtime.

#[cfg(test)]
mod workspace_lease_tests;

#[cfg(test)]
mod tests {
    use super::*;

    async fn reserve_test_child(
        ledger: &Arc<DelegationLedger>,
        parent_id: i32,
    ) -> Arc<DelegationAttempt> {
        let cwd = ledger.data_dir.join(format!("workspace-{parent_id}"));
        std::fs::create_dir_all(&cwd).unwrap();
        let request = DelegationRequest {
            parent_connection_id: "parent".into(),
            parent_conversation_id: parent_id,
            parent_tool_use_id: "tool".into(),
            agent_type: AgentType::Codex,
            task: "test task".into(),
            working_dir: Some(cwd.to_string_lossy().into_owned()),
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
                WorkspaceAccess::Writable,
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
    async fn group_chat_delegation_report_persists_posted_and_quota_rejections() {
        use crate::{
            db::{
                entities::{group_chat_message, group_chat_room_state, room_delivery_receipt},
                test_helpers,
            },
            group_chat::{self, authority, room_run::RoomRunSource},
            models::group_chat::GroupChatMode,
            web::event_bridge::EventEmitter,
        };

        let root = tempfile::tempdir().unwrap();
        let db = test_helpers::fresh_in_memory_db().await;
        let mut room = group_chat::test_prompt_room(root.path(), None, None);
        authority::ensure(&db.conn, root.path()).await.unwrap();
        room.mode = GroupChatMode::Group;
        group_chat_room_state::ActiveModel {
            room_id: Set(room.id.clone()),
            config_json: Set(serde_json::to_string(&room).unwrap()),
            ..Default::default()
        }
        .update(&db.conn)
        .await
        .unwrap();
        let lead = authority::open_member(&db.conn, root.path(), &room, &room.lead)
            .await
            .unwrap();
        let run = RoomRunSource {
            conn: db.conn.clone(),
            data_dir: root.path().to_owned(),
            room_id: room.id.clone(),
        }
        .begin(EventEmitter::Noop, None, None, None)
        .await
        .unwrap();
        room_delivery_receipt::ActiveModel {
            receipt_id: Set("lead-receipt".into()),
            room_id: Set(room.id.clone()),
            run_id: Set(run.run_id.clone()),
            round_no: Set(1),
            target_member_id: Set(room.lead.id.clone()),
            request_id: Set("user-prompt".into()),
            request_hash: Set("hash".into()),
            origin: Set("lead".into()),
            status: Set("running".into()),
            binding_rev: Set(room.binding_rev),
            created_at: Set(now()),
            updated_at: Set(now()),
            ..Default::default()
        }
        .insert(&db.conn)
        .await
        .unwrap();
        let ledger = DelegationLedger::new(db.conn.clone(), root.path().to_owned());
        let member = &room.members[0];

        for (id, max_posts, expected) in [
            ("posted", 64, serde_json::json!({"status": "posted"})),
            (
                "member-cap",
                64,
                serde_json::json!({"status": "rejected", "reasonCode": "rate_limited"}),
            ),
            (
                "round-cap",
                2,
                serde_json::json!({"status": "rejected", "reasonCode": "room_budget_exhausted"}),
            ),
        ] {
            crate::db::entities::room_run::ActiveModel {
                room_id: Set(room.id.clone()),
                run_id: Set(run.run_id.clone()),
                max_posts: Set(max_posts),
                max_posts_per_member: Set(1),
                ..Default::default()
            }
            .update(&db.conn)
            .await
            .unwrap();
            task::ActiveModel {
                task_id: Set(id.into()),
                parent_conversation_id: Set(lead.conversation_id),
                parent_turn_key: Set("turn".into()),
                agent_type: Set(member.agent_type.clone()),
                root_task_id: Set(id.into()),
                room_id: Set(Some(room.id.clone())),
                run_id: Set(Some(run.run_id.clone())),
                generation: Set(Some(run.generation)),
                auth_scope_json: Set(Some(
                    serde_json::json!({"member_id": member.id}).to_string(),
                )),
                attempt_epoch: Set(1),
                status: Set("running".into()),
                created_at: Set(now()),
                updated_at: Set(now()),
                ..Default::default()
            }
            .insert(&db.conn)
            .await
            .unwrap();
            let finished = ledger
                .finish(
                    id,
                    1,
                    &Terminal {
                        status: TaskStatus::Completed,
                        stop_reason: "end_turn".into(),
                        child_turn_key: None,
                        child_conversation_id: None,
                        body: Some("Reviewed".into()),
                        error_code: None,
                        error_message: None,
                        progress: (id != "round-cap").then(|| DelegationProgress {
                            steps: 2,
                            ..Default::default()
                        }),
                        restored: None,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            let row = ledger.get(id).await.unwrap().unwrap();
            assert_eq!(row.status, "completed");
            assert_eq!(finished.result_progress_json, row.result_progress_json);
            let persisted: serde_json::Value =
                serde_json::from_str(row.result_progress_json.as_deref().unwrap()).unwrap();
            assert_eq!(persisted["roomPost"], expected);
            let report = serde_json::to_value(report(&row)).unwrap();
            assert_eq!(report["status"], "completed");
            assert_eq!(report["progress"]["roomPost"], expected);
            if id != "round-cap" {
                assert_eq!(report["progress"]["steps"], 2);
            }
            let posted = group_chat_message::Entity::find()
                .filter(group_chat_message::Column::TaskId.eq(id))
                .one(&db.conn)
                .await
                .unwrap();
            assert_eq!(posted.is_some(), id == "posted");
        }
    }

    #[tokio::test]
    async fn delegation_reservation_serializes_with_the_transaction_that_closes_the_round() {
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
        let run = source.begin(EventEmitter::Noop, None, None, None).await.unwrap();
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
            .reserve(
                "first-child".into(),
                &request,
                Some(&turn),
                None,
                WorkspaceAccess::Writable,
            )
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
        let reserving = ledger.reserve(
            "late-child".into(),
            &request,
            Some(&turn),
            None,
            WorkspaceAccess::Writable,
        );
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
    DatabaseTransaction, DbBackend, DbErr, EntityTrait, PaginatorTrait, QueryFilter, Set,
    Statement, TransactionTrait,
};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

use crate::acp::execution_identity::ExecutionIdentity;
use crate::acp::prompt_receipt::DelegationHandoffGuard;
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::db::entities::{
    conversation, delegation_task as task, delegation_workspace_lease as lease, room_run,
};
use crate::db::error::DbError;
use crate::group_chat::{authorize_room, delegation_workspace_wiki};
#[cfg(test)]
use crate::group_chat::lock_delegation_room;
use crate::models::AgentType;

use super::broker::{cap_completed_text, with_dispatch_note, COMPLETED_TEXT_CAP};
use super::types::{
    DelegationAssistant, DelegationOutcome, DelegationProgress, DelegationRequest,
    DelegationTaskReport, TaskStatus,
};
use super::workspace_lease::{
    self, parent_foreground_holder_id, AdmissionPolicy, DispatchReceipt, ForegroundLease,
    LeaseHolder, Workspace, WorkspaceAccess, DELEGATION, FOREGROUND, LAUNCHING, PRE_HANDOFF,
};

const ACTIVE: [&str; 3] = ["reserved", "running", "stopping"];
const ADMISSION_TIMEOUT: Duration = Duration::from_secs(5);
const ADMISSION_RETRY: Duration = Duration::from_millis(20);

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

    async fn require_active(
        &self,
        conn: &impl ConnectionTrait,
    ) -> Result<(crate::models::group_chat::GroupChatRoom, i64), AppCommandError> {
        let room = authorize_room(conn, &self.room_id).await?;
        let run = room_run::Entity::find_by_id((self.room_id.clone(), self.run_id.clone()))
            .one(conn)
            .await
            .map_err(db_error)?;
        match run.as_ref() {
            Some(run) if run.generation == self.generation && run.state == "active" => {
                Ok((room, run.round_no))
            }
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

#[derive(Clone)]
pub(super) struct ParentExecution {
    pub id: String,
    pub epoch: i64,
}

mod followup;
pub(crate) use followup::AUTH_RECOVERY_PROOF;
pub(super) use followup::{Followup, FollowupWindow};

pub(crate) struct DelegationLedger {
    pub conn: DatabaseConnection,
    data_dir: PathBuf,
    pub owner_id: String,
    // Held across the whole lifetime of this runtime, independently of ACP
    // handshakes, prompts and the SQLite pool. Never unlink these files: a
    // second opener must contend on the very same OS lock.
    owner_lease: OnceLock<Result<Arc<File>, AppCommandError>>,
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
    pub(super) workspace_path: PathBuf,
    pub(super) dispatch: Option<DispatchReceipt>,
    parent_execution: Option<ParentExecution>,
    pub(crate) expected_host_tools: Option<crate::acp::host_tools_policy::HostToolsPolicy>,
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
    // A handoff loads the source without sending a turn, reaps that process,
    // and then starts the clean window. Each process has its own release
    // proof while both share the durable reservation and cancellation fence.
    pub(super) async fn source_probe(&self) -> Result<Arc<DelegationAttempt>, AppCommandError> {
        let row = self.ledger.get(&self.id).await.map_err(db_error)?
            .filter(|row| row.status == "reserved" && row.attempt_epoch == self.epoch
                && row.owner_instance.as_deref() == Some(&self.ledger.owner_id) && row.stop_reason.is_none())
            .ok_or_else(|| AppCommandError::invalid_input("The handoff reservation is no longer active"))?;
        let probe = self.ledger.attempt(
            row, self.parent_execution.clone(), self.workspace_path.clone(),
            self.expected_host_tools,
        );
        if let Some(cancel) = self.spawn_canceled() { probe.bind_setup_cancel(cancel); }
        Ok(probe)
    }
    pub(super) fn bind_setup_cancel(&self, canceled: Arc<Mutex<bool>>) {
        let _ = self.setup_canceled.set(canceled);
    }

    pub(crate) fn spawn_canceled(&self) -> Option<Arc<Mutex<bool>>> {
        self.setup_canceled.get().cloned()
    }

    pub(crate) async fn group_chat_post_grant(
        &self,
        emitter: crate::web::event_bridge::EventEmitter,
    ) -> Result<Option<Arc<crate::group_chat::timeline::DelegationPostGrant>>, AppCommandError> {
        if self.room.is_none() {
            return Ok(None);
        }
        let task = self.ledger.get(&self.id).await.map_err(db_error)?;
        let Some(task) = task.filter(|row| row.attempt_epoch == self.epoch && is_active(row)) else {
            return Ok(None);
        };
        crate::group_chat::timeline::DelegationPostGrant::prepare(&self.ledger.conn, emitter, &task).await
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
        self.persist_execution(&encoded, true).await
    }

    pub(super) async fn arm_workspace(&self) -> Result<(), AppCommandError> {
        self.persist_execution(LAUNCHING, false).await
    }

    async fn persist_execution(
        &self,
        encoded: &str,
        captured: bool,
    ) -> Result<(), AppCommandError> {
        let tx = self.ledger.conn.begin().await.map_err(db_error)?;
        let mut update = task::Entity::update_many()
            .col_expr(
                task::Column::UpdatedAt,
                sea_orm::sea_query::Expr::value(now()),
            )
            .filter(task::Column::TaskId.eq(&self.id))
            .filter(task::Column::AttemptEpoch.eq(self.epoch))
            .filter(task::Column::Status.is_in(ACTIVE));
        if captured {
            update = update.col_expr(
                task::Column::ExecutionIdentityJson,
                sea_orm::sea_query::Expr::value(encoded),
            );
        } else {
            update = update.filter(task::Column::StopReason.is_null())
                .col_expr(task::Column::ExecutionIdentityJson, sea_orm::sea_query::Expr::value(None::<String>));
        }
        let written = update.exec(&tx).await.map_err(db_error)?;
        if written.rows_affected != 1 {
            return Err(AppCommandError::new(
                AppErrorCode::RoomStopping,
                "The delegation was canceled before recording its process",
            ));
        }
        lease::Entity::update_many()
            .col_expr(
                lease::Column::ProcessIdentityJson,
                sea_orm::sea_query::Expr::value(encoded),
            )
            .col_expr(
                lease::Column::HeartbeatAt,
                sea_orm::sea_query::Expr::value(now()),
            )
            .filter(lease::Column::HolderTaskId.eq(&self.id))
            .filter(lease::Column::OwnerInstance.eq(&self.ledger.owner_id))
            .filter(lease::Column::ReleasedAt.is_null())
            .exec(&tx)
            .await
            .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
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
        if let Some(room) = &self.room { room.require_active(&self.ledger.conn).await?; }
        let task = self.ledger.task_gate(&self.id).await?;
        if let Some(parent) = &self.parent_execution {
            self.ledger
                .check_room_parent(&self.ledger.conn, parent, self.room.as_ref())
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
            _task: Some(task),
            ..Default::default()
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
    fn holds_delegation_workspace_lease(&self) -> bool {
        true
    }

    async fn attempted(&self, _op_id: &str) -> Result<(), String> {
        Ok(())
    }

    async fn received(&self, _op_id: &str, _via: crate::acp::prompt_receipt::ReceiptVia) {}

    async fn room_handoff_fence(&self) -> Result<Option<DatabaseTransaction>, AppCommandError> {
        let Some(room) = &self.room else { return Ok(None); };
        let tx = crate::group_chat::room_run::begin_write(&self.ledger.conn, &room.room_id).await?;
        let result = async {
            room.require_active(&tx).await?;
            if let Some(parent) = &self.parent_execution {
                self.ledger.check_room_parent(&tx, parent, Some(room)).await?;
            }
            let task = task::Entity::find_by_id(self.id.clone()).one(&tx).await.map_err(db_error)?;
            if !task.is_some_and(|task| task.attempt_epoch == self.epoch && is_active(&task) && task.stop_reason.is_none()) {
                return Err(AppCommandError::new(AppErrorCode::RoomStopping, "The delegation was canceled"));
            }
            Ok::<_, AppCommandError>(())
        }.await;
        if let Err(error) = result {
            let _ = self.handoff_failure.set(error.clone());
            return Err(error);
        }
        Ok(Some(tx))
    }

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
    resume_failure_code: String,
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

    pub fn interrupted(row: &task::Model, failure: &DelegationOutcome) -> Self {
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
                resume_failure_code: match failure {
                    DelegationOutcome::Err { code, .. } => code.clone(),
                    DelegationOutcome::Ok(_) => unreachable!("an interrupted setup has a failure"),
                },
            }),
        }
    }
}

/// Keep workspace admission ordered before the room's SQLite write slot.
pub(crate) struct ForegroundAdmission {
    workspace: Workspace,
    _gates: (File, Option<File>),
}

pub(crate) const OWNER_DIR: &str = "delegation-owners";

pub(crate) fn lock_new_owner(data_dir: &Path, owner_id: &str) -> std::io::Result<File> {
    let dir = data_dir.join(OWNER_DIR);
    std::fs::create_dir_all(&dir)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(dir.join(owner_id))?;
    file.lock()?;
    Ok(file)
}

pub(crate) fn try_lock_owner_file(path: &Path) -> std::io::Result<Option<File>> {
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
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

    pub(crate) fn with_database_owner(mut self, owner: &crate::db::DatabaseOwner) -> Self {
        self.owner_id = owner.id.clone();
        self.owner_lease = OnceLock::from(Ok(owner.lock.clone()));
        self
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
        self.data_dir.join(OWNER_DIR)
    }

    fn ensure_owner(&self) -> Result<(), AppCommandError> {
        let result = self.owner_lease.get_or_init(|| {
            lock_new_owner(&self.data_dir, &self.owner_id)
                .map(Arc::new)
                .map_err(AppCommandError::io)
        });
        result.as_ref().map(|_| ()).map_err(Clone::clone)
    }

    pub(crate) fn ensure_room_owner(&self) -> Result<(), AppCommandError> {
        self.ensure_owner()
    }

    pub(crate) fn has_other_owner(&self) -> bool {
        let Ok(entries) = std::fs::read_dir(self.owner_dir()) else { return false; };
        entries.flatten().any(|entry| {
            let name = entry.file_name();
            name.to_str().is_some_and(|name| {
                name != self.owner_id && uuid::Uuid::parse_str(name).is_ok()
                    && matches!(self.try_owner_lock(Some(name)), Ok(None))
            })
        })
    }

    pub(crate) async fn recover_room_foreground_leases(&self) -> Result<(), AppCommandError> {
        self.reconcile_foreground_leases().await
    }

    async fn task_gate(&self, task_id: &str) -> Result<File, AppCommandError> {
        if uuid::Uuid::parse_str(task_id).is_err() {
            return Err(AppCommandError::invalid_input(
                "Invalid delegation task identifier",
            ));
        }
        self.lock_gate("delegation-handoffs", task_id, Instant::now() + ADMISSION_TIMEOUT)
            .await
    }

    async fn workspace_gate(&self, deadline: Instant) -> Result<File, AppCommandError> {
        self.lock_gate("delegation-owners", ".workspace-admission", deadline)
            .await
    }

    async fn lock_gate(&self, directory: &str, name: &str, deadline: Instant) -> Result<File, AppCommandError> {
        let dir = self.data_dir.join(directory);
        std::fs::create_dir_all(&dir).map_err(AppCommandError::io)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join(name))
            .map_err(AppCommandError::io)?;
        while Instant::now() < deadline {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) => {
                    tokio::time::sleep_until((Instant::now() + ADMISSION_RETRY).min(deadline)).await;
                }
                Err(TryLockError::Error(error)) => return Err(AppCommandError::io(error)),
            }
        }
        Err(AppCommandError::from(DbError::RoomLockTimeout)
            .with_detail("Timed out waiting for delegation admission"))
    }

    pub fn try_owner_lock(&self, owner: Option<&str>) -> Result<Option<File>, AppCommandError> {
        let Some(owner) = owner.filter(|id| uuid::Uuid::parse_str(id).is_ok()) else {
            return Ok(None);
        };
        if owner == self.owner_id {
            return Ok(None);
        }
        // Absence is not proof that a runtime has released its lease.
        match try_lock_owner_file(&self.owner_dir().join(owner)) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            result => result.map_err(AppCommandError::io),
        }
    }

    pub async fn get(&self, id: &str) -> Result<Option<task::Model>, DbErr> {
        task::Entity::find_by_id(id).one(&self.conn).await
    }

    async fn parent_scope(
        &self,
        conn: &impl ConnectionTrait,
        parent_conversation_id: i32,
        current_room: Option<&DelegationRoom>,
    ) -> Result<(Option<DelegationRoom>, Option<task::Model>), AppCommandError> {
        let parent = conversation::Entity::find_by_id(parent_conversation_id)
            .filter(conversation::Column::DeletedAt.is_null())
            .one(conn)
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
            let is_direct = conn.query_one(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "SELECT 1 FROM room_delivery_receipt d JOIN room_member_session b ON b.binding_id=d.binding_id
                 WHERE d.room_id=? AND d.run_id=? AND b.conversation_id=? AND d.origin <> 'lead' LIMIT 1",
                [room_id.into(), current.run_id.as_str().into(), parent_conversation_id.into()],
            )).await.map_err(db_error)?.is_some();
            let roster = authorize_room(conn, room_id).await?;
            let member_binding = conn.query_one(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "SELECT 1 FROM room_member_session WHERE room_id=? AND conversation_id=?
                 AND member_id<>? AND retired_at IS NULL LIMIT 1",
                [room_id.into(), parent_conversation_id.into(), roster.lead.id.into()],
            )).await.map_err(db_error)?.is_some();
            if is_direct || member_binding {
                return Err(AppCommandError::new(AppErrorCode::MentionDisabled, "Direct group chat turns cannot delegate to other members"));
            }
            return Ok((Some(current.clone()), None));
        }
        if parent.kind != conversation::ConversationKind::Delegate {
            return Ok((None, None));
        }
        // A continuation keeps the conversation's immutable original audit link.
        // Its active claim identifies the actual parent of a nested delegation.
        if let Some(row) = task::Entity::find().from_raw_sql(Statement::from_sql_and_values(DbBackend::Sqlite,
            "SELECT t.* FROM delegation_child_claim c JOIN delegation_task t
             ON t.task_id=c.task_id AND t.attempt_epoch=c.attempt_epoch
             WHERE c.child_conversation_id=? AND t.child_conversation_id=c.child_conversation_id
               AND t.status='running' AND t.released_at IS NULL",
            [parent_conversation_id.into()])).one(conn).await.map_err(db_error)? {
            Self::reject_group_member_delegation(conn, &row).await?;
            return Ok((DelegationRoom::from_row(&row), Some(row)));
        }
        let old_task_id = parent.delegation_call_id.as_deref();
        if let Some(task_id) = old_task_id {
            if let Some(row) = task::Entity::find_by_id(task_id)
                .one(conn)
                .await
                .map_err(db_error)?
            {
                if row.child_conversation_id == Some(parent_conversation_id) {
                    Self::reject_group_member_delegation(conn, &row).await?;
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
        if conn.query_one(ancestor).await.map_err(db_error)?.is_some() {
            return Err(AppCommandError::new(
                AppErrorCode::GroupChatSessionChanged,
                "The historical delegation has no active group chat round",
            ));
        }
        Ok((None, None))
    }

    async fn reject_group_member_delegation(
        conn: &impl ConnectionTrait,
        task: &task::Model,
    ) -> Result<(), AppCommandError> {
        if let Some(room_id) = &task.room_id {
            let room = authorize_room(conn, room_id).await?;
            if room.mode == crate::models::group_chat::GroupChatMode::Group {
                return Err(AppCommandError::new(
                    AppErrorCode::MentionDisabled,
                    "Group chat members can request other members only through a structured post",
                ));
            }
        }
        Ok(())
    }

    async fn check_room_parent(
        &self,
        conn: &impl ConnectionTrait,
        parent: &ParentExecution,
        room: Option<&DelegationRoom>,
    ) -> Result<(), AppCommandError> {
        let row = task::Entity::find_by_id(&parent.id)
            .one(conn)
            .await
            .map_err(db_error)?;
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
        conn: &impl ConnectionTrait,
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
        self.check_room_parent(conn, &parent, Some(room)).await?;
        Ok(Some(parent))
    }

    async fn workspace_wiki(
        &self,
        room_id: Option<&str>,
    ) -> Result<Option<PathBuf>, AppCommandError> {
        match room_id {
            Some(room_id) => delegation_workspace_wiki(&self.conn, &self.data_dir, room_id)
                .await
                .map(Some),
            None => Ok(None),
        }
    }

    async fn lock_workspace_and_room(
        &self,
        room_id: Option<&str>,
        expected_wiki: Option<&Path>,
    ) -> Result<(File, Option<File>), AppCommandError> {
        let deadline = Instant::now() + ADMISSION_TIMEOUT;
        let Some(room_id) = room_id else {
            return Ok((self.workspace_gate(deadline).await?, None));
        };
        let workspace = self.workspace_gate(deadline).await?;
        let wiki = delegation_workspace_wiki(&self.conn, &self.data_dir, room_id).await?;
        if Some(wiki.as_path()) != expected_wiki {
            return Err(DbError::GroupChatSessionChanged.into());
        }
        Ok((workspace, None))
    }

    fn occupied_slots(parent_id: i32) -> sea_orm::Select<task::Entity> {
        task::Entity::find()
            .filter(task::Column::ParentConversationId.eq(parent_id))
            .filter(task::Column::ReleasedAt.is_null())
            .filter(
                Condition::any()
                    .add(task::Column::Status.is_in(["reserved", "running", "stopping"]))
                    // A terminal result can be visible while its ACP driver
                    // is still stopping. Historical imports have no owner.
                    .add(task::Column::OwnerInstance.is_not_null()),
            )
    }

    async fn require_slot(
        tx: &DatabaseTransaction,
        parent_id: i32,
        agent_type: &str,
        policy: &AdmissionPolicy,
    ) -> Result<(), AppCommandError> {
        let occupied = Self::occupied_slots(parent_id);
        if occupied.clone().count(tx).await.map_err(db_error)? >= u64::from(policy.max_parallel) {
            return Err(DbError::ParentAtCapacity.into());
        }
        if !policy.allow_same_agent
            && occupied
                .filter(task::Column::AgentType.eq(agent_type))
                .one(tx)
                .await
                .map_err(db_error)?
                .is_some()
        {
            let mut error = AppCommandError::from(DbError::ParentAtCapacity);
            error.data = Some(Box::new(serde_json::json!({
                "reason": "same_agent_already_running",
                "agent_type": agent_type,
            })));
            return Err(error);
        }
        Ok(())
    }

    async fn charge_budget(
        tx: &DatabaseTransaction,
        parent_id: i32,
        scope_id: &str,
        limit: u32,
        now: &str,
    ) -> Result<(), AppCommandError> {
        let result = tx
            .execute(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO delegation_parent_budget
               (parent_conversation_id, parent_scope_id, budget_used, budget_limit, updated_at)
             VALUES (?, ?, 1, ?, ?)
             ON CONFLICT (parent_conversation_id, parent_scope_id) DO UPDATE
             SET budget_used = budget_used + 1, updated_at = excluded.updated_at
             WHERE budget_used < budget_limit",
                [
                    parent_id.into(),
                    scope_id.into(),
                    i64::from(limit).into(),
                    now.into(),
                ],
            ))
            .await
            .map_err(db_error)?;
        if result.rows_affected() == 0 {
            return Err(DbError::ParentBudgetExhausted.into());
        }
        Ok(())
    }

    fn with_dispatch_error(
        mut error: AppCommandError,
        receipt: &DispatchReceipt,
    ) -> AppCommandError {
        let data = error.data.get_or_insert_with(|| Box::new(serde_json::json!({})));
        data["dispatch"] = serde_json::json!(receipt);
        error
    }

    async fn insert_workspace(
        &self,
        tx: &DatabaseTransaction,
        workspace: &Workspace,
        task_id: &str,
        access: WorkspaceAccess,
        now: &str,
    ) -> Result<(), AppCommandError> {
        workspace
            .insert(
                tx,
                &LeaseHolder {
                    kind: DELEGATION,
                    id: task_id,
                    group_id: &uuid::Uuid::new_v4().to_string(),
                    owner: &self.owner_id,
                    process_identity_json: None,
                },
                access,
                now,
            )
            .await
            .map_err(db_error)
    }

    pub(crate) async fn prepare_foreground(
        &self,
        path: PathBuf,
        room_id: Option<&str>,
    ) -> Result<ForegroundAdmission, AppCommandError> {
        self.ensure_owner()?;
        let wiki = self.workspace_wiki(room_id).await?;
        let workspace = Workspace::resolve(path, wiki.clone()).await?;
        self.reconcile_admission(&workspace, None, WorkspaceAccess::Writable).await?;
        let gates = self.lock_workspace_and_room(room_id, wiki.as_deref()).await?;
        Ok(ForegroundAdmission { workspace, _gates: gates })
    }

    pub(crate) async fn reserve_foreground_in(
        self: &Arc<Self>,
        tx: &DatabaseTransaction,
        admission: &ForegroundAdmission,
        turn_id: String,
        pid: Arc<AtomicU32>,
    ) -> Result<ForegroundLease, AppCommandError> {
        let workspace = &admission.workspace;
        workspace.admit(tx, WorkspaceAccess::Writable, None).await?;
        let group_id = uuid::Uuid::new_v4().to_string();
        workspace
            .insert(
                tx,
                &LeaseHolder {
                    kind: FOREGROUND,
                    id: &turn_id,
                    group_id: &group_id,
                    owner: &self.owner_id,
                    process_identity_json: Some(PRE_HANDOFF),
                },
                WorkspaceAccess::Writable,
                &now(),
            )
            .await
            .map_err(db_error)?;
        Ok(ForegroundLease::new(self.clone(), turn_id, group_id, pid, false))
    }

    pub(crate) async fn reserve_foreground(
        self: &Arc<Self>,
        path: PathBuf,
        room_id: Option<&str>,
        turn_id: String,
        pid: Arc<AtomicU32>,
    ) -> Result<ForegroundLease, AppCommandError> {
        let admission = self.prepare_foreground(path, room_id).await?;
        let tx = workspace_lease::begin_write(&self.conn).await?;
        if let Some(room_id) = room_id {
            authorize_room(&tx, room_id).await?;
        }
        let guard = self.reserve_foreground_in(&tx, &admission, turn_id, pid).await?;
        tx.commit().await.map_err(db_error)?;
        Ok(guard)
    }

    async fn reconcile_admission(
        &self,
        workspace: &Workspace,
        parent_id: Option<i32>,
        access: WorkspaceAccess,
    ) -> Result<(), AppCommandError> {
        // Process probes and OS locks are deliberately outside the writer.
        // Admission rechecks every predicate inside the writer afterward.
        self.reconcile_unleased_tasks(workspace, access).await?;
        let mut tasks = std::collections::HashSet::new();
        let mut foreground = std::collections::HashSet::new();
        for row in workspace.overlaps(&self.conn).await.map_err(db_error)? {
            if row.owner_instance == self.owner_id {
                continue;
            }
            if let Some(id) = row.holder_task_id {
                tasks.insert(id);
            } else if let Some(group) = row.lease_group_id.as_ref() {
                if foreground.insert(group.clone()) {
                    self.reconcile_foreground(&row).await?;
                }
            }
        }
        if let Some(parent_id) = parent_id {
            for row in Self::occupied_slots(parent_id)
                .filter(task::Column::OwnerInstance.ne(&self.owner_id))
                .all(&self.conn)
                .await
                .map_err(db_error)?
            {
                tasks.remove(&row.task_id);
                self.recover_orphan(&row).await?;
            }
        }
        for id in tasks {
            if let Some(row) = self.get(&id).await.map_err(db_error)? {
                self.recover_orphan(&row).await?;
            }
        }
        Ok(())
    }

    pub(super) async fn reconcile_foreground_leases(&self) -> Result<(), AppCommandError> {
        let mut groups = std::collections::HashSet::new();
        for row in lease::Entity::find()
            .filter(lease::Column::HolderKind.eq(FOREGROUND))
            .filter(lease::Column::OwnerInstance.ne(&self.owner_id))
            .filter(lease::Column::ReleasedAt.is_null())
            .all(&self.conn)
            .await
            .map_err(db_error)?
        {
            if row
                .lease_group_id
                .as_ref()
                .is_some_and(|group| groups.insert(group.clone()))
            {
                self.reconcile_foreground(&row).await?;
            }
        }
        Ok(())
    }

    async fn reconcile_foreground(&self, row: &lease::Model) -> Result<(), AppCommandError> {
        let Some(_owner) = self.try_owner_lock(Some(&row.owner_instance))? else {
            return Ok(());
        };
        let Some(current) = lease::Entity::find_by_id(row.lease_id)
            .filter(lease::Column::ReleasedAt.is_null())
            .one(&self.conn)
            .await
            .map_err(db_error)?
        else {
            return Ok(());
        };
        if let Some(group) = current.lease_group_id {
            // A dead adapter PID establishes neither that all its descendants
            // exited nor that they lost write access. An unconfirmed relay
            // keeps its lease unless the turn already proved a safe outcome.
            let member_execution_unconfirmed = self.conn.query_one(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "SELECT 1 FROM room_delivery_receipt d
                 JOIN delegation_workspace_lease l ON l.lease_id=d.lease_ref AND l.fence=d.lease_fence
                 WHERE l.lease_group_id=? AND l.owner_instance=? AND d.origin='member_mention'
                   AND d.status NOT IN ('queued','reserved','canceled_policy','not_sent','completed','rejected')
                    AND NOT (d.status IN ('canceled','failed') AND d.confirmed_at IS NOT NULL
                             AND COALESCE(d.reason_code, '') NOT IN ('blind_deadline','auth_required','rejected'))
                 LIMIT 1",
                [group.as_str().into(), row.owner_instance.as_str().into()],
            )).await.map_err(db_error)?.is_some();
            if member_execution_unconfirmed {
                return Ok(());
            }
            let released = match current.process_identity_json.as_deref() {
                None | Some(PRE_HANDOFF) => true,
                Some(identity) => process_released(identity, &row.holder_id).await,
            };
            if released {
                self.release_foreground(&group, &row.owner_instance)
                    .await
                    .map_err(db_error)?;
            }
        }
        Ok(())
    }

    pub(super) async fn release_foreground(
        &self,
        group: &str,
        owner: &str,
    ) -> Result<(), DbErr> {
        // A canceled first-link update may already have changed holder_id.
        // The immutable lease group still owns every row for that prompt.
        lease::Entity::update_many()
            .col_expr(
                lease::Column::ReleasedAt,
                sea_orm::sea_query::Expr::value(now()),
            )
            .filter(lease::Column::LeaseGroupId.eq(group))
            .filter(lease::Column::HolderKind.eq(FOREGROUND))
            .filter(lease::Column::OwnerInstance.eq(owner))
            .filter(lease::Column::ReleasedAt.is_null())
            .exec(&self.conn)
            .await?;
        Ok(())
    }

    fn active_task_leases(task_id: &str) -> sea_orm::Select<lease::Entity> {
        lease::Entity::find()
            .filter(lease::Column::HolderTaskId.eq(task_id))
            .filter(lease::Column::ReleasedAt.is_null())
    }

    async fn legacy_workspace(&self, row: &task::Model) -> Option<Workspace> {
        let path = PathBuf::from(row.workspace_key.as_deref()?);
        if !path.is_absolute() {
            return None;
        }
        let wiki = self.workspace_wiki(row.room_id.as_deref()).await.ok().flatten();
        if let Some(wiki) = wiki {
            if let Ok(workspace) = Workspace::resolve(path.clone(), Some(wiki)).await {
                return Some(workspace);
            }
        }
        // A removed room or Wiki does not make the driver's checkout safe.
        Workspace::resolve(path, None).await.ok()
    }

    async fn reconcile_unleased_tasks(
        &self,
        workspace: &Workspace,
        access: WorkspaceAccess,
    ) -> Result<(), AppCommandError> {
        // Stage 6 tasks without workspace rows cannot be found through overlaps
        // or through a different parent's occupied slots. Startup recovery can
        // also still be running when the first prompt arrives.
        let legacy = task::Entity::find()
            .from_raw_sql(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "SELECT t.* FROM delegation_task t
                 WHERE t.released_at IS NULL AND t.owner_instance <> ?
                   AND t.execution_identity_json IS NOT NULL AND t.workspace_key IS NOT NULL
                   AND NOT EXISTS (SELECT 1 FROM delegation_workspace_lease l
                       WHERE l.holder_task_id = t.task_id AND l.released_at IS NULL)",
                [self.owner_id.as_str().into()],
            ))
            .all(&self.conn)
            .await
            .map_err(db_error)?;
        for row in legacy {
            if self.recover_orphan(&row).await?.is_some_and(|task| task.released_at.is_some())
                || Self::active_task_leases(&row.task_id)
                    .one(&self.conn)
                    .await
                    .map_err(db_error)?
                    .is_some()
            {
                continue;
            }
            // Another recovery may still be probing the owner, or two legacy
            // writers may share a key that only one can backfill at a time.
            let legacy_workspace = self.legacy_workspace(&row).await;
            if let Some(error) =
                workspace.unleased_task_conflict(legacy_workspace.as_ref(), access, &row.task_id)
            {
                return Err(error);
            }
        }
        Ok(())
    }

    async fn backfill_orphan_workspace(
        &self,
        row: &task::Model,
        identity: &str,
    ) -> Result<(), AppCommandError> {
        let (Some(owner), Some(workspace)) =
            (row.owner_instance.as_deref(), self.legacy_workspace(row).await)
        else {
            return Ok(());
        };
        let tx = workspace_lease::begin_write(&self.conn).await?;
        let current = task::Entity::find_by_id(&row.task_id)
            .filter(task::Column::AttemptEpoch.eq(row.attempt_epoch))
            .filter(task::Column::OwnerInstance.eq(owner))
            .filter(task::Column::ReleasedAt.is_null())
            .one(&tx)
            .await
            .map_err(db_error)?;
        if current.is_some()
            && Self::active_task_leases(&row.task_id)
                .one(&tx)
                .await
                .map_err(db_error)?
                .is_none()
        {
            let overlaps = workspace.overlaps(&tx).await.map_err(db_error)?;
            let writer_exists = workspace.lease_keys().any(|key| {
                overlaps.iter().any(|lease| {
                    lease.workspace_key == key && lease.holder_kind == DELEGATION && lease.mode == "write"
                })
            });
            if !writer_exists {
                workspace.insert(
                    &tx,
                    &LeaseHolder {
                        kind: DELEGATION,
                        id: &row.task_id,
                        group_id: &uuid::Uuid::new_v4().to_string(),
                        owner,
                        process_identity_json: Some(identity),
                    },
                    WorkspaceAccess::Writable,
                    &now(),
                ).await.map_err(db_error)?;
            }
        }
        tx.commit().await.map_err(db_error)
    }

    pub(super) async fn recover_orphan(
        &self,
        row: &task::Model,
    ) -> Result<Option<task::Model>, AppCommandError> {
        if row.released_at.is_some() {
            return Ok(None);
        }
        let Some(_owner) = self.try_owner_lock(row.owner_instance.as_deref())? else {
            return Ok(None);
        };
        // Repeat the read after proving the owner is gone. It may have
        // published a new process identity between the snapshot and the lock.
        let Some(current) = self.get(&row.task_id).await.map_err(db_error)? else {
            return Ok(None);
        };
        if current.owner_instance != row.owner_instance
            || current.attempt_epoch != row.attempt_epoch
            || current.released_at.is_some()
        {
            return Ok(Some(current));
        }
        let active_lease = Self::active_task_leases(&current.task_id)
            .one(&self.conn)
            .await
            .map_err(db_error)?;
        let execution = active_lease
            .as_ref()
            .and_then(|lease| lease.process_identity_json.as_deref())
            .or(current.execution_identity_json.as_deref());
        // NULL on a new delegation lease means the durable spawn gate never
        // opened. LAUNCHING means we cannot know whether the driver started.
        if let Some(identity) = execution {
            if !process_released(identity, &row.task_id).await {
                if active_lease.is_none() {
                    self.backfill_orphan_workspace(&current, identity).await?;
                }
                return Ok(None);
            }
        } else if current.status == "running" || current.started_at.is_some() && active_lease.is_some() {
            return Ok(None);
        }
        if is_active(&current) {
            let outcome = Terminal::canceled("runtime_interrupted", current.child_conversation_id);
            self.finish(&current.task_id, current.attempt_epoch, &outcome)
                .await
                .map_err(db_error)?;
        }
        self.release(&current.task_id, current.attempt_epoch)
            .await
            .map_err(db_error)?;
        self.get(&current.task_id).await.map_err(db_error)
    }

    #[cfg(test)]
    pub(super) async fn reserve(
        self: &Arc<Self>,
        id: String,
        req: &DelegationRequest,
        turn: Option<&ParentTurn>,
        parent_execution: Option<ParentExecution>,
        access: WorkspaceAccess,
    ) -> Result<Reservation, AppCommandError> {
        self.reserve_with_followup(id, req, turn, parent_execution, access, None, None).await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn reserve_with_followup(
        self: &Arc<Self>,
        id: String,
        req: &DelegationRequest,
        turn: Option<&ParentTurn>,
        parent_execution: Option<ParentExecution>,
        access: WorkspaceAccess,
        followup: Option<&Followup>,
        launch: Option<(&serde_json::Value, crate::acp::host_tools_policy::HostToolsPolicy)>,
    ) -> Result<Reservation, AppCommandError> {
        let turn_key = turn
            .filter(|turn| turn.conversation_id == req.parent_conversation_id)
            .and_then(|turn| turn.key.as_deref())
            .ok_or_else(|| {
                AppCommandError::invalid_input("The parent has no active delegation turn")
            })?;
        self.ensure_owner()?;
        let current_room = turn.and_then(|turn| turn.room.as_ref());
        let (room, _) = self
            .parent_scope(&self.conn, req.parent_conversation_id, current_room)
            .await?;
        let wiki = self
            .workspace_wiki(room.as_ref().map(|room| room.room_id.as_str()))
            .await?;
        let cwd = crate::acp::connection::resolve_working_dir(req.working_dir.as_deref());
        let workspace = Workspace::resolve(cwd, wiki.clone()).await;
        if let Ok(workspace) = &workspace {
            self.reconcile_admission(workspace, Some(req.parent_conversation_id), access)
                .await?;
        }
        let mut task_spec = serde_json::json!({
            "agent_type": req.agent_type,
            "task": req.task,
            "working_dir": req.working_dir,
            "requested_working_dir": req.requested_working_dir,
            "assistant": req.assistant,
        });
        // Keep existing hashes for requests that did not declare read-only.
        if access != WorkspaceAccess::Writable {
            task_spec["declared_read_only"] = true.into();
        }
        let original_hash_input = task_spec.to_string();
        if let Some((options, host_tools)) = launch {
            task_spec["launch_options"] = options.clone();
            task_spec["attempt_host_tools_policies"] =
                serde_json::json!({ "1": host_tools.snapshot_key() });
        }
        let task_spec_json = task_spec.to_string();
        let request_id = followup.map(|f| f.request_id.clone()).or_else(|| req.external_handle.clone());
        let request_hash = request_id
            .as_ref()
            .map(|_| followup.map_or_else(|| format!("{:x}", Sha256::digest(original_hash_input.as_bytes())), |f| f.request_hash.clone()));
        let (_workspace_gate, _room_gate) = self
            .lock_workspace_and_room(
                room.as_ref().map(|room| room.room_id.as_str()),
                wiki.as_deref(),
            )
            .await?;
        let tx = workspace_lease::begin_write(&self.conn).await?;
        followup::require_enabled(&tx, followup.is_some()).await?;
        let (latest_room, parent_task) = self
            .parent_scope(&tx, req.parent_conversation_id, current_room)
            .await?;
        if latest_room != room {
            return Err(AppCommandError::new(
                AppErrorCode::GroupChatSessionChanged,
                "The delegation's parent room changed",
            ));
        }
        if let Some(request_id) = &request_id {
            if let Some(row) = task::Entity::find()
                .filter(task::Column::ParentConversationId.eq(req.parent_conversation_id))
                .filter(task::Column::RequestId.eq(request_id))
                .one(&tx)
                .await
                .map_err(db_error)?
            {
                let same_scope = if followup.is_some() {
                    DelegationRoom::from_row(&row) == latest_room
                        && row.parent_task_id.as_deref() == parent_task.as_ref().map(|p| p.task_id.as_str())
                } else {
                    row.parent_turn_key == turn_key
                };
                if row.request_hash == request_hash && same_scope {
                    tx.commit().await.map_err(db_error)?;
                    return Ok(Reservation::Existing(Box::new(row)));
                }
                return Err(AppCommandError::new(
                    AppErrorCode::IdempotencyConflict,
                    "This delegation request id already belongs to a different call",
                ));
            }
        }
        let agent = req.agent_type.as_wire().into_owned();
        let member_id = if let Some(room) = &room {
            let (roster, round_no) = room.require_active(&tx).await?;
            crate::group_chat::timeline::resolve_delegation_member(
                &roster,
                round_no,
                &agent,
                &req.task,
                req.assistant
                    .as_ref()
                    .map(|assistant| assistant.name.as_str()),
            )
            .map(|member| member.id.clone())
        } else {
            None
        };
        let mut root_task_id = parent_task
            .as_ref()
            .map_or_else(|| id.clone(), |parent| parent.root_task_id.clone());
        let parent_task_id = parent_task.map(|parent| parent.task_id);
        let parent_execution = self
            .validate_room_parent(
                &tx,
                room.as_ref(),
                parent_task_id.as_deref(),
                parent_execution,
            )
            .await?;
        let policy = AdmissionPolicy::load(&tx).await?;
        let workspace = workspace?;
        let auth_scope = serde_json::json!({
            "parent_conversation_id": req.parent_conversation_id,
            "room_id": room.as_ref().map(|room| &room.room_id),
            "run_id": room.as_ref().map(|room| &room.run_id),
            "member_id": member_id,
        }).to_string();
        if let Some(followup) = followup {
            followup.authorize(&tx, req, &workspace, room.as_ref(), parent_task_id.as_deref(), &auth_scope).await?;
            root_task_id.clone_from(&followup.source.root_task_id);
        }
        let dispatch = policy.receipt(access, &id);
        let expected_holder_id = parent_foreground_holder_id(req.parent_conversation_id, turn_key);
        workspace
            .admit(
                &tx,
                access,
                expected_holder_id
                    .as_deref()
                    .map(|id| (self.owner_id.as_str(), id)),
            )
            .await
            .map_err(|error| Self::with_dispatch_error(error, &dispatch))?;
        Self::require_slot(&tx, req.parent_conversation_id, &agent, &policy)
            .await
            .map_err(|error| Self::with_dispatch_error(error, &dispatch))?;
        let scope = room.as_ref().map_or(turn_key, |room| &room.run_id);
        let now = now();
        Self::charge_budget(
            &tx,
            req.parent_conversation_id,
            scope,
            policy.budget_limit,
            &now,
        )
        .await
            .map_err(|error| Self::with_dispatch_error(error, &dispatch))?;
        let row = task::ActiveModel {
            task_id: Set(id.clone()),
            parent_conversation_id: Set(req.parent_conversation_id),
            parent_turn_key: Set(turn_key.to_string()),
            parent_tool_use_id: Set(Some(req.parent_tool_use_id.clone())),
            agent_type: Set(agent),
            assistant_snapshot: Set(req
                .assistant
                .as_ref()
                .and_then(|a| serde_json::to_string(a).ok())),
            room_id: Set(room.as_ref().map(|room| room.room_id.clone())),
            run_id: Set(room.as_ref().map(|room| room.run_id.clone())),
            generation: Set(room.as_ref().map(|room| room.generation)),
            workspace_key: Set(Some(workspace.key().to_owned())),
            root_task_id: Set(root_task_id),
            relation: Set(followup.map_or("start", |f| f.kind.relation()).into()),
            previous_task_id: Set(followup.map(|f| f.source.task_id.clone())),
            retry_of: Set(followup.filter(|f| f.kind == super::types::FollowupKind::Retry).map(|f| f.source.task_id.clone())),
            status: Set("reserved".into()),
            request_id: Set(request_id),
            request_hash: Set(request_hash),
            created_at: Set(now.clone()),
            updated_at: Set(now.clone()),
            parent_scope_id: Set(Some(scope.to_owned())),
            task_spec_json: Set(Some(task_spec_json)),
            auth_scope_json: Set(Some(auth_scope)),
            parent_task_id: Set(parent_task_id),
            owner_instance: Set(Some(self.owner_id.clone())),
            requested_mode: Set(Some(dispatch.requested_mode.clone())),
            effective_mode: Set(Some(dispatch.effective_mode.clone())),
            downgrade_reason: Set(dispatch.reason.clone()),
            ..Default::default()
        }
        .insert(&tx)
        .await
        .map_err(db_error)?;
        if let Some(followup) = followup {
            if let Some(child_id) = followup.window.source_child() {
                followup::claim_child(&tx, child_id, &id, row.attempt_epoch).await?;
            }
        }
        self.insert_workspace(&tx, &workspace, &id, access, &now)
            .await?;
        tx.commit().await.map_err(db_error)?;
        dispatch.log_downgrade(workspace.key());
        Ok(Reservation::New(self.attempt(
            row,
            parent_execution,
            workspace.path,
            launch.map(|(_, policy)| policy),
        )))
    }

    pub(super) async fn resume(
        self: &Arc<Self>,
        row: &task::Model,
        turn: Option<&ParentTurn>,
        parent_execution: Option<ParentExecution>,
        working_dir: PathBuf,
        access: WorkspaceAccess,
        host_tools: crate::acp::host_tools_policy::HostToolsPolicy,
    ) -> Result<Option<Arc<DelegationAttempt>>, AppCommandError> {
        self.ensure_owner()?;
        let room = DelegationRoom::from_row(row);
        let room_id = room.as_ref().map(|room| room.room_id.as_str());
        let wiki = self.workspace_wiki(room_id).await?;
        let workspace = Workspace::resolve(working_dir, wiki.clone()).await?;
        if row.workspace_key.as_deref().is_some_and(|key| key != workspace.key()) {
            return Err(AppCommandError::permission_denied("The interrupted child's workspace changed"));
        }
        self.reconcile_admission(&workspace, Some(row.parent_conversation_id), access)
            .await?;
        let (_workspace_gate, _room_gate) =
            self.lock_workspace_and_room(room_id, wiki.as_deref()).await?;
        let tx = workspace_lease::begin_write(&self.conn).await?;
        followup::require_enabled(&tx, false).await?;
        let (current_room, parent_task) = self.parent_scope(&tx, row.parent_conversation_id, turn.and_then(|t| t.room.as_ref())).await?;
        if current_room != room || row.parent_task_id.as_deref() != parent_task.as_ref().map(|parent| parent.task_id.as_str()) {
            return Err(AppCommandError::permission_denied("The original delegation scope has changed"));
        }
        if let Some(room) = &room {
            room.require_active(&tx).await?;
        }
        let parent_execution = self
            .validate_room_parent(
                &tx,
                room.as_ref(),
                row.parent_task_id.as_deref(),
                parent_execution,
            )
            .await?;
        let policy = AdmissionPolicy::load(&tx).await?;
        let dispatch = policy.receipt(access, &row.task_id);
        let expected_holder_id = turn
            .filter(|turn| turn.conversation_id == row.parent_conversation_id)
            .and_then(|turn| turn.key.as_deref())
            .and_then(|key| parent_foreground_holder_id(row.parent_conversation_id, key));
        workspace
            .admit(
                &tx,
                access,
                expected_holder_id
                    .as_deref()
                    .map(|id| (self.owner_id.as_str(), id)),
            )
            .await
            .map_err(|error| Self::with_dispatch_error(error, &dispatch))?;
        Self::require_slot(&tx, row.parent_conversation_id, &row.agent_type, &policy)
            .await
            .map_err(|error| Self::with_dispatch_error(error, &dispatch))?;
        let now = now();
        let statement = Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE delegation_task SET attempt_epoch = attempt_epoch + 1, status = 'reserved',
               owner_instance = ?, stop_reason = NULL, error_code = NULL, error_message = NULL,
               child_turn_key = NULL, result_text = NULL, result_state = 'pending',
               result_bytes = NULL, truncated = 0, result_progress_json = NULL,
               started_at = NULL, finished_at = NULL, released_at = NULL,
               execution_identity_json = NULL, updated_at = ?, workspace_key = ?,
                requested_mode = ?, effective_mode = ?, downgrade_reason = ?,
                task_spec_json = json_patch(
                    CASE WHEN json_valid(task_spec_json) THEN task_spec_json ELSE '{}' END,
                    json_object('attempt_host_tools_policies', json_object(?, ?))
                )
             WHERE task_id = ? AND attempt_epoch = ? AND status = 'canceled'
               AND released_at IS NOT NULL
               AND error_code = 'canceled' AND result_state <> 'legacy_missing' RETURNING *",
            [
                self.owner_id.clone().into(),
                now.clone().into(),
                workspace.key().into(),
                dispatch.requested_mode.into(),
                dispatch.effective_mode.into(),
                dispatch.reason.into(),
                 (row.attempt_epoch + 1).to_string().into(),
                 host_tools.snapshot_key().into(),
                row.task_id.clone().into(),
                row.attempt_epoch.into(),
            ],
        );
        let row = task::Entity::find()
            .from_raw_sql(statement)
            .one(&tx)
            .await
            .map_err(db_error)?;
        if let Some(row) = &row {
            let child = row.child_conversation_id.ok_or_else(|| AppCommandError::invalid_input("The interrupted delegation has no child conversation"))?;
            followup::claim_child(&tx, child, &row.task_id, row.attempt_epoch).await?;
            // Resume revives the same task. Reacquire a slot and workspace
            // fence without charging the new-task budget again.
            self.insert_workspace(&tx, &workspace, &row.task_id, access, &now)
                .await?;
        }
        tx.commit().await.map_err(db_error)?;
        Ok(row.map(|row| {
            if let Some(dispatch) = dispatch_receipt(&row) {
                dispatch.log_downgrade(workspace.key());
            }
            self.attempt(row, parent_execution, workspace.path, Some(host_tools))
        }))
    }

    fn attempt(
        self: &Arc<Self>,
        row: task::Model,
        parent_execution: Option<ParentExecution>,
        workspace_path: PathBuf,
        expected_host_tools: Option<crate::acp::host_tools_policy::HostToolsPolicy>,
    ) -> Arc<DelegationAttempt> {
        Arc::new(DelegationAttempt {
            ledger: self.clone(),
            room: DelegationRoom::from_row(&row),
            dispatch: dispatch_receipt(&row),
            workspace_path,
            parent_execution,
            expected_host_tools,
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
             WHERE task_id = ? AND attempt_epoch = ? AND status IN ('reserved', 'running', 'stopping') RETURNING *",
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
        let mut finished = task::Entity::find()
            .from_raw_sql(statement)
            .one(&transaction)
            .await?;
        if let Some(row) = &mut finished {
            if let Some(previous) = &outcome.restored {
                // The task keeps the old, resumable result. The new epoch records
                // its actual setup failure, with no child turn delivered.
                transaction.execute(Statement::from_sql_and_values(DbBackend::Sqlite,
                    "UPDATE delegation_attempt SET status=?, child_turn_key=NULL, error_code=?, started_at=NULL, finished_at=?
                     WHERE task_id=? AND attempt_epoch=?",
                    [if previous.resume_failure_code == "canceled" { "canceled" } else { "failed" }.into(),
                     previous.resume_failure_code.as_str().into(), row.updated_at.as_str().into(),
                     task_id.into(), epoch.into()])).await?;
            }
            if let Some(room_post) = crate::group_chat::timeline::finish_delegation(&transaction, row)
                .await
                .map_err(|error| DbErr::Custom(error.to_string()))?
            {
                let mut progress = outcome.progress.clone().unwrap_or_default();
                progress.room_post = Some(room_post);
                let encoded = serde_json::to_string(&progress)
                    .map_err(|error| DbErr::Custom(error.to_string()))?;
                task::Entity::update_many()
                    .col_expr(task::Column::ResultProgressJson, sea_orm::sea_query::Expr::value(&encoded))
                    .filter(task::Column::TaskId.eq(task_id))
                    .exec(&transaction)
                    .await?;
                row.result_progress_json = Some(encoded);
            }
        }
        transaction.commit().await?;
        if finished.as_ref().is_some_and(|row| row.room_id.is_some()) {
            super::listener::notify_tools_changed();
        }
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
               AND status NOT IN ('reserved', 'running', 'stopping')
             RETURNING room_id, run_id",
                [
                    now.clone().into(),
                    now.clone().into(),
                    task_id.into(),
                    epoch.into(),
                ],
            ))
            .await?;
        if let Some(row) = &row {
            lease::Entity::update_many()
                .col_expr(
                    lease::Column::ReleasedAt,
                    sea_orm::sea_query::Expr::value(now),
                )
                .filter(lease::Column::HolderTaskId.eq(task_id))
                .filter(lease::Column::ReleasedAt.is_null())
                .exec(&tx)
                .await?;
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

async fn process_released(encoded: &str, holder: &str) -> bool {
    if encoded == LAUNCHING {
        return false;
    }
    let result = match serde_json::from_str::<ExecutionIdentity>(encoded) {
        Ok(identity) => identity.reconcile_release().await,
        Err(error) => Err(AppCommandError::io_error(error.to_string())),
    };
    match result {
        Ok(released) => released,
        Err(error) => {
            tracing::warn!(%holder, %error, "Workspace lease process identity could not be verified");
            false
        }
    }
}

pub(super) fn dispatch_receipt(row: &task::Model) -> Option<DispatchReceipt> {
    Some(DispatchReceipt {
        task_id: row.task_id.clone(),
        requested_mode: row.requested_mode.clone()?,
        effective_mode: row.effective_mode.clone()?,
        reason: row.downgrade_reason.clone(),
        retryable: false,
    })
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
        "reserved" | "running" | "stopping" => TaskStatus::Running,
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
    let report = DelegationTaskReport {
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
    .with_assistant(assistant.as_ref());
    with_dispatch_note(report, row.downgrade_reason.as_deref())
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
