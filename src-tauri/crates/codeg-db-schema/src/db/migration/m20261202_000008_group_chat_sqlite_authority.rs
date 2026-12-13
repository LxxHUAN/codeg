use sea_orm_migration::{prelude::*, sea_orm::ConnectionTrait};

#[derive(DeriveMigrationName)]
pub struct Migration;

const ROOM_COLUMNS: &[(&str, &str)] = &[
    (
        "lifecycle",
        "TEXT NOT NULL DEFAULT 'active' CHECK(lifecycle IN ('active','rebinding','deleting','deleted'))",
    ),
    ("binding_rev", "INTEGER NOT NULL DEFAULT 0"),
    ("folder_id", "INTEGER"),
    (
        "workspace_path",
        "TEXT CHECK((folder_id IS NULL) = (workspace_path IS NULL))",
    ),
    ("wiki_workspace_path", "TEXT"),
    ("config_json", "TEXT NOT NULL DEFAULT '{}'"),
    ("legacy_history_ref_json", "TEXT"),
    ("last_public_seq", "INTEGER NOT NULL DEFAULT 0"),
    ("pending_cleanup_json", "TEXT NOT NULL DEFAULT '[]'"),
    ("deleted_at", "TEXT"),
];

const RUN_COLUMNS: &[(&str, &str)] = &[
    (
        "blind_state",
        "TEXT NOT NULL DEFAULT 'off' CHECK(blind_state IN ('off','private','published','void'))",
    ),
    ("blind_deadline_at", "TEXT"),
    ("blind_participants_json", "TEXT NOT NULL DEFAULT '[]'"),
    ("max_posts", "INTEGER NOT NULL DEFAULT 64"),
    ("max_posts_per_member", "INTEGER NOT NULL DEFAULT 8"),
];

