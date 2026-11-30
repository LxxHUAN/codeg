use std::path::PathBuf;

use tauri::{AppHandle, Manager};

use crate::{
    app_error::AppCommandError,
    group_chat::{self, run_blocking},
    models::group_chat::{
        CollabWikiEntry, CollabWikiFilePreview, CreateGroupChatRoomRequest, GroupChatRoom,
        SyncGroupTaskRequest, SyncGroupTaskResponse, UpdateGroupChatRoomRequest,
        WorkBuddyExpertTeamTemplate,
    },
};

fn data_dir(app: &AppHandle) -> Result<PathBuf, AppCommandError> {
    let fallback = app
        .path()
        .app_data_dir()
        .map_err(|error| AppCommandError::configuration_missing(error.to_string()))?;
    Ok(crate::paths::resolve_effective_data_dir(&fallback))
}

#[tauri::command]
pub async fn group_chat_list_rooms(app: AppHandle) -> Result<Vec<GroupChatRoom>, AppCommandError> {
    let dir = data_dir(&app)?;
    run_blocking(move || group_chat::list_rooms(&dir)).await
}

#[tauri::command]
pub async fn group_chat_create_room(
    app: AppHandle,
    request: CreateGroupChatRoomRequest,
    db: tauri::State<'_, crate::db::AppDatabase>,
) -> Result<GroupChatRoom, AppCommandError> {
    let dir = data_dir(&app)?;
    let paths = group_chat::resolve_room_paths(&db.conn, &request).await?;
    run_blocking(move || group_chat::create_room(&dir, request, paths)).await
}

#[tauri::command]
pub async fn group_chat_update_room(
    app: AppHandle,
    id: String,
    request: UpdateGroupChatRoomRequest,
) -> Result<GroupChatRoom, AppCommandError> {
    let dir = data_dir(&app)?;
    run_blocking(move || group_chat::update_room(&dir, &id, request)).await
}

#[tauri::command]
pub async fn group_chat_delete_room(app: AppHandle, id: String) -> Result<(), AppCommandError> {
    let dir = data_dir(&app)?;
    run_blocking(move || group_chat::delete_room(&dir, &id)).await
}

#[tauri::command]
pub async fn group_chat_list_workbuddy_teams(
) -> Result<Vec<WorkBuddyExpertTeamTemplate>, AppCommandError> {
    run_blocking(|| Ok(group_chat::list_workbuddy_teams())).await
}

#[tauri::command]
pub async fn group_chat_sync_task(
    app: AppHandle,
    request: SyncGroupTaskRequest,
) -> Result<SyncGroupTaskResponse, AppCommandError> {
    let dir = data_dir(&app)?;
    run_blocking(move || group_chat::sync_task(&dir, request)).await
}

#[tauri::command]
pub async fn group_chat_list_wiki(
    app: AppHandle,
    room_id: String,
) -> Result<Vec<CollabWikiEntry>, AppCommandError> {
    let dir = data_dir(&app)?;
    run_blocking(move || group_chat::list_wiki_entries(&dir, &room_id)).await
}

#[tauri::command]
pub async fn group_chat_read_wiki_file(
    app: AppHandle,
    room_id: String,
    relative_path: String,
) -> Result<CollabWikiFilePreview, AppCommandError> {
    let dir = data_dir(&app)?;
    run_blocking(move || group_chat::read_wiki_file(&dir, &room_id, &relative_path)).await
}
