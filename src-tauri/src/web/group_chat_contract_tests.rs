//! Compare command serialization through the desktop shared core and the real HTTP router.

use std::{
    fs::{self, File},
    path::Path,
    sync::Arc,
    time::Duration,
};

use axum::{body::to_bytes, http::StatusCode, response::IntoResponse};
use axum_test::TestServer;
use sea_orm::{ConnectionTrait, DbBackend, EntityTrait, QueryResult, Statement};
use serde::Serialize;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::broadcast::Receiver;

use crate::{
    app_error::AppCommandError,
    app_state::AppState,
    db::{entities::conversation, test_helpers},
    group_chat,
    models::{group_chat::GroupChatRoom, AgentType},
    web::{event_bridge::WebEvent, router::build_router},
};

const TOKEN: &str = "group-chat-contract-token";
const RUN_ID: &str = "00000000-0000-4000-8000-000000000001";
const MISSING_ID: &str = "00000000-0000-4000-8000-000000000002";
const GENERATION: i64 = 9_007_199_254_740_993;
const INITIAL_REVISION: i64 = 9_007_199_254_740_997;
const TIMESTAMP: &str = "2026-12-07T00:00:00Z";
const AUDIT_TASK: &str = "completed-task";
const AUDIT_RESULT: &str = "Completed before room deletion";
const ORPHAN_TASK: &str = "reserved-task";
const ORPHAN_OWNER: &str = "00000000-0000-4000-8000-000000000003";

