use sea_orm_migration::{prelude::*, sea_orm::ConnectionTrait};

const STATE_COLUMNS: &[(&str, &str)] = &[
    (
        "policy",
        "TEXT NULL CHECK(policy IN ('inherit', 'track', 'off'))",
    ),
    ("policy_origin", "TEXT NULL"),
    ("owner_folder_id", "INTEGER NULL"),
    ("owner_source", "TEXT NULL"),
];

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        for (column, definition) in STATE_COLUMNS {
            if !manager
                .has_column("todo_conversation_state", *column)
                .await?
            {
                conn.execute_unprepared(&format!(
                    "ALTER TABLE todo_conversation_state ADD COLUMN {column} {definition}"
                ))
                .await?;
            }
        }
        conn.execute_unprepared(
            "CREATE TABLE IF NOT EXISTS todo_suggestion (
                id TEXT NOT NULL PRIMARY KEY,
                conversation_id INTEGER NOT NULL,
                room_id TEXT NOT NULL,
                member_id TEXT NOT NULL,
                turn_key TEXT NOT NULL,
                goal_id TEXT NULL,
                relation TEXT NOT NULL,
                summary TEXT NOT NULL,
                ops_json TEXT NOT NULL,
                admission_json TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending'
                    CHECK(status IN ('pending', 'adopted', 'dismissed')),
                created_at TEXT NOT NULL,
                resolved_at TEXT NULL,
                UNIQUE(conversation_id, turn_key)
             );
             CREATE INDEX IF NOT EXISTS idx_todo_suggestion_room ON
                todo_suggestion(room_id, status, created_at DESC, id);
             CREATE INDEX IF NOT EXISTS idx_todo_suggestion_goal ON
                todo_suggestion(goal_id, status, created_at DESC, id);
             CREATE INDEX IF NOT EXISTS idx_todo_suggestion_pending ON
                todo_suggestion(created_at DESC, id) WHERE status = 'pending';",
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
    use sea_orm_migration::sea_orm::{Database, DbBackend, Statement};

    #[tokio::test]
    async fn todo_policy_migration_reruns_and_keeps_legacy_tracking() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        db.execute_unprepared(
            "CREATE TABLE todo_conversation_state (conversation_id INTEGER PRIMARY KEY,
                tracking_enabled BOOLEAN, policy_origin TEXT);
             INSERT INTO todo_conversation_state VALUES (1, 0, 'user');
             ALTER TABLE todo_conversation_state ADD COLUMN owner_folder_id INTEGER NULL;",
        )
        .await
        .unwrap();
        let manager = SchemaManager::new(&db);
        Migration.up(&manager).await.unwrap();
        Migration.up(&manager).await.unwrap();
        Migration.down(&manager).await.unwrap();
        let row = db.query_one_raw(Statement::from_string(DbBackend::Sqlite,
            "SELECT tracking_enabled, policy, policy_origin, owner_folder_id, owner_source FROM todo_conversation_state"))
            .await.unwrap().unwrap();
        assert!(!row.try_get::<bool>("", "tracking_enabled").unwrap());
        assert_eq!(row.try_get::<Option<String>>("", "policy").unwrap(), None);
        assert_eq!(row.try_get::<String>("", "policy_origin").unwrap(), "user");
        assert_eq!(
            row.try_get::<Option<i32>>("", "owner_folder_id").unwrap(),
            None
        );
        assert_eq!(
            row.try_get::<Option<String>>("", "owner_source").unwrap(),
            None
        );
        let values = "(id,conversation_id,room_id,member_id,turn_key,relation,summary,ops_json,admission_json,created_at)
            VALUES (?,1,'r','m','turn','continue','s','[]','{}','2026-12-10T00:00:00Z')";
        for (id, expected) in [("s1", true), ("s2", false)] {
            let result = db
                .execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    format!("INSERT INTO todo_suggestion {values}"),
                    [id.into()],
                ))
                .await;
            assert_eq!(result.is_ok(), expected);
        }
    }
}
