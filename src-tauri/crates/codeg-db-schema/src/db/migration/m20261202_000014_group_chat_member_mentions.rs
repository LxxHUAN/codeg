use sea_orm_migration::{prelude::*, sea_orm::ConnectionTrait};

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        for (table, columns) in [
            ("group_chat_room_state", &[
                ("allow_member_mentions", "INTEGER NOT NULL DEFAULT 0 CHECK(allow_member_mentions IN (0, 1))"),
                ("mention_policy_rev", "INTEGER NOT NULL DEFAULT 0"),
                ("mention_enable_after_seq", "INTEGER NOT NULL DEFAULT 0"),
                ("max_mentions_per_post", "INTEGER NOT NULL DEFAULT 2 CHECK(max_mentions_per_post BETWEEN 1 AND 5)"),
                ("max_mention_hops", "INTEGER NOT NULL DEFAULT 2 CHECK(max_mention_hops BETWEEN 1 AND 5)"),
                ("max_member_triggers_per_round", "INTEGER NOT NULL DEFAULT 4 CHECK(max_member_triggers_per_round BETWEEN 1 AND 12)"),
                ("max_member_triggers_per_run", "INTEGER NOT NULL DEFAULT 8 CHECK(max_member_triggers_per_run BETWEEN 1 AND 24)"),
            ][..]),
            ("room_delivery_receipt", &[
                ("source_member_id", "TEXT NULL"),
                ("parent_trigger_id", "TEXT NULL"),
                ("hop_depth", "INTEGER NOT NULL DEFAULT 0"),
                ("policy_rev", "INTEGER NULL"),
                ("turn_granted_policy_rev", "INTEGER NULL"),
                ("pair_low", "TEXT NULL"),
                ("pair_high", "TEXT NULL CHECK(
                    (pair_low IS NULL AND pair_high IS NULL) OR
                    (pair_low IS NOT NULL AND pair_high IS NOT NULL AND pair_low < pair_high)
                )"),
            ][..]),
        ] {
            for (column, definition) in columns {
                if !manager.has_column(table, column).await? {
                    conn.execute_unprepared(&format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"))
                        .await?;
                }
            }
        }
        conn.execute_unprepared(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_room_delivery_accepted_pair
             ON room_delivery_receipt(room_id, run_id, pair_low, pair_high) WHERE pair_low IS NOT NULL",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, _manager: &SchemaManager) -> Result<(), DbErr> {
        Ok(())
    }
}
