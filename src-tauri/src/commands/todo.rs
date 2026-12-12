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
pub async fn todo_review_turn_events(
    db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, request: TodoReviewTurnEventsRequest,
) -> Result<TodoReviewTurnEventsResult, AppCommandError> {
    service::audit::review_turn_events(&db.conn, &EventEmitter::from_app(&app), "desktop", request,
        |_| std::future::ready(Ok(true)), false).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_get_goal_tombstone(
    db: tauri::State<'_, AppDatabase>, goal_id: String,
) -> Result<TodoGoalTombstoneResult, AppCommandError> {
    service::audit::get_goal_tombstone(&db.conn, &goal_id, |_| std::future::ready(Ok(true)),
        |_| std::future::ready(Ok(true))).await
}
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_list_goals(db: tauri::State<'_, AppDatabase>, query: Option<TodoGoalListQuery>) -> Result<Vec<TodoGoalDetail>, DbError> { service::list_goals(&db, query).await }
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_get_conversation_context(db: tauri::State<'_, AppDatabase>, conversation_id: i32) -> Result<TodoConversationContext, AppCommandError> { Ok(service::get_conversation_context(&db.conn, conversation_id).await?) }

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_get_policy_v2(db: tauri::State<'_, AppDatabase>) -> Result<TodoPolicyV2Settings, AppCommandError> {
    Ok(TodoPolicyV2Settings { enabled: service::policy::enabled(&db.conn).await? })
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_set_policy_v2(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, enabled: bool) -> Result<TodoPolicyV2Settings, AppCommandError> {
    Ok(service::policy::set_enabled(&db.conn, &EventEmitter::from_app(&app), enabled).await?)
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_get_room_policy(db: tauri::State<'_, AppDatabase>, room_id: String) -> Result<TodoConversationPolicy, AppCommandError> {
    Ok(service::policy::get_room_policy(&db.conn, &room_id).await?)
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_set_room_policy(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, request: SetTodoRoomPolicyRequest) -> Result<TodoConversationPolicy, AppCommandError> {
    Ok(service::policy::set_room_policy(&db.conn, &EventEmitter::from_app(&app), request).await?)
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_list_suggestions(db: tauri::State<'_, AppDatabase>, goal_id: Option<String>, room_id: Option<String>) -> Result<Vec<TodoSuggestion>, AppCommandError> {
    Ok(service::suggestion::list(&db.conn, goal_id.as_deref(), room_id.as_deref()).await?)
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_resolve_suggestion(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, id: String, adopt: bool) -> Result<TodoSuggestion, AppCommandError> {
    Ok(service::resolve_suggestion(&db.conn, &EventEmitter::from_app(&app), &id, adopt, None).await?)
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_assign_goals(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, request: AssignTodoGoalsRequest) -> Result<Vec<TodoGoalDetail>, AppCommandError> {
    Ok(service::policy::assign_goals(&db, &EventEmitter::from_app(&app), request).await?)
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_add_message(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, request: AddTodoMessageRequest) -> Result<TodoGoalDetail, AppCommandError> {
    Ok(service::policy::add_message(&db, &EventEmitter::from_app(&app), request).await?)
}
#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_update_conversation_state(db: tauri::State<'_, AppDatabase>, app: tauri::AppHandle, request: UpdateConversationTodoStateRequest) -> Result<TodoConversationContext, AppCommandError> { Ok(service::update_conversation_state(&db.conn, request, Some(&EventEmitter::from_app(&app))).await?) }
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
    let linked = service::delete_goal(&db, &data_dir(&app)?, &id, expected_version, Some("desktop")).await?;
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

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_dispatch(
    db: tauri::State<'_, AppDatabase>,
    manager: tauri::State<'_, crate::acp::manager::ConnectionManager>,
    app: tauri::AppHandle,
    request: crate::models::todo::dispatch::TodoDispatchRequest,
) -> Result<crate::models::todo::dispatch::TodoDispatchReceipt, AppCommandError> {
    service::dispatch::submit(crate::group_chat::room_run::GroupChatRuntime {
        conn: db.conn.clone(),
        emitter: EventEmitter::from_app(&app),
        manager: manager.clone_ref(),
        data_dir: data_dir(&app)?,
        web: false,
    }, request).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_get_dispatch(
    db: tauri::State<'_, AppDatabase>,
    dispatch_id: String,
) -> Result<crate::models::todo::dispatch::TodoDispatchReceipt, AppCommandError> {
    service::dispatch::get_dispatch(&db.conn, &dispatch_id).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_list_dispatches(
    db: tauri::State<'_, AppDatabase>,
    goal_id: String,
) -> Result<Vec<crate::models::todo::dispatch::TodoDispatchReceipt>, AppCommandError> {
    service::dispatch::list_dispatches(&db.conn, &goal_id).await
}

#[cfg(feature = "tauri-runtime")]
#[tauri::command]
pub async fn todo_reopen_goal(
    db: tauri::State<'_, AppDatabase>,
    app: tauri::AppHandle,
    request: crate::models::todo::dispatch::TodoReopenGoalRequest,
) -> Result<TodoGoalDetail, AppCommandError> {
    service::dispatch::reopen_goal(&db, &EventEmitter::from_app(&app), request, None).await
}
