use serde::Serialize;

use super::{authority::sql, room_run::GroupChatRuntime, *};
use crate::{
    acp::manager::ConnectionManager,
    commands::{canvas, conversations},
    db::entities::{
        folder::{self, FolderKind},
        group_chat_room_state as states, room_member_session,
    },
    models::group_chat::GroupChatScratchCleanup,
    web::event_bridge::emit_event,
};

#[derive(Serialize, Deserialize)]
enum Cleanup {
    Conversation {
        id: i32,
        scratch: Option<GroupChatScratchCleanup>,
    },
    InternalWiki,
    Finalize,
}

pub async fn resume_pending_deletions(
    conn: DatabaseConnection,
    emitter: EventEmitter,
    manager: ConnectionManager,
    data_dir: PathBuf,
) {
    let runtime = GroupChatRuntime {
        conn,
        emitter,
        manager,
        data_dir,
        web: false,
    };
    let result = async {
        authority::ensure(&runtime.conn, &runtime.data_dir).await?;
        let rows = states::Entity::find().filter(states::Column::Lifecycle.eq("deleting"))
            .all(&runtime.conn).await.map_err(DbError::from)?;
        for row in rows {
            if let Err(error) = delete_room_inner(runtime.clone(), row.room_id.clone()).await {
                if !matches!(error.code, AppErrorCode::RoomDeleting) {
                    tracing::warn!(target: "codeg_lib::group_chat::deletion", room_id = %row.room_id, %error, "Could not resume group chat deletion");
                }
            }
        }
        Ok::<_, AppCommandError>(())
    }.await;
    if let Err(error) = result {
        tracing::warn!(target: "codeg_lib::group_chat::deletion", %error, "Could not list pending group chat deletions");
    }
}

#[cfg(any(test, feature = "test-utils"))]
pub async fn delete_room_with_cleanup(
    conn: DatabaseConnection,
    emitter: EventEmitter,
    manager: ConnectionManager,
    data_dir: PathBuf,
    id: String,
) -> Result<(), AppCommandError> {
    delete_room(
        GroupChatRuntime {
            conn,
            emitter,
            manager,
            data_dir,
            web: false,
        },
        id,
    )
    .await
}

pub(super) async fn delete_room(
    runtime: GroupChatRuntime,
    id: String,
) -> Result<(), AppCommandError> {
    tokio::spawn(delete_room_inner(runtime, id))
        .await
        .map_err(|error| AppCommandError::task_execution_failed(error.to_string()))?
}

async fn delete_room_inner(runtime: GroupChatRuntime, id: String) -> Result<(), AppCommandError> {
    if !mark_deleting(&runtime, &id).await? {
        return Ok(());
    }
    let mut io_errors = 0;
    match finish_delete(&runtime, &id).await {
        Err(error) if retry_cleanup(&error, &mut io_errors) => {
            tokio::spawn(async move {
                let mut delay = Duration::from_millis(400);
                loop {
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(5));
                    match finish_delete(&runtime, &id).await {
                        Ok(()) => break,
                        Err(error) if retry_cleanup(&error, &mut io_errors) => {
                            tracing::debug!(target: "codeg_lib::group_chat::deletion", room_id = %id, %error, "Group chat deletion is pending");
                        }
                        Err(error) => {
                            tracing::warn!(target: "codeg_lib::group_chat::deletion", room_id = %id, %error, "Could not finish group chat deletion");
                            break;
                        }
                    }
                }
            });
            Err(command_error(DbError::RoomDeleting))
        }
        result => result,
    }
}

fn retry_cleanup(error: &AppCommandError, io_errors: &mut u32) -> bool {
    *io_errors = if matches!(
        error.code,
        AppErrorCode::IoError | AppErrorCode::DatabaseError
    ) {
        *io_errors + 1
    } else {
        0
    };
    match error.code {
        AppErrorCode::RoomStopping | AppErrorCode::RoomLockTimeout => true,
        AppErrorCode::DatabaseError | AppErrorCode::IoError => {
            error.retryable != Some(false) && *io_errors <= 12
        }
        _ => false,
    }
}

