use std::sync::Arc;
use std::path::{Component, Path, PathBuf};

use axum::{extract::Extension, Json};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use serde::Deserialize;

use crate::app_error::AppCommandError;
use crate::app_state::AppState;
use crate::db::entities::{folder, todo_attachment};
use crate::db::error::DbError;
use crate::db::service::todo_service as service;
use crate::models::todo::*;
use crate::todo_fs;

fn resolved_web_path(path: &Path) -> Result<PathBuf, DbError> {
    if !path.is_absolute() || path.components().any(|part| matches!(part, Component::ParentDir)) {
        return Err(DbError::Validation("Web path must be absolute and contain no '..'".into()));
    }
    let mut existing = path;
    while !existing.exists() {
        existing = existing.parent().ok_or_else(|| DbError::Validation("Invalid web path".into()))?;
    }
    let canonical = existing.canonicalize()?;
    Ok(canonical.join(path.strip_prefix(existing).map_err(|_| DbError::Validation("Invalid web path".into()))?))
}

pub(super) async fn ensure_web_path_allowed(
    state: &AppState,
    path: &Path,
) -> Result<PathBuf, DbError> {
    let target = resolved_web_path(path)?;
    if target.starts_with(resolved_web_path(&state.data_dir)?) { return Ok(target); }
    let folders = folder::Entity::find()
        .filter(folder::Column::DeletedAt.is_null())
        .all(&state.db.conn).await?;
    if folders.iter().any(|folder| resolved_web_path(Path::new(&folder.path))
        .is_ok_and(|root| target.starts_with(root))) { return Ok(target); }
    Err(DbError::Validation("Path is outside Codeg data and registered workspaces".into()))
}

async fn markdown_path_validator(state: &AppState) -> Result<impl Fn(&Path) -> Result<(), DbError>, DbError> {
    let mut roots = vec![state.data_dir.clone()];
    let folders = folder::Entity::find().filter(folder::Column::DeletedAt.is_null()).all(&state.db.conn).await?;
    roots.extend(folders.into_iter().map(|folder| PathBuf::from(folder.path)));
    Ok(move |path: &Path| {
        let target = resolved_web_path(path)?;
        if roots.iter().any(|root| resolved_web_path(root).is_ok_and(|root| target.starts_with(root))) { return Ok(()); }
        Err(DbError::Validation("Path is outside Codeg data and registered workspaces".into()))
    })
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
            ensure_web_path_allowed(state, Path::new(active)).await?;
        }
        if check_original && !row.original_path.is_empty() {
            ensure_web_path_allowed(state, Path::new(&row.original_path)).await?;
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
    Ok(Json(service::list_turn_events(&state.db.conn, body.and_then(|Json(params)| params.query)).await?))
}

pub async fn todo_get_conversation_context(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationParams>,
) -> Result<Json<TodoConversationContext>, AppCommandError> {
    Ok(Json(service::get_conversation_context(&state.db.conn, params.conversation_id).await?))
}

pub async fn todo_update_conversation_state(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationRequest<UpdateConversationTodoStateRequest>>,
) -> Result<Json<TodoConversationContext>, AppCommandError> {
    Ok(Json(service::update_conversation_state(&state.db.conn, params.request, Some(&state.emitter)).await?))
}

pub async fn todo_link_conversation_goal(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationRequest<LinkConversationGoalRequest>>,
) -> Result<Json<TodoConversationContext>, AppCommandError> {
    Ok(Json(service::link_conversation_goal(&state.db.conn, params.request, Some(&state.emitter)).await?))
}

pub async fn todo_unlink_conversation_goal(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationRequest<UnlinkConversationGoalRequest>>,
) -> Result<Json<TodoConversationContext>, AppCommandError> {
    Ok(Json(service::unlink_conversation_goal(&state.db.conn, params.request, Some(&state.emitter)).await?))
}

pub async fn todo_undo_conversation_turn_event(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationRequest<UndoConversationTurnEventRequest>>,
) -> Result<Json<TodoConversationContext>, AppCommandError> {
    Ok(Json(crate::commands::todo::undo_turn_event_core(&state.db, params.request, &state.emitter).await?))
}

pub async fn todo_rebind_conversation_turn_event(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<ConversationRequest<RebindConversationTurnEventRequest>>,
) -> Result<Json<TodoConversationContext>, AppCommandError> {
    Ok(Json(service::rebind_conversation_turn_event(&state.db.conn, params.request, Some(&state.emitter)).await?))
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
        ensure_web_path_allowed(&state, Path::new(path)).await?;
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
    let linked = service::delete_goal(&state.db, &state.data_dir, &params.id, params.expected_version).await?;
    service::emit_goal_changed_sync_for_conversations(Some(&state.emitter), &params.id, "manual_goal_delete", &linked);
    Ok(Json(()))
}

pub async fn todo_add_attachment_paths(
    Extension(state): Extension<Arc<AppState>>,
    Json(params): Json<AddAttachmentPathsParams>,
) -> Result<Json<Vec<TodoAttachmentInfo>>, AppCommandError> {
    for path in &params.request.paths {
        ensure_web_path_allowed(&state, Path::new(path)).await?;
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
        ensure_web_path_allowed(&state, Path::new(path)).await?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::to_bytes, http::StatusCode, response::IntoResponse};
    use crate::web::event_bridge::EventEmitter;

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
