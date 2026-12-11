use sea_orm_migration::prelude::*;

mod m20260211_000001_init;
mod m20260219_000001_folder_command;
mod m20260221_000001_folder_is_open;
mod m20260226_000001_agent_setting;
mod m20260227_000001_folder_parent_branch;
mod m20260330_000001_chat_channel;
mod m20260401_000001_chat_channel_sender_context;
mod m20260404_000001_model_provider;
mod m20260406_000001_agent_setting_model_provider;
mod m20260420_000001_opened_tabs;
mod m20260422_000001_folder_sort_order;
mod m20260423_000001_drop_folder_parent_branch;
mod m20260424_000001_folder_color;
mod m20260424_000002_quick_message;
mod m20260513_000001_remote_workspace_connection;
mod m20260518_000001_model_provider_single_type_and_model;
mod m20260522_000001_delegation_columns;
mod m20260607_000001_folder_parent_id;
mod m20260608_000001_conversation_title_locked;
mod m20260610_000001_conversation_pinned_at;
mod m20260611_000001_folder_is_chat;
mod m20260612_000001_conversation_folder_kind;
mod m20260621_000001_automation;
mod m20260630_000001_conversation_parent_id_index;
mod m20260703_000001_chat_channel_thread_binding;
mod m20260717_000001_folder_alias;
mod m20260726_000001_custom_agent;
mod m20260727_000001_custom_agent_skills;
mod m20260728_000001_custom_agent_skills_dir;
mod m20260728_000002_custom_agent_source;
mod m20260801_000001_work_task;
mod m20260801_000002_work_task_p2;
mod m20260801_000003_work_task_template;
mod m20260803_000001_folder_link;
mod m20260803_000001_token_usage;
mod m20260807_000001_work_task_scheduled_at;
mod m20260808_000001_custom_agent_supports_mcp;
mod m20260817_000001_work_task_conversation_title;
mod m20260818_000001_work_task_source;
mod m20260819_000001_work_task_completion_kind;
mod m20260825_000001_remote_workspace_connection_headers;
mod m20260829_000001_folder_group;
mod m20260830_000001_canvas_node;
mod m20260831_000001_canvas_node_group_grid;
mod m20260907_000001_canvas_node_path;
mod m20260929_000001_canvas_board;
mod m20260930_000001_agent_setting_drop_adapter_channel;
mod m20261006_000001_conversation_tag;
mod m20261015_000001_kiro_builtin_agent;
mod m20261015_000001_work_task_deferred_at;
mod m20261016_000001_assistant;
mod m20261016_000002_conversation_assistant;
mod m20261017_000002_conversation_source;
mod m20261020_000001_folder_command_run_local;
mod m20261022_000001_tool_approval;
mod m20261022_000001_work_task_delivery;
mod m20261106_000001_work_task_source_key;
mod m20261112_000001_work_task_writeback_drafts;
mod m20261116_000001_srn_web;
mod m20261123_000001_conversation_selector_state;
mod m20261125_000001_personal_agent;
mod m20261125_000002_personal_agent_item_closure;
mod m20261125_000003_personal_agent_indexes;
mod m20261128_000001_personal_agent_watch_error_kind;
mod m20261128_000001_todo_panel;
mod m20261128_000002_todo_conversation_sync;
mod m20261128_000003_todo_last_synced_turn;
mod m20261130_000001_model_provider_protocols;
mod m20261130_000001_todo_write_version;
mod m20261130_000002_todo_turn_receipts;
mod m20261202_000001_group_chat_conversation_owner;
mod m20261202_000002_delegation_task;
mod m20261202_000003_group_chat_room_run;
mod m20261202_000004_group_chat_binding_recovery;
mod m20261202_000005_todo_lineage_undo;
mod m20261202_000006_delegation_workspace_lease;
mod m20261202_000007_delegation_followup;
mod m20261202_000008_group_chat_sqlite_authority;
mod m20261202_000009_group_chat_post_grants;
mod m20261202_000010_todo_policy_suggestion;
mod m20261202_000011_todo_subgoal_receipt;
mod m20261202_000012_todo_dispatch_work_task_link;
mod m20261202_000013_todo_audit_v2_tombstone;
mod m20261202_000014_group_chat_member_mentions;
mod m20261208_000001_group_chat_delete_scope;
mod m20261209_000001_group_chat_delivery_confirmation;
pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20260211_000001_init::Migration),
            Box::new(m20260219_000001_folder_command::Migration),
            Box::new(m20260221_000001_folder_is_open::Migration),
            Box::new(m20260226_000001_agent_setting::Migration),
            Box::new(m20260227_000001_folder_parent_branch::Migration),
            Box::new(m20260330_000001_chat_channel::Migration),
            Box::new(m20260401_000001_chat_channel_sender_context::Migration),
            Box::new(m20260404_000001_model_provider::Migration),
            Box::new(m20260406_000001_agent_setting_model_provider::Migration),
            Box::new(m20260420_000001_opened_tabs::Migration),
            Box::new(m20260422_000001_folder_sort_order::Migration),
            Box::new(m20260423_000001_drop_folder_parent_branch::Migration),
            Box::new(m20260424_000001_folder_color::Migration),
            Box::new(m20260424_000002_quick_message::Migration),
            Box::new(m20260513_000001_remote_workspace_connection::Migration),
            Box::new(m20260518_000001_model_provider_single_type_and_model::Migration),
            Box::new(m20260522_000001_delegation_columns::Migration),
            Box::new(m20260607_000001_folder_parent_id::Migration),
            Box::new(m20260608_000001_conversation_title_locked::Migration),
            Box::new(m20260610_000001_conversation_pinned_at::Migration),
            Box::new(m20260611_000001_folder_is_chat::Migration),
            Box::new(m20260612_000001_conversation_folder_kind::Migration),
            Box::new(m20260621_000001_automation::Migration),
            Box::new(m20260630_000001_conversation_parent_id_index::Migration),
            Box::new(m20260703_000001_chat_channel_thread_binding::Migration),
            Box::new(m20260717_000001_folder_alias::Migration),
            Box::new(m20260726_000001_custom_agent::Migration),
            Box::new(m20260727_000001_custom_agent_skills::Migration),
            Box::new(m20260728_000001_custom_agent_skills_dir::Migration),
            Box::new(m20260728_000002_custom_agent_source::Migration),
            Box::new(m20260801_000001_work_task::Migration),
            Box::new(m20260801_000002_work_task_p2::Migration),
            Box::new(m20260801_000003_work_task_template::Migration),
            Box::new(m20260803_000001_folder_link::Migration),
            Box::new(m20260803_000001_token_usage::Migration),
            Box::new(m20260807_000001_work_task_scheduled_at::Migration),
            Box::new(m20260808_000001_custom_agent_supports_mcp::Migration),
            Box::new(m20260817_000001_work_task_conversation_title::Migration),
            Box::new(m20260818_000001_work_task_source::Migration),
            Box::new(m20260819_000001_work_task_completion_kind::Migration),
            Box::new(m20260825_000001_remote_workspace_connection_headers::Migration),
            Box::new(m20260829_000001_folder_group::Migration),
            Box::new(m20260830_000001_canvas_node::Migration),
            Box::new(m20260831_000001_canvas_node_group_grid::Migration),
            Box::new(m20260907_000001_canvas_node_path::Migration),
            Box::new(m20260929_000001_canvas_board::Migration),
            Box::new(m20260930_000001_agent_setting_drop_adapter_channel::Migration),
            Box::new(m20261006_000001_conversation_tag::Migration),
            Box::new(m20261015_000001_kiro_builtin_agent::Migration),
            Box::new(m20261015_000001_work_task_deferred_at::Migration),
            Box::new(m20261016_000001_assistant::Migration),
            Box::new(m20261016_000002_conversation_assistant::Migration),
            Box::new(m20261017_000002_conversation_source::Migration),
            Box::new(m20261020_000001_folder_command_run_local::Migration),
            Box::new(m20261022_000001_tool_approval::Migration),
            Box::new(m20261022_000001_work_task_delivery::Migration),
            Box::new(m20261106_000001_work_task_source_key::Migration),
            Box::new(m20261112_000001_work_task_writeback_drafts::Migration),
            Box::new(m20261116_000001_srn_web::Migration),
            Box::new(m20261123_000001_conversation_selector_state::Migration),
            Box::new(m20261125_000001_personal_agent::Migration),
            Box::new(m20261125_000002_personal_agent_item_closure::Migration),
            Box::new(m20261125_000003_personal_agent_indexes::Migration),
            Box::new(m20261128_000001_personal_agent_watch_error_kind::Migration),
            Box::new(m20261128_000001_todo_panel::Migration),
            Box::new(m20261128_000002_todo_conversation_sync::Migration),
            Box::new(m20261128_000003_todo_last_synced_turn::Migration),
            Box::new(m20261130_000001_model_provider_protocols::Migration),
            Box::new(m20261130_000001_todo_write_version::Migration),
            Box::new(m20261130_000002_todo_turn_receipts::Migration),
            Box::new(m20261202_000001_group_chat_conversation_owner::Migration),
            Box::new(m20261202_000002_delegation_task::Migration),
            Box::new(m20261202_000003_group_chat_room_run::Migration),
            Box::new(m20261202_000004_group_chat_binding_recovery::Migration),
            Box::new(m20261202_000005_todo_lineage_undo::Migration),
            Box::new(m20261202_000006_delegation_workspace_lease::Migration),
            Box::new(m20261202_000007_delegation_followup::Migration),
            Box::new(m20261202_000008_group_chat_sqlite_authority::Migration),
            Box::new(m20261202_000009_group_chat_post_grants::Migration),
            Box::new(m20261202_000010_todo_policy_suggestion::Migration),
            Box::new(m20261202_000011_todo_subgoal_receipt::Migration),
            Box::new(m20261202_000012_todo_dispatch_work_task_link::Migration),
            Box::new(m20261202_000013_todo_audit_v2_tombstone::Migration),
            Box::new(m20261202_000014_group_chat_member_mentions::Migration),
            Box::new(m20261208_000001_group_chat_delete_scope::Migration),
            Box::new(m20261209_000001_group_chat_delivery_confirmation::Migration),
        ]
    }
}

