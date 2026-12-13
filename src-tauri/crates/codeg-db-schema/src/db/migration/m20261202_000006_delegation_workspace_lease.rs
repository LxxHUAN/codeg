use sea_orm_migration::{prelude::*, sea_orm::ConnectionTrait};

const LEASE_TABLE: &str = "CREATE TABLE IF NOT EXISTS delegation_workspace_lease (
    lease_id INTEGER PRIMARY KEY AUTOINCREMENT,
    workspace_key TEXT NOT NULL,
    lease_group_id TEXT NULL,
    holder_kind TEXT NOT NULL,
    holder_id TEXT NOT NULL,
    holder_task_id TEXT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('read', 'write')),
    owner_instance TEXT NOT NULL,
    fence INTEGER NOT NULL DEFAULT 0,
    process_identity_json TEXT NULL,
    heartbeat_at TEXT NOT NULL,
    released_at TEXT NULL,
    created_at TEXT NOT NULL
)";

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        for ddl in [
            LEASE_TABLE,
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_delegation_workspace_lease_active_writer
                ON delegation_workspace_lease(workspace_key, holder_kind)
                WHERE mode = 'write' AND released_at IS NULL",
            "CREATE INDEX IF NOT EXISTS idx_delegation_workspace_lease_workspace
                ON delegation_workspace_lease(workspace_key, released_at)",
            "CREATE INDEX IF NOT EXISTS idx_delegation_workspace_lease_holder
                ON delegation_workspace_lease(holder_kind, holder_id, released_at)",
            "CREATE INDEX IF NOT EXISTS idx_delegation_workspace_lease_group
                ON delegation_workspace_lease(lease_group_id, released_at)",
            "CREATE INDEX IF NOT EXISTS idx_delegation_workspace_lease_task
                ON delegation_workspace_lease(holder_task_id, released_at)",
            "CREATE TABLE IF NOT EXISTS delegation_parent_budget (
                parent_conversation_id INTEGER NOT NULL,
                parent_scope_id TEXT NOT NULL,
                budget_used INTEGER NOT NULL DEFAULT 0,
                budget_limit INTEGER NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (parent_conversation_id, parent_scope_id)
            )",
        ] {
            conn.execute_unprepared(ddl).await?;
        }
        for column in ["requested_mode", "effective_mode", "downgrade_reason"] {
            if !manager.has_column("delegation_task", column).await? {
                conn.execute_unprepared(&format!(
                    "ALTER TABLE delegation_task ADD COLUMN {column} TEXT NULL"
                ))
                .await?;
            }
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
    async fn delegation_workspace_lease_migration_recovers_partial_ddl_and_reruns() {
        let conn = Database::connect("sqlite::memory:").await.unwrap();
        conn.execute_unprepared(
            "CREATE TABLE delegation_task (task_id TEXT PRIMARY KEY);
             INSERT INTO delegation_task VALUES ('before'), ('partial');
             ALTER TABLE delegation_task ADD COLUMN requested_mode TEXT NULL;
             UPDATE delegation_task SET requested_mode = 'parallel' WHERE task_id = 'partial'",
        )
        .await
        .unwrap();
        conn.execute_unprepared(LEASE_TABLE).await.unwrap();
        let schema = SchemaManager::new(&conn);
        Migration.up(&schema).await.unwrap();
        Migration.up(&schema).await.unwrap();
        assert!(schema.has_table("delegation_parent_budget").await.unwrap());
        let rows = conn
            .query_all_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT requested_mode, effective_mode, downgrade_reason FROM delegation_task
                 ORDER BY task_id",
            ))
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0]
                .try_get::<Option<String>>("", "requested_mode")
                .unwrap(),
            None
        );
        assert_eq!(
            rows[1].try_get::<String>("", "requested_mode").unwrap(),
            "parallel"
        );
        for row in rows {
            for column in ["effective_mode", "downgrade_reason"] {
                assert_eq!(row.try_get::<Option<String>>("", column).unwrap(), None);
            }
        }
        let insert = "INSERT INTO delegation_workspace_lease
            (workspace_key, holder_kind, holder_id, mode, owner_instance, heartbeat_at, created_at)
            VALUES ('/repo', 'foreground', 'turn', 'write', 'owner', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)";
        conn.execute_unprepared(insert).await.unwrap();
        assert!(conn.execute_unprepared(insert).await.is_err());
        let delegation = insert.replace("'foreground'", "'delegation'");
        conn.execute_unprepared(&delegation).await.unwrap();
        assert!(conn.execute_unprepared(&delegation).await.is_err());
        conn.execute_unprepared(
            "UPDATE delegation_workspace_lease SET released_at = CURRENT_TIMESTAMP",
        )
        .await
        .unwrap();
        assert_eq!(
            conn.execute_unprepared(insert)
                .await
                .unwrap()
                .last_insert_id(),
            3
        );
    }
}
