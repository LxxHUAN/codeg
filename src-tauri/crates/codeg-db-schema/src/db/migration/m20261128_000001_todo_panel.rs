use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::{ConnectionTrait, TransactionTrait};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let txn = manager.get_connection().begin().await?;
        txn.execute_unprepared(
            r#"CREATE TABLE IF NOT EXISTS todo_goal (
                id TEXT PRIMARY KEY NOT NULL, title TEXT NOT NULL,
                description_md TEXT NOT NULL DEFAULT '', subgoals_md TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'active', priority TEXT NOT NULL DEFAULT 'medium',
                folder_id INTEGER NULL REFERENCES folder(id), color TEXT NOT NULL DEFAULT '#3b82f6',
                due_date TEXT NULL, pinned BOOLEAN NOT NULL DEFAULT FALSE,
                tags_json TEXT NOT NULL DEFAULT '[]', md_sync_enabled BOOLEAN NOT NULL DEFAULT FALSE,
                md_sync_path TEXT NULL, md_last_synced_at timestamp_with_timezone_text NULL,
                sort_order INTEGER NOT NULL DEFAULT 0,
                created_at timestamp_with_timezone_text NOT NULL,
                updated_at timestamp_with_timezone_text NOT NULL
            )"#,
        ).await?;
        txn.execute_unprepared(
            r#"CREATE TABLE IF NOT EXISTS todo_attachment (
                id TEXT PRIMARY KEY NOT NULL,
                goal_id TEXT NOT NULL REFERENCES todo_goal(id) ON DELETE CASCADE,
                kind TEXT NOT NULL, storage_mode TEXT NOT NULL,
                display_name TEXT NOT NULL, original_path TEXT NOT NULL,
                stored_path TEXT NULL, size_bytes BIGINT NULL,
                include_in_dispatch BOOLEAN NOT NULL DEFAULT TRUE,
                created_at timestamp_with_timezone_text NOT NULL,
                updated_at timestamp_with_timezone_text NOT NULL
            )"#,
        ).await?;
        txn.execute_unprepared("CREATE INDEX IF NOT EXISTS idx_todo_attachment_goal_id ON todo_attachment(goal_id)").await?;
        txn.commit().await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("DROP TABLE IF EXISTS todo_attachment").await?;
        manager.get_connection().execute_unprepared("DROP TABLE IF EXISTS todo_goal").await?;
        Ok(())
    }
}
