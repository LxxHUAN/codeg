//! SQLite commits the move. The room registry is its recoverable projection.

use sea_orm::{FromQueryResult, Value};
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
    conn: &impl ConnectionTrait,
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

async fn state_rev(conn: &impl ConnectionTrait, room_id: &str) -> Result<i64, DbError> {
    let row = conn
        .query_one_raw(sql(
            "SELECT state_rev FROM group_chat_room_state WHERE room_id = ?",
            [room_id.into()],
        ))
        .await?;
    Ok(row
        .map(|row| row.try_get("", "state_rev"))
        .transpose()?
        .unwrap_or(0))
}

pub async fn resume_pending_rebindings(conn: &DatabaseConnection, data_dir: &Path) {
    if let Err(error) = authority::ensure(conn, data_dir).await {
        tracing::warn!(target: "codeg_lib::group_chat::binding", %error, "Could not initialize group chat SQLite authority");
        return;
    }
    match conn.query_all_raw(sql(
        "SELECT room_id FROM group_chat_room_state WHERE lifecycle = 'rebinding' AND binding_rev = 0", [],
    )).await {
        Ok(rows) => {
            for row in rows {
                if let Ok(id) = row.try_get::<String>("", "room_id") {
                    if let Err(error) = resume_room_creation(conn, data_dir, &id).await {
                        tracing::warn!(target: "codeg_lib::group_chat::binding", room_id = %id, %error, "Could not complete group chat Wiki creation");
                    }
                }
            }
        }
        Err(error) => tracing::warn!(target: "codeg_lib::group_chat::binding", %error, "Could not list pending group chat Wiki creation"),
    }
    authority::project_best_effort(conn, data_dir).await;
}

