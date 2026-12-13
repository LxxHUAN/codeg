use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::ConnectionTrait;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE TABLE IF NOT EXISTS todo_conversation_turn_receipt (
                conversation_id INTEGER NOT NULL REFERENCES conversation(id) ON DELETE CASCADE,
                turn_key TEXT NOT NULL,
                PRIMARY KEY (conversation_id, turn_key)
            ) WITHOUT ROWID",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE IF EXISTS todo_conversation_turn_receipt")
            .await?;
        Ok(())
    }
}