#[cfg(test)]
mod tests {
    use sea_orm::{ConnectOptions, ConnectionTrait, Database};
    use sea_orm_migration::MigratorTrait;

    use crate::db::migration::Migrator;

    /// A backup records the last migration here as its schema version, and a
    /// build refuses a backup naming a migration it does not know. A new
    /// migration listed ahead of a released one (an easy slip when a rebase
    /// conflicts on this list) leaves the released name last, so that release
    /// accepts the newer backup and then cannot start on the migration the
    /// restore brought in. Names are dated when written, so name order keeps
    /// the newest migration last. Filling a reserved slot before an already
    /// released migration requires a backup-format bump as well.
    #[test]
    fn migrations_are_listed_in_name_order() {
        let names: Vec<String> = Migrator::migrations()
            .iter()
            .map(|m| m.name().to_string())
            .collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
    }

    #[test]
    fn todo_audit_v2_occupies_the_reserved_migration_slot() {
        let migrations = Migrator::migrations();
        let names: Vec<&str> = migrations.iter().map(|m| m.name()).collect();
        let slot = [
            "m20261202_000012_todo_dispatch_work_task_link",
            "m20261202_000013_todo_audit_v2_tombstone",
            "m20261202_000014_group_chat_member_mentions",
        ];
        assert!(names.windows(slot.len()).any(|window| window == slot));
    }