pub(super) async fn import_legacy_recovery(
    conn: &impl ConnectionTrait,
    room: &mut GroupChatRoom,
) -> Result<(), AppCommandError> {
    if let Some(pending) = recovery(conn, &room.id, None).await? {
        if room.binding_rev <= pending.to_rev {
            if room.binding_rev < pending.from_rev {
                return Err(command_error(DbError::GroupChatSessionChanged));
            }
            pending.apply(room);
        }
    }
    Ok(())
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

pub async fn rebind_folder(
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
    authority::ensure(&conn, &data_dir).await?;
    authority::reap_wiki_use(&conn, &request.room_id).await?;
    send::reconcile_compat_sends(&conn, &request.room_id).await?;
    authority::project_best_effort(&conn, &data_dir).await;
    let room = authority::active_room(&conn, &request.room_id).await?;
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
    let source_scope = if let Some(roots) = &roots {
        let source_roots = registered_project_roots(&conn).await?;
        let sources = source_projects(&conn, &room, &owned).await?;
        authorize_web_projects(&source_roots, sources.clone(), Some(&data_dir)).await?;
        if let Some(pending) = recovery(&conn, &room.id, None).await? {
            authorize_web_projects(
                roots,
                vec![PathBuf::from(pending.target_workspace_path)],
                None,
            )
            .await?;
        }
        Some((source_roots, sources))
    } else {
        None
    };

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
        let revision = state_rev(&conn, &room.id).await?;
        return Ok(finish_rebind(&conn, &data_dir, room, &prior, revision).await);
    }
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
        web,
    )
    .await?
    .ok_or_else(|| AppCommandError::invalid_input("Select a target project folder"))?;
    if let Some(roots) = &roots {
        authorize_web_projects(roots, vec![target.path.clone()], None).await?;
    }
    let target_workspace_path = wire_path(&target.path).map_err(command_error)?;
    let ids: Vec<_> = owned.iter().map(|row| row.id).collect();
    let matches_target = |room: &GroupChatRoom| {
        room.folder_id.is_some()
            && room.folder_id == target.folder_id()
            && room.workspace_path.as_deref() == Some(target_workspace_path.as_str())
    };
    let connections = if matches_target(&room) {
        None
    } else {
        authority::reap_activity(&conn, &room.id).await?;
        super::room_run::reconcile_drained_run(&conn, &emitter, &room.id, None).await?;
        if super::room_run::open_run(&conn, &room.id)
            .await
            .map_err(DbError::from)?
            .is_some()
        {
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
        Some(connections)
    };

    let tx = authority::writer(&conn).await?;
    let current = authority::active_room(&tx, &room.id).await?;
    if let Some((approved_roots, approved_sources)) = source_scope {
        let current_owned = owned_group_conversations(&tx, &room.id).await?;
        if registered_project_roots(&tx).await? != approved_roots
            || source_projects(&tx, &current, &current_owned).await? != approved_sources
        {
            return Err(AppCommandError::permission_denied(
                "Group chat workspace authorization changed",
            ));
        }
    }
    if let Some(prior) = recovery(&tx, &room.id, Some(&request.request_id)).await? {
        check_request_hash(&prior.request_hash, &request_hash)?;
        let revision = state_rev(&tx, &current.id).await?;
        tx.commit().await.map_err(DbError::from)?;
        return Ok(finish_rebind(&conn, &data_dir, current, &prior, revision).await);
    }
    if let Some(saved) = app_metadata_service::get_value_conn(&tx, &noop_key).await? {
        let receipt: NoopReceipt = serde_json::from_str(&saved)
            .map_err(|_| AppCommandError::database_error("Invalid group chat switch receipt"))?;
        check_request_hash(&receipt.request_hash, &request_hash)?;
        tx.commit().await.map_err(DbError::from)?;
        return projected_receipt(&conn, receipt.operation_id, current).await;
    }
    check_binding_rev(&current, request.expected_binding_rev)?;
    if matches_target(&current) {
        let receipt = NoopReceipt {
            operation_id: Uuid::new_v4().to_string(),
            request_hash,
        };
        let saved = serde_json::to_string(&receipt).expect("switch receipt is serializable");
        app_metadata_service::upsert_value(&tx, &noop_key, &saved).await?;
        tx.commit().await.map_err(DbError::from)?;
        return projected_receipt(&conn, receipt.operation_id, current).await;
    }
    let connections = connections.ok_or_else(|| command_error(DbError::GroupChatSessionChanged))?;
    if super::room_run::open_run(&tx, &room.id)
        .await
        .map_err(DbError::from)?
        .is_some()
        || authority::wiki_in_use(&tx, &room.id).await?
        || authority::activity_in_use(&tx, &room.id).await?
        || send::compat_send_in_use(&tx, &room.id).await?
        || tx
            .query_one_raw(sql(
                "SELECT 1 FROM room_delivery_receipt AS delivery WHERE delivery.room_id = ? AND (
                 delivery.status IN ('queued','reserved','sending','running')
                 OR (delivery.status = 'delivery_unknown'
                     AND delivery.reason_code IN ('ack_timeout', 'response_unconfirmed'))
                 OR EXISTS (SELECT 1 FROM delegation_workspace_lease AS lease
                    WHERE lease.lease_id = delivery.lease_ref AND lease.released_at IS NULL)
             ) LIMIT 1",
                [room.id.clone().into()],
            ))
            .await
            .map_err(DbError::from)?
            .is_some()
    {
        return Err(blocking_error(AppErrorCode::SessionBusy, &ids, &[]));
    }
    tx.execute_raw(sql(
        "UPDATE group_chat_room_state SET lifecycle = 'rebinding' WHERE room_id = ?",
        [room.id.clone().into()],
    ))
    .await
    .map_err(DbError::from)?;
    let (record, revision, moved, current) = commit_rebind(
        &tx,
        &data_dir,
        current,
        &request.request_id,
        request_hash,
        target,
        target_workspace_path,
        &owned,
        web,
    )
    .await?;
    tx.commit().await.map_err(DbError::from)?;
    manager.mark_relocated(&moved);
    manager.disconnect_locked(connections).await;
    for id in moved {
        emit_conversation_upsert(&emitter, &conn, id).await;
    }
    Ok(finish_rebind(&conn, &data_dir, current, &record, revision).await)
}

pub(super) async fn authorize_web_room(
    conn: &DatabaseConnection,
    data_dir: &Path,
    room: &GroupChatRoom,
) -> Result<(), AppCommandError> {
    let paths = web_room_project_paths(conn, room).await?;
    let roots = registered_project_roots(conn).await?;
    authorize_web_projects(&roots, paths, Some(data_dir))
        .await
        .map_err(|_| command_error(room_not_found(&room.id)))?;
    let root = data_dir.to_owned();
    let wiki = room.clone();
    run_blocking(move || {
        let dir = existing_rooms_dir(&root, &wiki.id)?;
        let target = normalized_existing_prefix(Path::new(&wiki.collab_dir))?;
        ensure_wiki_access(&dir, &target, Some(&roots))
    })
    .await
    .map_err(|_| command_error(room_not_found(&room.id)))
}

