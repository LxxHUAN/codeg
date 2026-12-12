use std::sync::Arc;

use axum::{
    extract::{rejection::JsonRejection, Extension},
    Json,
};
use serde::Deserialize;

use crate::{
    app_error::AppCommandError,
    app_state::AppState,
    group_chat::{self, registered_workspace_paths, room_run::GroupChatRuntime, run_blocking},
    models::group_chat::{
        CollabWikiEntry, CollabWikiFilePreview, CreateGroupChatRoomRequest, GroupChatBinding,
        GroupChatContinueRequest, GroupChatDelivery, GroupChatListMessagesRequest, GroupChatRoom,
        GroupChatMentionPolicySnapshot, GroupChatSetMentionPolicyRequest,
        GroupChatRunControlRequest, GroupChatRunStatus, GroupChatSendReceipt, GroupChatSendRequest,
        GroupChatSendResult, GroupChatTimelineControl, GroupChatTimelinePage,
        RebindGroupChatFolderRequest, RebindGroupChatFolderResponse, SyncGroupTaskRequest,
        SyncGroupTaskResponse, UpdateGroupChatRoomRequest, WorkBuddyExpertTeamTemplate,
    },
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestParams<T> {
    request: T,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdParams {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRoomParams {
    id: String,
    request: UpdateGroupChatRoomRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomParams {
    room_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BindingParams {
    room_id: String,
    #[serde(default)]
    existing_only: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadWikiFileParams {
    room_id: String,
    relative_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendReceiptParams {
    room_id: String,
    client_message_id: String,
}

pub async fn group_chat_list_rooms(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<GroupChatRoom>>, AppCommandError> {
    let rooms = group_chat::list_rooms_authoritative(&state.db.conn, &state.data_dir).await?;
    let mut visible = Vec::with_capacity(rooms.len());
    for room in rooms {
        if group_chat::timeline::authorized_room(&GroupChatRuntime::for_web(&state), &room.id)
            .await
            .is_ok()
        {
            visible.push(room);
        }
    }
    Ok(Json(visible))
}

pub async fn group_chat_create_room(
    Extension(state): Extension<Arc<AppState>>,
    Json(RequestParams { request }): Json<RequestParams<CreateGroupChatRoomRequest>>,
) -> Result<Json<GroupChatRoom>, AppCommandError> {
    Ok(Json(
        group_chat::create_group_chat_room(&state.db.conn, state.data_dir.clone(), request, true)
            .await?,
    ))
}

pub async fn group_chat_update_room(
    Extension(state): Extension<Arc<AppState>>,
    Json(UpdateRoomParams { id, request }): Json<UpdateRoomParams>,
) -> Result<Json<GroupChatRoom>, AppCommandError> {
    group_chat::timeline::authorized_room(&GroupChatRuntime::for_web(&state), &id).await?;
    Ok(Json(
        group_chat::update_room_authoritative(&state.db.conn, &state.data_dir, &id, request)
            .await?,
    ))
}

pub async fn group_chat_rebind_folder(
    Extension(state): Extension<Arc<AppState>>,
    Json(RequestParams { request }): Json<RequestParams<RebindGroupChatFolderRequest>>,
) -> Result<Json<RebindGroupChatFolderResponse>, AppCommandError> {
    Ok(Json(
        group_chat::rebind_folder(
            state.db.conn.clone(),
            state.emitter.clone(),
            state.connection_manager.clone_ref(),
            state.data_dir.clone(),
            request,
            true,
        )
        .await?,
    ))
}

pub async fn ensure_group_chat_binding(
    Extension(state): Extension<Arc<AppState>>,
    Json(BindingParams {
        room_id,
        existing_only,
    }): Json<BindingParams>,
) -> Result<Json<Option<GroupChatBinding>>, AppCommandError> {
    group_chat::timeline::authorized_room(&GroupChatRuntime::for_web(&state), &room_id).await?;
    let binding = if existing_only {
        group_chat::get_group_chat_binding(
            state.db.conn.clone(),
            state.emitter.clone(),
            state.data_dir.clone(),
            room_id,
        )
        .await?
    } else {
        Some(
            group_chat::ensure_group_chat_binding(
                state.db.conn.clone(),
                state.emitter.clone(),
                state.data_dir.clone(),
                room_id,
            )
            .await?,
        )
    };
    Ok(Json(binding))
}

pub async fn group_chat_send_receipt(
    Extension(state): Extension<Arc<AppState>>,
    Json(SendReceiptParams {
        room_id,
        client_message_id,
    }): Json<SendReceiptParams>,
) -> Result<Json<Option<GroupChatSendReceipt>>, AppCommandError> {
    group_chat::timeline::authorized_room(&GroupChatRuntime::for_web(&state), &room_id).await?;
    Ok(Json(
        group_chat::group_chat_send_receipt(
            &state.db.conn,
            state.data_dir.clone(),
            room_id,
            client_message_id,
        )
        .await?,
    ))
}

pub async fn group_chat_delete_room(
    Extension(state): Extension<Arc<AppState>>,
    Json(IdParams { id }): Json<IdParams>,
) -> Result<Json<()>, AppCommandError> {
    group_chat::group_chat_delete_room_core(GroupChatRuntime::for_web(&state), id).await?;
    Ok(Json(()))
}

pub async fn group_chat_get_room_run(
    Extension(state): Extension<Arc<AppState>>,
    Json(RoomParams { room_id }): Json<RoomParams>,
) -> Result<Json<Option<GroupChatRunStatus>>, AppCommandError> {
    group_chat::group_chat_get_room_run_core(GroupChatRuntime::for_web(&state), room_id)
        .await
        .map(Json)
}

pub async fn group_chat_collect(
    Extension(state): Extension<Arc<AppState>>,
    body: Result<Json<RequestParams<serde_json::Value>>, JsonRejection>,
) -> Result<Json<GroupChatRunStatus>, AppCommandError> {
    let request =
        group_chat::room_run::parse_control_request(body.ok().map(|body| body.0.request))?;
    group_chat::group_chat_collect_core(GroupChatRuntime::for_web(&state), request)
        .await
        .map(Json)
}

pub async fn group_chat_stop_round(
    Extension(state): Extension<Arc<AppState>>,
    body: Result<Json<RequestParams<serde_json::Value>>, JsonRejection>,
) -> Result<Json<GroupChatRunStatus>, AppCommandError> {
    let request =
        group_chat::room_run::parse_control_request(body.ok().map(|body| body.0.request))?;
    group_chat::group_chat_stop_round_core(GroupChatRuntime::for_web(&state), request)
        .await
        .map(Json)
}

pub async fn group_chat_list_workbuddy_teams(
) -> Result<Json<Vec<WorkBuddyExpertTeamTemplate>>, AppCommandError> {
    Ok(Json(
        run_blocking(|| Ok(group_chat::list_workbuddy_teams())).await?,
    ))
}

fn timeline_params<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, AppCommandError> {
    body.map(|json| json.0)
        .map_err(|_| AppCommandError::invalid_input("Invalid group chat request"))
}

pub async fn group_chat_send(
    Extension(state): Extension<Arc<AppState>>,
    body: Result<Json<RequestParams<GroupChatSendRequest>>, JsonRejection>,
) -> Result<Json<GroupChatSendResult>, AppCommandError> {
    group_chat::timeline::send(
        GroupChatRuntime::for_web(&state),
        timeline_params(body)?.request,
        None,
    )
    .await
    .map(Json)
}

pub async fn group_chat_continue_round(
    Extension(state): Extension<Arc<AppState>>,
    body: Result<Json<RequestParams<GroupChatContinueRequest>>, JsonRejection>,
) -> Result<Json<GroupChatSendResult>, AppCommandError> {
    let request = timeline_params(body)?.request;
    group_chat::timeline::send(
        GroupChatRuntime::for_web(&state),
        request.send,
        Some((request.previous_run_id, request.expected_state_rev)),
    )
    .await
    .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryParams {
    room_id: String,
    run_id: String,
    client_message_id: Option<String>,
}

pub async fn group_chat_set_mention_policy(
    Extension(state): Extension<Arc<AppState>>,
    body: Result<Json<RequestParams<GroupChatSetMentionPolicyRequest>>, JsonRejection>,
) -> Result<Json<GroupChatMentionPolicySnapshot>, AppCommandError> {
    group_chat::timeline::mention::set_policy(GroupChatRuntime::for_web(&state), timeline_params(body)?.request)
        .await.map(Json)
}

pub async fn group_chat_request_summary(
    Extension(state): Extension<Arc<AppState>>,
    body: Result<Json<RequestParams<GroupChatRunControlRequest>>, JsonRejection>,
) -> Result<Json<GroupChatDelivery>, AppCommandError> {
    group_chat::timeline::request_summary(GroupChatRuntime::for_web(&state), timeline_params(body)?.request)
        .await.map(Json)
}

pub async fn group_chat_get_delivery_receipts(
    Extension(state): Extension<Arc<AppState>>,
    body: Result<Json<DeliveryParams>, JsonRejection>,
) -> Result<Json<Vec<GroupChatDelivery>>, AppCommandError> {
    let p = timeline_params(body)?;
    group_chat::timeline::get_deliveries(
        GroupChatRuntime::for_web(&state),
        p.room_id,
        p.run_id,
        p.client_message_id,
    )
    .await
    .map(Json)
}

pub async fn group_chat_list_messages(
    Extension(state): Extension<Arc<AppState>>,
    body: Result<Json<GroupChatListMessagesRequest>, JsonRejection>,
) -> Result<Json<GroupChatTimelinePage>, AppCommandError> {
    group_chat::timeline::list(GroupChatRuntime::for_web(&state), timeline_params(body)?)
        .await
        .map(Json)
}

pub async fn group_chat_publish_blind(
    Extension(state): Extension<Arc<AppState>>,
    body: Result<Json<RequestParams<GroupChatRunControlRequest>>, JsonRejection>,
) -> Result<Json<GroupChatTimelineControl>, AppCommandError> {
    group_chat::timeline::publish_blind(
        GroupChatRuntime::for_web(&state),
        timeline_params(body)?.request,
    )
    .await
    .map(Json)
}

pub async fn group_chat_read_legacy_history(
    Extension(state): Extension<Arc<AppState>>,
    body: Result<Json<RoomParams>, JsonRejection>,
) -> Result<Json<Option<crate::models::DbConversationDetail>>, AppCommandError> {
    group_chat::timeline::read_legacy(
        GroupChatRuntime::for_web(&state),
        timeline_params(body)?.room_id,
    )
    .await
    .map(Json)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageSessionParams {
    room_id: String,
    message_id: String,
}

pub async fn group_chat_read_message_session(
    Extension(state): Extension<Arc<AppState>>,
    body: Result<Json<MessageSessionParams>, JsonRejection>,
) -> Result<Json<Option<crate::models::DbConversationDetail>>, AppCommandError> {
    let p = timeline_params(body)?;
    group_chat::timeline::read_message_session(
        GroupChatRuntime::for_web(&state),
        p.room_id,
        p.message_id,
    )
    .await
    .map(Json)
}

pub async fn group_chat_sync_task(
    Extension(state): Extension<Arc<AppState>>,
    Json(RequestParams { request }): Json<RequestParams<SyncGroupTaskRequest>>,
) -> Result<Json<SyncGroupTaskResponse>, AppCommandError> {
    let roots = registered_workspace_paths(&state.db.conn).await?;
    group_chat::timeline::authorized_room(&GroupChatRuntime::for_web(&state), &request.room_id)
        .await?;
    group_chat::sync_task_core(&state.db.conn, &state.data_dir, request, Some(roots))
        .await
        .map(Json)
}

pub async fn group_chat_list_wiki(
    Extension(state): Extension<Arc<AppState>>,
    Json(RoomParams { room_id }): Json<RoomParams>,
) -> Result<Json<Vec<CollabWikiEntry>>, AppCommandError> {
    let roots = registered_workspace_paths(&state.db.conn).await?;
    group_chat::timeline::authorized_room(&GroupChatRuntime::for_web(&state), &room_id).await?;
    group_chat::list_wiki_entries_core(&state.db.conn, &state.data_dir, &room_id, Some(roots))
        .await
        .map(Json)
}

pub async fn group_chat_read_wiki_file(
    Extension(state): Extension<Arc<AppState>>,
    Json(ReadWikiFileParams {
        room_id,
        relative_path,
    }): Json<ReadWikiFileParams>,
) -> Result<Json<CollabWikiFilePreview>, AppCommandError> {
    let roots = registered_workspace_paths(&state.db.conn).await?;
    group_chat::timeline::authorized_room(&GroupChatRuntime::for_web(&state), &room_id).await?;
    group_chat::read_wiki_file_core(
        &state.db.conn,
        &state.data_dir,
        &room_id,
        &relative_path,
        Some(roots),
    )
    .await
    .map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::group_chat::GroupChatWikiLocation;
    use crate::{
        app_error::AppErrorCode,
        db::{self, service::folder_service},
    };
    use serde_json::{json, Value};
    use std::{fs, path::Path};

    fn room_params(fields: Value) -> RequestParams<CreateGroupChatRoomRequest> {
        let mut request = json!({
            "title": "Web room", "mode": "group",
            "lead": { "id": "lead", "name": "Lead", "role": "Coordinator", "agentType": "codex",
                      "strengths": [], "persona": "Reviewer", "color": "#2563eb", "short": "L" },
            "members": []
        });
        request
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        serde_json::from_value(json!({"request": request})).unwrap()
    }

    #[tokio::test]
    async fn group_chat_web_binding_is_idempotent_for_concurrent_windows() {
        use crate::db::entities::conversation;
        use sea_orm::{EntityTrait, PaginatorTrait};

        let temp = tempfile::tempdir().unwrap();
        let db = db::test_helpers::fresh_in_memory_db().await;
        let state = Arc::new(AppState::new_for_test(db, temp.path().to_path_buf()));
        let Json(room) =
            group_chat_create_room(Extension(state.clone()), Json(room_params(json!({}))))
                .await
                .unwrap();
        let bind = || {
            ensure_group_chat_binding(
                Extension(state.clone()),
                Json(serde_json::from_value(json!({"roomId": &room.id})).unwrap()),
            )
        };
        let (left, right) = tokio::join!(bind(), bind());
        let (Json(Some(left)), Json(Some(right))) = (left.unwrap(), right.unwrap()) else {
            panic!("both requests should return a binding");
        };
        assert_eq!(left.conversation_id, right.conversation_id);
        assert_eq!(left.folder_id, right.folder_id);
        assert_eq!(left.working_dir, right.working_dir);
        assert!(Path::new(&left.working_dir).is_dir());
        assert!(left.first_turn && right.first_turn);
        assert_eq!(
            conversation::Entity::find()
                .count(&state.db.conn)
                .await
                .unwrap(),
            1
        );
        assert_eq!(left.room.conversation_id, Some(left.conversation_id));

        let Json(missing) = group_chat_send_receipt(
            Extension(state),
            Json(
                serde_json::from_value(json!({"roomId": room.id, "clientMessageId": "unknown"}))
                    .unwrap(),
            ),
        )
        .await
        .unwrap();
        assert!(missing.is_none());
    }

    #[tokio::test]
    async fn group_chat_web_acp_failure_is_queryable_by_the_client_token() {
        let temp = tempfile::tempdir().unwrap();
        let db = db::test_helpers::fresh_in_memory_db().await;
        let state = Arc::new(AppState::new_for_test(db, temp.path().to_path_buf()));
        let Json(room) = group_chat_create_room(
            Extension(state.clone()),
            Json(room_params(json!({ "mode": "team" }))),
        )
        .await
        .unwrap();
        let Json(Some(binding)) = ensure_group_chat_binding(
            Extension(state.clone()),
            Json(BindingParams {
                room_id: room.id.clone(),
                existing_only: false,
            }),
        )
        .await
        .unwrap() else {
            panic!("expected a binding")
        };
        let body = json!({
            "connectionId": "stale-connection",
            "conversationId": binding.conversation_id,
            "folderId": binding.folder_id,
            "clientMessageId": "group-web-1",
            "blocks": [{"type": "text", "text": "Review"}],
            "trackTodoGoal": false,
            "groupChatContext": {"roomId": room.id, "taskContent": "Review"}
        });
        let error = super::super::acp::acp_prompt(
            Extension(state.clone()),
            Json(serde_json::from_value(body).unwrap()),
        )
        .await
        .unwrap_err();
        assert!(matches!(error.code, AppErrorCode::GroupChatNotSent));
        assert!(error.message.contains("stale-connection"));
        let Json(receipt) = group_chat_send_receipt(
            Extension(state),
            Json(SendReceiptParams {
                room_id: room.id,
                client_message_id: "group-web-1".into(),
            }),
        )
        .await
        .unwrap();
        let receipt = receipt.unwrap();
        assert_eq!(receipt.connection_id, "stale-connection");
        assert_eq!(
            receipt.status,
            crate::models::group_chat::GroupChatSendStatus::NotSent
        );
        let task = Path::new(&room.collab_dir).join("task.md");
        assert_eq!(fs::read_to_string(task).unwrap(), "# 任务\n");
    }

    #[tokio::test]
    async fn group_chat_http_rejects_a_legacy_binding_edit_and_stale_acp_requests() {
        let temp = tempfile::tempdir().unwrap();
        let db = db::test_helpers::fresh_in_memory_db().await;
        let state = Arc::new(AppState::new_for_test(db, temp.path().to_path_buf()));
        let Json(room) =
            group_chat_create_room(Extension(state.clone()), Json(room_params(json!({}))))
                .await
                .unwrap();
        let binding = group_chat::ensure_group_chat_binding(
            state.db.conn.clone(),
            state.emitter.clone(),
            state.data_dir.clone(),
            room.id.clone(),
        )
        .await
        .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api", listener.local_addr().unwrap());
        let token = "group-chat-stage-one-test";
        let shutdown = state.web_server_state.shutdown_signal();
        let router =
            crate::web::router::build_router(state, token.into(), temp.path().to_owned(), shutdown);
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let post = |path: &str, body: serde_json::Value| {
            client
                .post(format!("{base}/{path}"))
                .bearer_auth(token)
                .json(&body)
                .send()
        };
        let update = post(
            "group_chat_update_room",
            json!({
                "id": room.id, "request": { "conversationId": 123 }
            }),
        )
        .await
        .unwrap();
        assert_eq!(update.status().as_u16(), 400);
        assert_eq!(
            update.json::<serde_json::Value>().await.unwrap()["code"],
            "invalid_input"
        );
        let deleted = post("group_chat_delete_room", json!({"id": room.id}))
            .await
            .unwrap();
        assert!(deleted.status().is_success());
        assert_eq!(
            deleted.json::<serde_json::Value>().await.unwrap(),
            serde_json::Value::Null
        );
        let gone = post("group_chat_delete_room", json!({"id": room.id}))
            .await
            .unwrap();
        assert!(gone.status().is_success());
        assert_eq!(
            gone.json::<serde_json::Value>().await.unwrap(),
            serde_json::Value::Null
        );
        for (path, body) in [
            (
                "acp/prompt",
                json!({
                    "connectionId": "old-window", "conversationId": binding.conversation_id,
                    "folderId": binding.folder_id, "blocks": [{"type": "text", "text": "Continue"}]
                }),
            ),
            (
                "acp_connect",
                json!({
                    "agentType": "codex", "conversationId": binding.conversation_id,
                    "workingDir": binding.working_dir
                }),
            ),
        ] {
            let result = post(path, body).await.unwrap();
            assert_eq!(result.status(), axum::http::StatusCode::NOT_FOUND, "{path}");
            assert_eq!(
                result.json::<serde_json::Value>().await.unwrap()["code"],
                "not_found",
                "{path}"
            );
        }
        server.abort();
    }

    #[tokio::test]
    async fn group_chat_create_room_accepts_only_registered_project_roots() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let registered = temp.path().join("registered");
        let unregistered = temp.path().join("unregistered");
        let nested = registered.join("nested");
        for path in [&data, &nested, &unregistered] {
            fs::create_dir_all(path).unwrap();
        }
        let db = db::test_helpers::fresh_in_memory_db().await;
        db::service::folder_service::add_folder(&db.conn, registered.to_str().unwrap())
            .await
            .unwrap();
        let state = Arc::new(AppState::new_for_test(db, data.clone()));
        let create = |path: &Path| {
            let params = room_params(json!({"workspacePath": path}));
            group_chat_create_room(Extension(state.clone()), Json(params))
        };

        for path in [&data, &unregistered] {
            let error = create(path).await.unwrap_err();
            assert!(matches!(error.code, AppErrorCode::PermissionDenied));
            assert!(!path.join("Team_wiki").exists());
        }
        assert_eq!(
            folder_service::list_all_folder_details(&state.db.conn)
                .await
                .unwrap()
                .len(),
            1
        );
        let Json(room) = create(&nested).await.unwrap();
        assert!(Path::new(&room.collab_dir).canonicalize().unwrap()
            .starts_with(nested.join("Team_wiki").canonicalize().unwrap()));
        assert_eq!(room.wiki_location, GroupChatWikiLocation::ProjectTeamWiki);
        let id = room.folder_id.expect("path-only rooms get a folder");
        assert!(!folder_service::is_open(&state.db.conn, id).await.unwrap());
    }

    #[tokio::test]
    async fn group_chat_create_room_resolves_folder_ids_and_checks_custom_web_roots() {
        let temp = tempfile::tempdir_in(crate::db::test_helpers::real_temp_root()).unwrap();
        let data = temp.path().join("data");
        let registered = temp.path().join("registered");
        let nested = registered.join("nested");
        let unregistered = temp.path().join("outside/wiki");
        fs::create_dir_all(&nested).unwrap();
        let db = db::test_helpers::fresh_in_memory_db().await;
        let folder =
            db::service::folder_service::add_folder(&db.conn, registered.to_str().unwrap())
                .await
                .unwrap();
        let state = Arc::new(AppState::new_for_test(db, data.clone()));
        let create =
            |fields| group_chat_create_room(Extension(state.clone()), Json(room_params(fields)));

        let mismatch = create(json!({"folderId": folder.id, "workspacePath": nested}))
            .await
            .unwrap_err();
        assert!(matches!(mismatch.code, AppErrorCode::InvalidInput));
        let missing = create(json!({"folderId": folder.id + 1000}))
            .await
            .unwrap_err();
        assert!(matches!(missing.code, AppErrorCode::NotFound));
        let Json(bound) = create(json!({"folderId": folder.id, "collabRules": "check evidence"}))
            .await
            .unwrap();
        assert_eq!(bound.folder_id, Some(folder.id));
        assert_eq!(
            Path::new(bound.workspace_path.as_deref().unwrap()).canonicalize().unwrap(),
            registered.canonicalize().unwrap()
        );
        assert!(Path::new(&bound.collab_dir).canonicalize().unwrap()
            .starts_with(registered.join("Team_wiki").canonicalize().unwrap()));
        assert_eq!(bound.lead.persona.as_deref(), Some("Reviewer"));
        assert_eq!(bound.collab_rules.as_deref(), Some("check evidence"));

        let error = create(json!({"customWikiDir": unregistered}))
            .await
            .unwrap_err();
        assert!(matches!(error.code, AppErrorCode::InvalidInput));
        assert!(!unregistered.exists());
        for base in [data.join("custom"), nested.join("custom")] {
            let Json(room) = create(json!({"customWikiDir": base})).await.unwrap();
            assert_eq!(room.wiki_location, GroupChatWikiLocation::CustomDir);
            assert_eq!(room.workspace_path, None);
            assert!(Path::new(&room.collab_dir).canonicalize().unwrap()
                .starts_with(base.canonicalize().unwrap()));
        }
    }

    #[tokio::test]
    async fn group_chat_http_rebind_authorizes_both_real_paths_before_registration() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let outside = temp.path().join("outside");
        let root = temp.path().join("registered");
        let target = root.join("project");
        let internal_target = data.join("project");
        for path in [&outside, &target, &internal_target] {
            fs::create_dir_all(path).unwrap();
        }
        let db = db::test_helpers::fresh_in_memory_db().await;
        folder_service::add_folder(&db.conn, root.to_str().unwrap())
            .await
            .unwrap();
        let state = Arc::new(AppState::new_for_test(db, data.clone()));
        let Json(room) =
            group_chat_create_room(Extension(state.clone()), Json(room_params(json!({}))))
                .await
                .unwrap();
        let legacy = group_chat::create_group_chat_room(
            &state.db.conn,
            data.clone(),
            room_params(json!({ "workspacePath": &outside })).request,
            false,
        )
        .await
        .unwrap();
        // A Windows temp path can have an 8.3 alias. Unregister the actual
        // folder saved by the desktop call, then verify the precondition.
        let saved = legacy.workspace_path.as_deref().unwrap();
        assert_eq!(Path::new(saved).canonicalize().unwrap(), outside.canonicalize().unwrap());
        folder_service::remove_folder(&state.db.conn, saved)
            .await
            .unwrap();

        let registered = folder_service::list_all_folder_details(&state.db.conn).await.unwrap();
        assert_eq!(registered.len(), 1);
        assert_eq!(Path::new(&registered[0].path).canonicalize().unwrap(), root.canonicalize().unwrap());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api", listener.local_addr().unwrap());
        let token = "group-chat-binding-test";
        let shutdown = state.web_server_state.shutdown_signal();
        let router = crate::web::router::build_router(state.clone(), token.into(), data, shutdown);
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let post = |room_id: &str, path: &Path| {
            client
                .post(format!("{base}/group_chat_rebind_folder"))
                .bearer_auth(token)
                .json(&json!({
                    "request": {
                        "roomId": room_id, "requestId": "test", "expectedBindingRev": "0",
                        "target": { "path": path }
                    }
                }))
                .send()
        };
        let read_state_rev = || async {
            let page = client
                .post(format!("{base}/group_chat_list_messages"))
                .bearer_auth(token)
                .json(&json!({ "roomId": room.id }))
                .send()
                .await
                .unwrap();
            assert_eq!(page.status(), axum::http::StatusCode::OK);
            page.json::<Value>().await.unwrap()["stateRev"]
                .as_str()
                .unwrap()
                .parse::<i64>()
                .unwrap()
        };
        let initial_state_rev = read_state_rev().await;
        let forbidden = temp.path().join("never-registered");
        fs::create_dir(&forbidden).unwrap();
        #[cfg(any(unix, windows))]
        {
            let alias = target.join("alias");
            #[cfg(unix)]
            std::os::unix::fs::symlink(&forbidden, &alias).unwrap();
            #[cfg(windows)]
            junction::create(&forbidden, &alias).unwrap();
            let result = post(&room.id, &alias).await.unwrap();
            assert_eq!(result.status(), axum::http::StatusCode::FORBIDDEN);
        }
        for result in [
            post(&room.id, &internal_target).await.unwrap(),
            post(&room.id, &forbidden).await.unwrap(),
            post(&legacy.id, &target).await.unwrap(),
        ] {
            assert_eq!(result.status(), axum::http::StatusCode::FORBIDDEN);
            assert_eq!(
                result.json::<Value>().await.unwrap()["code"],
                "permission_denied"
            );
        }
        assert!(folder_service::list_all_folder_details(&state.db.conn)
            .await
            .unwrap()
            .iter()
            .all(|folder| Path::new(&folder.path).canonicalize().unwrap() == root.canonicalize().unwrap()));
        assert_eq!(read_state_rev().await, initial_state_rev);
        let authorized = post(&room.id, &target).await.unwrap();
        assert_eq!(authorized.status(), axum::http::StatusCode::OK);
        let applied = authorized.json::<Value>().await.unwrap();
        assert_eq!(applied["status"], "projected");
        assert_eq!(applied["bindingRev"], "1");
        assert_eq!(
            applied["stateRev"],
            json!((initial_state_rev + 1).to_string())
        );
        assert_eq!(read_state_rev().await, initial_state_rev + 1);
        let id = applied["room"]["folderId"].as_i64().unwrap() as i32;
        assert!(!folder_service::is_open(&state.db.conn, id).await.unwrap());
        let collision = post(&room.id, &forbidden).await.unwrap();
        assert_eq!(collision.status(), axum::http::StatusCode::CONFLICT);
        assert_eq!(
            collision.json::<Value>().await.unwrap()["code"],
            "idempotency_conflict"
        );
        server.abort();
    }

    #[tokio::test]
    async fn group_chat_web_checks_allowed_roots_again_before_accessing_a_saved_wiki() {
        let temp = tempfile::tempdir_in(crate::db::test_helpers::real_temp_root()).unwrap();
        let data = temp.path().join("data");
        let outside = temp.path().join("desktop-wiki");
        let db = db::test_helpers::fresh_in_memory_db().await;
        let state = Arc::new(AppState::new_for_test(db, data.clone()));
        let request = room_params(json!({ "mode": "team", "customWikiDir": &outside })).request;
        let room = group_chat::create_group_chat_room(&state.db.conn, data.clone(), request, false)
            .await
            .unwrap();
        let room_id = room.id.clone();
        folder_service::add_folder(&state.db.conn, outside.to_str().unwrap())
            .await
            .unwrap();
        let Json(preview) = group_chat_read_wiki_file(
            Extension(state.clone()),
            Json(ReadWikiFileParams {
                room_id: room_id.clone(),
                relative_path: "task.md".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(preview.content, "# 任务\n");
        let Json(Some(binding)) = ensure_group_chat_binding(
            Extension(state.clone()),
            Json(BindingParams {
                room_id: room_id.clone(),
                existing_only: false,
            }),
        )
        .await
        .unwrap() else {
            panic!("expected an authorized binding")
        };
        let mut commands = state
            .connection_manager
            .insert_test_connection_live(
                "desktop-wiki-room",
                crate::models::AgentType::Codex,
                Some(binding.working_dir.into()),
                state.emitter.clone(),
            )
            .await;
        state
            .connection_manager
            .get_state("desktop-wiki-room")
            .await
            .unwrap()
            .write()
            .await
            .selection_conversation_id = Some(binding.conversation_id);
        folder_service::remove_folder(&state.db.conn, outside.to_str().unwrap())
            .await
            .unwrap();

        let err = group_chat_list_wiki(
            Extension(state.clone()),
            Json(RoomParams {
                room_id: room_id.clone(),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err.code, AppErrorCode::NotFound));
        let err = group_chat_read_wiki_file(
            Extension(state.clone()),
            Json(ReadWikiFileParams {
                room_id: room_id.clone(),
                relative_path: "task.md".into(),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err.code, AppErrorCode::NotFound));
        let err = group_chat_sync_task(
            Extension(state.clone()),
            Json(RequestParams {
                request: SyncGroupTaskRequest {
                    room_id,
                    user_query: "do not write this into the Wiki".into(),
                },
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err.code, AppErrorCode::NotFound));
        let prompt = json!({
            "connectionId": "desktop-wiki-room",
            "blocks": [{ "type": "text", "text": "Continue" }]
        });
        let err = super::super::acp::acp_prompt(
            Extension(state),
            Json(serde_json::from_value(prompt).unwrap()),
        )
        .await
        .unwrap_err();
        assert!(matches!(err.code, AppErrorCode::NotFound));
        assert!(commands.try_recv().is_err());
        assert_eq!(
            fs::read_to_string(Path::new(&room.collab_dir).join("task.md")).unwrap(),
            "# 任务\n"
        );
    }
}
