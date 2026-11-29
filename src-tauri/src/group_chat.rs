//! Group chat room registry and host-side collaboration Wiki.

use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, Metadata},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex, MutexGuard},
};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    app_error::AppCommandError,
    db::error::DbError,
    models::group_chat::{
        CollabWikiEntry, CollabWikiFilePreview, CreateGroupChatRoomRequest, GroupChatRoom,
        GroupMemberSpec, SyncGroupTaskRequest, SyncGroupTaskResponse, UpdateGroupChatRoomRequest,
        WorkBuddyExpertTeamTemplate,
    },
    paths::simplify_verbatim_path,
    todo_fs::safe_relative,
};

static ROOMS_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
const PREVIEW_LIMIT: u64 = 256 * 1024;
const DEFAULT_ROUNDS: u8 = 4;
const TASK_FILE: &str = "task.md";
const INDEX_FILE: &str = "index.md";
const INITIAL_TASK: &str = "# 任务\n";
const INITIAL_INDEX: &str = "# 协作 Wiki\n\n- [当前任务](task.md)\n";

pub(crate) fn command_error(error: DbError) -> AppCommandError {
    match error {
        DbError::Validation(message) => AppCommandError::invalid_input(message),
        DbError::NotFound(message) => AppCommandError::not_found(message),
        DbError::Io(error) => AppCommandError::io(error),
        error => AppCommandError::db(error),
    }
}

pub(crate) async fn run_blocking<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T, DbError> + Send + 'static,
) -> Result<T, AppCommandError> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|error| AppCommandError::task_execution_failed(error.to_string()))?
        .map_err(command_error)
}

pub fn list_rooms(data_dir: &Path) -> Result<Vec<GroupChatRoom>, DbError> {
    let _lock = lock_rooms()?;
    match missing(rooms_dir(data_dir, false))? {
        Some(dir) => load_rooms(&dir),
        None => Ok(Vec::new()),
    }
}

pub fn create_room(
    data_dir: &Path,
    request: CreateGroupChatRoomRequest,
) -> Result<GroupChatRoom, DbError> {
    let _lock = lock_rooms()?;
    let dir = rooms_dir(data_dir, true)?;
    let mut rooms = load_rooms(&dir)?;
    let workspace = match request.workspace_path.as_deref() {
        Some(path) if !path.trim().is_empty() => {
            missing(Path::new(path).canonicalize())?.filter(|path| path.is_dir())
        }
        _ => None,
    };
    let id = Uuid::new_v4().to_string();
    let timestamp = timestamp(Utc::now());
    let (root, relative) = wiki_location(&dir, workspace.as_deref(), Path::new(&id));
    let room = GroupChatRoom {
        id,
        title: request.title,
        mode: request.mode,
        lead: request.lead,
        members: request.members,
        folder_id: request.folder_id,
        workspace_path: workspace.as_deref().map(wire_path).transpose()?,
        collab_dir: wire_path(&root.join(&relative))?,
        max_rounds: request.max_rounds.unwrap_or(DEFAULT_ROUNDS).clamp(1, 8),
        single_exec_policy: request.single_exec_policy.unwrap_or_default(),
        workbuddy_team_id: request.workbuddy_team_id,
        conversation_id: None,
        created_at: timestamp.clone(),
        updated_at: timestamp,
    };

    let result = (|| {
        let wiki = initialize_wiki(&dir, &room)?;
        ensure_wiki_file(&wiki, TASK_FILE, INITIAL_TASK)?;
        ensure_wiki_file(&wiki, INDEX_FILE, INITIAL_INDEX)?;
        if let Some(workspace) = workspace {
            add_git_exclude(&workspace)?;
        }
        rooms.push(room.clone());
        save_rooms(&dir, &rooms)
    })();
    if result.is_err() {
        cleanup_room_dirs(&dir, &room);
    }
    result?;
    Ok(room)
}

pub fn update_room(
    data_dir: &Path,
    id: &str,
    request: UpdateGroupChatRoomRequest,
) -> Result<GroupChatRoom, DbError> {
    let _lock = lock_rooms()?;
    let dir = existing_rooms_dir(data_dir, id)?;
    let mut rooms = load_rooms(&dir)?;
    let room = rooms
        .iter_mut()
        .find(|room| room.id == id)
        .ok_or_else(|| room_not_found(id))?;
    if let Some(title) = request.title {
        room.title = title;
    }
    if let Some(max_rounds) = request.max_rounds {
        room.max_rounds = max_rounds.clamp(1, 8);
    }
    if let Some(policy) = request.single_exec_policy {
        room.single_exec_policy = policy;
    }
    if let Some(conversation_id) = request.conversation_id {
        room.conversation_id = Some(conversation_id);
    }
    if let Some(lead) = request.lead {
        room.lead = lead;
    }
    if let Some(members) = request.members {
        room.members = members;
    }
    room.updated_at = timestamp(Utc::now());
    let updated = room.clone();
    save_rooms(&dir, &rooms)?;
    Ok(updated)
}

pub fn delete_room(data_dir: &Path, id: &str) -> Result<(), DbError> {
    let _lock = lock_rooms()?;
    let dir = existing_rooms_dir(data_dir, id)?;
    let mut rooms = load_rooms(&dir)?;
    let index = rooms
        .iter()
        .position(|room| room.id == id)
        .ok_or_else(|| room_not_found(id))?;
    let room = rooms.remove(index);
    save_rooms(&dir, &rooms)?;
    cleanup_room_dirs(&dir, &room);
    Ok(())
}

