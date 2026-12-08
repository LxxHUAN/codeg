//! SQLite commits the move. The room registry is its recoverable projection.

use sea_orm::{FromQueryResult, QueryResult, Value};
use serde_json::json;

use super::{
    project::{authorize_web_projects, registered_project_roots, ProjectTarget},
    *,
};
use crate::{
    acp::manager::{ConnectionManager, RelocatingConversation},
    db::{
        entities::folder,
        service::{
            app_metadata_service,
            conversation_service::{
                owned_group_conversations, relocate_conversations_in_txn, RelocateOptions,
                RelocateOutcome, RelocateSelection, RelocateTargetPolicy,
            },
            work_task_service::task_bindings_for_conversations,
        },
    },
    models::group_chat::{
        GroupChatRebindStatus, RebindGroupChatFolderRequest, RebindGroupChatFolderResponse,
    },
};

#[derive(Clone, FromQueryResult)]
struct Recovery {
    operation_id: String,
    room_id: String,
    request_hash: String,
    from_rev: i64,
    to_rev: i64,
    target_folder_id: i32,
    target_workspace_path: String,
    wiki_workspace_path: Option<String>,
    state: String,
    created_at: String,
}

#[derive(Deserialize, serde::Serialize)]
struct NoopReceipt {
    operation_id: String,
    request_hash: String,
}

impl Recovery {
    fn apply(&self, room: &mut GroupChatRoom) {
        room.folder_id = Some(self.target_folder_id);
        room.workspace_path = Some(self.target_workspace_path.clone());
        room.wiki_workspace_path = self.wiki_workspace_path.clone();
        room.binding_rev = self.to_rev;
        if room.updated_at < self.created_at {
            room.updated_at.clone_from(&self.created_at);
        }
    }

    fn matches_projection(&self, room: &GroupChatRoom) -> bool {
        room.folder_id == Some(self.target_folder_id)
            && room.workspace_path.as_deref() == Some(self.target_workspace_path.as_str())
            && room.wiki_workspace_path == self.wiki_workspace_path
    }
}

fn sql(text: &str, values: impl IntoIterator<Item = Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, text, values)
}

fn check_request_hash(saved: &str, requested: &str) -> Result<(), AppCommandError> {
    if saved == requested {
        Ok(())
    } else {
        Err(AppCommandError::new(
            AppErrorCode::IdempotencyConflict,
            "This group chat switch request ID was already used with different input",
        ))
    }
}

async fn recovery(
    conn: &DatabaseConnection,
    room_id: &str,
    request_id: Option<&str>,
) -> Result<Option<Recovery>, DbError> {
    let (predicate, values) = match request_id {
        Some(id) => ("request_id = ?", vec![room_id.into(), id.into()]),
        None => ("state = 'committed'", vec![room_id.into()]),
    };
    let query =
        format!("SELECT * FROM group_chat_binding_recovery WHERE room_id = ? AND {predicate}");
    Ok(Recovery::find_by_statement(sql(&query, values))
        .one(conn)
        .await?)
}

async fn state_rev(conn: &DatabaseConnection, room_id: &str) -> Result<i64, DbError> {
    let row = conn
        .query_one(sql(
            "SELECT state_rev FROM group_chat_room_state WHERE room_id = ?",
            [room_id.into()],
        ))
        .await?;
    Ok(row
        .map(|row| row.try_get("", "state_rev"))
        .transpose()?
        .unwrap_or(0))
}

async fn project_recovery(
    conn: &DatabaseConnection,
    dir: &Path,
    record: &Recovery,
) -> Result<GroupChatRoom, AppCommandError> {
    let pending = record.clone();
    let (room, state) = with_registry(dir, move |dir| {
        let mut rooms = load_rooms(dir)?;
        let room = rooms
            .iter_mut()
            .find(|room| room.id == pending.room_id)
            .ok_or_else(|| room_not_found(&pending.room_id))?;
        require_active(room)?;
        if room.binding_rev > pending.to_rev {
            return Ok((room.clone(), "superseded"));
        }
        if room.binding_rev == pending.to_rev && pending.matches_projection(room) {
            return Ok((room.clone(), "projected"));
        }
        if room.binding_rev != pending.from_rev {
            return Err(DbError::GroupChatSessionChanged);
        }
        pending.apply(room);
        let room = room.clone();
        save_rooms(dir, &rooms)?;
        Ok((room, "projected"))
    })
    .await?;

    // with_registry returned and released .rooms before this SQLite write.
    conn.execute(sql(
        "UPDATE group_chat_binding_recovery SET state = ?, projected_at = ?
         WHERE operation_id = ? AND state = 'committed'",
        [
            state.into(),
            timestamp(Utc::now()).into(),
            record.operation_id.clone().into(),
        ],
    ))
    .await
    .map_err(DbError::from)?;
    Ok(room)
}

