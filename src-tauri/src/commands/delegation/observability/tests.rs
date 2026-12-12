use std::sync::Arc;

use axum::http::StatusCode;
use sea_orm::ConnectionTrait;
use serde_json::{json, Value as JsonValue};

use super::*;
use crate::acp::delegation::broker::{DbDepthLookup, DelegationConfig};
use crate::acp::delegation::ledger::{DelegationLedger, ParentTurn};
use crate::acp::delegation::live_reply::mock::MockChildLiveReplyLookup;
use crate::acp::delegation::spawner::mock::MockSpawner;
use crate::acp::delegation::types::{BlockedKind, BlockedOn, DelegationRequest, TaskStatus};
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use crate::models::AgentType;

async fn execute(conn: &DatabaseConnection, sql: &str, values: impl IntoIterator<Item = Value>) {
    conn.execute_raw(Statement::from_sql_and_values(
        DbBackend::Sqlite,
        sql,
        values,
    ))
    .await
    .unwrap();
}

async fn seed_task(conn: &DatabaseConnection, id: &str, parent: i32, status: &str, stamp: &str) {
    execute(
        conn,
        "INSERT INTO delegation_task (task_id, parent_conversation_id, parent_turn_key,
          agent_type, root_task_id, status, created_at, updated_at)
         VALUES (?, ?, 'source:turn:1', 'codex', ?, ?, ?, ?)",
        [
            id.into(),
            parent.into(),
            id.into(),
            status.into(),
            stamp.into(),
            stamp.into(),
        ],
    )
    .await;
}

#[tokio::test]
async fn observability_reads_live_blocking_and_durable_slots() {
    let dir = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, dir.path().to_str().unwrap()).await;
    let parent = seed_conversation(&db, folder, AgentType::Codex).await;
    let child = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
    let mock = Arc::new(MockSpawner::new());
    mock.queue_spawn(Ok("child-live".into())).await;
    mock.queue_send(Ok(child)).await;
    let lookup = Arc::new(MockChildLiveReplyLookup::default());
    let broker = DelegationBroker::new(
        mock,
        Arc::new(DbDepthLookup {
            db: Arc::new(crate::db::AppDatabase {
                conn: db.conn.clone(),
            }),
        }),
    )
    .with_ledger(DelegationLedger::new(
        db.conn.clone(),
        dir.path().to_path_buf(),
    ))
    .with_live_reply_lookup(lookup.clone());
    broker
        .set_config(DelegationConfig {
            enabled: true,
            ..Default::default()
        })
        .await;
    let report = broker
        .start_delegation_from_turn(
            DelegationRequest {
                parent_connection_id: "parent".into(),
                parent_conversation_id: parent,
                parent_tool_use_id: "tool".into(),
                agent_type: AgentType::ClaudeCode,
                task: "Summarize this workspace".into(),
                working_dir: Some(dir.path().to_string_lossy().into_owned()),
                requested_working_dir: None,
                external_handle: None,
                assistant: None,
                asked: None,
            },
            Some(ParentTurn {
                conversation_id: parent,
                key: Some("source:turn:1".into()),
                room: None,
            }),
        )
        .await;
    assert_eq!(report.status, TaskStatus::Running, "{report:?}");
    lookup.set_blocked(Some(BlockedOn {
        kind: BlockedKind::Permission,
        request_id: "permission-1".into(),
        title: Some("This tool prompt belongs to the transcript".into()),
    }));

    let page = list_observability(&db.conn, &broker, None, None)
        .await
        .unwrap();
    assert_eq!(page.summary.blocked_approval, 1);
    assert_eq!(page.summary.running, 0);
    let item = &page.items[0];
    assert_eq!(Some(item.id.as_str()), report.task_id.as_deref());
    assert_eq!(item.status, ObservabilityStatus::BlockedApproval);
    assert_eq!(item.folder_id, Some(folder));
    assert_eq!(item.concurrency_used, Some(1));
    assert_eq!(item.concurrency_limit, Some(1));
    assert_eq!(
        item.degradation_reason.as_deref(),
        Some("parallel_rollout_disabled")
    );
    assert!(!serde_json::to_string(&page)
        .unwrap()
        .contains("This tool prompt"));

    lookup.set_blocked(None);
    let page = list_observability(&db.conn, &broker, None, None)
        .await
        .unwrap();
    assert_eq!(page.summary.running, 1);
    assert_eq!(page.summary.blocked_approval, 0);
}

