use sea_orm_migration::{prelude::*, sea_orm::ConnectionTrait};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        for (column, alter) in [
            ("confirmed_at", "ALTER TABLE room_delivery_receipt ADD COLUMN confirmed_at TEXT"),
            ("collect_steering_at", "ALTER TABLE room_delivery_receipt ADD COLUMN collect_steering_at TEXT"),
        ] {
            if !manager.has_column("room_delivery_receipt", column).await? {
                conn.execute_unprepared(alter).await?;
            }
        }
        conn.execute_unprepared(
            "UPDATE room_delivery_receipt SET confirmed_at=updated_at
             WHERE confirmed_at IS NULL AND status IN ('running','completed');
             CREATE INDEX IF NOT EXISTS idx_room_delivery_confirmed_trigger
             ON room_delivery_receipt(room_id, target_member_id, session_epoch, trigger_seq)
             WHERE confirmed_at IS NOT NULL;",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
