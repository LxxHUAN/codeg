use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use base64::Engine;
use chrono::Utc;
use sea_orm::ExprTrait;
use sea_orm::{sea_query::Expr, ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder, QuerySelect, QueryTrait, Select, TransactionTrait};

use crate::db::entities::{folder, todo_attachment as attachment, todo_goal as goal, todo_goal_conversation as link};
use crate::db::error::{sqlite_extended_code, DbError};
use crate::db::AppDatabase;
use crate::models::todo::*;
use crate::todo_fs;
use crate::web::event_bridge::EventEmitter;
pub mod audit;
pub mod markdown;
mod web_paths;
pub use web_paths::{ensure_web_path_allowed, resolved_web_path, web_path_validator};
pub mod dispatch;
pub mod policy;
pub mod suggestion;
pub mod subgoals;
pub use markdown::sync_markdown_now;
pub mod sync;
pub use sync::*;

pub type MarkdownPathValidator<'a> = &'a (dyn Fn(&Path) -> Result<(), DbError> + Sync);

fn validate_goal(title: &str, status: &str, priority: &str, due: Option<&str>) -> Result<(), DbError> {
    if title.trim().is_empty() { return Err(DbError::Validation("TODO title is required / 目标标题不能为空".into())); }
    if !["planning", "active", "done", "paused", "archived"].contains(&status) { return Err(DbError::Validation("Invalid TODO status".into())); }
    // Keep old values readable while accepting the approved four-level UI.
    if !["high", "medium", "low", "p0", "p1", "p2", "p3"].contains(&priority) { return Err(DbError::Validation("Invalid TODO priority".into())); }
    if let Some(due) = due {
        chrono::NaiveDate::parse_from_str(due, "%Y-%m-%d").map_err(|_| DbError::Validation("Invalid dueDate; use YYYY-MM-DD".into()))?;
    }
    Ok(())
}

async fn goal_details<C: ConnectionTrait>(db: &C, rows: Vec<goal::Model>) -> Result<Vec<TodoGoalDetail>, DbError> {
    if rows.is_empty() { return Ok(Vec::new()); }
    let goal_ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
    let mut subgoal_ids = subgoals::active_for_goals(db, &rows).await?;
    let mut linked = sync::conversation_ids_by_goal(db, &goal_ids).await?;
    let folder_ids: HashSet<_> = rows.iter().filter_map(|r| r.folder_id).collect();
    let folders = if folder_ids.is_empty() { HashMap::new() } else {
        folder::Entity::find().filter(folder::Column::Id.is_in(folder_ids))
            .all(db).await?.into_iter().map(|f| (f.id, f.name)).collect()
    };
    let mut by_goal: HashMap<String, Vec<_>> = HashMap::new();
    let mut exists_cache = HashMap::new();
    for row in attachment::Entity::find().filter(attachment::Column::GoalId.is_in(goal_ids))
        .order_by_asc(attachment::Column::CreatedAt).all(db).await? {
        let active = attachment_path(&row);
        let exists = *exists_cache.entry(active.to_owned()).or_insert_with(|| !active.is_empty() && Path::new(active).exists());
        by_goal.entry(row.goal_id.clone()).or_default().push(attachment_with_exists(row, exists));
    }
    Ok(rows.into_iter().map(|row| {
        let attachments = by_goal.remove(&row.id).unwrap_or_default();
        let linked_conversation_ids = linked.remove(&row.id).unwrap_or_default();
        let subgoals = subgoal_ids.remove(&row.id).unwrap_or_default();
        let folder_name = row.folder_id.and_then(|id| folders.get(&id).cloned());
        TodoGoalDetail {
            id: row.id, title: row.title, description_md: row.description_md, subgoals_md: row.subgoals_md,
            subgoals,
            status: row.status, origin: row.origin, locked_fields: sync::parse_locked_fields(&row.locked_fields_json), rev: row.rev, linked_conversation_ids,
            write_version: row.write_version,
            write_version_decimal: row.write_version.to_string(),
            priority: row.priority, folder_id: row.folder_id, folder_name,
            color: row.color, due_date: row.due_date, pinned: row.pinned,
            tags: serde_json::from_str(&row.tags_json).unwrap_or_default(), md_sync_enabled: row.md_sync_enabled,
            md_sync_path: row.md_sync_path, md_last_synced_at: row.md_last_synced_at,
            sort_order: row.sort_order, created_at: row.created_at, updated_at: row.updated_at, attachments,
        }
    }).collect())
}

pub fn attachment_path(row: &attachment::Model) -> &str {
    if row.storage_mode == "copy" { row.stored_path.as_deref().unwrap_or("") } else { &row.original_path }
}

fn attachment_info(row: attachment::Model) -> TodoAttachmentInfo {
    let active = attachment_path(&row);
    let exists = !active.is_empty() && Path::new(active).exists();
    attachment_with_exists(row, exists)
}

fn attachment_with_exists(row: attachment::Model, exists: bool) -> TodoAttachmentInfo {
    TodoAttachmentInfo {
        id: row.id, goal_id: row.goal_id, kind: row.kind, storage_mode: row.storage_mode,
        display_name: row.display_name, original_path: row.original_path, stored_path: row.stored_path,
        size_bytes: row.size_bytes, include_in_dispatch: row.include_in_dispatch,
        created_at: row.created_at, updated_at: row.updated_at, exists,
    }
}

// shortcut: goals list is unpaginated; add cursor pagination if >500 goals
#[codeg_macros::boxed_async]
pub async fn list_goals(db: &AppDatabase, query: Option<TodoGoalListQuery>) -> Result<Vec<TodoGoalDetail>, DbError> {
    let mut goals = goal::Entity::find();
    if let Some(cid) = query.and_then(|q| q.conversation_id) {
        let linked = link::Entity::find().select_only().column(link::Column::GoalId)
            .filter(link::Column::ConversationId.eq(cid)).into_query();
        goals = goals.filter(goal::Column::Id.in_subquery(linked));
    }
    let ordered = goals.order_by_desc(goal::Column::Pinned)
        .order_by_asc(goal::Column::SortOrder).order_by_desc(goal::Column::CreatedAt);
    read_goal_snapshots(&db.conn, ordered).await
}

#[codeg_macros::boxed_async]
pub async fn get_goal(db: &AppDatabase, id: &str) -> Result<TodoGoalDetail, DbError> {
    get_goal_snapshot(&db.conn, id).await
}

async fn get_goal_snapshot(db: &DatabaseConnection, id: &str) -> Result<TodoGoalDetail, DbError> {
    read_goal_snapshots(db, goal::Entity::find_by_id(id)).await?.pop()
        .ok_or_else(|| DbError::NotFound(format!("TODO goal {id}")))
}