pub fn sync_task(
    data_dir: &Path,
    request: SyncGroupTaskRequest,
) -> Result<SyncGroupTaskResponse, DbError> {
    let _lock = lock_rooms()?;
    let (dir, room) = find_room(data_dir, &request.room_id)?;
    let wiki = initialize_wiki(&dir, &room)?;
    let index = ensure_wiki_file(&wiki, INDEX_FILE, INITIAL_INDEX)?;
    let task = wiki.join(TASK_FILE);
    let _ = missing(checked_file(&wiki, Path::new(TASK_FILE)))?;
    let content = format!(
        "# 任务\n\n更新时间：{}\n\n## 原始需求\n\n{}",
        timestamp(Utc::now()),
        request.user_query
    );
    atomic_write(&task, content.as_bytes())?;
    Ok(SyncGroupTaskResponse {
        room_id: room.id,
        collab_dir: room.collab_dir,
        task_path: wire_path(&task)?,
        index_path: wire_path(&index)?,
    })
}

pub fn list_wiki_entries(data_dir: &Path, room_id: &str) -> Result<Vec<CollabWikiEntry>, DbError> {
    let _lock = lock_rooms()?;
    let (dir, room) = find_room(data_dir, room_id)?;
    let root = room_wiki_dir(&dir, &room, false)?;
    let mut pending = vec![(root.clone(), String::new())];
    let mut entries = Vec::new();
    while let Some((directory, prefix)) = pending.pop() {
        for entry in fs::read_dir(directory)? {
            let name = entry?.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let relative = if prefix.is_empty() {
                name.to_owned()
            } else {
                format!("{prefix}/{name}")
            };
            let Ok(path) = safe_relative(&relative) else {
                continue;
            };
            let (path, meta) = match checked_child(&root, &path, false) {
                Ok(entry) => entry,
                Err(DbError::Validation(_)) => continue,
                Err(DbError::Io(error)) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if meta.is_dir() {
                pending.push((path, relative));
            } else if meta.is_file() {
                let folder = match relative.split_once('/').map(|(first, _)| first) {
                    Some("artifacts") => "artifacts",
                    Some("outputs") => "outputs",
                    _ => "root",
                };
                entries.push(CollabWikiEntry {
                    kind: wiki_kind(&relative).into(),
                    relative_path: relative,
                    folder: folder.into(),
                    size_bytes: meta.len(),
                    modified_at: timestamp(meta.modified()?.into()),
                });
            }
        }
    }
    entries.sort_unstable_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(entries)
}

pub fn read_wiki_file(
    data_dir: &Path,
    room_id: &str,
    relative_path: &str,
) -> Result<CollabWikiFilePreview, DbError> {
    let relative = safe_relative(relative_path)?;
    let _lock = lock_rooms()?;
    let (dir, room) = find_room(data_dir, room_id)?;
    let root = room_wiki_dir(&dir, &room, false)?;
    let path = checked_file(&root, &relative)?;
    let file = File::open(&path)?;
    let mut bytes = Vec::new();
    (&file).take(PREVIEW_LIMIT).read_to_end(&mut bytes)?;
    let size_bytes = file.metadata()?.len();
    let truncated = size_bytes > bytes.len() as u64;
    if let Err(error) = std::str::from_utf8(&bytes) {
        if truncated && error.error_len().is_none() {
            bytes.truncate(error.valid_up_to());
        } else {
            return Err(DbError::Validation("Wiki file is not valid UTF-8".into()));
        }
    }
    let content = String::from_utf8(bytes)
        .map_err(|_| DbError::Validation("Wiki file is not valid UTF-8".into()))?;
    let relative = relative
        .iter()
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    Ok(CollabWikiFilePreview {
        kind: wiki_kind(&relative).into(),
        relative_path: relative,
        full_path: wire_path(&path)?,
        size_bytes,
        truncated,
        content,
    })
}

fn wiki_kind(relative_path: &str) -> &'static str {
    match relative_path {
        TASK_FILE => "task",
        INDEX_FILE => "index",
        path => match Path::new(path)
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("html" | "htm") => "html",
            Some("json") => "json",
            Some("md" | "markdown") => "markdown",
            _ => "other",
        },
    }
}

fn lock_rooms() -> Result<MutexGuard<'static, ()>, DbError> {
    ROOMS_LOCK
        .lock()
        .map_err(|_| io::Error::other("Group chat registry lock is poisoned").into())
}

fn rooms_dir(data_dir: &Path, create: bool) -> Result<PathBuf, DbError> {
    if create {
        fs::create_dir_all(data_dir)?;
    }
    checked_dir(&data_dir.canonicalize()?, Path::new("group-chats"), create)
}

fn existing_rooms_dir(data_dir: &Path, id: &str) -> Result<PathBuf, DbError> {
    missing(rooms_dir(data_dir, false))?.ok_or_else(|| room_not_found(id))
}

fn find_room(data_dir: &Path, id: &str) -> Result<(PathBuf, GroupChatRoom), DbError> {
    let dir = existing_rooms_dir(data_dir, id)?;
    let room = load_rooms(&dir)?
        .into_iter()
        .find(|room| room.id == id)
        .ok_or_else(|| room_not_found(id))?;
    Ok((dir, room))
}

fn room_not_found(id: &str) -> DbError {
    DbError::NotFound(format!("Group chat room {id} does not exist"))
}

