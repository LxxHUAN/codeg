use super::*;

async fn assert_followup_lease_suggestion(
    broker: &DelegationBroker,
    parent: ParentTurn,
    source: &str,
    kind: FollowupKind,
    workspace: &std::path::Path,
) {
    let mut competing = broker.ledger().unwrap().reserve_foreground(
        workspace.to_owned(), None, "conn:other:turn:0".into(),
        Arc::new(std::sync::atomic::AtomicU32::new(0)),
    ).await.unwrap();
    let report = broker.followup_delegation(
        "parent", parent, source.into(), "follow up".into(), "lease-conflict".into(), kind, None,
    ).await;
    competing.finish().await;
    assert_eq!(report.error_code.as_deref(), Some("workspace_lease_conflict"));
    let message = report.message.unwrap();
    let receipt: serde_json::Value = serde_json::from_str(&message[message.find('{').unwrap()..]).unwrap();
    assert_eq!(receipt["code"], "workspace_lease_conflict");
    assert_eq!(receipt["data"]["suggestion"], "use_isolated_worktree");
}

#[tokio::test]
async fn delegation_followup_requires_the_completed_attempts_host_tools_policy() {
    use crate::db::{
        service::{agent_setting_service as settings, app_metadata_service, conversation_service},
        test_helpers,
    };
    use sea_orm::{ActiveModelTrait, Set};
    use std::io::Write;
    let db = test_helpers::fresh_in_memory_db().await;
    let root = tempfile::tempdir().unwrap();
    let folder = test_helpers::seed_folder(&db, root.path().to_str().unwrap()).await;
    let parent = test_helpers::seed_conversation(&db, folder, AgentType::Codex).await;
    let session = uuid::Uuid::new_v4().to_string();
    let sessions = root.path().join("sessions");
    std::fs::create_dir(&sessions).unwrap();
    let path = sessions.join(format!("rollout-{session}.jsonl"));
    let frame = |kind: &str, payload: serde_json::Value| {
        serde_json::json!({
            "timestamp":"2026-03-01T10:00:02Z", "type":kind, "payload":payload
        })
        .to_string()
    };
    let usage = serde_json::json!({"total_tokens":8000, "input_tokens":7800, "output_tokens":200});
    let native = [
        frame("session_meta", serde_json::json!({"id":session,"cwd":root.path()})),
        frame("event_msg", serde_json::json!({"type":"user_message","message":"inspect"})),
        frame("event_msg", serde_json::json!({"type":"agent_message","message":"done"})),
        frame("event_msg", serde_json::json!({"type":"token_count","info":{"total_token_usage":usage,"last_token_usage":usage,"model_context_window":16000}})),
    ].join("\n");
    std::fs::write(&path, native.replace("10:00:02Z", "09:59:00Z")).unwrap();
    settings::ensure_defaults(
        &db.conn,
        &[settings::AgentDefaultInput {
            agent_type: AgentType::Codex,
            registry_id: "codex".into(),
            default_sort_order: 0,
        }],
    )
    .await
    .unwrap();
    settings::update(
        &db.conn,
        AgentType::Codex,
        settings::AgentSettingsUpdate {
            enabled: true,
            env_json: Some(serde_json::json!({"CODEX_HOME":root.path()}).to_string()),
            binding: settings::ProviderBindingColumns::none(),
        },
    )
    .await
    .unwrap();
    app_metadata_service::upsert_value(&db.conn, "delegation_followup_tools", "true")
        .await
        .unwrap();
    let child = conversation_service::create_with_delegation(
        &db.conn,
        folder,
        AgentType::Codex,
        None,
        None,
        Some(DelegationLink {
            parent_conversation_id: parent,
            parent_tool_use_id: "old-tool".into(),
            delegation_call_id: "source".into(),
            assistant: None,
        }),
    )
    .await
    .unwrap();
    conversation_service::bind_external_id(&db.conn, child.id, &session, &[])
        .await
        .unwrap();
    let workspace =
        crate::acp::delegation::workspace_lease::Workspace::resolve(root.path().into(), None)
            .await
            .unwrap();
    delegation_task::ActiveModel {
        task_id:Set("source".into()), parent_conversation_id:Set(parent), parent_turn_key:Set("parent-old".into()),
        child_conversation_id:Set(Some(child.id)), child_turn_key:Set(Some("original:turn:0".into())),
        agent_type:Set("codex".into()), root_task_id:Set("source".into()), status:Set("completed".into()),
        attempt_epoch: Set(2),
        workspace_key:Set(Some(workspace.key().into())), result_text:Set(Some("done".into())), result_state:Set("available".into()),
        auth_scope_json:Set(Some(serde_json::json!({"parent_conversation_id":parent,"room_id":null,"run_id":null,"member_id":null}).to_string())),
        task_spec_json:Set(Some(serde_json::json!({
            "working_dir":root.path(), "launch_options":[null,{}], "host_tools_policy":"default",
            "attempt_host_tools_policies":{"1":"default","2":"agent"}
        }).to_string())),
        created_at:Set("2026-03-01".into()), updated_at:Set("2026-03-01".into()),
        started_at:Set(Some("2026-03-01T10:00:01.000Z".into())), finished_at:Set(Some("2026-03-01T10:00:03.000Z".into())),
        ..Default::default()
    }.insert(&db.conn).await.unwrap();
    let mock = Arc::new(MockSpawner::new());
    let broker = DelegationBroker::new(mock.clone(), shallow_lookup())
        .with_ledger(DelegationLedger::new(db.conn, root.path().into()));
    let ledger = broker.ledger.as_ref().unwrap();
    let source = ledger.get("source").await.unwrap().unwrap();
    tokio::join!(ledger.capture_transcript_tip(&source, "done"), async {
        tokio::time::sleep(Duration::from_millis(160)).await;
        assert!(ledger
            .get("source")
            .await
            .unwrap()
            .unwrap()
            .child_transcript_tip
            .is_none());
        std::fs::write(&path, &native).unwrap();
    });
    assert!(ledger
        .get("source")
        .await
        .unwrap()
        .unwrap()
        .child_transcript_tip
        .is_some());
    ledger.release("source", 2).await.unwrap();
    enable_delegation(&broker).await;
    let turn = || ParentTurn {
        conversation_id: parent,
        key: Some("parent-new".into()),
        room: None,
    };
    let refused = broker
        .followup_delegation(
            "parent",
            turn(),
            "source".into(),
            "finish".into(),
            "policy-drift".into(),
            FollowupKind::Continue,
            None,
        )
        .await;
    assert_eq!(refused.error_code.as_deref(), Some("permission_denied"));
    assert!(mock.resume_spawn_args.lock().await.is_empty());
    assert!(mock.spawn_args.lock().await.is_empty());
    use sea_orm::{ConnectionTrait, DbBackend, Statement};
    for (snapshot, request_id) in [(None, "policy-missing"), (Some("default"), "policy-restored")] {
        let mut spec = serde_json::json!({
            "working_dir":root.path(), "launch_options":[null,{}], "host_tools_policy":"default",
            "attempt_host_tools_policies":{"1":"default"}
        });
        if let Some(policy) = snapshot {
            spec["attempt_host_tools_policies"]["2"] = policy.into();
        }
        ledger.conn.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE delegation_task SET task_spec_json=? WHERE task_id='source'",
            [spec.to_string().into()],
        )).await.unwrap();
        if snapshot.is_none() {
            let refused = broker.followup_delegation(
                "parent", turn(), "source".into(), "finish".into(),
                request_id.into(), FollowupKind::Continue, None,
            ).await;
            assert_eq!(refused.error_code.as_deref(), Some("permission_denied"));
            assert!(mock.resume_spawn_args.lock().await.is_empty());
        }
    }
    assert_followup_lease_suggestion(&broker, turn(), "source", FollowupKind::Continue, root.path()).await;
    let large_task = "x".repeat(9000);
    mock.queue_resume_spawn(Ok(ResumedSpawn::reused("foreign")))
        .await;
    let busy = broker
        .followup_delegation(
            "parent",
            turn(),
            "source".into(),
            large_task.clone(),
            "handoff-busy".into(),
            FollowupKind::Continue,
            None,
        )
        .await;
    assert_eq!(busy.status, TaskStatus::Failed, "{busy:?}");
    assert!(mock.spawn_args.lock().await.is_empty());
    assert!(mock.disconnects.lock().await.is_empty());
    ledger.check_child_available(child.id).await.unwrap();
    mock.queue_resume_spawn(Ok(ResumedSpawn::fresh("source-probe")))
        .await;
    mock.queue_spawn(Ok("destination".into())).await;
    mock.queue_send(Ok(800)).await;
    let handoff = broker
        .followup_delegation(
            "parent",
            turn(),
            "source".into(),
            large_task.clone(),
            "handoff-ok".into(),
            FollowupKind::Continue,
            None,
        )
        .await;
    assert_eq!(handoff.status, TaskStatus::Running, "{handoff:?}");
    assert_eq!(handoff.child_conversation_id, Some(800));
    let saved = ledger.get(handoff.task_id.as_deref().unwrap()).await.unwrap().unwrap();
    let spec: serde_json::Value = serde_json::from_str(saved.task_spec_json.as_deref().unwrap()).unwrap();
    assert_eq!(spec["attempt_host_tools_policies"]["1"], "default");
    assert!(ledger.check_child_available(child.id).await.is_err());
    assert!(mock
        .disconnects
        .lock()
        .await
        .iter()
        .any(|id| id == "source-probe"));
    assert!(mock.resume_send_args.lock().await.is_empty());
    assert!(mock.send_args.lock().await[0]
        .task
        .ends_with(&format!("done\n\nCurrent task:\n{large_task}")));
    broker
        .complete_child_turn(
            &handoff.task_id.unwrap(),
            ("destination", None),
            "cancelled".into(),
            "destination:turn:0".into(),
            None,
            canceled_outcome(800, "test"),
        )
        .await;
    ledger.check_child_available(child.id).await.unwrap();
    mock.queue_resume_spawn(Ok(ResumedSpawn::fresh("continuation")))
        .await;
    mock.queue_resume_send(Ok(())).await;
    let ack = broker
        .followup_delegation(
            "parent",
            turn(),
            "source".into(),
            "finish".into(),
            "first".into(),
            FollowupKind::Continue,
            None,
        )
        .await;
    assert_eq!(ack.status, TaskStatus::Running, "{ack:?}");
    assert_eq!(ack.child_conversation_id, Some(child.id));
    let id = ack.task_id.unwrap();
    assert_ne!(id, "source");
    assert_eq!(
        ledger
            .get(&id)
            .await
            .unwrap()
            .unwrap()
            .previous_task_id
            .as_deref(),
        Some("source")
    );
    assert_eq!(mock.resume_send_args.lock().await[0].prompt, "finish");
    broker
        .complete_child_turn(
            &id,
            ("continuation", None),
            "cancelled".into(),
            "continuation:turn:0".into(),
            None,
            canceled_outcome(child.id, "test"),
        )
        .await;
    let mut changed = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(
        changed,
        "\n{}",
        frame(
            "event_msg",
            serde_json::json!({"type":"user_message","message":"later outside turn"})
        )
    )
    .unwrap();
    let refused = broker
        .followup_delegation(
            "parent",
            turn(),
            "source".into(),
            "finish".into(),
            "stale".into(),
            FollowupKind::Continue,
            None,
        )
        .await;
    assert_ne!(refused.status, TaskStatus::Running);
    assert_eq!(mock.resume_spawn_args.lock().await.len(), 3);
    assert_eq!(mock.spawn_args.lock().await.len(), 1);
}

