use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::ConnectionTrait;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // SQLite can commit ALTER TABLE before SeaORM records the migration.
        if !manager.has_column("todo_goal", "write_version").await? {
            manager
                .get_connection()
                .execute_unprepared(
                    "ALTER TABLE todo_goal ADD COLUMN write_version INTEGER NOT NULL DEFAULT 0",
                )
                .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        if manager.has_column("todo_goal", "write_version").await? {
            manager
                .get_connection()
                .execute_unprepared("ALTER TABLE todo_goal DROP COLUMN write_version")
                .await?;
        }
        Ok(())
    }
}