#[tokio::test]
async fn group_chat_timeline_blind_admission_returns_the_same_422_on_both_transports() {
    use crate::models::group_chat::GroupChatSendRequest;
    let contract = Contract::new().await;
    let request = GroupChatSendRequest {
        room_id: contract.desktop.room.id.clone(),
        client_message_id: "explicit-blind".into(),
        text: "Private review".into(),
        mention_member_ids: Vec::new(),
        blind: Some(true),
        expected_binding_rev: "0".into(),
    };
    let web = GroupChatSendRequest {
        room_id: contract.web.room.id.clone(),
        ..request.clone()
    };
    let desktop =
        group_chat::timeline::send(contract.desktop.app.as_ref().into(), request, None).await;
    let response = contract
        .compare(
            "group_chat_send",
            json!({"request": web}),
            desktop,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    assert_eq!(response["code"], "blind_isolation_unavailable");
}

#[tokio::test]
async fn group_chat_timeline_empty_page_returns_control_coordinates() {
    let fixture = RoomFixture::with_workspace(None).await;
    let server = TestServer::new(build_router(
        fixture.app.clone(),
        TOKEN.into(),
        fixture.app.data_dir.clone(),
        fixture.app.web_server_state.shutdown_signal(),
    ))
    .unwrap();
    let response = server
        .post("/api/group_chat_list_messages")
        .authorization_bearer(TOKEN)
        .json(&json!({"roomId": fixture.room.id, "afterSeq": "0", "knownStateRev": "0"}))
        .await;
    response.assert_status_ok();
    let body: Value = response.json();
    assert_eq!(body["items"], json!([]));
    assert_eq!(body["nextAfterSeq"], "0");
    assert_eq!(body["lastPublicSeq"], "0");
    assert_eq!(body["bindingRev"], "0");
    assert!(body["stateRev"].is_string());
    assert!(body.get("legacyHistoryRef").is_some());
    assert!(body.get("controlState").is_some());
    assert_eq!(body["mentionPolicy"]["mentionPolicyRev"], "0");
    assert_eq!(body["mentionPolicy"]["policy"]["allowMemberMentions"], false);
}

#[tokio::test]
async fn group_chat_policy_desktop_core_and_http_race_twenty_times_on_empty_timeline() {
    use crate::models::group_chat::GroupChatSetMentionPolicyRequest;
    let fixture = RoomFixture::with_workspace(None).await;
    let app = &fixture.app;
    let db = &app.db.conn;
    let room_id = &fixture.room.id;
    group_chat::authority::ensure(db, &app.data_dir).await.unwrap();
    db.execute_unprepared(
        "UPDATE group_chat_room_state SET config_json=json_set(config_json,'$.mode','group'),
            mention_policy_rev=9007199254740993",
    ).await.unwrap();
    let server = TestServer::new(build_router(
        app.clone(), TOKEN.into(), app.data_dir.clone(), app.web_server_state.shutdown_signal(),
    )).unwrap();
    for cycle in 0..20 {
        let expected = (GENERATION + cycle).to_string();
        let enabled = cycle % 2 == 0;
        let input = json!({"roomId": room_id, "expectedMentionPolicyRev": expected, "allowMemberMentions": enabled});
        let request: GroupChatSetMentionPolicyRequest = serde_json::from_value(input.clone()).unwrap();
        let (desktop, web) = tokio::join!(
            group_chat::timeline::mention::set_policy(app.as_ref().into(), request),
            async {
                server.post("/api/group_chat_set_mention_policy").authorization_bearer(TOKEN)
                    .json(&json!({"request": input})).await
            },
        );
        if desktop.is_ok() {
            web.assert_status(StatusCode::CONFLICT);
            assert_eq!(web.json::<Value>()["code"], "mention_policy_rev_conflict");
        } else {
            web.assert_status_ok();
            assert_eq!(desktop.unwrap_err().code, crate::app_error::AppErrorCode::MentionPolicyRevConflict);
        }
        let page = server.post("/api/group_chat_list_messages").authorization_bearer(TOKEN)
            .json(&json!({"roomId": room_id, "afterSeq": "0"})).await;
        page.assert_status_ok();
        let body: Value = page.json();
        let rev = (GENERATION + cycle + 1).to_string();
        assert_eq!(body["items"], json!([]));
        assert_eq!(body["mentionPolicy"]["mentionPolicyRev"], rev);
        assert_eq!(body["mentionPolicy"]["stateRev"], body["stateRev"]);
        assert_eq!(body["mentionPolicy"]["policy"]["allowMemberMentions"], enabled);
    }
    db.execute_unprepared("UPDATE group_chat_room_state SET config_json=json_set(config_json,'$.mode','team')")
        .await.unwrap();
    let response = server.post("/api/group_chat_set_mention_policy").authorization_bearer(TOKEN)
        .json(&json!({"request": {"roomId": room_id, "expectedMentionPolicyRev": (GENERATION+20).to_string(), "allowMemberMentions": true}}))
        .await;
    response.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(response.json::<Value>()["code"], "not_supported_in_team_mode");
}

struct RoomFixture {
    app: Arc<AppState>,
    room: GroupChatRoom,
    _data_dir: TempDir,
}

impl RoomFixture {
    async fn with_workspace(workspace: Option<&Path>) -> Self {
        let data_dir = tempfile::tempdir().unwrap();
        let db = test_helpers::fresh_in_memory_db().await;
        let room = group_chat::test_prompt_room(data_dir.path(), None, workspace);
        let app = Arc::new(AppState::new_for_test(db, data_dir.path().into()));
        Self {
            app,
            room,
            _data_dir: data_dir,
        }
    }

    async fn seed_active_run(&self) {
        let db = &self.app.db.conn;
        group_chat::authority::ensure(db, &self.app.data_dir)
            .await
            .unwrap();
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE group_chat_room_state SET state_rev = ?, updated_at = ? WHERE room_id = ?",
            [
                INITIAL_REVISION.into(),
                TIMESTAMP.into(),
                self.room.id.clone().into(),
            ],
        ))
        .await
        .unwrap();
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO room_run (room_id, run_id, generation, cycle_root_id, created_at)
             VALUES (?, ?, ?, ?, ?)",
            [
                self.room.id.clone().into(),
                RUN_ID.into(),
                GENERATION.into(),
                RUN_ID.into(),
                TIMESTAMP.into(),
            ],
        ))
        .await
        .unwrap();
    }

    async fn persisted_run(&self) -> (i64, String) {
        let row = self
            .app
            .db
            .conn
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "SELECT s.state_rev, r.state FROM room_run r
                 JOIN group_chat_room_state s ON s.room_id = r.room_id
                 WHERE r.room_id = ? AND r.run_id = ?",
                [self.room.id.clone().into(), RUN_ID.into()],
            ))
            .await
            .unwrap()
            .expect("run remains in SQLite");
        (
            row.try_get("", "state_rev").unwrap(),
            row.try_get("", "state").unwrap(),
        )
    }

    async fn seed_delete_audit(&self) -> (i32, i32) {
        let binding = group_chat::ensure_group_chat_binding(
            self.app.db.conn.clone(),
            self.app.emitter.clone(),
            self.app.data_dir.clone(),
            self.room.id.clone(),
        )
        .await
        .unwrap();
        let unrelated =
            test_helpers::seed_conversation(&self.app.db, binding.folder_id, AgentType::Codex)
                .await;
        let owners = self.app.data_dir.join("delegation-owners");
        fs::create_dir_all(&owners).unwrap();
        // An existing owner file with no lock models an exited runtime.
        File::create(owners.join(ORPHAN_OWNER)).unwrap();
        for (task, status, result, result_state, owner) in [
            (
                AUDIT_TASK,
                "completed",
                Some(AUDIT_RESULT),
                "available",
                None,
            ),
            (ORPHAN_TASK, "reserved", None, "pending", Some(ORPHAN_OWNER)),
        ] {
            self.app
                .db
                .conn
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "INSERT INTO delegation_task (
                        task_id, parent_conversation_id, parent_turn_key, agent_type, room_id,
                        run_id, generation, root_task_id, status, result_text, result_state,
                        created_at, updated_at, owner_instance
                     ) VALUES (?, ?, 'turn', 'codex', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    [
                        task.into(),
                        binding.conversation_id.into(),
                        self.room.id.clone().into(),
                        RUN_ID.into(),
                        GENERATION.into(),
                        task.into(),
                        status.into(),
                        result.map(str::to_owned).into(),
                        result_state.into(),
                        TIMESTAMP.into(),
                        TIMESTAMP.into(),
                        owner.map(str::to_owned).into(),
                    ],
                ))
                .await
                .unwrap();
        }
        (binding.conversation_id, unrelated)
    }

    async fn delegation_audit(&self, task: &str) -> QueryResult {
        self.app.db.conn.query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT status, result_text, generation, stop_reason, error_code FROM delegation_task
             WHERE task_id = ? AND room_id = ?",
            [task.into(), self.room.id.clone().into()],
        ))
        .await
        .unwrap()
        .expect("deletion keeps the delegation audit row")
    }
}