async fn read_goal_snapshots(db: &DatabaseConnection, goals: Select<goal::Entity>) -> Result<Vec<TodoGoalDetail>, DbError> {
    let read = |goals: Select<goal::Entity>, lock: bool| async move {
        let txn = db.begin().await?;
        if lock {
            // Another connection committed while this read lazily built an
            // index. Refresh the goal under the writer before retrying.
            txn.execute_unprepared("UPDATE todo_subgoal SET ordinal = ordinal WHERE 0").await?;
        }
        let details = goal_details(&txn, goals.all(&txn).await?).await?;
        txn.commit().await?;
        Ok(details)
    };
    match read(goals.clone(), false).await {
        Err(DbError::Database(error)) if sqlite_extended_code(&error) == Some(517) => read(goals, true).await,
        result => result,
    }
}

pub async fn read_goal<C: ConnectionTrait>(db: &C, id: &str) -> Result<TodoGoalDetail, DbError> {
    let rows = goal::Entity::find_by_id(id).all(db).await?;
    goal_details(db, rows).await?.pop().ok_or_else(|| DbError::NotFound(format!("TODO goal {id}")))
}

pub async fn require_goal<C: ConnectionTrait>(db: &C, id: &str) -> Result<goal::Model, DbError> {
    goal::Entity::find_by_id(id).one(db).await?
        .ok_or_else(|| DbError::NotFound(format!("TODO goal {id}")))
}

pub fn require_version(id: &str, current: i64, expected: Option<i64>) -> Result<(), DbError> {
    if expected.is_some_and(|version| version != current) {
        return Err(DbError::TodoVersionConflict(id.into()));
    }
    Ok(())
}

fn goal_write_error(error: DbErr, id: &str) -> DbError {
    // A WAL reader cannot upgrade a stale snapshot to a writer, even if
    // another goal caused the intervening commit. SQLite returns code 517.
    if sqlite_extended_code(&error) == Some(517) {
        DbError::TodoVersionConflict(id.into())
    } else {
        error.into()
    }
}

pub async fn save_goal<C: ConnectionTrait>(db: &C, id: &str, version: i64, row: goal::ActiveModel) -> Result<(), DbError> {
    save_goal_with_subgoals(db, id, version, row, subgoals::Source::Stored).await
}

async fn save_goal_with_subgoals<C: ConnectionTrait>(db: &C, id: &str, version: i64, mut row: goal::ActiveModel, source: subgoals::Source<'_>) -> Result<(), DbError> {
    let changed_subgoals = match &row.subgoals_md { Set(value) => Some(value.clone()), _ => None };
    row.write_version = Set(version + 1);
    let write = goal::Entity::update_many().set(row)
        .filter(goal::Column::Id.eq(id))
        .filter(goal::Column::WriteVersion.eq(version))
        .exec(db).await.map_err(|error| goal_write_error(error, id))?;
    if write.rows_affected == 0 {
        return Err(DbError::TodoVersionConflict(id.into()));
    }
    if let Some(markdown) = changed_subgoals {
        subgoals::reconcile(db, id, &markdown, source).await?;
    }
    Ok(())
}

#[codeg_macros::boxed_async]
pub async fn create_goal(db: &AppDatabase, _data_dir: &Path, req: CreateTodoGoalRequest) -> Result<TodoGoalDetail, DbError> {
    create_goal_with_subgoals(db, req, subgoals::Source::Stored).await
}

async fn create_goal_with_subgoals(db: &AppDatabase, req: CreateTodoGoalRequest, source: subgoals::Source<'_>) -> Result<TodoGoalDetail, DbError> {
    if let Some(path) = req.md_sync_path.as_deref() { todo_fs::validate_markdown_sync_path(Path::new(path))?; }
    let status = req.status.unwrap_or_else(|| "active".into());
    let priority = req.priority.unwrap_or_else(|| "medium".into());
    validate_goal(&req.title, &status, &priority, req.due_date.as_deref())?;
    if let Some(id) = req.folder_id { if folder::Entity::find_by_id(id).one(&db.conn).await?.is_none() { return Err(DbError::NotFound(format!("folder {id}"))); } }
    let now = Utc::now();
    let id = uuid::Uuid::new_v4().to_string();
    let txn = db.conn.begin().await?;
    let row = goal::ActiveModel {
        id: Set(id.clone()), title: Set(req.title), description_md: Set(req.description_md),
        subgoals_md: Set(req.subgoals_md), status: Set(status), origin: Set("user".into()), locked_fields_json: Set("[]".into()), rev: Set(1), priority: Set(priority),
        write_version: Set(1),
        folder_id: Set(req.folder_id), color: Set(req.color.unwrap_or_else(|| "#3b82f6".into())),
        due_date: Set(req.due_date), pinned: Set(req.pinned),
        tags_json: Set(serde_json::to_string(&req.tags).map_err(|e| DbError::Validation(e.to_string()))?),
        md_sync_enabled: Set(req.md_sync_enabled), md_sync_path: Set(req.md_sync_path), md_last_synced_at: Set(None),
        sort_order: Set(req.sort_order), created_at: Set(now), updated_at: Set(now),
    }.insert(&txn).await?;
    subgoals::reconcile(&txn, &id, &row.subgoals_md, source).await?;
    txn.commit().await?;
    markdown::publish_best_effort(&db.conn, &id, None, None).await;
    get_goal(db, &id).await
}

#[codeg_macros::boxed_async]
pub async fn update_goal(db: &AppDatabase, id: &str, req: UpdateTodoGoalRequest, emitter: Option<&EventEmitter>, validate_path: Option<MarkdownPathValidator<'_>>) -> Result<TodoGoalDetail, DbError> {
    update_goal_with_subgoals(db, id, req, emitter, validate_path, subgoals::Source::Stored).await
}

