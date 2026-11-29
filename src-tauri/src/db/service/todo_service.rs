use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use base64::Engine;
use chrono::Utc;
use sea_orm::{sea_query::Expr, ActiveModelTrait, ActiveValue::Set, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, TransactionTrait};

use crate::db::entities::{folder, todo_attachment as attachment, todo_goal as goal, todo_goal_conversation as link};
use crate::db::error::DbError;
use crate::db::AppDatabase;
use crate::models::todo::*;
use crate::todo_fs;
pub mod sync;
pub use sync::*;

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

async fn goal_details(db: &AppDatabase, rows: Vec<goal::Model>) -> Result<Vec<TodoGoalDetail>, DbError> {
    if rows.is_empty() { return Ok(Vec::new()); }
    let goal_ids: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
    let mut linked = sync::conversation_ids_by_goal(&db.conn, &goal_ids).await?;
    let folder_ids: HashSet<_> = rows.iter().filter_map(|r| r.folder_id).collect();
    let folders = if folder_ids.is_empty() { HashMap::new() } else {
        folder::Entity::find().filter(folder::Column::Id.is_in(folder_ids))
            .all(&db.conn).await?.into_iter().map(|f| (f.id, f.name)).collect()
    };
    let mut by_goal: HashMap<String, Vec<_>> = HashMap::new();
    let mut exists_cache = HashMap::new();
    for row in attachment::Entity::find().filter(attachment::Column::GoalId.is_in(goal_ids))
        .order_by_asc(attachment::Column::CreatedAt).all(&db.conn).await? {
        let active = attachment_path(&row);
        let exists = *exists_cache.entry(active.to_owned()).or_insert_with(|| !active.is_empty() && Path::new(active).exists());
        by_goal.entry(row.goal_id.clone()).or_default().push(attachment_with_exists(row, exists));
    }
    Ok(rows.into_iter().map(|row| {
        let attachments = by_goal.remove(&row.id).unwrap_or_default();
        let linked_conversation_ids = linked.remove(&row.id).unwrap_or_default();
        let folder_name = row.folder_id.and_then(|id| folders.get(&id).cloned());
        TodoGoalDetail {
            id: row.id, title: row.title, description_md: row.description_md, subgoals_md: row.subgoals_md,
            status: row.status, origin: row.origin, locked_fields: sync::parse_locked_fields(&row.locked_fields_json), rev: row.rev, linked_conversation_ids,
            priority: row.priority, folder_id: row.folder_id, folder_name,
            color: row.color, due_date: row.due_date, pinned: row.pinned,
            tags: serde_json::from_str(&row.tags_json).unwrap_or_default(), md_sync_enabled: row.md_sync_enabled,
            md_sync_path: row.md_sync_path, md_last_synced_at: row.md_last_synced_at,
            sort_order: row.sort_order, created_at: row.created_at, updated_at: row.updated_at, attachments,
        }
    }).collect())
}

