use chrono::Utc;
use sea_orm::{ConnectionTrait, DbBackend, Statement};

use crate::db::test_helpers::{fresh_in_memory_db, seed_folder};
use crate::group_chat::{authority, test_prompt_room};
use crate::models::todo::{SetTodoRoomPolicyRequest, TodoPolicyEffect, TodoTrackingPolicy};
use crate::web::event_bridge::EventEmitter;
use super::{policy::*, require_goal, sync};

#[tokio::test]
async fn todo_policy_group_default_requires_real_project_and_explicit_opt_in() {
    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let project = temp.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, project.to_str().unwrap()).await;
    let group = test_prompt_room(&data, Some(folder), Some(&project));
    let folderless = test_prompt_room(&data, None, None);
    authority::ensure(&db.conn, &data).await.unwrap();
    set_enabled(&db.conn, &EventEmitter::Noop, true)
        .await
        .unwrap();
    let room = authority::room(&db.conn, &group.id).await.unwrap();
    let lead = authority::open_member(&db.conn, &data, &room, &room.lead)
        .await
        .unwrap();
    let member = authority::open_member(&db.conn, &data, &room, &room.members[0])
        .await
        .unwrap();
    let off = get_room_policy(&db.conn, &room.id).await.unwrap();
    assert!(off.can_track);
    assert_eq!(off.mode, TodoTrackingPolicy::Off);
    let no_project = get_room_policy(&db.conn, &folderless.id).await.unwrap();
    assert!(!no_project.can_track);
    assert!(no_project.can_add_message);
    assert_eq!(no_project.owner_folder_id, None);
    set_room_policy(
        &db.conn,
        &EventEmitter::Noop,
        SetTodoRoomPolicyRequest {
            room_id: room.id,
            mode: TodoTrackingPolicy::Track,
            goal_id: None,
        },
    )
    .await
    .unwrap();
    let policy = resolve_conversation(&db.conn, lead.conversation_id, None)
        .await
        .unwrap();
    assert_eq!(policy.mode, TodoTrackingPolicy::Inherit);
    assert_eq!(policy.effect, TodoPolicyEffect::Sync);
    assert_eq!(policy.owner_folder_id, Some(folder));
    let policy = resolve_conversation(&db.conn, member.conversation_id, None)
        .await
        .unwrap();
    assert_eq!(policy.effect, TodoPolicyEffect::Suggest);
    assert!(!policy.can_track);
}

#[tokio::test]
async fn todo_suggestion_keeps_its_admitted_effect_and_adopts_once_public() {
    use crate::db::service::todo_service::{
        build_turn_injection, commit_conversation_turn_todo, resolve_suggestion,
    };

    let temp = tempfile::tempdir().unwrap();
    let data = temp.path().join("data");
    let project = temp.path().join("project");
    std::fs::create_dir(&project).unwrap();
    let db = fresh_in_memory_db().await;
    let folder = seed_folder(&db, project.to_str().unwrap()).await;
    let room = test_prompt_room(&data, Some(folder), Some(&project));
    authority::ensure(&db.conn, &data).await.unwrap();
    set_enabled(&db.conn, &EventEmitter::Noop, true)
        .await
        .unwrap();
    let room = authority::room(&db.conn, &room.id).await.unwrap();
    let binding = authority::open_member(&db.conn, &data, &room, &room.members[0])
        .await
        .unwrap();
    let original = super::create_goal(
        &db,
        &data,
        serde_json::from_value(serde_json::json!({
            "title":"Original", "folderId":folder,
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    set_room_policy(
        &db.conn,
        &EventEmitter::Noop,
        SetTodoRoomPolicyRequest {
            room_id: room.id.clone(),
            mode: TodoTrackingPolicy::Inherit,
            goal_id: Some(Some(original.id.clone())),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        sync::configure_turn_tracking(&db.conn, None, binding.conversation_id, None, 1)
            .await
            .unwrap(),
        Some(true)
    );
    let now = Utc::now().to_rfc3339();
    db.conn
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO room_run(room_id,run_id,generation,cycle_root_id,created_at)
         VALUES (?,'run',1,'run',?)",
            [room.id.clone().into(), now.clone().into()],
        ))
        .await
        .unwrap();
    db.conn.execute_raw(Statement::from_sql_and_values(DbBackend::Sqlite,
        "INSERT INTO room_delivery_receipt(receipt_id,room_id,run_id,round_no,target_member_id,request_id,request_hash,origin,status,binding_rev,binding_id,session_epoch,turn_key,created_at,updated_at)
         VALUES ('receipt',?,'run',1,?,'request','hash','user_direct','running',?,?,?,'turn',?,?)",
        [room.id.clone().into(), binding.member_id.clone().into(), room.binding_rev.into(), binding.binding_id.into(),
            binding.session_epoch.into(), now.clone().into(), now.clone().into()]
    )).await.unwrap();
    let (_, meta) =
        build_turn_injection(&db.conn, binding.conversation_id, "turn".into(), None, None)
            .await
            .unwrap()
            .unwrap();
    let proposed = r#"<codeg-todo>{"relation":"continue","summary":"Rename","ops":[{"op":"update_goal","title":"Improved"}]}</codeg-todo>"#;
    set_enabled(&db.conn, &EventEmitter::Noop, false)
        .await
        .unwrap();
    assert!(
        commit_conversation_turn_todo(&db.conn, &meta, Some(proposed))
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        commit_conversation_turn_todo(&db.conn, &meta, Some(proposed))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        require_goal(&db.conn, &original.id).await.unwrap().title,
        "Original"
    );
    assert!(
        super::suggestion::list(&db.conn, Some(&original.id), None)
            .await
            .unwrap()
            .is_empty()
    );
    db.conn.execute_raw(Statement::from_sql_and_values(DbBackend::Sqlite,
        "INSERT INTO group_chat_message(message_id,room_id,run_id,round_no,seq,visibility,sender_kind,member_id,kind,body_md,source_conversation_id,source_turn_key,idempotency_key,request_hash,created_at)
         VALUES ('message',?,'run',1,1,'public','member',?,'chat','A visible proposal',?,'turn','message','hash',?)",
        [room.id.clone().into(), binding.member_id.into(), binding.conversation_id.into(), now.into()]
    )).await.unwrap();
    let suggestions = super::suggestion::list(&db.conn, Some(&original.id), None)
        .await
        .unwrap();
    assert_eq!(suggestions.len(), 1);
    set_enabled(&db.conn, &EventEmitter::Noop, true)
        .await
        .unwrap();
    let id = &suggestions[0].id;
    assert_eq!(
        resolve_suggestion(&db.conn, &EventEmitter::Noop, id, true, None)
            .await
            .unwrap()
            .status,
        "adopted"
    );
    let updated = require_goal(&db.conn, &original.id).await.unwrap();
    assert_eq!(updated.title, "Improved");
    resolve_suggestion(&db.conn, &EventEmitter::Noop, id, true, None)
        .await
        .unwrap();
    assert_eq!(
        require_goal(&db.conn, &original.id)
            .await
            .unwrap()
            .write_version,
        updated.write_version
    );
}
