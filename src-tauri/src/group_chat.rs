//! Group chat room registry and host-side collaboration Wiki.

use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
    time::Duration,
};

use chrono::{DateTime, SecondsFormat, Utc};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    Statement, TransactionTrait,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    app_error::{AppCommandError, AppErrorCode},
    commands::conversations::{detect_git_branch, emit_conversation_upsert},
    db::{
        entities::conversation::{self, ConversationKind},
        error::DbError,
        service::{conversation_service, folder_service},
    },
    models::group_chat::{
        CollabWikiEntry, CollabWikiFilePreview, CreateGroupChatRoomRequest, GroupChatBinding,
        GroupChatRoom, GroupChatWikiLocation, GroupMemberSpec, SyncGroupTaskRequest,
        SyncGroupTaskResponse, UpdateGroupChatRoomRequest, WorkBuddyExpertTeamTemplate,
    },
    models::AgentType,
    paths::simplify_verbatim_path,
    todo_fs::safe_relative,
    web::event_bridge::EventEmitter,
};

#[cfg(test)]
use crate::commands::conversations::create_group_chat_conversation_core;

mod admission;
pub(crate) mod authority;
mod binding;
mod deletion;
mod project;
pub(crate) mod room_run;
mod send;
pub(crate) mod timeline;
pub(crate) use admission::{acp_connect_target, owned_acp_target, RoomAcpTarget};
pub(crate) use binding::{rebind_folder, resume_pending_rebindings};
#[cfg(test)]
pub(crate) use deletion::delete_room_with_cleanup;
pub(crate) use deletion::resume_pending_deletions;
pub(crate) use room_run::{
    group_chat_collect_core, group_chat_delete_room_core, group_chat_get_room_run_core,
    group_chat_stop_round_core,
};
pub(crate) use send::{group_chat_send_receipt, GroupChatPrompt, GroupChatPromptSource};

const PREVIEW_LIMIT: u64 = 256 * 1024;
const DEFAULT_ROUNDS: u8 = 4;
const TASK_FILE: &str = "task.md";
const INDEX_FILE: &str = "index.md";
const TEAM_WIKI_DIR: &str = "Team_wiki";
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

#[cfg(test)]
pub fn list_rooms(data_dir: &Path) -> Result<Vec<GroupChatRoom>, DbError> {
    match missing(rooms_dir(data_dir, false))? {
        Some(dir) => {
            let _lock = lock_rooms(&dir)?;
            authority::read_test_projection(&dir)
        }
        None => Ok(Vec::new()),
    }
}

pub(crate) async fn list_rooms_authoritative(
    conn: &DatabaseConnection,
    data_dir: &Path,
) -> Result<Vec<GroupChatRoom>, AppCommandError> {
    authority::ensure(conn, data_dir).await?;
    let tx = conn.begin().await.map_err(DbError::from)?;
    let rooms = authority::all_rooms(&tx).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(rooms)
}

struct RoomPaths {
    workspace: Option<PathBuf>,
    custom_wiki_base: Option<PathBuf>,
}

pub(crate) async fn create_group_chat_room(
    conn: &DatabaseConnection,
    data_dir: PathBuf,
    request: CreateGroupChatRoomRequest,
    web: bool,
) -> Result<GroupChatRoom, AppCommandError> {
    authority::ensure(conn, &data_dir).await?;
    let target = project::ProjectTarget::resolve(
        conn,
        &data_dir,
        request.folder_id,
        request.workspace_path.as_deref(),
        web,
    )
    .await?;
    let roots = if web {
        Some(if target.is_some() {
            project::registered_project_roots(conn).await?
        } else {
            registered_workspace_paths(conn).await?
        })
    } else {
        None
    };
    let paths = if let Some(target) = &target {
        if let Some(roots) = &roots {
            project::authorize_web_projects(roots, vec![target.path.clone()], None).await?;
        }
        RoomPaths {
            workspace: Some(target.path.clone()),
            custom_wiki_base: None,
        }
    } else {
        let custom = request.custom_wiki_dir.clone();
        run_blocking(move || {
            let custom_wiki_base = custom
                .as_deref()
                .filter(|path| !path.trim().is_empty())
                .map(|path| checked_custom_wiki_base(Path::new(path), false))
                .transpose()?;
            Ok(RoomPaths {
                workspace: None,
                custom_wiki_base,
            })
        })
        .await?
    };
    let data = data_dir.clone();
    let prepare_roots = roots.clone();
    let (dir, parent, leaf, mut room) =
        run_blocking(move || prepare_room(&data, request, paths, prepare_roots.as_deref())).await?;
    validate_room_roster(&room)?;
    // Record a recoverable reservation before writing the Wiki outside SQLite.
    let tx = authority::writer(conn).await?;
    if let Some(target) = target {
        room.folder_id = Some(target.register(&tx, web).await?);
    }
    authority::write_room(&tx, &room, "rebinding", None).await?;
    let reservation = authority::reserve_wiki_in(conn, &tx, room.clone())
        .await?
        .ok_or_else(|| command_error(DbError::RoomLockTimeout))?;
    tx.commit().await.map_err(DbError::from)?;
    let conn = conn.clone();
    tokio::spawn(async move {
        let preparing = room.clone();
        let setup = run_blocking(move || {
            setup_new_wiki(&dir, &parent, &leaf, &preparing, roots.as_deref())
        })
        .await;
        finish_room_creation(&conn, &data_dir, reservation, setup.is_ok()).await?;
        setup.map(|()| room)
    })
    .await
    .map_err(|error| AppCommandError::task_execution_failed(error.to_string()))?
}

async fn finish_room_creation(
    conn: &DatabaseConnection,
    data_dir: &Path,
    reservation: authority::WikiReservation,
    ready: bool,
) -> Result<(), AppCommandError> {
    let tx = authority::writer(conn).await?;
    tx.execute(authority::sql(
        "UPDATE group_chat_room_state SET lifecycle = ?, state_rev = state_rev + 1, deleted_at = ?
         WHERE room_id = ? AND lifecycle = 'rebinding' AND binding_rev = 0",
        [
            (if ready { "active" } else { "deleted" }).into(),
            (!ready).then(|| timestamp(Utc::now())).into(),
            reservation.room.id.clone().into(),
        ],
    ))
    .await
    .map_err(DbError::from)?;
    authority::bump_projection(&tx).await?;
    tx.commit().await.map_err(DbError::from)?;
    reservation.release().await?;
    authority::project_best_effort(conn, data_dir).await;
    Ok(())
}

async fn resume_room_creation(
    conn: &DatabaseConnection,
    data_dir: &Path,
    room_id: &str,
) -> Result<(), AppCommandError> {
    authority::reap_wiki_use(conn, room_id).await?;
    let tx = authority::writer(conn).await?;
    let state = authority::state_row(&tx, room_id).await?;
    if state.lifecycle != "rebinding" || state.binding_rev != 0 {
        return Ok(());
    }
    let room = authority::from_state(&tx, state).await?;
    let Some(reservation) = authority::reserve_wiki_in(conn, &tx, room.clone()).await? else {
        return Ok(());
    };
    tx.commit().await.map_err(DbError::from)?;
    let data = data_dir.to_owned();
    let setup = run_blocking(move || {
        let dir = rooms_dir(&data, true)?;
        let wiki = initialize_wiki(&dir, &room, None)?;
        ensure_wiki_file(&wiki, TASK_FILE, INITIAL_TASK)?;
        ensure_wiki_file(&wiki, INDEX_FILE, INITIAL_INDEX)?;
        Ok(())
    })
    .await;
    finish_room_creation(conn, data_dir, reservation, setup.is_ok()).await?;
    setup
}

pub(crate) async fn registered_workspace_paths(
    conn: &impl ConnectionTrait,
) -> Result<Vec<PathBuf>, AppCommandError> {
    let mut roots = folder_service::list_all_folder_details(conn)
        .await
        .map_err(command_error)?
        .into_iter()
        .map(|folder| PathBuf::from(folder.path))
        .collect::<Vec<_>>();
    roots.sort();
    roots.dedup();
    Ok(roots)
}

#[cfg(test)]
impl RoomPaths {
    fn resolve(
        folder: Option<&str>,
        workspace: Option<&str>,
        custom: Option<&str>,
    ) -> Result<Self, DbError> {
        let supplied_workspace = workspace
            .filter(|path| !path.trim().is_empty())
            .map(|path| canonical_workspace(Path::new(path)))
            .transpose()?;
        let registered_workspace = folder
            .map(|path| canonical_workspace(Path::new(path)))
            .transpose()?;
        if let (Some(registered), Some(supplied)) = (&registered_workspace, &supplied_workspace) {
            if registered != supplied {
                return Err(DbError::Validation(
                    "Workspace path does not match the registered project folder".into(),
                ));
            }
        }
        let workspace = registered_workspace.or(supplied_workspace);
        let custom_wiki_base = if workspace.is_none() {
            custom
                .filter(|path| !path.trim().is_empty())
                .map(|path| checked_custom_wiki_base(Path::new(path), false))
                .transpose()?
        } else {
            None
        };
        Ok(Self {
            workspace,
            custom_wiki_base,
        })
    }
}

#[cfg(test)]
fn create_room(
    data_dir: &Path,
    request: CreateGroupChatRoomRequest,
    paths: RoomPaths,
) -> Result<GroupChatRoom, DbError> {
    create_room_with_roots(data_dir, request, paths, None)
}

#[cfg(test)]
pub(crate) fn test_prompt_room(
    data_dir: &Path,
    folder_id: Option<i32>,
    workspace: Option<&Path>,
) -> GroupChatRoom {
    let mut request = tests::room_request("Group prompt", workspace);
    request.folder_id = folder_id;
    request.lead.agent_type = AgentType::Codex.as_wire().into_owned();
    let paths = RoomPaths::resolve(None, request.workspace_path.as_deref(), None).unwrap();
    create_room(data_dir, request, paths).unwrap()
}

#[cfg(test)]
fn create_room_with_roots(
    data_dir: &Path,
    request: CreateGroupChatRoomRequest,
    paths: RoomPaths,
    registered_roots: Option<&[PathBuf]>,
) -> Result<GroupChatRoom, DbError> {
    let (dir, parent, leaf, room) = prepare_room(data_dir, request, paths, registered_roots)?;
    setup_new_wiki(&dir, &parent, &leaf, &room, registered_roots)?;
    let _lock = lock_rooms(&dir)?;
    let mut rooms = authority::read_test_projection(&dir)?;
    rooms.push(room.clone());
    save_rooms(&dir, &rooms)?;
    Ok(room)
}

