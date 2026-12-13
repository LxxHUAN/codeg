use axum::{http::StatusCode, response::IntoResponse};

use super::*;
use crate::{
    acp::types::{AcpEvent, ConnectionStatus, PromptInputBlock},
    acp_transcript::{self, TranscriptHeader},
    db::{
        service::work_task_service,
        test_helpers::{fresh_in_memory_db, fresh_wal_pool},
        AppDatabase,
    },
    models::{
        group_chat::{GroupChatFolderTarget, GroupChatPromptContext},
        WorkTaskDraft,
    },
};

struct Fixture {
    _temp: tempfile::TempDir,
    db: AppDatabase,
    data: PathBuf,
    a: PathBuf,
    b: PathBuf,
    manager: ConnectionManager,
}

impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let db = fresh_wal_pool(temp.path()).await;
        let data = temp.path().join("data");
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        for path in [&data, &a, &b] {
            fs::create_dir(path).unwrap();
        }
        Self {
            _temp: temp,
            db,
            data,
            a,
            b,
            manager: ConnectionManager::new(),
        }
    }

    async fn create(&self, path: Option<&Path>) -> GroupChatRoom {
        let mut request = super::super::room_request("Room", path);
        request.lead.agent_type = "codex".into();
        create_group_chat_room(&self.db.conn, self.data.clone(), request, false)
            .await
            .unwrap()
    }

    async fn bind(&self, room: &GroupChatRoom) -> GroupChatBinding {
        ensure_group_chat_binding(
            self.db.conn.clone(),
            EventEmitter::Noop,
            self.data.clone(),
            room.id.clone(),
        )
        .await
        .unwrap()
    }

    fn request(&self, room: &GroupChatRoom, id: &str, path: &Path) -> RebindGroupChatFolderRequest {
        RebindGroupChatFolderRequest {
            room_id: room.id.clone(),
            request_id: id.into(),
            expected_binding_rev: room.binding_rev,
            target: GroupChatFolderTarget {
                folder_id: None,
                path: Some(path.to_str().unwrap().into()),
            },
        }
    }

    async fn run(
        &self,
        request: RebindGroupChatFolderRequest,
    ) -> Result<RebindGroupChatFolderResponse, AppCommandError> {
        rebind_folder(
            self.db.conn.clone(),
            EventEmitter::Noop,
            self.manager.clone_ref(),
            self.data.clone(),
            request,
            false,
        )
        .await
    }

    async fn wait_for_compat_release(&self, room_id: &str) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while authority::activity_in_use(&self.db.conn, room_id)
                .await
                .unwrap()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the retained receipt must release its SQLite reservation");
    }

    async fn connect_stub(
        &self,
        manager: &ConnectionManager,
        id: &str,
        binding: &GroupChatBinding,
        status: ConnectionStatus,
    ) {
        manager
            .insert_test_connection(
                id,
                AgentType::Codex,
                Some(PathBuf::from(&binding.working_dir)),
                EventEmitter::Noop,
            )
            .await;
        let stored = manager.get_state(id).await.unwrap();
        let mut state = stored.write().await;
        state.selection_conversation_id = Some(binding.conversation_id);
        state.external_id = binding.session_id.clone();
        state.group_chat_binding_rev = Some(binding.room.binding_rev);
        state.status = status;
    }
}

