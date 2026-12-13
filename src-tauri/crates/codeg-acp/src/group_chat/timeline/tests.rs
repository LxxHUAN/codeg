use super::*;
use crate::{
    acp::{connection::ConnectionCommand, prompt_receipt::ReceiptVia, SessionState},
    app_state::AppState,
    db::{entities::folder, AppDatabase},
};
use sea_orm::ColumnTrait;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::sync::{mpsc, RwLock};

pub(super) async fn fixture() -> (tempfile::TempDir, DatabaseConnection, GroupChatRoom) {
    let data = tempfile::tempdir().unwrap();
    let db = crate::db::test_helpers::fresh_in_memory_db().await;
    let room = fixture_room(data.path(), &db.conn).await;
    (data, db.conn, room)
}

pub(super) async fn fixture_room(data: &Path, db: &DatabaseConnection) -> GroupChatRoom {
    let legacy = crate::group_chat::test_prompt_room(data, None, None);
    authority::ensure(db, data).await.unwrap();
    let mut room = authority::room(db, &legacy.id).await.unwrap();
    room.mode = GroupChatMode::Group;
    room.members = ["a", "b"]
        .into_iter()
        .map(|id| {
            let mut member = room.lead.clone();
            member.id = id.into();
            member.name = format!("Member {id}");
            member
        })
        .collect();
    let tx = room_run::begin_write(db, &room.id).await.unwrap();
    tx.execute_raw(sql(
        "UPDATE group_chat_room_state SET config_json=? WHERE room_id=?",
        [
            serde_json::to_string(&room).unwrap().into(),
            room.id.as_str().into(),
        ],
    ))
    .await
    .unwrap();
    tx.commit().await.unwrap();
    room
}

pub(super) fn request(room: &GroupChatRoom, client: &str, blind: bool) -> GroupChatSendRequest {
    GroupChatSendRequest {
        room_id: room.id.clone(),
        client_message_id: client.into(),
        text: "Hello from the timeline".into(),
        mention_member_ids: vec!["b".into(), "a".into(), "a".into()],
        blind: Some(blind),
        expected_binding_rev: room.binding_rev.to_string(),
    }
}