fn load_rooms(dir: &Path) -> Result<Vec<GroupChatRoom>, DbError> {
    let Some(path) = missing(checked_file(dir, Path::new("rooms.json")))? else {
        return Ok(Vec::new());
    };
    Ok(serde_json::from_slice(&fs::read(path)?).map_err(io::Error::from)?)
}

fn save_rooms(dir: &Path, rooms: &[GroupChatRoom]) -> Result<(), DbError> {
    let bytes = serde_json::to_vec_pretty(rooms).map_err(io::Error::from)?;
    atomic_write(&dir.join("rooms.json"), &bytes)
}

fn missing<T>(result: Result<T, impl Into<DbError>>) -> Result<Option<T>, DbError> {
    match result.map_err(Into::into) {
        Ok(value) => Ok(Some(value)),
        Err(DbError::Io(error)) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn timestamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

fn wire_path(path: &Path) -> Result<String, DbError> {
    simplify_verbatim_path(path)
        .into_os_string()
        .into_string()
        .map_err(|_| DbError::Validation("Group chat path is not valid UTF-8".into()))
}

fn single_component(raw: &str) -> Result<PathBuf, DbError> {
    let path = safe_relative(raw)?;
    if raw.contains('/') {
        return Err(DbError::Validation(
            "Expected a single path component".into(),
        ));
    }
    Ok(path)
}

fn wiki_location<'a>(dir: &'a Path, workspace: Option<&'a Path>, id: &Path) -> (&'a Path, PathBuf) {
    match workspace {
        Some(workspace) => (workspace, Path::new(".codeg").join("collab").join(id)),
        None => (dir, id.join("collab")),
    }
}

fn room_wiki_dir(dir: &Path, room: &GroupChatRoom, create: bool) -> Result<PathBuf, DbError> {
    let id = single_component(&room.id)?;
    let workspace = room
        .workspace_path
        .as_deref()
        .map(fs::canonicalize)
        .transpose()?;
    let (root, relative) = wiki_location(dir, workspace.as_deref(), &id);
    // Rebuild the host path so a changed workspace or registry path cannot
    // redirect file reads, writes, or workspace cleanup.
    if simplify_verbatim_path(&root.join(&relative)) != Path::new(&room.collab_dir) {
        return Err(DbError::Validation(
            "Wiki path does not match the room's collaboration directory".into(),
        ));
    }
    checked_dir(root, &relative, create)
}

fn initialize_wiki(dir: &Path, room: &GroupChatRoom) -> Result<PathBuf, DbError> {
    let wiki = room_wiki_dir(dir, room, true)?;
    checked_dir(&wiki, Path::new("artifacts"), true)?;
    checked_dir(&wiki, Path::new("outputs"), true)?;
    Ok(wiki)
}

fn cleanup_room_dirs(dir: &Path, room: &GroupChatRoom) {
    let mut paths = vec![single_component(&room.id).and_then(|id| checked_dir(dir, &id, false))];
    if room.workspace_path.is_some() {
        paths.push(room_wiki_dir(dir, room, false));
    }
    for path in paths {
        if let Err(error) =
            missing(path.and_then(|path| fs::remove_dir_all(path).map_err(DbError::from)))
        {
            tracing::warn!(room_id = %room.id, %error, "Could not clean up group chat directory");
        }
    }
}

fn is_link(meta: &Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

        // Directory junctions are reparse points even when is_symlink() is false.
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

// root is canonical, and relative comes from safe_relative or fixed names.
fn checked_child(
    root: &Path,
    relative: &Path,
    create_dirs: bool,
) -> Result<(PathBuf, Metadata), DbError> {
    let mut path = root.to_path_buf();
    let mut metadata = None;
    for component in relative.iter() {
        path.push(component);
        if create_dirs {
            match fs::create_dir(&path) {
                Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error.into()),
                _ => {}
            }
        }
        let meta = fs::symlink_metadata(&path)?;
        if is_link(&meta) {
            return Err(DbError::Validation(
                "Symbolic links are not allowed here".into(),
            ));
        }
        if create_dirs && !meta.is_dir() {
            return Err(DbError::Validation("Expected a directory".into()));
        }
        metadata = Some(meta);
    }
    let path = path.canonicalize()?;
    if path == root || !path.starts_with(root) {
        return Err(DbError::Validation(
            "Path escapes its parent directory".into(),
        ));
    }
    let meta = metadata.ok_or_else(|| DbError::Validation("Expected a child path".into()))?;
    Ok((path, meta))
}

fn checked_dir(root: &Path, relative: &Path, create: bool) -> Result<PathBuf, DbError> {
    let (path, meta) = checked_child(root, relative, create)?;
    if !meta.is_dir() {
        return Err(DbError::Validation("Expected a directory".into()));
    }
    Ok(path)
}

fn checked_file(root: &Path, relative: &Path) -> Result<PathBuf, DbError> {
    let (path, meta) = checked_child(root, relative, false)?;
    if !meta.is_file() {
        return Err(DbError::Validation("Expected a regular file".into()));
    }
    Ok(path)
}

fn staged_file(path: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile, DbError> {
    let parent = path
        .parent()
        .ok_or_else(|| DbError::Validation("Expected a parent directory".into()))?;
    let mut file = tempfile::Builder::new()
        .prefix(".codeg-group-chat-")
        .suffix(".tmp")
        .tempfile_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), DbError> {
    // persist renames in place, using replace-existing semantics on Windows.
    staged_file(path, bytes)?
        .persist(path)
        .map_err(|error| error.error)?;
    Ok(())
}

fn ensure_wiki_file(root: &Path, name: &str, initial: &str) -> Result<PathBuf, DbError> {
    let relative = Path::new(name);
    if let Some(existing) = missing(checked_file(root, relative))? {
        return Ok(existing);
    }
    let path = root.join(relative);
    if let Err(error) = staged_file(&path, initial.as_bytes())?.persist_noclobber(&path) {
        if error.error.kind() != ErrorKind::AlreadyExists {
            return Err(error.error.into());
        }
    }
    checked_file(root, relative)
}

fn add_git_exclude(workspace: &Path) -> Result<(), DbError> {
    let Some(git_dir) = git_common_dir(workspace)? else {
        return Ok(());
    };
    let info = checked_dir(&git_dir, Path::new("info"), true)?;
    let mut content = match missing(checked_file(&info, Path::new("exclude")))? {
        Some(path) => fs::read(path)?,
        None => Vec::new(),
    };
    let rule = b".codeg/collab/";
    if content
        .split(|byte| *byte == b'\n')
        .any(|line| line.strip_suffix(b"\r").unwrap_or(line) == rule)
    {
        return Ok(());
    }
    if !content.is_empty() && !content.ends_with(b"\n") {
        content.push(b'\n');
    }
    content.extend_from_slice(rule);
    content.push(b'\n');
    atomic_write(&info.join("exclude"), &content)
}

fn git_common_dir(workspace: &Path) -> Result<Option<PathBuf>, DbError> {
    let marker = workspace.join(".git");
    let Some(meta) = missing(fs::symlink_metadata(&marker))? else {
        return Ok(None);
    };
    if is_link(&meta) {
        return Ok(None);
    }
    if meta.is_dir() {
        return Ok(Some(marker.canonicalize()?));
    }
    if !meta.is_file() {
        return Ok(None);
    }

    let pointer = fs::read_to_string(&marker)?;
    let Some(git_dir) = pointer
        .trim()
        .strip_prefix("gitdir:")
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    let Some(git_dir) = missing(workspace.join(git_dir).canonicalize())? else {
        return Ok(None);
    };
    if !git_dir.is_dir() {
        return Ok(None);
    }
    let Some(common_file) = missing(checked_file(&git_dir, Path::new("commondir")))? else {
        return Ok(Some(git_dir));
    };
    let common = fs::read_to_string(common_file)?;
    if common.trim().is_empty() {
        return Ok(None);
    }
    Ok(missing(git_dir.join(common.trim()).canonicalize())?.filter(|path| path.is_dir()))
}

const EXPERT_COLORS: [&str; 6] = [
    "#2563eb", "#7c3aed", "#059669", "#dc2626", "#0891b2", "#d97706",
];

pub fn list_workbuddy_teams() -> Vec<WorkBuddyExpertTeamTemplate> {
    let cache = dirs::home_dir().map(|home| home.join(".workbuddy/plugins/cache"));
    workbuddy_teams_at(cache.as_deref())
}

fn workbuddy_teams_at(cache: Option<&Path>) -> Vec<WorkBuddyExpertTeamTemplate> {
    let builtin = builtin_team();
    let mut seen = HashSet::from([builtin.id.clone()]);
    let mut teams = vec![builtin];
    let Some(cache) = cache else {
        return teams;
    };
    for category in ["my-experts", "experts"] {
        for plugin in subdirectories(&cache.join(category)) {
            let mut versions = subdirectories(&plugin);
            versions.sort_by_cached_key(|path| {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                (semver::Version::parse(&name).ok(), name.into_owned())
            });
            if let Some(team) = versions
                .iter()
                .rev()
                .find_map(|path| parse_workbuddy_team(path))
            {
                if seen.insert(team.id.clone()) {
                    teams.push(team);
                }
            }
        }
    }
    teams
}

fn subdirectories(root: &Path) -> Vec<PathBuf> {
    let mut directories: Vec<_> = fs::read_dir(root)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir() && !is_link(&meta))
        })
        .collect();
    directories.sort_unstable();
    directories
}

