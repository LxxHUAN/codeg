//! Register each runtime under the restore gate before opening SQLite.
//! Rebuild the group-chat projection before releasing the migration lock.

use std::path::Path;

use super::error::DbError;
use super::{AppDatabase, DatabaseOwner};
use crate::commands::backup::restore::{finish_group_chat_restore, prepare_database_startup};

pub async fn init_database(
    app_data_dir: impl AsRef<Path>,
    app_version: &str,
) -> Result<(AppDatabase, DatabaseOwner), DbError> {
    use super::service::todo_service::dispatch::{install_hooks, DispatchHooks};
    install_hooks(DispatchHooks {
        workdir_of_bot: crate::personal_agent::workdir::workdir_of_bot,
        announce_created_task: crate::commands::work_task::announce_created_task,
        send_todo: |bot_id, id, text, web| {
            Box::pin(async move {
                crate::commands::personal_agent::personal_agent_send_todo_core(bot_id, id, text, web)
                    .await
                    .map(|_| ())
            })
        },
    });
    super::init_database_with_hooks(
        app_data_dir,
        app_version,
        async |path| {
            let dir = path.to_owned();
            tokio::task::spawn_blocking(move || prepare_database_startup(&dir))
                .await
                .map_err(|error| std::io::Error::other(error.to_string()))?
        },
        async |conn, dir| {
            finish_group_chat_restore(conn, dir).await?;
            if let Err(error) = crate::group_chat::authority::ensure(conn, dir).await {
                tracing::warn!(%error, "Group chat authority initialization will retry when a room is accessed");
            }
            Ok(())
        },
    )
    .await
}
