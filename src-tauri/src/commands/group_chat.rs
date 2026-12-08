use std::path::PathBuf;

use tauri::{AppHandle, Manager};

use crate::{
    app_error::AppCommandError,
    group_chat::{
        self,
        room_run::{parse_control_request, GroupChatRuntime},
        run_blocking,
    },
    models::group_chat::{
        CollabWikiEntry, CollabWikiFilePreview, CreateGroupChatRoomRequest, GroupChatBinding,
        GroupChatRoom, GroupChatRunStatus, GroupChatSendReceipt, RebindGroupChatFolderRequest,
        RebindGroupChatFolderResponse, SyncGroupTaskRequest, SyncGroupTaskResponse,
        UpdateGroupChatRoomRequest, WorkBuddyExpertTeamTemplate,
    },
};

pub(crate) fn data_dir(app: &AppHandle) -> Result<PathBuf, AppCommandError> {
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
    group_chat::create_group_chat_room(&db.conn, data_dir(&app)?, request, false).await
}

#[tauri::command]
pub async fn group_chat_update_room(
    app: AppHandle,
    id: String,
    request: UpdateGroupChatRoomRequest,
) -> Result<GroupChatRoom, AppCommandError> {
    let dir = data_dir(&app)?;
    group_chat::update_room(&dir, &id, request).await
}

#[tauri::command]
pub async fn group_chat_rebind_folder(
    app: AppHandle,
    request: RebindGroupChatFolderRequest,
    db: tauri::State<'_, crate::db::AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<RebindGroupChatFolderResponse, AppCommandError> {
    group_chat::rebind_folder(
        db.conn.clone(),
        crate::web::event_bridge::EventEmitter::from_app(&app),
        manager.clone_ref(),
        data_dir(&app)?,
        request,
        false,
    )
    .await
}

#[tauri::command]
pub async fn ensure_group_chat_binding(
    app: AppHandle,
    db: tauri::State<'_, crate::db::AppDatabase>,
    room_id: String,
    existing_only: Option<bool>,
) -> Result<Option<GroupChatBinding>, AppCommandError> {
    let dir = data_dir(&app)?;
    let emitter = crate::web::event_bridge::EventEmitter::from_app(&app);
    if existing_only == Some(true) {
        group_chat::get_group_chat_binding(db.conn.clone(), emitter, dir, room_id).await
    } else {
        group_chat::ensure_group_chat_binding(db.conn.clone(), emitter, dir, room_id)
            .await
            .map(Some)
    }
}

#[tauri::command]
pub async fn group_chat_send_receipt(
    app: AppHandle,
    room_id: String,
    client_message_id: String,
) -> Result<Option<GroupChatSendReceipt>, AppCommandError> {
    group_chat::group_chat_send_receipt(data_dir(&app)?, room_id, client_message_id).await
}

#[tauri::command]
pub async fn group_chat_delete_room(
    app: AppHandle,
    id: String,
    db: tauri::State<'_, crate::db::AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<(), AppCommandError> {
    group_chat::group_chat_delete_room_core(room_runtime(&app, &db, &manager)?, id).await
}

fn room_runtime(
    app: &AppHandle,
    db: &crate::db::AppDatabase,
    manager: &crate::acp::manager::ConnectionManager,
) -> Result<GroupChatRuntime, AppCommandError> {
    Ok(GroupChatRuntime {
        conn: db.conn.clone(),
        emitter: crate::web::event_bridge::EventEmitter::from_app(app),
        manager: manager.clone_ref(),
        data_dir: data_dir(app)?,
        web: false,
    })
}

#[tauri::command]
pub async fn group_chat_get_room_run(
    app: AppHandle,
    room_id: String,
    db: tauri::State<'_, crate::db::AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<Option<GroupChatRunStatus>, AppCommandError> {
    group_chat::group_chat_get_room_run_core(room_runtime(&app, &db, &manager)?, room_id).await
}

#[tauri::command]
pub async fn group_chat_collect(
    app: AppHandle,
    request: Option<serde_json::Value>,
    db: tauri::State<'_, crate::db::AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<GroupChatRunStatus, AppCommandError> {
    let request = parse_control_request(request)?;
    group_chat::group_chat_collect_core(room_runtime(&app, &db, &manager)?, request).await
}

#[tauri::command]
pub async fn group_chat_stop_round(
    app: AppHandle,
    request: Option<serde_json::Value>,
    db: tauri::State<'_, crate::db::AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<GroupChatRunStatus, AppCommandError> {
    let request = parse_control_request(request)?;
    group_chat::group_chat_stop_round_core(room_runtime(&app, &db, &manager)?, request).await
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