const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS room_member_session (
        binding_id TEXT PRIMARY KEY NOT NULL,
        room_id TEXT NOT NULL REFERENCES group_chat_room_state(room_id) ON DELETE RESTRICT,
        member_id TEXT NOT NULL,
        conversation_id INTEGER NOT NULL UNIQUE REFERENCES conversation(id) ON DELETE RESTRICT,
        ownership TEXT NOT NULL DEFAULT 'owned' CHECK(ownership IN ('owned','released')),
        session_epoch INTEGER NOT NULL,
        last_seen_seq INTEGER NOT NULL DEFAULT 0,
        created_at TEXT NOT NULL,
        retired_at TEXT,
        UNIQUE(room_id, member_id, session_epoch),
        UNIQUE(room_id, member_id, binding_id, session_epoch)
    )",
    "CREATE UNIQUE INDEX IF NOT EXISTS uq_room_member_session_live
        ON room_member_session(room_id, member_id) WHERE retired_at IS NULL",
    "CREATE TABLE IF NOT EXISTS group_chat_message (
        message_id TEXT PRIMARY KEY NOT NULL,
        room_id TEXT NOT NULL,
        run_id TEXT NOT NULL,
        round_no INTEGER NOT NULL,
        seq INTEGER,
        visibility TEXT NOT NULL CHECK(visibility IN ('private','public','void')),
        sender_kind TEXT NOT NULL CHECK(sender_kind IN ('user','member','system')),
        member_id TEXT,
        sender_snapshot_json TEXT NOT NULL DEFAULT '{}',
        agent_type TEXT,
        kind TEXT NOT NULL CHECK(kind IN ('chat','progress','handoff','summary')),
        body_md TEXT NOT NULL,
        mentions_json TEXT NOT NULL DEFAULT '[]',
        source_conversation_id INTEGER,
        source_turn_key TEXT,
        reply_to_seq INTEGER,
        artifact_ref TEXT,
        task_id TEXT,
        idempotency_key TEXT NOT NULL,
        request_hash TEXT NOT NULL,
        created_at TEXT NOT NULL,
        published_at TEXT,
        FOREIGN KEY(room_id, run_id) REFERENCES room_run(room_id, run_id) ON DELETE RESTRICT,
        UNIQUE(room_id, idempotency_key),
        CHECK((visibility = 'public' AND seq IS NOT NULL AND seq > 0)
             OR (visibility IN ('private','void') AND seq IS NULL))
    )",
    "CREATE UNIQUE INDEX IF NOT EXISTS uq_group_chat_message_seq
        ON group_chat_message(room_id, seq) WHERE seq IS NOT NULL",
    "CREATE INDEX IF NOT EXISTS idx_group_chat_message_run_visibility
        ON group_chat_message(room_id, run_id, visibility, created_at, message_id)",
    "CREATE TABLE IF NOT EXISTS room_delivery_receipt (
        receipt_id TEXT PRIMARY KEY NOT NULL,
        room_id TEXT NOT NULL,
        run_id TEXT NOT NULL,
        round_no INTEGER NOT NULL,
        target_member_id TEXT NOT NULL,
        request_id TEXT NOT NULL,
        request_hash TEXT NOT NULL,
        origin TEXT NOT NULL CHECK(origin IN ('user_direct','lead','delegation','user_summary','member_mention')),
        status TEXT NOT NULL DEFAULT 'queued'
            CHECK(status IN ('queued','reserved','sending','running','completed','not_sent','rejected',
                'delivery_unknown','canceled','failed','canceled_policy','rejected_budget')),
        binding_rev INTEGER NOT NULL,
        binding_id TEXT,
        session_epoch INTEGER,
        turn_key TEXT,
        task_id TEXT,
        source_message_id TEXT,
        trigger_seq INTEGER,
        context_from_seq INTEGER,
        context_through_seq INTEGER,
        attempt_epoch INTEGER NOT NULL DEFAULT 1,
        owner_instance TEXT,
        lease_ref INTEGER,
        lease_fence INTEGER,
        expires_at TEXT,
        reason_code TEXT,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        FOREIGN KEY(room_id, run_id) REFERENCES room_run(room_id, run_id) ON DELETE RESTRICT,
        FOREIGN KEY(room_id, target_member_id, binding_id, session_epoch)
            REFERENCES room_member_session(room_id, member_id, binding_id, session_epoch) ON DELETE RESTRICT,
        UNIQUE(room_id, run_id, target_member_id, request_id)
    )",
    "CREATE UNIQUE INDEX IF NOT EXISTS uq_room_delivery_task
        ON room_delivery_receipt(task_id) WHERE task_id IS NOT NULL",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        for (table, columns) in [
            ("group_chat_room_state", ROOM_COLUMNS),
            ("room_run", RUN_COLUMNS),
        ] {
            for (column, definition) in columns {
                if !manager.has_column(table, *column).await? {
                    conn.execute_unprepared(&format!(
                        "ALTER TABLE {table} ADD COLUMN {column} {definition}"
                    ))
                    .await?;
                }
            }
        }
        for statement in SCHEMA {
            conn.execute_unprepared(statement).await?;
        }
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm_migration::sea_orm::{Database, DbBackend, Statement};

    #[tokio::test]
    async fn group_chat_stage8_migration_is_idempotent_and_fences_sequences() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        db.execute_unprepared(
            "PRAGMA foreign_keys=ON; CREATE TABLE conversation(id INTEGER PRIMARY KEY);",
        )
        .await
        .unwrap();
        let schema = SchemaManager::new(&db);
        super::super::m20261202_000003_group_chat_room_run::Migration
            .up(&schema)
            .await
            .unwrap();
        db.execute_unprepared(
            "ALTER TABLE group_chat_room_state ADD COLUMN binding_rev INTEGER NOT NULL DEFAULT 0;
             INSERT INTO group_chat_room_state(room_id,updated_at,binding_rev) VALUES ('room','old',11);
             INSERT INTO room_run(room_id,run_id,generation,cycle_root_id,created_at) VALUES ('room','run',1,'run','old');
             INSERT INTO conversation(id) VALUES (1),(2);",
        ).await.unwrap();
        for _ in 0..2 {
            Migration.up(&schema).await.unwrap();
        }
        let state = db
            .query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT binding_rev,lifecycle FROM group_chat_room_state WHERE room_id='room'"
                    .to_owned(),
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(state.try_get::<i64>("", "binding_rev").unwrap(), 11);
        assert_eq!(state.try_get::<String>("", "lifecycle").unwrap(), "active");
        db.execute_unprepared(
            "INSERT INTO room_member_session(binding_id,room_id,member_id,conversation_id,session_epoch,created_at)
             VALUES ('b','room','a',1,1,'now');
             INSERT INTO group_chat_message(message_id,room_id,run_id,round_no,visibility,sender_kind,kind,body_md,idempotency_key,request_hash,created_at)
             VALUES ('m','room','run',1,'private','member','chat','result','final','hash','now');",
        ).await.unwrap();
        for invalid in [
            "INSERT INTO room_member_session(binding_id,room_id,member_id,conversation_id,session_epoch,created_at)
             VALUES ('b2','room','a',2,2,'now')",
            "UPDATE group_chat_message SET visibility='public' WHERE message_id='m'",
            "UPDATE group_chat_message SET seq=1 WHERE message_id='m'",
            "INSERT INTO room_delivery_receipt(receipt_id,room_id,run_id,round_no,target_member_id,request_id,request_hash,origin,binding_rev,binding_id,session_epoch,created_at,updated_at)
             VALUES ('d','room','run',1,'other','request','hash','user_direct',11,'b',1,'now','now')",
        ] {
            assert!(db.execute_unprepared(invalid).await.is_err(), "{invalid}");
        }
        db.execute_unprepared(
            "UPDATE group_chat_message SET visibility='public',seq=1 WHERE message_id='m'",
        )
        .await
        .unwrap();
        let fk = db
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                "PRAGMA foreign_key_check".to_owned(),
            ))
            .await
            .unwrap();
        assert!(fk.is_empty());
    }
}