pub(super) async fn recover_under_lock(
    conn: &DatabaseConnection,
    dir: &Path,
    room: GroupChatRoom,
) -> Result<GroupChatRoom, AppCommandError> {
    require_active(&room).map_err(command_error)?;
    match recovery(conn, &room.id, None).await? {
        Some(record) => project_recovery(conn, dir, &record).await.map_err(|error| {
            tracing::warn!(room_id = %room.id, %error, "Could not project committed group chat binding");
            AppCommandError::new(AppErrorCode::RoomRebinding, "Group chat project switch is being recovered")
        }),
        None => Ok(room),
    }
}

pub(crate) async fn resume_pending_rebindings(conn: &DatabaseConnection, data_dir: &Path) {
    let rooms = conn
        .query_all(sql(
            "SELECT room_id FROM group_chat_binding_recovery WHERE state = 'committed'",
            [],
        ))
        .await;
    let rooms = match rooms {
        Ok(rooms) => rooms,
        Err(error) => {
            tracing::warn!(%error, "Could not list committed group chat bindings");
            return;
        }
    };
    for row in rooms {
        let Ok(room_id) = row.try_get::<String>("", "room_id") else {
            continue;
        };
        let result = async {
            let (dir, _lock) = lock_registered_room(data_dir, &room_id).await?;
            recover_under_lock(conn, &dir, read_room(&dir, &room_id).await?).await
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%room_id, %error, "Could not resume group chat project switch");
        }
    }
}

pub(super) fn check_binding_rev(
    room: &GroupChatRoom,
    expected: i64,
) -> Result<(), AppCommandError> {
    if room.binding_rev == expected {
        Ok(())
    } else {
        Err(AppCommandError::new(
            AppErrorCode::BindingRevConflict,
            "The group chat project folder has changed. Reload the room and retry.",
        )
        .with_data(json!({ "bindingRev": room.binding_rev.to_string() })))
    }
}

pub(super) fn blocking_error(
    code: AppErrorCode,
    conversation_ids: &[i32],
    task_ids: &[String],
) -> AppCommandError {
    let message = if matches!(code, AppErrorCode::RoomTaskOwned) {
        "A task owns a group chat conversation"
    } else {
        "A group chat conversation is still working"
    };
    AppCommandError::new(code, message)
        .with_data(json!({ "blockingConversationIds": conversation_ids, "taskIds": task_ids }))
}

pub(crate) async fn rebind_folder(
    conn: DatabaseConnection,
    emitter: EventEmitter,
    manager: ConnectionManager,
    data_dir: PathBuf,
    request: RebindGroupChatFolderRequest,
    web: bool,
) -> Result<RebindGroupChatFolderResponse, AppCommandError> {
    // Let the projection and old-connection teardown finish even if the
    // original HTTP request or desktop window goes away after committing.
    tokio::spawn(rebind_folder_inner(
        conn, emitter, manager, data_dir, request, web,
    ))
    .await
    .map_err(|err| AppCommandError::task_execution_failed(err.to_string()))?
}

