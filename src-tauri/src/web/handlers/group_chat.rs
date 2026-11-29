use std::{path::Path, sync::Arc};

use axum::{extract::Extension, Json};
use serde::Deserialize;

use crate::{
    app_error::AppCommandError,
    app_state::AppState,
    group_chat::{self, command_error, run_blocking},
    models::group_chat::{
        CollabWikiEntry, CollabWikiFilePreview, CreateGroupChatRoomRequest, GroupChatRoom,
        SyncGroupTaskRequest, SyncGroupTaskResponse, UpdateGroupChatRoomRequest,
        WorkBuddyExpertTeamTemplate,
    },
};

use super::todo::ensure_web_path_allowed;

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
    Json(RequestParams { mut request }): Json<RequestParams<CreateGroupChatRoomRequest>>,
) -> Result<Json<GroupChatRoom>, AppCommandError> {
    if let Some(path) = request
        .workspace_path
        .as_deref()
        .filter(|path| !path.trim().is_empty())
    {
        let resolved = ensure_web_path_allowed(&state, Path::new(path))
            .await
            .map_err(command_error)?;
        request.workspace_path =
            Some(resolved.into_os_string().into_string().map_err(|_| {
                AppCommandError::invalid_input("Workspace path is not valid UTF-8")
            })?);
    }
    let dir = state.data_dir.clone();
    Ok(Json(
        run_blocking(move || group_chat::create_room(&dir, request)).await?,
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
    let dir = state.data_dir.clone();
    Ok(Json(
        run_blocking(move || group_chat::sync_task(&dir, request)).await?,
    ))
}

pub async fn group_chat_list_wiki(
    Extension(state): Extension<Arc<AppState>>,
    Json(RoomParams { room_id }): Json<RoomParams>,
) -> Result<Json<Vec<CollabWikiEntry>>, AppCommandError> {
    let dir = state.data_dir.clone();
    Ok(Json(
        run_blocking(move || group_chat::list_wiki_entries(&dir, &room_id)).await?,
    ))
}

pub async fn group_chat_read_wiki_file(
    Extension(state): Extension<Arc<AppState>>,
    Json(ReadWikiFileParams {
        room_id,
        relative_path,
    }): Json<ReadWikiFileParams>,
) -> Result<Json<CollabWikiFilePreview>, AppCommandError> {
    let dir = state.data_dir.clone();
    Ok(Json(
        run_blocking(move || group_chat::read_wiki_file(&dir, &room_id, &relative_path)).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app_error::AppErrorCode, db};
    use serde_json::json;
    use std::fs;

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
            let params = serde_json::from_value(json!({
                "request": {
                    "title": "Web room",
                    "mode": "group",
                    "lead": {
                        "id": "lead", "name": "Lead", "role": "Coordinator", "agentType": "codex",
                        "strengths": [], "color": "#2563eb", "short": "L"
                    },
                    "members": [],
                    "workspacePath": path.to_str().unwrap()
                }
            }))
            .unwrap();
            group_chat_create_room(Extension(state.clone()), Json(params))
        };

        let error = create(&unregistered).await.unwrap_err();
        assert!(matches!(error.code, AppErrorCode::InvalidInput));
        assert!(!unregistered.join(".codeg").exists());
        for path in [&data, &nested] {
            let Json(room) = create(path).await.unwrap();
            assert!(Path::new(&room.collab_dir).starts_with(path));
        }
    }
}
