use sea_orm_migration::{prelude::*, sea_orm::ConnectionTrait};

const EVENT_TABLE: &str = "todo_conversation_turn_event";
const EVENT_COLUMNS: &[(&str, &str)] = &[
    ("schema_version", "INTEGER NOT NULL DEFAULT 1"),
    ("after_snapshot_json", "TEXT"),
    ("context_omitted_json", "TEXT"),
    ("skipped_locked_preview_json", "TEXT"),
    ("source_turn_key", "TEXT"),
    (
        "review_state",
        "TEXT NOT NULL DEFAULT 'pending' CHECK (review_state IN ('pending', 'reviewed', 'dismissed'))",
    ),
    ("reviewed_at", "TEXT"),
    ("reviewed_by", "TEXT"),
    ("review_signature", "TEXT"),
    ("goal_id_snapshot", "TEXT"),
];

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        for &(column, definition) in EVENT_COLUMNS {
            if !manager.has_column(EVENT_TABLE, column).await? {
                db.execute_unprepared(&format!(
                    "ALTER TABLE {EVENT_TABLE} ADD COLUMN {column} {definition}"
                ))
                .await?;
            }
        }
        db.execute_unprepared(
            "UPDATE todo_conversation_turn_event SET goal_id_snapshot = goal_id
                 WHERE goal_id_snapshot IS NULL AND goal_id IS NOT NULL;
             CREATE INDEX IF NOT EXISTS idx_todo_conv_turn_event_review_created
                 ON todo_conversation_turn_event (review_state, created_at);
             CREATE INDEX IF NOT EXISTS idx_todo_conv_turn_event_goal_snapshot
                 ON todo_conversation_turn_event (goal_id_snapshot);
             CREATE TABLE IF NOT EXISTS todo_goal_tombstone (
                 goal_id TEXT PRIMARY KEY NOT NULL,
                 folder_id INTEGER,
                 title TEXT NOT NULL,
                 status TEXT NOT NULL,
                 snapshot_json TEXT NOT NULL,
                 deleted_at TEXT NOT NULL,
                 deleted_by TEXT,
                 expires_at TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS idx_todo_goal_tombstone_expires
                 ON todo_goal_tombstone (expires_at);
             CREATE INDEX IF NOT EXISTS idx_todo_goal_tombstone_folder
                 ON todo_goal_tombstone (folder_id);",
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
    use crate::db::migration::Migrator;
    use crate::db::test_helpers::{seed_conversation, seed_folder};
    use crate::db::AppDatabase;
    use crate::models::AgentType;
    use sea_orm_migration::sea_orm::{Database, DbBackend, Statement};

    struct MigratorWithoutTodoAuditV2;

    #[async_trait::async_trait]
    impl MigratorTrait for MigratorWithoutTodoAuditV2 {
        fn migrations() -> Vec<Box<dyn MigrationTrait>> {
            Migrator::migrations()
                .into_iter()
                .filter(|migration| migration.name() != "m20261202_000013_todo_audit_v2_tombstone")
                .collect()
        }
    }

    #[tokio::test]
    async fn todo_audit_v2_upgrades_v1_events_after_later_migrations_are_applied() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        MigratorWithoutTodoAuditV2::up(&db, None).await.unwrap();
        let pending = Migrator::get_pending_migrations(&db).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].name(),
            "m20261202_000013_todo_audit_v2_tombstone"
        );

        let app = AppDatabase { conn: db.clone() };
        let folder = seed_folder(&app, "/tmp/todo-audit-migration").await;
        let conversation = seed_conversation(&app, folder, AgentType::Codex).await;
        let before = r#"{"created_links":[["old",1]],"touched_goals":[],"created_goals":[]}"#;
        db.execute_unprepared(&format!(
            "INSERT INTO todo_goal (id, title, created_at, updated_at)
                 VALUES ('old', 'Historical goal', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP);
             INSERT INTO todo_conversation_turn_event
                 (id, conversation_id, turn_key, goal_id, relation, source, before_snapshot_json, created_at)
                 VALUES ('old-event', {conversation}, 'old-turn', 'old', 'continue', 'agent', '{before}', CURRENT_TIMESTAMP),
                        ('detached', {conversation}, 'detached-turn', NULL, 'continue', 'agent', '{{}}', CURRENT_TIMESTAMP);"
        ))
        .await
        .unwrap();

        Migrator::up(&db, None).await.unwrap();
        assert!(Migrator::get_pending_migrations(&db)
            .await
            .unwrap()
            .is_empty());
        let event = db
            .query_one(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT * FROM todo_conversation_turn_event WHERE id = 'old-event'",
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.try_get::<i64>("", "schema_version").unwrap(), 1);
        assert_eq!(
            event.try_get::<String>("", "review_state").unwrap(),
            "pending"
        );
        assert_eq!(
            event.try_get::<String>("", "before_snapshot_json").unwrap(),
            before
        );
        assert_eq!(
            event.try_get::<String>("", "goal_id_snapshot").unwrap(),
            "old"
        );
        for column in [
            "after_snapshot_json",
            "context_omitted_json",
            "skipped_locked_preview_json",
            "source_turn_key",
            "reviewed_at",
            "reviewed_by",
            "review_signature",
        ] {
            assert_eq!(event.try_get::<Option<String>>("", column).unwrap(), None);
        }

        let detached = db
            .query_one(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT goal_id_snapshot FROM todo_conversation_turn_event WHERE id = 'detached'",
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            detached
                .try_get::<Option<String>>("", "goal_id_snapshot")
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn todo_audit_v2_ddl_resumes_after_partial_application_and_preserves_review_data() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        db.execute_unprepared(
            "CREATE TABLE todo_conversation_turn_event (id TEXT PRIMARY KEY, goal_id TEXT, created_at TEXT NOT NULL);
             ALTER TABLE todo_conversation_turn_event ADD COLUMN goal_id_snapshot TEXT;
             INSERT INTO todo_conversation_turn_event VALUES ('event', 'current', CURRENT_TIMESTAMP, 'original');",
        )
        .await
        .unwrap();
        let schema = SchemaManager::new(&db);
        Migration.up(&schema).await.unwrap();
        db.execute_unprepared(
            "UPDATE todo_conversation_turn_event
                 SET schema_version = 2, review_state = 'reviewed', review_signature = 'sig';
             INSERT INTO todo_goal_tombstone (goal_id, title, status, snapshot_json, deleted_at, expires_at)
                 VALUES ('original', 'Historical goal', 'active', '{}', '2026-12-02T00:00:00Z', '2027-05-31T00:00:00Z');",
        )
        .await
        .unwrap();
        Migration.up(&schema).await.unwrap();
        Migration.down(&schema).await.unwrap();

        let row = db
            .query_one(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT e.schema_version, e.review_state, e.review_signature, t.title, t.expires_at
                 FROM todo_conversation_turn_event e JOIN todo_goal_tombstone t ON t.goal_id = e.goal_id_snapshot",
            ))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.try_get::<i64>("", "schema_version").unwrap(), 2);
        assert_eq!(
            row.try_get::<String>("", "review_state").unwrap(),
            "reviewed"
        );
        assert_eq!(
            row.try_get::<String>("", "review_signature").unwrap(),
            "sig"
        );
        assert_eq!(
            row.try_get::<String>("", "title").unwrap(),
            "Historical goal"
        );
        assert_eq!(
            row.try_get::<String>("", "expires_at").unwrap(),
            "2027-05-31T00:00:00Z"
        );
        assert!(db
            .execute_unprepared("UPDATE todo_conversation_turn_event SET review_state = 'unknown'")
            .await
            .is_err());
    }
}
