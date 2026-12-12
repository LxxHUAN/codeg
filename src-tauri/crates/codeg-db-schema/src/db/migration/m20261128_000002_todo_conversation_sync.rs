use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, TransactionTrait};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let txn = manager.get_connection().begin().await?;
        for sql in [
            "ALTER TABLE todo_goal ADD COLUMN origin TEXT NOT NULL DEFAULT 'user'",
            "ALTER TABLE todo_goal ADD COLUMN locked_fields_json TEXT NOT NULL DEFAULT '[]'",
            "ALTER TABLE todo_goal ADD COLUMN rev INTEGER NOT NULL DEFAULT 1",
            "CREATE TABLE todo_conversation_state (conversation_id INTEGER PRIMARY KEY REFERENCES conversation(id) ON DELETE CASCADE, tracking_enabled BOOLEAN NOT NULL DEFAULT 1, active_goal_id TEXT NULL REFERENCES todo_goal(id) ON DELETE SET NULL, updated_at timestamp_with_timezone_text NOT NULL)",
            "CREATE TABLE todo_goal_conversation (id TEXT PRIMARY KEY NOT NULL, goal_id TEXT NOT NULL REFERENCES todo_goal(id) ON DELETE CASCADE, conversation_id INTEGER NOT NULL REFERENCES conversation(id) ON DELETE CASCADE, role TEXT NOT NULL DEFAULT 'participant', created_at timestamp_with_timezone_text NOT NULL, updated_at timestamp_with_timezone_text NOT NULL)",
            "CREATE UNIQUE INDEX idx_todo_goal_conversation_unique ON todo_goal_conversation(goal_id, conversation_id)",
            "CREATE INDEX idx_todo_goal_conversation_conv ON todo_goal_conversation(conversation_id)",
            "CREATE TABLE todo_conversation_turn_event (id TEXT PRIMARY KEY NOT NULL, conversation_id INTEGER NOT NULL REFERENCES conversation(id) ON DELETE CASCADE, turn_key TEXT NOT NULL, goal_id TEXT NULL REFERENCES todo_goal(id) ON DELETE SET NULL, relation TEXT NOT NULL, source TEXT NOT NULL, summary TEXT NOT NULL DEFAULT '', ops_json TEXT NOT NULL DEFAULT '[]', skipped_locked_json TEXT NOT NULL DEFAULT '[]', before_snapshot_json TEXT NOT NULL DEFAULT '{}', reverted_at timestamp_with_timezone_text NULL, created_at timestamp_with_timezone_text NOT NULL)",
            "CREATE UNIQUE INDEX idx_todo_conv_turn_event_unique ON todo_conversation_turn_event(conversation_id, turn_key)",
            "CREATE INDEX idx_todo_conv_turn_event_conv_created ON todo_conversation_turn_event(conversation_id, created_at)",
        ] { txn.execute_unprepared(sql).await?; }
        txn.commit().await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        for sql in ["DROP TABLE IF EXISTS todo_conversation_turn_event", "DROP TABLE IF EXISTS todo_goal_conversation", "DROP TABLE IF EXISTS todo_conversation_state"] { conn.execute_unprepared(sql).await?; }
        // SQLite cannot drop columns on older supported builds; these defaulted
        // columns are harmless if this development migration is rolled back.
        Ok(())
    }
}
