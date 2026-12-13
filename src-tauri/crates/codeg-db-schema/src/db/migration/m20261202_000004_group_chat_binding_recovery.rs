use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::ConnectionTrait;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let conn = manager.get_connection();
        // The room-run migration can create the same anchor before or after us.
        conn.execute_unprepared(
            "CREATE TABLE IF NOT EXISTS group_chat_room_state (
                room_id TEXT PRIMARY KEY NOT NULL,
                state_rev INTEGER NOT NULL DEFAULT 0,
                updated_at TEXT NOT NULL
            )",
        )
        .await?;
        conn.execute_unprepared(
            "CREATE TABLE IF NOT EXISTS group_chat_binding_recovery (
                operation_id TEXT PRIMARY KEY NOT NULL,
                room_id TEXT NOT NULL REFERENCES group_chat_room_state(room_id) ON DELETE RESTRICT,
                request_id TEXT NOT NULL,
                request_hash TEXT NOT NULL,
                from_rev INTEGER NOT NULL,
                to_rev INTEGER NOT NULL CHECK(to_rev = from_rev + 1),
                from_folder_id INTEGER NULL,
                from_workspace_path TEXT NULL,
                target_folder_id INTEGER NOT NULL,
                target_workspace_path TEXT NOT NULL,
                wiki_workspace_path TEXT NULL,
                moved_json TEXT NOT NULL DEFAULT '[]',
                state TEXT NOT NULL DEFAULT 'committed'
                    CHECK(state IN ('committed','projected','superseded')),
                created_at TEXT NOT NULL,
                projected_at TEXT NULL
            )",
        )
        .await?;
        for sql in [
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_group_chat_recovery_request
                ON group_chat_binding_recovery(room_id, request_id)",
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_group_chat_recovery_rev
                ON group_chat_binding_recovery(room_id, to_rev)",
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_group_chat_recovery_pending
                ON group_chat_binding_recovery(room_id) WHERE state = 'committed'",
        ] {
            conn.execute_unprepared(sql).await?;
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
    use sea_orm_migration::sea_orm::Database;

    #[tokio::test]
    async fn group_chat_binding_recovery_migration_is_expand_only_and_enforces_constraints() {
        const ANCHOR: &str = "CREATE TABLE IF NOT EXISTS group_chat_room_state (
            room_id TEXT PRIMARY KEY NOT NULL, state_rev INTEGER NOT NULL DEFAULT 0, updated_at TEXT NOT NULL
        )";
        for anchor_first in [false, true] {
            let db = Database::connect("sqlite::memory:").await.unwrap();
            db.execute_unprepared("PRAGMA foreign_keys = ON")
                .await
                .unwrap();
            if anchor_first {
                db.execute_unprepared(ANCHOR).await.unwrap();
            }
            let schema = SchemaManager::new(&db);
            Migration.up(&schema).await.unwrap();
            db.execute_unprepared(ANCHOR).await.unwrap();
            Migration.up(&schema).await.unwrap();
            Migration.down(&schema).await.unwrap();
            let insert = |op, room, req, from, to, state| {
                format!(
                    "INSERT INTO group_chat_binding_recovery
                  (operation_id, room_id, request_id, request_hash, from_rev, to_rev,
                   target_folder_id, target_workspace_path, state, created_at)
                  VALUES ('{op}', '{room}', '{req}', 'hash', {from}, {to}, 1, '/project',
                          '{state}', '2026-12-02T00:00:00Z')"
                )
            };
            db.execute_unprepared(
                "INSERT INTO group_chat_room_state (room_id, updated_at)
                VALUES ('room', '2026-12-02T00:00:00Z')",
            )
            .await
            .unwrap();
            db.execute_unprepared(&insert("first", "room", "request-1", 0, 1, "committed"))
                .await
                .unwrap();
            for invalid in [
                "INSERT INTO group_chat_room_state (room_id, updated_at)
                 VALUES (NULL, '2026-12-02T00:00:00Z')".into(),
                "INSERT INTO group_chat_binding_recovery
                 (operation_id, room_id, request_id, request_hash, from_rev, to_rev,
                  target_folder_id, target_workspace_path, state, created_at)
                 VALUES (NULL, 'room', 'null-op', 'hash', 1, 2, 1, '/project',
                         'projected', '2026-12-02T00:00:00Z')".into(),
                insert("unknown-room", "stranger", "req", 0, 1, "projected"),
                insert("duplicate-request", "room", "request-1", 1, 2, "projected"),
                insert("duplicate-rev", "room", "request-2", 0, 1, "projected"),
                insert("invalid-step", "room", "request-2", 1, 3, "projected"),
                insert("invalid-state", "room", "request-2", 1, 2, "pending"),
                insert("another-pending", "room", "request-2", 1, 2, "committed"),
                "DELETE FROM group_chat_room_state WHERE room_id = 'room'".into(),
            ] {
                assert!(db.execute_unprepared(&invalid).await.is_err(), "{invalid}");
            }
            db.execute_unprepared("UPDATE group_chat_binding_recovery SET state='projected'")
                .await
                .unwrap();
            db.execute_unprepared(&insert("second", "room", "request-2", 1, 2, "committed"))
                .await
                .unwrap();
        }
    }
}