async fn rebind_folder_inner(
    conn: DatabaseConnection,
    emitter: EventEmitter,
    manager: ConnectionManager,
    data_dir: PathBuf,
    request: RebindGroupChatFolderRequest,
    web: bool,
) -> Result<RebindGroupChatFolderResponse, AppCommandError> {
    if request.request_id.trim().is_empty()
        || request.request_id.len() > 256
        || request.expected_binding_rev < 0
    {
        return Err(AppCommandError::invalid_input(
            "Invalid group chat switch request ID or revision",
        ));
    }
    let (dir, room_lock) = lock_registered_room(&data_dir, &request.room_id).await?;
    let mut room = read_room(&dir, &request.room_id).await?;
    require_active(&room).map_err(command_error)?;
    let request_hash = format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&(request.expected_binding_rev, &request.target))
                .expect("rebind request is serializable")
        )
    );
    let prior = recovery(&conn, &room.id, Some(&request.request_id)).await?;
    let roots = if web {
        Some(registered_project_roots(&conn).await?)
    } else {
        None
    };
    let owned = owned_group_conversations(&conn, &room.id).await?;
    if let Some(roots) = &roots {
        let source_roots = registered_workspace_paths(&conn).await?;
        let sources = source_projects(&conn, &room, &owned).await?;
        authorize_web_projects(&source_roots, sources, Some(&data_dir)).await?;
        if let Some(pending) = recovery(&conn, &room.id, None).await? {
            authorize_web_projects(
                roots,
                vec![PathBuf::from(pending.target_workspace_path)],
                None,
            )
            .await?;
        }
    }

    if let Some(prior) = prior {
        check_request_hash(&prior.request_hash, &request_hash)?;
        if let Some(roots) = &roots {
            authorize_web_projects(
                roots,
                vec![PathBuf::from(&prior.target_workspace_path)],
                None,
            )
            .await?;
        }
        if prior.state != "committed" {
            room = recover_under_lock(&conn, &dir, room).await?;
        }
        let revision = state_rev(&conn, &room.id).await?;
        return Ok(finish_rebind(&conn, &dir, room, &prior, revision).await);
    }
    room = recover_under_lock(&conn, &dir, room).await?;
    // The recovery ledger describes +1 binding revisions. A successful
    // same-target request still reserves its ID without advancing either rev.
    let noop_key = format!(
        "group_chat.binding_noop.{}.{}",
        room_key(&room.id),
        room_key(&request.request_id),
    );
    if let Some(saved) = app_metadata_service::get_value(&conn, &noop_key).await? {
        let receipt: NoopReceipt = serde_json::from_str(&saved)
            .map_err(|_| AppCommandError::database_error("Invalid group chat switch receipt"))?;
        check_request_hash(&receipt.request_hash, &request_hash)?;
        return projected_receipt(&conn, receipt.operation_id, room).await;
    }
    check_binding_rev(&room, request.expected_binding_rev)?;
    let target = ProjectTarget::resolve(
        &conn,
        &data_dir,
        request.target.folder_id,
        request.target.path.as_deref(),
    )
    .await?
    .ok_or_else(|| AppCommandError::invalid_input("Select a target project folder"))?;
    if let Some(roots) = &roots {
        authorize_web_projects(roots, vec![target.path.clone()], None).await?;
    }
    let target_workspace_path = wire_path(&target.path).map_err(command_error)?;
    if room.folder_id.is_some()
        && room.folder_id == target.folder_id()
        && room.workspace_path.as_deref() == Some(target_workspace_path.as_str())
    {
        let receipt = NoopReceipt {
            operation_id: Uuid::new_v4().to_string(),
            request_hash,
        };
        let saved = serde_json::to_string(&receipt).expect("switch receipt is serializable");
        app_metadata_service::upsert_value(&conn, &noop_key, &saved).await?;
        return projected_receipt(&conn, receipt.operation_id, room).await;
    }

    // A legacy conversation without explicit ownership could be a personal
    // conversation linked by an older client. Its history stays where it is.
    if let Some(cid) = room
        .conversation_id
        .filter(|id| !owned.iter().any(|row| row.id == *id))
    {
        let linked = conversation::Entity::find_by_id(cid)
            .filter(conversation::Column::DeletedAt.is_null())
            .one(&conn)
            .await
            .map_err(DbError::from)?;
        if linked.is_some_and(|row| {
            row.group_room_id.is_some() || Some(row.folder_id) != target.folder_id()
        }) {
            return Err(AppCommandError::new(
                AppErrorCode::GroupChatSessionChanged,
                "This legacy group chat has a conversation without recorded room ownership",
            ));
        }
    }

    let ids: Vec<_> = owned.iter().map(|row| row.id).collect();
    super::room_run::reconcile_drained_run(&conn, &emitter, &room.id, None).await?;
    if super::room_run::open_run(&conn, &room.id)
        .await
        .map_err(DbError::from)?
        .is_some()
    {
        return Err(blocking_error(AppErrorCode::SessionBusy, &ids, &[]));
    }
    let send_dir = dir.clone();
    let room_id = room.id.clone();
    if run_blocking(move || send::has_live_sender(&send_dir, &room_id)).await? {
        return Err(blocking_error(AppErrorCode::SessionBusy, &ids, &[]));
    }
    let keys: Vec<_> = owned
        .iter()
        .map(|row| RelocatingConversation {
            id: row.id,
            agent_type: conversation_service::parse_agent_type(&row.agent_type),
            external_id: row.external_id.clone(),
        })
        .collect();
    let connections = manager
        .try_lock_group_chat_connections(&keys)
        .await
        .map_err(|cid| blocking_error(AppErrorCode::SessionBusy, &[cid], &[]))?;
    if manager.busy_reason(&connections).await.is_some() {
        return Err(blocking_error(AppErrorCode::SessionBusy, &ids, &[]));
    }

    let (record, revision, moved) = commit_rebind(
        &conn,
        &dir,
        &room,
        &request.request_id,
        request_hash,
        target,
        target_workspace_path,
        &owned,
        web,
    )
    .await?;
    manager.mark_relocated(&moved);
    let result = finish_rebind(&conn, &dir, room, &record, revision).await;
    drop(room_lock);
    manager.disconnect_locked(connections).await;
    for id in moved {
        emit_conversation_upsert(&emitter, &conn, id).await;
    }
    Ok(result)
}

