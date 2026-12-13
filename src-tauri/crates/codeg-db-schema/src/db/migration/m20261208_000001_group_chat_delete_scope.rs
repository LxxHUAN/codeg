use sea_orm_migration::{prelude::*, sea_orm::ConnectionTrait};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if !manager
            .has_column("group_chat_room_state", "delete_projects_json")
            .await?
        {
            manager
                .get_connection()
                .execute_unprepared(
                    "ALTER TABLE group_chat_room_state ADD COLUMN delete_projects_json TEXT",
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