#[tokio::test]
async fn group_chat_timeline_reserves_one_user_post_and_direct_destinations_atomically() {
    let (_root, db, room) = fixture().await;
    let user = request(&room, "first", false);
    let sent = reserve_send(&db, &room, user.clone(), None, false, false)
        .await
        .unwrap();
    assert_eq!(sent.seq, "1");
    assert_eq!(
        sent.deliveries
            .iter()
            .map(|d| d.target_member_id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    let retry = reserve_send(&db, &room, user.clone(), None, false, false)
        .await
        .unwrap();
    assert_eq!(retry.message_id, sent.message_id);
    assert_eq!(messages::Entity::find().count(&db).await.unwrap(), 1);
    assert_eq!(receipts::Entity::find().count(&db).await.unwrap(), 2);
    let conflicting = GroupChatSendRequest {
        text: "Different body".into(),
        ..user
    };
    assert_eq!(
        reserve_send(&db, &room, conflicting, None, false, false)
            .await
            .unwrap_err()
            .code,
        AppErrorCode::IdempotencyConflict
    );
    assert_eq!(
        load_run(&db, &room.id, &sent.run_id)
            .await
            .unwrap()
            .blind_state,
        "off"
    );
}

#[tokio::test]
async fn group_chat_timeline_continue_preserves_cycle_and_checks_revision() {
    let (_root, db, room) = fixture().await;
    let mut send = request(&room, "lead", false);
    send.mention_member_ids.clear();
    let first = reserve_send(&db, &room, send, None, false, false)
        .await
        .unwrap();
    assert_eq!(first.deliveries[0].target_member_id, room.lead.id);
    let tx = room_run::begin_write(&db, &room.id).await.unwrap();
    tx.execute_raw(sql(
        "UPDATE room_delivery_receipt SET status='completed' WHERE room_id=? AND run_id=?",
        [room.id.as_str().into(), first.run_id.as_str().into()],
    ))
    .await
    .unwrap();
    assert!(
        room_run::settle_if_drained(&tx, &room.id, Some(&first.run_id))
            .await
            .unwrap()
    );
    let rev = state(&tx, &room.id).await.unwrap().state_rev.to_string();
    tx.commit().await.unwrap();
    let second = request(&room, "second", false);
    assert_eq!(
        reserve_send(
            &db,
            &room,
            second.clone(),
            Some((first.run_id.clone(), first.state_rev)),
            false,
            false,
        )
        .await
        .unwrap_err()
        .code,
        AppErrorCode::GroupChatSessionChanged
    );
    let response = reserve_send(
        &db,
        &room,
        second,
        Some((first.run_id.clone(), rev)),
        false,
        false,
    )
    .await
    .unwrap();
    let run = load_run(&db, &room.id, &response.run_id).await.unwrap();
    assert_eq!(run.cycle_root_id, first.run_id);
    assert_eq!(run.round_no, 2);
}

#[tokio::test]
async fn group_chat_timeline_blind_publication_and_cancel_share_sqlite_visibility_fence() {
    let (root, db, room) = fixture().await;
    let request = request(&room, "blind", true);
    assert_eq!(
        reserve_send(&db, &room, request.clone(), None, false, false)
            .await
            .unwrap_err()
            .code,
        AppErrorCode::BlindIsolationUnavailable
    );
    assert_eq!(messages::Entity::find().count(&db).await.unwrap(), 0);
    let sent = reserve_send(&db, &room, request.clone(), None, true, false)
        .await
        .unwrap();
    let binding = authority::open_member(&db, root.path(), &room, &room.members[0])
        .await
        .unwrap();
    let tx = room_run::begin_write(&db, &room.id).await.unwrap();
    let run = load_run(&tx, &room.id, &sent.run_id).await.unwrap();
    assert_eq!(run.blind_state, "private");
    for (index, speaker) in room.members.iter().enumerate() {
        let posted = insert_post(
            &tx,
            MemberPost {
                room: &room,
                run: &run,
                speaker,
                kind: "chat",
                body: "Private result",
                source: (index == 0).then_some(binding.conversation_id),
                turn: Some("turn"),
                task: None,
                reply: Some(1),
                key: json!(["final", index, "turn"]).to_string(),
                proactive_hash: None,
                after_blind_deadline: false,
            }
        )
        .await
        .unwrap();
        assert_eq!(posted, Some(DelegationRoomPost::Posted));
    }
    assert_eq!(
        messages::Entity::find()
            .filter(messages::Column::Seq.is_not_null())
            .count(&tx)
            .await
            .unwrap(),
        1
    );
    assert!(session_read_blocked(&tx, binding.conversation_id)
        .await
        .unwrap());
    assert_eq!(
        require_public_room_reads(&tx, &room.id).await.unwrap_err().code,
        AppErrorCode::NotFound
    );
    assert!(publish(&tx, &run, true).await.unwrap());
    let published = load_run(&tx, &room.id, &sent.run_id).await.unwrap();
    assert_eq!(published.blind_state, "published");
    assert_eq!(remaining(&tx, &room.id, &sent.run_id).await.unwrap(), 0);
    assert!(delivery_query(&room.id, &sent.run_id)
        .all(&tx)
        .await
        .unwrap()
        .iter()
        .all(|row| row.status == "failed" && row.reason_code.as_deref() == Some("blind_deadline")));
    require_public_room_reads(&tx, &room.id).await.unwrap();
    assert!(!publish(&tx, &published, false).await.unwrap());
    assert!(!session_read_blocked(&tx, binding.conversation_id)
        .await
        .unwrap());
    assert_eq!(state(&tx, &room.id).await.unwrap().last_public_seq, 3);
    tx.execute_raw(sql(
        "UPDATE room_run SET state='completed' WHERE room_id=? AND run_id=?",
        [room.id.as_str().into(), sent.run_id.as_str().into()],
    ))
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let next = reserve_send(
        &db,
        &room,
        GroupChatSendRequest {
            client_message_id: "void".into(),
            ..request
        },
        None,
        true,
        false,
    )
    .await
    .unwrap();
    let tx = room_run::begin_write(&db, &room.id).await.unwrap();
    let run = load_run(&tx, &room.id, &next.run_id).await.unwrap();
    let posted = insert_post(
        &tx,
        MemberPost {
            room: &room,
            run: &run,
            speaker: &room.members[0],
            kind: "chat",
            body: "Void body",
            source: Some(binding.conversation_id),
            turn: Some("other"),
            task: None,
            reply: Some(4),
            key: json!(["final", binding.conversation_id, "other"]).to_string(),
            proactive_hash: None,
            after_blind_deadline: false,
        }
    )
    .await
    .unwrap();
    assert_eq!(posted, Some(DelegationRoomPost::Posted));
    cancel(&tx, &room.id, &next.run_id).await.unwrap();
    let void = load_run(&tx, &room.id, &next.run_id).await.unwrap();
    assert!(!publish(&tx, &void, false).await.unwrap());
    assert_eq!(state(&tx, &room.id).await.unwrap().last_public_seq, 4);
    assert!(session_read_blocked(&tx, binding.conversation_id)
        .await
        .unwrap());
    let row = messages::Entity::find()
        .filter(messages::Column::RunId.eq(&void.run_id))
        .filter(messages::Column::Visibility.eq("void"))
        .one(&tx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.seq, None);
}

async fn install_timeline_connection(
    app: &AppState,
    root: &Path,
    db: &DatabaseConnection,
    room: &GroupChatRoom,
    speaker: &GroupMemberSpec,
) -> (
    i32,
    mpsc::Receiver<ConnectionCommand>,
    Arc<RwLock<SessionState>>,
) {
    let binding = authority::open_member(db, root, room, speaker)
        .await
        .unwrap();
    let row = conversation::Entity::find_by_id(binding.conversation_id)
        .one(db)
        .await
        .unwrap()
        .unwrap();
    let folder = folder::Entity::find_by_id(row.folder_id)
        .one(db)
        .await
        .unwrap()
        .unwrap();
    let receiver = app
        .connection_manager
        .insert_test_connection_live(
            &speaker.id,
            crate::models::AgentType::Codex,
            Some(folder.path.into()),
            app.emitter.clone(),
        )
        .await;
    let state = app.connection_manager.get_state(&speaker.id).await.unwrap();
    {
        let mut state = state.write().await;
        state.conversation_id = Some(binding.conversation_id);
        state.external_id = Some(format!("test-session-{}", speaker.id));
        state.selectors_ready = true;
        state.status = crate::acp::types::ConnectionStatus::Connected;
    }
    (binding.conversation_id, receiver, state)
}

async fn wait_for_timeline_completion(db: &DatabaseConnection, room: &str, run: &str) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while load_run(db, room, run).await.unwrap().state != "completed" {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the timeline worker should settle the run after the last lease releases");
}

#[tokio::test]
async fn group_chat_timeline_sends_to_two_member_connections_and_settles_after_the_last_lease() {
    let (root, db, room) = fixture().await;
    let app = crate::app_state::AppState::new_for_test(
        AppDatabase { conn: db.clone() },
        root.path().to_owned(),
    );
    let mut targets = Vec::new();
    for speaker in &room.members {
        let (id, receiver, state) =
            install_timeline_connection(&app, root.path(), &db, &room, speaker).await;
        targets.push((speaker.id.clone(), id, receiver, state));
    }

    let ack = send((&app).into(), request(&room, "routes", false), None)
        .await
        .unwrap();
    futures_util::future::join_all(targets.into_iter().map(
        |(speaker, conversation_id, mut channel, state)| {
            let db = db.clone();
            async move {
                let command =
                    tokio::time::timeout(std::time::Duration::from_secs(20), channel.recv())
                        .await
                        .unwrap()
                        .unwrap();
                let ConnectionCommand::Prompt {
                    receipt: Some(receipt),
                    workspace_lease,
                    ..
                } = command
                else {
                    panic!("member {speaker} did not receive a direct ACP command");
                };
                let hook = receipt.sink.timeline_hook().unwrap();
                let expected_key = json!(["final", conversation_id, hook.turn_key]).to_string();
                receipt.sink.timeline_hook().unwrap().handoff(None, |_| ()).await.unwrap();
                hook.fence("sending").await.unwrap().commit().await.unwrap();
                receipt.received(ReceiptVia::UserMessageEcho).await;
                receipt
                    .finish_room_turn(
                        "end_turn",
                        Some(format!("Reply from {speaker}")),
                        workspace_lease,
                    )
                    .await;
                receipt
                    .finish_room_run("end_turn", Some("Duplicate arrival"))
                    .await;
                state.write().await.turn_in_flight = false;
                assert_eq!(
                    messages::Entity::find()
                        .filter(messages::Column::IdempotencyKey.eq(expected_key))
                        .count(&db)
                        .await
                        .unwrap(),
                    1
                );
            }
        },
    ))
    .await;
    assert!(authority::activity_in_use(&db, &room.id).await.unwrap());
    wait_for_timeline_completion(&db, &room.id, &ack.run_id).await;

    let page = list(
        (&app).into(),
        GroupChatListMessagesRequest {
            room_id: room.id,
            after_seq: Some(ack.seq),
            limit: Some(100),
            known_state_rev: Some(ack.state_rev),
        },
    )
    .await
    .unwrap();
    assert_eq!(page.items.len(), 2);
    assert_eq!(
        page.items
            .iter()
            .map(|m| m.seq.as_str())
            .collect::<Vec<_>>(),
        ["2", "3"]
    );
    assert!(page
        .items
        .iter()
        .all(|m| m.kind == "chat" && m.sender_kind == "member"));
    assert_eq!(
        page.control_state.unwrap().round.state,
        GroupChatRunState::Completed
    );
}

#[tokio::test]
async fn group_chat_timeline_retries_the_captured_final_before_releasing_its_lease() {
    let (root, db, room) = fixture().await;
    let app = AppState::new_for_test(AppDatabase { conn: db.clone() }, root.path().to_owned());
    let speaker = &room.members[0];
    let (_, mut channel, _) =
        install_timeline_connection(&app, root.path(), &db, &room, speaker).await;
    let mut request = request(&room, "retry-final", false);
    request.mention_member_ids = vec![speaker.id.clone()];
    let accepted = send((&app).into(), request, None).await.unwrap();
    let Some(ConnectionCommand::Prompt {
        receipt: Some(receipt),
        workspace_lease,
        ..
    }) = tokio::time::timeout(Duration::from_secs(10), channel.recv())
        .await
        .unwrap()
    else {
        panic!("expected a direct ACP prompt");
    };
    receipt.sink.timeline_hook().unwrap().handoff(None, |_| ()).await.unwrap();
    receipt.received(ReceiptVia::UserMessageEcho).await;
    db.execute_unprepared(
        "CREATE TRIGGER reject_final BEFORE INSERT ON group_chat_message
         WHEN NEW.sender_kind='member' BEGIN SELECT RAISE(ABORT, 'write failed'); END;",
    )
    .await
    .unwrap();
    receipt
        .finish_room_turn(
            "end_turn",
            Some("Captured final body".into()),
            workspace_lease,
        )
        .await;
    // Keep the write failure past the old 12.5s background retry budget.
    tokio::time::sleep(Duration::from_secs(14)).await;
    let row = receipts::Entity::find_by_id(&receipt.op_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, "running");
    let lease =
        crate::db::entities::delegation_workspace_lease::Entity::find_by_id(row.lease_ref.unwrap())
            .one(&db)
            .await
            .unwrap()
            .unwrap();
    assert!(lease.released_at.is_none());
    db.execute_unprepared("DROP TRIGGER reject_final")
        .await
        .unwrap();

    wait_for_timeline_completion(&db, &room.id, &accepted.run_id).await;
    let replies = messages::Entity::find()
        .filter(messages::Column::RunId.eq(&accepted.run_id))
        .filter(messages::Column::MemberId.eq(&speaker.id))
        .all(&db)
        .await
        .unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0].body_md, "Captured final body");
}

