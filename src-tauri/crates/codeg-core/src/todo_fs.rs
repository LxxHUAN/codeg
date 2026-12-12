//! Bounded filesystem and Markdown operations for the independent TODO panel.
use std::path::{Component, Path, PathBuf};

use base64::Engine;
use crate::db::error::DbError;
use crate::models::todo::{TodoAttachmentInfo, TodoAttachmentPreview, TodoAttachmentTreeNode, TodoGoalDetail};
use crate::todo_sync::strip_internal_todo_comments;

const COPY_FILES: usize = 200;
const COPY_BYTES: u64 = 100 * 1024 * 1024;

pub fn managed_dir(data_dir: &Path, goal_id: &str, attachment_id: &str) -> PathBuf {
    data_dir.join("todo-attachments").join(goal_id).join(attachment_id)
}

pub fn safe_relative(raw: &str) -> Result<PathBuf, DbError> {
    let path = Path::new(raw);
    if raw.is_empty() || path.is_absolute() || raw.contains('\\') || raw.contains(':')
        || path.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(DbError::Validation("Invalid relative path / 相对路径不合法".into()));
    }
    Ok(path.to_path_buf())
}

pub fn copy_bounded(source: &Path, destination: &Path) -> Result<u64, DbError> {
    let mut files = 0;
    let mut bytes = 0;
    fn walk(src: &Path, dst: &Path, files: &mut usize, bytes: &mut u64) -> Result<(), DbError> {
        let meta = std::fs::symlink_metadata(src)?;
        if meta.file_type().is_symlink() {
            return Err(DbError::Validation("Symbolic links cannot be copied / 不复制符号链接".into()));
        }
        if meta.is_file() {
            *files += 1;
            *bytes = bytes.saturating_add(meta.len());
            if *files > COPY_FILES || *bytes > COPY_BYTES {
                return Err(DbError::Validation("Attachment copy exceeds 200 files or 100 MB / 附件副本超出限制".into()));
            }
            if let Some(parent) = dst.parent() { std::fs::create_dir_all(parent)?; }
            std::fs::copy(src, dst)?;
        } else if meta.is_dir() {
            std::fs::create_dir_all(dst)?;
            for entry in std::fs::read_dir(src)? {
                let entry = entry?;
                let name = entry.file_name();
                if matches!(name.to_str(), Some(".git" | "node_modules" | "target")) { continue; }
                walk(&entry.path(), &dst.join(name), files, bytes)?;
            }
        } else {
            return Err(DbError::Validation("Unsupported attachment path / 不支持的附件路径".into()));
        }
        Ok(())
    }
    if let Err(e) = walk(source, destination, &mut files, &mut bytes) {
        let _ = if destination.is_dir() { std::fs::remove_dir_all(destination) } else { std::fs::remove_file(destination) };
        return Err(e);
    }
    Ok(bytes)
}

pub fn active_path(attachment: &TodoAttachmentInfo) -> &Path {
    Path::new(if attachment.storage_mode == "copy" {
        attachment.stored_path.as_deref().unwrap_or("")
    } else { &attachment.original_path })
}

pub fn read_tree(root: &Path) -> Result<TodoAttachmentTreeNode, DbError> {
    let root = root.canonicalize()?;
    let mut count = 0;
    fn walk(path: &Path, root: &Path, depth: usize, count: &mut usize) -> TodoAttachmentTreeNode {
        let meta = std::fs::metadata(path).ok();
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        let mut node = TodoAttachmentTreeNode {
            name: path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
            relative_path: path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/"),
            full_path: path.to_string_lossy().into_owned(),
            kind: if is_dir { "folder" } else { "file" }.into(),
            size_bytes: meta.and_then(|m| (!m.is_dir()).then_some(m.len())),
            children: vec![],
        };
        if is_dir && depth < 5 && *count < 300 {
            if let Ok(entries) = std::fs::read_dir(path) {
                let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
                entries.sort_by_key(|e| e.file_name());
                for entry in entries {
                    if *count >= 300 { break; }
                    if entry.file_type().is_ok_and(|t| t.is_symlink()) { continue; }
                    *count += 1;
                    node.children.push(walk(&entry.path(), root, depth + 1, count));
                }
            }
        }
        node
    }
    Ok(walk(&root, &root, 0, &mut count))
}

pub fn read_preview(root: &Path, relative: Option<&str>) -> Result<TodoAttachmentPreview, DbError> {
    let canonical_root = root.canonicalize()?;
    let target = match relative { Some(p) => canonical_root.join(safe_relative(p)?), None => canonical_root.clone() };
    let target = target.canonicalize()?;
    if !target.starts_with(&canonical_root) || target.is_dir() {
        return Err(DbError::Validation("Preview path escapes attachment root or is a directory / 预览路径越界或是文件夹".into()));
    }
    let size = target.metadata()?.len();
    let name = target.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let ext = target.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let mut preview = TodoAttachmentPreview {
        name, path: target.to_string_lossy().into_owned(), kind: "binary".into(),
        content: None, data_url: None, size_bytes: Some(size), truncated: false,
    };
    let mime = match ext.as_str() {
        "png" => Some("image/png"), "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"), "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"), _ => None,
    };
    if let Some(mime) = mime {
        if size <= 3 * 1024 * 1024 {
            preview.kind = "image".into();
            preview.data_url = Some(format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(std::fs::read(&target)?)));
        }
    } else if size <= 150 * 1024 || matches!(ext.as_str(), "md" | "txt" | "json" | "rs" | "ts" | "tsx" | "js" | "py" | "toml" | "yaml" | "yml" | "html" | "css") {
        use std::io::Read;
        let mut data = Vec::new();
        std::fs::File::open(&target)?.take(150 * 1024 + 1).read_to_end(&mut data)?;
        preview.truncated = data.len() > 150 * 1024;
        data.truncate(150 * 1024);
        if preview.truncated {
            while std::str::from_utf8(&data).is_err() && !data.is_empty() { data.pop(); }
        }
        if let Ok(text) = String::from_utf8(data) { preview.kind = "text".into(); preview.content = Some(text); }
    }
    Ok(preview)
}