fn prepare_room(
    data_dir: &Path,
    request: CreateGroupChatRoomRequest,
    paths: RoomPaths,
    registered_roots: Option<&[PathBuf]>,
) -> Result<(PathBuf, PathBuf, String, GroupChatRoom), DbError> {
    let dir = rooms_dir(data_dir, true)?;
    let id = Uuid::new_v4().to_string();
    let external_base = paths
        .workspace
        .as_deref()
        .or(paths.custom_wiki_base.as_deref());
    if let Some(base) = external_base {
        ensure_wiki_access(&dir, base, registered_roots)?;
        if base
            .strip_prefix(&dir)
            .ok()
            .and_then(|relative| relative.iter().next())
            .and_then(|name| name.to_str())
            .is_some_and(|name| Uuid::parse_str(name).is_ok())
        {
            return Err(DbError::Validation(
                "External Wiki must be outside the app-owned directory of another group chat"
                    .into(),
            ));
        }
    }
    let timestamp = timestamp(Utc::now());
    let (parent, leaf, wiki_location) = if let Some(workspace) = &paths.workspace {
        if canonical_workspace(workspace)? != *workspace {
            return Err(DbError::Validation(
                "Project folder changed while creating the Wiki".into(),
            ));
        }
        (
            workspace.join(TEAM_WIKI_DIR),
            wiki_dir_name(&request.title, &id),
            GroupChatWikiLocation::ProjectTeamWiki,
        )
    } else if let Some(custom) = &paths.custom_wiki_base {
        if checked_custom_wiki_base(custom, false)? != *custom {
            return Err(DbError::Validation(
                "Custom Wiki path changed while creating the room".into(),
            ));
        }
        (
            custom.clone(),
            wiki_dir_name(&request.title, &id),
            GroupChatWikiLocation::CustomDir,
        )
    } else {
        (dir.clone(), id.clone(), GroupChatWikiLocation::Legacy)
    };
    let owned_dir = parent.join(&leaf);
    let wiki = if wiki_location == GroupChatWikiLocation::Legacy {
        owned_dir.join("collab")
    } else {
        owned_dir.clone()
    };
    let room = GroupChatRoom {
        id,
        title: request.title,
        mode: request.mode,
        lead: request.lead,
        members: request.members,
        folder_id: request.folder_id,
        workspace_path: paths.workspace.as_deref().map(wire_path).transpose()?,
        binding_rev: 0,
        wiki_workspace_path: None,
        collab_dir: wire_path(&wiki)?,
        wiki_location,
        collab_rules: request
            .collab_rules
            .filter(|rules| !rules.trim().is_empty()),
        max_rounds: request.max_rounds.unwrap_or(DEFAULT_ROUNDS).clamp(1, 8),
        blind_default: request.blind_default,
        single_exec_policy: request.single_exec_policy.unwrap_or_default(),
        workbuddy_team_id: request.workbuddy_team_id,
        conversation_id: None,
        deleting: false,
        delete_cleanup: None,
        created_at: timestamp.clone(),
        updated_at: timestamp,
    };

    Ok((dir, parent, leaf, room))
}

fn setup_new_wiki(
    dir: &Path,
    parent: &Path,
    leaf: &str,
    room: &GroupChatRoom,
    registered_roots: Option<&[PathBuf]>,
) -> Result<(), DbError> {
    let parent = match room.wiki_location {
        GroupChatWikiLocation::Legacy => parent.to_owned(),
        GroupChatWikiLocation::CustomDir => checked_custom_wiki_base(parent, true)?,
        GroupChatWikiLocation::ProjectTeamWiki => {
            let workspace = parent
                .parent()
                .ok_or_else(|| DbError::Validation("Missing Wiki workspace".into()))?;
            checked_dir(workspace, Path::new(TEAM_WIKI_DIR), true)?
        }
    };
    let _parent = guard_directory(&parent)?;
    let owned_dir = parent.join(leaf);
    fs::create_dir(&owned_dir)?;
    let result = (|| {
        let wiki = initialize_wiki(dir, room, registered_roots)?;
        ensure_wiki_file(&wiki, TASK_FILE, INITIAL_TASK)?;
        ensure_wiki_file(&wiki, INDEX_FILE, INITIAL_INDEX)?;
        Ok(())
    })();
    if result.is_err() {
        cleanup_owned_dir(&parent, Path::new(leaf), &room.id);
    }
    result
}

#[cfg(test)]
pub async fn update_room(
    data_dir: &Path,
    id: &str,
    request: UpdateGroupChatRoomRequest,
) -> Result<GroupChatRoom, AppCommandError> {
    if request.conversation_id.is_some() {
        return Err(AppCommandError::invalid_input(
            "Group chat conversationId is assigned by the server",
        ));
    }
    let (dir, room_lock) = lock_registered_room(data_dir, id).await?;
    let id = id.to_owned();
    with_registry(&dir, move |dir| {
        let _room_lock = room_lock;
        update_room_locked(dir, &id, request)
    })
    .await
}

#[cfg(test)]
fn update_room_locked(
    dir: &Path,
    id: &str,
    request: UpdateGroupChatRoomRequest,
) -> Result<GroupChatRoom, DbError> {
    let mut rooms = load_rooms(dir)?;
    let room = rooms
        .iter_mut()
        .find(|room| room.id == id)
        .ok_or_else(|| room_not_found(id))?;
    require_active(room)?;
    apply_room_update(room, request);
    let updated = room.clone();
    save_rooms(dir, &rooms)?;
    Ok(updated)
}

fn apply_room_update(room: &mut GroupChatRoom, request: UpdateGroupChatRoomRequest) {
    if let Some(title) = request.title {
        room.title = title;
    }
    if let Some(max_rounds) = request.max_rounds {
        room.max_rounds = max_rounds.clamp(1, 8);
    }
    if let Some(policy) = request.single_exec_policy {
        room.single_exec_policy = policy;
    }
    if let Some(lead) = request.lead {
        room.lead = lead;
    }
    if let Some(members) = request.members {
        room.members = members;
    }
    if let Some(rules) = request.collab_rules {
        room.collab_rules = (!rules.trim().is_empty()).then_some(rules);
    }
    if let Some(blind) = request.blind_default {
        room.blind_default = blind;
    }
    room.updated_at = timestamp(Utc::now());
}

fn validate_room_roster(room: &GroupChatRoom) -> Result<(), AppCommandError> {
    let mut member_ids = HashSet::new();
    if std::iter::once(&room.lead)
        .chain(&room.members)
        .any(|member| member.id.trim().is_empty() || !member_ids.insert(&member.id))
    {
        return Err(AppCommandError::invalid_input(
            "Group chat member ids must be unique and nonempty",
        ));
    }
    Ok(())
}

pub(crate) async fn update_room_authoritative(
    conn: &DatabaseConnection,
    data_dir: &Path,
    id: &str,
    request: UpdateGroupChatRoomRequest,
) -> Result<GroupChatRoom, AppCommandError> {
    if request.conversation_id.is_some() {
        return Err(AppCommandError::invalid_input(
            "Group chat conversationId is assigned by the server",
        ));
    }
    authority::ensure(conn, data_dir).await?;
    let tx = authority::writer(conn).await?;
    let mut room = authority::active_room(&tx, id).await?;
    let membership_changed = request.lead.as_ref().is_some_and(|lead| lead != &room.lead)
        || request
            .members
            .as_ref()
            .is_some_and(|members| members != &room.members);
    if membership_changed
        && room_run::open_run(&tx, id)
            .await
            .map_err(DbError::from)?
            .is_some()
    {
        return Err(binding::blocking_error(AppErrorCode::SessionBusy, &[], &[]));
    }
    let previous = room.clone();
    apply_room_update(&mut room, request);
    validate_room_roster(&room)?;
    for retired in std::iter::once(&previous.lead)
        .chain(&previous.members)
        .filter(|member| {
            !std::iter::once(&room.lead)
                .chain(&room.members)
                .any(|new| new.id == member.id && new.agent_type == member.agent_type)
        })
    {
        if let Some(binding) = authority::live_member(&tx, id, &retired.id).await? {
            authority::retire_binding(&tx, &binding, false).await?;
        }
    }
    authority::write_room(&tx, &room, "active", None).await?;
    authority::bump_projection(&tx).await?;
    let room = authority::room(&tx, id).await?;
    tx.commit().await.map_err(DbError::from)?;
    authority::project_best_effort(conn, data_dir).await;
    Ok(room)
}

/// Finish the binding even if a web client goes away during the request.
pub(crate) async fn ensure_group_chat_binding(
    conn: DatabaseConnection,
    emitter: EventEmitter,
    data_dir: PathBuf,
    room_id: String,
) -> Result<GroupChatBinding, AppCommandError> {
    authority::ensure(&conn, &data_dir).await?;
    let room = authority::active_room(&conn, &room_id).await?;
    let member = authority::open_member(&conn, &data_dir, &room, &room.lead).await?;
    let room = authority::active_room(&conn, &room_id).await?;
    let binding = existing_binding(&conn, &room, member.conversation_id)
        .await?
        .ok_or_else(|| command_error(DbError::GroupChatSessionChanged))?;
    if room.conversation_id != Some(member.conversation_id) {
        return Err(command_error(DbError::GroupChatSessionChanged));
    }
    emit_conversation_upsert(&emitter, &conn, member.conversation_id).await;
    Ok(binding)
}

pub(crate) async fn get_group_chat_binding(
    conn: DatabaseConnection,
    _emitter: EventEmitter,
    data_dir: PathBuf,
    room_id: String,
) -> Result<Option<GroupChatBinding>, AppCommandError> {
    authority::ensure(&conn, &data_dir).await?;
    let room = authority::active_room(&conn, &room_id).await?;
    match room.conversation_id {
        Some(id) => existing_binding(&conn, &room, id).await,
        None => Ok(None),
    }
}

