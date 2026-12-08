//! Tauri wrappers over the same service used by the Web API.
#[cfg(feature = "tauri-runtime")]
use tauri::Manager;

use crate::app_error::AppCommandError;

use crate::db::{service::todo_service as service, AppDatabase};
#[cfg(feature = "tauri-runtime")]
use crate::db::error::DbError;
use crate::models::todo::*;
use crate::web::event_bridge::EventEmitter;

pub(crate) async fn update_goal_core(
    db: &AppDatabase,
    id: &str,
    request: UpdateTodoGoalRequest,
    emitter: &EventEmitter,
    validate_path: Option<service::MarkdownPathValidator<'_>>,
) -> Result<TodoGoalDetail, AppCommandError> {
    let result = service::update_goal(db, id, request, Some(emitter), validate_path).await?;
    service::emit_goal_changed_sync(db, Some(emitter), id, "manual_goal_change").await;
    Ok(result)
}

pub(crate) async fn undo_turn_event_core(
    db: &AppDatabase,
    request: UndoConversationTurnEventRequest,
    emitter: &EventEmitter,
) -> Result<TodoConversationContext, AppCommandError> {
    Ok(service::undo_conversation_turn_event(&db.conn, &request.event_id, Some(emitter)).await?)
}

#[cfg(feature = "tauri-runtime")]
fn data_dir(app: &tauri::AppHandle) -> Result<std::path::PathBuf, DbError> {
    let fallback = app.path().app_data_dir().map_err(|e| DbError::Validation(e.to_string()))?;
    Ok(crate::paths::resolve_effective_data_dir(&fallback))
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_list_turn_events(db: tauri::State<'_, AppDatabase>, query: Option<TodoTurnEventListQuery>) -> Result<Vec<TodoConversationTurnEventItem>, DbError> { service::list_turn_events(&db.conn, query).await }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_list_goals(db: tauri::State<'_, AppDatabase>, query: Option<TodoGoalListQuery>) -> Result<Vec<TodoGoalDetail>, DbError> { service::list_goals(&db, query).await }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_get_conversation_context(db: tauri::State<'_, AppDatabase>, conversation_id: i32) -> Result<TodoConversationContext, DbError> { service::get_conversation_context(&db.conn, conversation_id).await }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_update_conversation_state(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, request: UpdateConversationTodoStateRequest) -> Result<TodoConversationContext, DbError> { service::update_conversation_state(&db.conn, request, Some(&EventEmitter::from_app(&app))).await }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_link_conversation_goal(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, request: LinkConversationGoalRequest) -> Result<TodoConversationContext, AppCommandError> { Ok(service::link_conversation_goal(&db.conn, request, Some(&EventEmitter::from_app(&app))).await?) }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_unlink_conversation_goal(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, request: UnlinkConversationGoalRequest) -> Result<TodoConversationContext, AppCommandError> { Ok(service::unlink_conversation_goal(&db.conn, request, Some(&EventEmitter::from_app(&app))).await?) }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_undo_conversation_turn_event(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, request: UndoConversationTurnEventRequest) -> Result<TodoConversationContext, AppCommandError> {
    undo_turn_event_core(&db, request, &EventEmitter::from_app(&app)).await
}
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_rebind_conversation_turn_event(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, request: RebindConversationTurnEventRequest) -> Result<TodoConversationContext, AppCommandError> { Ok(service::rebind_conversation_turn_event(&db.conn, request, Some(&EventEmitter::from_app(&app))).await?) }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_get_goal(db: tauri::State<'_, AppDatabase>, id: String) -> Result<TodoGoalDetail, DbError> { service::get_goal(&db, &id).await }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_create_goal(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, request: CreateTodoGoalRequest) -> Result<TodoGoalDetail, DbError> { let result = service::create_goal(&db, &data_dir(&app)?, request).await?; service::emit_goal_changed_sync(&db, Some(&EventEmitter::from_app(&app)), &result.id, "manual_goal_change").await; Ok(result) }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_update_goal(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, id: String, request: UpdateTodoGoalRequest) -> Result<TodoGoalDetail, AppCommandError> {
    update_goal_core(&db, &id, request, &EventEmitter::from_app(&app), None).await
}
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_delete_goal(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, id: String, expected_version: Option<i64>) -> Result<(), AppCommandError> {
    let linked = service::delete_goal(&db, &data_dir(&app)?, &id, expected_version).await?;
    service::emit_goal_changed_sync_for_conversations(Some(&EventEmitter::from_app(&app)), &id, "manual_goal_delete", &linked);
    Ok(())
}
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_add_attachment_paths(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, goal_id: String, request: AddTodoAttachmentPathsRequest) -> Result<Vec<TodoAttachmentInfo>, DbError> { let result = service::add_attachment_paths(&db, &data_dir(&app)?, &goal_id, request).await?; service::emit_goal_changed_sync(&db, Some(&EventEmitter::from_app(&app)), &goal_id, "manual_attachment_change").await; Ok(result) }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_upload_attachment_files(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, goal_id: String, request: UploadTodoAttachmentsRequest) -> Result<TodoAttachmentInfo, DbError> { let result = service::upload_attachment_files(&db, &data_dir(&app)?, &goal_id, request).await?; service::emit_goal_changed_sync(&db, Some(&EventEmitter::from_app(&app)), &goal_id, "manual_attachment_change").await; Ok(result) }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_update_attachment(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, id: String, request: UpdateTodoAttachmentRequest) -> Result<TodoAttachmentInfo, AppCommandError> { let result = service::update_attachment(&db, &data_dir(&app)?, &id, request).await?; service::emit_goal_changed_sync(&db, Some(&EventEmitter::from_app(&app)), &result.goal_id, "manual_attachment_change").await; Ok(result) }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_delete_attachment(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, id: String, expected_version: Option<i64>) -> Result<(), AppCommandError> { let goal_id = service::delete_attachment(&db, &data_dir(&app)?, &id, expected_version).await?; service::emit_goal_changed_sync(&db, Some(&EventEmitter::from_app(&app)), &goal_id, "manual_attachment_change").await; Ok(()) }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_read_attachment_tree(db: tauri::State<'_, AppDatabase>, id: String) -> Result<TodoAttachmentTreeNode, DbError> { service::read_attachment_tree(&db, &id).await }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_read_attachment_preview(db: tauri::State<'_, AppDatabase>, request: ReadTodoAttachmentPreviewRequest) -> Result<TodoAttachmentPreview, DbError> { service::read_attachment_preview(&db, request).await }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_export_markdown(db: tauri::State<'_, AppDatabase>, id: String) -> Result<String, DbError> { service::export_markdown(&db, &id).await }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_import_markdown(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, request: ImportTodoMarkdownRequest) -> Result<TodoGoalDetail, DbError> { service::import_markdown(&db, &data_dir(&app)?, request).await }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_sync_markdown_now(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, id: String, request: SyncTodoMarkdownRequest) -> Result<TodoGoalDetail, AppCommandError> {
    let result = service::sync_markdown_now(&db, &id, request, None).await?;
    service::emit_goal_changed_sync(&db, Some(&EventEmitter::from_app(&app)), &id, "manual_goal_change").await;
    Ok(result)
}