    #[tokio::test]
    async fn delegation_followup_migration_reruns_and_preserves_attempts() {
        super::m20261202_000007_delegation_followup::tests::reruns_and_preserves_attempts().await;
    }

    #[tokio::test]
    async fn group_chat_post_grants_migration_reruns_and_revokes_old_attempts() {
        super::m20261202_000009_group_chat_post_grants::tests::reruns_and_revokes_old_attempts().await;
    }

    #[tokio::test]
    async fn todo_write_version_upgrades_000003_data_and_recovers_after_interrupted_ddl() {
        use crate::db::entities::{
            todo_attachment, todo_conversation_state, todo_conversation_turn_event, todo_goal,
        };
        use crate::db::test_helpers::seed_folder;
        use sea_orm::EntityTrait;
        use sea_orm::{DbBackend, Statement};

        for interrupted in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let url = format!("sqlite:{}?mode=rwc", dir.path().join("upgrade.db").display());
            let mut options = ConnectOptions::new(url.clone());
            options.max_connections(1);
            let db = Database::connect(options).await.unwrap();
            let before = Migrator::migrations().iter().position(|m| {
                m.name() == "m20261128_000003_todo_last_synced_turn"
            }).unwrap() + 1;
            Migrator::up(&db, Some(before as u32)).await.unwrap();
            db.execute_unprepared(
                "INSERT INTO todo_goal (id, title, rev, subgoals_md, created_at, updated_at)
                 VALUES ('old', 'Existing', 7, '- [x] keep', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            ).await.unwrap();
            let app = crate::db::AppDatabase { conn: db.clone() };
            let folder = seed_folder(&app, "/tmp/todo-migration").await;
            // Seed using the historical schema, before group_room_id exists.
            let inserted = db.execute(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "INSERT INTO conversation (folder_id, agent_type, status, kind, message_count, created_at, updated_at)
                 VALUES (?, 'codex', 'in_progress', 'regular', 0, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
                [folder.into()],
            )).await.unwrap();
            let cid = i32::try_from(inserted.last_insert_id()).unwrap();
            let legacy_snapshot =
                r#"{"created_links":[["old",1]],"touched_goals":[],"created_goals":[]}"#;
            db.execute_unprepared(&format!(
                "INSERT INTO todo_conversation_state (conversation_id, active_goal_id, last_synced_turn_key, updated_at)
                    VALUES ({cid}, 'old', 'legacy-turn', CURRENT_TIMESTAMP);
                 INSERT INTO todo_conversation_turn_event (id, conversation_id, turn_key, goal_id, relation, source, before_snapshot_json, created_at)
                    VALUES ('event', {cid}, 'legacy-turn', 'old', 'continue', 'agent', '{legacy_snapshot}', CURRENT_TIMESTAMP);
                 INSERT INTO todo_attachment (id, goal_id, kind, storage_mode, display_name, original_path, created_at, updated_at)
                    VALUES ('attachment', 'old', 'file', 'ref', 'Reference', 'ref.txt', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP);",
            )).await.unwrap();
            if interrupted {
                // Reproduce a process exit after DDL commit, before the migration ledger write.
                db.execute_unprepared(
                    "ALTER TABLE todo_goal ADD COLUMN write_version INTEGER NOT NULL DEFAULT 0",
                ).await.unwrap();
                db.execute_unprepared("UPDATE todo_goal SET write_version=3 WHERE id='old'")
                    .await.unwrap();
            }
            db.close().await.unwrap();
            let db = Database::connect(url).await.unwrap();
            Migrator::up(&db, None).await.unwrap();
            Migrator::up(&db, None).await.unwrap();
            assert!(Migrator::get_pending_migrations(&db).await.unwrap().is_empty());
            let row = todo_goal::Entity::find_by_id("old").one(&db).await.unwrap().unwrap();
            assert_eq!(row.title, "Existing");
            assert_eq!(row.subgoals_md, "- [x] keep");
            assert_eq!(row.rev, 7);
            assert_eq!(row.write_version, if interrupted { 3 } else { 0 });
            let state = todo_conversation_state::Entity::find_by_id(cid).one(&db).await.unwrap().unwrap();
            assert_eq!(state.last_synced_turn_key.as_deref(), Some("legacy-turn"));
            let event = todo_conversation_turn_event::Entity::find_by_id("event").one(&db).await.unwrap().unwrap();
            assert_eq!(event.before_snapshot_json, legacy_snapshot);
            let attachment = todo_attachment::Entity::find_by_id("attachment").one(&db).await.unwrap().unwrap();
            assert_eq!(attachment.original_path, "ref.txt");
        }
    }