#[derive(Clone, Copy)]
enum Control {
    Collect,
    Stop,
}

struct Contract {
    http: TestServer,
    desktop: RoomFixture,
    web: RoomFixture,
}

impl Contract {
    async fn new() -> Self {
        Self::with_workspace(None).await
    }

    async fn with_workspace(workspace: Option<&Path>) -> Self {
        let desktop = RoomFixture::with_workspace(workspace).await;
        let web = RoomFixture::with_workspace(workspace).await;
        let router = build_router(
            web.app.clone(),
            TOKEN.into(),
            web.app.data_dir.clone(),
            web.app.web_server_state.shutdown_signal(),
        );
        let http = TestServer::new(router).unwrap();
        Self { http, desktop, web }
    }

    fn fixtures(&self) -> [&RoomFixture; 2] {
        [&self.desktop, &self.web]
    }

    async fn seed_active_runs(&self) {
        for fixture in self.fixtures() {
            fixture.seed_active_run().await;
        }
    }

    async fn compare<T: Serialize>(
        &self,
        command: &str,
        request: Value,
        desktop: Result<T, AppCommandError>,
        expected_status: StatusCode,
    ) -> Value {
        let response = self
            .http
            .post(&format!("/api/{command}"))
            .authorization_bearer(TOKEN)
            .json(&request)
            .await;
        assert_eq!(
            response.status_code(),
            expected_status,
            "{command}: {}",
            response.text()
        );
        let web = response.json::<Value>();
        // Tauri serializes the resolved value or rejected AppCommandError separately.
        let desktop = if expected_status.is_success() {
            serde_json::to_value(desktop.expect("desktop command succeeded")).unwrap()
        } else {
            let Err(error) = desktop else {
                panic!("desktop {command} should have failed")
            };
            serde_json::to_value(error).unwrap()
        };
        assert_eq!(web, desktop, "{command} serialization drift");
        web
    }

    async fn control(
        &self,
        action: Control,
        request: impl Fn(&str) -> Value,
        expected_status: StatusCode,
    ) -> Value {
        let command = match action {
            Control::Collect => "group_chat_collect",
            Control::Stop => "group_chat_stop_round",
        };
        let desktop = request(&self.desktop.room.id);
        let parsed = group_chat::room_run::parse_control_request(desktop.get("request").cloned());
        let state = self.desktop.app.as_ref();
        let result = match (parsed, action) {
            (Err(error), _) => Err(error),
            (Ok(payload), Control::Collect) => {
                group_chat::group_chat_collect_core(state, payload).await
            }
            (Ok(payload), Control::Stop) => {
                group_chat::group_chat_stop_round_core(state, payload).await
            }
        };
        self.compare(command, request(&self.web.room.id), result, expected_status)
            .await
    }

