use super::*;
use crate::{
    acp::manager::ConnectionManager,
    db::{
        entities::{group_chat_message, room_delivery_receipt, room_run as run_rows},
        service::agent_setting_service::{self, AgentDefaultInput, AgentSettingsUpdate},
        test_helpers::fresh_in_memory_db,
    },
    models::{group_chat::GroupChatSendRequest, ContentBlock},
};
use sea_orm::PaginatorTrait;

#[tokio::test]
async fn todo_group_chat_rehomes_empty_legacy_workspace_and_preserves_existing_files() {
    for has_files in [false, true] {
        let data = tempfile::tempdir().unwrap();
        let db = fresh_in_memory_db().await;
        let mut legacy = test_prompt_room(data.path(), None, None);
        let old = create_group_chat_conversation_core(
            &db.conn, data.path(), AgentType::Codex, None, &legacy.id,
        ).await.unwrap();
        let document = Path::new(&old.folder.path).join("draft.md");
        if has_files { fs::write(&document, "keep").unwrap(); }
        legacy.conversation_id = Some(old.conversation_id);
        save_rooms(&rooms_dir(data.path(), false).unwrap(), &[legacy.clone()]).unwrap();
        ensure(&db.conn, data.path()).await.unwrap();
        let room = room(&db.conn, &legacy.id).await.unwrap();
        let binding = open_member(&db.conn, data.path(), &room, &room.lead).await.unwrap();
        assert_eq!(binding.conversation_id, old.conversation_id);
        let folder = folder::Entity::find_by_id(old.folder_id).one(&db.conn).await.unwrap().unwrap();
        if has_files {
            assert_eq!(folder.path, old.folder.path);
            assert_eq!(fs::read_to_string(document).unwrap(), "keep");
            assert_eq!(crate::commands::conversations::gc_orphan_chat_dirs_core_with_threshold(
                &db.conn, data.path(), std::time::Duration::ZERO,
            ).await.unwrap(), 0);
        } else {
            assert_ne!(folder.path, old.folder.path);
            let relative = PathBuf::from("group-chats").join(&room.id).join("workspaces");
            assert!(Path::new(&folder.path).parent().unwrap().ends_with(relative));
            assert!(Path::new(&folder.path).is_dir());
        }
    }
}

#[tokio::test]
async fn cutover_uses_sqlite_after_the_projection_is_replaced() {
    let data = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let legacy = test_prompt_room(data.path(), None, None);
    ensure(&db.conn, data.path()).await.unwrap();
    let dir = rooms_dir(data.path(), false).unwrap();
    std::fs::write(dir.join("rooms.json"), "[]").unwrap();
    ensure(&db.conn, data.path()).await.unwrap();
    assert_eq!(
        room(&db.conn, &legacy.id).await.unwrap().title,
        legacy.title
    );
    project(&db.conn, data.path(), true).await.unwrap();
    let projection: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("rooms.json")).unwrap()).unwrap();
    assert_eq!(projection["schemaVersion"], 2);
    assert_eq!(projection["rooms"][0]["id"], legacy.id);
}

#[tokio::test]
async fn cutover_freezes_a_legacy_reference_without_claiming_a_personal_session() {
    let data = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let mut legacy = test_prompt_room(data.path(), None, None);
    let folder = folder_service::add_chat_folder(&db.conn, &wire_path(data.path()).unwrap())
        .await
        .unwrap();
    let personal =
        conversation_service::create_chat(&db.conn, folder.id, AgentType::Codex, None, None)
            .await
            .unwrap();
    legacy.conversation_id = Some(personal.id);
    save_rooms(&rooms_dir(data.path(), false).unwrap(), &[legacy.clone()]).unwrap();
    ensure(&db.conn, data.path()).await.unwrap();
    let saved = state_row(&db.conn, &legacy.id).await.unwrap();
    let anchor: serde_json::Value =
        serde_json::from_str(saved.legacy_history_ref_json.as_deref().unwrap()).unwrap();
    assert_eq!(anchor["conversationId"], personal.id);
    assert!(anchor["messageCount"].is_null());
    assert!(room(&db.conn, &legacy.id)
        .await
        .unwrap()
        .conversation_id
        .is_none());
}

#[tokio::test]
async fn cutover_freezes_native_history_when_the_stored_message_count_is_zero() {
    assert_native_history_prefix(0).await;
}

#[tokio::test]
async fn cutover_freezes_native_history_when_the_stored_message_count_is_too_high() {
    assert_native_history_prefix(50).await;
}