#[tokio::test]
async fn delegation_followup_retry_is_durable_idempotent_and_root_bounded() {
    use crate::db::{
        service::app_metadata_service,
        test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder},
    };
    let db = fresh_in_memory_db().await;
    let dir = tempfile::tempdir().unwrap();
    let folder = seed_folder(&db, dir.path().to_str().unwrap()).await;
    let parent = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
    let mock = Arc::new(MockSpawner::new());
    let broker = DelegationBroker::new(mock.clone(), shallow_lookup()).with_ledger(
        DelegationLedger::new(db.conn.clone(), dir.path().to_owned()),
    );
    enable_delegation(&broker).await;
    let turn = |key: &str| ParentTurn {
        conversation_id: parent,
        key: Some(key.into()),
        room: None,
    };
    mock.queue_spawn(Ok("original".into())).await;
    mock.queue_send(Ok(80)).await;
    let mut req = request(parent, "original-tool");
    req.working_dir = Some(dir.path().to_string_lossy().into_owned());
    let root = broker
        .start_delegation_from_turn(req, Some(turn("turn-1")))
        .await
        .task_id
        .unwrap();
    broker
        .complete_child_turn(
            &root,
            ("original", None),
            "max_tokens".into(),
            "original-turn".into(),
            None,
            DelegationOutcome::from_err(DelegationError::ChildMaxTokens, Some(80)),
        )
        .await;

    let disabled = broker
        .followup_delegation(
            "parent-conn",
            turn("turn-2"),
            root.clone(),
            "another try".into(),
            "request-0".into(),
            FollowupKind::Retry,
            None,
        )
        .await;
    assert_ne!(disabled.status, TaskStatus::Running);
    app_metadata_service::upsert_value(&db.conn, "delegation_followup_tools", "true")
        .await
        .unwrap();
    assert_followup_lease_suggestion(&broker, turn("turn-2"), &root, FollowupKind::Retry, dir.path()).await;
    let mut previous = root.clone();
    for i in 1..=2 {
        let conn = format!("retry-{i}");
        let request_id = format!("request-{i}");
        let child = 80 + i;
        mock.queue_spawn(Ok(conn.clone())).await;
        mock.queue_send(Ok(child)).await;
        let ack = broker
            .followup_delegation(
                "parent-conn",
                turn("turn-2"),
                previous.clone(),
                "another try".into(),
                request_id.clone(),
                FollowupKind::Retry,
                None,
            )
            .await;
        assert_eq!(ack.status, TaskStatus::Running, "{ack:?}");
        let id = ack.task_id.unwrap();
        assert_ne!(id, previous);
        let repeated = broker
            .followup_delegation(
                "parent-conn",
                turn("turn-3"),
                previous.clone(),
                "another try".into(),
                request_id.clone(),
                FollowupKind::Retry,
                None,
            )
            .await;
        assert_eq!(repeated.task_id.as_deref(), Some(id.as_str()));
        let conflict = broker
            .followup_delegation(
                "parent-conn",
                turn("turn-3"),
                previous.clone(),
                "changed".into(),
                request_id,
                FollowupKind::Retry,
                None,
            )
            .await;
        assert_eq!(conflict.error_code.as_deref(), Some("idempotency_conflict"));
        let row = broker
            .ledger
            .as_ref()
            .unwrap()
            .get(&id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.retry_of.as_deref(), Some(previous.as_str()));
        assert_eq!(row.root_task_id, root);
        broker
            .complete_child_turn(
                &id,
                (&conn, None),
                "refusal".into(),
                format!("child-{i}"),
                None,
                DelegationOutcome::from_err(DelegationError::ChildRefusal, Some(child)),
            )
            .await;
        previous = id;
    }
    let report = broker
        .followup_delegation(
            "parent-conn",
            turn("turn-4"),
            previous,
            "another try".into(),
            "request-3".into(),
            FollowupKind::Retry,
            None,
        )
        .await;
    assert_ne!(report.status, TaskStatus::Running);
    let original = broker
        .ledger
        .as_ref()
        .unwrap()
        .get(&root)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(original.retry_hops, 2);
    assert_eq!(original.error_code.as_deref(), Some("child_max_tokens"));
    assert_eq!(mock.spawn_args.lock().await.len(), 3);
    assert!(mock.resume_spawn_args.lock().await.is_empty());
}