    async fn get_run(&self) -> Value {
        self.compare(
            "group_chat_get_room_run",
            json!({"roomId": self.web.room.id}),
            group_chat::group_chat_get_room_run_core(
                self.desktop.app.as_ref(),
                self.desktop.room.id.clone(),
            )
            .await,
            StatusCode::OK,
        )
        .await
    }

    async fn delete_room(&self, expected_status: StatusCode) -> Value {
        self.compare(
            "group_chat_delete_room",
            json!({"id": self.web.room.id}),
            group_chat::group_chat_delete_room_core(
                self.desktop.app.as_ref(),
                self.desktop.room.id.clone(),
            )
            .await,
            expected_status,
        )
        .await
    }

    async fn assert_saved_status(&self, wire: &Value, state: &str) -> i64 {
        let (revision, desktop_state) = self.desktop.persisted_run().await;
        assert_eq!(desktop_state, state);
        assert_eq!(self.web.persisted_run().await, (revision, desktop_state));
        assert_eq!(wire, &expected_status(state, revision));
        revision
    }
}

fn control_request(room_id: &str, request_id: &str) -> Value {
    json!({"request": {
        "roomId": room_id,
        "runId": RUN_ID,
        "generation": GENERATION.to_string(),
        "requestId": request_id,
    }})
}

fn expected_status(state: &str, revision: i64) -> Value {
    json!({
        "runId": RUN_ID,
        "generation": GENERATION.to_string(),
        "stateRev": revision.to_string(),
        "state": state,
        "remainingCount": 0,
    })
}

async fn assert_invalidation(events: &mut Receiver<WebEvent>, room_id: &str) {
    let event = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let event = events.recv().await.unwrap();
            if event.channel == "group-chat://run-changed" {
                return event;
            }
        }
    })
    .await
    .expect("room run change invalidates clients");
    assert_eq!(event.payload.as_ref(), &json!({"roomId": room_id}));
}

#[tokio::test]
async fn collect_and_stop_round_share_the_status_and_exact_replay_contract() {
    let contract = Contract::new().await;
    assert_eq!(contract.get_run().await, Value::Null);
    contract.seed_active_runs().await;
    assert_eq!(
        contract.get_run().await,
        expected_status("active", INITIAL_REVISION)
    );

    let [mut desktop_events, mut web_events] = contract
        .fixtures()
        .map(|fixture| fixture.app.event_broadcaster.subscribe());
    let collect = |room: &str| control_request(room, "collect-1");
    let stop = |room: &str| control_request(room, "stop-1");
    let collected = contract
        .control(Control::Collect, collect, StatusCode::OK)
        .await;
    let collected_rev = contract.assert_saved_status(&collected, "collecting").await;
    assert!(collected_rev > INITIAL_REVISION);
    assert_invalidation(&mut desktop_events, &contract.desktop.room.id).await;
    assert_invalidation(&mut web_events, &contract.web.room.id).await;
    assert_eq!(contract.get_run().await, collected);

    let stopped = contract.control(Control::Stop, stop, StatusCode::OK).await;
    let stopped_rev = contract.assert_saved_status(&stopped, "stopped").await;
    assert!(stopped_rev > collected_rev);

    // Retried requests return their original receipts even as the current run advances.
    assert_eq!(
        contract
            .control(Control::Collect, collect, StatusCode::OK)
            .await,
        collected
    );
    assert_eq!(
        contract.control(Control::Stop, stop, StatusCode::OK).await,
        stopped
    );
    assert_eq!(contract.get_run().await, stopped);
    contract.assert_saved_status(&stopped, "stopped").await;
}

