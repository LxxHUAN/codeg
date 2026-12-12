use super::*;
use crate::db::test_helpers::{fresh_in_memory_db, fresh_wal_pool, seed_folder};
use crate::models::todo::CreateTodoGoalRequest;
use std::path::Path;

async fn fixture(db: &AppDatabase, dir: &Path) -> TodoDispatchRequest {
    let folder_id = seed_folder(db, dir.to_str().unwrap()).await;
    crate::db::service::app_metadata_service::upsert_value(&db.conn, "todo_policy_v2", "true")
        .await
        .unwrap();
    let goal = super::super::create_goal(
        db,
        dir,
        CreateTodoGoalRequest {
            title: "Release".into(),
            description_md: "Verify the result.".into(),
            subgoals_md: "- [x] Ship\n- [ ] Verify".into(),
            status: Some("done".into()),
            folder_id: Some(folder_id),
            priority: None,
            color: None,
            due_date: None,
            pinned: false,
            tags: vec![],
            md_sync_enabled: false,
            md_sync_path: None,
            sort_order: 0,
        },
    )
    .await
    .unwrap();
    TodoDispatchRequest {
        idempotency_key: "dispatch-user-click".into(),
        goal_id: goal.id,
        subgoal_id: None,
        expected_write_version: "1".into(),
        reopen: true,
        channel: TodoDispatchChannel::WorkTask,
        target: TodoDispatchTarget {
            folder_id: Some(folder_id),
            ..Default::default()
        },
        attachment_ids: Vec::new(),
    }
}