async fn update_goal_with_subgoals(db: &AppDatabase, id: &str, req: UpdateTodoGoalRequest, emitter: Option<&EventEmitter>, validate_path: Option<MarkdownPathValidator<'_>>, source: subgoals::Source<'_>) -> Result<TodoGoalDetail, DbError> {
    let writer = markdown::lock_goal(id).await;
    let txn = db.conn.begin().await?;
    let old = require_goal(&txn, id).await?;
    require_version(id, old.write_version, req.expected_version)?;
    let identities = req.subgoal_identities.as_deref();
    let source = match identities {
        Some(identities) if source == subgoals::Source::Stored
            && req.subgoals_md.is_some() && req.expected_version.is_some() =>
            subgoals::Source::Visual(identities),
        Some(_) => return Err(DbError::Validation("Subgoal identities require a versioned visual checklist update".into())),
        None => source,
    };
    if source == subgoals::Source::ExternalMarkdown {
        subgoals::active_identities(&txn, id, &old.subgoals_md).await?;
    }
    let enabled = req.md_sync_enabled.unwrap_or(old.md_sync_enabled);
    let path = match &req.md_sync_path {
        Some(path) => path.as_deref(),
        None if enabled && validate_path.is_some() => old.md_sync_path.as_deref(),
        None => None,
    };
    if let Some(path) = path {
        let path = Path::new(path);
        todo_fs::validate_markdown_sync_path(path)?;
        if let Some(validate) = validate_path { validate(path)?; }
    }
    let title_changed = req.title.as_ref().is_some_and(|v| v != &old.title);
    let description_changed = req.description_md.as_ref().is_some_and(|v| v != &old.description_md);
    let mut locked_fields = sync::parse_locked_fields(&old.locked_fields_json);
    if let Some(fields) = &req.locked_fields {
        if fields.iter().any(|f| !["title", "description_md", "subgoals_md", "status"].contains(&f.as_str())) {
            return Err(DbError::Validation("Invalid lockedFields value".into()));
        }
        locked_fields = fields.clone();
    } else {
        for (changed, name) in [(title_changed, "title"), (description_changed, "description_md")] {
            if changed && !locked_fields.iter().any(|field| field == name) { locked_fields.push(name.into()); }
        }
    }
    let title = req.title.unwrap_or(old.title.clone());
    let status = req.status.unwrap_or(old.status.clone());
    let priority = req.priority.unwrap_or(old.priority.clone());
    let due = req.due_date.unwrap_or(old.due_date.clone());
    validate_goal(&title, &status, &priority, due.as_deref())?;
    let folder_id = req.folder_id.unwrap_or(old.folder_id);
    if let Some(folder_id) = folder_id { if folder::Entity::find_by_id(folder_id).one(&txn).await?.is_none() { return Err(DbError::NotFound(format!("folder {folder_id}"))); } }
    let next_rev = old.rev + 1;
    let version = old.write_version;
    let mut row: goal::ActiveModel = old.into();
    row.locked_fields_json = Set(serde_json::to_string(&locked_fields).map_err(|e| DbError::Validation(e.to_string()))?);
    row.rev = Set(next_rev);
    row.title = Set(title); row.status = Set(status); row.priority = Set(priority); row.due_date = Set(due); row.folder_id = Set(folder_id);
    if let Some(v) = req.description_md { row.description_md = Set(v); }
    if let Some(v) = req.subgoals_md { row.subgoals_md = Set(v); }
    if let Some(v) = req.color { row.color = Set(v); }
    if let Some(v) = req.pinned { row.pinned = Set(v); }
    if let Some(v) = req.tags { row.tags_json = Set(serde_json::to_string(&v).map_err(|e| DbError::Validation(e.to_string()))?); }
    if let Some(v) = req.md_sync_enabled { row.md_sync_enabled = Set(v); }
    if let Some(v) = req.md_sync_path { row.md_sync_path = Set(v); }
    if let Some(v) = req.sort_order { row.sort_order = Set(v); }
    row.updated_at = Set(Utc::now());
    save_goal_with_subgoals(&txn, id, version, row, source).await?;
    let mut updated = read_goal(&txn, id).await?;
    txn.commit().await.map_err(|error| goal_write_error(error, id))?;
    drop(writer);
    if source != subgoals::Source::ExternalMarkdown {
        if let Some(published) = markdown::publish_snapshot_best_effort(&db.conn, &updated, emitter, None).await {
            updated.md_last_synced_at = Some(published);
        }
    }
    Ok(updated)
}

fn remove_managed(data_dir: &Path, goal_id: &str, attachment_id: &str) -> Result<(), DbError> {
    let path = todo_fs::managed_dir(data_dir, goal_id, attachment_id);
    if path.exists() { std::fs::remove_dir_all(path)?; }
    Ok(())
}

#[codeg_macros::boxed_async]
pub async fn delete_goal(db: &AppDatabase, data_dir: &Path, id: &str, expected_version: Option<i64>, deleted_by: Option<&str>) -> Result<Vec<i32>, DbError> {
    let _writer = markdown::lock_goal(id).await;
    let txn = db.conn.begin().await?;
    let row = require_goal(&txn, id).await?;
    require_version(id, row.write_version, expected_version)?;
    audit::freeze_deleted_goal(&txn, &row, deleted_by).await.map_err(|error| match error {
        DbError::Database(error) => goal_write_error(error, id),
        error => error,
    })?;
    let linked = link::Entity::find().filter(link::Column::GoalId.eq(id)).all(&txn).await?
        .into_iter().map(|row| row.conversation_id).collect();
    attachment::Entity::delete_many().filter(attachment::Column::GoalId.eq(id))
        .exec(&txn).await.map_err(|error| goal_write_error(error, id))?;
    let deleted = goal::Entity::delete_by_id(id).filter(goal::Column::WriteVersion.eq(row.write_version))
        .exec(&txn).await.map_err(|error| goal_write_error(error, id))?;
    if deleted.rows_affected == 0 { return Err(DbError::TodoVersionConflict(id.into())); }
    txn.commit().await?;
    let path = data_dir.join("todo-attachments").join(id);
    if path.exists() {
        if let Err(error) = std::fs::remove_dir_all(&path) {
            tracing::warn!(target: "codeg_lib::db::service::todo_service", goal_id = id, error = %error, "TODO managed attachment cleanup failed");
        }
    }
    Ok(linked)
}

async fn require_attachment<C: ConnectionTrait>(db: &C, id: &str) -> Result<attachment::Model, DbError> {
    attachment::Entity::find_by_id(id.to_owned()).one(db).await?
        .ok_or_else(|| DbError::NotFound(format!("TODO attachment {id}")))
}
pub async fn get_attachment_goal_id(db: &AppDatabase, id: &str) -> Result<String, DbError> {
    Ok(require_attachment(&db.conn, id).await?.goal_id)
}

async fn bump_goal_for_attachment<C: ConnectionTrait>(db: &C, goal_id: &str, expected_version: Option<i64>) -> Result<(), DbError> {
    let mut update = goal::Entity::update_many().filter(goal::Column::Id.eq(goal_id))
        .col_expr(goal::Column::Rev, Expr::col(goal::Column::Rev).add(1))
        .col_expr(goal::Column::WriteVersion, Expr::col(goal::Column::WriteVersion).add(1))
        .col_expr(goal::Column::UpdatedAt, Expr::value(Utc::now()));
    if let Some(version) = expected_version {
        update = update.filter(goal::Column::WriteVersion.eq(version));
    }
    let result = update.exec(db).await.map_err(|error| goal_write_error(error, goal_id))?;
    if result.rows_affected == 0 {
        return Err(if expected_version.is_some() { DbError::TodoVersionConflict(goal_id.into()) }
            else { DbError::NotFound(format!("TODO goal {goal_id}")) });
    }
    Ok(())
}

// Prepared managed copies are owned by the request until its DB rows commit.
#[derive(Default)]
struct AttachmentCopies(Vec<PathBuf>);