pub(super) async fn authorize_web_room(
    conn: &DatabaseConnection,
    data_dir: &Path,
    room: &GroupChatRoom,
) -> Result<(), AppCommandError> {
    let paths = web_room_project_paths(conn, room).await?;
    let roots = registered_workspace_paths(conn).await?;
    authorize_web_projects(&roots, paths, Some(data_dir))
        .await
        .map_err(|_| command_error(room_not_found(&room.id)))
}

pub(super) async fn web_room_project_paths(
    conn: &DatabaseConnection,
    room: &GroupChatRoom,
) -> Result<Vec<PathBuf>, AppCommandError> {
    let owned = owned_group_conversations(conn, &room.id).await?;
    let mut paths = source_projects(conn, room, &owned).await?;
    if let Some(pending) = recovery(conn, &room.id, None).await? {
        paths.push(PathBuf::from(pending.target_workspace_path));
    }
    Ok(paths)
}

async fn source_projects(
    conn: &DatabaseConnection,
    room: &GroupChatRoom,
    owned: &[conversation::Model],
) -> Result<Vec<PathBuf>, DbError> {
    let mut folder_ids: HashSet<_> = owned.iter().map(|row| row.folder_id).collect();
    folder_ids.extend(room.folder_id);
    if let Some(cid) = room
        .conversation_id
        .filter(|id| !owned.iter().any(|row| row.id == *id))
    {
        if let Some(row) = conversation::Entity::find_by_id(cid)
            .filter(conversation::Column::DeletedAt.is_null())
            .one(conn)
            .await?
        {
            folder_ids.insert(row.folder_id);
        }
    }
    let mut paths: Vec<_> = room.workspace_path.iter().map(PathBuf::from).collect();
    if !folder_ids.is_empty() {
        let folders = folder::Entity::find()
            .filter(folder::Column::Id.is_in(folder_ids))
            .all(conn)
            .await?;
        paths.extend(folders.into_iter().map(|row| PathBuf::from(row.path)));
    }
    Ok(paths)
}

async fn finish_rebind(
    conn: &DatabaseConnection,
    dir: &Path,
    mut room: GroupChatRoom,
    record: &Recovery,
    state_rev: i64,
) -> RebindGroupChatFolderResponse {
    let mut status = GroupChatRebindStatus::Projected;
    if record.state == "committed" {
        match project_recovery(conn, dir, record).await {
            Ok(projected) => room = projected,
            Err(error) => {
                tracing::warn!(room_id = %room.id, %error, "Group chat project switch committed; projection will retry");
                if room.binding_rev < record.to_rev {
                    record.apply(&mut room);
                }
                status = GroupChatRebindStatus::Committed;
            }
        }
    }
    RebindGroupChatFolderResponse {
        operation_id: record.operation_id.clone(),
        binding_rev: room.binding_rev,
        state_rev,
        room,
        status,
    }
}

async fn projected_receipt(
    conn: &DatabaseConnection,
    operation_id: String,
    room: GroupChatRoom,
) -> Result<RebindGroupChatFolderResponse, AppCommandError> {
    Ok(RebindGroupChatFolderResponse {
        operation_id,
        binding_rev: room.binding_rev,
        state_rev: state_rev(conn, &room.id).await?,
        status: GroupChatRebindStatus::Projected,
        room,
    })
}

