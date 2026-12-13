use super::*;
use crate::app_state::AppState;
use crate::db::{test_helpers, AppDatabase};

struct Room {
    room_id: String,
    owner: GroupChatRuntime,
    observer: GroupChatRuntime,
    temp: tempfile::TempDir,
}

impl Room {
    async fn new() -> Self {
        Self::with_db(
            tempfile::tempdir().unwrap(),
            test_helpers::fresh_in_memory_db().await,
        )
    }

    fn with_db(temp: tempfile::TempDir, db: AppDatabase) -> Self {
        let room = test_prompt_room(temp.path(), None, None);
        let owner = AppState::new_for_test(
            AppDatabase {
                conn: db.conn.clone(),
            },
            temp.path().into(),
        );
        let observer = AppState::new_for_test(db, temp.path().into());
        Self {
            room_id: room.id,
            owner: GroupChatRuntime::from(&owner),
            observer: GroupChatRuntime::from(&observer),
            temp,
        }
    }

    fn source(&self, runtime: &GroupChatRuntime) -> RoomRunSource {
        RoomRunSource {
            conn: runtime.conn.clone(),
            data_dir: runtime.data_dir.clone(),
            room_id: self.room_id.clone(),
        }
    }

    async fn observe(&self) -> GroupChatRunStatus {
        group_chat_get_room_run_core(self.observer.clone(), self.room_id.clone())
            .await
            .unwrap()
            .expect("the room has a run")
    }
}

fn request(run: &RoomRunHandle, id: &str) -> GroupChatRunControlRequest {
    GroupChatRunControlRequest {
        room_id: run.room_id.clone(),
        run_id: run.run_id.clone(),
        generation: run.generation.to_string(),
        request_id: id.into(),
    }
}

