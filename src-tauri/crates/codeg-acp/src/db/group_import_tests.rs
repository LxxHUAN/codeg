use std::collections::HashSet;
use crate::db::service::{conversation_service, import_service::{DeletedPolicy, ImportOutcome, test_helpers::*}};
use crate::db::test_helpers::{fresh_in_memory_db, seed_folder};
use crate::models::AgentType;

#[tokio::test]
async fn group_chat_import_restore_releases_ownership_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let room = crate::group_chat::test_prompt_room(dir.path(), None, None);
    let binding = crate::group_chat::ensure_group_chat_binding(
        db.conn.clone(),
        crate::web::event_bridge::EventEmitter::Noop,
        dir.path().to_owned(),
        room.id.clone(),
    )
    .await
    .unwrap();
    let cid = binding.conversation_id;
    conversation_service::bind_external_id(&db.conn, cid, "group-transcript", &[])
        .await
        .unwrap();
    crate::group_chat::delete_room_with_cleanup(
        db.conn.clone(),
        crate::web::event_bridge::EventEmitter::Noop,
        crate::acp::manager::ConnectionManager::new(),
        dir.path().to_owned(),
        room.id.clone(),
    )
    .await
    .unwrap();
    let new_folder = seed_folder(&db, "/tmp/group-restore").await;
    let at = AgentType::Codex;
    let summary = summary("group-transcript", Some("Restored"));
    assert_eq!(
        import_one_skip(&db.conn, new_folder, &at, &summary)
            .await
            .unwrap(),
        ImportOutcome::Skipped
    );
    assert_eq!(
        import_one(
            &db.conn,
            new_folder,
            &at,
            &summary,
            DeletedPolicy::Restore,
            &HashSet::new()
        )
        .await
        .unwrap(),
        ImportOutcome::Restored,
    );
    let row = find_row(&db.conn, "group-transcript").await;
    assert_eq!(row.id, cid);
    assert_eq!(row.folder_id, new_folder);
    assert!(row.group_room_id.is_none());
    assert!(row.deleted_at.is_none());
    assert!(crate::group_chat::list_rooms(dir.path())
        .unwrap()
        .is_empty());
    let tombstone = sea_orm::ConnectionTrait::query_one_raw(
        &db.conn,
        sea_orm::Statement::from_sql_and_values(
            sea_orm::DbBackend::Sqlite,
            "SELECT lifecycle FROM group_chat_room_state WHERE room_id = ?",
            [room.id.into()],
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        tombstone.try_get::<String>("", "lifecycle").unwrap(),
        "deleted"
    );
    assert!(
        conversation_service::list_all(&db.conn, None, None, None, None, None, false)
            .await
            .unwrap()
            .iter()
            .any(|row| row.id == cid)
    );
}

#[tokio::test]
async fn import_restore_retires_a_stale_live_room_binding() {
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    let dir = tempfile::tempdir().unwrap();
    let db = fresh_in_memory_db().await;
    let room = crate::group_chat::test_prompt_room(dir.path(), None, None);
    let binding = crate::group_chat::ensure_group_chat_binding(
        db.conn.clone(),
        crate::web::event_bridge::EventEmitter::Noop,
        dir.path().to_owned(),
        room.id.clone(),
    )
    .await
    .unwrap();
    let cid = binding.conversation_id;
    conversation_service::bind_external_id(&db.conn, cid, "stale-group-transcript", &[])
        .await
        .unwrap();
    // Seed a soft deletion made before the reverse-binding cleanup existed.
    db.conn
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE conversation SET deleted_at = CURRENT_TIMESTAMP WHERE id = ?",
            [cid.into()],
        ))
        .await
        .unwrap();
    let folder = seed_folder(&db, "/tmp/group-restore-stale-binding").await;
    let selection = summary("stale-group-transcript", Some("Restored"));
    db.conn
        .execute_unprepared(
            "CREATE TRIGGER reject_room_release BEFORE UPDATE ON room_member_session
             BEGIN SELECT RAISE(ABORT, 'test retirement failure'); END",
        )
        .await
        .unwrap();
    assert!(import_one(
        &db.conn,
        folder,
        &AgentType::Codex,
        &selection,
        DeletedPolicy::Restore,
        &HashSet::new(),
    )
    .await
    .is_err());
    let unchanged = find_row(&db.conn, "stale-group-transcript").await;
    assert!(unchanged.deleted_at.is_some());
    assert_eq!(unchanged.group_room_id.as_deref(), Some(room.id.as_str()));
    db.conn
        .execute_unprepared("DROP TRIGGER reject_room_release")
        .await
        .unwrap();

    assert_eq!(
        import_one(
            &db.conn,
            folder,
            &AgentType::Codex,
            &selection,
            DeletedPolicy::Restore,
            &HashSet::new(),
        )
        .await
        .unwrap(),
        ImportOutcome::Restored,
    );

    let retired = db
        .conn
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT ownership, retired_at IS NOT NULL AS retired
             FROM room_member_session WHERE room_id = ? AND conversation_id = ?",
            [room.id.into(), cid.into()],
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        retired.try_get::<String>("", "ownership").unwrap(),
        "released"
    );
    assert!(retired.try_get::<bool>("", "retired").unwrap());
    let summary = conversation_service::get_by_id(&db.conn, cid)
        .await
        .unwrap();
    assert!(!summary.sidebar_hidden);
}
