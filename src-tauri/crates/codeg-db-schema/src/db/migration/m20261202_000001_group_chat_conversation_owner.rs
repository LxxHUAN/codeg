use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::ConnectionTrait;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        if !manager.has_column("conversation", "group_room_id").await? {
            conn.execute_unprepared("ALTER TABLE conversation ADD COLUMN group_room_id TEXT NULL")
                .await?;
        }
        conn.execute_unprepared(
            "CREATE INDEX IF NOT EXISTS idx_conversation_group_room
             ON conversation(group_room_id) WHERE group_room_id IS NOT NULL",
        )
        .await?;
        Ok(())
    }

    // Keep the column and ownership evidence across a rollback.
    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm_migration::sea_orm::{Database, DbBackend, Statement};

    #[tokio::test]
    async fn group_chat_owner_migration_is_expand_only_and_resumes_after_partial_ddl() {
        for interrupted in [false, true] {
            let db = Database::connect("sqlite::memory:").await.unwrap();
            db.execute_unprepared("CREATE TABLE conversation (id INTEGER PRIMARY KEY); INSERT INTO conversation VALUES (1)")
                .await.unwrap();
            if interrupted {
                db.execute_unprepared(
                    "ALTER TABLE conversation ADD COLUMN group_room_id TEXT NULL",
                )
                .await
                .unwrap();
            }
            let schema = SchemaManager::new(&db);
            Migration.up(&schema).await.unwrap();
            Migration.up(&schema).await.unwrap();
            assert!(schema
                .has_column("conversation", "group_room_id")
                .await
                .unwrap());
            let old = db
                .query_one_raw(Statement::from_string(
                    DbBackend::Sqlite,
                    "SELECT group_room_id FROM conversation WHERE id = 1",
                ))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                old.try_get::<Option<String>>("", "group_room_id").unwrap(),
                None
            );
            let index = db.query_one_raw(Statement::from_string(
                DbBackend::Sqlite,
                "SELECT partial FROM pragma_index_list('conversation') WHERE name = 'idx_conversation_group_room'",
            )).await.unwrap().unwrap();
            assert_eq!(index.try_get::<i32>("", "partial").unwrap(), 1);
        }
    }
}