#[cfg(test)]
async fn ensure_group_chat_binding_inner(
    conn: DatabaseConnection,
    emitter: EventEmitter,
    data_dir: PathBuf,
    room_id: String,
    existing_only: bool,
    save: fn(&Path, &[GroupChatRoom]) -> Result<(), DbError>,
) -> Result<Option<GroupChatBinding>, AppCommandError> {
    let (dir, _room_lock) = lock_registered_room(&data_dir, &room_id).await?;
    let mut room = read_room(&dir, &room_id).await?;
    require_active(&room).map_err(command_error)?;

    if let Some(conversation_id) = room.conversation_id {
        if let Some(binding) = existing_binding(&conn, &room, conversation_id).await? {
            return Ok(Some(binding));
        }
        reset_room_binding(&dir, &room.id, conversation_id).await?;
        room.conversation_id = None;
    }
    if existing_only {
        return Ok(None);
    }

    // A process can exit between the owned insert and the registry write.
    // Reuse that exact ownership evidence before creating another conversation.
    let mut unpublished = conversation::Entity::find()
        .filter(conversation::Column::GroupRoomId.eq(&room.id))
        .filter(conversation::Column::DeletedAt.is_null())
        .all(&conn)
        .await
        .map_err(DbError::from)?;
    if let Some(row) = unpublished.pop() {
        if !unpublished.is_empty() {
            return Err(command_error(DbError::GroupChatSessionChanged));
        }
        let binding = existing_binding(&conn, &room, row.id)
            .await?
            .ok_or_else(|| command_error(DbError::GroupChatSessionChanged))?;
        let room = persist_binding(dir, room_id, row.id, save).await?;
        emit_conversation_upsert(&emitter, &conn, row.id).await;
        return Ok(Some(GroupChatBinding { room, ..binding }));
    }
    let agent = AgentType::from_wire(&room.lead.agent_type)
        .ok_or_else(|| AppCommandError::invalid_input("Unknown group chat lead agent"))?;
    let title = Some(room.title.clone());
    let (conversation_id, folder_id, working_dir, scratch_dir) = if let Some(folder_id) =
        room.folder_id
    {
        let folder = folder_service::get_folder_by_id(&conn, folder_id)
            .await
            .map_err(command_error)?
            .ok_or_else(|| AppCommandError::not_found("Group chat project folder is missing"))?;
        if folder.kind != crate::db::entities::folder::FolderKind::Regular {
            return Err(AppCommandError::invalid_input(
                "Group chat project folder is not regular",
            ));
        }
        let cwd = room.workspace_path.as_deref().unwrap_or(&folder.path);
        admission::check_working_dir(&conn, &room, folder_id, Path::new(cwd)).await?;
        let branch = detect_git_branch(&folder.path).await;
        let row = conversation_service::create_group_owned(
            &conn,
            folder_id,
            agent,
            title,
            branch,
            ConversationKind::Regular,
            &room.id,
        )
        .await?;
        (
            row.id,
            folder_id,
            room.workspace_path.unwrap_or(folder.path),
            None,
        )
    } else {
        let created =
            create_group_chat_conversation_core(&conn, &data_dir, agent, title, &room.id).await?;
        let path = created.folder.path;
        (
            created.conversation_id,
            created.folder_id,
            path.clone(),
            Some(path),
        )
    };

    match persist_binding(dir, room_id.clone(), conversation_id, save).await {
        Ok(room) => {
            emit_conversation_upsert(&emitter, &conn, conversation_id).await;
            Ok(Some(GroupChatBinding {
                room,
                conversation_id,
                folder_id,
                working_dir,
                session_id: None,
                first_turn: true,
            }))
        }
        Err(error) => {
            if let Err(cleanup) = discard_unpublished_binding(
                &conn,
                &room_id,
                conversation_id,
                folder_id,
                scratch_dir,
            )
            .await
            {
                tracing::warn!(conversation_id, %cleanup, "Group chat binding compensation failed");
            }
            Err(error)
        }
    }
}

#[cfg(test)]
async fn persist_binding(
    dir: PathBuf,
    room_id: String,
    conversation_id: i32,
    save: fn(&Path, &[GroupChatRoom]) -> Result<(), DbError>,
) -> Result<GroupChatRoom, AppCommandError> {
    // The caller holds .room. Other rooms can still change during DB work.
    with_registry(&dir, move |dir| {
        let mut rooms = load_rooms(dir)?;
        let room = rooms
            .iter_mut()
            .find(|room| room.id == room_id)
            .ok_or_else(|| room_not_found(&room_id))?;
        require_active(room)?;
        if room.conversation_id.is_some() {
            return Err(DbError::GroupChatSessionChanged);
        }
        room.conversation_id = Some(conversation_id);
        room.updated_at = timestamp(Utc::now());
        let room = room.clone();
        save(dir, &rooms)?;
        Ok(room)
    })
    .await
}

async fn existing_binding(
    conn: &DatabaseConnection,
    room: &GroupChatRoom,
    conversation_id: i32,
) -> Result<Option<GroupChatBinding>, AppCommandError> {
    let Some(conversation) = conversation::Entity::find_by_id(conversation_id)
        .filter(conversation::Column::DeletedAt.is_null())
        .one(conn)
        .await
        .map_err(DbError::from)?
    else {
        return Ok(None);
    };
    if conversation
        .group_room_id
        .as_deref()
        .is_some_and(|owner| owner != room.id)
    {
        return Err(command_error(DbError::GroupChatSessionChanged));
    }
    let folder_id = conversation.folder_id;
    let folder = folder_service::get_folder_by_id(conn, folder_id)
        .await
        .map_err(command_error)?
        .ok_or_else(|| AppCommandError::not_found("Group chat working directory is missing"))?;
    Ok(Some(GroupChatBinding {
        working_dir: if room.folder_id == Some(folder_id) {
            room.workspace_path.clone().unwrap_or(folder.path)
        } else {
            folder.path
        },
        room: room.clone(),
        conversation_id,
        folder_id,
        session_id: conversation.external_id,
        first_turn: conversation.message_count == 0,
    }))
}

#[cfg(test)]
async fn reset_room_binding(dir: &Path, id: &str, deleted_id: i32) -> Result<(), AppCommandError> {
    let id = id.to_owned();
    with_registry(dir, move |dir| {
        let mut rooms = load_rooms(dir)?;
        if let Some(room) = rooms.iter_mut().find(|room| {
            room.id == id && !room.deleting && room.conversation_id == Some(deleted_id)
        }) {
            room.conversation_id = None;
            room.updated_at = timestamp(Utc::now());
            save_rooms(dir, &rooms)?;
        }
        Ok(())
    })
    .await
}

/// Two fresh windows can open separate agent sessions before either sends.
/// Only the first session may claim the room's conversation; the usual
/// conversation re-pointing path would preserve the old session in a new row.
pub(crate) async fn claim_agent_session(
    conn: &DatabaseConnection,
    conversation_id: i32,
    folder_id: i32,
    agent_type: AgentType,
    session_id: &str,
) -> Result<bool, DbError> {
    use crate::db::entities::conversation::{Column, Entity};
    use sea_orm::{sea_query::Expr, ColumnTrait, Condition, EntityTrait, QueryFilter};

    let continues = crate::acp::continued_session_ids(agent_type, session_id);
    let result = Entity::update_many()
        .col_expr(
            Column::ExternalId,
            sea_orm::sea_query::Expr::value(session_id).into(),
        )
        .filter(Column::Id.eq(conversation_id))
        .filter(Column::FolderId.eq(folder_id))
        .filter(Column::AgentType.eq(agent_type.as_wire().into_owned()))
        .filter(Column::DeletedAt.is_null())
        .filter(Expr::cust(
            "EXISTS (SELECT 1 FROM room_member_session AS binding
             JOIN group_chat_room_state AS state ON state.room_id = binding.room_id
             WHERE binding.conversation_id = conversation.id
                 AND binding.room_id = conversation.group_room_id
                 AND binding.ownership = 'owned' AND binding.retired_at IS NULL
                 AND state.lifecycle = 'active')",
        ))
        .filter(
            Condition::any()
                .add(Column::ExternalId.is_null())
                .add(Column::ExternalId.eq(session_id))
                .add(Column::ExternalId.is_in(continues)),
        )
        .exec(conn)
        .await?;
    Ok(result.rows_affected == 1)
}

#[cfg(test)]
async fn discard_unpublished_binding(
    conn: &DatabaseConnection,
    room_id: &str,
    conversation_id: i32,
    folder_id: i32,
    scratch_dir: Option<String>,
) -> Result<(), AppCommandError> {
    let tx = conn
        .begin()
        .await
        .map_err(DbError::from)
        .map_err(command_error)?;
    let deleted = tx
        .execute(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "DELETE FROM conversation WHERE id = ? AND folder_id = ? AND group_room_id = ?
             AND message_count = 0 AND external_id IS NULL AND deleted_at IS NULL
             AND updated_at = created_at AND pinned_at IS NULL
             AND NOT EXISTS (SELECT 1 FROM conversation WHERE parent_id = ?)
             AND NOT EXISTS (SELECT 1 FROM opened_tab WHERE conversation_id = ?)",
            [
                conversation_id.into(),
                folder_id.into(),
                room_id.into(),
                conversation_id.into(),
                conversation_id.into(),
            ],
        ))
        .await
        .map_err(DbError::from)
        .map_err(command_error)?;
    let mut empty_dir = None;
    if let Some(path) = scratch_dir.filter(|_| deleted.rows_affected() == 1) {
        let removed = tx
            .execute(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "DELETE FROM folder WHERE id = ? AND path = ? AND kind = 'chat'
                 AND NOT EXISTS (SELECT 1 FROM conversation WHERE folder_id = ? OR origin_cwd = ?)",
                [
                    folder_id.into(),
                    path.clone().into(),
                    folder_id.into(),
                    path.clone().into(),
                ],
            ))
            .await
            .map_err(DbError::from)
            .map_err(command_error)?;
        if removed.rows_affected() == 1 {
            empty_dir = Some(path);
        }
    }
    tx.commit()
        .await
        .map_err(DbError::from)
        .map_err(command_error)?;
    if let Some(path) = empty_dir {
        run_blocking(move || {
            // remove_dir is intentionally non-recursive, even if another
            // process wrote into the fresh scratch directory in the meantime.
            match fs::remove_dir(path) {
                Ok(()) => Ok(()),
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty
                    ) =>
                {
                    Ok(())
                }
                Err(error) => Err(error.into()),
            }
        })
        .await?;
    }
    Ok(())
}

#[cfg(test)]
pub fn sync_task(
    data_dir: &Path,
    request: SyncGroupTaskRequest,
) -> Result<SyncGroupTaskResponse, DbError> {
    sync_task_with_roots(data_dir, request, None)
}

#[cfg(test)]
pub(crate) fn sync_task_with_roots(
    data_dir: &Path,
    request: SyncGroupTaskRequest,
    registered_roots: Option<&[PathBuf]>,
) -> Result<SyncGroupTaskResponse, DbError> {
    let dir = existing_rooms_dir(data_dir, &request.room_id)?;
    let room_lock = open_registered_room_lock(&dir, &request.room_id)?;
    try_lock_bounded(&room_lock)?;
    let room = find_room(&dir, &request.room_id)?;
    require_active(&room)?;
    sync_room_task(&dir, &room, &request.user_query, registered_roots)
}

fn sync_room_task(
    dir: &Path,
    room: &GroupChatRoom,
    query: &str,
    registered_roots: Option<&[PathBuf]>,
) -> Result<SyncGroupTaskResponse, DbError> {
    let wiki = initialize_wiki(dir, room, registered_roots)?;
    let index = ensure_wiki_file(&wiki, INDEX_FILE, INITIAL_INDEX)?;
    let task = wiki.join(TASK_FILE);
    let content = task_markdown(query);
    atomic_write(&task, content.as_bytes())?;
    Ok(SyncGroupTaskResponse {
        room_id: room.id.clone(),
        collab_dir: room.collab_dir.clone(),
        task_path: wire_path(&task)?,
        index_path: wire_path(&index)?,
    })
}