#[tokio::test]
async fn concurrent_replay_reopens_once_and_creates_one_work_task() {
    let data = tempfile::tempdir().unwrap();
    let db = fresh_wal_pool(data.path()).await;
    let req = fixture(&db, data.path()).await;
    let owner = current_owner().unwrap();
    let (left, right) = tokio::join!(
        reserve(&db.conn, &req, &owner, None),
        reserve(&db.conn, &req, &owner, None)
    );
    let (left, right) = (left.unwrap(), right.unwrap());
    assert_eq!(left.row.dispatch_id, right.row.dispatch_id);
    assert_ne!(left.accepted, right.accepted);
    let goal = super::super::get_goal(&db, &req.goal_id).await.unwrap();
    assert_eq!(goal.write_version, 2);
    assert_eq!(goal.status, "active");
    assert_eq!(left.row.snapshot_write_version, 2);

    let id = &left.row.dispatch_id;
    assert!(claim(&db.conn, id, &owner).await.unwrap());
    assert!(!claim(&db.conn, id, &owner).await.unwrap());
    delivery::work_task(&db.conn, &EventEmitter::Noop, &left.row)
        .await
        .unwrap();
    let receipt = get_dispatch(&db.conn, id).await.unwrap();
    assert_eq!(receipt.status, TodoDispatchStatus::Sent);
    let task = crate::db::service::work_task_service::get(&db.conn, receipt.work_task_id.unwrap())
        .await
        .unwrap();
    assert_eq!(task.goal_id.as_deref(), Some(req.goal_id.as_str()));
    assert_eq!(task.todo_dispatch_id.as_deref(), Some(id.as_str()));
    assert_eq!(task.goal_title_snapshot.as_deref(), Some("Release"));
    super::super::delete_goal(&db, data.path(), &req.goal_id, Some(2), None)
        .await
        .unwrap();
    assert_eq!(
        get_dispatch(&db.conn, id).await.unwrap().work_task_id,
        receipt.work_task_id
    );
    assert_eq!(
        list_dispatches(&db.conn, &req.goal_id).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn expired_goal_tombstone_keeps_unknown_dispatches_until_terminal_receipt() {
    let data = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let req = fixture(&db, data.path()).await;
    let reserved = reserve(&db.conn, &req, &current_owner().unwrap(), None).await.unwrap();
    let id = &reserved.row.dispatch_id;
    super::super::delete_goal(&db, data.path(), &req.goal_id, Some(2), Some("desktop")).await.unwrap();
    let due = chrono::Utc::now() + chrono::Days::new(181);
    for status in ["pending", "sending", "delivery_unknown", "failed"] {
        db.conn.execute_raw(sql("UPDATE todo_dispatch_receipt SET status=? WHERE dispatch_id=?", [status.into(), id.into()])).await.unwrap();
        let removed = super::super::audit::purge_expired_tombstones(&db.conn, due).await.unwrap();
        assert_eq!(removed, u64::from(status == "failed"), "receipt {status}");
    }
}

#[tokio::test]
async fn mismatched_replay_and_stale_version_leave_goal_and_ledger_untouched() {
    let data = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let mut req = fixture(&db, data.path()).await;
    let owner = current_owner().unwrap();
    reserve(&db.conn, &req, &owner, None).await.unwrap();
    req.reopen = false;
    let conflict = reserve(&db.conn, &req, &owner, None).await.err().unwrap();
    assert_eq!(conflict.code, AppErrorCode::IdempotencyConflict);
    req.idempotency_key = "new-user-click".into();
    let stale = reserve(&db.conn, &req, &owner, None).await.err().unwrap();
    assert_eq!(stale.code, AppErrorCode::TodoVersionConflict);
    assert_eq!(
        list_dispatches(&db.conn, &req.goal_id).await.unwrap().len(),
        1
    );
    assert_eq!(
        super::super::get_goal(&db, &req.goal_id)
            .await
            .unwrap()
            .write_version,
        2
    );
}

#[tokio::test]
async fn reopen_only_accepts_exact_decimal_versions_and_never_dispatches() {
    let data = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let req = fixture(&db, data.path()).await;
    db.conn
        .execute_unprepared("UPDATE todo_goal SET write_version=9007199254740993")
        .await
        .unwrap();
    let result = reopen_goal(
        &db,
        &EventEmitter::Noop,
        TodoReopenGoalRequest {
            goal_id: req.goal_id.clone(),
            subgoal_id: None,
            expected_write_version: "9007199254740993".into(),
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(result.write_version, 9_007_199_254_740_994);
    assert_eq!(result.status, "active");
    assert!(list_dispatches(&db.conn, &req.goal_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn dead_dispatch_owner_is_reconciled_without_replaying_handoffs() {
    let data = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let mut req = fixture(&db, data.path()).await;
    req.reopen = false;
    let mut dead_owner: serde_json::Value = from_json(&current_owner().unwrap()).unwrap();
    dead_owner["start_stamp"] = (dead_owner["start_stamp"].as_u64().unwrap() ^ 1).into();
    let dead_owner = to_json(&dead_owner).unwrap();

    let pending = reserve(&db.conn, &req, &dead_owner, None)
        .await
        .unwrap()
        .row
        .dispatch_id;
    req.idempotency_key = "interrupted-handoff".into();
    let sending = reserve(&db.conn, &req, &dead_owner, None)
        .await
        .unwrap()
        .row
        .dispatch_id;
    assert!(claim(&db.conn, &sending, &dead_owner).await.unwrap());
    assert_eq!(
        get_dispatch(&db.conn, &pending).await.unwrap().status,
        TodoDispatchStatus::Failed
    );
    assert_eq!(
        get_dispatch(&db.conn, &sending).await.unwrap().status,
        TodoDispatchStatus::DeliveryUnknown
    );

    let replay = reserve(&db.conn, &req, &current_owner().unwrap(), None)
        .await
        .unwrap();
    assert!(!replay.accepted);
    assert_eq!(replay.row.dispatch_id, sending);
    assert!(!claim(&db.conn, &sending, &dead_owner).await.unwrap());
    assert!(work_task::Entity::find()
        .all(&db.conn)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn reopening_one_subgoal_preserves_its_identity_and_other_checkboxes() {
    let data = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let mut req = fixture(&db, data.path()).await;
    let before = require_goal(&db.conn, &req.goal_id).await.unwrap();
    let ids = subgoals::active_identities(&db.conn, &req.goal_id, &before.subgoals_md)
        .await
        .unwrap();
    req.subgoal_id = Some(ids[0].id.clone());
    let row = reserve(&db.conn, &req, &current_owner().unwrap(), None)
        .await
        .unwrap()
        .row;
    let after = require_goal(&db.conn, &req.goal_id).await.unwrap();
    assert_eq!(after.subgoals_md, "- [ ] Ship\n- [ ] Verify");
    let retained = subgoals::active_identities(&db.conn, &req.goal_id, &after.subgoals_md)
        .await
        .unwrap();
    assert_eq!(retained[0].id, ids[0].id);
    let snapshot: DispatchSnapshot = from_json(&row.snapshot_json).unwrap();
    assert_eq!(snapshot.task_title, "Ship");
    assert!(!snapshot.prompt.contains("- [ ] Verify"));
}

#[tokio::test]
async fn original_room_collecting_rejects_before_reopen_or_receipt() {
    let data = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let mut req = fixture(&db, data.path()).await;
    let room =
        crate::group_chat::test_prompt_room(data.path(), req.target.folder_id, Some(data.path()));
    let binding = crate::group_chat::ensure_group_chat_binding(
        db.conn.clone(),
        EventEmitter::Noop,
        data.path().to_owned(),
        room.id.clone(),
    )
    .await
    .unwrap();
    super::super::sync::ensure_link(&db.conn, binding.conversation_id, &req.goal_id, true)
        .await
        .unwrap();
    db.conn
        .execute_raw(sql(
            "INSERT INTO room_run (room_id,run_id,generation,cycle_root_id,state,created_at)
         VALUES (?,'held',1,'held','collecting',?)",
            [room.id.into(), now().into()],
        ))
        .await
        .unwrap();
    req.channel = TodoDispatchChannel::ContinueConversation;
    req.expected_write_version = "2".into();
    req.target = TodoDispatchTarget {
        conversation_id: Some(binding.conversation_id),
        change_description: Some("Re-run the acceptance checks".into()),
        ..Default::default()
    };
    let error = reserve(&db.conn, &req, &current_owner().unwrap(), None)
        .await
        .err()
        .unwrap();
    assert_eq!(error.code, AppErrorCode::RoomCollecting);
    let goal = require_goal(&db.conn, &req.goal_id).await.unwrap();
    assert_eq!(goal.status, "done");
    assert_eq!(goal.write_version, 2);
    assert!(list_dispatches(&db.conn, &req.goal_id)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn room_dispatch_waits_for_the_linked_delivery_outcome() {
    for (status, confirmed, expected) in [
        ("running", true, TodoDispatchStatus::Sent),
        ("not_sent", false, TodoDispatchStatus::Failed),
        ("failed", false, TodoDispatchStatus::Failed),
    ] {
        let data = tempfile::tempdir().unwrap();
        let db = fresh_in_memory_db().await;
        let (_, row) = queued_room_dispatch(&db, data.path()).await;
        let id = &row.dispatch_id;
        let delivery = room_delivery_receipt::Entity::find_by_id("delivery")
            .one(&db.conn).await.unwrap().unwrap();
        assert_eq!(get_dispatch(&db.conn, id).await.unwrap().status, TodoDispatchStatus::Sending);
        assert!(record_room_outcome_in(&db.conn, &delivery, status, None, confirmed).await.unwrap());
        assert_eq!(get_dispatch(&db.conn, id).await.unwrap().status, expected);
    }
}

#[tokio::test]
async fn web_reopen_and_dispatch_refuse_an_unregistered_markdown_path() {
    let data = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let mut req = fixture(&db, data.path()).await;
    let path = outside.path().join("todo.md");
    db.conn.execute_raw(sql(
        "UPDATE todo_goal SET md_sync_path=?, md_sync_enabled=1 WHERE id=?",
        [path.to_str().unwrap().into(), req.goal_id.as_str().into()],
    )).await.unwrap();
    let error = reopen_goal(&db, &EventEmitter::Noop, TodoReopenGoalRequest {
        goal_id: req.goal_id.clone(), subgoal_id: None, expected_write_version: "1".into(),
    }, Some(data.path())).await.unwrap_err();
    let owner = current_owner().unwrap();
    let reopen_error = reserve(&db.conn, &req, &owner, Some(data.path())).await.err().unwrap();
    req.reopen = false;
    let dispatch_error = reserve(&db.conn, &req, &owner, Some(data.path())).await.err().unwrap();
    for error in [error, reopen_error, dispatch_error] {
        assert_eq!(error.code, AppErrorCode::DatabaseError);
        assert!(error.detail.as_deref().is_some_and(|detail|
            detail.contains("Path is outside Codeg data and registered workspaces")
        ));
    }
    let unchanged = require_goal(&db.conn, &req.goal_id).await.unwrap();
    assert_eq!((unchanged.status.as_str(), unchanged.write_version), ("done", 1));
    assert!(!path.exists());
}

async fn queued_room_dispatch(db: &AppDatabase, data: &Path) -> (String, StoredDispatch) {
    let mut req = fixture(db, data).await;
    let room = crate::group_chat::test_prompt_room(data, req.target.folder_id, Some(data));
    let binding = crate::group_chat::ensure_group_chat_binding(
        db.conn.clone(), EventEmitter::Noop, data.to_owned(), room.id.clone(),
    ).await.unwrap();
    super::super::sync::ensure_link(&db.conn, binding.conversation_id, &req.goal_id, true)
        .await.unwrap();
    req.reopen = false;
    req.expected_write_version = "2".into();
    req.channel = TodoDispatchChannel::ContinueConversation;
    req.target = TodoDispatchTarget {
        conversation_id: Some(binding.conversation_id),
        change_description: Some("Revise the checklist".into()),
        ..Default::default()
    };
    let owner = current_owner().unwrap();
    let row = reserve(&db.conn, &req, &owner, None).await.unwrap().row;
    assert!(claim(&db.conn, &row.dispatch_id, &owner).await.unwrap());
    check_room_delivery_in(&db.conn, &row.dispatch_id, binding.conversation_id).await.unwrap();
    use crate::db::entities::room_member_session as members;
    let member = members::Entity::find()
        .filter(members::Column::ConversationId.eq(binding.conversation_id))
        .filter(members::Column::RetiredAt.is_null())
        .one(&db.conn).await.unwrap().unwrap();
    db.conn.execute_raw(sql(
        "INSERT INTO room_run (room_id,run_id,generation,cycle_root_id,state,created_at)
         VALUES (?,'run',1,'run','active',?)",
        [room.id.as_str().into(), now().into()],
    )).await.unwrap();
    db.conn.execute_raw(sql(
        "INSERT INTO room_delivery_receipt
            (receipt_id,room_id,run_id,round_no,target_member_id,request_id,request_hash,origin,
             status,binding_rev,binding_id,session_epoch,turn_key,created_at,updated_at)
         VALUES ('delivery',?,'run',1,?,?,'hash','lead','queued',?,?,?,'turn',?,?)",
        [room.id.as_str().into(), member.member_id.into(), dispatch_ref(&row.dispatch_id).into(),
            room.binding_rev.into(), member.binding_id.into(), member.session_epoch.into(),
            now().into(), now().into()],
    )).await.unwrap();
    (room.id, row)
}

#[tokio::test]
async fn room_dispatch_completion_respects_goal_unlink_during_turn() {
    use super::super::sync::{build_turn_injection, commit_conversation_turn_todo, unlink_conversation_goal};
    use crate::models::todo::UnlinkConversationGoalRequest;

    let data = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let (_, row) = queued_room_dispatch(&db, data.path()).await;
    let cid = row.conversation_id.unwrap();
    db.conn.execute_unprepared("UPDATE room_delivery_receipt SET status='running' WHERE receipt_id='delivery'")
        .await.unwrap();
    let (_, meta) = build_turn_injection(&db.conn, cid, "turn".into(), None, None)
        .await.unwrap().expect("the linked dispatch freezes its TODO target");
    assert_eq!(meta.frozen_active_goal_id.as_deref(), Some(row.goal_id.as_str()));
    unlink_conversation_goal(&db.conn, UnlinkConversationGoalRequest {
        conversation_id: cid,
        goal_id: row.goal_id.clone(),
    }, None).await.unwrap();
    let before = require_goal(&db.conn, &row.goal_id).await.unwrap();

    let reply = r#"<codeg-todo>{"relation":"continue","summary":"Revise checklist","ops":[{"op":"update_goal","title":"Rewritten"},{"op":"switch_goal","goal_ref":"G1"}]}</codeg-todo>"#;
    assert!(commit_conversation_turn_todo(&db.conn, &meta, Some(reply)).await.unwrap().is_none());
    let after = require_goal(&db.conn, &row.goal_id).await.unwrap();
    assert_eq!((after.title, after.write_version), (before.title, before.write_version));
    assert!(link::Entity::find()
        .filter(link::Column::ConversationId.eq(cid))
        .filter(link::Column::GoalId.eq(&row.goal_id))
        .one(&db.conn).await.unwrap().is_none());
}

#[tokio::test]
async fn room_stop_and_collect_fail_queued_todo_dispatch_and_emit_receipt() {
    use crate::web::event_bridge::WebEventBroadcaster;
    use crate::group_chat::room_run::{group_chat_collect_core, group_chat_stop_round_core};
    use crate::models::group_chat::GroupChatRunControlRequest;

    for (stop, reason) in [(true, "room_stopped"), (false, "room_collecting")] {
        let data = tempfile::tempdir().unwrap();
        let db = fresh_in_memory_db().await;
        let (room_id, row) = queued_room_dispatch(&db, data.path()).await;
        let broadcaster = std::sync::Arc::new(WebEventBroadcaster::new());
        let mut events = broadcaster.subscribe();
        let runtime = GroupChatRuntime {
            conn: db.conn.clone(),
            manager: crate::acp::manager::ConnectionManager::new(),
            data_dir: data.path().to_owned(),
            web: false,
            emitter: EventEmitter::test_web_only(broadcaster),
        };
        let control = GroupChatRunControlRequest {
            room_id,
            run_id: "run".into(),
            generation: "1".into(),
            request_id: "control".into(),
        };
        if stop {
            group_chat_stop_round_core(runtime, control).await.unwrap();
        } else {
            group_chat_collect_core(runtime, control).await.unwrap();
        }

        // Read the stored receipt directly. A history query would reconcile it lazily.
        let receipt = stored(&db.conn, &row.dispatch_id).await.unwrap();
        assert_eq!(receipt.status, "failed");
        assert_eq!(receipt.reason_code.as_deref(), Some(reason));
        let delivery = room_delivery_receipt::Entity::find_by_id("delivery")
            .one(&db.conn).await.unwrap().unwrap();
        assert_eq!(delivery.status, "canceled");
        let event = std::iter::from_fn(|| events.try_recv().ok())
            .find(|event| event.channel == "todo://dispatch-changed")
            .expect("run control broadcasts the failed dispatch before returning");
        assert_eq!(event.payload["dispatchId"], row.dispatch_id);
        assert_eq!(event.payload["status"], "failed");
        assert_eq!(event.payload["reasonCode"], reason);
    }
}

#[tokio::test]
async fn scoped_dispatch_never_reveals_hidden_markdown_tasks() {
    let data = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let mut req = fixture(&db, data.path()).await;
    let md = "<!--\n- [x] Hidden title\n  > Hidden details\n-->\n- [x] Visible task";
    db.conn
        .execute_raw(sql(
            "UPDATE todo_goal SET subgoals_md=? WHERE id=?",
            [md.into(), req.goal_id.as_str().into()],
        ))
        .await
        .unwrap();
    let ids = subgoals::active_identities(&db.conn, &req.goal_id, md)
        .await
        .unwrap();
    req.subgoal_id = Some(ids[0].id.clone());
    let error = reserve(&db.conn, &req, &current_owner().unwrap(), None)
        .await
        .err()
        .unwrap();
    assert_eq!(error.code, AppErrorCode::InvalidInput);
    assert_eq!(
        require_goal(&db.conn, &req.goal_id)
            .await
            .unwrap()
            .write_version,
        1
    );

    req.subgoal_id = Some(ids[1].id.clone());
    let row = reserve(&db.conn, &req, &current_owner().unwrap(), None)
        .await
        .unwrap()
        .row;
    let snapshot: DispatchSnapshot = from_json(&row.snapshot_json).unwrap();
    assert_eq!(snapshot.task_title, "Visible task");
    assert!(snapshot.prompt.contains("- [ ] Visible task"));
    assert!(!snapshot.prompt.contains("Hidden"));
}
