use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::ConnectionTrait;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        conn.execute_unprepared(
            "CREATE TABLE IF NOT EXISTS group_chat_room_state (
                room_id TEXT PRIMARY KEY NOT NULL,
                state_rev INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL
            )",
        )
        .await?;
        conn.execute_unprepared(
            "CREATE TABLE IF NOT EXISTS room_run (
                room_id TEXT NOT NULL REFERENCES group_chat_room_state(room_id) ON DELETE RESTRICT,
                run_id TEXT NOT NULL,
                generation INTEGER NOT NULL,
                cycle_root_id TEXT NOT NULL,
                round_no INTEGER NOT NULL DEFAULT 1,
                state TEXT NOT NULL DEFAULT 'active'
                    CHECK(state IN ('active','collecting','stopping','completed','stopped')),
                max_rounds INTEGER NOT NULL DEFAULT 4,
                close_reason TEXT NULL,
                control_outbox_json TEXT NOT NULL DEFAULT '[]',
                created_at TEXT NOT NULL,
                finished_at TEXT NULL,
                PRIMARY KEY(room_id, run_id),
                UNIQUE(room_id, generation),
                UNIQUE(room_id, cycle_root_id, round_no)
            )",
        )
        .await?;
        conn.execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_room_run_open ON room_run(room_id)
             WHERE state IN ('active','collecting','stopping')",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::migration::m20261202_000004_group_chat_binding_recovery as binding;
    use sea_orm_migration::sea_orm::Database;

    #[tokio::test]
    async fn room_run_migration_commutes_with_binding_recovery_and_keeps_history() {
        for binding_first in [false, true] {
            let db = Database::connect("sqlite::memory:").await.unwrap();
            db.execute_unprepared("PRAGMA foreign_keys = ON")
                .await
                .unwrap();
            let schema = SchemaManager::new(&db);
            if binding_first {
                binding::Migration.up(&schema).await.unwrap();
            }
            Migration.up(&schema).await.unwrap();
            binding::Migration.up(&schema).await.unwrap();
            Migration.up(&schema).await.unwrap();
            Migration.down(&schema).await.unwrap();
            db.execute_unprepared(
                "INSERT INTO group_chat_room_state(room_id, updated_at)
                 VALUES ('r','2026-12-02T00:00:00Z')",
            )
            .await
            .unwrap();
            let add = |id: &str, generation: i64, cycle: &str, state: &str| {
                format!(
                    "INSERT INTO room_run(room_id, run_id, generation, cycle_root_id, state, created_at)
                     VALUES ('r','{id}',{generation},'{cycle}','{state}','2026-12-02T00:00:00Z')"
                )
            };
            db.execute_unprepared(&add("one", 1, "one", "active"))
                .await
                .unwrap();
            for sql in [
                add("two", 2, "two", "collecting"),
                add("two", 1, "two", "completed"),
                add("two", 2, "one", "stopped"),
                add("two", 2, "two", "deleting"),
                "DELETE FROM group_chat_room_state WHERE room_id='r'".into(),
            ] {
                assert!(db.execute_unprepared(&sql).await.is_err(), "{sql}");
            }
            db.execute_unprepared("UPDATE room_run SET state='completed'")
                .await
                .unwrap();
            db.execute_unprepared(&add("two", 2, "two", "stopping"))
                .await
                .unwrap();
        }
    }
}
