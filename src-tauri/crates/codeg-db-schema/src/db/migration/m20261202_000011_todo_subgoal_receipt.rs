use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::ConnectionTrait;

#[derive(DeriveMigrationName)]
pub struct Migration;

const RECEIPT_TABLE: &str = "todo_conversation_turn_receipt";
const EVENT_TABLE: &str = "todo_conversation_turn_event";
const COLUMNS: &[(&str, &str, &str)] = &[
    (
        RECEIPT_TABLE,
        "outcome",
        "TEXT NULL CHECK(outcome IN ('synced','skipped','timeout','failed'))",
    ),
    (RECEIPT_TABLE, "reason", "TEXT NULL"),
    (
        RECEIPT_TABLE,
        "omitted_count",
        "INTEGER NOT NULL DEFAULT 0 CHECK(omitted_count >= 0)",
    ),
    (RECEIPT_TABLE, "subgoal_map_json", "TEXT NULL"),
    (
        EVENT_TABLE,
        "omitted_count",
        "INTEGER NOT NULL DEFAULT 0 CHECK(omitted_count >= 0)",
    ),
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        for &(table, column, definition) in COLUMNS {
            if !manager.has_column(table, column).await? {
                db.execute_unprepared(&format!(
                    "ALTER TABLE {table} ADD COLUMN {column} {definition}"
                ))
                .await?;
            }
        }
        db.execute_unprepared(
            "CREATE TABLE IF NOT EXISTS todo_subgoal (
                id TEXT PRIMARY KEY NOT NULL,
                goal_id TEXT NOT NULL REFERENCES todo_goal(id) ON DELETE CASCADE,
                ordinal INTEGER NOT NULL CHECK(ordinal >= 0),
                level INTEGER NOT NULL CHECK(level >= 0),
                title TEXT NOT NULL,
                description TEXT NOT NULL,
                checked INTEGER NOT NULL CHECK(checked IN (0, 1)),
                path_json TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                retired_at TEXT NULL
            );
            CREATE UNIQUE INDEX IF NOT EXISTS uq_todo_subgoal_active_ordinal
                ON todo_subgoal (goal_id, ordinal) WHERE retired_at IS NULL;
            CREATE INDEX IF NOT EXISTS idx_todo_subgoal_goal ON todo_subgoal (goal_id);
            CREATE TABLE IF NOT EXISTS todo_subgoal_reconcile_audit (
                id TEXT PRIMARY KEY NOT NULL,
                goal_id TEXT NOT NULL,
                reason TEXT NOT NULL,
                detail_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_todo_subgoal_reconcile_audit_goal
                ON todo_subgoal_reconcile_audit (goal_id, created_at);",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        // Expand only: disabling injection preserves audited identities and receipts.
        Ok(())
    }
}