async fn mark_deleting(runtime: &GroupChatRuntime, id: &str) -> Result<bool, AppCommandError> {
    let GroupChatRuntime {
        conn,
        data_dir,
        web,
        ..
    } = runtime;
    authority::ensure(conn, data_dir).await?;
    let state = match authority::state_row(conn, id).await {
        Ok(state) => state,
        Err(error)
            if matches!(error.code, AppErrorCode::NotFound)
                && can_replay_delete(conn, data_dir, id, *web).await? =>
        {
            return Ok(false)
        }
        Err(error) => return Err(error),
    };
    if state.lifecycle == "deleted" {
        return if can_replay_delete(conn, data_dir, id, *web).await? {
            Ok(false)
        } else {
            Err(command_error(room_not_found(id)))
        };
    }
    if state.lifecycle == "rebinding" {
        return Err(AppCommandError::new(
            AppErrorCode::RoomRebinding,
            "Group chat project switch is in progress",
        ));
    }
    let room = authority::from_state(conn, state).await?;
    let paths = binding::web_room_project_paths(conn, &room).await?;
    let approved_roots = if *web {
        let roots = project::registered_project_roots(conn).await?;
        project::authorize_web_projects(&roots, paths.clone(), Some(data_dir))
            .await
            .map_err(|_| command_error(room_not_found(id)))?;
        Some(roots)
    } else {
        None
    };
    let encoded = serde_json::to_string(&paths)
        .map_err(io::Error::from)
        .map_err(AppCommandError::io)?;
    let gate = super::timeline::mention::lock_handoff(data_dir, id).await?;
    let tx = authority::writer(conn).await?;
    let current = authority::state_row(&tx, id).await?;
    if current.lifecycle == "deleted" {
        return Ok(false);
    }
    let current_room = authority::from_state(&tx, current.clone()).await?;
    binding::check_binding_rev(&current_room, room.binding_rev)?;
    if let Some(approved_roots) = approved_roots {
        if project::registered_project_roots(&tx).await? != approved_roots
            || binding::web_room_project_paths(&tx, &current_room).await? != paths
        {
            return Err(command_error(room_not_found(id)));
        }
    }
    if current.lifecycle == "active" || current.delete_projects_json.is_none() {
        super::timeline::revoke_mentions(&tx, id, None, "room_deleting").await?;
        tx.execute_raw(sql(
            "UPDATE group_chat_room_state SET lifecycle = 'deleting',
             delete_projects_json = COALESCE(delete_projects_json, ?),
             state_rev = state_rev + 1, updated_at = ? WHERE room_id = ?",
            [encoded.into(), timestamp(Utc::now()).into(), id.into()],
        ))
        .await
        .map_err(DbError::from)?;
        authority::bump_projection(&tx).await?;
    }
    tx.commit().await.map_err(DbError::from)?;
    drop(gate);
    crate::acp::delegation::listener::notify_tools_changed();
    authority::project_best_effort(conn, data_dir).await;
    Ok(true)
}

async fn finish_delete(runtime: &GroupChatRuntime, id: &str) -> Result<(), AppCommandError> {
    let GroupChatRuntime {
        conn,
        emitter,
        manager,
        data_dir,
        ..
    } = runtime;
    let state = authority::state_row(conn, id).await?;
    if state.lifecycle == "deleted" {
        return Ok(());
    }
    super::room_run::drain_deleted_room(runtime, id).await?;
    authority::reap_wiki_use(conn, id).await?;
    let room = authority::from_state(conn, state).await?;
    let owned = owned_rows(conn, id).await?;
    // All the room gates are already closed. Await foreign work and drivers
    // with no SQLite writer transaction open.
    for row in &owned {
        manager.disconnect_by_conversation_id(row.id).await;
    }
    authority::reap_activity(conn, id).await?;
    let data = data_dir.clone();
    let legacy_room = room.clone();
    let internal_wiki = run_blocking(move || {
        let Some(dir) = missing(rooms_dir(&data, false))? else {
            return Ok(false);
        };
        Ok(internal_legacy_room_dir(&dir, &legacy_room).is_some())
    })
    .await?;
    let tx = authority::writer(conn).await?;
    let current = authority::state_row(&tx, id).await?;
    if current.lifecycle == "deleted" {
        return Ok(());
    }
    if current.lifecycle != "deleting" || current.binding_rev != room.binding_rev {
        return Err(command_error(DbError::GroupChatSessionChanged));
    }
    if authority::wiki_in_use(&tx, id).await? {
        return Err(command_error(DbError::RoomLockTimeout));
    }
    if authority::activity_in_use(&tx, id).await?
        || super::room_run::open_run(&tx, id)
            .await
            .map_err(DbError::from)?
            .is_some()
    {
        return Err(AppCommandError::new(
            AppErrorCode::RoomStopping,
            "Group chat rounds are still stopping",
        ));
    }
    let cleanup = if current.pending_cleanup_json == "[]" {
        persist_batch_cleanup(&tx, id, internal_wiki).await?
    } else {
        serde_json::from_str(&current.pending_cleanup_json)
            .map_err(|_| AppCommandError::database_error("Invalid group chat cleanup manifest"))?
    };
    tx.commit().await.map_err(DbError::from)?;
    for item in cleanup {
        match item {
            Cleanup::Conversation { id: cid, scratch } => {
                // Each cleanup helper independently rechecks deleted ownership.
                let still_owned = conversation::Entity::find_by_id(cid)
                    .filter(conversation::Column::GroupRoomId.eq(id))
                    .filter(conversation::Column::DeletedAt.is_not_null())
                    .one(conn)
                    .await
                    .map_err(DbError::from)?
                    .is_some();
                if still_owned {
                    conversations::emit_conversation_deleted(emitter, cid);
                }
                conversations::cleanup_tabs_for_deleted_conversation(emitter, conn, cid, Some(id))
                    .await?;
                canvas::cleanup_canvas_for_deleted_conversation(emitter, conn, cid, Some(id))
                    .await?;
                if let Some(scratch) = scratch {
                    cleanup_scratch(conn, data_dir.clone(), id, scratch).await?;
                }
            }
            Cleanup::InternalWiki => {
                let data = data_dir.clone();
                let id = id.to_owned();
                run_blocking(move || {
                    let Some(dir) = missing(rooms_dir(&data, false))? else {
                        return Ok(());
                    };
                    remove_internal_wiki(&dir, &id)
                })
                .await?;
            }
            Cleanup::Finalize => {}
        }
    }
    let tx = authority::writer(conn).await?;
    let now = timestamp(Utc::now());
    let changed = tx
        .execute_raw(sql(
            "UPDATE group_chat_room_state SET lifecycle = 'deleted', pending_cleanup_json = '[]',
            deleted_at = ?, updated_at = ?, state_rev = state_rev + 1
         WHERE room_id = ? AND lifecycle = 'deleting' AND pending_cleanup_json <> '[]'",
            [now.clone().into(), now.into(), id.into()],
        ))
        .await
        .map_err(DbError::from)?;
    if changed.rows_affected() != 0 {
        authority::bump_projection(&tx).await?;
    }
    tx.commit().await.map_err(DbError::from)?;
    authority::project_best_effort(conn, data_dir).await;
    if changed.rows_affected() != 0 {
        emit_event(emitter, "group-chat://rooms-changed", ());
    }
    Ok(())
}