async fn legacy_transcript_fixture() -> (
    tempfile::TempDir,
    room_run::GroupChatRuntime,
    GroupChatRoom,
    PathBuf,
) {
    let data = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let mut legacy = test_prompt_room(data.path(), None, None);
    let agent = AgentType::ClaudeCode;
    legacy.lead.agent_type = agent.as_wire().into_owned();
    let conversation_id =
        create_group_chat_conversation_core(&db.conn, data.path(), agent, None, &legacy.id)
            .await
            .unwrap()
            .conversation_id;
    let session_id = "0e5f6a10-9b1c-4c2d-8e3f-4a5b6c7d8e9f";
    conversation_service::bind_external_id(&db.conn, conversation_id, session_id, &[])
        .await
        .unwrap();
    legacy.conversation_id = Some(conversation_id);
    save_rooms(&rooms_dir(data.path(), false).unwrap(), &[legacy.clone()]).unwrap();

    let config_dir = data.path().join("claude");
    let project = config_dir.join("projects").join("-legacy-group");
    fs::create_dir_all(&project).unwrap();
    agent_setting_service::ensure_defaults(
        &db.conn,
        &[AgentDefaultInput {
            agent_type: agent,
            registry_id: agent.to_string(),
            default_sort_order: 0,
        }],
    )
    .await
    .unwrap();
    agent_setting_service::update(
        &db.conn,
        agent,
        AgentSettingsUpdate {
            enabled: true,
            env_json: Some(serde_json::json!({"CLAUDE_CONFIG_DIR": config_dir}).to_string()),
            binding: Default::default(),
        },
    )
    .await
    .unwrap();
    let transcript = project.join(format!("{session_id}.jsonl"));
    let runtime = room_run::GroupChatRuntime {
        conn: db.conn,
        emitter: EventEmitter::Noop,
        manager: ConnectionManager::new(),
        data_dir: data.path().to_owned(),
        web: false,
    };
    (data, runtime, legacy, transcript)
}

const LATER_LEGACY_MESSAGE: &str = r#"{"type":"user","timestamp":"2026-10-14T01:00:10.000Z","uuid":"u2","parentUuid":"a1","message":{"role":"user","content":[{"type":"text","text":"Later question"}]}}"#;

async fn assert_native_history_prefix(stored_count: i32) {
    let (_data, runtime, legacy, transcript) = legacy_transcript_fixture().await;
    runtime
        .conn
        .execute_raw(sql(
            "UPDATE conversation SET message_count=? WHERE id=?",
            [stored_count.into(), legacy.conversation_id.into()],
        ))
        .await
        .unwrap();
    let before = concat!(
        r#"{"type":"user","timestamp":"2026-10-14T01:00:00.000Z","uuid":"u1","cwd":"/tmp/legacy-group","message":{"role":"user","content":[{"type":"text","text":"Old question"}]}}"#,
        "\n",
        r#"{"type":"assistant","timestamp":"2026-10-14T01:00:05.000Z","uuid":"a1","parentUuid":"u1","message":{"id":"msg_01","role":"assistant","model":"claude-opus-5","content":[{"type":"text","text":"Old answer"}]}}"#,
        "\n"
    );
    fs::write(&transcript, before).unwrap();
    ensure(&runtime.conn, &runtime.data_dir).await.unwrap();
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&transcript)
        .unwrap();
    writeln!(file, "{LATER_LEGACY_MESSAGE}").unwrap();
    drop(file);
    let full = crate::commands::conversations::get_conversation_core(
        &runtime.conn,
        AgentType::ClaudeCode,
        transcript.file_stem().unwrap().to_str().unwrap().to_owned(),
    )
    .await
    .unwrap();
    assert_eq!(crate::parsers::message_turn_count(&full.turns), 3);

    let history = crate::group_chat::timeline::read_legacy(runtime, legacy.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(history.summary.message_count, 2);
    assert_eq!(
        history
            .turns
            .iter()
            .flat_map(|turn| &turn.blocks)
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>(),
        ["Old question", "Old answer"]
    );
}

#[tokio::test]
async fn cutover_hides_legacy_history_when_the_native_prefix_is_empty_or_unavailable() {
    for cutoff in [Some(0), None] {
        let (_data, runtime, legacy, transcript) = legacy_transcript_fixture().await;
        if cutoff.is_some() {
            fs::write(&transcript, "").unwrap();
        }
        ensure(&runtime.conn, &runtime.data_dir).await.unwrap();
        let row = state_row(&runtime.conn, &legacy.id).await.unwrap();
        let history: LegacyHistory =
            serde_json::from_str(row.legacy_history_ref_json.as_deref().unwrap()).unwrap();
        assert_eq!(history.message_count, cutoff);

        fs::write(&transcript, format!("{LATER_LEGACY_MESSAGE}\n")).unwrap();
        let full = crate::commands::conversations::get_conversation_core(
            &runtime.conn,
            AgentType::ClaudeCode,
            history.external_id.unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(crate::parsers::message_turn_count(&full.turns), 1);
        assert!(crate::group_chat::timeline::read_legacy(runtime, legacy.id)
            .await
            .unwrap()
            .is_none());
    }
}

#[tokio::test]
async fn cutover_preserves_unregistered_workspace_scope_without_granting_web_access() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let workspace = temp.path().join("unregistered");
    fs::create_dir(&workspace).unwrap();
    let db = fresh_in_memory_db().await;
    let legacy = test_prompt_room(&data, None, Some(&workspace));
    ensure(&db.conn, &data).await.unwrap();
    let current = room(&db.conn, &legacy.id).await.unwrap();
    assert_eq!(current.folder_id, None);
    assert_eq!(current.workspace_path, None);
    assert_eq!(current.wiki_workspace_path, legacy.workspace_path);
    assert!(project::registered_project_roots(&db.conn)
        .await
        .unwrap()
        .is_empty());
    assert!(binding::authorize_web_room(&db.conn, &data, &current)
        .await
        .is_err());
    folder_service::add_folder(
        &db.conn,
        &wire_path(&workspace.canonicalize().unwrap()).unwrap(),
    )
    .await
    .unwrap();
    binding::authorize_web_room(&db.conn, &data, &current)
        .await
        .unwrap();
}

