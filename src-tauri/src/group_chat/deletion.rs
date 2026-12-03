use super::*;
use crate::{
    acp::manager::ConnectionManager,
    commands::{canvas, conversations},
    db::entities::folder::{self, FolderKind},
    models::group_chat::{GroupChatDeleteCleanup, GroupChatScratchCleanup},
};

pub(crate) async fn resume_pending_deletions(
    conn: DatabaseConnection,
    emitter: EventEmitter,
    manager: ConnectionManager,
    data_dir: PathBuf,
) {
    let dir = data_dir.clone();
    let rooms = match run_blocking(move || list_rooms(&dir)).await {
        Ok(rooms) => rooms,
        Err(error) => {
            tracing::warn!(%error, "Could not list group chats to resume pending deletions");
            return;
        }
    };
    for room in rooms.into_iter().filter(|room| room.deleting) {
        let id = room.id;
        if let Err(error) = delete_room_with_cleanup(
            conn.clone(),
            emitter.clone(),
            manager.clone_ref(),
            data_dir.clone(),
            id.clone(),
        )
        .await
        {
            tracing::warn!(room_id = %id, %error, "Could not resume pending group chat deletion");
        }
    }
}

pub(crate) async fn delete_room_with_cleanup(
    conn: DatabaseConnection,
    emitter: EventEmitter,
    manager: ConnectionManager,
    data_dir: PathBuf,
    id: String,
) -> Result<(), AppCommandError> {
    // A window closing or a lost HTTP response must not cancel cleanup.
    tokio::spawn(delete_room_inner(conn, emitter, manager, data_dir, id))
        .await
        .map_err(|error| AppCommandError::task_execution_failed(error.to_string()))?
}

async fn delete_room_inner(
    conn: DatabaseConnection,
    emitter: EventEmitter,
    manager: ConnectionManager,
    data_dir: PathBuf,
    id: String,
) -> Result<(), AppCommandError> {
    let Some((dir, cleanup, _lease)) = begin_delete(&conn, &data_dir, &id).await? else {
        return Ok(());
    };

    // Disconnect and receipt settlement can themselves need .room.
    if let Some(cid) = cleanup.conversation_id {
        // A retry may arrive after the user explicitly restored the row.
        if owned_acp_target(&conn, &data_dir, cid)
            .await?
            .is_some_and(|target| target.room_id == id)
        {
            manager.disconnect_by_conversation_id(cid).await;
        }
        if conversation_service::soft_delete_group_owned(&conn, cid, &id).await? {
            conversations::emit_conversation_deleted(&emitter, cid);
            conversations::cleanup_tabs_for_deleted_conversation(&emitter, &conn, cid, Some(&id))
                .await?;
            canvas::cleanup_canvas_for_deleted_conversation(&emitter, &conn, cid, Some(&id))
                .await?;
            if let Some(scratch) = cleanup.scratch {
                cleanup_scratch(&conn, data_dir.clone(), scratch).await?;
            }
        } else {
            tracing::info!(room_id = %id, conversation_id = cid, "Group chat conversation ownership was released");
        }
    }
    if cleanup.legacy_collab {
        let dir = dir.clone();
        let id = id.clone();
        run_blocking(move || {
            let _parent = guard_directory(&dir)?;
            let relative = single_component(&id)?;
            missing((|| {
                let path = checked_dir(&dir, &relative, false)?;
                fs::remove_dir_all(path).map_err(DbError::from)
            })())?;
            Ok(())
        })
        .await?;
    }
    let after_cleanup = |mut error: AppCommandError| {
        if matches!(error.code, AppErrorCode::RoomLockTimeout) {
            error.retryable = Some(false);
        }
        error
    };
    let (_, _room_lock) = lock_registered_room(&data_dir, &id)
        .await
        .map_err(after_cleanup)?;
    with_registry(&dir, move |dir| {
        let mut rooms = load_rooms(dir)?;
        if let Some(index) = rooms.iter().position(|room| room.id == id) {
            let room = &rooms[index];
            if !room.deleting
                || !room
                    .delete_cleanup
                    .as_ref()
                    .is_some_and(|frozen| frozen.operation_id == cleanup.operation_id)
            {
                return Err(DbError::GroupChatSessionChanged);
            }
            rooms.remove(index);
            save_rooms(dir, &rooms)?;
        }
        Ok(())
    })
    .await
    .map_err(after_cleanup)
}

