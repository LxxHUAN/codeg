use super::*;
use crate::acp::{
    emit::emit_with_state,
    lifecycle,
    manager::ConnectionManager,
    types::{AcpEvent, ConnectionStatus, EventEnvelope, SessionFailureRecord},
};
use crate::db::entities::conversation::{self, ConversationStatus};
use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
use sea_orm::EntityTrait;

const REFUSAL: &str = "The requested model is unavailable for this account.";

fn failure(revision: u64, severity: &str, resolved: bool) -> AcpEvent {
    AcpEvent::SessionFailure {
        record: SessionFailureRecord {
            id: "model-failure".into(),
            revision,
            category: "access".into(),
            severity: severity.into(),
            title: REFUSAL.into(),
            details: None,
            actions: Vec::new(),
            resolved,
            echoed_in_reply: false,
        },
    }
}

async fn check_child_settlement(
    history: &[AcpEvent],
    in_prompt: &[AcpEvent],
    expected_failure: Option<&str>,
) {
    let db = fresh_in_memory_db().await;
    let dir = tempfile::tempdir().unwrap();
    let folder = seed_folder(&db, &dir.path().to_string_lossy()).await;
    let parent = seed_conversation(&db, folder, AgentType::ClaudeCode).await;
    let child = seed_conversation(&db, folder, AgentType::Codex).await;
    let connection_id = "codex-child";
    let spawner = Arc::new(MockSpawner::new());
    spawner.queue_spawn(Ok(connection_id.into())).await;
    spawner.queue_send(Ok(child)).await;
    let events = Arc::new(MockEventEmitter::new());
    let broker = Arc::new(
        broker_with_emitter(spawner, Arc::new(MockMetaWriter::new()), events.clone())
            .await
            .with_ledger(DelegationLedger::new(db.conn.clone(), dir.path().to_owned())),
    );

    let ack = broker
        .start_delegation_from_turn(
            DelegationRequest {
                agent_type: AgentType::Codex,
                ..request(parent, "model-check")
            },
            Some(ParentTurn {
                conversation_id: parent,
                key: Some("parent-turn".into()),
                room: None,
            }),
        )
        .await;
    assert_eq!(ack.status, TaskStatus::Running);
    let id = ack.task_id.unwrap();
    let attempt = broker.pending.inner.lock().await.running[&id]
        .attempt
        .clone()
        .unwrap();
    let (commands, rx) = tokio::sync::mpsc::channel(1);
    drop(rx);
    attempt.register_execution(
        connection_id.into(),
        commands,
        Arc::new(std::sync::atomic::AtomicU32::new(0)),
    );
    attempt
        .mark_running(child, Some(format!("{connection_id}:turn:0")))
        .await
        .unwrap();
    assert_eq!(broker.child_attempt(child, connection_id), Some((id.clone(), attempt.epoch)));

    let manager = ConnectionManager::new();
    let emitter = EventEmitter::Noop;
    let _receiver = manager
        .insert_test_connection_live(connection_id, AgentType::Codex, None, emitter.clone())
        .await;
    let state = manager.get_state(connection_id).await.unwrap();
    state.write().await.conversation_id = Some(child);
    for event in history {
        emit_with_state(&state, &emitter, event.clone()).await;
    }
    // The linked kickoff has no UserMessage event.
    state.write().await.turn_in_flight = true;
    emit_with_state(
        &state,
        &emitter,
        AcpEvent::StatusChanged {
            status: ConnectionStatus::Prompting,
        },
    )
    .await;
    for event in in_prompt {
        emit_with_state(&state, &emitter, event.clone()).await;
    }
    let payload = AcpEvent::TurnComplete {
        origin: Default::default(),
        session_id: "codex-session".into(),
        stop_reason: "end_turn".into(),
        agent_type: "codex".into(),
    };
    emit_with_state(&state, &emitter, payload.clone()).await;
    let seq = state.read().await.event_seq;
    if expected_failure.is_some() {
        // An update arriving while the lifecycle worker is queued must not
        // retroactively turn this completion into success.
        emit_with_state(&state, &emitter, failure(3, "error", true)).await;
    }
    let completion = EventEnvelope {
        seq,
        connection_id: connection_id.into(),
        payload,
    };
    lifecycle::handle_event(&db.conn, &manager, &completion, Some(&broker), None)
        .await
        .unwrap();
    let row = broker.ledger.as_ref().unwrap().get(&id).await.unwrap().unwrap();
    let report = broker
        .get_task_status("parent-conn", Some(parent), &id, StatusWait::Immediate)
        .await;
    let conversation = conversation::Entity::find_by_id(child)
        .one(&db.conn)
        .await
        .unwrap()
        .unwrap();
    let calls = events.snapshot().await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].parent_connection_id, "parent-conn");
    assert_eq!(calls[0].child_conversation_id, child);
    assert!(row.released_at.is_some());

    if let Some(message) = expected_failure {
        let expected = format!("subagent runtime error: {message}");
        assert_eq!(report.status, TaskStatus::Failed);
        assert_eq!(report.error_code.as_deref(), Some("subagent_error"));
        assert_eq!(report.message.as_deref(), Some(expected.as_str()));
        assert!(report.text.is_none());
        assert_eq!(row.status, "failed");
        assert_eq!(row.error_message.as_deref(), Some(expected.as_str()));
        assert_eq!(row.stop_reason.as_deref(), Some("terminal_agent_failure"));
        assert_eq!(row.result_bytes, None);
        assert_eq!(conversation.status, ConversationStatus::Cancelled);
        assert!(matches!(
            &calls[0].result,
            DelegationResultSummary::Err { error_code } if error_code == "subagent_error"
        ));
    } else {
        assert_eq!(report.status, TaskStatus::Completed);
        assert_eq!(report.text.as_deref(), Some(""));
        assert_eq!(row.status, "completed");
        assert_eq!(row.stop_reason.as_deref(), Some("end_turn"));
        assert_eq!(row.result_bytes, Some(0));
        assert_eq!(conversation.status, ConversationStatus::PendingReview);
        assert!(matches!(&calls[0].result, DelegationResultSummary::Ok { .. }));
    }
}

#[tokio::test]
async fn terminal_session_failure_settles_delegation_and_reaches_parent() {
    check_child_settlement(
        &[],
        &[failure(1, "warning", false), failure(2, "error", false)],
        Some(REFUSAL),
    )
    .await;
}

#[tokio::test]
async fn empty_delegation_ignores_warnings_resolved_and_replayed_errors() {
    check_child_settlement(&[], &[], None).await;
    check_child_settlement(&[], &[failure(1, "warning", false)], None).await;
    check_child_settlement(
        &[],
        &[failure(1, "error", false), failure(2, "error", true)],
        None,
    )
    .await;
    check_child_settlement(
        &[failure(1, "error", false)],
        &[failure(1, "error", false)],
        None,
    )
    .await;
}