#[tokio::test]
async fn observability_filters_web_scope_before_counts_and_pagination() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let visible_path = dir.path().join("visible");
    let hidden_path = dir.path().join("deleted-project");
    let unregistered = dir.path().join("unregistered");
    for path in [&data, &visible_path, &hidden_path, &unregistered] {
        std::fs::create_dir(path).unwrap();
    }
    let db = fresh_in_memory_db().await;
    let visible = seed_folder(&db, visible_path.to_str().unwrap()).await;
    let deleted = seed_folder(&db, hidden_path.to_str().unwrap()).await;
    let parent = seed_conversation(&db, visible, AgentType::Codex).await;
    let hidden_child = seed_conversation(&db, deleted, AgentType::Codex).await;
    execute(
        &db.conn,
        "UPDATE folder SET deleted_at=datetime('now') WHERE id=?",
        [deleted.into()],
    )
    .await;
    let stamp = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    seed_task(
        &db.conn,
        "visible-running",
        parent,
        "running",
        "2000-01-01T00:00:00Z",
    )
    .await;
    seed_task(&db.conn, "visible-completed", parent, "completed", &stamp).await;
    seed_task(
        &db.conn,
        "outside-retention",
        parent,
        "completed",
        "2000-01-01T00:00:00Z",
    )
    .await;
    for id in ["hidden-child", "hidden-workspace", "hidden-room"] {
        seed_task(&db.conn, id, parent, "running", &stamp).await;
    }
    execute(&db.conn, "UPDATE delegation_task SET child_conversation_id=?, downgrade_reason='sensitive' WHERE task_id='hidden-child'", [hidden_child.into()]).await;
    execute(
        &db.conn,
        "UPDATE delegation_task SET workspace_key=? WHERE task_id='hidden-workspace'",
        [unregistered.to_str().unwrap().into()],
    )
    .await;
    execute(&db.conn, "INSERT INTO group_chat_room_state (room_id, lifecycle, updated_at) VALUES ('closed-room','deleted',?)", [stamp.as_str().into()]).await;
    db.conn
        .execute_unprepared(
            "UPDATE delegation_task SET room_id='closed-room' WHERE task_id='hidden-room'",
        )
        .await
        .unwrap();

    let app = Arc::new(AppState::new_for_test(db, data));
    let router = crate::web::router::build_router(
        app.clone(),
        "fixture-token".into(),
        dir.path().to_path_buf(),
        app.web_server_state.shutdown_signal(),
    );
    let server = axum_test::TestServer::new(router).unwrap();
    let endpoint = "/api/delegation_list_observability";
    let unauthenticated = server.post(endpoint).json(&json!({})).await;
    assert_eq!(unauthenticated.status_code(), StatusCode::UNAUTHORIZED);

    let response = server
        .post(endpoint)
        .authorization_bearer("fixture-token")
        .json(&json!({ "query": { "limit": 1 } }))
        .await;
    assert_eq!(response.status_code(), StatusCode::OK);
    let first = response.json::<JsonValue>();
    assert_eq!(first["items"][0]["id"], "visible-running");
    assert_eq!(first["items"][0]["concurrencyUsed"], 1);
    assert_eq!(
        first["summary"],
        json!({
            "running": 1, "queued": 0, "waitingLock": 0, "blockedApproval": 0, "failedRetryable": 0,
        })
    );
    assert_eq!(first["nextOffset"], 1);

    let next = server
        .post(endpoint)
        .authorization_bearer("fixture-token")
        .json(&json!({ "query": { "limit": 1, "offset": 1 } }))
        .await
        .json::<JsonValue>();
    assert_eq!(next["items"][0]["id"], "visible-completed");
    assert!(next["nextOffset"].is_null());
    assert_eq!(next["summary"], first["summary"]);

    let filtered = server
        .post(endpoint)
        .authorization_bearer("fixture-token")
        .json(&json!({ "query": { "status": "completed" } }))
        .await
        .json::<JsonValue>();
    assert_eq!(filtered["items"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["items"][0]["id"], "visible-completed");
    assert_eq!(filtered["summary"], first["summary"]);
}

