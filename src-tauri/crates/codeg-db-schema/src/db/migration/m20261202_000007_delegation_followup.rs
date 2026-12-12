use sea_orm_migration::{prelude::*, sea_orm::ConnectionTrait};

const ATTEMPT_TABLE: &str = "CREATE TABLE IF NOT EXISTS delegation_attempt (
    task_id TEXT NOT NULL REFERENCES delegation_task(task_id) ON DELETE RESTRICT,
    attempt_epoch INTEGER NOT NULL,
    status TEXT NOT NULL,
    child_conversation_id INTEGER,
    child_turn_key TEXT,
    error_code TEXT,
    started_at TEXT,
    finished_at TEXT,
    PRIMARY KEY (task_id, attempt_epoch)
)";

const SNAPSHOT_ATTEMPT: &str = "INSERT INTO delegation_attempt
    (task_id, attempt_epoch, status, child_conversation_id, child_turn_key, error_code, started_at, finished_at)
    VALUES (NEW.task_id, NEW.attempt_epoch, NEW.status, NEW.child_conversation_id, NEW.child_turn_key,
        NEW.error_code, NEW.started_at, NEW.finished_at)
    ON CONFLICT (task_id, attempt_epoch) DO UPDATE SET status=excluded.status,
        child_conversation_id=excluded.child_conversation_id, child_turn_key=excluded.child_turn_key,
        error_code=excluded.error_code, started_at=excluded.started_at, finished_at=excluded.finished_at";

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        for (column, definition) in [
            ("root_task_id", "TEXT NULL"),
            ("previous_task_id", "TEXT NULL"),
            ("retry_of", "TEXT NULL"),
            ("retry_hops", "INTEGER NOT NULL DEFAULT 0"),
            ("child_transcript_tip", "TEXT NULL"),
        ] {
            if !manager.has_column("delegation_task", column).await? {
                conn.execute_unprepared(&format!(
                    "ALTER TABLE delegation_task ADD COLUMN {column} {definition}"
                ))
                .await?;
            }
        }
        if manager
            .has_column("delegation_task", "retry_hops_used")
            .await?
        {
            conn.execute_unprepared(
                "UPDATE delegation_task SET retry_hops=retry_hops_used WHERE retry_hops_used > retry_hops",
            ).await?;
        }
        for ddl in [
            ATTEMPT_TABLE,
            "CREATE TABLE IF NOT EXISTS delegation_child_claim (
                child_conversation_id INTEGER PRIMARY KEY,
                task_id TEXT NOT NULL REFERENCES delegation_task(task_id) ON DELETE RESTRICT,
                attempt_epoch INTEGER NOT NULL
            )",
            "CREATE INDEX IF NOT EXISTS idx_delegation_child_claim_task ON delegation_child_claim(task_id, attempt_epoch)",
            "INSERT OR IGNORE INTO delegation_attempt
                (task_id, attempt_epoch, status, child_conversation_id, child_turn_key, error_code, started_at, finished_at)
                SELECT task_id, attempt_epoch, status, child_conversation_id, child_turn_key, error_code, started_at,
                    finished_at FROM delegation_task",
            "CREATE TRIGGER IF NOT EXISTS delegation_release_child_claim
                AFTER UPDATE OF released_at ON delegation_task
                WHEN NEW.released_at IS NOT NULL AND NEW.status IN ('completed', 'failed', 'canceled')
                BEGIN
                    DELETE FROM delegation_child_claim WHERE task_id=NEW.task_id AND attempt_epoch=NEW.attempt_epoch;
                END",
        ] {
            conn.execute_unprepared(ddl).await?;
        }
        for (suffix, change) in [
            ("insert", "INSERT"),
            ("update", "UPDATE OF attempt_epoch, status, child_conversation_id, child_turn_key, error_code, started_at, finished_at"),
        ] {
            conn.execute_unprepared(&format!(
                "CREATE TRIGGER IF NOT EXISTS delegation_attempt_{suffix} AFTER {change} ON delegation_task
                BEGIN {SNAPSHOT_ATTEMPT}; END",
            )).await?;
        }
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use sea_orm_migration::sea_orm::{Database, DbBackend, Statement};

    pub(in crate::db::migration) async fn reruns_and_preserves_attempts() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        let schema = SchemaManager::new(&db);
        super::super::m20261202_000002_delegation_task::Migration
            .up(&schema)
            .await
            .unwrap();
        db.execute_unprepared(
            "INSERT INTO delegation_task (task_id, parent_conversation_id, parent_turn_key, agent_type,
                root_task_id, retry_hops_used, status, created_at, updated_at)
             VALUES ('old', 1, 'parent', 'codex', 'old', 1, 'canceled', 'a', 'a');
             ALTER TABLE delegation_task ADD COLUMN retry_hops INTEGER NOT NULL DEFAULT 0",
        ).await.unwrap();
        Migration.up(&schema).await.unwrap();
        db.execute_unprepared(
            "UPDATE delegation_task SET attempt_epoch=2, status='running' WHERE task_id='old';
             INSERT INTO delegation_child_claim VALUES (3, 'old', 2)",
        )
        .await
        .unwrap();
        let claim = "INSERT INTO delegation_child_claim VALUES (3, 'old', 2)";
        assert!(db.execute_unprepared(claim).await.is_err());
        Migration.up(&schema).await.unwrap();
        db.execute_unprepared(
            "UPDATE delegation_task SET status='completed', released_at='b' WHERE task_id='old'",
        )
        .await
        .unwrap();
        let rows = db
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT status FROM delegation_attempt WHERE task_id='old' ORDER BY attempt_epoch",
            ))
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].try_get::<String>("", "status").unwrap(), "canceled");
        assert_eq!(
            rows[1].try_get::<String>("", "status").unwrap(),
            "completed"
        );
        db.execute_unprepared(claim).await.unwrap();
        assert!(schema
            .has_column("delegation_task", "retry_hops")
            .await
            .unwrap());
    }
}