pub(crate) async fn sync_task_core(
    conn: &DatabaseConnection,
    data_dir: &Path,
    request: SyncGroupTaskRequest,
    roots: Option<Vec<PathBuf>>,
) -> Result<SyncGroupTaskResponse, AppCommandError> {
    let id = request.room_id;
    with_wiki_core(conn, data_dir, &id, false, move |dir, room| {
        sync_room_task(dir, room, &request.user_query, roots.as_deref())
    })
    .await
}

async fn with_wiki_core<T: Send + 'static>(
    conn: &DatabaseConnection,
    data_dir: &Path,
    room_id: &str,
    public_read: bool,
    operation: impl FnOnce(&Path, &GroupChatRoom) -> Result<T, DbError> + Send + 'static,
) -> Result<T, AppCommandError> {
    let conn = conn.clone();
    let data_dir = data_dir.to_owned();
    let room_id = room_id.to_owned();
    tokio::spawn(async move {
        if public_read {
            timeline::require_public_room_reads(&conn, &room_id).await?;
        }
        let reservation = authority::reserve_wiki(&conn, &data_dir, &room_id).await?;
        if public_read {
            timeline::require_public_room_reads(&conn, &room_id).await?;
        }
        let room = reservation.room.clone();
        let result = run_blocking(move || {
            let dir = rooms_dir(&data_dir, false)?;
            operation(&dir, &room)
        })
        .await;
        reservation.release().await?;
        if public_read {
            timeline::require_public_room_reads(&conn, &room_id).await?;
        }
        result
    })
    .await
    .map_err(|error| AppCommandError::task_execution_failed(error.to_string()))?
}

pub(crate) async fn list_wiki_entries_core(
    conn: &DatabaseConnection,
    data_dir: &Path,
    room_id: &str,
    roots: Option<Vec<PathBuf>>,
) -> Result<Vec<CollabWikiEntry>, AppCommandError> {
    with_wiki_core(conn, data_dir, room_id, true, move |dir, room| {
        scan_wiki_entries(room_wiki_dir(dir, room, false, roots.as_deref())?)
    })
    .await
}

#[cfg(test)]
pub fn list_wiki_entries(data_dir: &Path, room_id: &str) -> Result<Vec<CollabWikiEntry>, DbError> {
    list_wiki_entries_with_roots(data_dir, room_id, None)
}

#[cfg(test)]
pub(crate) fn list_wiki_entries_with_roots(
    data_dir: &Path,
    room_id: &str,
    registered_roots: Option<&[PathBuf]>,
) -> Result<Vec<CollabWikiEntry>, DbError> {
    list_wiki_entries_using(data_dir, room_id, registered_roots, scan_wiki_entries)
}

#[cfg(test)]
fn list_wiki_entries_using(
    data_dir: &Path,
    room_id: &str,
    registered_roots: Option<&[PathBuf]>,
    scan: impl FnOnce(PathBuf) -> Result<Vec<CollabWikiEntry>, DbError>,
) -> Result<Vec<CollabWikiEntry>, DbError> {
    let dir = existing_rooms_dir(data_dir, room_id)?;
    let room_lock = open_registered_room_lock(&dir, room_id)?;
    try_lock_shared_bounded(&room_lock)?;
    let room = find_room(&dir, room_id)?;
    require_active(&room)?;
    let root = room_wiki_dir(&dir, &room, false, registered_roots)?;
    scan(root)
}