#[tokio::test]
async fn observability_maps_correlated_todo_deliveries_without_reconciling_them() {
    let dir = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, dir.path().to_str().unwrap()).await;
    let parent = seed_conversation(&db, folder, AgentType::Codex).await;
    let stamp = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    execute(
        &db.conn,
        "INSERT INTO group_chat_room_state (room_id, updated_at) VALUES ('room',?)",
        [stamp.as_str().into()],
    )
    .await;
    execute(&db.conn, "INSERT INTO room_run (room_id, run_id, generation, cycle_root_id, created_at) VALUES ('room','run',1,'run',?)", [stamp.as_str().into()]).await;
    execute(&db.conn, "INSERT INTO room_member_session (binding_id, room_id, member_id, conversation_id, session_epoch, created_at) VALUES ('binding','room','lead',?,1,?)", [parent.into(), stamp.as_str().into()]).await;
    for (id, status, reason) in [
        ("lock", "sending", None),
        ("room-running", "sent", None),
        (
            "uncertain",
            "delivery_unknown",
            Some("dispatch_interrupted"),
        ),
        ("retry", "failed", Some("dispatch_interrupted_before_send")),
    ] {
        execute(&db.conn, "INSERT INTO todo_dispatch (dispatch_id, idempotency_key, request_hash, goal_id, expected_write_version, snapshot_write_version, reopened, channel, target_json, attachment_ids_json, goal_title_snapshot, snapshot_json, folder_id, created_at)
            VALUES (?, ?, 'hash', 'goal', 1, 1, 0, 'continue_conversation', ?, '[]', 'goal', ?, ?, ?)", [id.into(), id.into(), json!({"conversationId": parent}).to_string().into(), json!({"segment": {"conversationId": parent, "folderId": folder, "lastTodoTurnKey": "source:turn:7", "room": {"roomId": "room"}}}).to_string().into(), folder.into(), stamp.as_str().into()]).await;
        execute(&db.conn, "INSERT INTO todo_dispatch_receipt (dispatch_id, status, owner_instance, conversation_id, reason_code, updated_at) VALUES (?, ?, 'test-process', ?, ?, ?)", [id.into(), status.into(), parent.into(), reason.into(), stamp.as_str().into()]).await;
    }
    execute(&db.conn, "INSERT INTO room_delivery_receipt (receipt_id, room_id, run_id, round_no, target_member_id, request_id, request_hash, origin, status, binding_rev, binding_id, session_epoch, reason_code, created_at, updated_at)
        VALUES ('delivery', 'room', 'run', 1, 'lead', 'todo-dispatch:lock', 'hash', 'user_direct', 'queued', 0, 'binding', 1, 'workspace_lease_conflict', ?, ?)", [stamp.as_str().into(),stamp.as_str().into()]).await;
    execute(&db.conn, "INSERT INTO room_delivery_receipt (receipt_id, room_id, run_id, round_no, target_member_id, request_id, request_hash, origin, status, binding_rev, binding_id, session_epoch, created_at, updated_at)
        VALUES ('delivery-running', 'room', 'run', 2, 'lead', 'todo-dispatch:room-running', 'hash', 'user_direct', 'running', 0, 'binding', 1, ?, ?)", [stamp.as_str().into(),stamp.as_str().into()]).await;
    let app = AppState::new_for_test(db, dir.path().to_path_buf());
    let page = list_observability(&app.db.conn, &app.delegation_broker, None, None)
        .await
        .unwrap();
    assert_eq!(page.summary.waiting_lock, 1);
    assert_eq!(page.summary.running, 1);
    assert_eq!(page.summary.failed_retryable, 1);
    let pick = |id: &str| page.items.iter().find(|row| row.id == id).unwrap();
    assert_eq!(pick("lock").status, ObservabilityStatus::WaitingLock);
    assert_eq!(
        pick("lock").source_turn_key.as_deref(),
        Some("source:turn:7")
    );
    assert_eq!(
        pick("lock").error_summary.as_deref(),
        Some("workspace_lease_conflict")
    );
    assert_eq!(pick("uncertain").status, ObservabilityStatus::Failed);
    assert_eq!(pick("retry").status, ObservabilityStatus::FailedRetryable);
    assert_eq!(pick("room-running").status, ObservabilityStatus::Running);
    let status = app
        .db
        .conn
        .query_one_raw(Statement::from_string(
            DbBackend::Sqlite,
            "SELECT status FROM todo_dispatch_receipt WHERE dispatch_id='lock'".to_owned(),
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get::<String>("", "status")
        .unwrap();
    assert_eq!(status, "sending");
}

#[tokio::test]
async fn observability_counts_authorized_work_task_and_assistant_execution_after_handoff() {
    let dir = tempfile::tempdir().unwrap();
    let private = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, dir.path().to_str().unwrap()).await;
    let deleted = seed_folder(&db, private.path().to_str().unwrap()).await;
    execute(&db.conn, "UPDATE folder SET deleted_at=datetime('now') WHERE id=?", [deleted.into()]).await;
    let stamp = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let old = "2000-01-01T00:00:00.000Z";
    execute(&db.conn, "INSERT INTO personal_agent (id, avatar, agent_type, work_agent_type, work_agent_options, work_label_snapshot, workdir, created_at, updated_at)
        VALUES (42, '{}', 'codex', 'codex', '{}', '{}', ?, ?, ?)", [dir.path().to_str().unwrap().into(), stamp.as_str().into(), stamp.as_str().into()]).await;
    execute(&db.conn, "INSERT INTO personal_agent_timeline (id, bot_id, kind, status, ref_id, created_at, updated_at)
        VALUES (19, 42, 'owner', 'queued', 'todo-dispatch:assistant', ?, ?)", [old.into(), old.into()]).await;
    for (id, channel, task_folder, task_status, receipt_stamp) in [
        ("queued", "work_task", folder, "queued", old),
        ("running", "work_task", folder, "in_progress", old),
        ("approval", "work_task", folder, "awaiting_input", old),
        ("done", "work_task", folder, "done", &stamp),
        ("hidden", "work_task", deleted, "running", &stamp),
        ("assistant", "assistant", folder, "", old),
    ] {
        execute(&db.conn, "INSERT INTO todo_dispatch (dispatch_id, idempotency_key, request_hash, goal_id, expected_write_version, snapshot_write_version, reopened, channel, target_json, attachment_ids_json, goal_title_snapshot, snapshot_json, folder_id, created_at)
            VALUES (?, ?, 'hash', 'goal', 1, 1, 0, ?, '{\"assistantId\":42}', '[]', 'goal', '{}', ?, ?)", [id.into(), id.into(), channel.into(), task_folder.into(), receipt_stamp.into()]).await;
        if channel == "work_task" {
            execute(&db.conn, "INSERT INTO work_task (folder_id, title, config, status, todo_dispatch_id, created_at, updated_at)
                VALUES (?, ?, '{}', ?, ?, ?, ?)", [task_folder.into(), id.into(), task_status.into(), id.into(), receipt_stamp.into(), receipt_stamp.into()]).await;
        }
        execute(&db.conn, "INSERT INTO todo_dispatch_receipt (dispatch_id, status, owner_instance, work_task_id, assistant_message_id, updated_at)
            VALUES (?, 'sent', 'process', (SELECT id FROM work_task WHERE todo_dispatch_id=?), ?, ?)",
            [id.into(), id.into(), (channel == "assistant").then_some(19i32).into(), receipt_stamp.into()]).await;
    }

    let app = Arc::new(AppState::new_for_test(db, dir.path().to_path_buf()));
    let server = axum_test::TestServer::new(crate::web::router::build_router(app.clone(),
        "fixture-token".into(), dir.path().to_path_buf(), app.web_server_state.shutdown_signal())).unwrap();
    let post = |limit| server.post("/api/delegation_list_observability").authorization_bearer("fixture-token")
        .json(&json!({"query": {"limit": limit}}));
    let first = post(1).await.json::<JsonValue>();
    assert_eq!(first["summary"], json!({"running":1,"queued":2,"waitingLock":0,"blockedApproval":1,"failedRetryable":0}));
    assert_eq!(first["nextOffset"], 1);
    let all = post(10).await.json::<JsonValue>();
    let items = all["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    let status = |id: &str| &items.iter().find(|row| row["id"] == id).unwrap()["status"];
    for (id, expected) in [("queued", "queued"), ("running", "running"), ("approval", "blocked_approval"),
        ("done", "completed"), ("assistant", "queued")] {
        assert_eq!(status(id), expected);
    }
    for (stored, expected) in [("delivered", "running"), ("answered", "completed")] {
        execute(&app.db.conn, "UPDATE personal_agent_timeline SET status=?, updated_at=? WHERE id=19", [stored.into(), stamp.as_str().into()]).await;
        let page = post(10).await.json::<JsonValue>();
        let item = page["items"].as_array().unwrap().iter().find(|row| row["id"] == "assistant").unwrap();
        assert_eq!(item["status"], expected);
    }
}

#[tokio::test]
async fn observability_auth_failure_is_retryable_only_after_matching_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, dir.path().to_str().unwrap()).await;
    let parent = seed_conversation(&db, folder, AgentType::Codex).await;
    let stamp = Utc::now();
    let before = (stamp - Duration::minutes(1)).to_rfc3339_opts(SecondsFormat::Millis, true);
    let now = stamp.to_rfc3339_opts(SecondsFormat::Millis, true);
    seed_task(&db.conn, "auth-failed", parent, "failed", &before).await;
    seed_task(&db.conn, "auth-proof", parent, "completed", &now).await;
    execute(&db.conn, "UPDATE delegation_task SET error_code='child_auth_required', auth_scope_json='{}',
        task_spec_json='{\"launch_options\":[\"original\",{}]}', started_at=?, finished_at=?, released_at=? WHERE task_id='auth-failed'",
        [before.as_str().into(), before.as_str().into(), before.as_str().into()]).await;
    execute(&db.conn, "UPDATE delegation_task SET auth_scope_json='{}', task_spec_json='{\"launch_options\":[\"other\",{}]}',
        started_at=?, finished_at=? WHERE task_id='auth-proof'", [now.as_str().into(), now.as_str().into()]).await;

    let app = AppState::new_for_test(db, dir.path().to_path_buf());
    for (spec, expected) in [("other", ObservabilityStatus::Failed), ("original", ObservabilityStatus::FailedRetryable)] {
        execute(&app.db.conn, "UPDATE delegation_task SET task_spec_json=? WHERE task_id='auth-proof'", [json!({"launch_options": [spec, {}]}).to_string().into()]).await;
        let page = list_observability(&app.db.conn, &app.delegation_broker, None, None).await.unwrap();
        let failed = page.items.iter().find(|row| row.id == "auth-failed").unwrap();
        assert_eq!(failed.status, expected);
        assert_eq!(page.summary.failed_retryable, u32::from(expected == ObservabilityStatus::FailedRetryable));
    }
}
