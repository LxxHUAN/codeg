use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::path::{Component, Path, PathBuf};

use axum::{extract::Extension, Json};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::db::entities::{conversation, folder, todo_attachment, todo_conversation_turn_event};
use crate::db::error::DbError;
use crate::db::service::todo_service as service;
use crate::group_chat::timeline::authorize_web_conversation;
use crate::models::todo::*;
use crate::todo_fs;

fn resolved_web_path(path: &Path) -> Result<PathBuf, DbError> {
    if !path.is_absolute() || path.components().any(|part| matches!(part, Component::ParentDir)) {
        return Err(DbError::Validation("Web path must be absolute and contain no '..'".into()));
    }
    let mut existing = path;
    loop {
        match std::fs::symlink_metadata(existing) {
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                existing = existing.parent().ok_or_else(|| DbError::Validation("Invalid web path".into()))?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    let canonical = existing.canonicalize()?;
    Ok(canonical.join(path.strip_prefix(existing).map_err(|_| DbError::Validation("Invalid web path".into()))?))
}

pub(crate) async fn ensure_web_path_allowed(
    db: &impl ConnectionTrait,
    data_dir: &Path,
    path: &Path,
) -> Result<PathBuf, DbError> {
    web_path_validator(db, data_dir).await?(path)
}

async fn web_path_validator(
    db: &impl ConnectionTrait,
    data_dir: &Path,
) -> Result<impl Fn(&Path) -> Result<PathBuf, DbError>, DbError> {
    let mut roots = vec![data_dir.to_path_buf()];
    let paths = folder::Entity::find()
        .filter(folder::Column::DeletedAt.is_null())
        .filter(folder::Column::Kind.eq(folder::FolderKind::Regular))
        .select_only().column(folder::Column::Path)
        .into_tuple::<String>().all(db).await?;
    roots.extend(paths.into_iter().map(PathBuf::from));
    Ok(move |path: &Path| {
        let target = resolved_web_path(path)?;
        if roots.iter().any(|root| resolved_web_path(root).is_ok_and(|root| target.starts_with(root))) { return Ok(target); }
        Err(DbError::Validation("Path is outside Codeg data and registered workspaces".into()))
    })
}

async fn markdown_path_validator(state: &AppState) -> Result<impl Fn(&Path) -> Result<(), DbError>, DbError> {
    let validate = web_path_validator(&state.db.conn, &state.data_dir).await?;
    Ok(move |path: &Path| validate(path).map(|_| ()))
}

async fn ensure_attachment_allowed(
    state: &AppState,
    attachment_id: &str,
    check_original: bool,
) -> Result<(), AppCommandError> {
    if let Some(row) = todo_attachment::Entity::find_by_id(attachment_id.to_owned())
        .one(&state.db.conn)
        .await
        .map_err(DbError::from)?
    {
        let active = if row.storage_mode == "copy" {
            row.stored_path.as_deref().unwrap_or("")
        } else {
            &row.original_path
        };
        if !active.is_empty() {
            ensure_web_path_allowed(&state.db.conn, &state.data_dir, Path::new(active)).await?;
        }
        if check_original && !row.original_path.is_empty() {
            ensure_web_path_allowed(&state.db.conn, &state.data_dir, Path::new(&row.original_path)).await?;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdParams {
    pub id: String,
    pub expected_version: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateGoalParams {
    pub request: CreateTodoGoalRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateGoalParams {
    pub id: String,
    pub request: UpdateTodoGoalRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddAttachmentPathsParams {
    pub goal_id: String,
    pub request: AddTodoAttachmentPathsRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadAttachmentFilesParams {
    pub goal_id: String,
    pub request: UploadTodoAttachmentsRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAttachmentParams {
    pub id: String,
    pub request: UpdateTodoAttachmentRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadAttachmentPreviewParams {
    pub request: ReadTodoAttachmentPreviewRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportMarkdownParams {
    pub request: ImportTodoMarkdownRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncMarkdownParams {
    pub id: String,
    pub request: SyncTodoMarkdownRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationParams { pub conversation_id: i32 }

#[derive(Deserialize)]
pub struct ConversationRequest<T> { pub request: T }

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TodoListGoalsParams {
    #[serde(default)]
    pub query: Option<TodoGoalListQuery>,
    #[serde(default)]
    pub conversation_id: Option<i32>,
}

pub async fn todo_list_goals(
    Extension(state): Extension<Arc<AppState>>,
    body: Option<Json<TodoListGoalsParams>>,
) -> Result<Json<Vec<TodoGoalDetail>>, AppCommandError> {
    let query = body.and_then(|Json(params)| {
        params.query.or_else(|| {
            params.conversation_id.map(|cid| TodoGoalListQuery {
                conversation_id: Some(cid),
            })
        })
    });
    Ok(Json(service::list_goals(&state.db, query).await?))
}

#[derive(Deserialize)]
pub struct TurnEventListParams { pub query: Option<TodoTurnEventListQuery> }

pub async fn todo_list_turn_events(
    Extension(state): Extension<Arc<AppState>>,
    body: Option<Json<TurnEventListParams>>,
) -> Result<Json<Vec<TodoConversationTurnEventItem>>, AppCommandError> {
    let query = body.and_then(|Json(params)| params.query);
    let app = state.as_ref();
    let mut events = service::list_turn_events_filtered(&state.db.conn, query, |cid| {
        can_read_audit_conversation(app, cid)
    }).await?;
    sanitize_web_turn_events(app, &mut events).await?;
    Ok(Json(events))
}

async fn sanitize_web_turn_events(
    state: &AppState,
    events: &mut [TodoConversationTurnEventItem],
) -> Result<(), AppCommandError> {
    use std::collections::hash_map::Entry;

    let mut folders = HashMap::new();
    let mut conversations = HashMap::new();
    for event in events {
        let mut hidden_goals = HashSet::new();
        if let Some(folder_id) = event.folder_id {
            let allowed = match folders.entry(folder_id) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => *entry.insert(can_read_audit_folder(state, Some(folder_id)).await?),
            };
            if !allowed {
                for id in event.goal_id_snapshot.iter().chain(&event.goal_id) {
                    hidden_goals.insert(id.clone());
                }
            }
        }
        for goal in event.before_snapshot.iter().chain(&event.after_snapshot).flat_map(|snapshot| &snapshot.goals) {
            let Some(folder_id) = goal.folder_id else { continue; };
            let allowed = match folders.entry(folder_id) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => *entry.insert(can_read_audit_folder(state, Some(folder_id)).await?),
            };
            if !allowed {
                hidden_goals.insert(goal.id.clone());
            }
        }
        for snapshot in event.before_snapshot.iter_mut().chain(event.after_snapshot.iter_mut()) {
            snapshot.goals.retain(|goal| !hidden_goals.contains(&goal.id));
            snapshot.created_goal_ids.retain(|id| !hidden_goals.contains(id));
            if snapshot.active_goal_id.as_ref().is_some_and(|id| hidden_goals.contains(id)) {
                snapshot.active_goal_id = None;
            }
            for goal in &mut snapshot.goals {
                for &cid in &goal.linked_conversation_ids {
                    if cid != event.conversation_id {
                        if let Entry::Vacant(entry) = conversations.entry(cid) {
                            entry.insert(can_read_audit_conversation(state, cid).await?);
                        }
                    }
                }
                goal.linked_conversation_ids.retain(|cid| *cid == event.conversation_id || conversations[cid]);
            }
        }
        event.ops.retain(|op| !op.goal_id.as_ref().is_some_and(|id| hidden_goals.contains(id)));
        event.skipped_locked_preview.retain(|preview| !hidden_goals.contains(&preview.goal_id));
        let event_folder_hidden = event.folder_id.is_some_and(|fid| !folders.get(&fid).copied().unwrap_or(true));
        if event_folder_hidden || event.goal_id_snapshot.as_ref().or(event.goal_id.as_ref()).is_some_and(|id| hidden_goals.contains(id)) {
            event.goal_id = None;
            event.goal_id_snapshot = None;
            event.goal_title = None;
            event.folder_id = None;
            event.folder_name = None;
            event.summary.clear();
        }
    }
    Ok(())
}

async fn web_context(
    state: &AppState,
    mut context: TodoConversationContext,
) -> Result<Json<TodoConversationContext>, AppCommandError> {
    use std::collections::hash_map::Entry;
    let mut folders = HashMap::new();
    let mut conversations = HashMap::new();
    let mut hidden_goals = HashSet::new();
    for goal in &context.linked_goals {
        let Some(folder_id) = goal.folder_id else { continue; };
        let allowed = match folders.entry(folder_id) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => *entry.insert(can_read_audit_folder(state, Some(folder_id)).await?),
        };
        if !allowed {
            hidden_goals.insert(goal.id.clone());
        }
    }
    context.linked_goals.retain(|goal| !hidden_goals.contains(&goal.id));
    if context.active_goal_id.as_ref().is_some_and(|id| hidden_goals.contains(id)) {
        context.active_goal_id = None;
    }
    for goal in &mut context.linked_goals {
        for &cid in &goal.linked_conversation_ids {
            if cid != context.conversation_id {
                if let Entry::Vacant(entry) = conversations.entry(cid) {
                    entry.insert(can_read_audit_conversation(state, cid).await?);
                }
            }
        }
        goal.linked_conversation_ids.retain(|cid| *cid == context.conversation_id || conversations[cid]);
    }
    sanitize_web_turn_events(state, &mut context.recent_events).await?;
    Ok(Json(context))
}

async fn can_read_audit_conversation(state: &AppState, cid: i32) -> Result<bool, AppCommandError> {
    let Some(row) = conversation::Entity::find_by_id(cid).filter(conversation::Column::DeletedAt.is_null())
        .one(&state.db.conn).await.map_err(DbError::from)? else { return Ok(false); };
    let Some(folder) = folder::Entity::find_by_id(row.folder_id).filter(folder::Column::DeletedAt.is_null())
        .one(&state.db.conn).await.map_err(DbError::from)? else { return Ok(false); };
    let workspace_allowed = match folder.kind {
        folder::FolderKind::Regular => can_read_audit_folder(state, Some(folder.id)).await?,
        folder::FolderKind::Chat => {
            let path = resolved_web_path(Path::new(&folder.path));
            ["chat-sessions", "group-chats"].into_iter().any(|dir| {
                resolved_web_path(&state.data_dir.join(dir)).is_ok_and(|allowed| {
                    path.as_ref().is_ok_and(|path| path.starts_with(allowed))
                })
            })
        }
        folder::FolderKind::Personal => false,
    };
    if !workspace_allowed { return Ok(false); }
    visible(authorize_web_conversation(state, cid).await)
}

async fn can_read_audit_folder(state: &AppState, id: Option<i32>) -> Result<bool, AppCommandError> {
    let Some(id) = id else { return Ok(false); };
    let select = folder::Entity::find().filter(folder::Column::DeletedAt.is_null())
        .filter(folder::Column::Kind.eq(folder::FolderKind::Regular));
    let Some(row) = select.clone().filter(folder::Column::Id.eq(id))
        .one(&state.db.conn).await.map_err(DbError::from)? else { return Ok(false); };
    if let Some(parent) = row.parent_id {
        return Ok(select.filter(folder::Column::Id.eq(parent)).one(&state.db.conn)
            .await.map_err(DbError::from)?.is_some());
    }
    Ok(true)
}

pub async fn todo_review_turn_events(
    Extension(state): Extension<Arc<AppState>>,
    body: Result<Json<ConversationRequest<TodoReviewTurnEventsRequest>>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<TodoReviewTurnEventsResult>, AppCommandError> {
    let Json(params) = body.map_err(|error| AppCommandError::invalid_input(error.body_text()))?;
    let app = state.as_ref();
    service::audit::review_turn_events(&app.db.conn, &app.emitter, "web", params.request,
        |cid| can_read_audit_conversation(app, cid), true).await.map(Json)
}

pub async fn todo_get_goal_tombstone(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<DispatchListParams>,
) -> Result<Json<TodoGoalTombstoneResult>, AppCommandError> {
    let app = state.as_ref();
    service::audit::get_goal_tombstone(&app.db.conn, &params.goal_id,
        |id| can_read_audit_folder(app, id), |cid| can_read_audit_conversation(app, cid)).await.map(Json)
}

pub async fn todo_get_conversation_context(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationParams>,
) -> Result<Json<TodoConversationContext>, AppCommandError> {
    authorize_web_conversation(&state, params.conversation_id).await?;
    web_context(&state, service::get_conversation_context(&state.db.conn, params.conversation_id).await?).await
}

async fn authorize_room(state: &AppState, room_id: &str) -> Result<(), AppCommandError> {
    let runtime = crate::group_chat::room_run::GroupChatRuntime::for_web(state);
    crate::group_chat::timeline::authorized_room(&runtime, room_id).await?;
    Ok(())
}

fn visible(result: Result<(), AppCommandError>) -> Result<bool, AppCommandError> {
    match result {
        Ok(()) => Ok(true),
        Err(error) if error.code == crate::app_error::AppErrorCode::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

async fn authorize_turn_event(state: &AppState, id: &str) -> Result<(), AppCommandError> {
    let event = todo_conversation_turn_event::Entity::find_by_id(id.to_owned())
        .one(&state.db.conn).await.map_err(DbError::from)?
        .ok_or_else(|| AppCommandError::not_found("TODO event not found"))?;
    authorize_web_conversation(state, event.conversation_id).await
}

#[derive(Deserialize)]
pub struct TodoEnabledParams { enabled: bool }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoRoomParams { room_id: String }

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoSuggestionsParams { room_id: Option<String>, goal_id: Option<String> }

#[derive(Deserialize)]
pub struct ResolveTodoSuggestionParams { id: String, adopt: bool }

pub async fn todo_get_policy_v2(
    Extension(state): Extension<Arc<AppState>>,
) -> Result<Json<TodoPolicyV2Settings>, AppCommandError> {
    Ok(Json(TodoPolicyV2Settings { enabled: service::policy::enabled(&state.db.conn).await? }))
}

pub async fn todo_set_policy_v2(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<TodoEnabledParams>,
) -> Result<Json<TodoPolicyV2Settings>, AppCommandError> {
    Ok(Json(service::policy::set_enabled(&state.db.conn, &state.emitter, params.enabled).await?))
}

pub async fn todo_get_room_policy(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<TodoRoomParams>,
) -> Result<Json<TodoConversationPolicy>, AppCommandError> {
    authorize_room(&state, &params.room_id).await?;
    Ok(Json(service::policy::get_room_policy(&state.db.conn, &params.room_id).await?))
}

pub async fn todo_set_room_policy(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationRequest<SetTodoRoomPolicyRequest>>,
) -> Result<Json<TodoConversationPolicy>, AppCommandError> {
    authorize_room(&state, &params.request.room_id).await?;
    Ok(Json(service::policy::set_room_policy(&state.db.conn, &state.emitter, params.request).await?))
}

pub async fn todo_update_conversation_state(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationRequest<UpdateConversationTodoStateRequest>>,
) -> Result<Json<TodoConversationContext>, AppCommandError> {
    authorize_web_conversation(&state, params.request.conversation_id).await?;
    web_context(&state, service::update_conversation_state(&state.db.conn, params.request, Some(&state.emitter)).await?).await
}

pub async fn todo_link_conversation_goal(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationRequest<LinkConversationGoalRequest>>,
) -> Result<Json<TodoConversationContext>, AppCommandError> {
    authorize_web_conversation(&state, params.request.conversation_id).await?;
    web_context(&state, service::link_conversation_goal(&state.db.conn, params.request, Some(&state.emitter)).await?).await
}

pub async fn todo_unlink_conversation_goal(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationRequest<UnlinkConversationGoalRequest>>,
) -> Result<Json<TodoConversationContext>, AppCommandError> {
    authorize_web_conversation(&state, params.request.conversation_id).await?;
    web_context(&state, service::unlink_conversation_goal(&state.db.conn, params.request, Some(&state.emitter)).await?).await
}

pub async fn todo_list_suggestions(
    Extension(state): Extension<Arc<AppState>>,
    params: Option<Json<TodoSuggestionsParams>>,
) -> Result<Json<Vec<TodoSuggestion>>, AppCommandError> {
    let params = params.map(|Json(params)| params).unwrap_or_default();
    if let Some(id) = &params.room_id { authorize_room(&state, id).await?; }
    let items = service::suggestion::list(&state.db.conn, params.goal_id.as_deref(), params.room_id.as_deref()).await?;
    let mut rooms = std::collections::HashMap::new();
    let mut conversations = std::collections::HashMap::new();
    let mut result = Vec::new();
    for item in items {
        let allowed = match rooms.get(&item.room_id) {
            Some(allowed) => *allowed,
            None => {
                let allowed = visible(authorize_room(&state, &item.room_id).await)?;
                rooms.insert(item.room_id.clone(), allowed);
                allowed
            }
        };
        if !allowed { continue; }
        let allowed = match conversations.get(&item.conversation_id) {
            Some(allowed) => *allowed,
            None => {
                let allowed = visible(authorize_web_conversation(&state, item.conversation_id).await)?;
                conversations.insert(item.conversation_id, allowed);
                allowed
            }
        };
        if allowed { result.push(item); }
    }
    Ok(Json(result))
}

pub async fn todo_resolve_suggestion(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ResolveTodoSuggestionParams>,
) -> Result<Json<TodoSuggestion>, AppCommandError> {
    let suggestion = service::suggestion::get(&state.db.conn, &params.id).await?;
    authorize_room(&state, &suggestion.room_id).await?;
    authorize_web_conversation(&state, suggestion.conversation_id).await?;
    Ok(Json(service::resolve_suggestion(
        &state.db.conn, &state.emitter, &params.id, params.adopt, Some(state.data_dir.clone()),
    ).await?))
}

pub async fn todo_assign_goals(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationRequest<AssignTodoGoalsRequest>>,
) -> Result<Json<Vec<TodoGoalDetail>>, AppCommandError> {
    Ok(Json(service::policy::assign_goals(&state.db, &state.emitter, params.request).await?))
}

pub async fn todo_add_message(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationRequest<AddTodoMessageRequest>>,
) -> Result<Json<TodoGoalDetail>, AppCommandError> {
    if let Some(id) = &params.request.room_id { authorize_room(&state, id).await?; }
    if let Some(cid) = params.request.conversation_id { authorize_web_conversation(&state, cid).await?; }
    Ok(Json(service::policy::add_message(&state.db, &state.emitter, params.request).await?))
}

pub async fn todo_undo_conversation_turn_event(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationRequest<UndoConversationTurnEventRequest>>,
) -> Result<Json<TodoConversationContext>, AppCommandError> {
    authorize_turn_event(&state, &params.request.event_id).await?;
    web_context(&state, crate::commands::todo::undo_turn_event_core(&state.db, params.request, &state.emitter).await?).await
}

pub async fn todo_rebind_conversation_turn_event(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationRequest<RebindConversationTurnEventRequest>>,
) -> Result<Json<TodoConversationContext>, AppCommandError> {
    authorize_turn_event(&state, &params.request.event_id).await?;
    web_context(&state, service::rebind_conversation_turn_event(&state.db.conn, params.request, Some(&state.emitter)).await?).await
}

pub async fn todo_get_goal(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<IdParams>,
) -> Result<Json<TodoGoalDetail>, AppCommandError> {
    Ok(Json(service::get_goal(&state.db, &params.id).await?))
}

pub async fn todo_create_goal(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<CreateGoalParams>,
) -> Result<Json<TodoGoalDetail>, AppCommandError> {
    if let Some(path) = params.request.md_sync_path.as_deref() {
        todo_fs::validate_markdown_sync_path(Path::new(path))?;
        ensure_web_path_allowed(&state.db.conn, &state.data_dir, Path::new(path)).await?;
    }
    let result = service::create_goal(&state.db, &state.data_dir, params.request).await?;
    service::emit_goal_changed_sync(&state.db, Some(&state.emitter), &result.id, "manual_goal_change").await;
    Ok(Json(result))
}

pub async fn todo_update_goal(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<UpdateGoalParams>,
) -> Result<Json<TodoGoalDetail>, AppCommandError> {
    let validate = markdown_path_validator(&state).await?;
    Ok(Json(crate::commands::todo::update_goal_core(
        &state.db, &params.id, params.request, &state.emitter, Some(&validate),
    ).await?))
}

pub async fn todo_delete_goal(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<IdParams>,
) -> Result<Json<()>, AppCommandError> {
    let linked = service::delete_goal(&state.db, &state.data_dir, &params.id, params.expected_version, Some("web")).await?;
    service::emit_goal_changed_sync_for_conversations(Some(&state.emitter), &params.id, "manual_goal_delete", &linked);
    Ok(Json(()))
}

pub async fn todo_add_attachment_paths(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AddAttachmentPathsParams>,
) -> Result<Json<Vec<TodoAttachmentInfo>>, AppCommandError> {
    for path in &params.request.paths {
        ensure_web_path_allowed(&state.db.conn, &state.data_dir, Path::new(path)).await?;
    }
    let result = service::add_attachment_paths(
            &state.db,
            &state.data_dir,
            &params.goal_id,
            params.request,
        )
        .await?;
    service::emit_goal_changed_sync(&state.db, Some(&state.emitter), &params.goal_id, "manual_attachment_change").await;
    Ok(Json(result))
}

pub async fn todo_upload_attachment_files(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<UploadAttachmentFilesParams>,
) -> Result<Json<TodoAttachmentInfo>, AppCommandError> {
    let result = service::upload_attachment_files(
            &state.db,
            &state.data_dir,
            &params.goal_id,
            params.request,
        )
        .await?;
    service::emit_goal_changed_sync(&state.db, Some(&state.emitter), &params.goal_id, "manual_attachment_change").await;
    Ok(Json(result))
}

pub async fn todo_update_attachment(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<UpdateAttachmentParams>,
) -> Result<Json<TodoAttachmentInfo>, AppCommandError> {
    ensure_attachment_allowed(
        &state,
        &params.id,
        params.request.storage_mode.is_some(),
    )
    .await?;
    let result = service::update_attachment(&state.db, &state.data_dir, &params.id, params.request).await?;
    service::emit_goal_changed_sync(&state.db, Some(&state.emitter), &result.goal_id, "manual_attachment_change").await;
    Ok(Json(result))
}

pub async fn todo_delete_attachment(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<IdParams>,
) -> Result<Json<()>, AppCommandError> {
    let goal_id = service::delete_attachment(&state.db, &state.data_dir, &params.id, params.expected_version).await?;
    service::emit_goal_changed_sync(&state.db, Some(&state.emitter), &goal_id, "manual_attachment_change").await;
    Ok(Json(()))
}

pub async fn todo_read_attachment_tree(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<IdParams>,
) -> Result<Json<TodoAttachmentTreeNode>, AppCommandError> {
    ensure_attachment_allowed(&state, &params.id, false).await?;
    Ok(Json(service::read_attachment_tree(&state.db, &params.id).await?))
}

pub async fn todo_read_attachment_preview(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ReadAttachmentPreviewParams>,
) -> Result<Json<TodoAttachmentPreview>, AppCommandError> {
    ensure_attachment_allowed(&state, &params.request.attachment_id, false).await?;
    Ok(Json(service::read_attachment_preview(&state.db, params.request).await?))
}

pub async fn todo_export_markdown(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<IdParams>,
) -> Result<Json<String>, AppCommandError> {
    Ok(Json(service::export_markdown(&state.db, &params.id).await?))
}

pub async fn todo_import_markdown(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ImportMarkdownParams>,
) -> Result<Json<TodoGoalDetail>, AppCommandError> {
    if let Some(path) = params.request.md_sync_path.as_deref() {
        todo_fs::validate_markdown_sync_path(Path::new(path))?;
        ensure_web_path_allowed(&state.db.conn, &state.data_dir, Path::new(path)).await?;
    }
    Ok(Json(
        service::import_markdown(&state.db, &state.data_dir, params.request).await?,
    ))
}

pub async fn todo_sync_markdown_now(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<SyncMarkdownParams>,
) -> Result<Json<TodoGoalDetail>, AppCommandError> {
    let validate = markdown_path_validator(&state).await?;
    let result = service::sync_markdown_now(&state.db, &params.id, params.request, Some(&validate)).await?;
    service::emit_goal_changed_sync(&state.db, Some(&state.emitter), &params.id, "manual_goal_change").await;
    Ok(Json(result))
}

fn dispatch_runtime(state: &AppState) -> crate::group_chat::room_run::GroupChatRuntime {
    crate::group_chat::room_run::GroupChatRuntime {
        conn: state.db.conn.clone(),
        emitter: state.emitter.clone(),
        manager: state.connection_manager.clone_ref(),
        data_dir: state.data_dir.clone(),
        web: true,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchIdParams {
    pub dispatch_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchListParams {
    pub goal_id: String,
}

pub async fn todo_dispatch(
    Extension(state): Extension<Arc<AppState>>,
    body: Result<Json<ConversationRequest<crate::models::todo::dispatch::TodoDispatchRequest>>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<crate::models::todo::dispatch::TodoDispatchReceipt>, AppCommandError> {
    let Json(params) = body.map_err(|err| AppCommandError::invalid_input(err.body_text()))?;
    let runtime = dispatch_runtime(&state);
    if let Some(cid) = params.request.target.conversation_id {
        authorize_web_conversation(&state, cid).await?;
    }
    service::dispatch::submit(runtime, params.request).await.map(Json)
}

pub async fn todo_get_dispatch(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<DispatchIdParams>,
) -> Result<Json<crate::models::todo::dispatch::TodoDispatchReceipt>, AppCommandError> {
    let receipt = service::dispatch::get_dispatch(&state.db.conn, &params.dispatch_id).await?;
    if let Some(room_id) = &receipt.room_id {
        crate::group_chat::timeline::authorized_room(&dispatch_runtime(&state), room_id).await?;
    }
    Ok(Json(receipt))
}

pub async fn todo_list_dispatches(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<DispatchListParams>,
) -> Result<Json<Vec<crate::models::todo::dispatch::TodoDispatchReceipt>>, AppCommandError> {
    let receipts = service::dispatch::list_dispatches(&state.db.conn, &params.goal_id).await?;
    let runtime = dispatch_runtime(&state);
    let mut visible = Vec::with_capacity(receipts.len());
    for receipt in receipts {
        if let Some(room_id) = &receipt.room_id {
            match crate::group_chat::timeline::authorized_room(&runtime, room_id).await {
                Ok(_) => {}
                Err(err) if err.code == crate::app_error::AppErrorCode::NotFound => continue,
                Err(err) => return Err(err),
            }
        }
        visible.push(receipt);
    }
    Ok(Json(visible))
}

pub async fn todo_reopen_goal(
    Extension(state): Extension<Arc<AppState>>,
    body: Result<Json<ConversationRequest<crate::models::todo::dispatch::TodoReopenGoalRequest>>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<TodoGoalDetail>, AppCommandError> {
    let Json(params) = body.map_err(|err| AppCommandError::invalid_input(err.body_text()))?;
    service::dispatch::reopen_goal(&state.db, &state.emitter, params.request, Some(&state.data_dir)).await.map(Json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::to_bytes, http::StatusCode, response::IntoResponse};
    use crate::web::event_bridge::EventEmitter;

    #[tokio::test]
    async fn todo_review_http_validates_signatures_and_rejects_an_inaccessible_batch() {
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
        use crate::models::AgentType;
        use sea_orm::{ActiveModelTrait, ActiveValue::Set};
        use serde_json::{json, Value};

        const TOKEN: &str = "audit-review-fixture";
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let project = seed_folder(&db, dir.path().to_str().unwrap()).await;
        let allowed = seed_conversation(&db, project, AgentType::Codex).await;
        let other = seed_conversation(&db, project, AgentType::Codex).await;
        let denied = seed_conversation(&db, project, AgentType::Codex).await;
        conversation::ActiveModel { id: Set(denied), group_room_id: Set(Some("unavailable-room".into())), ..Default::default() }
            .update(&db.conn).await.unwrap();
        for (cid, key) in [(allowed, "public-a"), (other, "public-b"), (denied, "private")] {
            todo_conversation_turn_event::ActiveModel {
                id: Set(key.into()), conversation_id: Set(cid), turn_key: Set(key.into()),
                relation: Set("none".into()), source: Set("agent".into()),
                schema_version: Set(2), created_at: Set(chrono::Utc::now()),
                ..Default::default()
            }.insert(&db.conn).await.unwrap();
        }
        let audit = service::list_turn_events(&db.conn, None).await.unwrap();
        let item = |id: &str, state: &str| json!({"eventId": id,
            "signature": audit.iter().find(|item| item.id == id).unwrap().signature, "state": state});
        let app = Arc::new(AppState::new_for_test(db, dir.path().to_owned()));
        let mut broadcasts = app.event_broadcaster.subscribe();
        let server = axum_test::TestServer::new(crate::web::router::build_router(
            app.clone(), TOKEN.into(), dir.path().to_owned(), app.web_server_state.shutdown_signal(),
        )).unwrap();
        let post = |body: Value| server.post("/api/todo_review_turn_events").authorization_bearer(TOKEN).json(&body);
        let batch = json!({"request": {"items": [item("public-a", "reviewed"), item("public-b", "dismissed")]}});
        server.post("/api/todo_review_turn_events").json(&batch).await.assert_status_unauthorized();
        let bad_state = post(json!({"request":{"items":[item("public-a","bad-state")]}})).await;
        assert_eq!(bad_state.status_code(), StatusCode::BAD_REQUEST);
        assert_eq!(bad_state.json::<Value>()["code"], "invalid_input");
        assert_eq!(post(json!({"request":{"items":[item("public-a","reviewed"),item("private","reviewed")]}})).await.status_code(), StatusCode::NOT_FOUND);
        let row = todo_conversation_turn_event::Entity::find_by_id("public-a").one(&app.db.conn).await.unwrap().unwrap();
        assert_eq!(row.review_state, "pending");
        let sent = post(batch.clone()).await;
        assert_eq!(sent.status_code(), StatusCode::OK);
        assert_eq!(sent.json::<Value>()["updated"], json!(["public-a", "public-b"]));
        let broadcast = broadcasts.try_recv().unwrap();
        assert_eq!(broadcast.channel, "todo://conversation-sync");
        assert_eq!(broadcast.payload.as_ref(), &json!({
            "conversationId": 0, "eventId": null, "activeGoalId": null, "reason": "review_updated",
        }));
        assert!(matches!(broadcasts.try_recv(), Err(tokio::sync::broadcast::error::TryRecvError::Empty)));
        let replay = post(batch).await.json::<Value>();
        assert_eq!(replay["updated"], json!([]));
        assert_eq!(replay["skipped"][0]["reason"], "unchanged");
        let row = todo_conversation_turn_event::Entity::find_by_id("public-a").one(&app.db.conn).await.unwrap().unwrap();
        assert_eq!(row.review_state, "reviewed");
        assert_eq!(row.reviewed_by.as_deref(), Some("web"));
        assert!(row.reviewed_at.is_some());
        assert_eq!(row.review_signature.as_deref(), item("public-a", "reviewed")["signature"].as_str());
        let stale = post(json!({"request":{"items":[{"eventId":"public-a","signature":"old","state":"pending"}]}})).await.json::<Value>();
        assert_eq!(stale["skipped"][0]["reason"], "signature_mismatch");
        let legacy_import = post(json!({"request":{"pendingOnly":true,"items":[item("public-b","reviewed")]}})).await.json::<Value>();
        assert_eq!(legacy_import["skipped"][0]["reason"], "not_pending");
        let clear = post(json!({"request":{"items":[item("public-a","pending")]}})).await.json::<Value>();
        assert_eq!(clear["updated"], json!(["public-a"]));
        let row = todo_conversation_turn_event::Entity::find_by_id("public-a").one(&app.db.conn).await.unwrap().unwrap();
        assert!(row.reviewed_at.is_none() && row.reviewed_by.is_none() && row.review_signature.is_none());
    }

    #[tokio::test]
    async fn todo_tombstone_http_reports_available_expired_and_hides_unauthorized_projects() {
        use crate::db::entities::todo_goal_tombstone as tombstone;
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
        use crate::models::AgentType;
        use sea_orm::{ActiveModelTrait, ActiveValue::Set};
        use serde_json::{json, Value};

        const TOKEN: &str = "audit-tombstone-fixture";
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let folder_id = seed_folder(&db, dir.path().to_str().unwrap()).await;
        let other_dir = tempfile::tempdir().unwrap();
        let visible_folder = seed_folder(&db, other_dir.path().to_str().unwrap()).await;
        let cid = seed_conversation(&db, visible_folder, AgentType::Codex).await;
        let hidden_cid = seed_conversation(&db, visible_folder, AgentType::Codex).await;
        let goal = service::create_goal(&db, dir.path(), serde_json::from_value(json!({
            "title":"Deleted release", "folderId":folder_id,
        })).unwrap()).await.unwrap();
        for conversation_id in [cid, hidden_cid] {
            service::link_conversation_goal(&db.conn, LinkConversationGoalRequest {
                conversation_id, goal_id: goal.id.clone(), set_active: Some(false),
            }, None).await.unwrap();
        }
        conversation::ActiveModel {
            id: Set(hidden_cid), group_room_id: Set(Some("hidden-room".into())), ..Default::default()
        }.update(&db.conn).await.unwrap();
        todo_conversation_turn_event::ActiveModel {
            id: Set("audit-event".into()), conversation_id: Set(cid), turn_key: Set("audit-turn".into()),
            relation: Set("continue".into()), source: Set("agent".into()), goal_id: Set(Some(goal.id.clone())),
            created_at: Set(chrono::Utc::now()), ..Default::default()
        }.insert(&db.conn).await.unwrap();
        service::delete_goal(&db, dir.path(), &goal.id, None, Some("web")).await.unwrap();
        let app = Arc::new(AppState::new_for_test(db, dir.path().to_owned()));
        let server = axum_test::TestServer::new(crate::web::router::build_router(
            app.clone(), TOKEN.into(), dir.path().to_owned(), app.web_server_state.shutdown_signal(),
        )).unwrap();
        let post = |id: &str| server.post("/api/todo_get_goal_tombstone").authorization_bearer(TOKEN).json(&json!({"goalId":id}));
        let visible = post(&goal.id).await.json::<Value>();
        assert_eq!(visible["status"], "available");
        assert_eq!(visible["tombstone"]["snapshot"]["title"], "Deleted release");
        assert_eq!(visible["tombstone"]["snapshot"]["linkedConversationIds"], json!([cid]));
        let hidden = || json!({"status":"not_found"});
        folder::ActiveModel { id: Set(folder_id), deleted_at: Set(Some(chrono::Utc::now())), ..Default::default() }
            .update(&app.db.conn).await.unwrap();
        assert_eq!(post(&goal.id).await.json::<Value>(), hidden());
        assert_eq!(post("missing").await.json::<Value>(), hidden());
        folder::ActiveModel { id: Set(folder_id), deleted_at: Set(None), ..Default::default() }
            .update(&app.db.conn).await.unwrap();
        tombstone::ActiveModel { goal_id: Set(goal.id.clone()), expires_at: Set("2000-01-01T00:00:00.000Z".into()), ..Default::default() }
            .update(&app.db.conn).await.unwrap();
        assert_eq!(post(&goal.id).await.json::<Value>(), json!({"status":"expired"}));
        service::audit::purge_expired_tombstones(&app.db.conn, chrono::Utc::now()).await.unwrap();
        assert_eq!(post(&goal.id).await.json::<Value>(), json!({"status":"expired"}));
    }

    #[tokio::test]
    async fn todo_tombstone_after_gc_matches_exact_secondary_goal_references() {
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
        use crate::models::AgentType;
        use sea_orm::{ActiveModelTrait, ActiveValue::Set};
        use serde_json::json;

        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let project = seed_folder(&db, dir.path().to_str().unwrap()).await;
        let visible = seed_conversation(&db, project, AgentType::Codex).await;
        let hidden = seed_conversation(&db, project, AgentType::Codex).await;
        conversation::ActiveModel {
            id: Set(hidden), group_room_id: Set(Some("hidden-room".into())), ..Default::default()
        }.update(&db.conn).await.unwrap();

        let mut cases = Vec::new();
        for (id, cid, status) in [("ops", visible, "expired"), ("before", visible, "expired"),
            ("after", visible, "expired"), ("hidden", hidden, "not_found"), ("text-only", visible, "not_found")]
        {
            let goal = service::create_goal(&db, dir.path(), serde_json::from_value(json!({
                "title": id, "folderId": project,
            })).unwrap()).await.unwrap();
            let (ops, before, after) = match id {
                "before" => ("[invalid".into(), json!({"created_links": [[goal.id, cid]]}).to_string(), None),
                "after" => ("[]".into(), "{invalid".into(), Some(json!({"goals": [{"id": goal.id}]}).to_string())),
                "text-only" => (json!([{"goalId": format!("{}-suffix", goal.id), "detail": goal.id}]).to_string(),
                    "{}".into(), Some(json!({"goals": [{"id": "other", "details": {"subgoals": [{"id": goal.id}]}}]}).to_string())),
                _ => (json!([{"goalId": goal.id}]).to_string(), "{}".into(), None),
            };
            todo_conversation_turn_event::ActiveModel {
                id: Set(id.into()), conversation_id: Set(cid), turn_key: Set(id.into()),
                relation: Set("continue".into()), source: Set("agent".into()),
                goal_id_snapshot: Set(Some("primary".into())), ops_json: Set(ops),
                before_snapshot_json: Set(before), after_snapshot_json: Set(after),
                created_at: Set(chrono::Utc::now()), ..Default::default()
            }.insert(&db.conn).await.unwrap();
            service::delete_goal(&db, dir.path(), &goal.id, None, None).await.unwrap();
            cases.push((goal.id, status));
        }
        assert_eq!(service::audit::purge_expired_tombstones(&db.conn, chrono::Utc::now() + chrono::Days::new(181)).await.unwrap(), 5);
        let app = Arc::new(AppState::new_for_test(db, dir.path().to_owned()));
        for (goal_id, status) in cases {
            let response = todo_get_goal_tombstone(Extension(app.clone()), Json(DispatchListParams { goal_id })).await.unwrap();
            assert_eq!(serde_json::to_value(response.0).unwrap(), json!({"status": status}));
        }
    }

    #[tokio::test]
    async fn todo_audit_pages_and_actions_use_the_room_access_gate() {
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
        use crate::db::entities::conversation;
        use crate::models::AgentType;
        use sea_orm::{ActiveModelTrait, ActiveValue::Set};

        let db = fresh_in_memory_db().await;
        let data = tempfile::tempdir().unwrap();
        let folder = seed_folder(&db, data.path().to_str().unwrap()).await;
        let visible = seed_conversation(&db, folder, AgentType::Codex).await;
        let hidden = seed_conversation(&db, folder, AgentType::Codex).await;
        conversation::ActiveModel {
            id: Set(hidden), group_room_id: Set(Some("inaccessible-room".into())),
            ..Default::default()
        }.update(&db.conn).await.unwrap();
        let now = chrono::Utc::now();
        for (cid, id) in [(visible, "older-visible"), (hidden, "newer-hidden")] {
            todo_conversation_turn_event::ActiveModel {
                id: Set(id.into()), conversation_id: Set(cid), turn_key: Set(id.into()),
                relation: Set("none".into()), source: Set("agent".into()),
                created_at: Set(if cid == hidden { now } else { now - chrono::Duration::seconds(1) }),
                ..Default::default()
            }.insert(&db.conn).await.unwrap();
        }
        let app = Arc::new(AppState::new_for_test(db, data.path().to_path_buf()));
        let page = todo_list_turn_events(Extension(app.clone()), Some(Json(TurnEventListParams {
            query: Some(TodoTurnEventListQuery { limit: Some(1), ..Default::default() }),
        }))).await.unwrap().0;
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].id, "older-visible");
        let undo = todo_undo_conversation_turn_event(Extension(app.clone()), Json(ConversationRequest {
            request: UndoConversationTurnEventRequest { event_id: "newer-hidden".into() },
        })).await.unwrap_err();
        let rebind = todo_rebind_conversation_turn_event(Extension(app), Json(ConversationRequest {
            request: RebindConversationTurnEventRequest { event_id: "newer-hidden".into(), target_goal_id: "target".into() },
        })).await.unwrap_err();
        assert_eq!(undo.code, crate::app_error::AppErrorCode::NotFound);
        assert_eq!(rebind.code, crate::app_error::AppErrorCode::NotFound);
    }

    #[tokio::test]
    async fn todo_web_context_list_undo_and_rebind_sanitize_audit_snapshots() {
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
        use crate::models::AgentType;
        use sea_orm::{ActiveModelTrait, ActiveValue::Set};
        use serde_json::json;

        let db = fresh_in_memory_db().await;
        let data = tempfile::tempdir().unwrap();
        let private = tempfile::tempdir().unwrap();
        let project = seed_folder(&db, data.path().to_str().unwrap()).await;
        let private_project = seed_folder(&db, private.path().to_str().unwrap()).await;
        folder::ActiveModel { id: Set(private_project), deleted_at: Set(Some(chrono::Utc::now())), ..Default::default() }
            .update(&db.conn).await.unwrap();
        let cid = seed_conversation(&db, project, AgentType::Codex).await;
        let other = seed_conversation(&db, project, AgentType::Codex).await;
        let hidden = seed_conversation(&db, project, AgentType::Codex).await;
        conversation::ActiveModel {
            id: Set(hidden), group_room_id: Set(Some("inaccessible-room".into())), ..Default::default()
        }.update(&db.conn).await.unwrap();
        let target = service::create_goal(&db, data.path(), serde_json::from_value(json!({"title": "Rebind target"})).unwrap()).await.unwrap();
        let before = |touched_goals| json!({"touched_goals": touched_goals, "created_goals": [], "created_links": []}).to_string();
        let after = TodoAuditSnapshot {
            goals: vec![TodoAuditGoalSnapshot {
                id: "public-goal".into(), folder_id: Some(project), linked_conversation_ids: vec![cid, other, hidden],
                ..Default::default()
            }, TodoAuditGoalSnapshot {
                id: "private-goal".into(), title: "Private snapshot".into(), folder_id: Some(private_project),
                linked_conversation_ids: vec![cid], ..Default::default()
            }], ..Default::default()
        };
        for id in ["history", "undo-this", "rebind-this"] {
            let touched = if id == "history" { json!([{
                "id": "private-goal", "title": "Private before snapshot", "description_md": "",
                "subgoals_md": "", "status": "active", "locked_fields_json": "[]", "after_rev": 1,
                "folder_id": private_project,
            }]) } else { json!([]) };
            todo_conversation_turn_event::ActiveModel {
                id: Set(id.into()), conversation_id: Set(cid), turn_key: Set(id.into()),
                relation: Set("continue".into()), source: Set("agent".into()), schema_version: Set(2),
                before_snapshot_json: Set(before(touched)),
                after_snapshot_json: Set((id == "history").then(|| serde_json::to_string(&after).unwrap())),
                undo_after_versions_json: Set(Some("{}".into())), created_at: Set(chrono::Utc::now()),
                ..Default::default()
            }.insert(&db.conn).await.unwrap();
        }

        let app = Arc::new(AppState::new_for_test(db, data.path().to_owned()));
        let check = |events: &[TodoConversationTurnEventItem]| {
            let event = events.iter().find(|event| event.id == "history").unwrap();
            assert!(event.before_snapshot.as_ref().unwrap().goals.is_empty());
            let after = &event.after_snapshot.as_ref().unwrap().goals;
            assert_eq!(after.len(), 1);
            assert_eq!(after[0].id, "public-goal");
            assert_eq!(after[0].linked_conversation_ids, [cid, other]);
        };
        let page = todo_list_turn_events(Extension(app.clone()), None).await.unwrap().0;
        check(&page);
        let context = todo_get_conversation_context(Extension(app.clone()), Json(ConversationParams { conversation_id: cid })).await.unwrap().0;
        check(&context.recent_events);
        let undone = todo_undo_conversation_turn_event(Extension(app.clone()), Json(ConversationRequest {
            request: UndoConversationTurnEventRequest { event_id: "undo-this".into() },
        })).await.unwrap().0;
        check(&undone.recent_events);
        let rebound = todo_rebind_conversation_turn_event(Extension(app), Json(ConversationRequest {
            request: RebindConversationTurnEventRequest { event_id: "rebind-this".into(), target_goal_id: target.id },
        })).await.unwrap().0;
        check(&rebound.recent_events);
    }

    #[tokio::test]
    async fn todo_undo_conflict_is_the_same_ipc_payload_and_routed_http_409() {
        use crate::db::entities::todo_conversation_turn_event as event;
        use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
        use crate::models::AgentType;
        use sea_orm::{ActiveModelTrait, ActiveValue::Set, EntityTrait};
        use serde_json::{json, Value};

        const TOKEN: &str = "todo-undo-contract-token";
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let folder = seed_folder(&db, dir.path().to_str().unwrap()).await;
        let cid = seed_conversation(&db, folder, AgentType::Codex).await;
        let app = Arc::new(AppState::new_for_test(db, dir.path().to_owned()));
        let goal = todo_create_goal(Extension(app.clone()), Json(serde_json::from_value(json!({
            "request": { "title": "Current goal" }
        })).unwrap())).await.unwrap().0;
        let snapshot = json!({
            "after_active_goal_id": goal.id,
            "touched_goals": [{
                "id": goal.id, "title": "Old title", "description_md": "", "subgoals_md": "",
                "status": "active", "locked_fields_json": "[]", "after_rev": goal.rev
            }],
            "created_goals": [], "created_links": []
        });
        let router = crate::web::router::build_router(
            app.clone(), TOKEN.into(), dir.path().to_owned(), app.web_server_state.shutdown_signal(),
        );
        let server = axum_test::TestServer::new(router).unwrap();
        for (reason, expected) in [
            ("legacy_version_unknown", None),
            ("version_mismatch", Some(goal.write_version - 1)),
        ] {
            event::ActiveModel {
                id: Set(reason.into()),
                conversation_id: Set(cid),
                turn_key: Set(reason.into()),
                goal_id: Set(Some(goal.id.clone())),
                relation: Set("continue".into()),
                source: Set("agent".into()),
                before_snapshot_json: Set(snapshot.to_string()),
                undo_after_versions_json: Set(expected.map(|version| json!({ (&goal.id): version }).to_string())),
                created_at: Set(chrono::Utc::now()),
                ..Default::default()
            }.insert(&app.db.conn).await.unwrap();

            let body = json!({ "request": { "eventId": reason } });
            let ipc = crate::commands::todo::undo_turn_event_core(
                &app.db, serde_json::from_value(body["request"].clone()).unwrap(), &EventEmitter::Noop,
            ).await.unwrap_err();
            let response = server.post("/api/todo_undo_conversation_turn_event")
                .authorization_bearer(TOKEN).json(&body).await;
            assert_eq!(response.status_code(), StatusCode::CONFLICT);
            let web = response.json::<Value>();
            assert_eq!(web, serde_json::to_value(ipc).unwrap());
            assert_eq!(web["code"], "undo_conflict");
            assert_eq!(web["data"]["conflicts"], json!([{
                "goalId": goal.id, "reason": reason, "expectedRev": expected,
                "currentRev": expected.map(|_| goal.write_version),
            }]));
            let saved = event::Entity::find_by_id(reason).one(&app.db.conn).await.unwrap().unwrap();
            assert_eq!(saved.reverted_at, None);
            assert_eq!(saved.undo_result_json, None);
        }
    }

    #[tokio::test]
    async fn todo_update_conflict_is_the_same_ipc_payload_and_http_409() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::new_for_test(db, dir.path().to_path_buf()));
        let goal = todo_create_goal(Extension(state.clone()), Json(serde_json::from_value(serde_json::json!({
            "request": { "title": "Before" }
        })).unwrap())).await.unwrap().0;
        let body = serde_json::json!({
            "id": goal.id, "request": {"title": "Winner", "expectedVersion": goal.write_version}
        });
        let updated = todo_update_goal(Extension(state.clone()), Json(serde_json::from_value(body.clone()).unwrap())).await.unwrap().0;
        assert_eq!(serde_json::to_value(&updated).unwrap()["writeVersion"], goal.write_version + 1);

        let params: UpdateGoalParams = serde_json::from_value(body.clone()).unwrap();
        let ipc = crate::commands::todo::update_goal_core(&state.db, &params.id, params.request, &EventEmitter::Noop, None)
            .await.unwrap_err();
        let response = todo_update_goal(Extension(state.clone()), Json(serde_json::from_value(body).unwrap()))
            .await.unwrap_err().into_response();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        let response: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(response, serde_json::to_value(ipc).unwrap());
        assert_eq!(response["code"], "todo_version_conflict");
        let legacy = todo_update_goal(Extension(state), Json(serde_json::from_value(serde_json::json!({
            "id": goal.id, "request": {"title": "Legacy client"}
        })).unwrap())).await.unwrap().0;
        assert_eq!(legacy.write_version, updated.write_version + 1);
        assert_eq!(legacy.title, "Legacy client");
    }
}
