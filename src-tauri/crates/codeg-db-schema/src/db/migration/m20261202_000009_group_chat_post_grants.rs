use sea_orm_migration::{prelude::*, sea_orm::ConnectionTrait};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        for (column, definition) in [("turn_grant_hash", "BLOB"), ("turn_granted_at", "TEXT")] {
            if !manager.has_column("room_delivery_receipt", column).await? {
                conn.execute_unprepared(&format!(
                    "ALTER TABLE room_delivery_receipt ADD COLUMN {column} {definition} NULL"
                ))
                .await?;
            }
        }
        conn.execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_room_delivery_turn_grant
                ON room_delivery_receipt(turn_grant_hash) WHERE turn_grant_hash IS NOT NULL",
        )
        .await?;
        conn.execute_unprepared(
            "CREATE TRIGGER IF NOT EXISTS room_delivery_revoke_turn_grant
                AFTER UPDATE OF status, attempt_epoch, session_epoch, turn_key ON room_delivery_receipt
                WHEN NEW.turn_grant_hash IS NOT NULL AND (
                    NEW.attempt_epoch != OLD.attempt_epoch OR NEW.session_epoch IS NOT OLD.session_epoch
                    OR NEW.turn_key IS NOT OLD.turn_key OR NEW.status NOT IN ('reserved','sending','running')
                ) BEGIN
                    UPDATE room_delivery_receipt SET turn_grant_hash=NULL WHERE receipt_id=NEW.receipt_id;
                END",
        ).await?;
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use sea_orm_migration::sea_orm::Database;

    pub(in crate::db::migration) async fn reruns_and_revokes_old_attempts() {
        let db = Database::connect("sqlite::memory:").await.unwrap();
        let schema = SchemaManager::new(&db);
        db.execute_unprepared(
            "CREATE TABLE room_delivery_receipt (receipt_id TEXT PRIMARY KEY, status TEXT,
                attempt_epoch INTEGER, session_epoch INTEGER, turn_key TEXT, turn_grant_hash BLOB NULL);
             INSERT INTO room_delivery_receipt VALUES ('old','completed',1,1,'t1',NULL),
                ('current','running',2,1,'t2',X'01'), ('next','reserved',1,1,'t3',NULL)",
        ).await.unwrap();
        Migration.up(&schema).await.unwrap();
        Migration.up(&schema).await.unwrap();
        assert!(schema
            .has_column("room_delivery_receipt", "turn_granted_at")
            .await
            .unwrap());
        let reuse =
            "UPDATE room_delivery_receipt SET turn_grant_hash=X'01' WHERE receipt_id='next'";
        assert!(db.execute_unprepared(reuse).await.is_err());
        db.execute_unprepared(
            "UPDATE room_delivery_receipt SET status='completed' WHERE receipt_id='current'",
        )
        .await
        .unwrap();
        db.execute_unprepared(reuse).await.unwrap();
    }
}
