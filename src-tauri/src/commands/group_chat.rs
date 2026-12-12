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
        GroupChatContinueRequest, GroupChatDelivery, GroupChatListMessagesRequest, GroupChatRoom,
        GroupChatMentionPolicySnapshot, GroupChatSetMentionPolicyRequest,
        GroupChatRunControlRequest, GroupChatRunStatus, GroupChatSendReceipt, GroupChatSendRequest,
        GroupChatSendResult, GroupChatTimelineControl, GroupChatTimelinePage,
        RebindGroupChatFolderRequest, RebindGroupChatFolderResponse, SyncGroupTaskRequest,
        SyncGroupTaskResponse, UpdateGroupChatRoomRequest, WorkBuddyExpertTeamTemplate,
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
pub async fn group_chat_list_rooms(
    app: AppHandle,
    db: tauri::State<'_, crate::db::AppDatabase>,
) -> Result<Vec<GroupChatRoom>, AppCommandError> {
    group_chat::list_rooms_authoritative(&db.conn, &data_dir(&app)?).await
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
    db: tauri::State<'_, crate::db::AppDatabase>,
) -> Result<GroupChatRoom, AppCommandError> {
    let dir = data_dir(&app)?;
    group_chat::update_room_authoritative(&db.conn, &dir, &id, request).await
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
    db: tauri::State<'_, crate::db::AppDatabase>,
) -> Result<Option<GroupChatSendReceipt>, AppCommandError> {
    group_chat::group_chat_send_receipt(&db.conn, data_dir(&app)?, room_id, client_message_id).await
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
    db: tauri::State<'_, crate::db::AppDatabase>,
) -> Result<SyncGroupTaskResponse, AppCommandError> {
    let dir = data_dir(&app)?;
    group_chat::sync_task_core(&db.conn, &dir, request, None).await
}

#[tauri::command]
pub async fn group_chat_list_wiki(
    app: AppHandle,
    room_id: String,
    db: tauri::State<'_, crate::db::AppDatabase>,
) -> Result<Vec<CollabWikiEntry>, AppCommandError> {
    let dir = data_dir(&app)?;
    group_chat::list_wiki_entries_core(&db.conn, &dir, &room_id, None).await
}

#[tauri::command]
pub async fn group_chat_read_wiki_file(
    app: AppHandle,
    room_id: String,
    relative_path: String,
    db: tauri::State<'_, crate::db::AppDatabase>,
) -> Result<CollabWikiFilePreview, AppCommandError> {
    let dir = data_dir(&app)?;
    group_chat::read_wiki_file_core(&db.conn, &dir, &room_id, &relative_path, None).await
}

#[tauri::command]
pub async fn group_chat_send(
    app: AppHandle,
    request: GroupChatSendRequest,
    db: tauri::State<'_, crate::db::AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<GroupChatSendResult, AppCommandError> {
    group_chat::timeline::send(room_runtime(&app, &db, &manager)?, request, None).await
}

#[tauri::command]
pub async fn group_chat_continue_round(
    app: AppHandle,
    request: GroupChatContinueRequest,
    db: tauri::State<'_, crate::db::AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<GroupChatSendResult, AppCommandError> {
    group_chat::timeline::send(
        room_runtime(&app, &db, &manager)?,
        request.send,
        Some((request.previous_run_id, request.expected_state_rev)),
    )
    .await
}

#[tauri::command]
pub async fn group_chat_set_mention_policy(
    app: AppHandle,
    request: GroupChatSetMentionPolicyRequest,
    db: tauri::State<'_, crate::db::AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<GroupChatMentionPolicySnapshot, AppCommandError> {
    group_chat::timeline::mention::set_policy(room_runtime(&app, &db, &manager)?, request).await
}

#[tauri::command]
pub async fn group_chat_request_summary(
    app: AppHandle,
    request: GroupChatRunControlRequest,
    db: tauri::State<'_, crate::db::AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<GroupChatDelivery, AppCommandError> {
    group_chat::timeline::request_summary(room_runtime(&app, &db, &manager)?, request).await
}

#[tauri::command]
pub async fn group_chat_get_delivery_receipts(
    app: AppHandle,
    room_id: String,
    run_id: String,
    client_message_id: Option<String>,
    db: tauri::State<'_, crate::db::AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<Vec<GroupChatDelivery>, AppCommandError> {
    group_chat::timeline::get_deliveries(
        room_runtime(&app, &db, &manager)?,
        room_id,
        run_id,
        client_message_id,
    )
    .await
}

#[tauri::command]
pub async fn group_chat_list_messages(
    app: AppHandle,
    room_id: String,
    after_seq: Option<String>,
    limit: Option<u32>,
    known_state_rev: Option<String>,
    db: tauri::State<'_, crate::db::AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<GroupChatTimelinePage, AppCommandError> {
    group_chat::timeline::list(
        room_runtime(&app, &db, &manager)?,
        GroupChatListMessagesRequest {
            room_id,
            after_seq,
            limit,
            known_state_rev,
        },
    )
    .await
}

#[tauri::command]
pub async fn group_chat_publish_blind(
    app: AppHandle,
    request: GroupChatRunControlRequest,
    db: tauri::State<'_, crate::db::AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<GroupChatTimelineControl, AppCommandError> {
    group_chat::timeline::publish_blind(room_runtime(&app, &db, &manager)?, request).await
}

#[tauri::command]
pub async fn group_chat_read_legacy_history(
    app: AppHandle,
    room_id: String,
    db: tauri::State<'_, crate::db::AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<Option<crate::models::DbConversationDetail>, AppCommandError> {
    group_chat::timeline::read_legacy(room_runtime(&app, &db, &manager)?, room_id).await
}

#[tauri::command]
pub async fn group_chat_read_message_session(
    app: AppHandle,
    room_id: String,
    message_id: String,
    db: tauri::State<'_, crate::db::AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
) -> Result<Option<crate::models::DbConversationDetail>, AppCommandError> {
    group_chat::timeline::read_message_session(
        room_runtime(&app, &db, &manager)?,
        room_id,
        message_id,
    )
    .await
}