#[tokio::test]
async fn group_chat_timeline_disconnects_unacknowledged_delivery_before_releasing_its_lease() {
    let (root, db, room) = fixture().await;
    let app = AppState::new_for_test(AppDatabase { conn: db.clone() }, root.path().to_owned());
    let speaker = &room.members[0];
    let (_, mut channel, _) =
        install_timeline_connection(&app, root.path(), &db, &room, speaker).await;
    let mut request = request(&room, "unconfirmed", false);
    request.mention_member_ids = vec![speaker.id.clone()];
    let accepted = send((&app).into(), request, None).await.unwrap();
    let Some(ConnectionCommand::Prompt {
        receipt: Some(receipt),
        workspace_lease,
        ..
    }) = tokio::time::timeout(Duration::from_secs(10), channel.recv())
        .await
        .unwrap()
    else {
        panic!("expected a direct ACP prompt");
    };
    let _lease = workspace_lease.expect("keep the live lease guard through teardown");
    receipt.sink.timeline_hook().unwrap().handoff(None, |_| ()).await.unwrap();
    db.execute_raw(sql(
        "UPDATE room_delivery_receipt SET expires_at='2000-01-01T00:00:00Z' WHERE receipt_id=?",
        [receipt.op_id.as_str().into()],
    ))
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let row = receipts::Entity::find_by_id(&receipt.op_id)
                .one(&db)
                .await
                .unwrap()
                .unwrap();
            if row.status == "delivery_unknown" {
                assert_eq!(row.reason_code.as_deref(), Some("ack_timeout"));
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        app.connection_manager
            .group_chat_connection_open(&speaker.id)
            .await
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    let last_activity = tokio::time::Instant::now();
    receipt.sink.timeline_hook().unwrap().note_output_activity();
    let command = tokio::time::timeout(Duration::from_secs(40), channel.recv())
        .await
        .unwrap();
    assert!(last_activity.elapsed() >= Duration::from_secs(30));
    assert!(matches!(command, Some(ConnectionCommand::Disconnect)));
    assert_eq!(remaining(&db, &room.id, &accepted.run_id).await.unwrap(), 1);
    drop(channel);

    wait_for_timeline_completion(&db, &room.id, &accepted.run_id).await;
    let row = receipts::Entity::find_by_id(&receipt.op_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.status, "delivery_unknown");
    assert_eq!(row.reason_code.as_deref(), Some("execution_exited"));
}

#[tokio::test]
async fn group_chat_restore_quarantines_unfinished_delivery_without_replay() {
    let (root, db, room) = fixture().await;
    let sent = reserve_send(
        &db,
        &room,
        request(&room, "archived-send", false),
        None,
        false,
        false,
    )
    .await
    .unwrap();
    assert!(sent
        .deliveries
        .iter()
        .all(|delivery| delivery.status == "queued"));
    authority::ensure_after_restore(&db, root.path(), true)
        .await
        .unwrap();
    assert!(room_run::open_run(&db, &room.id).await.unwrap().is_none());
    let restored = delivery_query(&room.id, &sent.run_id)
        .all(&db)
        .await
        .unwrap();
    assert!(restored.iter().all(|row| row.status == "delivery_unknown"
        && row.reason_code.as_deref() == Some("backup_restored")
        && row.owner_instance.is_none()));
    let replay = reserve_send(
        &db,
        &room,
        request(&room, "archived-send", false),
        None,
        false,
        false,
    )
    .await
    .unwrap();
    assert_eq!(sent.message_id, replay.message_id);
    assert_eq!(messages::Entity::find().count(&db).await.unwrap(), 1);
    let rev = state(&db, &room.id).await.unwrap().state_rev;
    authority::ensure_after_restore(&db, root.path(), true)
        .await
        .unwrap();
    assert_eq!(state(&db, &room.id).await.unwrap().state_rev, rev);
}

#[tokio::test]
async fn group_chat_timeline_delegation_respects_its_reserved_member() {
    let (root, db, mut room) = fixture().await;
    let mut request = request(&room, "delegation-route", false);
    request.mention_member_ids.clear();
    let sent = reserve_send(&db, &room, request, None, false, false)
        .await
        .unwrap();
    let lead = authority::open_member(&db, root.path(), &room, &room.lead)
        .await
        .unwrap();
    let tx = room_run::begin_write(&db, &room.id).await.unwrap();
    let run = load_run(&tx, &room.id, &sent.run_id).await.unwrap();
    let agent = room.lead.agent_type.clone();
    let assistant_name = room.members[0].name.clone();
    let task_text = "Review the previous answer";
    let reserved = resolve_delegation_member(
        &room,
        run.round_no,
        &agent,
        task_text,
        Some(&assistant_name),
    )
    .unwrap()
    .id
    .clone();
    assert_eq!(reserved, "a");
    assert!(resolve_delegation_member(&room, run.round_no, &agent, task_text, None).is_none());

    room.members[0].name = "Renamed reviewer".into();
    room.members[1].name.clone_from(&assistant_name);
    authority::write_room(&tx, &room, "active", None)
        .await
        .unwrap();

    for (id, scope, expected) in [
        ("reserved", json!({"member_id": reserved}), Some("a")),
        ("unresolved", json!({"member_id": null}), None),
        ("legacy", json!({"room_id": room.id}), Some("b")),
    ] {
        let task = delegation_task::ActiveModel {
            task_id: Set(id.into()),
            parent_conversation_id: Set(lead.conversation_id),
            parent_turn_key: Set("turn".into()),
            agent_type: Set(agent.clone()),
            assistant_snapshot: Set(Some(json!({"name": assistant_name}).to_string())),
            room_id: Set(Some(room.id.clone())),
            run_id: Set(Some(run.run_id.clone())),
            generation: Set(Some(run.generation)),
            root_task_id: Set(id.into()),
            status: Set("completed".into()),
            result_text: Set(Some("Reviewed".into())),
            created_at: Set(now()),
            updated_at: Set(now()),
            task_spec_json: Set(Some(json!({"task": task_text}).to_string())),
            auth_scope_json: Set(Some(scope.to_string())),
            ..Default::default()
        }
        .insert(&tx)
        .await
        .unwrap();
        assert_eq!(
            finish_delegation(&tx, &task).await.unwrap(),
            expected.map(|_| DelegationRoomPost::Posted)
        );
        let actual = messages::Entity::find()
            .filter(messages::Column::TaskId.eq(id))
            .one(&tx)
            .await
            .unwrap()
            .and_then(|message| message.member_id);
        assert_eq!(actual.as_deref(), expected);
    }
    tx.commit().await.unwrap();
}