#[allow(clippy::too_many_arguments)]
async fn commit_rebind(
    conn: &DatabaseConnection,
    dir: &Path,
    room: &GroupChatRoom,
    request_id: &str,
    request_hash: String,
    target: ProjectTarget,
    target_workspace_path: String,
    owned: &[conversation::Model],
    web: bool,
) -> Result<(Recovery, i64, Vec<i32>), AppCommandError> {
    let to_rev = room
        .binding_rev
        .checked_add(1)
        .ok_or_else(|| AppCommandError::database_error("Group chat binding revision overflow"))?;
    let wiki_workspace_path = room.wiki_workspace_path.clone().or_else(|| {
        let workspace_wiki = room.wiki_location == GroupChatWikiLocation::ProjectTeamWiki
            || (room.wiki_location == GroupChatWikiLocation::Legacy
                && internal_legacy_room_dir(dir, room).is_none());
        workspace_wiki
            .then(|| room.workspace_path.clone())
            .flatten()
    });
    let now = timestamp(Utc::now());
    let txn = conn.begin().await.map_err(DbError::from)?;
    let keys_enabled = txn
        .query_one(sql("PRAGMA foreign_keys", []))
        .await
        .map_err(DbError::from)?
        .map(|row| row.try_get::<i32>("", "foreign_keys"))
        .transpose()
        .map_err(DbError::from)?;
    if keys_enabled != Some(1) {
        return Err(AppCommandError::database_error(
            "SQLite foreign key enforcement is disabled",
        ));
    }
    txn.execute(sql(
        "INSERT OR IGNORE INTO group_chat_room_state (room_id, updated_at) VALUES (?, ?)",
        [room.id.clone().into(), now.clone().into()],
    ))
    .await
    .map_err(DbError::from)?;
    let current = owned_group_conversations(&txn, &room.id).await?;
    if current.len() != owned.len()
        || current.iter().zip(owned).any(|(current, expected)| {
            current.id != expected.id
                || current.folder_id != expected.folder_id
                || current.external_id != expected.external_id
        })
    {
        return Err(command_error(DbError::GroupChatSessionChanged));
    }
    let ids: Vec<_> = owned.iter().map(|row| row.id).collect();
    let tasks = task_bindings_for_conversations(&txn, &ids).await?;
    if !tasks.is_empty() {
        let mut conversations: Vec<_> = tasks.iter().map(|&(_, cid)| cid).collect();
        conversations.sort_unstable();
        conversations.dedup();
        let mut task_ids: Vec<_> = tasks.iter().map(|&(id, _)| id.to_string()).collect();
        task_ids.sort();
        return Err(blocking_error(
            AppErrorCode::RoomTaskOwned,
            &conversations,
            &task_ids,
        ));
    }
    let target_folder_id = target.register(&txn, web).await?;
    let moved = match relocate_conversations_in_txn(
        &txn,
        RelocateSelection::GroupRoom {
            room_id: room.id.clone(),
        },
        target_folder_id,
        &target_workspace_path,
        RelocateTargetPolicy::AnyRegular,
        RelocateOptions {
            touch_updated_at: false,
        },
    )
    .await?
    {
        RelocateOutcome::Moved(rows) => rows.into_iter().map(|row| row.id).collect::<Vec<_>>(),
        RelocateOutcome::Skipped(_) => return Err(command_error(DbError::GroupChatSessionChanged)),
    };
    let revision: QueryResult = txn
        .query_one(sql(
            "UPDATE group_chat_room_state SET state_rev = state_rev + 1, updated_at = ?
         WHERE room_id = ? RETURNING state_rev",
            [now.clone().into(), room.id.clone().into()],
        ))
        .await
        .map_err(DbError::from)?
        .ok_or_else(|| AppCommandError::database_error("Missing group chat room state"))?;
    let revision = revision.try_get("", "state_rev").map_err(DbError::from)?;
    let record = Recovery {
        operation_id: Uuid::new_v4().to_string(),
        room_id: room.id.clone(),
        request_hash,
        from_rev: room.binding_rev,
        to_rev,
        target_folder_id,
        target_workspace_path,
        wiki_workspace_path,
        state: "committed".into(),
        created_at: now,
    };
    txn.execute(sql(
        "INSERT INTO group_chat_binding_recovery
          (operation_id, room_id, request_id, request_hash, from_rev, to_rev, from_folder_id,
           from_workspace_path, target_folder_id, target_workspace_path, wiki_workspace_path,
           moved_json, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        [
            record.operation_id.clone().into(),
            record.room_id.clone().into(),
            request_id.into(),
            record.request_hash.clone().into(),
            record.from_rev.into(),
            record.to_rev.into(),
            room.folder_id.into(),
            room.workspace_path.clone().into(),
            record.target_folder_id.into(),
            record.target_workspace_path.clone().into(),
            record.wiki_workspace_path.clone().into(),
            json!(moved).to_string().into(),
            record.created_at.clone().into(),
        ],
    ))
    .await
    .map_err(DbError::from)?;
    txn.commit().await.map_err(DbError::from)?;
    Ok((record, revision, moved))
}

#[cfg(test)]
mod tests;