pub(super) async fn web_room_project_paths(
    conn: &impl ConnectionTrait,
    room: &GroupChatRoom,
) -> Result<Vec<PathBuf>, AppCommandError> {
    let owned = owned_group_conversations(conn, &room.id).await?;
    let mut paths = source_projects(conn, room, &owned).await?;
    if let Some(pending) = recovery(conn, &room.id, None).await? {
        paths.push(PathBuf::from(pending.target_workspace_path));
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

async fn source_projects(
    conn: &impl ConnectionTrait,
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
    paths.extend(authority::legacy_workspace_scope(conn, &room.id).await?);
    if !folder_ids.is_empty() {
        let folders = folder::Entity::find()
            .filter(folder::Column::Id.is_in(folder_ids))
            .all(conn)
            .await?;
        paths.extend(folders.into_iter().map(|row| PathBuf::from(row.path)));
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

async fn finish_rebind(
    conn: &DatabaseConnection,
    data_dir: &Path,
    room: GroupChatRoom,
    record: &Recovery,
    state_rev: i64,
) -> RebindGroupChatFolderResponse {
    let mut status = GroupChatRebindStatus::Projected;
    if record.state == "committed" {
        match authority::project(conn, data_dir, false).await {
            Ok(()) => {}
            Err(error) => {
                tracing::warn!(target: "codeg_lib::group_chat::binding", room_id = %room.id, %error, "Group chat project switch committed; projection will retry");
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
    txn: &sea_orm::DatabaseTransaction,
    data_dir: &Path,
    mut room: GroupChatRoom,
    request_id: &str,
    request_hash: String,
    target: ProjectTarget,
    target_workspace_path: String,
    owned: &[conversation::Model],
    web: bool,
) -> Result<(Recovery, i64, Vec<i32>, GroupChatRoom), AppCommandError> {
    let to_rev = room
        .binding_rev
        .checked_add(1)
        .ok_or_else(|| AppCommandError::database_error("Group chat binding revision overflow"))?;
    let wiki_workspace_path = room.wiki_workspace_path.clone().or_else(|| {
        let workspace_wiki = room.wiki_location == GroupChatWikiLocation::ProjectTeamWiki
            || (room.wiki_location == GroupChatWikiLocation::Legacy
                && simplify_verbatim_path(
                    &data_dir.join("group-chats").join(&room.id).join("collab"),
                ) != Path::new(&room.collab_dir));
        workspace_wiki
            .then(|| room.workspace_path.clone())
            .flatten()
    });
    let now = timestamp(Utc::now());
    let current = owned_group_conversations(txn, &room.id).await?;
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
    let tasks = task_bindings_for_conversations(txn, &ids).await?;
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
    let target_folder_id = target.register(txn, web).await?;
    let moved = match relocate_conversations_in_txn(
        txn,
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
    txn.execute_raw(sql(
        "UPDATE group_chat_binding_recovery SET state = 'superseded', projected_at = ?
         WHERE room_id = ? AND state = 'committed'",
        [record.created_at.clone().into(), room.id.clone().into()],
    ))
    .await
    .map_err(DbError::from)?;
    txn.execute_raw(sql(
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
    if room.workspace_path.as_deref() != Some(record.target_workspace_path.as_str()) {
        for row in current.iter().filter(|row| {
            conversation_service::parse_agent_type(&row.agent_type) == AgentType::WorkBuddy
        }) {
            if let Some(binding) = authority::find_live_binding(txn, &room.id, row.id).await? {
                authority::retire_binding(txn, &binding, false).await?;
            }
        }
    }
    record.apply(&mut room);
    authority::write_room(txn, &room, "active", None).await?;
    authority::clear_legacy_workspace_scope(txn, &room.id).await?;
    authority::bump_projection(txn).await?;
    let revision = state_rev(txn, &room.id).await?;
    let room = authority::room(txn, &room.id).await?;
    Ok((record, revision, moved, room))
}

#[cfg(test)]
mod tests;