fn scan_wiki_entries(root: PathBuf) -> Result<Vec<CollabWikiEntry>, DbError> {
    let mut pending = vec![(root.clone(), String::new())];
    let mut entries = Vec::new();
    while let Some((directory, prefix)) = pending.pop() {
        let _directory = match guard_directory(&directory) {
            Ok(guard) => guard,
            Err(DbError::Validation(_)) if !prefix.is_empty() => continue,
            Err(DbError::Io(error))
                if !prefix.is_empty() && error.kind() == ErrorKind::NotFound =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        for entry in fs::read_dir(&directory)? {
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

#[cfg(test)]
pub fn read_wiki_file(
    data_dir: &Path,
    room_id: &str,
    relative_path: &str,
) -> Result<CollabWikiFilePreview, DbError> {
    read_wiki_file_with_roots(data_dir, room_id, relative_path, None)
}

#[cfg(test)]
pub(crate) fn read_wiki_file_with_roots(
    data_dir: &Path,
    room_id: &str,
    relative_path: &str,
    registered_roots: Option<&[PathBuf]>,
) -> Result<CollabWikiFilePreview, DbError> {
    let relative = safe_relative(relative_path)?;
    let dir = existing_rooms_dir(data_dir, room_id)?;
    let room_lock = open_registered_room_lock(&dir, room_id)?;
    try_lock_shared_bounded(&room_lock)?;
    let room = find_room(&dir, room_id)?;
    require_active(&room)?;
    let root = room_wiki_dir(&dir, &room, false, registered_roots)?;
    read_wiki_preview(&root, &relative)
}

pub(crate) async fn read_wiki_file_core(
    conn: &DatabaseConnection,
    data_dir: &Path,
    room_id: &str,
    relative_path: &str,
    roots: Option<Vec<PathBuf>>,
) -> Result<CollabWikiFilePreview, AppCommandError> {
    let relative = safe_relative(relative_path).map_err(command_error)?;
    with_wiki_core(conn, data_dir, room_id, true, move |dir, room| {
        let root = room_wiki_dir(dir, room, false, roots.as_deref())?;
        read_wiki_preview(&root, &relative)
    })
    .await
}

fn read_wiki_preview(root: &Path, relative: &Path) -> Result<CollabWikiFilePreview, DbError> {
    let (path, file) = open_checked_file(root, relative)?;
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

fn task_markdown(query: &str) -> String {
    format!(
        "# 任务\n\n更新时间：{}\n\n## 原始需求\n\n{query}",
        timestamp(Utc::now())
    )
}

fn lock_rooms(dir: &Path) -> Result<File, DbError> {
    let file = open_lock_file(&dir.join(".rooms.lock"))?;
    try_lock_bounded(&file)?;
    Ok(file)
}

// Wiki/task and send-receipt changes share a room lock, including across
// runtimes. When both locks are needed, acquire the room lock first. Hold
// .rooms.lock only to read or replace the room registry.
#[cfg(test)]
fn room_lock_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!(".room-{}.lock", room_key(id)))
}

const ROOM_LOCK_WAIT: Duration = Duration::from_secs(5);
const ROOM_LOCK_POLL_INTERVAL: Duration = Duration::from_millis(20);

fn try_lock_bounded(file: &File) -> Result<(), DbError> {
    wait_for_lock_sync(|| file.try_lock())
}

#[cfg(test)]
fn try_lock_shared_bounded(file: &File) -> Result<(), DbError> {
    wait_for_lock_sync(|| file.try_lock_shared())
}

fn wait_for_lock_sync(
    try_lock: impl Fn() -> Result<(), std::fs::TryLockError>,
) -> Result<(), DbError> {
    let deadline = std::time::Instant::now() + ROOM_LOCK_WAIT;
    loop {
        match try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) => {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    return Err(DbError::RoomLockTimeout);
                }
                std::thread::sleep(remaining.min(ROOM_LOCK_POLL_INTERVAL));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

#[cfg(test)]
async fn wait_for_lock(file: File, timeout: Duration) -> Result<File, DbError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(DbError::RoomLockTimeout);
                }
                tokio::time::sleep(ROOM_LOCK_POLL_INTERVAL).await;
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

#[cfg(test)]
async fn lock_registered_room(
    data_dir: &Path,
    id: &str,
) -> Result<(PathBuf, File), AppCommandError> {
    let (dir, file) = open_registered_room_for_mutation(data_dir, id).await?;
    let lock = wait_for_lock(file, ROOM_LOCK_WAIT)
        .await
        .map_err(command_error)?;
    Ok((dir, lock))
}

#[cfg(test)]
async fn open_registered_room_for_mutation(
    data_dir: &Path,
    id: &str,
) -> Result<(PathBuf, File), AppCommandError> {
    let data_dir = data_dir.to_owned();
    let room_id = id.to_owned();
    let dir = run_blocking(move || existing_rooms_dir(&data_dir, &room_id)).await?;
    let file = open_room_for_mutation(&dir, id).await?;
    Ok((dir, file))
}

#[cfg(test)]
async fn with_registry<T: Send + 'static>(
    dir: &Path,
    operation: impl FnOnce(&Path) -> Result<T, DbError> + Send + 'static,
) -> Result<T, AppCommandError> {
    let path = dir.join(".rooms.lock");
    let file = run_blocking(move || open_lock_file(&path)).await?;
    let lock = wait_for_lock(file, ROOM_LOCK_WAIT)
        .await
        .map_err(command_error)?;
    let dir = dir.to_owned();
    run_blocking(move || {
        let _lock = lock;
        operation(&dir)
    })
    .await
}

#[cfg(test)]
async fn open_room_for_mutation(dir: &Path, id: &str) -> Result<File, AppCommandError> {
    let path = room_lock_path(dir, id);
    let check = path.clone();
    let exists = run_blocking(move || Ok(missing(fs::symlink_metadata(check))?.is_some())).await?;
    // A legacy room may predate this lock file. Unknown IDs never allocate it.
    if !exists {
        read_room(dir, id).await?;
    }
    run_blocking(move || open_lock_file(&path)).await
}

#[cfg(test)]
async fn read_room(dir: &Path, id: &str) -> Result<GroupChatRoom, AppCommandError> {
    let id = id.to_owned();
    with_registry(dir, move |dir| {
        authority::read_test_projection(dir)?
            .into_iter()
            .find(|room| room.id == id)
            .ok_or_else(|| room_not_found(&id))
    })
    .await
}

#[cfg(test)]
pub(crate) async fn lock_delegation_room(
    data_dir: &Path,
    room_id: &str,
) -> Result<File, AppCommandError> {
    let (dir, file) = open_delegation_room_lock(data_dir, room_id).await?;
    let lock = wait_for_lock(file, ROOM_LOCK_WAIT)
        .await
        .map_err(command_error)?;
    locked_delegation_room_wiki(&dir, room_id).await?;
    Ok(lock)
}

fn delegation_room_gone(error: AppCommandError) -> AppCommandError {
    if matches!(error.code, AppErrorCode::NotFound) {
        command_error(DbError::RoomDeleting)
    } else {
        error
    }
}

#[cfg(test)]
pub(crate) async fn open_delegation_room_lock(
    data_dir: &Path,
    room_id: &str,
) -> Result<(PathBuf, File), AppCommandError> {
    open_registered_room_for_mutation(data_dir, room_id)
        .await
        .map_err(delegation_room_gone)
}

#[cfg(test)]
pub(crate) async fn locked_delegation_room_wiki(
    dir: &Path,
    room_id: &str,
) -> Result<PathBuf, AppCommandError> {
    let room = read_room(dir, room_id)
        .await
        .map_err(delegation_room_gone)?;
    require_active(&room)?;
    Ok(PathBuf::from(room.collab_dir))
}

pub(crate) async fn delegation_workspace_wiki(
    conn: &DatabaseConnection,
    data_dir: &Path,
    room_id: &str,
) -> Result<PathBuf, AppCommandError> {
    with_wiki_core(conn, data_dir, room_id, false, |dir, room| {
        room_wiki_dir(dir, room, false, None)
    })
    .await
    .map_err(delegation_room_gone)
}

pub(crate) async fn authorize_room(
    conn: &impl ConnectionTrait,
    room_id: &str,
) -> Result<GroupChatRoom, AppCommandError> {
    authority::active_room(conn, room_id)
        .await
        .map_err(delegation_room_gone)
}

#[cfg(test)]
fn require_active(room: &GroupChatRoom) -> Result<(), DbError> {
    if room.deleting {
        return Err(DbError::RoomDeleting);
    }
    Ok(())
}

async fn verify_live_binding(
    conn: &impl ConnectionTrait,
    room_id: &str,
    id: i32,
    require_ownership: bool,
) -> Result<conversation::Model, AppCommandError> {
    let row = conversation::Entity::find_by_id(id)
        .filter(conversation::Column::DeletedAt.is_null())
        .one(conn)
        .await
        .map_err(DbError::from)?;
    row.filter(|row| match row.group_room_id.as_deref() {
        Some(owner) => owner == room_id,
        None => !require_ownership,
    })
    .ok_or_else(|| command_error(DbError::GroupChatSessionChanged))
}

#[cfg(test)]
fn open_registered_room_lock(dir: &Path, id: &str) -> Result<File, DbError> {
    let path = room_lock_path(dir, id);
    // Existing rooms from earlier versions may not have a lock file yet.
    // Unrecognized IDs must not allocate files in the data directory.
    if missing(fs::symlink_metadata(&path))?.is_none() {
        find_room(dir, id)?;
    }
    open_lock_file(&path)
}

#[cfg(test)]
fn lock_room(dir: &Path, id: &str) -> Result<File, DbError> {
    let file = open_lock_file(&room_lock_path(dir, id))?;
    try_lock_bounded(&file)?;
    Ok(file)
}

// Desktop and a separately launched server can share the same data directory.
fn open_lock_file(path: &Path) -> Result<File, DbError> {
    open_fs_lock(path, true)
}

fn open_fs_lock(path: &Path, create: bool) -> Result<File, DbError> {
    let _parent = guard_parent(path)?;
    ensure_regular_file_or_missing(path)?;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(create)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_link(&meta) {
        return Err(DbError::Validation("Expected a regular lock file".into()));
    }
    Ok(file)
}

fn room_key(id: &str) -> String {
    format!("{:x}", Sha256::digest(id.as_bytes()))
}

fn rooms_dir(data_dir: &Path, create: bool) -> Result<PathBuf, DbError> {
    if create {
        fs::create_dir_all(data_dir)?;
    }
    checked_dir(&data_dir.canonicalize()?, Path::new("group-chats"), create)
}

fn stage_room_workspace(data_dir: &Path, room_id: &str) -> Result<String, DbError> {
    let root = rooms_dir(data_dir, true)?;
    let relative = single_component(room_id)?
        .join("workspaces")
        .join(uuid::Uuid::new_v4().simple().to_string());
    wire_path(&checked_dir(&root, &relative, true)?)
}

pub(crate) fn restored_room_workspace(
    data_dir: &Path,
    room_id: &str,
    saved_path: &str,
) -> Result<Option<String>, DbError> {
    let normalized = saved_path.replace('\\', "/");
    let parts: Vec<_> = normalized.rsplitn(5, '/').collect();
    let [id, "workspaces", saved_room, "group-chats", _] = parts.as_slice() else {
        return Ok(None);
    };
    if *saved_room != room_id || id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let root = rooms_dir(data_dir, true)?;
    let relative = single_component(room_id)?.join("workspaces").join(id);
    Ok(Some(wire_path(&checked_dir(&root, &relative, true)?)?))
}

fn existing_rooms_dir(data_dir: &Path, id: &str) -> Result<PathBuf, DbError> {
    missing(rooms_dir(data_dir, false))?.ok_or_else(|| room_not_found(id))
}

#[cfg(test)]
fn find_room(dir: &Path, id: &str) -> Result<GroupChatRoom, DbError> {
    let _lock = lock_rooms(dir)?;
    authority::read_test_projection(dir)?
        .into_iter()
        .find(|room| room.id == id)
        .ok_or_else(|| room_not_found(id))
}

fn room_not_found(id: &str) -> DbError {
    DbError::NotFound(format!("Group chat room {id} does not exist"))
}

fn load_rooms(dir: &Path) -> Result<Vec<GroupChatRoom>, DbError> {
    let Some((_, file)) = missing(open_checked_file(dir, Path::new("rooms.json")))? else {
        return Ok(Vec::new());
    };
    Ok(serde_json::from_reader(file).map_err(io::Error::from)?)
}

#[cfg(test)]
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

fn internal_legacy_room_dir(dir: &Path, room: &GroupChatRoom) -> Option<PathBuf> {
    if room.wiki_location != GroupChatWikiLocation::Legacy {
        return None;
    }
    let id = single_component(&room.id).ok()?;
    (simplify_verbatim_path(&dir.join(&id).join("collab")) == Path::new(&room.collab_dir))
        .then_some(id)
}

fn validate_absolute_path(path: &Path) -> Result<(), DbError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(DbError::Validation(
            "Wiki paths must be absolute and contain no '..'".into(),
        ));
    }
    #[cfg(windows)]
    for component in path.components() {
        use std::path::Prefix;
        match component {
            Component::Prefix(prefix)
                if matches!(prefix.kind(), Prefix::DeviceNS(_) | Prefix::Verbatim(_)) =>
            {
                return Err(DbError::Validation(
                    "Expected a filesystem path for the Wiki".into(),
                ));
            }
            Component::Normal(name) if name.to_string_lossy().contains(':') => {
                return Err(DbError::Validation(
                    "Expected a directory path for the Wiki".into(),
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

fn canonical_workspace(path: &Path) -> Result<PathBuf, DbError> {
    validate_absolute_path(path)?;
    let workspace = missing(path.canonicalize())?.filter(|path| path.is_dir());
    workspace.ok_or_else(|| {
        DbError::Validation("Project workspace must be an existing directory".into())
    })
}

/// Check each existing component of the supplied path before canonicalizing
/// it. For an absent tail, only create descendants of that verified ancestor.
fn checked_custom_wiki_base(path: &Path, create: bool) -> Result<PathBuf, DbError> {
    validate_absolute_path(path)?;
    let mut ancestors: Vec<&Path> = path.ancestors().take_while(|p| p.is_absolute()).collect();
    while let Some(ancestor) = ancestors.pop() {
        match missing(fs::symlink_metadata(ancestor))? {
            Some(meta) if meta.is_dir() && !is_link(&meta) => {}
            Some(_) => {
                return Err(DbError::Validation(
                    "Custom Wiki path must contain only real directories".into(),
                ))
            }
            None => {
                let parent = ancestor
                    .parent()
                    .filter(|p| p.is_absolute())
                    .ok_or_else(|| {
                        DbError::Validation("Custom Wiki path has no existing root".into())
                    })?;
                let relative = path
                    .strip_prefix(parent)
                    .expect("parent came from the path ancestors");
                let root = parent.canonicalize()?;
                if !create {
                    return Ok(root.join(relative));
                }
                if root != parent {
                    return Err(DbError::Validation("Custom Wiki base changed".into()));
                }
                return checked_dir(&root, relative, true);
            }
        }
    }
    let resolved = path.canonicalize()?;
    if create && resolved != path {
        return Err(DbError::Validation("Custom Wiki base changed".into()));
    }
    Ok(resolved)
}

fn wiki_dir_name(title: &str, id: &str) -> String {
    let slug: String = title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .chars()
        .take(48)
        .collect();
    let slug = slug.trim_end_matches('-');
    let name = if slug.is_empty() { "room" } else { slug };
    format!("{name}-{}", &id[..8])
}

fn recorded_wiki_leaf(collab: &Path, id: &str) -> Result<PathBuf, DbError> {
    let short_id = id
        .get(..8)
        .ok_or_else(|| DbError::Validation("Invalid room ID".into()))?;
    let leaf = collab
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| {
            name.strip_suffix(short_id)
                .is_some_and(|prefix| prefix.ends_with('-'))
        })
        .ok_or_else(|| {
            DbError::Validation("Wiki directory name does not match the room ID".into())
        })?;
    single_component(leaf)
}

pub(crate) fn normalized_existing_prefix(path: &Path) -> Result<PathBuf, DbError> {
    validate_absolute_path(path)?;
    for ancestor in path.ancestors().take_while(|part| part.is_absolute()) {
        if let Some(resolved) = missing(ancestor.canonicalize())? {
            return Ok(resolved.join(path.strip_prefix(ancestor).expect("path ancestor")));
        }
    }
    Err(DbError::Validation("Wiki path has no existing root".into()))
}

fn ensure_wiki_access(
    rooms_dir: &Path,
    target: &Path,
    registered_roots: Option<&[PathBuf]>,
) -> Result<(), DbError> {
    let Some(registered_roots) = registered_roots else {
        return Ok(());
    };
    if rooms_dir
        .parent()
        .is_some_and(|data| target.starts_with(data))
        || registered_roots
            .iter()
            .any(|root| normalized_existing_prefix(root).is_ok_and(|root| target.starts_with(root)))
    {
        return Ok(());
    }
    Err(DbError::Validation(
        "Path is outside Codeg data and registered workspaces".into(),
    ))
}

fn room_wiki_dir(
    dir: &Path,
    room: &GroupChatRoom,
    create: bool,
    registered_roots: Option<&[PathBuf]>,
) -> Result<PathBuf, DbError> {
    let id = single_component(&room.id)?;
    let recorded = Path::new(&room.collab_dir);
    let internal = id.join("collab");
    let workspace = || {
        room.wiki_workspace_path
            .as_deref()
            .or(room.workspace_path.as_deref())
            .ok_or_else(|| DbError::Validation("Project Wiki is missing its workspace".into()))
            .and_then(|path| canonical_workspace(Path::new(path)))
    };
    let (root, relative) = match room.wiki_location {
        GroupChatWikiLocation::ProjectTeamWiki => (
            workspace()?,
            Path::new(TEAM_WIKI_DIR).join(recorded_wiki_leaf(recorded, &room.id)?),
        ),
        GroupChatWikiLocation::CustomDir => {
            let leaf = recorded_wiki_leaf(recorded, &room.id)?;
            let base = recorded
                .parent()
                .ok_or_else(|| DbError::Validation("Custom Wiki has no parent".into()))?;
            let root = checked_custom_wiki_base(base, false)?;
            if simplify_verbatim_path(&root) != base {
                return Err(DbError::Validation("Custom Wiki base changed".into()));
            }
            (root, leaf)
        }
        GroupChatWikiLocation::Legacy
            if simplify_verbatim_path(&dir.join(&internal)) == recorded =>
        {
            (dir.to_owned(), internal)
        }
        GroupChatWikiLocation::Legacy => {
            (workspace()?, Path::new(".codeg").join("collab").join(id))
        }
    };
    let expected = root.join(&relative);
    if simplify_verbatim_path(&expected) != recorded {
        return Err(DbError::Validation(
            "Wiki path does not match the room's collaboration directory".into(),
        ));
    }
    ensure_wiki_access(dir, &expected, registered_roots)?;
    if create && room.wiki_location == GroupChatWikiLocation::CustomDir {
        checked_custom_wiki_base(&root, true)?;
    }
    checked_dir(&root, &relative, create)
}

fn initialize_wiki(
    dir: &Path,
    room: &GroupChatRoom,
    registered_roots: Option<&[PathBuf]>,
) -> Result<PathBuf, DbError> {
    let wiki = room_wiki_dir(dir, room, true, registered_roots)?;
    checked_dir(&wiki, Path::new("artifacts"), true)?;
    checked_dir(&wiki, Path::new("outputs"), true)?;
    Ok(wiki)
}

fn cleanup_owned_dir(root: &Path, relative: &Path, room_id: &str) {
    let result = (|| {
        let _parent = guard_directory(root)?;
        let path = checked_dir(root, relative, false)?;
        fs::remove_dir_all(path).map_err(DbError::from)
    })();
    if let Err(error) = missing(result) {
        tracing::warn!(%room_id, %error, "Could not clean up group chat directory");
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

fn checked_entry(path: &Path) -> Result<(PathBuf, Metadata), DbError> {
    let meta = fs::symlink_metadata(path)?;
    if is_link(&meta) {
        return Err(DbError::Validation(
            "Symbolic links are not allowed here".into(),
        ));
    }
    Ok((path.canonicalize()?, meta))
}

fn check_canonical_directory(path: &Path) -> Result<(), DbError> {
    let (resolved, meta) = checked_entry(path)?;
    if resolved != path {
        return Err(DbError::Validation(
            "Path no longer matches its canonical location".into(),
        ));
    }
    if !meta.is_dir() {
        return Err(DbError::Validation("Expected a directory".into()));
    }
    Ok(())
}

fn checked_child_entry(path: &Path) -> Result<(PathBuf, Metadata), DbError> {
    let (resolved, meta) = checked_entry(path)?;
    if resolved.parent() != path.parent() {
        return Err(DbError::Validation(
            "Path escapes its parent directory".into(),
        ));
    }
    Ok((resolved, meta))
}

struct DirectoryGuard {
    #[cfg(windows)]
    _ancestors: Vec<File>,
}

fn guard_directory(path: &Path) -> Result<DirectoryGuard, DbError> {
    validate_absolute_path(path)?;
    #[cfg(windows)]
    let ancestors = {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
        };

        // Prevent a directory from being moved or replaced while using its path.
        let mut paths: Vec<_> = path.ancestors().take_while(|p| p.is_absolute()).collect();
        let mut handles = Vec::with_capacity(paths.len());
        while let Some(ancestor) = paths.pop() {
            let handle = File::options()
                .access_mode(FILE_TRAVERSE | FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(ancestor)?;
            let meta = handle.metadata()?;
            if !meta.is_dir() || is_link(&meta) {
                return Err(DbError::Validation("Expected a real directory".into()));
            }
            handles.push(handle);
        }
        handles
    };
    check_canonical_directory(path)?;
    Ok(DirectoryGuard {
        #[cfg(windows)]
        _ancestors: ancestors,
    })
}

// `root` is an expected canonical directory, and `relative` is confined to it.
fn checked_child(
    root: &Path,
    relative: &Path,
    create_dirs: bool,
) -> Result<(PathBuf, Metadata), DbError> {
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(DbError::Validation("Expected a child path".into()));
    }
    check_canonical_directory(root)?;
    let mut path = root.to_path_buf();
    let mut metadata = None;
    let mut components = relative.iter().peekable();
    while let Some(component) = components.next() {
        let child = path.join(component);
        let (resolved, meta) = if create_dirs {
            let _parent = guard_directory(&path)?;
            match missing(checked_child_entry(&child))? {
                Some(meta) => meta,
                None => {
                    match fs::create_dir(&child) {
                        Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                            return Err(error.into());
                        }
                        _ => {}
                    }
                    checked_child_entry(&child)?
                }
            }
        } else {
            checked_child_entry(&child)?
        };
        if (create_dirs || components.peek().is_some()) && !meta.is_dir() {
            return Err(DbError::Validation("Expected a directory".into()));
        }
        path = resolved;
        metadata = Some(meta);
    }
    let meta = metadata.ok_or_else(|| DbError::Validation("Expected a child path".into()))?;
    Ok((path, meta))
}

pub(crate) fn checked_dir(root: &Path, relative: &Path, create: bool) -> Result<PathBuf, DbError> {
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

fn guard_parent(path: &Path) -> Result<DirectoryGuard, DbError> {
    let parent = path
        .parent()
        .ok_or_else(|| DbError::Validation("Expected a parent directory".into()))?;
    guard_directory(parent)
}

fn open_checked_file(root: &Path, relative: &Path) -> Result<(PathBuf, File), DbError> {
    let path = checked_file(root, relative)?;
    let _parent = guard_parent(&path)?;
    let file = crate::commands::folders::open_no_follow(&path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_link(&meta) {
        return Err(DbError::Validation("Expected a regular file".into()));
    }
    Ok((path, file))
}

fn ensure_regular_file_or_missing(path: &Path) -> Result<(), DbError> {
    match missing(checked_child_entry(path))? {
        Some((_, meta)) if meta.is_file() => Ok(()),
        Some(_) => Err(DbError::Validation("Expected a regular file".into())),
        None => Ok(()),
    }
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
    let _parent = guard_parent(path)?;
    ensure_regular_file_or_missing(path)?;
    let file = staged_file(path, bytes)?;
    let _parent = guard_parent(path)?;
    ensure_regular_file_or_missing(path)?;
    publish_staged_file(file, path)
}

fn publish_staged_file(file: tempfile::NamedTempFile, path: &Path) -> Result<(), DbError> {
    // On Windows a reader that briefly opens the file without FILE_SHARE_DELETE
    // can prevent the atomic rename. Retry only the replace, retaining the
    // validated parent, staged bytes, and the registry write lock throughout.
    #[cfg(windows)]
    let file = {
        let mut file = file;
        for delay_ms in [10, 25, 50, 100] {
            match file.persist(path) {
                Ok(_) => return Ok(()),
                Err(error) if matches!(error.error.raw_os_error(), Some(5 | 32 | 33)) => {
                    file = error.file;
                    std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                    ensure_regular_file_or_missing(path)?;
                }
                Err(error) => return Err(error.error.into()),
            }
        }
        file
    };
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn ensure_wiki_file(root: &Path, name: &str, initial: &str) -> Result<PathBuf, DbError> {
    let relative = Path::new(name);
    let path = root.join(relative);
    let _parent = guard_parent(&path)?;
    if let Some(existing) = missing(checked_file(root, relative))? {
        return Ok(existing);
    }
    let file = staged_file(&path, initial.as_bytes())?;
    let _parent = guard_parent(&path)?;
    ensure_regular_file_or_missing(&path)?;
    if let Err(error) = file.persist_noclobber(&path) {
        if error.error.kind() != ErrorKind::AlreadyExists {
            return Err(error.error.into());
        }
    }
    checked_file(root, relative)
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
        persona: None,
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
            persona: None,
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

    pub(super) fn room_request(
        title: &str,
        workspace: Option<&Path>,
    ) -> CreateGroupChatRoomRequest {
        let template = builtin_team();
        CreateGroupChatRoomRequest {
            blind_default: false,
            title: title.into(),
            mode: GroupChatMode::Team,
            lead: template.lead,
            members: template.members,
            folder_id: None,
            workspace_path: workspace.map(|path| path.to_str().unwrap().to_owned()),
            custom_wiki_dir: None,
            collab_rules: None,
            max_rounds: None,
            single_exec_policy: None,
            workbuddy_team_id: Some(template.id),
        }
    }

    fn create_room(
        data_dir: &Path,
        request: CreateGroupChatRoomRequest,
    ) -> Result<GroupChatRoom, DbError> {
        let paths = RoomPaths::resolve(
            None,
            request.workspace_path.as_deref(),
            request.custom_wiki_dir.as_deref(),
        )?;
        super::create_room(data_dir, request, paths)
    }

    fn run_room_operation<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn update_room(
        data: &Path,
        id: &str,
        request: UpdateGroupChatRoomRequest,
    ) -> Result<GroupChatRoom, AppCommandError> {
        run_room_operation(super::update_room(data, id, request))
    }

    fn delete_room(data: &Path, id: &str) -> Result<(), AppCommandError> {
        let dir = rooms_dir(data, false).map_err(command_error)?;
        let _room_lock = lock_room(&dir, id).map_err(command_error)?;
        let _registry_lock = lock_rooms(&dir).map_err(command_error)?;
        let mut rooms = authority::read_test_projection(&dir).map_err(command_error)?;
        if let Some(i) = rooms.iter().position(|room| room.id == id) {
            if internal_legacy_room_dir(&dir, &rooms[i]).is_some() {
                deletion::remove_internal_wiki(&dir, id).map_err(command_error)?;
            }
            rooms.remove(i);
            save_rooms(&dir, &rooms).map_err(command_error)?;
        }
        Ok(())
    }

    #[test]
    fn group_chat_update_rejects_non_null_binding_and_accepts_other_edits() {
        let temp = tempdir().unwrap();
        let room = create_room(temp.path(), room_request("Room", None)).unwrap();
        for non_null in [json!(10), json!("old")] {
            let request = serde_json::from_value(json!({"conversationId": non_null})).unwrap();
            let error = update_room(temp.path(), &room.id, request).unwrap_err();
            assert!(matches!(error.code, AppErrorCode::InvalidInput));
        }
        let updated = update_room(
            temp.path(),
            &room.id,
            serde_json::from_value(json!({
                "title": "Renamed", "members": [], "conversationId": null
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(updated.conversation_id, None);
        assert_eq!(updated.title, "Renamed");
        assert!(updated.members.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn group_chat_atomic_publish_retries_a_transient_windows_share_lock() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        let temp = tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let task = root.join(TASK_FILE);
        fs::write(&task, b"old").unwrap();
        let lock = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&task)
            .unwrap();
        let staged = staged_file(&task, b"new").unwrap();
        let failed = staged.persist(&task).unwrap_err();
        assert!(matches!(failed.error.raw_os_error(), Some(5 | 32 | 33)));
        assert_eq!(fs::read(&task).unwrap(), b"old");

        let unlock = thread::spawn(move || {
            thread::sleep(std::time::Duration::from_millis(25));
            drop(lock);
        });
        publish_staged_file(failed.file, &task).unwrap();
        unlock.join().unwrap();
        assert_eq!(fs::read(task).unwrap(), b"new");
    }

    #[tokio::test]
    async fn group_chat_binding_compensates_only_the_unpublished_conversation() {
        use crate::db::entities::{conversation, folder};
        use sea_orm::EntityTrait;

        fn fail_save(_: &Path, _: &[GroupChatRoom]) -> Result<(), DbError> {
            Err(io::Error::new(ErrorKind::PermissionDenied, "rooms.json write denied").into())
        }

        let temp = tempdir().unwrap();
        let data = temp.path().to_owned();
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let existing = crate::commands::conversations::create_chat_conversation_core(
            &db.conn,
            &data,
            AgentType::Codex,
            Some("Existing".into()),
            None,
        )
        .await
        .unwrap();
        fs::write(
            Path::new(&existing.folder.path).join("keep.txt"),
            "existing data",
        )
        .unwrap();
        let room = create_room(&data, room_request("Room", None)).unwrap();
        let error = ensure_group_chat_binding_inner(
            db.conn.clone(),
            EventEmitter::Noop,
            data.clone(),
            room.id.clone(),
            false,
            fail_save,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error.code,
            crate::app_error::AppErrorCode::PermissionDenied
        ));
        assert_eq!(error.detail.as_deref(), Some("rooms.json write denied"));
        assert!(list_rooms(&data).unwrap()[0].conversation_id.is_none());
        let conversations = conversation::Entity::find().all(&db.conn).await.unwrap();
        assert_eq!(
            conversations.iter().map(|row| row.id).collect::<Vec<_>>(),
            [existing.conversation_id]
        );
        let folders = folder::Entity::find().all(&db.conn).await.unwrap();
        assert_eq!(
            folders.iter().map(|row| row.id).collect::<Vec<_>>(),
            [existing.folder_id]
        );
        let bucket = Path::new(&existing.folder.path).parent().unwrap();
        assert_eq!(fs::read_dir(bucket).unwrap().count(), 1);
        assert_eq!(
            fs::read_to_string(Path::new(&existing.folder.path).join("keep.txt")).unwrap(),
            "existing data"
        );
        assert!(Path::new(&room.collab_dir).join(TASK_FILE).exists());
    }

    #[tokio::test]
    async fn group_chat_binding_reuses_project_conversation_and_directory() {
        let temp = tempdir().unwrap();
        let data = temp.path().join("data");
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).unwrap();
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let folder = folder_service::add_folder(&db.conn, workspace.to_str().unwrap())
            .await
            .unwrap();
        let mut request = room_request("Project room", Some(&workspace));
        request.folder_id = Some(folder.id);
        let room = create_room(&data, request).unwrap();
        let bind = || {
            ensure_group_chat_binding(
                db.conn.clone(),
                EventEmitter::Noop,
                data.clone(),
                room.id.clone(),
            )
        };
        let (first, second) = tokio::join!(bind(), bind());
        let (first, second) = (first.unwrap(), second.unwrap());
        assert_eq!(first.conversation_id, second.conversation_id);
        assert_eq!(first.folder_id, folder.id);
        assert_eq!(first.working_dir, workspace.to_str().unwrap());
        assert!(!data.join("chat-sessions").exists());
        assert_eq!(second.room.conversation_id, Some(first.conversation_id));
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
        assert_eq!(room.wiki_location, GroupChatWikiLocation::Legacy);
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
            "title": "Renamed", "maxRounds": 255,
            "singleExecPolicy": "sub_acp", "members": []
        }))
        .unwrap();
        let updated = update_room(&dir, &room.id, patch).unwrap();
        assert_eq!(updated.title, "Renamed");
        assert_eq!(updated.max_rounds, 8);
        assert_eq!(updated.conversation_id, None);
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

        assert!(matches!(
            create_room(
                &dir,
                room_request("Missing project", Some(&temp.path().join("missing")))
            ),
            Err(DbError::Validation(_))
        ));
        let mut request = room_request("Unbound", None);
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
        delete_room(&dir, &room.id).unwrap();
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
                            title: Some(format!("updated-{index}")),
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
        let titles: HashSet<_> = rooms.iter().map(|room| room.title.clone()).collect();
        assert_eq!(
            titles,
            (0..12)
                .filter(|id| id % 3 != 0)
                .map(|id| format!("updated-{id}"))
                .collect()
        );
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
    fn slow_wiki_scan_leaves_other_rooms_free_to_read_and_write() {
        use std::{sync::mpsc, time::Duration};

        let temp = tempdir().unwrap();
        let data = temp.path();
        let slow = create_room(data, room_request("Slow", None)).unwrap();
        let other = create_room(data, room_request("Other", None)).unwrap();
        let (scan_started, scan_in_progress) = mpsc::channel();
        let (release_scan, wait_for_release) = mpsc::channel();
        let (write_finished, wait_for_write) = mpsc::channel();
        thread::scope(|scope| {
            let scan = scope.spawn(move || {
                list_wiki_entries_using(data, &slow.id, None, |root| {
                    scan_started.send(()).unwrap();
                    wait_for_release.recv().unwrap();
                    scan_wiki_entries(root)
                })
            });
            scan_in_progress.recv().unwrap();
            scope.spawn(move || {
                let rooms = list_rooms(data).unwrap();
                assert!(rooms.contains(&other));
                update_room(
                    data,
                    &other.id,
                    UpdateGroupChatRoomRequest {
                        title: Some("Updated during scan".into()),
                        ..Default::default()
                    },
                )
                .unwrap();
                sync_task(
                    data,
                    SyncGroupTaskRequest {
                        room_id: other.id.clone(),
                        user_query: "Write during scan".into(),
                    },
                )
                .unwrap();
                let preview = read_wiki_file(data, &other.id, TASK_FILE).unwrap();
                write_finished.send(preview.content).unwrap();
            });
            let outcome = wait_for_write.recv_timeout(Duration::from_secs(3));
            release_scan.send(()).unwrap();
            assert!(!scan.join().unwrap().unwrap().is_empty());
            assert!(outcome
                .expect("the unrelated room finished while the Wiki scan was paused")
                .contains("Write during scan"));
        });
    }

    #[tokio::test]
    async fn unknown_room_operations_do_not_create_lock_files() {
        let temp = tempdir().unwrap();
        let data = temp.path();
        create_room(data, room_request("Registered", None)).unwrap();
        let dir = rooms_dir(data, false).unwrap();
        let id = "missing-room";
        assert!(matches!(
            list_wiki_entries(data, id),
            Err(DbError::NotFound(_))
        ));
        assert!(matches!(
            read_wiki_file(data, id, TASK_FILE),
            Err(DbError::NotFound(_))
        ));
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let error = delete_room_with_cleanup(
            db.conn.clone(),
            EventEmitter::Noop,
            crate::acp::manager::ConnectionManager::new(),
            data.to_owned(),
            id.into(),
        )
        .await
        .unwrap_err();
        assert!(matches!(error.code, AppErrorCode::NotFound));
        assert!(matches!(
            sync_task(
                data,
                SyncGroupTaskRequest {
                    room_id: id.into(),
                    user_query: "No room".into(),
                }
            ),
            Err(DbError::NotFound(_))
        ));
        assert!(
            group_chat_send_receipt(&db.conn, data.to_owned(), id.into(), "receipt".into())
                .await
                .unwrap()
                .is_none()
        );
        assert!(!room_lock_path(&dir, id).exists());
    }

    #[tokio::test]
    async fn group_chat_room_lock_has_a_retryable_deadline() {
        let temp = tempdir().unwrap();
        let room = create_room(temp.path(), room_request("Locked", None)).unwrap();
        let dir = rooms_dir(temp.path(), false).unwrap();
        let path = room_lock_path(&dir, &room.id);
        let held = lock_room(&dir, &room.id).unwrap();
        let error = wait_for_lock(open_lock_file(&path).unwrap(), Duration::from_millis(40))
            .await
            .unwrap_err();
        let error = command_error(error);
        assert_eq!(
            serde_json::to_value(&error).unwrap()["code"],
            "room_lock_timeout"
        );
        assert_eq!(error.retryable, Some(true));
        drop(held);
        assert!(
            wait_for_lock(open_lock_file(&path).unwrap(), Duration::ZERO)
                .await
                .is_ok()
        );
    }

    #[test]
    fn project_wiki_is_created_and_retained_without_touching_git_exclude() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let data = temp.path().join("data");
        let info = workspace.join(".git/info");
        fs::create_dir_all(&info).unwrap();
        let exclude = info.join("exclude");
        fs::write(&exclude, b"*.bak\r\n# existing rule").unwrap();
        let first =
            create_room(&data, room_request(" 研发 / 设计: v2? ", Some(&workspace))).unwrap();
        let second = create_room(&data, room_request("Second", Some(&workspace))).unwrap();
        assert_eq!(first.wiki_location, GroupChatWikiLocation::ProjectTeamWiki);
        let wiki = workspace
            .join("Team_wiki")
            .join(format!("研发-设计-v2-{}", &first.id[..8]));
        assert_eq!(
            wire_path(&wiki.canonicalize().unwrap()).unwrap(),
            first.collab_dir
        );
        assert_eq!(fs::read(&exclude).unwrap(), b"*.bak\r\n# existing rule");
        for folder in ["artifacts", "outputs"] {
            assert!(wiki.join(folder).is_dir());
        }
        fs::write(wiki.join("outputs/result.md"), "keep this result").unwrap();
        fs::write(workspace.join("keep.txt"), "keep").unwrap();

        delete_room(&data, &first.id).unwrap();
        assert!(wiki.join(TASK_FILE).is_file());
        assert_eq!(
            fs::read_to_string(wiki.join("outputs/result.md")).unwrap(),
            "keep this result"
        );
        assert!(Path::new(&second.collab_dir).is_dir());
        assert!(workspace.join("keep.txt").is_file());
        assert_eq!(list_rooms(&data).unwrap(), vec![second]);
    }

    #[test]
    fn linked_worktree_uses_its_own_team_wiki_and_leaves_shared_git_metadata_alone() {
        let temp = tempdir().unwrap();
        let (main, linked) = crate::git_repo::fixture_linked_worktree(temp.path());
        let marker = linked.join(".git");
        fs::write(marker, "gitdir: ../main/.git/worktrees/wt\r\n").unwrap();
        let data = temp.path().join("data");
        let room = create_room(&data, room_request("One", Some(&linked))).unwrap();
        let common = main.join(".git");
        assert!(Path::new(&room.collab_dir).starts_with(linked.join("Team_wiki")));
        assert!(!common.join("info/exclude").exists());
        assert!(!common.join("worktrees/wt/info/exclude").exists());
    }

    #[test]
    fn custom_wiki_is_created_with_a_safe_name_and_retained_after_deletion() {
        let temp = tempdir().unwrap();
        let data = temp.path().join("data");
        let base = temp.path().join("custom/wiki");
        let mut request = room_request(" / : ", None);
        request.custom_wiki_dir = Some(base.to_str().unwrap().into());
        let room = create_room(&data, request).unwrap();
        let wiki = base.join(format!("room-{}", &room.id[..8]));
        assert_eq!(room.wiki_location, GroupChatWikiLocation::CustomDir);
        assert_eq!(room.workspace_path, None);
        assert_eq!(Path::new(&room.collab_dir), wiki);
        assert!(wiki.join(INDEX_FILE).is_file());
        assert!(wiki.join("artifacts").is_dir());
        fs::write(wiki.join("outputs/final.md"), "deliverable").unwrap();
        let synced = sync_task(
            &data,
            SyncGroupTaskRequest {
                room_id: room.id.clone(),
                user_query: "new task".into(),
            },
        )
        .unwrap();
        assert_eq!(synced.collab_dir, room.collab_dir);
        assert_eq!(
            read_wiki_file(&data, &room.id, "outputs/final.md")
                .unwrap()
                .content,
            "deliverable"
        );
        delete_room(&data, &room.id).unwrap();
        assert!(wiki.join("outputs/final.md").is_file());
        assert!(list_rooms(&data).unwrap().is_empty());

        for invalid in [
            PathBuf::from("relative/wiki"),
            temp.path().join("up/../wiki"),
            wiki.join(TASK_FILE),
        ] {
            let mut request = room_request("Invalid", None);
            request.custom_wiki_dir = Some(invalid.to_str().unwrap().into());
            assert!(matches!(
                create_room(&data, request),
                Err(DbError::Validation(_))
            ));
        }
    }

    #[test]
    fn old_rooms_keep_both_legacy_layouts_and_only_delete_internal_wikis() {
        let temp = tempdir().unwrap();
        let data = temp.path().join("data");
        let workspace = temp.path().join("workspace");
        let internal = create_room(&data, room_request("Internal", None)).unwrap();
        let external = create_room(&data, room_request("Old project", None)).unwrap();
        let external_wiki = workspace.join(".codeg/collab").join(&external.id);
        fs::create_dir_all(&external_wiki).unwrap();
        fs::write(external_wiki.join(INDEX_FILE), "legacy index").unwrap();
        let mut old = json!([internal, external]);
        old[1]["workspacePath"] = json!(workspace);
        old[1]["collabDir"] = json!(external_wiki);
        for room in old.as_array_mut().unwrap() {
            let fields = room.as_object_mut().unwrap();
            fields.remove("wikiLocation");
            fields.remove("collabRules");
            fields
                .get_mut("lead")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove("persona");
        }
        fs::write(data.join("group-chats/rooms.json"), old.to_string()).unwrap();
        let rooms = list_rooms(&data).unwrap();
        assert!(rooms
            .iter()
            .all(|room| room.wiki_location == GroupChatWikiLocation::Legacy
                && room.collab_rules.is_none()
                && room.lead.persona.is_none()));
        assert_eq!(rooms[0].collab_dir, internal.collab_dir);
        assert_eq!(Path::new(&rooms[1].collab_dir), external_wiki);
        let synced = sync_task(
            &data,
            SyncGroupTaskRequest {
                room_id: external.id.clone(),
                user_query: "continue".into(),
            },
        )
        .unwrap();
        assert_eq!(Path::new(&synced.task_path), external_wiki.join(TASK_FILE));
        assert_eq!(
            fs::read_to_string(&synced.index_path).unwrap(),
            "legacy index"
        );
        delete_room(&data, &internal.id).unwrap();
        assert!(!Path::new(&internal.collab_dir).exists());
        delete_room(&data, &external.id).unwrap();
        assert!(external_wiki.join(INDEX_FILE).is_file());
    }

    #[test]
    fn an_external_wiki_cannot_be_nested_in_a_room_that_will_be_cleaned_up() {
        let data = tempdir().unwrap();
        let old = create_room(data.path(), room_request("Legacy", None)).unwrap();
        let wiki = Path::new(&old.collab_dir);
        let mut custom = room_request("Custom", None);
        custom.custom_wiki_dir = Some(wiki.join("outputs").to_str().unwrap().to_owned());
        let project = room_request("Project", Some(wiki));
        for request in [custom, project] {
            assert!(matches!(
                create_room(data.path(), request),
                Err(DbError::Validation(_))
            ));
        }
        assert_eq!(list_rooms(data.path()).unwrap(), vec![old]);
    }

    #[test]
    fn persona_and_rules_persist_through_updates_and_reset() {
        let data = tempdir().unwrap();
        let mut request = room_request("Room", None);
        request.lead.persona = Some("务实的主理人".into());
        request.members[0].persona = Some("独立复核".into());
        request.collab_rules = Some("- 每轮复核证据\n- 写入 Wiki".into());
        let room = create_room(data.path(), request).unwrap();
        let wire = serde_json::to_value(&room).unwrap();
        assert_eq!(wire["lead"]["persona"], "务实的主理人");
        assert_eq!(wire["members"][0]["persona"], "独立复核");
        assert_eq!(wire["collabRules"], "- 每轮复核证据\n- 写入 Wiki");
        let mut lead = room.lead.clone();
        lead.persona = Some("审查优先".into());
        let mut members = room.members.clone();
        members[0].persona = None;
        let patch = serde_json::from_value(json!({
            "title": "New title", "lead": lead, "members": members, "maxRounds": 6,
            "singleExecPolicy": "in_session", "collabRules": "  新规则\n第二行"
        }))
        .unwrap();
        let updated = update_room(data.path(), &room.id, patch).unwrap();
        assert_eq!(updated.title, "New title");
        assert_eq!(updated.lead, lead);
        assert_eq!(updated.members, members);
        assert_eq!(updated.max_rounds, 6);
        assert_eq!(updated.single_exec_policy, SingleExecPolicy::InSession);
        assert_eq!(updated.collab_dir, room.collab_dir);
        assert_eq!(updated.collab_rules.as_deref(), Some("  新规则\n第二行"));
        assert_eq!(list_rooms(data.path()).unwrap(), vec![updated]);

        let update_rules = |patch| {
            update_room(
                data.path(),
                &room.id,
                serde_json::from_value(patch).unwrap(),
            )
            .unwrap()
        };
        assert_eq!(
            update_rules(json!({"collabRules": null}))
                .collab_rules
                .as_deref(),
            Some("  新规则\n第二行")
        );
        assert_eq!(
            update_rules(json!({"collabRules": " \r\n\t"})).collab_rules,
            None
        );
        assert_eq!(list_rooms(data.path()).unwrap()[0].collab_rules, None);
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
    fn wiki_directory_creation_rejects_a_replaced_parent_before_creating_children() {
        let temp = tempdir().unwrap();
        let root = temp.path().join("wiki");
        let other = temp.path().join("other");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&other).unwrap();
        let resolved = root.canonicalize().unwrap();
        fs::rename(&root, temp.path().join("previous-wiki")).unwrap();
        link_dir(&other, &root);

        assert!(matches!(
            checked_dir(&resolved, Path::new("artifacts/nested"), true),
            Err(DbError::Validation(_))
        ));
        assert!(!other.join("artifacts").exists());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn wiki_atomic_write_rejects_a_replaced_ancestor_before_staging() {
        let temp = tempdir().unwrap();
        let container = temp.path().join("container");
        let root = container.join("wiki");
        let other = temp.path().join("other");
        let other_wiki = other.join("wiki");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&other_wiki).unwrap();
        fs::write(other_wiki.join(TASK_FILE), "keep").unwrap();
        let path = root.canonicalize().unwrap().join(TASK_FILE);
        fs::rename(&container, temp.path().join("previous-container")).unwrap();
        link_dir(&other, &container);

        assert!(matches!(
            atomic_write(&path, b"replacement"),
            Err(DbError::Validation(_))
        ));
        assert_eq!(
            fs::read_to_string(other_wiki.join(TASK_FILE)).unwrap(),
            "keep"
        );
        assert_eq!(fs::read_dir(other_wiki).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn wiki_directory_guard_prevents_rename_while_in_use() {
        let temp = tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let wiki = root.join("wiki");
        let renamed = root.join("renamed");
        fs::create_dir(&wiki).unwrap();

        let guard = guard_directory(&wiki).unwrap();
        assert!(fs::rename(&wiki, &renamed).is_err());
        drop(guard);
        fs::rename(&wiki, &renamed).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn custom_wiki_rejects_links_in_the_selected_base_and_its_ancestors() {
        let temp = tempdir().unwrap();
        let target = temp.path().join("target");
        let alias = temp.path().join("alias");
        fs::create_dir(&target).unwrap();
        link_dir(&target, &alias);
        for path in [alias.clone(), alias.join("not-created")] {
            let mut request = room_request("Room", None);
            request.custom_wiki_dir = Some(path.to_str().unwrap().into());
            assert!(matches!(
                create_room(temp.path(), request),
                Err(DbError::Validation(_))
            ));
        }
        assert!(fs::read_dir(&target).unwrap().next().is_none());
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn project_wiki_rejects_an_existing_link_instead_of_writing_through_it() {
        let temp = tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let outside = temp.path().join("outside");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(&outside).unwrap();
        link_dir(&outside, &workspace.join(TEAM_WIKI_DIR));
        let request = room_request("Room", Some(&workspace));
        assert!(matches!(
            create_room(temp.path(), request),
            Err(DbError::Validation(_))
        ));
        assert!(fs::read_dir(&outside).unwrap().next().is_none());
        assert!(list_rooms(temp.path()).unwrap().is_empty());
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
