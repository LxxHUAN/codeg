use std::{path::PathBuf, sync::Arc};

use axum::{extract::Extension, Json};
use serde::Deserialize;

use crate::{
    app_error::AppCommandError,
    app_state::AppState,
    db::service::folder_service,
    group_chat::{self, command_error, run_blocking},
    models::group_chat::{
        CollabWikiEntry, CollabWikiFilePreview, CreateGroupChatRoomRequest, GroupChatRoom,
        SyncGroupTaskRequest, SyncGroupTaskResponse, UpdateGroupChatRoomRequest,
        WorkBuddyExpertTeamTemplate,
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
pub struct ReadWikiFileParams {
    room_id: String,
    relative_path: String,
}

async fn registered_workspace_paths(state: &AppState) -> Result<Vec<PathBuf>, AppCommandError> {
    Ok(folder_service::list_all_folder_details(&state.db.conn)
        .await
        .map_err(command_error)?
        .into_iter()
        .map(|folder| PathBuf::from(folder.path))
        .collect())
}

pub async fn group_chat_list_rooms(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<Vec<GroupChatRoom>>, AppCommandError> {
    let dir = state.data_dir.clone();
    Ok(Json(
        run_blocking(move || group_chat::list_rooms(&dir)).await?,
    ))
}

pub async fn group_chat_create_room(
    Extension(state): Extension<Arc<AppState>>,
    Json(RequestParams { request }): Json<RequestParams<CreateGroupChatRoomRequest>>,
) -> Result<Json<GroupChatRoom>, AppCommandError> {
    let paths = group_chat::resolve_room_paths(&state.db.conn, &request).await?;
    let roots = registered_workspace_paths(&state).await?;
    let dir = state.data_dir.clone();
    Ok(Json(
        run_blocking(move || {
            group_chat::create_room_with_roots(&dir, request, paths, Some(&roots))
        })
        .await?,
    ))
}

pub async fn group_chat_update_room(
    Extension(state): Extension<Arc<AppState>>,
    Json(UpdateRoomParams { id, request }): Json<UpdateRoomParams>,
) -> Result<Json<GroupChatRoom>, AppCommandError> {
    let dir = state.data_dir.clone();
    Ok(Json(
        run_blocking(move || group_chat::update_room(&dir, &id, request)).await?,
    ))
}

pub async fn group_chat_delete_room(
    Extension(state): Extension<Arc<AppState>>,
    Json(IdParams { id }): Json<IdParams>,
) -> Result<Json<()>, AppCommandError> {
    let dir = state.data_dir.clone();
    run_blocking(move || group_chat::delete_room(&dir, &id)).await?;
    Ok(Json(()))
}

pub async fn group_chat_list_workbuddy_teams(
) -> Result<Json<Vec<WorkBuddyExpertTeamTemplate>>, AppCommandError> {
    Ok(Json(
        run_blocking(|| Ok(group_chat::list_workbuddy_teams())).await?,
    ))
}

pub async fn group_chat_sync_task(
    Extension(state): Extension<Arc<AppState>>,
    Json(RequestParams { request }): Json<RequestParams<SyncGroupTaskRequest>>,
) -> Result<Json<SyncGroupTaskResponse>, AppCommandError> {
    let roots = registered_workspace_paths(&state).await?;
    let dir = state.data_dir.clone();
    Ok(Json(
        run_blocking(move || group_chat::sync_task_with_roots(&dir, request, Some(&roots))).await?,
    ))
}

pub async fn group_chat_list_wiki(
    Extension(state): Extension<Arc<AppState>>,
    Json(RoomParams { room_id }): Json<RoomParams>,
) -> Result<Json<Vec<CollabWikiEntry>>, AppCommandError> {
    let roots = registered_workspace_paths(&state).await?;
    let dir = state.data_dir.clone();
    Ok(Json(
        run_blocking(move || {
            group_chat::list_wiki_entries_with_roots(&dir, &room_id, Some(&roots))
        })
        .await?,
    ))
}

pub async fn group_chat_read_wiki_file(
    Extension(state): Extension<Arc<AppState>>,
    Json(ReadWikiFileParams {
        room_id,
        relative_path,
    }): Json<ReadWikiFileParams>,
) -> Result<Json<CollabWikiFilePreview>, AppCommandError> {
    let roots = registered_workspace_paths(&state).await?;
    let dir = state.data_dir.clone();
    Ok(Json(
        run_blocking(move || {
            group_chat::read_wiki_file_with_roots(&dir, &room_id, &relative_path, Some(&roots))
        })
        .await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::group_chat::GroupChatWikiLocation;
    use crate::{app_error::AppErrorCode, db};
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
    async fn group_chat_create_room_accepts_only_data_or_registered_workspace_paths() {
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

        let error = create(&unregistered).await.unwrap_err();
        assert!(matches!(error.code, AppErrorCode::InvalidInput));
        assert!(!unregistered.join("Team_wiki").exists());
        for path in [&data, &nested] {
            let Json(room) = create(path).await.unwrap();
            assert!(Path::new(&room.collab_dir).starts_with(path.join("Team_wiki")));
            assert_eq!(room.wiki_location, GroupChatWikiLocation::ProjectTeamWiki);
        }
    }

    #[tokio::test]
    async fn group_chat_create_room_resolves_folder_ids_and_checks_custom_web_roots() {
        let temp = tempfile::tempdir().unwrap();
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
        assert_eq!(bound.workspace_path.as_deref(), registered.to_str());
        assert!(Path::new(&bound.collab_dir).starts_with(registered.join("Team_wiki")));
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
            assert!(Path::new(&room.collab_dir).starts_with(&base));
        }
    }

    #[tokio::test]
    async fn group_chat_web_checks_allowed_roots_again_before_accessing_a_saved_wiki() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let outside = temp.path().join("desktop-wiki");
        let db = db::test_helpers::fresh_in_memory_db().await;
        let state = Arc::new(AppState::new_for_test(db, data.clone()));
        let request = room_params(json!({"customWikiDir": &outside})).request;
        let paths = group_chat::resolve_room_paths(&state.db.conn, &request)
            .await
            .unwrap();
        let room = group_chat::create_room(&data, request, paths).unwrap();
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
        assert!(matches!(err.code, AppErrorCode::InvalidInput));
        let err = group_chat_read_wiki_file(
            Extension(state.clone()),
            Json(ReadWikiFileParams {
                room_id: room_id.clone(),
                relative_path: "task.md".into(),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err.code, AppErrorCode::InvalidInput));
        let err = group_chat_sync_task(
            Extension(state),
            Json(RequestParams {
                request: SyncGroupTaskRequest {
                    room_id,
                    user_query: "do not write this into the Wiki".into(),
                },
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err.code, AppErrorCode::InvalidInput));
        assert_eq!(
            fs::read_to_string(Path::new(&room.collab_dir).join("task.md")).unwrap(),
            "# 任务\n"
        );
    }
}