#[tokio::test]
async fn control_errors_share_400_404_and_409_envelopes_without_mutation() {
    let contract = Contract::new().await;
    contract.seed_active_runs().await;

    for action in [Control::Collect, Control::Stop] {
        let missing_request = contract
            .control(action, |_| json!({}), StatusCode::BAD_REQUEST)
            .await;
        assert_eq!(missing_request["code"], "invalid_input");
        for (field, value, status, code) in [
            (
                "requestId",
                json!(" "),
                StatusCode::BAD_REQUEST,
                "invalid_input",
            ),
            (
                "generation",
                json!("09007199254740993"),
                StatusCode::BAD_REQUEST,
                "invalid_input",
            ),
            (
                "generation",
                json!(GENERATION),
                StatusCode::BAD_REQUEST,
                "invalid_input",
            ),
            (
                "roomId",
                json!(MISSING_ID),
                StatusCode::NOT_FOUND,
                "not_found",
            ),
            (
                "runId",
                json!(MISSING_ID),
                StatusCode::NOT_FOUND,
                "not_found",
            ),
            (
                "generation",
                json!((GENERATION - 1).to_string()),
                StatusCode::NOT_FOUND,
                "not_found",
            ),
        ] {
            let invalid = |room: &str| {
                let mut body = control_request(room, "validation-test");
                body["request"][field] = value.clone();
                body
            };
            let error = contract.control(action, invalid, status).await;
            assert_eq!(error["code"], code, "{field}");
        }
    }
    let active = expected_status("active", INITIAL_REVISION);
    contract.assert_saved_status(&active, "active").await;

    let collect = |room: &str| control_request(room, "reused-id");
    let collected = contract
        .control(Control::Collect, collect, StatusCode::OK)
        .await;
    let other_generation = |room: &str| {
        let mut body = collect(room);
        body["request"]["generation"] = json!((GENERATION - 1).to_string());
        body
    };
    let generation_error = contract
        .control(Control::Collect, other_generation, StatusCode::CONFLICT)
        .await;
    let command_error = contract
        .control(Control::Stop, collect, StatusCode::CONFLICT)
        .await;
    assert_eq!(generation_error["code"], "idempotency_conflict");
    assert_eq!(command_error["code"], "idempotency_conflict");
    contract.assert_saved_status(&collected, "collecting").await;
}

#[tokio::test]
async fn delete_contract_returns_conflict_then_null_and_preserves_audit() {
    let contract = Contract::new().await;
    contract.seed_active_runs().await;
    let conversations = [
        contract.desktop.seed_delete_audit().await,
        contract.web.seed_delete_audit().await,
    ];

    let mut held_leases = Vec::new();
    for fixture in contract.fixtures() {
        held_leases.push(
            group_chat::authority::reserve_wiki(
                &fixture.app.db.conn,
                &fixture.app.data_dir,
                &fixture.room.id,
            )
            .await
            .unwrap(),
        );
    }
    let deleting = contract.delete_room(StatusCode::CONFLICT).await;
    assert_eq!(deleting["code"], "room_deleting");
    for (fixture, (owned, _)) in contract.fixtures().into_iter().zip(conversations) {
        let row = conversation::Entity::find_by_id(owned)
            .one(&fixture.app.db.conn)
            .await
            .unwrap()
            .unwrap();
        assert!(row.deleted_at.is_none());
    }
    for lease in held_leases {
        lease.release().await.unwrap();
    }

    assert_eq!(contract.delete_room(StatusCode::OK).await, Value::Null);
    assert_eq!(contract.delete_room(StatusCode::OK).await, Value::Null);
    // Older deletions retained the soft-deleted ownership row without a scope.
    contract
        .web
        .app
        .db
        .conn
        .execute_unprepared("UPDATE group_chat_room_state SET delete_projects_json = NULL")
        .await
        .unwrap();
    assert_eq!(contract.delete_room(StatusCode::OK).await, Value::Null);

    for (fixture, (owned, unrelated)) in contract.fixtures().into_iter().zip(conversations) {
        let db = &fixture.app.db.conn;
        assert!(group_chat::list_rooms(&fixture.app.data_dir)
            .unwrap()
            .is_empty());
        assert!(!Path::new(&fixture.room.collab_dir).exists());
        let (revision, run_state) = fixture.persisted_run().await;
        assert!(revision > INITIAL_REVISION);
        assert_eq!(run_state, "stopped");

        let owned = conversation::Entity::find_by_id(owned)
            .one(db)
            .await
            .unwrap()
            .unwrap();
        assert!(owned.deleted_at.is_some());
        assert_eq!(
            owned.group_room_id.as_deref(),
            Some(fixture.room.id.as_str())
        );
        let unrelated = conversation::Entity::find_by_id(unrelated)
            .one(db)
            .await
            .unwrap()
            .unwrap();
        assert!(unrelated.deleted_at.is_none());

        let audit = fixture.delegation_audit(AUDIT_TASK).await;
        assert_eq!(audit.try_get::<String>("", "status").unwrap(), "completed");
        assert_eq!(
            audit.try_get::<String>("", "result_text").unwrap(),
            AUDIT_RESULT
        );
        assert_eq!(audit.try_get::<i64>("", "generation").unwrap(), GENERATION);

        let orphan = fixture.delegation_audit(ORPHAN_TASK).await;
        assert_eq!(orphan.try_get::<String>("", "status").unwrap(), "canceled");
        assert_eq!(
            orphan.try_get::<String>("", "error_code").unwrap(),
            "canceled"
        );
        assert_eq!(
            orphan.try_get::<String>("", "stop_reason").unwrap(),
            "room_deleted"
        );
    }
}