impl Drop for AttachmentCopies {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

#[codeg_macros::boxed_async]
pub async fn add_attachment_paths(db: &AppDatabase, data_dir: &Path, goal_id: &str, req: AddTodoAttachmentPathsRequest) -> Result<Vec<TodoAttachmentInfo>, DbError> {
    let _writer = markdown::lock_goal(goal_id).await;
    require_goal(&db.conn, goal_id).await?;
    if !["ref", "copy"].contains(&req.storage_mode.as_str()) { return Err(DbError::Validation("Invalid storageMode".into())); }
    let ref_tx = if req.storage_mode == "ref" {
        Some(super::folder_service::begin_chat_dir_write(&db.conn).await?)
    } else {
        None
    };
    let mut copies = AttachmentCopies::default();
    let mut prepared = Vec::new();
    for raw in req.paths {
        let path = PathBuf::from(&raw);
        let canonical = path.canonicalize()?;
        let meta = std::fs::metadata(&canonical)?;
        if !meta.is_file() && !meta.is_dir() { return Err(DbError::Validation("Attachment must be a file or folder".into())); }
        let id = uuid::Uuid::new_v4().to_string();
        let stored = if req.storage_mode == "copy" {
            let dir = todo_fs::managed_dir(data_dir, goal_id, &id);
            let dest = dir.join(canonical.file_name().unwrap_or_default());
            copies.0.push(dir);
            todo_fs::copy_bounded(&canonical, &dest)?;
            Some(dest.to_string_lossy().into_owned())
        } else { None };
        let now = Utc::now();
        prepared.push(attachment::ActiveModel {
            id: Set(id), goal_id: Set(goal_id.into()),
            kind: Set(if meta.is_dir() { "folder" } else { "file" }.into()),
            storage_mode: Set(req.storage_mode.clone()),
            display_name: Set(canonical.file_name().unwrap_or_default().to_string_lossy().into_owned()),
            original_path: Set(canonical.to_string_lossy().into_owned()), stored_path: Set(stored),
            size_bytes: Set(if meta.is_file() { Some(meta.len() as i64) } else { None }),
            include_in_dispatch: Set(true), created_at: Set(now), updated_at: Set(now),
        });
    }
    let txn = match ref_tx {
        Some(tx) => tx,
        None => db.conn.begin().await?,
    };
    let mut output = Vec::new();
    for row in prepared {
        bump_goal_for_attachment(&txn, goal_id, None).await?;
        output.push(attachment_info(row.insert(&txn).await?));
    }
    txn.commit().await?;
    copies.0.clear();
    Ok(output)
}

#[codeg_macros::boxed_async]
pub async fn upload_attachment_files(db: &AppDatabase, data_dir: &Path, goal_id: &str, req: UploadTodoAttachmentsRequest) -> Result<TodoAttachmentInfo, DbError> {
    let _writer = markdown::lock_goal(goal_id).await;
    require_goal(&db.conn, goal_id).await?;
    if req.files.is_empty() || req.files.len() > 200 { return Err(DbError::Validation("Upload requires 1 to 200 files".into())); }
    let folder = req.root_folder_name.is_some() || req.files.len() > 1 || req.files.iter().any(|f| f.relative_path.contains('/'));
    let root_name = req.root_folder_name.as_deref().unwrap_or("upload");
    if folder { todo_fs::safe_relative(root_name)?; if root_name.contains('/') { return Err(DbError::Validation("rootFolderName must be one name".into())); } }
    let id = uuid::Uuid::new_v4().to_string();
    let dir = todo_fs::managed_dir(data_dir, goal_id, &id);
    let mut copies = AttachmentCopies(vec![dir.clone()]);
    let root = if folder { dir.join(root_name) } else { dir.clone() };
    let mut total = 0u64;
    let result = (|| -> Result<(), DbError> {
        for file in &req.files {
            let relative = todo_fs::safe_relative(&file.relative_path)?;
            let bytes = base64::engine::general_purpose::STANDARD.decode(&file.content_base64)
                .map_err(|e| DbError::Validation(format!("Invalid base64 upload: {e}")))?;
            total = total.saturating_add(bytes.len() as u64);
            if total > 100 * 1024 * 1024 { return Err(DbError::Validation("Upload exceeds 100 MB".into())); }
            let relative = if folder && req.root_folder_name.is_some() {
                relative.strip_prefix(root_name).unwrap_or(&relative).to_path_buf()
            } else { relative };
            if relative.as_os_str().is_empty() { return Err(DbError::Validation("Upload file path must include a filename".into())); }
            let target = root.join(relative);
            if let Some(parent) = target.parent() { std::fs::create_dir_all(parent)?; }
            std::fs::write(target, bytes)?;
        }
        Ok(())
    })();
    result?;
    let stored = if folder { root } else { root.join(todo_fs::safe_relative(&req.files[0].relative_path)?) };
    let now = Utc::now();
    let txn = db.conn.begin().await?;
    bump_goal_for_attachment(&txn, goal_id, None).await?;
    let row = attachment::ActiveModel {
        id: Set(id), goal_id: Set(goal_id.into()), kind: Set(if folder { "folder" } else { "file" }.into()),
        storage_mode: Set("copy".into()), display_name: Set(if folder { root_name.to_owned() } else { req.files[0].relative_path.clone() }),
        original_path: Set(String::new()), stored_path: Set(Some(stored.to_string_lossy().into_owned())),
        size_bytes: Set(Some(total as i64)), include_in_dispatch: Set(true), created_at: Set(now), updated_at: Set(now),
    }.insert(&txn).await?;
    txn.commit().await?;
    copies.0.clear();
    Ok(attachment_info(row))
}

#[codeg_macros::boxed_async]
pub async fn update_attachment(db: &AppDatabase, data_dir: &Path, id: &str, req: UpdateTodoAttachmentRequest) -> Result<TodoAttachmentInfo, DbError> {
    let goal_id = get_attachment_goal_id(db, id).await?;
    let _writer = markdown::lock_goal(&goal_id).await;
    let txn = if req.storage_mode.as_deref() == Some("ref") {
        super::folder_service::begin_chat_dir_write(&db.conn).await?
    } else {
        db.conn.begin().await?
    };
    let old = require_attachment(&txn, id).await?;
    if req.expected_version.is_some() {
        let goal = require_goal(&txn, &goal_id).await?;
        require_version(&goal_id, goal.write_version, req.expected_version)?;
    }
    let mut row: attachment::ActiveModel = old.clone().into();
    let mut copies = AttachmentCopies::default();
    let mut remove_copy = false;
    if let Some(mode) = req.storage_mode {
        if !["ref", "copy"].contains(&mode.as_str()) { return Err(DbError::Validation("Invalid storageMode".into())); }
        if mode != old.storage_mode {
            if mode == "copy" {
                let source = Path::new(&old.original_path).canonicalize().map_err(|_| DbError::Validation("Original local path is unavailable / 原始本地路径不可用".into()))?;
                let dir = todo_fs::managed_dir(data_dir, &goal_id, id);
                let dest = dir.join(source.file_name().unwrap_or_default());
                copies.0.push(dir);
                todo_fs::copy_bounded(&source, &dest)?;
                row.stored_path = Set(Some(dest.to_string_lossy().into_owned()));
            } else {
                if old.original_path.is_empty() || !Path::new(&old.original_path).exists() {
                    return Err(DbError::Validation("Original local path is unavailable; web uploads cannot become references / 原始本地路径不可用，网页上传无法切换为引用".into()));
                }
                remove_copy = true;
                row.stored_path = Set(None);
            }
            row.storage_mode = Set(mode);
        }
    }
    if let Some(name) = req.display_name { if name.trim().is_empty() { return Err(DbError::Validation("displayName cannot be empty".into())); } row.display_name = Set(name); }
    if let Some(value) = req.include_in_dispatch { row.include_in_dispatch = Set(value); }
    row.updated_at = Set(Utc::now());
    bump_goal_for_attachment(&txn, &goal_id, req.expected_version).await?;
    let updated = row.update(&txn).await?;
    txn.commit().await?;
    copies.0.clear();
    if remove_copy { cleanup_attachment_copy(data_dir, &goal_id, id); }
    Ok(attachment_info(updated))
}

fn cleanup_attachment_copy(data_dir: &Path, goal_id: &str, id: &str) {
    if let Err(error) = remove_managed(data_dir, goal_id, id) {
        tracing::warn!(target: "codeg_lib::db::service::todo_service", goal_id, attachment_id = id, %error, "TODO managed attachment cleanup failed");
    }
}

#[codeg_macros::boxed_async]
pub async fn delete_attachment(db: &AppDatabase, data_dir: &Path, id: &str, expected_version: Option<i64>) -> Result<String, DbError> {
    let goal_id = get_attachment_goal_id(db, id).await?;
    let _writer = markdown::lock_goal(&goal_id).await;
    let txn = db.conn.begin().await?;
    require_attachment(&txn, id).await?;
    bump_goal_for_attachment(&txn, &goal_id, expected_version).await?;
    attachment::Entity::delete_by_id(id.to_owned()).exec(&txn).await?;
    txn.commit().await?;
    cleanup_attachment_copy(data_dir, &goal_id, id);
    Ok(goal_id)
}

#[codeg_macros::boxed_async]
pub async fn read_attachment_tree(db: &AppDatabase, id: &str) -> Result<TodoAttachmentTreeNode, DbError> {
    let value = attachment_info(require_attachment(&db.conn, id).await?);
    todo_fs::read_tree(todo_fs::active_path(&value))
}

#[codeg_macros::boxed_async]
pub async fn read_attachment_preview(db: &AppDatabase, req: ReadTodoAttachmentPreviewRequest) -> Result<TodoAttachmentPreview, DbError> {
    let value = attachment_info(require_attachment(&db.conn, &req.attachment_id).await?);
    todo_fs::read_preview(todo_fs::active_path(&value), req.relative_path.as_deref())
}

#[codeg_macros::boxed_async]
pub async fn export_markdown(db: &AppDatabase, id: &str) -> Result<String, DbError> {
    Ok(todo_fs::build_goal_markdown(&get_goal(db, id).await?))
}

#[codeg_macros::boxed_async]
pub async fn import_markdown(db: &AppDatabase, _data_dir: &Path, req: ImportTodoMarkdownRequest) -> Result<TodoGoalDetail, DbError> {
    if let Some(path) = req.md_sync_path.as_deref() { todo_fs::validate_markdown_sync_path(Path::new(path))?; }
    let parsed = todo_fs::parse_goal_markdown(&req.markdown)?;
    if let Some(id) = req.goal_id {
        let expected_version = req.expected_write_version.ok_or_else(|| DbError::Validation("expectedWriteVersion is required when importing into an existing TODO goal".into()))?;
        return update_goal_with_subgoals(db, &id, UpdateTodoGoalRequest {
            title: Some(parsed.title), description_md: Some(parsed.description_md), subgoals_md: Some(parsed.subgoals_md),
            status: parsed.status, priority: parsed.priority, folder_id: req.folder_id.map(Some),
            due_date: Some(parsed.due_date), pinned: Some(parsed.pinned), tags: Some(parsed.tags),
            md_sync_enabled: req.md_sync_path.as_ref().map(|_| true), md_sync_path: req.md_sync_path.map(Some),
            expected_version: Some(expected_version), ..Default::default()
        }, None, None, subgoals::Source::ExternalMarkdown).await;
    }
    create_goal_with_subgoals(db, CreateTodoGoalRequest {
        title: parsed.title, description_md: parsed.description_md, subgoals_md: parsed.subgoals_md,
        status: parsed.status, priority: parsed.priority, folder_id: req.folder_id,
        color: None, due_date: parsed.due_date, pinned: parsed.pinned, tags: parsed.tags,
        md_sync_enabled: req.md_sync_path.is_some(),
        md_sync_path: req.md_sync_path, sort_order: 0,
    }, subgoals::Source::ExternalMarkdown).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;

    fn draft(title: &str) -> CreateTodoGoalRequest {
        CreateTodoGoalRequest {
            title: title.into(), description_md: String::new(), subgoals_md: String::new(),
            status: None, priority: None, folder_id: None, color: None, due_date: None,
            pinned: false, tags: vec![], md_sync_enabled: false, md_sync_path: None, sort_order: 0,
        }
    }

    #[tokio::test]
    async fn legacy_subgoals_backfill_once_and_keep_ids_after_reordering() {
        let db = fresh_in_memory_db().await;
        let base = create_goal(&db, Path::new("."), draft("Legacy checklist")).await.unwrap();
        // Simulate a database upgraded from before goal writes maintained the index.
        goal::Entity::update_many().filter(goal::Column::Id.eq(&base.id))
            .col_expr(goal::Column::SubgoalsMd, Expr::value("- [ ] Alpha\n  - [x] Child\n- [ ] Beta"))
            .exec(&db.conn).await.unwrap();

        let first = get_goal(&db, &base.id).await.unwrap();
        assert_eq!(first.subgoals.iter().map(|task| task.ordinal).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert_eq!(list_goals(&db, None).await.unwrap()[0].subgoals, first.subgoals);
        assert_eq!(first.write_version, base.write_version);

        let moved = update_goal(&db, &base.id, UpdateTodoGoalRequest {
            subgoals_md: Some("- [ ] Beta\n- [ ] Alpha\n  - [ ] Child".into()),
            expected_version: Some(first.write_version), ..Default::default()
        }, None, None).await.unwrap();
        assert_eq!(moved.subgoals.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), vec![
            first.subgoals[2].id.as_str(), first.subgoals[0].id.as_str(), first.subgoals[1].id.as_str(),
        ]);
    }

    #[tokio::test]
    async fn external_markdown_reuses_unique_ids_and_audits_ambiguous_replacement() {
        use sea_orm::{DbBackend, Statement};

        let db = fresh_in_memory_db().await;
        let base = create_goal(&db, Path::new("."), CreateTodoGoalRequest {
            description_md: "Visible<!-- codeg:goal-private -->".into(),
            subgoals_md: "- [ ] Alpha <!-- codeg:alpha-private -->\n- [ ] Beta".into(),
            ..draft("External checklist")
        }).await.unwrap();
        let exported = export_markdown(&db, &base.id).await.unwrap();
        assert!(exported.contains("Visible"));
        assert!(!exported.contains("<!--"));
        assert!(!base.subgoals.iter().any(|task| exported.contains(&task.id)));

        let import = |subgoals: &str, version| ImportTodoMarkdownRequest {
            markdown: format!("# External checklist\n\n## 小目标清单\n\n{subgoals}"),
            folder_id: None, md_sync_path: None, goal_id: Some(base.id.clone()), expected_write_version: Some(version),
        };
        let moved = import_markdown(&db, Path::new("."), import("- [x] Beta\n- [ ] Alpha", base.write_version)).await.unwrap();
        assert_eq!(moved.id, base.id);
        assert_eq!(moved.subgoals[0].id, base.subgoals[1].id);
        assert_eq!(moved.subgoals[1].id, base.subgoals[0].id);

        let ambiguous = "- [ ] Alpha\n  > first half\n- [ ] Alpha\n  > second half\n- [x] Beta";
        let replaced = import_markdown(&db, Path::new("."), import(ambiguous, moved.write_version)).await.unwrap();
        assert!(replaced.subgoals.iter().all(|new| base.subgoals.iter().all(|old| old.id != new.id)));
        let repeated = import_markdown(&db, Path::new("."), import(ambiguous, replaced.write_version)).await.unwrap();
        assert_eq!(repeated.subgoals, replaced.subgoals);
        let audit = db.conn.query_all_raw(Statement::from_sql_and_values(DbBackend::Sqlite,
            "SELECT reason, detail_json FROM todo_subgoal_reconcile_audit WHERE goal_id = ?", [base.id.clone().into()],
        )).await.unwrap();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].try_get::<String>("", "reason").unwrap(), "external_identity_ambiguous");
        let detail: serde_json::Value = serde_json::from_str(&audit[0].try_get::<String>("", "detail_json").unwrap()).unwrap();
        assert!(detail["retiredIds"].as_array().unwrap().iter().any(|id| id == &base.subgoals[0].id));
    }

    #[tokio::test]
    async fn todo_external_equal_size_split_and_merge_retires_ambiguous_ids() {
        let db = fresh_in_memory_db().await;
        let base = create_goal(&db, Path::new("."), CreateTodoGoalRequest {
            subgoals_md: "### Changes\n- [ ] A\n- [ ] B\n- [ ] C\n### Stable\n- [ ] D".into(),
            ..draft("Balanced split and merge")
        }).await.unwrap();
        let imported = import_markdown(&db, Path::new("."), ImportTodoMarkdownRequest {
            markdown: "# Balanced split and merge\n\n## 小目标清单\n\n### Changes\n- [ ] A\n- [ ] A-2\n- [ ] B\n### Stable\n- [ ] D".into(),
            folder_id: None, md_sync_path: None, goal_id: Some(base.id.clone()),
            expected_write_version: Some(base.write_version),
        }).await.unwrap();
        assert!(imported.subgoals[..3].iter().all(|new| base.subgoals.iter().all(|old| new.id != old.id)));
        assert_eq!(imported.subgoals[3], base.subgoals[3]);
        let audit = db.conn.query_one_raw(sea_orm::Statement::from_sql_and_values(sea_orm::DbBackend::Sqlite,
            "SELECT detail_json FROM todo_subgoal_reconcile_audit WHERE goal_id = ? AND reason = 'external_identity_ambiguous'",
            [base.id.into()],
        )).await.unwrap().unwrap();
        let detail: serde_json::Value = serde_json::from_str(&audit.try_get::<String>("", "detail_json").unwrap()).unwrap();
        assert_eq!(detail["allocated"].as_array().unwrap().len(), 3);
        assert_eq!(detail["retiredIds"].as_array().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn todo_visual_rename_preserves_the_selected_id_at_the_expected_version() {
        let db = fresh_in_memory_db().await;
        let base = create_goal(&db, Path::new("."), CreateTodoGoalRequest {
            subgoals_md: "- [ ] A\n- [ ] B".into(), ..draft("Rename")
        }).await.unwrap();
        let req = UpdateTodoGoalRequest {
            subgoals_md: Some("- [ ] Renamed\n- [ ] B".into()),
            subgoal_identities: Some(base.subgoals.clone()),
            expected_version: Some(base.write_version),
            ..Default::default()
        };
        let renamed = update_goal(&db, &base.id, req.clone(), None, None).await.unwrap();
        assert_eq!(renamed.subgoals, base.subgoals);
        assert!(matches!(update_goal(&db, &base.id, req, None, None).await, Err(DbError::TodoVersionConflict(_))));
    }

    #[tokio::test]
    async fn list_goals_preserves_order_and_groups_related_rows() {
        use crate::db::test_helpers::{seed_conversation, seed_folder};
        use crate::models::agent::AgentType;
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let folder = seed_folder(&db, "/tmp/batch-folder").await;
        let cid = seed_conversation(&db, folder, AgentType::Codex).await;
        let mut ids = Vec::new();
        for (i, (title, pinned, position)) in [
            ("old", false, 1), ("pinned", true, 5), ("first", false, 0), ("new", false, 1),
        ].into_iter().enumerate() {
            let req = CreateTodoGoalRequest { pinned, sort_order: position, folder_id: Some(folder), ..draft(title) };
            let row = create_goal(&db, dir.path(), req).await.unwrap();
            goal::Entity::update_many().filter(goal::Column::Id.eq(&row.id))
                .col_expr(goal::Column::CreatedAt, Expr::value(chrono::DateTime::from_timestamp(i as i64, 0).unwrap()))
                .exec(&db.conn).await.unwrap();
            ids.push(row.id);
        }
        link_conversation_goal(&db.conn, LinkConversationGoalRequest {
            conversation_id: cid, goal_id: ids[1].clone(), set_active: None,
        }, None).await.unwrap();
        let mut attachments = Vec::new();
        for (i, name) in ["z.txt", "a.txt"].into_iter().enumerate() {
            let path = dir.path().join(name);
            std::fs::write(&path, name).unwrap();
            let req = AddTodoAttachmentPathsRequest { paths: vec![path.to_string_lossy().into_owned()], storage_mode: "ref".into() };
            let row = add_attachment_paths(&db, dir.path(), &ids[1], req).await.unwrap().pop().unwrap();
            attachment::Entity::update_many().filter(attachment::Column::Id.eq(&row.id))
                .col_expr(attachment::Column::CreatedAt, Expr::value(chrono::DateTime::from_timestamp(2 - i as i64, 0).unwrap()))
                .exec(&db.conn).await.unwrap();
            attachments.push(row.id);
        }
        std::fs::remove_file(dir.path().join("a.txt")).unwrap();
        let rows = list_goals(&db, None).await.unwrap();
        assert_eq!(rows.iter().map(|g| g.title.as_str()).collect::<Vec<_>>(), ["pinned", "first", "new", "old"]);
        assert_eq!(rows[0].folder_name.as_deref(), Some("batch-folder"));
        assert_eq!(rows[0].linked_conversation_ids, [cid]);
        assert_eq!(rows[0].attachments.iter().map(|a| (&a.id, a.exists)).collect::<Vec<_>>(),
            [(&attachments[1], false), (&attachments[0], true)]);
        assert!(rows[1..].iter().all(|g| g.linked_conversation_ids.is_empty() && g.attachments.is_empty()));
    }

    #[tokio::test]
    async fn invalid_sync_paths_leave_no_goal() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        for path in ["relative.md", "../outside.md"] {
            let mut request = draft("Invalid sync path");
            request.md_sync_enabled = true;
            request.md_sync_path = Some(path.into());
            assert!(matches!(create_goal(&db, dir.path(), request).await, Err(DbError::Validation(_))));
            assert!(list_goals(&db, None).await.unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn deleting_goal_removes_attachment_rows() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let goal = create_goal(&db, dir.path(), draft("With attachment")).await.unwrap();
        let upload = upload_attachment_files(&db, dir.path(), &goal.id, UploadTodoAttachmentsRequest {
            root_folder_name: None,
            files: vec![TodoUploadFile { relative_path: "a.txt".into(), content_base64: "YQ==".into() }],
        }).await.unwrap();
        delete_goal(&db, dir.path(), &goal.id, None, None).await.unwrap();
        assert!(attachment::Entity::find_by_id(upload.id).one(&db.conn).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn crlf_frontmatter_import_roundtrips() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let markdown = "---\r\ntitle: Windows goal\r\npriority: p1\r\n---\r\n\r\n## 目标描述\r\n\r\nWindows body\r\n";
        let imported = import_markdown(&db, dir.path(), ImportTodoMarkdownRequest {
            markdown: markdown.into(), folder_id: None, md_sync_path: None, goal_id: None, expected_write_version: None,
        }).await.unwrap();
        assert_eq!(imported.title, "Windows goal");
        assert_eq!(imported.priority, "p1");
        assert_eq!(imported.description_md, "Windows body");
        let exported = export_markdown(&db, &imported.id).await.unwrap();
        let reimported = import_markdown(&db, dir.path(), ImportTodoMarkdownRequest {
            markdown: exported, folder_id: None, md_sync_path: None, goal_id: None, expected_write_version: None,
        }).await.unwrap();
        assert_eq!(reimported.title, imported.title);
        assert_eq!(reimported.description_md, imported.description_md);
    }

    #[tokio::test]
    async fn todo_migration_and_independent_goal_crud() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let created = create_goal(&db, dir.path(), draft("Independent")).await.unwrap();
        assert!(created.folder_id.is_none());
        assert_eq!(created.status, "active");
        assert_eq!(list_goals(&db, None).await.unwrap().len(), 1);
        assert!(list_goals(&db, Some(TodoGoalListQuery { conversation_id: Some(999) })).await.unwrap().is_empty());
        let updated = update_goal(&db, &created.id, UpdateTodoGoalRequest {
            title: Some("Changed".into()), pinned: Some(true), ..Default::default()
        }, None, None).await.unwrap();
        assert_eq!(updated.title, "Changed");
        assert!(updated.pinned);
        assert_eq!(updated.rev, created.rev + 1);
        assert_eq!(updated.write_version, created.write_version + 1);
        assert!(updated.locked_fields.contains(&"title".to_owned()));
        let explicitly_unlocked = update_goal(&db, &created.id, UpdateTodoGoalRequest {
            description_md: Some("Manual description".into()), locked_fields: Some(vec![]), ..Default::default()
        }, None, None).await.unwrap();
        assert_eq!(explicitly_unlocked.rev, updated.rev + 1);
        assert!(explicitly_unlocked.locked_fields.is_empty());
        let description_locked = update_goal(&db, &created.id, UpdateTodoGoalRequest {
            description_md: Some("Revised description".into()), ..Default::default()
        }, None, None).await.unwrap();
        assert_eq!(description_locked.rev, explicitly_unlocked.rev + 1);
        assert!(description_locked.locked_fields.contains(&"description_md".to_owned()));
        delete_goal(&db, dir.path(), &created.id, None, None).await.unwrap();
        assert!(list_goals(&db, None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn todo_sqlite_busy_snapshot_is_a_version_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::test_helpers::fresh_wal_pool(dir.path()).await;
        let initial = create_goal(&db, dir.path(), draft("Before")).await.unwrap();
        let stale = db.conn.begin().await.unwrap();
        let old = goal::Entity::find_by_id(&initial.id).one(&stale).await.unwrap().unwrap();
        let winner = update_goal(&db, &initial.id, UpdateTodoGoalRequest {
            title: Some("Winner".into()), expected_version: Some(old.write_version), ..Default::default()
        }, None, None).await.unwrap();
        // Observe the actual extended SQLite error from the stale WAL reader.
        let raw = goal::Entity::update_many().filter(goal::Column::Id.eq(&initial.id))
            .col_expr(goal::Column::Title, Expr::value("Stale"))
            .exec(&stale).await.unwrap_err();
        assert_eq!(sqlite_extended_code(&raw), Some(517));
        let row = goal::ActiveModel { title: Set("Stale".into()), ..Default::default() };
        let error = save_goal(&stale, &initial.id, old.write_version, row).await.unwrap_err();
        assert!(matches!(error, DbError::TodoVersionConflict(_)));
        stale.rollback().await.unwrap();
        let current = get_goal(&db, &initial.id).await.unwrap();
        assert_eq!(current.title, "Winner");
        assert_eq!(current.write_version, winner.write_version);
    }

    #[tokio::test]
    async fn todo_attachment_and_manual_markdown_writes_advance_version_atomically() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let initial = create_goal(&db, dir.path(), draft("Versioned")).await.unwrap();
        let source = dir.path().join("reference.txt");
        std::fs::write(&source, "reference").unwrap();
        let id = &initial.id;
        let version = || async { get_goal(&db, id).await.unwrap().write_version };
        let before = version().await;
        let attached = add_attachment_paths(&db, dir.path(), id, AddTodoAttachmentPathsRequest {
            paths: vec![source.to_string_lossy().into_owned()], storage_mode: "ref".into(),
        }).await.unwrap();
        assert_eq!(version().await, before + 1);
        let uploaded = upload_attachment_files(&db, dir.path(), id, UploadTodoAttachmentsRequest {
            root_folder_name: None,
            files: vec![TodoUploadFile { relative_path: "a.txt".into(), content_base64: "YQ==".into() }],
        }).await.unwrap();
        assert_eq!(version().await, before + 2);
        let attachment_change = |expected_version| UpdateTodoAttachmentRequest {
            expected_version: Some(expected_version), storage_mode: None, display_name: Some("Renamed".into()), include_in_dispatch: None,
        };
        assert!(matches!(update_attachment(&db, dir.path(), &attached[0].id, attachment_change(before)).await, Err(DbError::TodoVersionConflict(_))));
        assert_eq!(get_goal(&db, id).await.unwrap().attachments[0].display_name, "reference.txt");
        update_attachment(&db, dir.path(), &attached[0].id, attachment_change(before + 2)).await.unwrap();
        assert_eq!(version().await, before + 3);
        delete_attachment(&db, dir.path(), &uploaded.id, Some(before + 3)).await.unwrap();
        assert_eq!(version().await, before + 4);
        let path = dir.path().join("goal.md");
        let synced = sync_markdown_now(&db, id, SyncTodoMarkdownRequest {
            md_sync_path: Some(path.to_string_lossy().into_owned()), expected_version: Some(before + 4),
        }, None).await.unwrap();
        assert!(synced.md_sync_enabled && synced.md_last_synced_at.is_some());
        assert_eq!(synced.write_version, before + 5);
        assert_eq!(synced.rev, initial.rev + 4);
    }

    #[tokio::test]
    async fn todo_attachments_modes_tree_preview_and_traversal() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let goal = create_goal(&db, dir.path(), draft("Files")).await.unwrap();
        let source = dir.path().join("source");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(source.join("nested")).unwrap();
        std::fs::write(source.join("nested").join("hello.txt"), "hello TODO").unwrap();
        let refs = add_attachment_paths(&db, dir.path(), &goal.id, AddTodoAttachmentPathsRequest {
            paths: vec![source.to_string_lossy().into_owned()], storage_mode: "ref".into(),
        }).await.unwrap();
        assert!(refs[0].exists);
        let tree = read_attachment_tree(&db, &refs[0].id).await.unwrap();
        assert_eq!(tree.children[0].children[0].name, "hello.txt");
        let preview = read_attachment_preview(&db, ReadTodoAttachmentPreviewRequest {
            attachment_id: refs[0].id.clone(), relative_path: Some("nested/hello.txt".into()),
        }).await.unwrap();
        assert_eq!(preview.content.as_deref(), Some("hello TODO"));
        assert!(read_attachment_preview(&db, ReadTodoAttachmentPreviewRequest {
            attachment_id: refs[0].id.clone(), relative_path: Some("../escape".into()),
        }).await.is_err());
        let copy = update_attachment(&db, dir.path(), &refs[0].id, UpdateTodoAttachmentRequest {
            expected_version: None, storage_mode: Some("copy".into()), display_name: None, include_in_dispatch: None,
        }).await.unwrap();
        assert!(copy.stored_path.as_ref().is_some_and(|p| Path::new(p).exists()));
        let back = update_attachment(&db, dir.path(), &copy.id, UpdateTodoAttachmentRequest {
            expected_version: None, storage_mode: Some("ref".into()), display_name: None, include_in_dispatch: None,
        }).await.unwrap();
        assert!(back.stored_path.is_none());
        let direct_copy = add_attachment_paths(&db, dir.path(), &goal.id, AddTodoAttachmentPathsRequest {
            paths: vec![source.join("nested").join("hello.txt").to_string_lossy().into_owned()], storage_mode: "copy".into(),
        }).await.unwrap();
        assert!(direct_copy[0].exists);
        delete_attachment(&db, dir.path(), &direct_copy[0].id, None).await.unwrap();
        assert!(source.join("nested").join("hello.txt").exists());
    }

    #[tokio::test]
    async fn todo_markdown_roundtrip_and_atomic_sync() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes").join("goal.md");
        let mut request = draft("Nested goal");
        request.description_md = "Plan paragraph".into();
        request.subgoals_md = "- [ ] first\n  > detail\n  - [x] second\n    - [ ] third".into();
        request.tags = vec!["test".into()];
        request.pinned = true;
        request.due_date = Some("2026-12-31".into());
        request.md_sync_enabled = true;
        request.md_sync_path = Some(path.to_string_lossy().into_owned());
        let goal = create_goal(&db, dir.path(), request).await.unwrap();
        assert!(goal.md_last_synced_at.is_some());
        let markdown = std::fs::read_to_string(&path).unwrap();
        assert!(markdown.contains("  > detail\n  - [x] second\n    - [ ] third"));
        let imported = import_markdown(&db, dir.path(), ImportTodoMarkdownRequest {
            markdown, folder_id: None, md_sync_path: None, goal_id: None, expected_write_version: None,
        }).await.unwrap();
        assert_eq!(imported.subgoals_md, goal.subgoals_md);
        assert_eq!(imported.description_md, goal.description_md);
        assert_eq!(imported.tags, goal.tags);
        assert!(imported.pinned);
        assert_eq!(imported.due_date, goal.due_date);
        assert!(std::fs::read_dir(path.parent().unwrap()).unwrap().all(|e| e.unwrap().path().extension().is_some_and(|x| x == "md")));
    }

    #[tokio::test]
    async fn todo_browser_upload_rejects_escaping_paths_and_cannot_become_reference() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let goal = create_goal(&db, dir.path(), draft("Upload")).await.unwrap();
        let unsafe_upload = UploadTodoAttachmentsRequest {
            root_folder_name: Some("docs".into()),
            files: vec![TodoUploadFile { relative_path: "../escape.txt".into(), content_base64: "aGVsbG8=".into() }],
        };
        assert!(upload_attachment_files(&db, dir.path(), &goal.id, unsafe_upload).await.is_err());
        assert!(!dir.path().join("escape.txt").exists());
        let upload = upload_attachment_files(&db, dir.path(), &goal.id, UploadTodoAttachmentsRequest {
            root_folder_name: Some("docs".into()),
            files: vec![TodoUploadFile { relative_path: "chapter/a.txt".into(), content_base64: "aGVsbG8=".into() }],
        }).await.unwrap();
        assert_eq!(upload.kind, "folder");
        let tree = read_attachment_tree(&db, &upload.id).await.unwrap();
        assert_eq!(tree.children[0].children[0].name, "a.txt");
        let rooted = upload_attachment_files(&db, dir.path(), &goal.id, UploadTodoAttachmentsRequest {
            root_folder_name: Some("docs".into()),
            files: vec![TodoUploadFile { relative_path: "docs/sub/a.txt".into(), content_base64: "YQ==".into() }],
        }).await.unwrap();
        let rooted_tree = read_attachment_tree(&db, &rooted.id).await.unwrap();
        assert_eq!(rooted_tree.children[0].name, "sub");
        assert_eq!(rooted_tree.children[0].children[0].name, "a.txt");
        assert!(update_attachment(&db, dir.path(), &upload.id, UpdateTodoAttachmentRequest {
            expected_version: None, storage_mode: Some("ref".into()), display_name: None, include_in_dispatch: None,
        }).await.is_err());
    }
}