fn attachment_path(row: &attachment::Model) -> &str {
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
pub async fn list_goals(db: &AppDatabase, query: Option<TodoGoalListQuery>) -> Result<Vec<TodoGoalDetail>, DbError> {
    let mut goals = goal::Entity::find();
    if let Some(cid) = query.and_then(|q| q.conversation_id) {
        let linked_ids = link::Entity::find()
            .filter(link::Column::ConversationId.eq(cid))
            .all(&db.conn).await?.into_iter().map(|link| link.goal_id).collect::<Vec<_>>();
        if linked_ids.is_empty() { return Ok(Vec::new()); }
        goals = goals.filter(goal::Column::Id.is_in(linked_ids));
    }
    let rows = goals.order_by_desc(goal::Column::Pinned)
        .order_by_asc(goal::Column::SortOrder).order_by_desc(goal::Column::CreatedAt).all(&db.conn).await?;
    goal_details(db, rows).await
}

pub async fn get_goal(db: &AppDatabase, id: &str) -> Result<TodoGoalDetail, DbError> {
    let rows = goal::Entity::find_by_id(id.to_owned()).all(&db.conn).await?;
    goal_details(db, rows).await?.pop().ok_or_else(|| DbError::NotFound(format!("TODO goal {id}")))
}

async fn sync_if_enabled(db: &AppDatabase, data_dir: &Path, id: &str) -> Result<TodoGoalDetail, DbError> {
    let value = get_goal(db, id).await?;
    if value.md_sync_enabled && value.md_sync_path.as_ref().is_some_and(|p| !p.trim().is_empty()) {
        return sync_markdown_now(db, data_dir, id, SyncTodoMarkdownRequest { md_sync_path: None }).await;
    }
    Ok(value)
}

pub async fn create_goal(db: &AppDatabase, data_dir: &Path, req: CreateTodoGoalRequest) -> Result<TodoGoalDetail, DbError> {
    if let Some(path) = req.md_sync_path.as_deref() { todo_fs::validate_markdown_sync_path(Path::new(path))?; }
    let status = req.status.unwrap_or_else(|| "active".into());
    let priority = req.priority.unwrap_or_else(|| "medium".into());
    validate_goal(&req.title, &status, &priority, req.due_date.as_deref())?;
    if let Some(id) = req.folder_id { if folder::Entity::find_by_id(id).one(&db.conn).await?.is_none() { return Err(DbError::NotFound(format!("folder {id}"))); } }
    let now = Utc::now();
    let id = uuid::Uuid::new_v4().to_string();
    goal::ActiveModel {
        id: Set(id.clone()), title: Set(req.title), description_md: Set(req.description_md),
        subgoals_md: Set(req.subgoals_md), status: Set(status), origin: Set("user".into()), locked_fields_json: Set("[]".into()), rev: Set(1), priority: Set(priority),
        folder_id: Set(req.folder_id), color: Set(req.color.unwrap_or_else(|| "#3b82f6".into())),
        due_date: Set(req.due_date), pinned: Set(req.pinned),
        tags_json: Set(serde_json::to_string(&req.tags).map_err(|e| DbError::Validation(e.to_string()))?),
        md_sync_enabled: Set(req.md_sync_enabled), md_sync_path: Set(req.md_sync_path), md_last_synced_at: Set(None),
        sort_order: Set(req.sort_order), created_at: Set(now), updated_at: Set(now),
    }.insert(&db.conn).await?;
    match sync_if_enabled(db, data_dir, &id).await {
        Ok(value) => Ok(value),
        Err(error) => {
            goal::Entity::delete_by_id(id).exec(&db.conn).await?;
            Err(error)
        }
    }
}

pub async fn update_goal(db: &AppDatabase, data_dir: &Path, id: &str, req: UpdateTodoGoalRequest) -> Result<TodoGoalDetail, DbError> {
    if let Some(Some(path)) = req.md_sync_path.as_ref() { todo_fs::validate_markdown_sync_path(Path::new(path))?; }
    let txn = db.conn.begin().await?;
    let old = goal::Entity::find_by_id(id.to_owned()).one(&txn).await?
        .ok_or_else(|| DbError::NotFound(format!("TODO goal {id}")))?;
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
    row.update(&txn).await?;
    txn.commit().await?;
    match sync_if_enabled(db, data_dir, id).await {
        Ok(value) => Ok(value),
        Err(error) => {
            tracing::warn!(goal_id = id, error = %error, "TODO Markdown auto-sync failed after update");
            get_goal(db, id).await
        }
    }
}

fn remove_managed(data_dir: &Path, goal_id: &str, attachment_id: &str) -> Result<(), DbError> {
    let path = todo_fs::managed_dir(data_dir, goal_id, attachment_id);
    if path.exists() { std::fs::remove_dir_all(path)?; }
    Ok(())
}

pub async fn delete_goal(db: &AppDatabase, data_dir: &Path, id: &str) -> Result<(), DbError> {
    get_goal(db, id).await?;
    // Do not touch any original reference paths.
    attachment::Entity::delete_many().filter(attachment::Column::GoalId.eq(id)).exec(&db.conn).await?;
    goal::Entity::delete_by_id(id.to_owned()).exec(&db.conn).await?;
    let path = data_dir.join("todo-attachments").join(id);
    if path.exists() {
        if let Err(error) = std::fs::remove_dir_all(&path) {
            tracing::warn!(goal_id = id, error = %error, "TODO managed attachment cleanup failed");
        }
    }
    Ok(())
}

async fn require_attachment(db: &AppDatabase, id: &str) -> Result<attachment::Model, DbError> {
    attachment::Entity::find_by_id(id.to_owned()).one(&db.conn).await?
        .ok_or_else(|| DbError::NotFound(format!("TODO attachment {id}")))
}
pub async fn get_attachment_goal_id(db: &AppDatabase, id: &str) -> Result<String, DbError> {
    Ok(require_attachment(db, id).await?.goal_id)
}

async fn bump_goal_for_attachment(db: &AppDatabase, goal_id: &str) -> Result<(), DbError> {
    let result = goal::Entity::update_many()
        .filter(goal::Column::Id.eq(goal_id))
        .col_expr(goal::Column::Rev, Expr::col(goal::Column::Rev).add(1))
        .col_expr(goal::Column::UpdatedAt, Expr::value(Utc::now()))
        .exec(&db.conn).await?;
    if result.rows_affected == 0 { return Err(DbError::NotFound(format!("TODO goal {goal_id}"))); }
    Ok(())
}

pub async fn add_attachment_paths(db: &AppDatabase, data_dir: &Path, goal_id: &str, req: AddTodoAttachmentPathsRequest) -> Result<Vec<TodoAttachmentInfo>, DbError> {
    get_goal(db, goal_id).await?;
    if !["ref", "copy"].contains(&req.storage_mode.as_str()) { return Err(DbError::Validation("Invalid storageMode".into())); }
    let mut output = Vec::new();
    for raw in req.paths {
        let path = PathBuf::from(&raw);
        let canonical = path.canonicalize()?;
        let meta = std::fs::metadata(&canonical)?;
        if !meta.is_file() && !meta.is_dir() { return Err(DbError::Validation("Attachment must be a file or folder".into())); }
        let id = uuid::Uuid::new_v4().to_string();
        let stored = if req.storage_mode == "copy" {
            let dir = todo_fs::managed_dir(data_dir, goal_id, &id);
            let dest = dir.join(canonical.file_name().unwrap_or_default());
            todo_fs::copy_bounded(&canonical, &dest)?;
            Some(dest.to_string_lossy().into_owned())
        } else { None };
        let now = Utc::now();
        let row = attachment::ActiveModel {
            id: Set(id), goal_id: Set(goal_id.into()),
            kind: Set(if meta.is_dir() { "folder" } else { "file" }.into()),
            storage_mode: Set(req.storage_mode.clone()),
            display_name: Set(canonical.file_name().unwrap_or_default().to_string_lossy().into_owned()),
            original_path: Set(canonical.to_string_lossy().into_owned()), stored_path: Set(stored),
            size_bytes: Set(if meta.is_file() { Some(meta.len() as i64) } else { None }),
            include_in_dispatch: Set(true), created_at: Set(now), updated_at: Set(now),
        }.insert(&db.conn).await?;
        bump_goal_for_attachment(db, goal_id).await?;
        output.push(attachment_info(row));
    }
    Ok(output)
}

pub async fn upload_attachment_files(db: &AppDatabase, data_dir: &Path, goal_id: &str, req: UploadTodoAttachmentsRequest) -> Result<TodoAttachmentInfo, DbError> {
    get_goal(db, goal_id).await?;
    if req.files.is_empty() || req.files.len() > 200 { return Err(DbError::Validation("Upload requires 1 to 200 files".into())); }
    let folder = req.root_folder_name.is_some() || req.files.len() > 1 || req.files.iter().any(|f| f.relative_path.contains('/'));
    let root_name = req.root_folder_name.as_deref().unwrap_or("upload");
    if folder { todo_fs::safe_relative(root_name)?; if root_name.contains('/') { return Err(DbError::Validation("rootFolderName must be one name".into())); } }
    let id = uuid::Uuid::new_v4().to_string();
    let dir = todo_fs::managed_dir(data_dir, goal_id, &id);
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
    if let Err(e) = result { let _ = std::fs::remove_dir_all(dir); return Err(e); }
    let stored = if folder { root } else { root.join(todo_fs::safe_relative(&req.files[0].relative_path)?) };
    let now = Utc::now();
    let row = attachment::ActiveModel {
        id: Set(id), goal_id: Set(goal_id.into()), kind: Set(if folder { "folder" } else { "file" }.into()),
        storage_mode: Set("copy".into()), display_name: Set(if folder { root_name.to_owned() } else { req.files[0].relative_path.clone() }),
        original_path: Set(String::new()), stored_path: Set(Some(stored.to_string_lossy().into_owned())),
        size_bytes: Set(Some(total as i64)), include_in_dispatch: Set(true), created_at: Set(now), updated_at: Set(now),
    }.insert(&db.conn).await?;
    bump_goal_for_attachment(db, goal_id).await?;
    Ok(attachment_info(row))
}

pub async fn update_attachment(db: &AppDatabase, data_dir: &Path, id: &str, req: UpdateTodoAttachmentRequest) -> Result<TodoAttachmentInfo, DbError> {
    let old = require_attachment(db, id).await?;
    let mut row: attachment::ActiveModel = old.clone().into();
    if let Some(mode) = req.storage_mode {
        if !["ref", "copy"].contains(&mode.as_str()) { return Err(DbError::Validation("Invalid storageMode".into())); }
        if mode != old.storage_mode {
            if mode == "copy" {
                let source = Path::new(&old.original_path).canonicalize().map_err(|_| DbError::Validation("Original local path is unavailable / 原始本地路径不可用".into()))?;
                let dest = todo_fs::managed_dir(data_dir, &old.goal_id, id).join(source.file_name().unwrap_or_default());
                todo_fs::copy_bounded(&source, &dest)?;
                row.stored_path = Set(Some(dest.to_string_lossy().into_owned()));
            } else {
                if old.original_path.is_empty() || !Path::new(&old.original_path).exists() {
                    return Err(DbError::Validation("Original local path is unavailable; web uploads cannot become references / 原始本地路径不可用，网页上传无法切换为引用".into()));
                }
                remove_managed(data_dir, &old.goal_id, id)?;
                row.stored_path = Set(None);
            }
            row.storage_mode = Set(mode);
        }
    }
    if let Some(name) = req.display_name { if name.trim().is_empty() { return Err(DbError::Validation("displayName cannot be empty".into())); } row.display_name = Set(name); }
    if let Some(value) = req.include_in_dispatch { row.include_in_dispatch = Set(value); }
    row.updated_at = Set(Utc::now());
    let updated = row.update(&db.conn).await?;
    bump_goal_for_attachment(db, &old.goal_id).await?;
    Ok(attachment_info(updated))
}

pub async fn delete_attachment(db: &AppDatabase, data_dir: &Path, id: &str) -> Result<(), DbError> {
    let old = require_attachment(db, id).await?;
    attachment::Entity::delete_by_id(id.to_owned()).exec(&db.conn).await?;
    bump_goal_for_attachment(db, &old.goal_id).await?;
    remove_managed(data_dir, &old.goal_id, id)
}

pub async fn read_attachment_tree(db: &AppDatabase, id: &str) -> Result<TodoAttachmentTreeNode, DbError> {
    let value = attachment_info(require_attachment(db, id).await?);
    todo_fs::read_tree(todo_fs::active_path(&value))
}

pub async fn read_attachment_preview(db: &AppDatabase, req: ReadTodoAttachmentPreviewRequest) -> Result<TodoAttachmentPreview, DbError> {
    let value = attachment_info(require_attachment(db, &req.attachment_id).await?);
    todo_fs::read_preview(todo_fs::active_path(&value), req.relative_path.as_deref())
}

pub async fn export_markdown(db: &AppDatabase, id: &str) -> Result<String, DbError> {
    Ok(todo_fs::build_goal_markdown(&get_goal(db, id).await?))
}

pub async fn import_markdown(db: &AppDatabase, data_dir: &Path, req: ImportTodoMarkdownRequest) -> Result<TodoGoalDetail, DbError> {
    if let Some(path) = req.md_sync_path.as_deref() { todo_fs::validate_markdown_sync_path(Path::new(path))?; }
    let parsed = todo_fs::parse_goal_markdown(&req.markdown)?;
    create_goal(db, data_dir, CreateTodoGoalRequest {
        title: parsed.title, description_md: parsed.description_md, subgoals_md: parsed.subgoals_md,
        status: parsed.status, priority: parsed.priority, folder_id: req.folder_id,
        color: None, due_date: parsed.due_date, pinned: parsed.pinned, tags: parsed.tags,
        md_sync_enabled: req.md_sync_path.is_some(),
        md_sync_path: req.md_sync_path, sort_order: 0,
    }).await
}

pub async fn sync_markdown_now(db: &AppDatabase, _data_dir: &Path, id: &str, req: SyncTodoMarkdownRequest) -> Result<TodoGoalDetail, DbError> {
    if let Some(path) = req.md_sync_path.as_deref() { todo_fs::validate_markdown_sync_path(Path::new(path))?; }
    let value = get_goal(db, id).await?;
    let path = req.md_sync_path.or(value.md_sync_path.clone()).filter(|p| !p.trim().is_empty())
        .ok_or_else(|| DbError::Validation("mdSyncPath is required".into()))?;
    todo_fs::validate_markdown_sync_path(Path::new(&path))?;
    todo_fs::atomic_write_markdown(Path::new(&path), &todo_fs::build_goal_markdown(&value))?;
    let old = goal::Entity::find_by_id(id.to_owned()).one(&db.conn).await?.ok_or_else(|| DbError::NotFound(format!("TODO goal {id}")))?;
    let mut row: goal::ActiveModel = old.into();
    row.md_sync_enabled = Set(true); row.md_sync_path = Set(Some(path)); row.md_last_synced_at = Set(Some(Utc::now()));
    row.update(&db.conn).await?;
    get_goal(db, id).await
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
        delete_goal(&db, dir.path(), &goal.id).await.unwrap();
        assert!(attachment::Entity::find_by_id(upload.id).one(&db.conn).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn crlf_frontmatter_import_roundtrips() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let markdown = "---\r\ntitle: Windows goal\r\npriority: p1\r\n---\r\n\r\n## 目标描述\r\n\r\nWindows body\r\n";
        let imported = import_markdown(&db, dir.path(), ImportTodoMarkdownRequest {
            markdown: markdown.into(), folder_id: None, md_sync_path: None,
        }).await.unwrap();
        assert_eq!(imported.title, "Windows goal");
        assert_eq!(imported.priority, "p1");
        assert_eq!(imported.description_md, "Windows body");
        let exported = export_markdown(&db, &imported.id).await.unwrap();
        let reimported = import_markdown(&db, dir.path(), ImportTodoMarkdownRequest {
            markdown: exported, folder_id: None, md_sync_path: None,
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
        let updated = update_goal(&db, dir.path(), &created.id, UpdateTodoGoalRequest {
            title: Some("Changed".into()), pinned: Some(true), ..Default::default()
        }).await.unwrap();
        assert_eq!(updated.title, "Changed");
        assert!(updated.pinned);
        assert_eq!(updated.rev, created.rev + 1);
        assert!(updated.locked_fields.contains(&"title".to_owned()));
        let explicitly_unlocked = update_goal(&db, dir.path(), &created.id, UpdateTodoGoalRequest {
            description_md: Some("Manual description".into()), locked_fields: Some(vec![]), ..Default::default()
        }).await.unwrap();
        assert_eq!(explicitly_unlocked.rev, updated.rev + 1);
        assert!(explicitly_unlocked.locked_fields.is_empty());
        let description_locked = update_goal(&db, dir.path(), &created.id, UpdateTodoGoalRequest {
            description_md: Some("Revised description".into()), ..Default::default()
        }).await.unwrap();
        assert_eq!(description_locked.rev, explicitly_unlocked.rev + 1);
        assert!(description_locked.locked_fields.contains(&"description_md".to_owned()));
        delete_goal(&db, dir.path(), &created.id).await.unwrap();
        assert!(list_goals(&db, None).await.unwrap().is_empty());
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
            storage_mode: Some("copy".into()), display_name: None, include_in_dispatch: None,
        }).await.unwrap();
        assert!(copy.stored_path.as_ref().is_some_and(|p| Path::new(p).exists()));
        let back = update_attachment(&db, dir.path(), &copy.id, UpdateTodoAttachmentRequest {
            storage_mode: Some("ref".into()), display_name: None, include_in_dispatch: None,
        }).await.unwrap();
        assert!(back.stored_path.is_none());
        let direct_copy = add_attachment_paths(&db, dir.path(), &goal.id, AddTodoAttachmentPathsRequest {
            paths: vec![source.join("nested").join("hello.txt").to_string_lossy().into_owned()], storage_mode: "copy".into(),
        }).await.unwrap();
        assert!(direct_copy[0].exists);
        delete_attachment(&db, dir.path(), &direct_copy[0].id).await.unwrap();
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
            markdown, folder_id: None, md_sync_path: None,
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
            storage_mode: Some("ref".into()), display_name: None, include_in_dispatch: None,
        }).await.is_err());
    }
}