#[tokio::test]
async fn repeated_deletion_of_an_unused_room_requires_current_web_workspace_access() {
    let workspace = tempfile::tempdir().unwrap();
    let contract = Contract::with_workspace(Some(workspace.path())).await;
    let path = workspace.path().to_string_lossy();
    test_helpers::seed_folder(&contract.desktop.app.db, &path).await;
    let web_folder = test_helpers::seed_folder(&contract.web.app.db, &path).await;
    assert_eq!(contract.delete_room(StatusCode::OK).await, Value::Null);
    assert_eq!(contract.delete_room(StatusCode::OK).await, Value::Null);
    crate::db::service::folder_service::soft_delete_folder(&contract.web.app.db.conn, web_folder)
        .await
        .unwrap();
    for id in [contract.web.room.id.as_str(), MISSING_ID] {
        let response = contract
            .http
            .post("/api/group_chat_delete_room")
            .authorization_bearer(TOKEN)
            .json(&json!({"id": id}))
            .await;
        response.assert_status(StatusCode::NOT_FOUND);
        assert_eq!(response.json::<Value>()["code"], "not_found");
    }
}

#[tokio::test]
async fn room_controls_hide_unregistered_workspaces_before_recovery_or_mutation() {
    let workspace = tempfile::tempdir().unwrap();
    let fixture = RoomFixture::with_workspace(Some(workspace.path())).await;
    fixture.seed_active_run().await;
    let conn = &fixture.app.db.conn;
    conn.execute_unprepared(
        "UPDATE room_run SET control_outbox_json =
            '[{\"kind\":\"foreground\",\"settled\":\"end_turn\",\"steering_claimed\":false}]'",
    )
    .await
    .unwrap();
    let router = build_router(
        fixture.app.clone(),
        TOKEN.into(),
        fixture.app.data_dir.clone(),
        fixture.app.web_server_state.shutdown_signal(),
    );
    let server = TestServer::new(router).unwrap();
    let request = control_request(&fixture.room.id, "hidden");
    for (command, body) in [
        (
            "group_chat_get_room_run",
            json!({"roomId": fixture.room.id}),
        ),
        ("group_chat_collect", request.clone()),
        ("group_chat_stop_round", request),
        ("group_chat_delete_room", json!({"id": fixture.room.id})),
    ] {
        let response = server
            .post(&format!("/api/{command}"))
            .authorization_bearer(TOKEN)
            .json(&body)
            .await;
        response.assert_status(StatusCode::NOT_FOUND);
        assert_eq!(response.json::<Value>()["code"], "not_found");
        assert_eq!(
            fixture.persisted_run().await,
            (INITIAL_REVISION, "active".into())
        );
        assert!(!group_chat::list_rooms(&fixture.app.data_dir).unwrap()[0].deleting);
    }
    test_helpers::seed_folder(&fixture.app.db, &workspace.path().to_string_lossy()).await;
    let visible = server
        .post("/api/group_chat_get_room_run")
        .authorization_bearer(TOKEN)
        .json(&json!({"roomId": fixture.room.id}))
        .await;
    visible.assert_status_ok();
    assert_eq!(visible.json::<Value>()["state"], "completed");
}

#[tokio::test]
async fn permission_denied_uses_the_shared_403_error_mapping() {
    // Room controls have no separate 403 branch. Exercise the shared HTTP error conversion.
    let error = AppCommandError::permission_denied("Operation denied")
        .with_detail("Authorization rejected the operation")
        .with_data(json!({"scope": "test"}));
    let desktop = serde_json::to_value(&error).unwrap();
    let response = error.into_response();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    let web: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(web, desktop);
    assert_eq!(web["code"], "permission_denied");
}