#[derive(Deserialize)]
#[serde(untagged)]
enum DisplayText {
    Plain(String),
    Localized(BTreeMap<String, String>),
}

impl DisplayText {
    fn text(&self) -> Option<&str> {
        match self {
            Self::Plain(text) => (!text.trim().is_empty()).then_some(text),
            Self::Localized(values) => ["zh", "zh-CN", "en"]
                .iter()
                .filter_map(|locale| values.get(*locale))
                .chain(values.values())
                .find(|value| !value.trim().is_empty())
                .map(String::as_str),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkBuddyManifest {
    name: Option<DisplayText>,
    display_name: Option<DisplayText>,
    description: Option<DisplayText>,
    display_description: Option<DisplayText>,
    expert_type: String,
    team_info: Option<WorkBuddyTeamInfo>,
    #[serde(default)]
    members: Vec<WorkBuddyMember>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkBuddyTeamInfo {
    lead_agent: Option<String>,
    #[serde(default)]
    member_agents: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkBuddyMember {
    id: String,
    name: Option<DisplayText>,
    display_name: Option<DisplayText>,
    profession: Option<DisplayText>,
    role: Option<String>,
    #[serde(default)]
    strengths: Vec<String>,
}

fn parse_workbuddy_team(version_dir: &Path) -> Option<WorkBuddyExpertTeamTemplate> {
    let root = version_dir.canonicalize().ok()?;
    let manifest_path = checked_file(&root, Path::new(".codebuddy-plugin/plugin.json")).ok()?;
    let manifest: WorkBuddyManifest =
        serde_json::from_slice(&fs::read(&manifest_path).ok()?).ok()?;
    if manifest.expert_type != "team" {
        return None;
    }
    let id = manifest
        .name
        .as_ref()
        .and_then(DisplayText::text)
        .or_else(|| version_dir.parent()?.file_name()?.to_str())?;
    let team = manifest.team_info.unwrap_or_default();
    let find_member = |id: &str| manifest.members.iter().find(|member| member.id == id);
    let lead = team
        .lead_agent
        .as_deref()
        .and_then(find_member)
        .or_else(|| {
            manifest
                .members
                .iter()
                .find(|member| member.role.as_deref() == Some("lead"))
        })?;
    let members = if team.member_agents.is_empty() {
        manifest.members.iter().collect::<Vec<_>>()
    } else {
        team.member_agents
            .iter()
            .filter_map(|id| find_member(id))
            .collect()
    };
    let mut seen = HashSet::from([lead.id.as_str()]);
    Some(WorkBuddyExpertTeamTemplate {
        id: id.into(),
        name: manifest
            .display_name
            .as_ref()
            .and_then(DisplayText::text)
            .unwrap_or(id)
            .into(),
        description: manifest
            .display_description
            .as_ref()
            .and_then(DisplayText::text)
            .or_else(|| manifest.description.as_ref().and_then(DisplayText::text))
            .unwrap_or_default()
            .into(),
        source: wire_path(&manifest_path).ok()?,
        lead: imported_expert(&root, lead, 0),
        members: members
            .into_iter()
            .filter(|member| seen.insert(member.id.as_str()))
            .enumerate()
            .map(|(index, member)| imported_expert(&root, member, index + 1))
            .collect(),
    })
}

fn imported_expert(root: &Path, member: &WorkBuddyMember, index: usize) -> GroupMemberSpec {
    let name = member
        .display_name
        .as_ref()
        .and_then(DisplayText::text)
        .or_else(|| member.name.as_ref().and_then(DisplayText::text))
        .unwrap_or(&member.id);
    let role = member
        .profession
        .as_ref()
        .and_then(DisplayText::text)
        .or(member.role.as_deref())
        .unwrap_or(name);
    let prompt_md = single_component(&member.id)
        .ok()
        .and_then(|_| {
            checked_file(root, &Path::new("agents").join(format!("{}.md", member.id))).ok()
        })
        .and_then(|path| fs::read_to_string(path).ok());
    GroupMemberSpec {
        id: member.id.clone(),
        name: name.into(),
        role: role.into(),
        agent_type: "workbuddy".into(),
        strengths: member.strengths.clone(),
        prompt_md,
        color: EXPERT_COLORS[index % EXPERT_COLORS.len()].into(),
        short: name.chars().take(1).collect(),
    }
}

fn builtin_team() -> WorkBuddyExpertTeamTemplate {
    let expert =
        |id: &str, role: &str, strengths: &[&str], prompt: &str, color: usize| GroupMemberSpec {
            id: id.into(),
            name: role.into(),
            role: role.into(),
            agent_type: "workbuddy".into(),
            strengths: strengths
                .iter()
                .map(|strength| (*strength).into())
                .collect(),
            prompt_md: Some(prompt.into()),
            color: EXPERT_COLORS[color].into(),
            short: role.chars().take(1).collect(),
        };
    WorkBuddyExpertTeamTemplate {
        id: "builtin-fullstack-dev".into(),
        name: "全栈工程研发专家团".into(),
        description: "由架构主理人协调前端原型、后端开发和独立审校，汇总实现与验证结果。".into(),
        source: "builtin".into(),
        lead: expert(
            "architect",
            "架构主理人",
            &["任务拆解", "接口设计", "验收汇总"],
            "# 架构主理人\n\n整理原始需求、约束和验收标准。定义接口与分工，汇总产出、审校结论和待确认事项。",
            0,
        ),
        members: vec![
            expert(
                "frontend",
                "前端原型专家",
                &["交互原型", "可访问性"],
                "# 前端原型专家\n\n实现主要交互和加载、空态、错误态。自查键盘操作与布局，将可预览产物及使用说明列入 Wiki。",
                1,
            ),
            expert(
                "backend",
                "后端开发专家",
                &["API 实现", "数据一致性"],
                "# 后端开发专家\n\n按约定实现接口和持久化，检查输入、并发及失败路径，记录测试结果与运行方式。",
                2,
            ),
            expert(
                "reviewer",
                "红队审校员",
                &["边界验证", "回归审查"],
                "# 红队审校员\n\n独立核对需求、实现和证据。复查权限、异常输入和回归风险，报告可复核的问题及影响。",
                3,
            ),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::group_chat::{GroupChatMode, SingleExecPolicy};
    use serde_json::json;
    use std::{sync::Barrier, thread};
    use tempfile::tempdir;

    fn room_request(title: &str, workspace: Option<&Path>) -> CreateGroupChatRoomRequest {
        let template = builtin_team();
        CreateGroupChatRoomRequest {
            title: title.into(),
            mode: GroupChatMode::Team,
            lead: template.lead,
            members: template.members,
            folder_id: None,
            workspace_path: workspace.map(|path| path.to_str().unwrap().to_owned()),
            max_rounds: None,
            single_exec_policy: None,
            workbuddy_team_id: Some(template.id),
        }
    }

    #[test]
    fn room_crud_persists_wire_fields_and_cleans_internal_directory() {
        let temp = tempdir().unwrap();
        let dir = temp.path().join("data");
        assert!(list_rooms(&dir).unwrap().is_empty());
        assert!(!dir.exists());

        let room = create_room(&dir, room_request("Room", None)).unwrap();
        assert_eq!(room.max_rounds, 4);
        assert_eq!(room.single_exec_policy, SingleExecPolicy::Hybrid);
        assert_eq!(room.conversation_id, None);
        assert_eq!(room.created_at, room.updated_at);
        assert_eq!(
            DateTime::parse_from_rfc3339(&room.created_at)
                .unwrap()
                .offset()
                .local_minus_utc(),
            0
        );
        let internal = dir.join("group-chats").join(&room.id);
        let wiki = internal.join("collab");
        assert_eq!(
            Path::new(&room.collab_dir),
            Path::new(&wire_path(&wiki.canonicalize().unwrap()).unwrap())
        );
        for folder in ["artifacts", "outputs"] {
            assert!(wiki.join(folder).is_dir());
        }
        for file in [TASK_FILE, INDEX_FILE] {
            assert!(wiki.join(file).is_file());
        }

        let patch = serde_json::from_value(json!({
            "title": "Renamed", "conversationId": 23, "maxRounds": 255,
            "singleExecPolicy": "sub_acp", "members": []
        }))
        .unwrap();
        let updated = update_room(&dir, &room.id, patch).unwrap();
        assert_eq!(updated.title, "Renamed");
        assert_eq!(updated.max_rounds, 8);
        assert_eq!(updated.conversation_id, Some(23));
        assert_eq!(updated.lead, room.lead);
        assert!(updated.members.is_empty());
        assert_eq!(updated.created_at, room.created_at);
        assert_eq!(list_rooms(&dir).unwrap(), vec![updated.clone()]);
        let wire = serde_json::to_value(&updated).unwrap();
        assert_eq!(wire["mode"], "team");
        assert_eq!(wire["singleExecPolicy"], "sub_acp");
        assert_eq!(wire["lead"]["agentType"], "workbuddy");
        assert_eq!(wire["lead"]["promptMd"], json!(room.lead.prompt_md));
        assert_eq!(wire["collabDir"], updated.collab_dir);
        assert!(wire.get("collab_dir").is_none());

        let mut request = room_request("Unbound", Some(&temp.path().join("missing")));
        request.max_rounds = Some(0);
        request.mode = GroupChatMode::Group;
        request.single_exec_policy = Some(SingleExecPolicy::InSession);
        let unbound = create_room(&dir, request).unwrap();
        assert_eq!(unbound.workspace_path, None);
        assert_eq!(unbound.max_rounds, 1);
        assert_eq!(
            serde_json::to_value(&unbound).unwrap()["singleExecPolicy"],
            "in_session"
        );

        delete_room(&dir, &room.id).unwrap();
        assert_eq!(list_rooms(&dir).unwrap(), vec![unbound]);
        assert!(!internal.exists());
        assert!(matches!(
            delete_room(&dir, &room.id),
            Err(DbError::NotFound(_))
        ));
    }

    #[test]
    fn concurrent_room_mutations_never_lose_updates() {
        let dir = tempdir().unwrap();
        let barrier = Barrier::new(12);
        thread::scope(|scope| {
            for index in 0..12 {
                let barrier = &barrier;
                let path = dir.path();
                scope.spawn(move || {
                    barrier.wait();
                    let room = create_room(path, room_request(&index.to_string(), None)).unwrap();
                    update_room(
                        path,
                        &room.id,
                        UpdateGroupChatRoomRequest {
                            conversation_id: Some(index),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                    if index % 3 == 0 {
                        delete_room(path, &room.id).unwrap();
                    }
                });
            }
        });
        let rooms = list_rooms(dir.path()).unwrap();
        assert_eq!(rooms.len(), 8);
        let ids: HashSet<_> = rooms.iter().map(|room| room.id.as_str()).collect();
        assert_eq!(ids.len(), 8);
        let conversations: HashSet<_> = rooms
            .iter()
            .map(|room| {
                let id = room.conversation_id.unwrap();
                assert_eq!(room.title, id.to_string());
                id
            })
            .collect();
        assert_eq!(conversations, (0..12).filter(|id| id % 3 != 0).collect());
        assert!(fs::read_dir(dir.path().join("group-chats"))
            .unwrap()
            .all(|entry| {
                entry
                    .unwrap()
                    .path()
                    .extension()
                    .is_none_or(|ext| ext != "tmp")
            }));
    }

    #[test]
    fn normal_git_repository_excludes_wiki_once_and_deletes_only_room_directory() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let data = temp.path().join("data");
        let info = workspace.join(".git/info");
        fs::create_dir_all(&info).unwrap();
        let exclude = info.join("exclude");
        fs::write(&exclude, b"*.bak\r\n# existing rule").unwrap();
        let first = create_room(&data, room_request("First", Some(&workspace))).unwrap();
        let second = create_room(&data, room_request("Second", Some(&workspace))).unwrap();
        let wiki = workspace.join(".codeg/collab").join(&first.id);
        assert_eq!(
            wire_path(&wiki.canonicalize().unwrap()).unwrap(),
            first.collab_dir
        );
        assert_eq!(
            fs::read(&exclude).unwrap(),
            b"*.bak\r\n# existing rule\n.codeg/collab/\n"
        );
        fs::write(workspace.join("keep.txt"), "keep").unwrap();

        delete_room(&data, &first.id).unwrap();
        assert!(!wiki.exists());
        assert!(Path::new(&second.collab_dir).is_dir());
        assert!(workspace.join("keep.txt").is_file());
    }

    #[test]
    fn linked_worktree_uses_relative_gitdir_and_shared_exclude() {
        let temp = tempdir().unwrap();
        let (main, linked) = crate::git_repo::fixture_linked_worktree(temp.path());
        let marker = linked.join(".git");
        fs::write(marker, "gitdir: ../main/.git/worktrees/wt\r\n").unwrap();
        let data = temp.path().join("data");
        create_room(&data, room_request("One", Some(&linked))).unwrap();
        create_room(&data, room_request("Two", Some(&linked))).unwrap();
        let common = main.join(".git");
        assert_eq!(
            fs::read_to_string(common.join("info/exclude")).unwrap(),
            ".codeg/collab/\n"
        );
        assert!(!common.join("worktrees/wt/info/exclude").exists());
    }

    #[test]
    fn sync_preserves_index_and_lists_reads_and_validates_wiki_paths() {
        let dir = tempdir().unwrap();
        let room = create_room(dir.path(), room_request("Wiki", None)).unwrap();
        let wiki = Path::new(&room.collab_dir);
        let index = wiki.join(INDEX_FILE);
        let index_content = "# Ref\n\n- Preserve this output.\n";
        fs::write(&index, index_content).unwrap();
        let html = "<p>原型</p>";
        fs::write(wiki.join("outputs/r1-prototype.HTML"), html).unwrap();
        fs::create_dir(wiki.join("artifacts/round-1")).unwrap();
        fs::write(wiki.join("artifacts/round-1/result.json"), "{}").unwrap();
        fs::write(wiki.join("artifacts/notes.md"), "# Notes").unwrap();
        fs::write(wiki.join("status.txt"), "Ready").unwrap();

        let sync = |query: &str| {
            sync_task(
                dir.path(),
                SyncGroupTaskRequest {
                    room_id: room.id.clone(),
                    user_query: query.into(),
                },
            )
            .unwrap()
        };
        sync("Earlier query");
        let query = "  原始需求\n\n保留空白  ";
        let result = sync(query);
        assert_eq!(result.room_id, room.id);
        assert_eq!(result.collab_dir, room.collab_dir);
        assert_eq!(Path::new(&result.task_path), wiki.join(TASK_FILE));
        assert_eq!(Path::new(&result.index_path), index);
        let task = fs::read_to_string(&result.task_path).unwrap();
        assert_eq!(task.split_once("## 原始需求\n\n").unwrap().1, query);
        let time = task
            .lines()
            .find_map(|line| line.strip_prefix("更新时间："))
            .unwrap();
        assert!(DateTime::parse_from_rfc3339(time).is_ok());
        assert_eq!(fs::read_to_string(&index).unwrap(), index_content);

        let entries = list_wiki_entries(dir.path(), &room.id).unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| (
                    entry.relative_path.as_str(),
                    entry.folder.as_str(),
                    entry.kind.as_str()
                ))
                .collect::<Vec<_>>(),
            [
                ("artifacts/notes.md", "artifacts", "markdown"),
                ("artifacts/round-1/result.json", "artifacts", "json"),
                ("index.md", "root", "index"),
                ("outputs/r1-prototype.HTML", "outputs", "html"),
                ("status.txt", "root", "other"),
                ("task.md", "root", "task"),
            ]
        );
        for entry in &entries {
            assert!(DateTime::parse_from_rfc3339(&entry.modified_at).is_ok());
        }
        let preview = read_wiki_file(dir.path(), &room.id, "outputs/r1-prototype.HTML").unwrap();
        assert_eq!(preview.kind, "html");
        assert_eq!(preview.content, html);
        assert_eq!(preview.size_bytes, html.len() as u64);
        assert_eq!(preview.size_bytes, entries[3].size_bytes);
        assert!(!preview.truncated);
        assert!(Path::new(&preview.full_path).is_absolute());
        for relative in [
            "../rooms.json",
            "outputs/../task.md",
            "/task.md",
            "outputs\\file.html",
            "task.md:stream",
        ] {
            assert!(matches!(
                read_wiki_file(dir.path(), &room.id, relative),
                Err(DbError::Validation(_))
            ));
        }
        assert!(read_wiki_file(dir.path(), &room.id, "outputs").is_err());
        fs::remove_file(&index).unwrap();
        sync("Restore index");
        assert_eq!(fs::read_to_string(&index).unwrap(), INITIAL_INDEX);
    }

    #[test]
    fn wiki_preview_truncates_on_utf8_boundary_and_rejects_binary() {
        let dir = tempdir().unwrap();
        let room = create_room(dir.path(), room_request("Preview", None)).unwrap();
        let wiki = Path::new(&room.collab_dir);
        let mut content = "a".repeat(PREVIEW_LIMIT as usize - 1);
        content.push('界');
        fs::write(wiki.join("outputs/large.html"), &content).unwrap();
        let preview = read_wiki_file(dir.path(), &room.id, "outputs/large.html").unwrap();
        assert!(preview.truncated);
        assert_eq!(preview.size_bytes, content.len() as u64);
        assert_eq!(preview.content, &content[..PREVIEW_LIMIT as usize - 1]);
        fs::write(wiki.join("exact.txt"), "a".repeat(PREVIEW_LIMIT as usize)).unwrap();
        assert!(
            !read_wiki_file(dir.path(), &room.id, "exact.txt")
                .unwrap()
                .truncated
        );
        fs::write(wiki.join("binary.bin"), [0xff, 0xab]).unwrap();
        assert!(matches!(
            read_wiki_file(dir.path(), &room.id, "binary.bin"),
            Err(DbError::Validation(_))
        ));
    }

    #[cfg(any(unix, windows))]
    fn link_dir(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        junction::create(target, link).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn wiki_rejects_linked_directories_and_cleanup_cannot_escape_workspace() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let outside = temp.path().join("outside");
        let data = temp.path().join("data");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep.md"), "outside").unwrap();
        let room = create_room(&data, room_request("Wiki", Some(&workspace))).unwrap();
        let wiki = Path::new(&room.collab_dir);
        fs::write(wiki.join("outputs/inside.md"), "inside").unwrap();
        link_dir(&wiki.join("outputs"), &wiki.join("alias"));
        link_dir(&outside, &wiki.join("escape"));
        for relative in ["alias/inside.md", "escape/keep.md"] {
            assert!(matches!(
                read_wiki_file(&data, &room.id, relative),
                Err(DbError::Validation(_))
            ));
        }
        let entries = list_wiki_entries(&data, &room.id).unwrap();
        assert_eq!(entries.len(), 3);
        assert!(entries
            .iter()
            .any(|entry| entry.relative_path == "outputs/inside.md"));

        fs::rename(wiki, wiki.with_extension("old")).unwrap();
        link_dir(&outside, wiki);
        assert!(list_wiki_entries(&data, &room.id).is_err());
        assert!(sync_task(
            &data,
            SyncGroupTaskRequest {
                room_id: room.id.clone(),
                user_query: "Do not escape".into(),
            }
        )
        .is_err());
        delete_room(&data, &room.id).unwrap();
        assert_eq!(
            fs::read_to_string(outside.join("keep.md")).unwrap(),
            "outside"
        );
        assert!(!outside.join(TASK_FILE).exists());
        assert!(list_rooms(&data).unwrap().is_empty());
    }

    #[test]
    fn imports_workbuddy_manifests_and_personas_from_both_caches() {
        let cache = tempdir().unwrap();
        let write_plugin = |relative: &str, manifest: serde_json::Value| {
            let path = cache.path().join(relative);
            fs::create_dir_all(path.join(".codebuddy-plugin")).unwrap();
            fs::create_dir(path.join("agents")).unwrap();
            fs::write(
                path.join(".codebuddy-plugin/plugin.json"),
                manifest.to_string(),
            )
            .unwrap();
            path
        };
        let version = write_plugin(
            "experts/eng/1.10.0",
            json!({
                "expertType": "team",
                "name": "eng",
                "displayName": {"en": "Engineering Team", "zh": "研发组"},
                "description": "Fallback description",
                "displayDescription": {"en": "Team description", "zh": "协作研发"},
                "teamInfo": {"leadAgent": "architect", "memberAgents": ["qa", "coder", "architect"]},
                "members": [
                    {"id": "coder", "name": "Coder"},
                    {"id": "architect", "displayName": {"en": "Architect", "zh": "架构师"}, "role": "lead"},
                    {"id": "qa", "name": {"en": "Sam", "zh": "小山"}, "profession": {"zh": "测试工程师"},
                     "role": "member", "strengths": ["验收"]}
                ]
            }),
        );
        fs::write(version.join("agents/architect.md"), "# Lead SOP").unwrap();
        fs::write(version.join("agents/qa.md"), "# Review SOP").unwrap();
        write_plugin(
            "experts/eng/1.9.0",
            json!({
                "expertType": "team", "name": "eng", "displayName": "Old version",
                "members": [{"id": "old", "role": "lead"}]
            }),
        );
        write_plugin(
            "experts/single/1.0.0",
            json!({"expertType": "agent", "name": "single"}),
        );
        write_plugin(
            "my-experts/local/1.0.0",
            json!({
                "expertType": "team", "name": "local", "description": "Local team",
                "teamInfo": {"leadAgent": "lead"}, "members": [{"id": "lead", "name": "Lead"}]
            }),
        );

        let teams = workbuddy_teams_at(Some(cache.path()));
        assert_eq!(
            teams
                .iter()
                .map(|team| team.id.as_str())
                .collect::<Vec<_>>(),
            ["builtin-fullstack-dev", "local", "eng"]
        );
        assert_eq!(teams[0].source, "builtin");
        assert_eq!(teams[0].members.len(), 3);
        assert!(teams[0].lead.prompt_md.is_some());
        assert!(teams[0]
            .members
            .iter()
            .all(|member| member.prompt_md.is_some()));
        assert_eq!(teams[1].description, "Local team");
        let imported = &teams[2];
        assert_eq!(imported.name, "研发组");
        assert_eq!(imported.description, "协作研发");
        assert_eq!(
            Path::new(&imported.source),
            version
                .join(".codebuddy-plugin/plugin.json")
                .canonicalize()
                .map(|p| simplify_verbatim_path(&p))
                .unwrap()
        );
        assert_eq!(imported.lead.prompt_md.as_deref(), Some("# Lead SOP"));
        assert_eq!(imported.members[0].id, "qa");
        assert_eq!(imported.members[0].role, "测试工程师");
        assert_eq!(imported.members[0].strengths, ["验收"]);
        assert_eq!(
            imported.members[0].prompt_md.as_deref(),
            Some("# Review SOP")
        );
        assert_eq!(imported.members[1].id, "coder");
        assert!(imported.members[1].prompt_md.is_none());
        assert_eq!(workbuddy_teams_at(None).len(), 1);
    }
}
