pub mod entities;
pub mod error;
pub mod migration;
pub mod service;

#[cfg(any(test, feature = "test-utils"))]
pub mod test_helpers;

use std::fs::File;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use sea_orm::{
    ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement,
};
use sea_orm_migration::MigratorTrait;

use error::DbError;
use migration::Migrator;

pub struct AppDatabase {
    pub conn: DatabaseConnection,
}

/// The ownership marker acquired before opening the database. Keep it alive
/// until the runtime (including its SQLite users) has shut down.
#[derive(Debug)]
pub struct DatabaseOwner {
    pub(crate) id: String,
    pub(crate) lock: Arc<File>,
}

pub(crate) fn database_file_name() -> &'static str {
    if cfg!(all(debug_assertions, feature = "tauri-runtime")) {
        "codeg-dev.db"
    } else {
        "codeg.db"
    }
}

pub async fn init_database(
    app_data_dir: impl AsRef<Path>,
    app_version: &str,
) -> Result<(AppDatabase, DatabaseOwner), DbError> {
    let app_data_dir = app_data_dir.as_ref();
    std::fs::create_dir_all(app_data_dir)?;

    // Serialize startup swaps, migrations, and restore projection across runtimes.
    let migrate_lock = migrate_lock(app_data_dir).await?;

    // The restore check and runtime registration share one directory lock.
    // The owner is visible before SQLite opens and stays alive through startup
    // and idle periods, before any agent or delegation needs a lease.
    let restore_dir = app_data_dir.to_owned();
    let owner = tokio::task::spawn_blocking(move || {
        crate::commands::backup::restore::prepare_database_startup(&restore_dir)
    })
    .await
    .map_err(|error| std::io::Error::other(error.to_string()))??;

    let db_path = app_data_dir.join(database_file_name());
    let db_url = format!(
        "sqlite:{}?mode=rwc",
        urlencoding::encode(&db_path.to_string_lossy())
    );

    // Two processes opening one database at once (the desktop app and a
    // server on the same data dir) can both read the same list of pending
    // migrations before either registers what it ran: the second then fails
    // to register one the first did, and its start aborts. One at a time —
    // held from the read of the pending list until the last registration is
    // written, so the one that waited finds nothing left to run.
    // Apply migrations on a dedicated single connection. The runtime pool below
    // keeps several connections open for read concurrency, but sea-orm spreads a
    // migration's statements across whichever pooled connections are free. A
    // statement that references a column an earlier migration just added (e.g.
    // the `is_chat` → `kind` backfill) can then land on a connection whose
    // cached SQLite schema predates the `ALTER TABLE`, producing a flaky
    // `no such column: "is_chat"` under load. One connection observes every DDL
    // change in order, so the schema it compiles against is always current.
    let mut migrate_opts = ConnectOptions::new(db_url.clone());
    migrate_opts
        .map_sqlx_sqlite_opts(|sqlite| sqlite.foreign_keys(true))
        .max_connections(1)
        .min_connections(1)
        .connect_timeout(Duration::from_secs(10))
        .sqlx_logging(false);
    let migrate_conn = Database::connect(migrate_opts).await?;
    apply_sqlite_pragmas(&migrate_conn).await?;
    Migrator::up(&migrate_conn, None)
        .await
        .map_err(|e| DbError::Migration(e.to_string()))?;
    migrate_conn.close().await?;

    // Runtime connection pool. Migrations are already applied above, so the
    // schema is stable and spreading queries across pooled connections is safe.
    let mut opts = ConnectOptions::new(db_url);
    opts.map_sqlx_sqlite_opts(|sqlite| sqlite.foreign_keys(true))
        .max_connections(5)
        .min_connections(1)
        .connect_timeout(Duration::from_secs(10))
        .idle_timeout(Duration::from_secs(300))
        .sqlx_logging(false);
    let conn = Database::connect(opts).await?;
    apply_sqlite_pragmas(&conn).await?;
    crate::commands::backup::restore::finish_group_chat_restore(&conn, app_data_dir).await?;
    if let Err(error) = crate::group_chat::authority::ensure(&conn, app_data_dir).await {
        tracing::warn!(%error, "Group chat authority initialization will retry when a room is accessed");
    }
    drop(migrate_lock);

    if let Err(error) = service::todo_service::audit::purge_expired_tombstones(&conn, chrono::Utc::now()).await {
        tracing::warn!(%error, "TODO tombstone cleanup failed");
    }
    service::app_metadata_service::update_app_version(&conn, app_version).await?;

    // Publish user-registered ACP agents into the process-global launch
    // registry before anything can ask for agent metadata. This is the single
    // chokepoint every runtime (desktop, server) goes through, so custom agents
    // are live from the first `all_acp_agents()` / `get_agent_meta()` call.
    // A failure here must not block startup — the built-in agents still work.
    if let Err(e) = service::custom_agent_service::hydrate_registry(&conn).await {
        tracing::warn!("[custom-agent] failed to hydrate custom agent registry: {e}");
    }

    // Load user-authorized workspace links before any file command can run, so
    // the workspace path guard follows exactly the symlinks the user created
    // and nothing else. A failure here fails *closed* (registry stays empty:
    // linked subtrees look unreadable) rather than blocking startup.
    match crate::folder_links::hydrate(&conn).await {
        Ok(count) if count > 0 => {
            tracing::info!("[folder-link] hydrated {count} workspace link(s)");
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("[folder-link] failed to hydrate workspace links: {e}"),
    }

    Ok((AppDatabase { conn }, owner))
}

/// `<db file>.migrate.lock` next to the database, held exclusively: waits
/// while another process runs the migrations.
async fn migrate_lock(app_data_dir: &Path) -> Result<std::fs::File, DbError> {
    let path = app_data_dir.join(format!("{}.migrate.lock", database_file_name()));
    let locked = tokio::task::spawn_blocking(move || -> std::io::Result<std::fs::File> {
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        file.lock()?;
        Ok(file)
    })
    .await
    .map_err(|e| DbError::Io(std::io::Error::other(e.to_string())))?;
    Ok(locked?)
}

/// Apply SQLite performance and reliability pragmas to a freshly opened
/// connection. `journal_mode=WAL` persists in the database header; the rest are
/// per-connection settings that must be re-applied every time a connection opens.
async fn apply_sqlite_pragmas(conn: &DatabaseConnection) -> Result<(), DbError> {
    for pragma in [
        "PRAGMA journal_mode=WAL;",
        "PRAGMA busy_timeout=5000;",
        "PRAGMA synchronous=NORMAL;",
        "PRAGMA foreign_keys=ON;",
        "PRAGMA cache_size=-8000;",
    ] {
        conn.execute(Statement::from_string(DbBackend::Sqlite, pragma.to_owned()))
            .await?;
    }
    Ok(())
}
