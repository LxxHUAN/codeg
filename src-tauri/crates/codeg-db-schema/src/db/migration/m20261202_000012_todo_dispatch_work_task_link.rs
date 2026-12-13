use sea_orm_migration::{prelude::*, sea_orm::ConnectionTrait};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        conn.execute_unprepared(
            "CREATE TABLE IF NOT EXISTS todo_dispatch (
                dispatch_id TEXT PRIMARY KEY NOT NULL,
                idempotency_key TEXT NOT NULL UNIQUE,
                request_hash TEXT NOT NULL,
                goal_id TEXT NOT NULL,
                subgoal_id TEXT,
                expected_write_version INTEGER NOT NULL,
                snapshot_write_version INTEGER NOT NULL,
                reopened INTEGER NOT NULL CHECK (reopened IN (0, 1)),
                channel TEXT NOT NULL CHECK (channel IN (
                    'continue_conversation', 'new_conversation', 'work_task', 'assistant'
                )),
                target_json TEXT NOT NULL,
                attachment_ids_json TEXT NOT NULL,
                goal_title_snapshot TEXT NOT NULL,
                snapshot_json TEXT NOT NULL,
                folder_id INTEGER,
                created_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_todo_dispatch_goal
                ON todo_dispatch(goal_id, created_at, dispatch_id);
            CREATE INDEX IF NOT EXISTS idx_todo_dispatch_folder
                ON todo_dispatch(folder_id) WHERE folder_id IS NOT NULL;
            CREATE TABLE IF NOT EXISTS todo_dispatch_receipt (
                dispatch_id TEXT PRIMARY KEY NOT NULL REFERENCES todo_dispatch(dispatch_id) ON DELETE RESTRICT,
                status TEXT NOT NULL CHECK (status IN ('pending','sending','sent','failed','delivery_unknown')),
                owner_instance TEXT NOT NULL,
                conversation_id INTEGER,
                work_task_id INTEGER,
                assistant_message_id INTEGER,
                reason_code TEXT,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_todo_dispatch_receipt_conversation
                ON todo_dispatch_receipt(conversation_id) WHERE conversation_id IS NOT NULL;",
        )
        .await?;
        for (column, alter) in [
            ("goal_id", "ALTER TABLE work_task ADD COLUMN goal_id TEXT"),
            (
                "subgoal_id",
                "ALTER TABLE work_task ADD COLUMN subgoal_id TEXT",
            ),
            (
                "goal_title_snapshot",
                "ALTER TABLE work_task ADD COLUMN goal_title_snapshot TEXT",
            ),
            (
                "todo_dispatch_id",
                "ALTER TABLE work_task ADD COLUMN todo_dispatch_id TEXT",
            ),
        ] {
            if !manager.has_column("work_task", column).await? {
                conn.execute_unprepared(alter).await?;
            }
        }
        conn.execute_unprepared(
            "CREATE INDEX IF NOT EXISTS idx_work_task_todo_goal
                ON work_task(goal_id) WHERE goal_id IS NOT NULL;
            CREATE INDEX IF NOT EXISTS idx_work_task_todo_subgoal
                ON work_task(subgoal_id) WHERE subgoal_id IS NOT NULL;
            CREATE UNIQUE INDEX IF NOT EXISTS uq_work_task_todo_dispatch
                ON work_task(todo_dispatch_id) WHERE todo_dispatch_id IS NOT NULL;",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