#[tokio::test]
async fn stop_in_another_runtime_blocks_handoff_and_waits_for_foreground_settlement() {
    let room = Room::new().await;
    let run = room
        .source(&room.owner)
        .begin(room.owner.emitter.clone(), None, None, None)
        .await
        .unwrap();
    let stopped = group_chat_stop_round_core(room.observer.clone(), request(&run, "stop"))
        .await
        .unwrap();
    assert_eq!(stopped.state, GroupChatRunState::Stopping);
    assert_eq!(stopped.remaining_count, 1);
    assert_eq!(room.observe().await, stopped);

    let stale_handoff = run.lock_handoff().await.unwrap_err();
    assert!(matches!(stale_handoff.code, AppErrorCode::RoomStopping));
    let still_stopping = room
        .source(&room.observer)
        .begin(room.observer.emitter.clone(), None, None, None)
        .await
        .err()
        .unwrap();
    assert!(matches!(still_stopping.code, AppErrorCode::RoomStopping));
    assert_eq!(room.observe().await.state, GroupChatRunState::Stopping);

    run.finish("canceled").await;
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status = room.observe().await;
            if status.state == GroupChatRunState::Stopped {
                break status;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("stop reconciles after the owner settles the foreground");
    assert_eq!(closed.run_id, run.run_id);
    assert_eq!(closed.remaining_count, 0);
    assert!(closed.state_rev.parse::<i64>().unwrap() > stopped.state_rev.parse::<i64>().unwrap());

    let next = room
        .source(&room.observer)
        .begin(room.observer.emitter.clone(), None, None, None)
        .await
        .unwrap();
    assert_eq!(next.generation, run.generation + 1);
    assert_ne!(next.run_id, run.run_id);
    let replay = group_chat_stop_round_core(room.observer.clone(), request(&run, "stop"))
        .await
        .unwrap();
    assert_eq!(replay, stopped);
    let current = room.observe().await;
    assert_eq!(current.run_id, next.run_id);
    assert_eq!(current.state, GroupChatRunState::Active);
    next.finish("end_turn").await;
}

#[tokio::test]
async fn collect_keeps_the_round_open_until_its_durable_child_finishes() {
    let room = Room::new().await;
    let run = room
        .source(&room.owner)
        .begin(room.owner.emitter.clone(), None, None, None)
        .await
        .unwrap();
    room.owner
        .conn
        .execute_raw(sql(
            "INSERT INTO delegation_task (
            task_id, parent_conversation_id, parent_turn_key, agent_type, room_id, run_id,
            generation, root_task_id, status, owner_instance, created_at, updated_at
         ) VALUES ('child', 1, 'turn', 'codex', ?, ?, ?, 'child', 'running', 'owner', ?, ?)",
            [
                room.room_id.clone().into(),
                run.run_id.clone().into(),
                run.generation.into(),
                timestamp(Utc::now()).into(),
                timestamp(Utc::now()).into(),
            ],
        ))
        .await
        .unwrap();

    let collected = group_chat_collect_core(room.observer.clone(), request(&run, "collect"))
        .await
        .unwrap();
    assert_eq!(collected.state, GroupChatRunState::Collecting);
    assert_eq!(collected.remaining_count, 2);
    run.finish("end_turn").await;
    let waiting = open_run(&room.observer.conn, &room.room_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(waiting.state, "collecting");
    assert_eq!(
        remaining(&room.observer.conn, &room.room_id, &waiting.run_id)
            .await
            .unwrap(),
        1
    );
    let still_collecting = room
        .source(&room.observer)
        .begin(room.observer.emitter.clone(), None, None, None)
        .await
        .err()
        .unwrap();
    assert!(matches!(still_collecting.code, AppErrorCode::RoomCollecting));

    room.owner
        .conn
        .execute_unprepared(
            "UPDATE delegation_task SET status = 'completed' WHERE task_id = 'child'",
        )
        .await
        .unwrap();
    let ledger = crate::acp::delegation::ledger::DelegationLedger::new(
        room.owner.conn.clone(),
        room.owner.data_dir.clone(),
    );
    assert!(ledger.release("child", 1).await.unwrap());
    assert_eq!(
        load(&room.owner.conn, &room.room_id, &run.run_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "completed",
        "the release transaction alone settles the room"
    );
    let completed = room.observe().await;
    assert_eq!(completed.state, GroupChatRunState::Completed);
    assert_eq!(completed.remaining_count, 0);
    assert!(open_run(&room.observer.conn, &room.room_id)
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        group_chat_collect_core(room.observer.clone(), request(&run, "collect"))
            .await
            .unwrap(),
        collected
    );
}

#[tokio::test]
async fn drained_runs_heal_on_query_restart_and_begin() {
    for (state, reconcile) in [
        ("active", "query"),
        ("collecting", "restart"),
        ("collecting", "begin"),
        ("stopping", "query"),
    ] {
        let room = Room::new().await;
        let run = room
            .source(&room.owner)
            .begin(room.owner.emitter.clone(), None, None, None)
            .await
            .unwrap();
        let now = timestamp(Utc::now());
        room.owner.conn.execute_raw(sql(
            "INSERT INTO delegation_task (
                 task_id, parent_conversation_id, parent_turn_key, agent_type, room_id, run_id,
                 generation, root_task_id, status, owner_instance, created_at, updated_at
             ) VALUES ('child', 1, 'turn', 'codex', ?, ?, ?, 'child', 'running', 'owner', ?, ?)",
                [
                    room.room_id.clone().into(),
                    run.run_id.clone().into(),
                    run.generation.into(),
                    now.clone().into(),
                    now.clone().into(),
                ],
            ))
            .await
            .unwrap();
        run.finish("end_turn").await;
        room.owner.conn.execute_raw(sql(
            "UPDATE delegation_task SET status = 'completed', released_at = ? WHERE task_id = 'child'",
            [now.into()],
        )).await.unwrap();
        // Model a runtime that exited after committing the release and before updating the room.
        room.owner
            .conn
            .execute_raw(sql(
                "UPDATE room_run SET state = ? WHERE room_id = ? AND run_id = ?",
                [
                    state.into(),
                    room.room_id.clone().into(),
                    run.run_id.clone().into(),
                ],
            ))
            .await
            .unwrap();
        let rev = state_rev(&room.owner.conn, &room.room_id).await.unwrap();
        let increment = match reconcile {
            "query" => {
                let status = room.observe().await;
                assert_eq!(
                    status.state,
                    if state == "stopping" {
                        GroupChatRunState::Stopped
                    } else {
                        GroupChatRunState::Completed
                    }
                );
                assert_eq!(status.remaining_count, 0);
                assert_eq!(room.observe().await, status);
                1
            }
            "restart" => {
                resume_open_runs(room.observer.clone()).await;
                1
            }
            "begin" => {
                let next = room.source(&room.observer)
                    .begin(room.observer.emitter.clone(), None, None, None)
                    .await.unwrap();
                assert_eq!(next.generation, run.generation + 1);
                // Keep the new foreground alive through the revision assertion.
                assert_eq!(state_rev(&room.owner.conn, &room.room_id).await.unwrap(), rev + 2);
                next.finish("end_turn").await;
                3
            }
            _ => unreachable!(),
        };
        let saved = load(&room.observer.conn, &room.room_id, &run.run_id).await.unwrap().unwrap();
        assert_eq!(saved.state, if state == "stopping" { "stopped" } else { "completed" });
        assert!(saved.finished_at.is_some());
        assert_eq!(state_rev(&room.owner.conn, &room.room_id).await.unwrap(), rev + increment);
    }
}

#[tokio::test]
async fn collecting_retries_steering_and_records_pull_delivery_only_after_ack() {
    use crate::acp::prompt_receipt::{PromptReceipt, PromptReceiptSink, ReceiptVia};

    struct ReceiptSink;
    #[async_trait::async_trait]
    impl PromptReceiptSink for ReceiptSink {
        async fn attempted(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
        async fn received(&self, _: &str, _: ReceiptVia) {}
    }

    let room = Room::new().await;
    let run = room
        .source(&room.owner)
        .begin(room.owner.emitter.clone(), None, None, None)
        .await
        .unwrap();
    let connection = "foreground";
    let manager = &room.owner.manager;
    let _receiver = manager
        .insert_test_connection_live(
            connection,
            crate::models::AgentType::Codex,
            None,
            EventEmitter::Noop,
        )
        .await;
    let state = manager.get_state(connection).await.unwrap();
    {
        let mut state = state.write().await;
        state.turn_in_flight = true;
        state.group_chat_activity = Some(PromptReceipt {
            op_id: "foreground".into(),
            sink: Arc::new(ReceiptSink),
            room_source: None,
            room_run: Some(run.clone()),
        });
    }
    run.handed_off();
    run.watch(manager.clone_ref(), connection.into());
    let collect = request(&run, "collect");
    let receipt = group_chat_collect_core(room.observer.clone(), collect.clone())
        .await
        .unwrap();
    assert_eq!(receipt.state, GroupChatRunState::Collecting);
    assert!(matches!(
        manager
            .collect_group_chat_foreground(connection, &run.run_id, None)
            .await,
        Err(AcpError::FeedbackDisabled)
    ));
    tokio::time::sleep(OBSERVE_INTERVAL * 2).await;
    let recorded = || async {
        let row = load(&room.owner.conn, &room.room_id, &run.run_id)
            .await
            .unwrap()
            .unwrap();
        let outbox: serde_json::Value = serde_json::from_str(&row.control_outbox_json).unwrap();
        outbox[0]["steering_delivered"] == true || outbox[0]["steering_claimed"] == true
    };
    assert!(!recorded().await, "failed steering must remain retryable");
    state.write().await.feedback_tool_available = true;
    assert_eq!(
        group_chat_collect_core(room.observer.clone(), collect)
            .await
            .unwrap(),
        receipt
    );
    let item = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(item) = manager
                .read_pending_feedback(connection)
                .await
                .into_iter()
                .next()
            {
                break item;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the watcher retries the delivery");
    tokio::time::sleep(OBSERVE_INTERVAL * 2).await;
    assert_eq!(manager.read_pending_feedback(connection).await.len(), 1);
    assert!(
        !recorded().await,
        "queue admission does not confirm delivery"
    );
    manager
        .commit_feedback_delivered(connection, vec![item.id])
        .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !recorded().await {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the pull acknowledgement is persisted");
    run.finish("end_turn").await;
}

#[tokio::test]
async fn restart_reconciles_only_after_the_foreground_os_lease_releases() {
    let temp = tempfile::tempdir().unwrap();
    let db = test_helpers::fresh_disk_db(temp.path()).await;
    let mut room = Room::with_db(temp, db);
    let run = room
        .source(&room.owner)
        .begin(room.owner.emitter.clone(), None, None, None)
        .await
        .unwrap();
    let before = room.observe().await;
    resume_open_runs(room.observer.clone()).await;
    assert_eq!(
        room.observe().await,
        before,
        "a second runtime must preserve the live owner"
    );

    // A crashed process releases the file lock without running the handle's Drop logic.
    let lease = run
        .lease
        .lock()
        .unwrap()
        .take()
        .expect("owner holds the foreground lease");
    drop(lease);
    drop(run);
    assert_eq!(
        load(&room.observer.conn, &room.room_id, &before.run_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "active"
    );
    room.owner.conn.clone().close().await.unwrap();

    let db_path = room.temp.path().join("source.db");
    let conn = sea_orm::Database::connect(format!("sqlite:{}?mode=rw", db_path.display()))
        .await
        .unwrap();
    let restarted = AppState::new_for_test(AppDatabase { conn }, room.temp.path().into());
    room.observer = GroupChatRuntime::from(&restarted);
    assert_eq!(
        load(&room.observer.conn, &room.room_id, &before.run_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        "active"
    );

    resume_open_runs(room.observer.clone()).await;
    let after = room.observe().await;
    assert_eq!(after.run_id, before.run_id);
    assert_eq!(after.generation, before.generation);
    assert_eq!(after.state, GroupChatRunState::Completed);
    let persisted = load(&room.observer.conn, &room.room_id, &after.run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(persisted.close_reason.as_deref(), Some("runtime_restarted"));
    assert!(persisted.finished_at.is_some());
    let next = room
        .source(&room.observer)
        .begin(room.observer.emitter.clone(), None, None, None)
        .await
        .unwrap();
    assert_eq!(
        next.generation,
        after.generation.parse::<i64>().unwrap() + 1
    );
    next.finish("end_turn").await;
    room.observer.conn.clone().close().await.unwrap();
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn recovery_with_a_stale_foreground_snapshot_preserves_the_running_driver() {
    #[cfg(windows)]
    let mut command = {
        let mut command = tokio::process::Command::new("ping.exe");
        command
            .args(["-n", "120", "127.0.0.1"])
            .creation_flags(0x08000000);
        command
    };
    #[cfg(unix)]
    let mut command = {
        let mut command = tokio::process::Command::new("sleep");
        command.arg("120");
        command
    };
    let mut driver = command
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let execution = ExecutionIdentity::capture(driver.id().unwrap()).unwrap();
    assert!(execution.is_some());
    let room = Room::new().await;
    let source = room.source(&room.owner);
    let dir = existing_rooms_dir(&source.data_dir, &source.room_id).unwrap();
    for draining in [false, true] {
        let run = source
            .begin(EventEmitter::Noop, execution, None, None)
            .await
            .unwrap();
        let stale = load(&source.conn, &room.room_id, &run.run_id)
            .await
            .unwrap()
            .unwrap();
        if draining {
            let now = timestamp(Utc::now());
            source
                .conn
                .execute_raw(sql(
                    "INSERT INTO delegation_task (
                    task_id, parent_conversation_id, parent_turn_key, agent_type, room_id, run_id,
                    generation, root_task_id, status, created_at, updated_at
                 ) VALUES ('child', 1, 'turn', 'codex', ?, ?, ?, 'child', 'running', ?, ?)",
                    [
                        room.room_id.clone().into(),
                        run.run_id.clone().into(),
                        run.generation.into(),
                        now.clone().into(),
                        now.into(),
                    ],
                ))
                .await
                .unwrap();
        }
        run.finish("end_turn").await;
        let next = if draining {
            None
        } else {
            Some(
                source
                    .begin(EventEmitter::Noop, execution, None, None)
                    .await
                    .unwrap(),
            )
        };
        recover_run_foreground(&source, &dir, &EventEmitter::Noop, &stale)
            .await
            .unwrap();
        assert!(driver.try_wait().unwrap().is_none());
        assert!(!run.lease_path.exists());
        let saved = load(&source.conn, &room.room_id, &run.run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.finished_at.is_none(), draining);
        assert!(decode(&saved).unwrap().iter().any(|entry| matches!(
            entry,
            OutboxEntry::Foreground { settled: Some(reason), .. } if reason == "end_turn"
        )));
        if let Some(next) = next {
            assert_eq!(saved.close_reason.as_deref(), Some("end_turn"));
            next.finish("end_turn").await;
        }
    }
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn workspace_lease_room_recovery_follows_the_identity_captured_after_registration() {
    use crate::acp::delegation::ledger::DelegationLedger;

    let room = Room::new().await;
    let source = room.source(&room.owner);
    let dir = existing_rooms_dir(&source.data_dir, &source.room_id).unwrap();
    let ledger = Arc::new(DelegationLedger::new(source.conn.clone(), source.data_dir.clone()));
    let pid = Arc::new(AtomicU32::new(0));
    let mut foreground = ledger.reserve_foreground(
        room.temp.path().to_owned(), Some(&room.room_id), "conn:lead:turn:0".into(),
        pid.clone(),
    ).await.unwrap();
    let run = source.begin(EventEmitter::Noop, None, Some(pid.clone()), foreground.group_id())
        .await.unwrap();
    let snapshot = load(&source.conn, &room.room_id, &run.run_id).await.unwrap().unwrap();
    let recover = || recover_run_foreground(&source, &dir, &EventEmitter::Noop, &snapshot);
    let still_pending = || async {
        let current = load(&source.conn, &room.room_id, &run.run_id).await.unwrap().unwrap();
        foreground_pending(&decode(&current).unwrap())
    };

    foreground.identify().await.unwrap();
    foreground.handed_off();
    drop(run.lease.lock().unwrap().take());
    recover().await.unwrap();
    assert!(still_pending().await, "handoff without a PID must stay pending");

    #[cfg(windows)]
    let mut command = {
        let mut command = tokio::process::Command::new("ping.exe");
        command.args(["-n", "30", "127.0.0.1"]).creation_flags(0x08000000);
        command
    };
    #[cfg(unix)]
    let mut command = {
        let mut command = tokio::process::Command::new("sleep");
        command.arg("30");
        command
    };
    let mut driver = command.stdout(std::process::Stdio::null()).kill_on_drop(true).spawn().unwrap();
    pid.store(driver.id().unwrap(), Ordering::Release);
    foreground.identify().await.unwrap();
    recover().await.unwrap();
    assert!(still_pending().await);
    assert!(driver.try_wait().unwrap().is_none());

    driver.kill().await.unwrap();
    driver.wait().await.unwrap();
    recover().await.unwrap();
    assert!(!still_pending().await);
    foreground.finish().await;
}