#[tokio::test]
async fn group_chat_rebind_heals_an_open_run_whose_foreground_and_children_are_released() {
    let f = Fixture::new().await;
    let room = f.create(Some(&f.a)).await;
    let source = crate::group_chat::room_run::RoomRunSource {
        conn: f.db.conn.clone(),
        room_id: room.id.clone(),
        data_dir: f.data.clone(),
    };
    let run = source
        .begin(EventEmitter::Noop, None, None, None)
        .await
        .unwrap();
    run.finish("end_turn").await;
    f.db.conn
        .execute_raw(sql(
            "UPDATE room_run SET state = 'collecting', finished_at = NULL
         WHERE room_id = ? AND run_id = ?",
            [room.id.clone().into(), run.run_id.clone().into()],
        ))
        .await
        .unwrap();
    let rebound = f
        .run(f.request(&room, "move-drained-room", &f.b))
        .await
        .unwrap();
    assert_eq!(rebound.room.binding_rev, room.binding_rev + 1);
    assert!(crate::group_chat::room_run::open_run(&f.db.conn, &room.id)
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn group_chat_rebind_rejects_app_managed_project_directories() {
    let f = Fixture::new().await;
    let room = f.create(None).await;
    let other = f.create(None).await;
    for path in [
        f.data.join("group-chats").join(other.id).join("sub"),
        f.data.join("chat-sessions").join("sub"),
    ] {
        fs::create_dir_all(&path).unwrap();
        let error = f
            .run(f.request(&room, "internal-target", &path))
            .await
            .unwrap_err();
        assert!(matches!(error.code, AppErrorCode::InvalidInput));
        assert_eq!(error.into_response().status(), StatusCode::BAD_REQUEST);
    }
    assert!(folder_service::list_all_folder_details(&f.db.conn)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        find_room(&rooms_dir(&f.data, false).unwrap(), &room.id).unwrap(),
        room
    );
}

#[tokio::test]
async fn group_chat_web_registration_rechecks_a_soft_deleted_root() {
    let f = Fixture::new().await;
    folder_service::add_folder(&f.db.conn, f.a.to_str().unwrap())
        .await
        .unwrap();
    let path = f.a.join("nested");
    fs::create_dir(&path).unwrap();
    let target = ProjectTarget::resolve(&f.db.conn, &f.data, None, path.to_str(), true)
        .await
        .unwrap()
        .unwrap();
    let roots = registered_project_roots(&f.db.conn).await.unwrap();
    authorize_web_projects(&roots, vec![target.path.clone()], None)
        .await
        .unwrap();
    folder_service::remove_folder(&f.db.conn, f.a.to_str().unwrap())
        .await
        .unwrap();

    let txn = f.db.conn.begin().await.unwrap();
    txn.execute_unprepared("UPDATE folder SET id = id WHERE 0")
        .await
        .unwrap();
    let error = target.register(&txn, true).await.unwrap_err();
    assert!(matches!(error.code, AppErrorCode::PermissionDenied));
    txn.rollback().await.unwrap();
    assert!(registered_project_roots(&f.db.conn)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn group_chat_channel_prompt_holds_a_send_lease_and_rejects_the_old_binding() {
    use crate::acp::connection::ConnectionCommand;

    let f = Fixture::new().await;
    let room = f.create(Some(&f.a)).await;
    let binding = f.bind(&room).await;
    let channel_manager = ConnectionManager::new();
    let _stack = crate::app_state::build_delegation_stack(
        &channel_manager,
        f.db.conn.clone(),
        f.data.clone(),
        None,
    );
    let id = "channel-session";
    let mut commands = channel_manager
        .insert_test_connection_live(
            id,
            AgentType::Codex,
            Some(PathBuf::from(&binding.working_dir)),
            EventEmitter::Noop,
        )
        .await;
    let state = channel_manager.get_state(id).await.unwrap();
    {
        let mut state = state.write().await;
        state.selection_conversation_id = Some(binding.conversation_id);
        state.group_chat_binding_rev = Some(binding.room.binding_rev);
    }
    let send = || {
        channel_manager.send_prompt(
            id,
            vec![PromptInputBlock::Text {
                text: "Follow-up".into(),
            }],
            crate::acp::prompt_admission::PromptSource::chat_channel(),
        )
    };
    let switch = f.request(&binding.room, "switch", &f.b);
    send().await.unwrap().into_result().unwrap();
    let ConnectionCommand::Prompt {
        receipt: Some(receipt),
        ..
    } = commands.try_recv().unwrap()
    else {
        panic!("room prompt must carry its durable round receipt");
    };
    let busy = f.run(switch.clone()).await.unwrap_err();
    assert!(matches!(busy.code, AppErrorCode::SessionBusy));

    // The fake connection bypasses the driver that settles the round.
    receipt.finish_room_run("end_turn", None).await;
    drop(receipt);
    state.write().await.apply_event(&AcpEvent::TurnComplete {
        origin: Default::default(),
        session_id: "session".into(),
        stop_reason: "end_turn".into(),
        agent_type: "codex".into(),
    });
    f.wait_for_compat_release(&room.id).await;
    assert_eq!(f.run(switch).await.unwrap().binding_rev, 1);
    assert_eq!(
        send().await.unwrap_err().code(),
        Some("binding_rev_conflict")
    );
    assert!(commands.try_recv().is_err());
}

#[tokio::test]
async fn group_chat_rebind_moves_in_place_and_fences_active_and_handshaking_connections() {
    let f = Fixture::new().await;
    let room = f.create(None).await;
    let mut binding = f.bind(&room).await;
    let cid = binding.conversation_id;
    assert!(claim_agent_session(
        &f.db.conn,
        cid,
        binding.folder_id,
        AgentType::Codex,
        "old-session"
    )
    .await
    .unwrap());
    binding.session_id = Some("old-session".into());
    let other_process = ConnectionManager::new();
    f.connect_stub(&f.manager, "idle", &binding, ConnectionStatus::Connected)
        .await;
    f.connect_stub(
        &f.manager,
        "opening",
        &binding,
        ConnectionStatus::Connecting,
    )
    .await;
    f.connect_stub(
        &other_process,
        "stale",
        &binding,
        ConnectionStatus::Connected,
    )
    .await;
    let initial_state_rev = state_rev(&f.db.conn, &room.id).await.unwrap();
    let a = f.request(&room, "first", &f.a);
    let first = f.run(a.clone()).await.unwrap();
    assert_eq!(first.status, GroupChatRebindStatus::Projected);
    assert_eq!(first.room.conversation_id, Some(cid));
    assert_eq!(first.room.collab_dir, room.collab_dir);
    assert_eq!(first.room.binding_rev, 1);
    assert_eq!(first.state_rev, initial_state_rev + 1);
    assert!(
        !folder_service::is_open(&f.db.conn, first.room.folder_id.unwrap())
            .await
            .unwrap()
    );
    for id in ["idle", "opening"] {
        assert!(f.manager.get_state(id).await.is_none(), "{id} still active");
    }
    let replay = f.run(a.clone()).await.unwrap();
    assert_eq!(replay.operation_id, first.operation_id);
    let mut changed = a;
    changed.target.path = Some(f.b.to_string_lossy().into_owned());
    assert!(matches!(
        f.run(changed).await.unwrap_err().code,
        AppErrorCode::IdempotencyConflict
    ));
    assert!(matches!(
        f.run(f.request(&room, "wrong-revision", &f.b))
            .await
            .unwrap_err()
            .code,
        AppErrorCode::BindingRevConflict
    ));
    let no_change_request = f.request(&first.room, "same-folder", &f.a);
    let no_change = f.run(no_change_request.clone()).await.unwrap();
    assert_eq!(no_change.binding_rev, 1);
    assert_eq!(no_change.state_rev, first.state_rev);
    assert!(matches!(
        f.run(f.request(&first.room, "same-folder", &f.b))
            .await
            .unwrap_err()
            .code,
        AppErrorCode::IdempotencyConflict
    ));

    let b = f.run(f.request(&first.room, "to-b", &f.b)).await.unwrap();
    let repeated = f.run(no_change_request).await.unwrap();
    assert_eq!(repeated.operation_id, no_change.operation_id);
    assert_eq!(repeated.binding_rev, b.room.binding_rev);
    assert_eq!(repeated.room.workspace_path, b.room.workspace_path);
    let wire = serde_json::to_value(&b).unwrap();
    assert_eq!(wire["bindingRev"], "2");
    assert_eq!(wire["stateRev"], (first.state_rev + 1).to_string());
    assert_eq!(wire["room"]["bindingRev"], "2");
    let actual = f.bind(&b.room).await;
    assert_eq!(actual.session_id.as_deref(), Some("old-session"));
    assert_eq!(actual.conversation_id, cid);
    assert_eq!(
        Path::new(&actual.working_dir).canonicalize().unwrap(),
        f.b.canonicalize().unwrap()
    );
    let row = conversation::Entity::find_by_id(cid)
        .one(&f.db.conn)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        row.origin_cwd.as_deref(),
        Some(binding.working_dir.as_str())
    );
    assert_eq!(row.kind, ConversationKind::Regular);
    assert_eq!(row.group_room_id.as_deref(), Some(room.id.as_str()));
    // Old ordinary ACP clients can omit all group context. The persisted
    // generation still invalidates the one that was in a different process.
    let stale = other_process
        .send_user_prompt(
            &f.db,
            "stale",
            vec![PromptInputBlock::Text {
                text: "Old window".into(),
            }],
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            &f.data,
            false,
        )
        .await
        .unwrap_err();
    assert_eq!(
        serde_json::to_value(stale).unwrap()["code"],
        "binding_rev_conflict"
    );
    assert!(acp_connect_target(
        &f.db.conn,
        &f.data,
        Some(cid),
        AgentType::Codex,
        Some("old-session"),
        Some(&binding.working_dir)
    )
    .await
    .is_err());
    let target = acp_connect_target(
        &f.db.conn,
        &f.data,
        Some(cid),
        AgentType::Codex,
        Some("old-session"),
        Some(&actual.working_dir),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(target.binding_rev, Some(2));
    assert_eq!(target.folder_id, b.room.folder_id.unwrap());
}

#[tokio::test]
async fn group_chat_rebind_refuses_tasks_live_senders_and_busy_connections() {
    let f = Fixture::new().await;
    let room = f.create(Some(&f.a)).await;
    let binding = f.bind(&room).await;
    let initial_state_rev = state_rev(&f.db.conn, &room.id).await.unwrap();
    let cid = binding.conversation_id;
    let task = work_task_service::create(
        &f.db.conn,
        WorkTaskDraft {
            folder_id: binding.folder_id,
            title: "Task owner".into(),
            config: json!({
                "display_text": "test",
                "prompt_blocks": [{ "type": "text", "text": "test" }],
            }),
        },
    )
    .await
    .unwrap();
    f.db.conn
        .execute_raw(sql(
            "UPDATE work_task SET conversation_id = ? WHERE id = ?",
            [cid.into(), task.id.into()],
        ))
        .await
        .unwrap();
    let request = f.request(&room, "move", &f.b);
    let error = f.run(request.clone()).await.unwrap_err();
    assert_eq!(error.clone().into_response().status(), StatusCode::CONFLICT);
    assert_eq!(
        serde_json::to_value(error).unwrap(),
        json!({
            "code":"room_task_owned", "message":"A task owns a group chat conversation",
            "data":{"blockingConversationIds":[cid], "taskIds":[task.id.to_string()]}
        })
    );
    f.db.conn
        .execute_raw(sql(
            "UPDATE work_task SET deleted_at = ? WHERE id = ?",
            [timestamp(Utc::now()).into(), task.id.into()],
        ))
        .await
        .unwrap();

    let lease = authority::reserve_wiki(&f.db.conn, &f.data, &room.id)
        .await
        .unwrap();
    let error = f.run(request.clone()).await.unwrap_err();
    assert!(matches!(error.code, AppErrorCode::SessionBusy));
    assert_eq!(error.clone().into_response().status(), StatusCode::CONFLICT);
    assert_eq!(
        error.data.as_deref(),
        Some(&json!({"blockingConversationIds":[cid], "taskIds":[]}))
    );
    lease.release().await.unwrap();

    f.connect_stub(&f.manager, "working", &binding, ConnectionStatus::Prompting)
        .await;
    assert!(matches!(
        f.run(request.clone()).await.unwrap_err().code,
        AppErrorCode::SessionBusy
    ));
    assert_eq!(
        state_rev(&f.db.conn, &room.id).await.unwrap(),
        initial_state_rev
    );
    assert!(recovery(&f.db.conn, &room.id, Some("move"))
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        folder_service::list_all_folder_details(&f.db.conn)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(f.bind(&room).await.folder_id, binding.folder_id);
    f.manager.disconnect("working").await.unwrap();
    assert_eq!(f.run(request).await.unwrap().binding_rev, 1);
}

#[tokio::test]
async fn group_chat_rebind_fences_background_delegation_across_managers() {
    use crate::acp::connection::ConnectionCommand;

    let f = Fixture::new().await;
    let room = f.create(Some(&f.a)).await;
    let binding = f.bind(&room).await;
    let mut commands = f
        .manager
        .insert_test_connection_live(
            "parent",
            AgentType::Codex,
            Some(PathBuf::from(&binding.working_dir)),
            EventEmitter::Noop,
        )
        .await;
    let state = f.manager.get_state("parent").await.unwrap();
    {
        let mut state = state.write().await;
        state.conversation_id = Some(binding.conversation_id);
        state.external_id = Some("agent-session".into());
        state.group_chat_background_scan = Some(0);
    }
    f.manager
        .send_user_prompt(
            &f.db,
            "parent",
            vec![PromptInputBlock::Text {
                text: "Delegate".into(),
            }],
            Some(binding.folder_id),
            Some(binding.conversation_id),
            None,
            None,
            Some(false),
            None,
            None,
            &f.data,
            false,
        )
        .await
        .unwrap()
        .into_result()
        .unwrap();
    let ConnectionCommand::Prompt {
        receipt: Some(receipt),
        ..
    } = commands.try_recv().unwrap()
    else {
        panic!("room prompt must carry its durable round receipt");
    };
    receipt.finish_room_run("end_turn", None).await;
    {
        let mut state = state.write().await;
        state.apply_event(&AcpEvent::TurnComplete {
            origin: Default::default(),
            session_id: "agent-session".into(),
            stop_reason: "end_turn".into(),
            agent_type: "codex".into(),
        });
    }
    drop(receipt); // The parent transport released its turn receipt.
    assert!(authority::activity_in_use(&f.db.conn, &room.id)
        .await
        .unwrap());

    let peer = ConnectionManager::new();
    let switch = || {
        rebind_folder(
            f.db.conn.clone(),
            EventEmitter::Noop,
            peer.clone_ref(),
            f.data.clone(),
            f.request(&room, "peer-move", &f.b),
            false,
        )
    };
    assert!(matches!(
        switch().await.unwrap_err().code,
        AppErrorCode::SessionBusy
    ));
    {
        let mut state = state.write().await;
        // The work becomes visible after the foreground completion.
        state.apply_event(&AcpEvent::DelegationChildRunning {
            child_connection_id: "child".into(),
            running: true,
        });
        let completed_turn = state.group_chat_pending_scan().unwrap();
        state.finish_group_chat_scan(completed_turn);
    }
    assert!(matches!(
        switch().await.unwrap_err().code,
        AppErrorCode::SessionBusy
    ));
    state
        .write()
        .await
        .apply_event(&AcpEvent::DelegationChildRunning {
            child_connection_id: "child".into(),
            running: false,
        });
    f.wait_for_compat_release(&room.id).await;
    assert_eq!(switch().await.unwrap().binding_rev, 1);
}

#[tokio::test]
async fn group_chat_rebind_rotates_workbuddy_and_keeps_its_previous_native_session() {
    let f = Fixture::new().await;
    let mut request = super::super::room_request("Transcript room", Some(&f.a));
    let agent = AgentType::WorkBuddy;
    request.lead.agent_type = agent.as_wire().into_owned();
    let room = create_group_chat_room(&f.db.conn, f.data.clone(), request, false)
        .await
        .unwrap();
    let binding = f.bind(&room).await;
    let cid = binding.conversation_id;
    assert!(
        claim_agent_session(&f.db.conn, cid, binding.folder_id, agent, "old")
            .await
            .unwrap()
    );
    let switched = f
        .run(f.request(&room, "new-workspace", &f.b))
        .await
        .unwrap();
    let new = f.bind(&switched.room).await;
    assert_ne!(new.conversation_id, cid);
    let new_binding = authority::live_member(&f.db.conn, &room.id, &room.lead.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(new_binding.session_epoch, 2);
    assert_eq!(
        authority::previous_native_session(&f.db.conn, &new_binding, agent)
            .await
            .unwrap()
            .as_deref(),
        Some("old")
    );
    temp_env::async_with_vars([("CODEG_HOME", Some(f._temp.path().as_os_str()))], async {
        let mut header = TranscriptHeader::new(&agent.as_wire(), "new", &new.working_dir, 1);
        header.continues_from = Some("old".into());
        acp_transcript::record_header(crate::acp::registry::registry_id_for(agent), &header)
            .await
            .unwrap();
        let mut commands = f
            .manager
            .insert_test_connection_live(
                "new",
                agent,
                Some(PathBuf::from(&new.working_dir)),
                EventEmitter::Noop,
            )
            .await;
        {
            let state = f.manager.get_state("new").await.unwrap();
            let mut state = state.write().await;
            state.selection_conversation_id = Some(new.conversation_id);
            state.group_chat_binding_rev = Some(new.room.binding_rev);
            state.external_id = Some("new".into());
            state.selectors_ready = true;
        }
        let admitted = f
            .manager
            .send_user_prompt(
                &f.db,
                "new",
                vec![PromptInputBlock::Text {
                    text: "Continue".into(),
                }],
                Some(new.folder_id),
                Some(new.conversation_id),
                Some("new-workspace-prompt".into()),
                None,
                Some(false),
                None,
                Some(GroupChatPromptSource {
                    data_dir: f.data.clone(),
                    context: GroupChatPromptContext {
                        room_id: room.id.clone(),
                        task_content: "Continue".into(),
                        expected_binding_rev: new.room.binding_rev,
                        mention_member_ids: None,
                    },
                    web: false,
                }),
                &f.data,
                false,
            )
            .await
            .unwrap()
            .into_result()
            .unwrap();
        assert_eq!(admitted, Some(new.conversation_id));
        assert!(matches!(
            commands.try_recv().unwrap(),
            crate::acp::connection::ConnectionCommand::Prompt {
                group_prompt: true,
                ..
            }
        ));
        assert_eq!(
            f.bind(&switched.room).await.session_id.as_deref(),
            Some("new")
        );
    })
    .await;
}

#[tokio::test]
async fn group_chat_rebind_recovers_commit_on_either_side_of_projection_and_preserves_wiki() {
    for legacy in [false, true] {
        let f = Fixture::new().await;
        let mut room = f.create(Some(&f.a)).await;
        let bound = f.bind(&room).await;
        let dir = rooms_dir(&f.data, false).unwrap();
        if legacy {
            let wiki = f.a.join(".codeg").join("collab").join(&room.id);
            fs::create_dir_all(&wiki).unwrap();
            fs::write(wiki.join("task.md"), "legacy content").unwrap();
            room.wiki_location = GroupChatWikiLocation::Legacy;
            room.collab_dir = wire_path(&wiki.canonicalize().unwrap()).unwrap();
            let tx = authority::writer(&f.db.conn).await.unwrap();
            authority::write_room(&tx, &room, "active", None)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        }
        let target = ProjectTarget::resolve(&f.db.conn, &f.data, None, f.b.to_str(), false)
            .await
            .unwrap()
            .unwrap();
        let path = wire_path(&target.path).unwrap();
        let owned = owned_group_conversations(&f.db.conn, &room.id)
            .await
            .unwrap();
        let initial_state_rev = state_rev(&f.db.conn, &room.id).await.unwrap();
        let tx = authority::writer(&f.db.conn).await.unwrap();
        let record = commit_rebind(
            &tx,
            &f.data,
            room.clone(),
            "crashed",
            "hash".into(),
            target,
            path,
            &owned,
            false,
        )
        .await
        .unwrap()
        .0;
        tx.commit().await.unwrap();
        assert_eq!(read_room(&dir, &room.id).await.unwrap().binding_rev, 0);
        assert_eq!(
            recovery(&f.db.conn, &room.id, None)
                .await
                .unwrap()
                .unwrap()
                .state,
            "committed"
        );
        if legacy {
            authority::project(&f.db.conn, &f.data, true).await.unwrap();
        } else {
            // Admission sees the committed binding before the startup projection.
            let cwd = record.target_workspace_path.as_str();
            assert!(acp_connect_target(
                &f.db.conn,
                &f.data,
                Some(bound.conversation_id),
                AgentType::Codex,
                None,
                Some(cwd)
            )
            .await
            .unwrap()
            .is_some());
        }
        resume_pending_rebindings(&f.db.conn, &f.data).await;
        let projected = read_room(&dir, &room.id).await.unwrap();
        assert_eq!(projected.binding_rev, 1);
        assert_eq!(
            state_rev(&f.db.conn, &room.id).await.unwrap(),
            initial_state_rev + 1
        );
        assert_eq!(projected.wiki_workspace_path, room.workspace_path);
        assert_eq!(projected.collab_dir, room.collab_dir);
        let roots = registered_workspace_paths(&f.db.conn).await.unwrap();
        let preview =
            read_wiki_file_with_roots(&f.data, &room.id, "task.md", Some(&roots)).unwrap();
        assert_eq!(
            preview.content,
            if legacy {
                "legacy content"
            } else {
                INITIAL_TASK
            }
        );
        assert!(!f.b.join(TEAM_WIKI_DIR).exists());
        assert!(recovery(&f.db.conn, &room.id, None)
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            recovery(&f.db.conn, &room.id, Some("crashed"))
                .await
                .unwrap()
                .unwrap()
                .state,
            "projected"
        );
    }
}

#[tokio::test]
async fn group_chat_any_regular_rechecks_kind_open_policy_and_deletion_in_transaction() {
    let temp = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let project = |name: &str| temp.path().join(name).to_string_lossy().into_owned();
    let source = folder_service::ensure_folder_for_path(&db.conn, &project("src"))
        .await
        .unwrap();
    let row = conversation_service::create_group_owned(
        &db.conn,
        source.id,
        AgentType::Codex,
        None,
        None,
        ConversationKind::Regular,
        "owned",
    )
    .await
    .unwrap();
    for (kind, deleted) in [
        ("chat", false),
        ("personal", false),
        ("regular", true),
        ("regular", false),
    ] {
        let path = project(&format!("{kind}-{deleted}"));
        let target = folder_service::ensure_folder_for_path(&db.conn, &path)
            .await
            .unwrap();
        let txn = db.conn.begin().await.unwrap();
        txn.execute_raw(sql(
            "UPDATE folder SET kind = ?, deleted_at = ? WHERE id = ?",
            [
                kind.into(),
                deleted.then(|| timestamp(Utc::now())).into(),
                target.id.into(),
            ],
        ))
        .await
        .unwrap();
        let move_with = |policy| {
            relocate_conversations_in_txn(
                &txn,
                RelocateSelection::GroupRoom {
                    room_id: "owned".into(),
                },
                target.id,
                &path,
                policy,
                RelocateOptions {
                    touch_updated_at: false,
                },
            )
        };
        assert_eq!(
            move_with(RelocateTargetPolicy::OpenRegular).await.unwrap(),
            RelocateOutcome::Skipped(conversation_service::RelocateSkip::TargetUnavailable)
        );
        let outcome = move_with(RelocateTargetPolicy::AnyRegular).await.unwrap();
        if kind == "regular" && !deleted {
            assert!(
                matches!(outcome, RelocateOutcome::Moved(rows) if rows.len() == 1 && rows[0].id == row.id)
            );
        } else {
            assert_eq!(
                outcome,
                RelocateOutcome::Skipped(conversation_service::RelocateSkip::TargetUnavailable)
            );
        }
        txn.rollback().await.unwrap();
    }
    assert_eq!(
        conversation::Entity::find_by_id(row.id)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap()
            .folder_id,
        source.id
    );
}