pub(super) fn remove_internal_wiki(dir: &Path, id: &str) -> Result<(), DbError> {
    let _parent = guard_directory(dir)?;
    let relative = single_component(id)?;
    let room = match checked_dir(dir, &relative, false) {
        Err(DbError::Validation(_)) => return Ok(()),
        path => missing(path)?,
    };
    let Some(room) = room else { return Ok(()); };
    let empty = {
        let _room = guard_directory(&room)?;
        match checked_dir(&room, Path::new("collab"), false) {
            Ok(wiki) => { missing(fs::remove_dir_all(wiki))?; }
            Err(DbError::Validation(_)) => return Ok(()),
            result => { missing(result)?; }
        }
        fs::read_dir(&room)?.next().is_none()
    };
    if empty {
        match fs::remove_dir(&room) {
            Ok(()) => {}
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

async fn owned_rows(
    conn: &impl ConnectionTrait,
    id: &str,
) -> Result<Vec<conversation::Model>, DbError> {
    Ok(conversation::Entity::find()
        .filter(conversation::Column::GroupRoomId.eq(id))
        .filter(authority::owned_conversation_binding())
        .all(conn)
        .await?)
}

async fn persist_batch_cleanup(
    tx: &sea_orm::DatabaseTransaction,
    id: &str,
    internal_wiki: bool,
) -> Result<Vec<Cleanup>, AppCommandError> {
    let mut cleanup = vec![Cleanup::Finalize];
    let rows = owned_rows(tx, id).await?;
    for row in rows {
        let binding = room_member_session::Entity::find()
            .filter(room_member_session::Column::ConversationId.eq(row.id))
            .one(tx)
            .await
            .map_err(DbError::from)?;
        if binding
            .as_ref()
            .is_some_and(|binding| binding.room_id != id || binding.ownership != "owned")
        {
            continue;
        }
        if !conversation_service::soft_delete_group_owned_in(tx, row.id, id).await? {
            continue;
        }
        if let Some(binding) = binding {
            authority::retire_binding(tx, &binding, false).await?;
        }
        let scratch = folder::Entity::find_by_id(row.folder_id)
            .one(tx)
            .await
            .map_err(DbError::from)?
            .filter(|folder| folder.kind == FolderKind::Chat)
            .map(|folder| GroupChatScratchCleanup {
                folder_id: folder.id,
                path: folder.path,
            });
        cleanup.push(Cleanup::Conversation {
            id: row.id,
            scratch,
        });
    }
    if internal_wiki {
        cleanup.push(Cleanup::InternalWiki);
    }
    tx.execute_raw(sql(
        "DELETE FROM group_chat_message WHERE room_id = ?",
        [id.into()],
    ))
    .await
    .map_err(DbError::from)?;
    send::cancel_compat_sends(tx, id).await?;
    let encoded = serde_json::to_string(&cleanup)
        .map_err(io::Error::from)
        .map_err(AppCommandError::io)?;
    tx.execute_raw(sql(
        "UPDATE group_chat_room_state SET pending_cleanup_json = ?, last_public_seq = 0,
         state_rev = state_rev + 1 WHERE room_id = ?",
        [encoded.into(), id.into()],
    ))
    .await
    .map_err(DbError::from)?;
    authority::bump_projection(tx).await?;
    Ok(cleanup)
}

async fn can_replay_delete(
    conn: &DatabaseConnection,
    data_dir: &Path,
    id: &str,
    web: bool,
) -> Result<bool, AppCommandError> {
    let saved = states::Entity::find_by_id(id)
        .one(conn)
        .await
        .map_err(DbError::from)?
        .and_then(|state| state.delete_projects_json);
    let paths: Vec<PathBuf> = if let Some(saved) = saved {
        let Ok(paths) = serde_json::from_str(&saved) else {
            return Ok(false);
        };
        paths
    } else {
        let rows = conversation::Entity::find()
            .filter(conversation::Column::GroupRoomId.eq(id))
            .filter(conversation::Column::DeletedAt.is_not_null())
            .find_also_related(folder::Entity)
            .all(conn)
            .await
            .map_err(DbError::from)?;
        if rows.is_empty() {
            return Ok(false);
        }
        let Some(paths) = rows
            .into_iter()
            .map(|(_, folder)| folder.map(|folder| PathBuf::from(folder.path)))
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(false);
        };
        paths
    };
    if !web {
        return Ok(true);
    }
    let roots = project::registered_project_roots(conn).await?;
    let data_dir = data_dir.to_owned();
    let external = run_blocking(move || {
        let mut external = Vec::new();
        for path in paths {
            let path = normalized_existing_prefix(&path)?;
            if !project::is_internal_project_dir(&data_dir, &path)? {
                external.push(path);
            }
        }
        Ok(external)
    })
    .await?;
    Ok(project::authorize_web_projects(&roots, external, None)
        .await
        .is_ok())
}

#[cfg(test)]
async fn begin_delete(
    conn: &DatabaseConnection,
    data_dir: &Path,
    id: &str,
    web: bool,
) -> Result<
    Option<(
        PathBuf,
        crate::models::group_chat::GroupChatDeleteCleanup,
        File,
    )>,
    AppCommandError,
> {
    authority::ensure(conn, data_dir).await?;
    let room = authority::room(conn, id).await?;
    if room.deleting {
        return Err(command_error(DbError::RoomDeleting));
    }
    let data = data_dir.to_owned();
    let dir = run_blocking(move || rooms_dir(&data, true)).await?;
    let lease = tempfile::tempfile().map_err(AppCommandError::io)?;
    let runtime = GroupChatRuntime {
        conn: conn.clone(),
        emitter: EventEmitter::Noop,
        manager: ConnectionManager::new(),
        data_dir: data_dir.to_owned(),
        web,
    };
    if !mark_deleting(&runtime, id).await? {
        return Ok(None);
    }
    Ok(Some((
        dir,
        crate::models::group_chat::GroupChatDeleteCleanup {
            operation_id: Uuid::new_v4().to_string(),
            conversation_id: room.conversation_id,
            scratch: None,
            legacy_collab: false,
        },
        lease,
    )))
}

async fn cleanup_scratch(
    conn: &DatabaseConnection,
    data_dir: PathBuf,
    room_id: &str,
    scratch: GroupChatScratchCleanup,
) -> Result<(), AppCommandError> {
    use sea_orm::Condition;

    // Match the frozen folder id and path. Another session may still use the
    // scratch directory (including as origin_cwd after a move).
    let tx = authority::writer(conn).await?;
    let folder = folder::Entity::find_by_id(scratch.folder_id)
        .one(&tx)
        .await
        .map_err(DbError::from)?;
    if !folder.is_some_and(|row| row.kind == FolderKind::Chat && row.path == scratch.path) {
        return Ok(());
    }
    let in_use = conversation::Entity::find()
        .filter(conversation::Column::DeletedAt.is_null())
        .filter(
            Condition::any()
                .add(conversation::Column::FolderId.eq(scratch.folder_id))
                .add(conversation::Column::OriginCwd.eq(&scratch.path)),
        )
        .one(&tx)
        .await
        .map_err(DbError::from)?;
    if in_use.is_some() {
        return Ok(());
    }
    let linked_to_todo = tx.query_one_raw(Statement::from_sql_and_values(DbBackend::Sqlite,
        "SELECT 1 FROM folder f WHERE f.id = ? AND (
            EXISTS (SELECT 1 FROM todo_goal WHERE folder_id = f.id)
            OR EXISTS (SELECT 1 FROM todo_conversation_state WHERE owner_folder_id = f.id)
            OR EXISTS (SELECT 1 FROM todo_dispatch WHERE folder_id = f.id)
            OR EXISTS (SELECT 1 FROM conversation c WHERE (c.folder_id = f.id OR c.origin_cwd = f.path)
                AND (EXISTS (SELECT 1 FROM todo_goal_conversation l WHERE l.conversation_id = c.id)
                     OR EXISTS (SELECT 1 FROM todo_dispatch_receipt r WHERE r.conversation_id = c.id))))",
        [scratch.folder_id.into()],
    )).await.map_err(DbError::from)?.is_some();
    if linked_to_todo { return Ok(()); }
    let path = scratch.path;
    let room_id = room_id.to_owned();
    let gone = run_blocking(move || remove_empty_scratch(&data_dir, &room_id, Path::new(&path))).await?;
    // A nonempty scratch still has user or agent files. Keep its hidden folder
    // registered so the ordinary recursive orphan sweep does not remove it.
    if gone {
        folder_service::retire_folder_if_unused(&tx, scratch.folder_id).await?;
    }
    tx.commit().await.map_err(DbError::from)?;
    Ok(())
}

fn remove_empty_scratch(data_dir: &Path, room_id: &str, path: &Path) -> Result<bool, DbError> {
    let root = data_dir.canonicalize()?;
    let canonical_wire = simplify_verbatim_path(&root);
    let Ok(relative) = path
        .strip_prefix(data_dir)
        .or_else(|_| path.strip_prefix(canonical_wire))
    else {
        return Ok(false);
    };
    let Some(parts) = relative
        .iter()
        .map(|part| part.to_str())
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(false);
    };
    let owned = match parts.as_slice() {
        ["chat-sessions", date, id] => {
            chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok() && Uuid::parse_str(id).is_ok()
        }
        ["group-chats", owner, "workspaces", id] => {
            *owner == room_id && id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
        }
        _ => false,
    };
    if !owned {
        return Ok(false);
    }
    let Some(path) = missing(checked_dir(&root, relative, false))? else {
        return Ok(true);
    };
    let _parent = guard_parent(&path)?;
    match fs::remove_dir(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
        Err(error) if error.kind() == ErrorKind::DirectoryNotEmpty => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_io_errors_retry_with_a_consecutive_limit() {
        let mut io_errors = 0;
        let mut error = AppCommandError::io_error("file sharing violation");
        for _ in 0..12 {
            assert!(retry_cleanup(&error, &mut io_errors));
        }
        assert!(!retry_cleanup(&error, &mut io_errors));
        let stopping = AppCommandError::new(AppErrorCode::RoomStopping, "Room stopping");
        assert!(retry_cleanup(&stopping, &mut io_errors));
        assert!(retry_cleanup(&error, &mut io_errors));
        error.retryable = Some(false);
        assert!(!retry_cleanup(&error, &mut io_errors));
    }

    #[tokio::test]
    async fn transient_database_error_hands_off_deletion_and_broadcasts_completion() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().to_owned();
        let db = fresh_in_memory_db().await;
        let room = test_prompt_room(&data, None, None);
        let broadcaster = std::sync::Arc::new(crate::web::event_bridge::WebEventBroadcaster::new());
        let mut events = broadcaster.subscribe();
        let conn = &db.conn;
        let runtime = GroupChatRuntime {
            conn: conn.clone(),
            emitter: EventEmitter::test_web_only(broadcaster),
            manager: ConnectionManager::new(),
            data_dir: data.clone(),
            web: false,
        };
        ensure_group_chat_binding(
            conn.clone(),
            runtime.emitter.clone(),
            data.clone(),
            room.id.clone(),
        )
        .await
        .unwrap();
        conn.execute_unprepared(
            "CREATE TRIGGER fail_delete BEFORE UPDATE OF pending_cleanup_json ON group_chat_room_state
             WHEN NEW.lifecycle = 'deleting' AND NEW.pending_cleanup_json <> '[]'
             BEGIN SELECT RAISE(ABORT, 'temporary deletion failure'); END",
        )
        .await
        .unwrap();
        let error = delete_room(runtime, room.id.clone())
            .await
            .unwrap_err();
        assert!(matches!(error.code, AppErrorCode::RoomDeleting));
        let sealed = authority::state_row(conn, &room.id).await.unwrap();
        assert_eq!(sealed.lifecycle, "deleting");
        assert_eq!(sealed.pending_cleanup_json, "[]");
        conn.execute_unprepared("DROP TRIGGER fail_delete")
            .await
            .unwrap();

        let event = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let event = events.recv().await.unwrap();
                if event.channel == "group-chat://rooms-changed" {
                    break event;
                }
            }
        })
        .await
        .expect("deletion finishes and invalidates the list without another request");
        assert!(event.payload.is_null());
        assert!(list_rooms(&data).unwrap().is_empty());
    }

    #[tokio::test]
    async fn group_chat_delete_timeout_continues_from_the_sql_lifecycle() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().to_owned();
        let db = fresh_in_memory_db().await;
        let room = test_prompt_room(&data, None, None);
        let binding = ensure_group_chat_binding(
            db.conn.clone(),
            EventEmitter::Noop,
            data.clone(),
            room.id.clone(),
        )
        .await
        .unwrap();
        let source = super::super::room_run::RoomRunSource {
            conn: db.conn.clone(),
            data_dir: data.clone(),
            room_id: room.id.clone(),
        };
        let run = source
            .begin(EventEmitter::Noop, None, None, None)
            .await
            .unwrap();
        let error = delete_room_with_cleanup(
            db.conn.clone(),
            EventEmitter::Noop,
            ConnectionManager::new(),
            data.clone(),
            room.id.clone(),
        )
        .await
        .unwrap_err();
        assert!(matches!(error.code, AppErrorCode::RoomDeleting));
        assert!(list_rooms(&data).unwrap()[0].deleting);
        assert_eq!(
            authority::state_row(&db.conn, &room.id)
                .await
                .unwrap()
                .lifecycle,
            "deleting"
        );
        run.finish("canceled").await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !list_rooms(&data).unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("deletion finishes without another request");
        let saved = conversation::Entity::find_by_id(binding.conversation_id)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        assert!(saved.deleted_at.is_some());
    }
    use crate::{
        acp::types::PromptInputBlock,
        db::{
            entities::{canvas_node, opened_tab},
            test_helpers::{fresh_in_memory_db, fresh_wal_pool, seed_folder},
        },
    };
    use sea_orm::{ConnectionTrait, Database};

    #[tokio::test]
    async fn deleting_room_rolls_back_the_whole_owned_batch_when_a_member_fails() {
        let data = tempfile::tempdir().unwrap();
        let db = fresh_in_memory_db().await;
        let legacy = test_prompt_room(data.path(), None, None);
        authority::ensure(&db.conn, data.path()).await.unwrap();
        let room = authority::room(&db.conn, &legacy.id).await.unwrap();
        let lead = authority::open_member(&db.conn, data.path(), &room, &room.lead)
            .await
            .unwrap();
        let member = authority::open_member(&db.conn, data.path(), &room, &room.members[0])
            .await
            .unwrap();
        authority::retire_member(&db.conn, &lead).await.unwrap();
        db.conn
            .execute_unprepared(&format!(
                "CREATE TRIGGER fail_room_batch BEFORE UPDATE OF deleted_at ON conversation
             WHEN NEW.id = {} BEGIN SELECT RAISE(ABORT, 'member delete failure'); END",
                member.conversation_id,
            ))
            .await
            .unwrap();
        let runtime = GroupChatRuntime {
            conn: db.conn.clone(),
            emitter: EventEmitter::Noop,
            manager: ConnectionManager::new(),
            data_dir: data.path().to_owned(),
            web: false,
        };
        assert!(mark_deleting(&runtime, &room.id).await.unwrap());
        assert!(finish_delete(&runtime, &room.id).await.is_err());
        for cid in [lead.conversation_id, member.conversation_id] {
            assert!(conversation::Entity::find_by_id(cid)
                .one(&db.conn)
                .await
                .unwrap()
                .unwrap()
                .deleted_at
                .is_none());
        }
        let state = authority::state_row(&db.conn, &room.id).await.unwrap();
        assert_eq!(state.lifecycle, "deleting");
        assert_eq!(state.pending_cleanup_json, "[]");
        db.conn
            .execute_unprepared("DROP TRIGGER fail_room_batch")
            .await
            .unwrap();
        finish_delete(&runtime, &room.id).await.unwrap();
        for cid in [lead.conversation_id, member.conversation_id] {
            assert!(conversation::Entity::find_by_id(cid)
                .one(&db.conn)
                .await
                .unwrap()
                .unwrap()
                .deleted_at
                .is_some());
        }
        assert_eq!(
            authority::state_row(&db.conn, &room.id)
                .await
                .unwrap()
                .lifecycle,
            "deleted"
        );
    }

    async fn pin_conversation(conn: &DatabaseConnection, cid: i32) {
        use crate::db::service::canvas_service;
        let board = canvas_service::create_board(
            conn,
            canvas_service::NewCanvasBoard {
                name: Some("Review".into()),
                description: None,
                color: None,
            },
        )
        .await
        .unwrap();
        canvas_service::create_node(
            conn,
            canvas_service::NewCanvasNode {
                board_id: board.id,
                kind: canvas_node::CanvasNodeKind::Conversation,
                folder_id: None,
                folder_group_id: None,
                agent_type: None,
                conversation_id: Some(cid),
                title: None,
                content: None,
                path: None,
                color: None,
                grid_columns: None,
                grid_rows: None,
                x: 0.0,
                y: 0.0,
                width: 200.0,
                height: 120.0,
            },
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn group_chat_delete_restarts_after_committed_soft_delete() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path();
        let db = fresh_wal_pool(data).await;
        let room = test_prompt_room(data, None, None);
        let bound = ensure_group_chat_binding(
            db.conn.clone(),
            EventEmitter::Noop,
            data.to_owned(),
            room.id.clone(),
        )
        .await
        .unwrap();
        let cid = bound.conversation_id;
        let folder_id = bound.folder_id;
        let model = conversation::Entity::find_by_id(cid)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(model.group_room_id.as_deref(), Some(room.id.as_str()));
        db.conn.execute_unprepared(&format!(
            "INSERT INTO opened_tab (folder_id, conversation_id, agent_type, position, is_active, is_pinned, created_at, updated_at)
             VALUES ({folder_id}, {cid}, 'codex', 0, 1, 0, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)"
        )).await.unwrap();
        pin_conversation(&db.conn, cid).await;
        let (_, cleanup, lease) = begin_delete(&db.conn, data, &room.id, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cleanup.conversation_id, Some(cid));
        assert!(matches!(
            begin_delete(&db.conn, data, &room.id, false)
                .await
                .unwrap_err()
                .code,
            AppErrorCode::RoomDeleting
        ));
        assert!(
            conversation_service::soft_delete_group_owned(&db.conn, cid, &room.id)
                .await
                .unwrap()
        );
        // Simulate process exit without any post-commit cleanup.
        db.conn.close().await.unwrap();
        drop(lease);
        let conn = Database::connect(format!(
            "sqlite:{}?mode=rw",
            data.join("source.db").display()
        ))
        .await
        .unwrap();
        let manager = ConnectionManager::new();
        manager
            .insert_test_connection(
                "handshake",
                AgentType::Codex,
                Some(bound.working_dir.clone().into()),
                EventEmitter::Noop,
            )
            .await;
        manager
            .get_state("handshake")
            .await
            .unwrap()
            .write()
            .await
            .selection_conversation_id = Some(cid);
        assert!(list_rooms(data).unwrap()[0].deleting);
        for _ in 0..2 {
            resume_pending_deletions(
                conn.clone(),
                EventEmitter::Noop,
                manager.clone_ref(),
                data.to_owned(),
            )
            .await;
            assert!(manager.get_state("handshake").await.is_none());
            assert!(opened_tab::Entity::find()
                .one(&conn)
                .await
                .unwrap()
                .is_none());
            assert!(canvas_node::Entity::find()
                .one(&conn)
                .await
                .unwrap()
                .is_none());
            assert!(!Path::new(&bound.working_dir).exists());
            assert!(!Path::new(&room.collab_dir).exists());
            assert!(list_rooms(data).unwrap().is_empty());
        }
        assert!(conversation_service::get_by_id(&conn, cid).await.is_err());
        assert!(
            conversation_service::list_all(&conn, None, None, None, None, None, false)
                .await
                .unwrap()
                .iter()
                .all(|row| row.id != cid)
        );
    }

    #[tokio::test]
    async fn group_chat_delete_unlinks_legacy_and_does_not_touch_its_conversation() {
        let temp = tempfile::tempdir().unwrap();
        let db = fresh_in_memory_db().await;
        let room = test_prompt_room(temp.path(), None, None);
        let folder = seed_folder(&db, "/test/normal-project").await;
        let cid = conversation_service::create(
            &db.conn,
            folder,
            AgentType::Codex,
            Some(room.title),
            None,
        )
        .await
        .unwrap()
        .id;
        let dir = rooms_dir(temp.path(), false).unwrap();
        let room = persist_binding(dir, room.id, cid, save_rooms)
            .await
            .unwrap();
        delete_room_with_cleanup(
            db.conn.clone(),
            EventEmitter::Noop,
            ConnectionManager::new(),
            temp.path().to_owned(),
            room.id,
        )
        .await
        .unwrap();
        assert!(conversation_service::get_by_id(&db.conn, cid).await.is_ok());
        assert!(list_rooms(temp.path()).unwrap().is_empty());
    }

    #[tokio::test]
    async fn group_chat_old_acp_window_is_refused_without_context() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().to_owned();
        let db = fresh_in_memory_db().await;
        let room = test_prompt_room(&data, None, None);
        let bound = ensure_group_chat_binding(
            db.conn.clone(),
            EventEmitter::Noop,
            data.clone(),
            room.id.clone(),
        )
        .await
        .unwrap();
        let cid = bound.conversation_id;
        let manager = ConnectionManager::new();
        manager
            .insert_test_connection(
                "legacy-window",
                AgentType::Codex,
                Some(PathBuf::from(&bound.working_dir)),
                EventEmitter::Noop,
            )
            .await;
        manager
            .get_state("legacy-window")
            .await
            .unwrap()
            .write()
            .await
            .selection_conversation_id = Some(cid);
        let send = |id| {
            manager.send_user_prompt(
                &db,
                "legacy-window",
                vec![PromptInputBlock::Text {
                    text: "Continue".into(),
                }],
                Some(bound.folder_id),
                id,
                None,
                None,
                None,
                None,
                None,
                &data,
                false,
            )
        };
        let (_, _, lease) = begin_delete(&db.conn, &data, &room.id, false)
            .await
            .unwrap()
            .unwrap();
        for id in [Some(cid), None] {
            let error = send(id).await.unwrap_err();
            assert_eq!(
                serde_json::to_value(error).unwrap()["code"],
                "room_deleting"
            );
        }
        assert_eq!(
            acp_connect_target(
                &db.conn,
                &data,
                Some(cid),
                AgentType::Codex,
                None,
                Some(&bound.working_dir),
            )
            .await
            .err()
            .unwrap()
            .code(),
            Some("room_deleting")
        );
        drop(lease);
        delete_room_with_cleanup(
            db.conn.clone(),
            EventEmitter::Noop,
            manager.clone_ref(),
            data.clone(),
            room.id,
        )
        .await
        .unwrap();
        assert_eq!(
            send(Some(cid)).await.unwrap_err().code(),
            Some("room_deleting")
        );
    }

    #[tokio::test]
    async fn group_chat_queued_send_rechecks_the_room_before_writing() {
        use crate::models::group_chat::{GroupChatPromptContext, GroupChatSendStatus};

        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().to_owned();
        let db = fresh_in_memory_db().await;
        let room = test_prompt_room(&data, None, None);
        let bound = ensure_group_chat_binding(
            db.conn.clone(),
            EventEmitter::Noop,
            data.clone(),
            room.id.clone(),
        )
        .await
        .unwrap();
        let task = Path::new(&room.collab_dir).join(TASK_FILE);
        let original = fs::read(&task).unwrap();
        let token = "optimistic-group-chat-delete-race";
        let send = GroupChatPrompt::register(
            &db.conn,
            GroupChatPromptSource {
                data_dir: data.clone(),
                context: GroupChatPromptContext {
                    room_id: room.id.clone(),
                    task_content: "A queued task".into(),
                    expected_binding_rev: 0,
                    mention_member_ids: None,
                },
                web: false,
            },
            token.into(),
            bound.conversation_id,
            "connection".into(),
            None,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        let (_, _, _lease) = begin_delete(&db.conn, &data, &room.id, false)
            .await
            .unwrap()
            .unwrap();
        assert!(send.receipt().attempted().await.is_err());
        assert_eq!(fs::read(task).unwrap(), original);
        let receipt = group_chat_send_receipt(&db.conn, data, room.id, token.into())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(receipt.status, GroupChatSendStatus::NotSent);
    }

    #[tokio::test]
    async fn group_chat_heals_a_side_deleted_or_missing_binding_but_propagates_db_errors() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().to_owned();
        let db = fresh_in_memory_db().await;
        let room = test_prompt_room(&data, None, None);
        let bind = || {
            ensure_group_chat_binding(
                db.conn.clone(),
                EventEmitter::Noop,
                data.clone(),
                room.id.clone(),
            )
        };
        let existing = || {
            get_group_chat_binding(
                db.conn.clone(),
                EventEmitter::Noop,
                data.clone(),
                room.id.clone(),
            )
        };
        let first = bind().await.unwrap();
        conversations::delete_conversation_with_cleanup_core(
            &EventEmitter::Noop,
            &db.conn,
            &ConnectionManager::new(),
            &data,
            first.conversation_id,
        )
        .await
        .unwrap();
        assert!(authority::room(&db.conn, &room.id)
            .await
            .unwrap()
            .conversation_id
            .is_none());
        let second = bind().await.unwrap();
        assert_ne!(first.conversation_id, second.conversation_id);
        let stale = acp_connect_target(
            &db.conn,
            &data,
            Some(first.conversation_id),
            AgentType::Codex,
            None,
            Some(&first.working_dir),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(stale.code(), Some("group_chat_session_changed"));
        conversation_service::soft_delete(&db.conn, second.conversation_id)
            .await
            .unwrap();
        assert!(existing().await.unwrap().is_none());
        assert!(authority::room(&db.conn, &room.id)
            .await
            .unwrap()
            .conversation_id
            .is_none());
        authority::project(&db.conn, &data, false).await.unwrap();
        assert_eq!(list_rooms(&data).unwrap()[0].conversation_id, None);
        let third = bind().await.unwrap();

        // A real SQL failure must leave the persisted association intact.
        let empty = Database::connect("sqlite::memory:").await.unwrap();
        let error =
            get_group_chat_binding(empty, EventEmitter::Noop, data.clone(), room.id.clone())
                .await
                .unwrap_err();
        assert!(matches!(error.code, AppErrorCode::DatabaseError));
        assert_eq!(
            authority::room(&db.conn, &room.id)
                .await
                .unwrap()
                .conversation_id,
            Some(third.conversation_id)
        );
        assert_eq!(
            list_rooms(&data).unwrap()[0].conversation_id,
            Some(third.conversation_id)
        );
    }

    #[tokio::test]
    async fn group_chat_sidebar_delete_detaches_even_if_import_restores_before_heal() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path();
        let db = fresh_in_memory_db().await;
        let room = test_prompt_room(data, None, None);
        let binding = ensure_group_chat_binding(
            db.conn.clone(),
            EventEmitter::Noop,
            data.to_owned(),
            room.id.clone(),
        )
        .await
        .unwrap();
        let cid = binding.conversation_id;

        conversations::delete_conversation_core(&db.conn, cid)
            .await
            .unwrap();
        let project = seed_folder(&db, "/test/restored-project").await;
        assert!(
            conversation_service::restore_soft_deleted(&db.conn, cid, project)
                .await
                .unwrap()
        );

        assert!(authority::room(&db.conn, &room.id)
            .await
            .unwrap()
            .conversation_id
            .is_none());
        let restored = conversation::Entity::find_by_id(cid)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.folder_id, project);
        assert!(restored.group_room_id.is_none());
        assert!(restored.deleted_at.is_none());

        // An old cleanup retried after import must leave the new pin alone.
        pin_conversation(&db.conn, cid).await;
        canvas::cleanup_canvas_for_deleted_conversation(
            &EventEmitter::Noop,
            &db.conn,
            cid,
            Some(&room.id),
        )
        .await
        .unwrap();
        assert!(canvas_node::Entity::find()
            .filter(canvas_node::Column::ConversationId.eq(cid))
            .one(&db.conn)
            .await
            .unwrap()
            .is_some());

        let fresh = ensure_group_chat_binding(
            db.conn.clone(),
            EventEmitter::Noop,
            data.to_owned(),
            room.id,
        )
        .await
        .unwrap();
        assert_ne!(fresh.conversation_id, cid);
    }

    #[tokio::test]
    async fn group_chat_delete_internal_wiki_preserves_workspace_and_ref_attachment() {
        use crate::db::service::todo_service;
        use crate::models::todo::{AddTodoAttachmentPathsRequest, CreateTodoGoalRequest};

        let data = tempfile::tempdir().unwrap();
        let db = fresh_in_memory_db().await;
        let room = test_prompt_room(data.path(), None, None);
        let binding = ensure_group_chat_binding(
            db.conn.clone(),
            EventEmitter::Noop,
            data.path().to_owned(),
            room.id.clone(),
        )
        .await
        .unwrap();
        let workspace = Path::new(&binding.working_dir);
        let wiki = Path::new(&room.collab_dir);
        assert!(workspace.starts_with(wiki.parent().unwrap().join("workspaces")));
        let output = workspace.join("agent-output.txt");
        fs::write(&output, "keep this attachment").unwrap();
        let goal = todo_service::create_goal(
            &db,
            data.path(),
            serde_json::from_value::<CreateTodoGoalRequest>(serde_json::json!({
                "title": "Retain workspace output"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        let attachments = todo_service::add_attachment_paths(
            &db,
            data.path(),
            &goal.id,
            AddTodoAttachmentPathsRequest {
                paths: vec![output.to_string_lossy().into_owned()],
                storage_mode: "ref".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(attachments.len(), 1);

        delete_room_with_cleanup(
            db.conn.clone(),
            EventEmitter::Noop,
            ConnectionManager::new(),
            data.path().to_owned(),
            room.id,
        )
        .await
        .unwrap();

        assert!(!wiki.exists());
        assert_eq!(fs::read(output).unwrap(), b"keep this attachment");
        assert_eq!(
            todo_service::get_attachment_goal_id(&db, &attachments[0].id)
                .await
                .unwrap(),
            goal.id,
        );
    }

    #[tokio::test]
    async fn group_chat_delete_preserves_nonempty_scratch_and_external_wiki() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let project = temp.path().join("project");
        fs::create_dir(&project).unwrap();
        let db = fresh_in_memory_db().await;
        let room = test_prompt_room(&data, None, Some(&project));
        let bound = ensure_group_chat_binding(
            db.conn.clone(),
            EventEmitter::Noop,
            data.clone(),
            room.id.clone(),
        )
        .await
        .unwrap();
        let file = Path::new(&bound.working_dir).join("agent-output.txt");
        fs::write(&file, "keep").unwrap();
        let transcript = temp.path().join("agent.jsonl");
        fs::write(&transcript, "keep").unwrap();
        delete_room_with_cleanup(
            db.conn.clone(),
            EventEmitter::Noop,
            ConnectionManager::new(),
            data.clone(),
            room.id,
        )
        .await
        .unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"keep");
        assert_eq!(fs::read(transcript).unwrap(), b"keep");
        assert!(project.is_dir());
        assert!(Path::new(&room.collab_dir).join(TASK_FILE).is_file());
        assert_eq!(
            conversations::gc_orphan_chat_dirs_core_with_threshold(&db.conn, &data, Duration::ZERO)
                .await
                .unwrap(),
            0,
        );
        assert!(file.exists());
    }
}
