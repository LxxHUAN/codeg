#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm_migration::sea_orm::Database;

    #[tokio::test]
    async fn migration_preserves_audit_rows_and_rejects_invalid_states() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        let schema = SchemaManager::new(&db);
        Migration.up(&schema).await.unwrap();
        let insert = |task: &str, request: &str, status: &str, result: &str| {
            format!(
                "INSERT INTO delegation_task
                 (task_id, parent_conversation_id, parent_turn_key, agent_type, root_task_id,
                  request_id, status, result_state, created_at, updated_at)
                 VALUES ('{task}', 1, 'turn-1', 'codex', '{task}', '{request}', '{status}',
                         '{result}', '2026-12-02T00:00:00Z', '2026-12-02T00:00:00Z')"
            )
        };
        db.execute_unprepared(&insert("t1", "r1", "completed", "available"))
            .await
            .unwrap();
        for invalid in [
            insert("t2", "r1", "reserved", "pending"),
            insert("t3", "r3", "stopping", "pending"),
            insert("t4", "r4", "canceled", "evicted"),
        ] {
            assert!(db.execute_unprepared(&invalid).await.is_err(), "{invalid}");
        }
        Migration.up(&schema).await.unwrap();
        Migration.down(&schema).await.unwrap();
        assert!(db
            .execute_unprepared(&insert("t5", "r1", "completed", "available"))
            .await
            .is_err());
    }
}
use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::ConnectionTrait;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        conn.execute_unprepared(
            "CREATE TABLE IF NOT EXISTS delegation_task (
                task_id TEXT PRIMARY KEY NOT NULL,
                parent_conversation_id INTEGER NOT NULL,
                parent_turn_key TEXT NOT NULL,
                parent_tool_use_id TEXT,
                child_conversation_id INTEGER,
                child_turn_key TEXT,
                agent_type TEXT NOT NULL,
                assistant_snapshot TEXT,
                room_id TEXT,
                run_id TEXT,
                generation INTEGER,
                workspace_key TEXT,
                relation TEXT NOT NULL DEFAULT 'start' CHECK(relation IN ('start','continue','retry')),
                root_task_id TEXT NOT NULL,
                previous_task_id TEXT,
                retry_of TEXT,
                retry_hops_used INTEGER NOT NULL DEFAULT 0,
                request_id TEXT,
                request_hash TEXT,
                attempt_epoch INTEGER NOT NULL DEFAULT 1,
                status TEXT NOT NULL CHECK(status IN ('reserved','running','completed','failed','canceled')),
                stop_reason TEXT,
                error_code TEXT,
                error_message TEXT,
                result_text TEXT,
                result_state TEXT NOT NULL DEFAULT 'pending'
                    CHECK(result_state IN ('pending','available','truncated','legacy_missing','expired')),
                result_bytes INTEGER,
                truncated INTEGER NOT NULL DEFAULT 0,
                result_progress_json TEXT,
                started_at TEXT,
                finished_at TEXT,
                released_at TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                parent_scope_id TEXT,
                task_spec_json TEXT,
                auth_scope_json TEXT,
                parent_task_id TEXT,
                owner_instance TEXT,
                execution_identity_json TEXT
            )",
        )
        .await?;
        for sql in [
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_delegation_req
                ON delegation_task(parent_conversation_id, request_id) WHERE request_id IS NOT NULL",
            "CREATE INDEX IF NOT EXISTS idx_delegation_parent_status
                ON delegation_task(parent_conversation_id, status)",
            "CREATE INDEX IF NOT EXISTS idx_delegation_room_run
                ON delegation_task(room_id, run_id, status)",
            "CREATE INDEX IF NOT EXISTS idx_delegation_child
                ON delegation_task(child_conversation_id, status)",
            "CREATE INDEX IF NOT EXISTS idx_delegation_parent_task
                ON delegation_task(parent_task_id, status)",
        ] {
            conn.execute_unprepared(sql).await?;
        }
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