/// Returns an execution lease that survives releasing .room. The OS releases
/// it on process exit, so any later delete can resume the same frozen plan.
async fn begin_delete(
    conn: &DatabaseConnection,
    data_dir: &Path,
    id: &str,
) -> Result<Option<(PathBuf, GroupChatDeleteCleanup, File)>, AppCommandError> {
    let (dir, _room_lock) = match lock_registered_room(data_dir, id).await {
        Ok(lock) => lock,
        Err(error) if matches!(error.code, AppErrorCode::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut room = match read_room(&dir, id).await {
        Ok(room) => room,
        Err(error) if matches!(error.code, AppErrorCode::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    let path = dir.join(format!(".cleanup-{}.lock", room_key(id)));
    let lease = run_blocking(move || open_lock_file(&path)).await?;
    match lease.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Err(command_error(DbError::RoomDeleting)),
        Err(std::fs::TryLockError::Error(error)) => return Err(AppCommandError::io(error)),
    }
    if room.deleting {
        if let Some(cleanup) = room.delete_cleanup {
            return Ok(Some((dir, cleanup, lease)));
        }
    } else {
        room = binding::recover_under_lock(conn, &dir, room).await?;
    }

    let mut owned = conversation::Entity::find().filter(conversation::Column::GroupRoomId.eq(id));
    if let Some(cid) = room.conversation_id {
        owned = owned.filter(conversation::Column::Id.eq(cid));
    } else {
        // Recover a first bind interrupted between the insert and projection.
        owned = owned.filter(conversation::Column::DeletedAt.is_null());
    }
    let owned = owned.one(conn).await.map_err(DbError::from)?;
    let scratch = if let Some(row) = &owned {
        folder::Entity::find_by_id(row.folder_id)
            .one(conn)
            .await
            .map_err(DbError::from)?
            .filter(|folder| folder.kind == FolderKind::Chat)
            .map(|folder| GroupChatScratchCleanup {
                folder_id: folder.id,
                path: folder.path,
            })
    } else {
        None
    };
    let cleanup = GroupChatDeleteCleanup {
        operation_id: Uuid::new_v4().to_string(),
        conversation_id: owned.map(|row| row.id),
        scratch,
        legacy_collab: internal_legacy_room_dir(&dir, &room).is_some(),
    };
    let frozen = cleanup.clone();
    let id = id.to_owned();
    with_registry(&dir, move |dir| {
        let mut rooms = load_rooms(dir)?;
        let current = rooms
            .iter_mut()
            .find(|current| current.id == id)
            .ok_or_else(|| room_not_found(&id))?;
        current.deleting = true;
        current.delete_cleanup = Some(frozen);
        current.updated_at = timestamp(Utc::now());
        save_rooms(dir, &rooms)
    })
    .await?;
    if let Some(cid) = room
        .conversation_id
        .filter(|_| cleanup.conversation_id.is_none())
    {
        tracing::info!(room_id = %room.id, conversation_id = cid, "Unlinked a group chat conversation without room ownership");
    }
    Ok(Some((dir, cleanup, lease)))
}

async fn cleanup_scratch(
    conn: &DatabaseConnection,
    data_dir: PathBuf,
    scratch: GroupChatScratchCleanup,
) -> Result<(), AppCommandError> {
    use sea_orm::Condition;

    // Match the frozen folder id and path. Another session may still use the
    // scratch directory (including as origin_cwd after a move).
    let folder = folder::Entity::find_by_id(scratch.folder_id)
        .one(conn)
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
        .one(conn)
        .await
        .map_err(DbError::from)?;
    if in_use.is_some() {
        return Ok(());
    }
    let path = scratch.path;
    let gone = run_blocking(move || remove_empty_scratch(&data_dir, Path::new(&path))).await?;
    // A nonempty scratch still has user or agent files. Keep its hidden folder
    // registered so the ordinary recursive orphan sweep does not remove it.
    if gone {
        folder_service::retire_folder_if_unused(conn, scratch.folder_id).await?;
    }
    Ok(())
}

fn remove_empty_scratch(data_dir: &Path, path: &Path) -> Result<bool, DbError> {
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
    let ["chat-sessions", date, id] = parts.as_slice() else {
        return Ok(false);
    };
    if chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d").is_err() || Uuid::parse_str(id).is_err()
    {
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
    use crate::{
        acp::types::PromptInputBlock,
        db::{
            entities::{canvas_node, opened_tab},
            test_helpers::{fresh_in_memory_db, fresh_wal_pool, seed_folder},
        },
    };
    use sea_orm::{ConnectionTrait, Database};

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
        let board = canvas::canvas_create_board_core(
            &EventEmitter::Noop,
            &db,
            canvas::CreateCanvasBoard {
                name: Some("Review".into()),
                description: None,
                color: None,
            },
        )
        .await
        .unwrap();
        canvas::canvas_create_node_core(
            &EventEmitter::Noop,
            &db,
            canvas::CreateCanvasNode {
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
        let (_, cleanup, lease) = begin_delete(&db.conn, data, &room.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cleanup.conversation_id, Some(cid));
        assert!(matches!(
            begin_delete(&db.conn, data, &room.id)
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
            )
        };
        let (_, _, lease) = begin_delete(&db.conn, &data, &room.id)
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
        let (_, _, _lease) = begin_delete(&db.conn, &data, &room.id)
            .await
            .unwrap()
            .unwrap();
        assert!(send.receipt().attempted().await.is_err());
        assert_eq!(fs::read(task).unwrap(), original);
        let receipt = group_chat_send_receipt(data, room.id, token.into())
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
        assert_eq!(list_rooms(&data).unwrap()[0].conversation_id, None);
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

        heal_deleted_conversation(data, cid).await.unwrap();
        assert_eq!(list_rooms(data).unwrap()[0].conversation_id, None);
        let restored = conversation::Entity::find_by_id(cid)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(restored.folder_id, project);
        assert!(restored.group_room_id.is_none());
        assert!(restored.deleted_at.is_none());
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