#[tokio::test]
async fn cutover_preserves_receipts_without_replaying_unconfirmed_attempts() {
    let data = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let legacy = test_prompt_room(data.path(), None, None);
    let directory = rooms_dir(data.path(), false).unwrap();
    let legacy_send = serde_json::json!({
        "sends": {
            "before-write": {"conversationId": 1, "connectionId": "old", "status": "queued"},
            "attempted": {"conversationId": 1, "connectionId": "old", "status": "attempted"},
            "received": {"conversationId": 1, "connectionId": "old", "status": "received"}
        },
        "publication": null
    });
    let file = directory.join(format!(".send-{}.json", room_key(&legacy.id)));
    fs::write(&file, legacy_send.to_string()).unwrap();
    ensure(&db.conn, data.path()).await.unwrap();
    fs::remove_file(file).unwrap();
    for (request, expected) in [
        (
            "before-write",
            crate::models::group_chat::GroupChatSendStatus::NotSent,
        ),
        (
            "attempted",
            crate::models::group_chat::GroupChatSendStatus::DeliveryUnknown,
        ),
        (
            "received",
            crate::models::group_chat::GroupChatSendStatus::Received,
        ),
    ] {
        let receipt = group_chat_send_receipt(
            &db.conn,
            data.path().to_owned(),
            legacy.id.clone(),
            request.into(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(receipt.status, expected);
    }

    let runtime = crate::group_chat::room_run::GroupChatRuntime {
        conn: db.conn.clone(),
        emitter: EventEmitter::Noop,
        manager: ConnectionManager::new(),
        data_dir: data.path().to_owned(),
        web: false,
    };
    for (id, status) in [("attempted", "delivery_unknown"), ("received", "received")] {
        let request = GroupChatSendRequest {
            room_id: legacy.id.clone(),
            client_message_id: id.into(),
            text: "This prompt may already have been sent".into(),
            mention_member_ids: Vec::new(),
            blind: Some(false),
            expected_binding_rev: legacy.binding_rev.to_string(),
        };
        for previous in [None, Some(("prior-run".into(), "0".into()))] {
            let error =
                crate::group_chat::timeline::send(runtime.clone(), request.clone(), previous)
                    .await
                    .unwrap_err();
            assert_eq!(error.code, AppErrorCode::IdempotencyConflict);
            let reconciliation = error.data.unwrap();
            assert_eq!(reconciliation["clientMessageId"], id);
            assert_eq!(reconciliation["status"], status);
        }
    }
    assert_eq!(
        group_chat_message::Entity::find()
            .count(&db.conn)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        room_delivery_receipt::Entity::find()
            .count(&db.conn)
            .await
            .unwrap(),
        0
    );
    assert_eq!(run_rows::Entity::find().count(&db.conn).await.unwrap(), 0);
}

#[tokio::test]
async fn opening_the_same_member_reuses_one_binding_and_retirement_fences_it() {
    let data = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let legacy = test_prompt_room(data.path(), None, None);
    ensure(&db.conn, data.path()).await.unwrap();
    let room = room(&db.conn, &legacy.id).await.unwrap();
    let member = &room.members[0];
    let open = || open_member(&db.conn, data.path(), &room, member);
    let (first, second) = tokio::join!(open(), open());
    let first = first.unwrap();
    assert_eq!(first, second.unwrap());
    retire_member(&db.conn, &first).await.unwrap();
    let reopened = open().await.unwrap();
    assert_ne!(reopened.conversation_id, first.conversation_id);
    assert_eq!(reopened.session_epoch, first.session_epoch + 1);
    retire_member(&db.conn, &first).await.unwrap();
    assert_eq!(
        live_member(&db.conn, &room.id, &member.id).await.unwrap(),
        Some(reopened)
    );
}
