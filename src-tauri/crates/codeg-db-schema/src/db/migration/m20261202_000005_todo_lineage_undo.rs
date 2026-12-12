use sea_orm_migration::{prelude::*, sea_orm::ConnectionTrait};

const COLUMNS: [(&str, &str, &str); 6] = [
    (
        "todo_conversation_state",
        "lineage_epoch",
        "INTEGER NOT NULL DEFAULT 1",
    ),
    ("todo_conversation_state", "policy_origin", "TEXT NULL"),
    (
        "todo_conversation_turn_event",
        "lineage_epoch",
        "INTEGER NOT NULL DEFAULT 1",
    ),
    (
        "todo_conversation_turn_event",
        "undo_after_versions_json",
        "TEXT NULL",
    ),
    (
        "todo_conversation_turn_event",
        "undo_result_json",
        "TEXT NULL",
    ),
    (
        "todo_conversation_turn_receipt",
        "lineage_epoch",
        "INTEGER NOT NULL DEFAULT 1",
    ),
];

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for (table, column, definition) in COLUMNS {
            if !manager.has_column(table, column).await? {
                manager
                    .get_connection()
                    .execute_unprepared(&format!(
                        "ALTER TABLE {table} ADD COLUMN {column} {definition}"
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
    async fn todo_lineage_migration_resumes_partial_ddl_and_preserves_defaults() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        db.execute_unprepared(
            "CREATE TABLE todo_conversation_state (conversation_id INTEGER PRIMARY KEY, tracking_enabled BOOLEAN);
             CREATE TABLE todo_conversation_turn_event (id TEXT PRIMARY KEY);
             CREATE TABLE todo_conversation_turn_receipt (conversation_id INTEGER, turn_key TEXT,
                 PRIMARY KEY (conversation_id, turn_key)) WITHOUT ROWID;
             INSERT INTO todo_conversation_state VALUES (1, 0);
             INSERT INTO todo_conversation_turn_event VALUES ('event');
             INSERT INTO todo_conversation_turn_receipt VALUES (1, 'turn');
             ALTER TABLE todo_conversation_state ADD COLUMN lineage_epoch INTEGER NOT NULL DEFAULT 1;",
        ).await.unwrap();
        let schema = SchemaManager::new(&db);
        Migration.up(&schema).await.unwrap();
        db.execute_unprepared("UPDATE todo_conversation_state SET lineage_epoch = 2")
            .await
            .unwrap();
        Migration.up(&schema).await.unwrap();
        Migration.down(&schema).await.unwrap();
        for (table, column, _) in COLUMNS {
            assert!(schema.has_column(table, column).await.unwrap());
        }
        let row = db.query_one_raw(Statement::from_string(DbBackend::Sqlite,
            "SELECT s.tracking_enabled, s.lineage_epoch, s.policy_origin, e.undo_after_versions_json,
                    e.undo_result_json, e.lineage_epoch AS event_epoch, r.lineage_epoch AS receipt_epoch
             FROM todo_conversation_state s, todo_conversation_turn_event e, todo_conversation_turn_receipt r",
        )).await.unwrap().unwrap();
        assert!(!row.try_get::<bool>("", "tracking_enabled").unwrap());
        assert_eq!(row.try_get::<i64>("", "lineage_epoch").unwrap(), 2);
        assert_eq!(row.try_get::<i64>("", "event_epoch").unwrap(), 1);
        assert_eq!(row.try_get::<i64>("", "receipt_epoch").unwrap(), 1);
        for column in [
            "policy_origin",
            "undo_after_versions_json",
            "undo_result_json",
        ] {
            assert_eq!(row.try_get::<Option<String>>("", column).unwrap(), None);
        }
    }
}