    #[tokio::test]
    async fn member_mention_ddl_is_repeatable_and_fences_accepted_pairs() {
        use sea_orm_migration::sea_orm::{ConnectionTrait, Database};
        use sea_orm_migration::{MigrationTrait, SchemaManager};
        let conn = Database::connect("sqlite::memory:").await.unwrap();
        conn.execute_unprepared(
            "CREATE TABLE group_chat_room_state (room_id TEXT);
             CREATE TABLE room_delivery_receipt (room_id TEXT, run_id TEXT);
             INSERT INTO group_chat_room_state VALUES ('old');
             INSERT INTO room_delivery_receipt VALUES ('old','run');",
        ).await.unwrap();
        let schema = SchemaManager::new(&conn);
        let migration = super::m20261202_000014_group_chat_member_mentions::Migration;
        migration.up(&schema).await.unwrap();
        migration.up(&schema).await.unwrap();
        for sql in [
            "UPDATE group_chat_room_state SET allow_member_mentions=2",
            "UPDATE group_chat_room_state SET max_mention_hops=0",
            "UPDATE group_chat_room_state SET max_mentions_per_post=6",
            "UPDATE group_chat_room_state SET max_member_triggers_per_round=13",
            "UPDATE group_chat_room_state SET max_member_triggers_per_run=25",
            "INSERT INTO room_delivery_receipt(room_id,run_id,pair_low,pair_high) VALUES ('old','run','b','a')",
            "INSERT INTO room_delivery_receipt(room_id,run_id,pair_low) VALUES ('old','run','a')",
        ] {
            assert!(conn.execute_unprepared(sql).await.is_err(), "{sql}");
        }
        let pair = "INSERT INTO room_delivery_receipt(room_id,run_id,pair_low,pair_high) VALUES ('old','run','a','b')";
        conn.execute_unprepared(pair).await.unwrap();
        assert!(conn.execute_unprepared(pair).await.is_err());
    }
}