pub fn build_goal_markdown(goal: &TodoGoalDetail) -> String {
    let mut front = serde_json::Map::new();
    for (key, value) in [
        ("title", serde_json::json!(strip_internal_todo_comments(&goal.title))),
        ("status", serde_json::json!(strip_internal_todo_comments(&goal.status))),
        ("priority", serde_json::json!(strip_internal_todo_comments(&goal.priority))),
        ("project", serde_json::json!(goal.folder_name.as_deref().map(strip_internal_todo_comments))),
        ("due_date", serde_json::json!(goal.due_date.as_deref().map(strip_internal_todo_comments))),
        ("pinned", serde_json::json!(goal.pinned)),
        ("tags", serde_json::json!(goal.tags.iter().map(|tag| strip_internal_todo_comments(tag)).collect::<Vec<_>>())),
        ("updated_at", serde_json::json!(goal.updated_at)),
    ] { front.insert(key.into(), value); }
    let yaml = serde_yaml::to_string(&front).unwrap_or_default();
    let attachments = goal.attachments.iter().map(|a| format!("- [{}]({})",
        strip_internal_todo_comments(&a.display_name),
        strip_internal_todo_comments(&active_path(a).to_string_lossy()),
    )).collect::<Vec<_>>().join("\n");
    let description = strip_internal_todo_comments(&goal.description_md);
    let subgoals = strip_internal_todo_comments(&goal.subgoals_md);
    format!("---\n{yaml}---\n\n## 目标描述\n\n{description}\n\n## 小目标清单\n\n{subgoals}\n\n## 关联资料\n\n{attachments}\n")
}

pub struct ParsedTodoMarkdown {
    pub title: String,
    pub description_md: String,
    pub subgoals_md: String,
    pub status: Option<String>,
    pub priority: Option<String>,
    pub due_date: Option<String>,
    pub pinned: bool,
    pub tags: Vec<String>,
    pub project: Option<String>,
}

pub fn parse_goal_markdown(raw: &str) -> Result<ParsedTodoMarkdown, DbError> {
    let normalized = strip_internal_todo_comments(raw).replace("\r\n", "\n");
    let raw = normalized.as_str();
    let (front, body) = if let Some(rest) = raw.strip_prefix("---\n") {
        if let Some((yaml, body)) = rest.split_once("\n---\n") {
            let value: serde_yaml::Value = serde_yaml::from_str(yaml).map_err(|e| DbError::Validation(e.to_string()))?;
            (Some(value), body)
        } else { (None, raw) }
    } else { (None, raw) };
    let get = |key: &str| front.as_ref().and_then(|v| v.get(key)).and_then(|v| v.as_str()).map(str::to_owned);
    let title = get("title").or_else(|| body.lines().find_map(|l| l.strip_prefix("# ").map(str::to_owned))).unwrap_or_else(|| "导入目标".into());
    let tags = front.as_ref().and_then(|v| v.get("tags")).and_then(|v| v.as_sequence()).map(|s| s.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()).unwrap_or_default();
    let mut description = Vec::new();
    let mut subgoals = Vec::new();
    let mut section = 0;
    for line in body.lines() {
        match line.trim() {
            "## 目标描述" => { section = 1; continue; }
            "## 小目标清单" => { section = 2; continue; }
            "## 关联资料" => { section = 3; continue; }
            _ => {}
        }
        match section {
            0 => {
                let content = line.trim_start();
                if content.starts_with("- [ ]") || content.starts_with("- [x]") || content.starts_with("> ") {
                    subgoals.push(line);
                } else {
                    description.push(line);
                }
            }
            1 => description.push(line),
            2 => subgoals.push(line),
            _ => {}
        }
    }
    Ok(ParsedTodoMarkdown {
        title,
        description_md: description.join("\n").trim_matches('\n').to_owned(),
        subgoals_md: subgoals.join("\n").trim_matches('\n').to_owned(),
        status: get("status"), priority: get("priority"), due_date: get("due_date"),
        pinned: front.as_ref().and_then(|v| v.get("pinned")).and_then(|v| v.as_bool()).unwrap_or(false),
        tags, project: get("project"),
    })
}

pub fn prepare_markdown(path: &Path, content: &str) -> Result<tempfile::NamedTempFile, DbError> {
    use std::io::Write;

    validate_markdown_sync_path(path)?;
    let parent = path.parent().ok_or_else(|| DbError::Validation("Missing Markdown parent directory".into()))?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(content.as_bytes())?;
    file.as_file().sync_all()?;
    Ok(file)
}

pub fn validate_markdown_sync_path(path: &Path) -> Result<(), DbError> {
    if !path.is_absolute()
        || path.components().any(|component| matches!(component, Component::ParentDir))
        || !path.extension().and_then(|extension| extension.to_str())
            .map(|extension| extension.eq_ignore_ascii_case("md"))
            .unwrap_or(false)
    {
        return Err(DbError::Validation("Markdown sync path must be an absolute .md path without '..'".into()));
    }
    Ok(())
}
