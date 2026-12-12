use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};

use chrono::{DateTime, Utc};
use sea_orm::{
    ActiveValue::Set, ConnectionTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    TransactionTrait,
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use super::{
    emit_goal_changed_sync, get_goal_snapshot, goal, goal_write_error, read_goal, require_version,
    save_goal, MarkdownPathValidator,
};
use crate::db::{error::DbError, AppDatabase};
use crate::models::todo::{SyncTodoMarkdownRequest, TodoGoalDetail};
use crate::todo_fs;
use crate::web::event_bridge::EventEmitter;
use super::ensure_web_path_allowed;

type GoalLocks = HashMap<String, Weak<AsyncMutex<()>>>;
static GOAL_WRITERS: LazyLock<Mutex<GoalLocks>> = LazyLock::new(Mutex::default);

pub(super) async fn lock_goal(id: &str) -> OwnedMutexGuard<()> {
    let lock = {
        let mut locks = GOAL_WRITERS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        locks.retain(|_, lock| lock.strong_count() > 0);
        locks.get(id).and_then(Weak::upgrade).unwrap_or_else(|| {
            let lock = Arc::new(AsyncMutex::new(()));
            locks.insert(id.to_owned(), Arc::downgrade(&lock));
            lock
        })
    };
    lock.lock_owned().await
}

async fn prepare(goal: &TodoGoalDetail, path: PathBuf) -> Result<tempfile::NamedTempFile, DbError> {
    let content = todo_fs::build_goal_markdown(goal);
    tokio::task::spawn_blocking(move || todo_fs::prepare_markdown(&path, &content))
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?
}

async fn publication_transaction(db: &DatabaseConnection) -> Result<DatabaseTransaction, DbError> {
    let txn = db.begin().await?;
    // Acquire SQLite's writer slot before the live read. This keeps the
    // version stable across replace and timestamp update, including writes
    // by attachments or another process which do not use the goal lock.
    // The statement changes no data.
    txn.execute_unprepared("UPDATE todo_goal SET write_version = write_version WHERE 0")
        .await?;
    Ok(txn)
}

async fn publish_prepared(
    db: &DatabaseConnection,
    snapshot: &TodoGoalDetail,
    path: &str,
    file: tempfile::NamedTempFile,
    web_path: Option<(&Path, &Path)>,
) -> Result<Option<DateTime<Utc>>, DbError> {
    let _writer = lock_goal(&snapshot.id).await;
    let txn = publication_transaction(db).await?;
    let Some(live) = goal::Entity::find_by_id(&snapshot.id).one(&txn).await? else {
        txn.rollback().await?;
        return Ok(None);
    };
    if !live.md_sync_enabled || live.md_sync_path.as_deref() != Some(path) {
        txn.rollback().await?;
        return Ok(None);
    }
    if live.write_version != snapshot.write_version {
        txn.rollback().await?;
        return Err(DbError::TodoVersionConflict(snapshot.id.clone()));
    }
    let destination = if let Some((data_dir, prepared_path)) = web_path {
        let authorized = ensure_web_path_allowed(&txn, data_dir, Path::new(path)).await?;
        if authorized != prepared_path {
            return Err(DbError::Validation("Markdown destination changed before publication".into()));
        }
        authorized
    } else {
        PathBuf::from(path)
    };
    file.persist(destination).map_err(|error| error.error)?;
    // The version belongs to the content/configuration mutation. Publishing
    // that exact version only records its successful write to disk.
    let mut row: goal::ActiveModel = live.into();
    let published = Utc::now();
    row.md_last_synced_at = Set(Some(published));
    sea_orm::ActiveModelTrait::update(row, &txn).await?;
    txn.commit().await?;
    Ok(Some(published))
}

async fn publish(
    db: &DatabaseConnection,
    snapshot: &TodoGoalDetail,
    web_data_dir: Option<&Path>,
) -> Result<Option<(i64, DateTime<Utc>)>, DbError> {
    let Some(path) = snapshot
        .md_sync_path
        .as_deref()
        .filter(|path| snapshot.md_sync_enabled && !path.trim().is_empty())
    else {
        return Ok(None);
    };
    let mut candidate = Cow::Borrowed(snapshot);
    // An attachment or link write also advances the version. Refresh the
    // content when this invalidates a prepared file for the same destination.
    for attempt in 0..3 {
        let destination = match web_data_dir {
            Some(data_dir) => ensure_web_path_allowed(db, data_dir, Path::new(path)).await?,
            None => PathBuf::from(path),
        };
        let file = prepare(&candidate, destination.clone()).await?;
        match publish_prepared(db, &candidate, path, file, web_data_dir.map(|dir| (dir, destination.as_path()))).await {
            Err(DbError::TodoVersionConflict(_)) if attempt < 2 => {
                let next = match get_goal_snapshot(db, &snapshot.id).await {
                    Ok(value) => value,
                    Err(DbError::NotFound(_)) => return Ok(None),
                    Err(error) => return Err(error),
                };
                if !next.md_sync_enabled || next.md_sync_path.as_deref() != Some(path) {
                    return Ok(None);
                }
                candidate = Cow::Owned(next);
            }
            result => return result.map(|time| time.map(|time| (candidate.write_version, time))),
        }
    }
    unreachable!("the last publication attempt returns its result")
}

pub(super) async fn publish_best_effort(
    db: &DatabaseConnection,
    id: &str,
    emitter: Option<&EventEmitter>,
    web_data_dir: Option<&Path>,
) {
    match get_goal_snapshot(db, id).await {
        Ok(snapshot) => {
            publish_snapshot_best_effort(db, &snapshot, emitter, web_data_dir).await;
        }
        Err(DbError::NotFound(_)) => {}
        Err(error) => {
            tracing::warn!(target: "codeg_lib::db::service::todo_service::markdown", goal_id = id, %error, "TODO Markdown snapshot read failed");
            notify(db, id, "markdown_sync_failed", emitter).await;
        }
    }
}

pub async fn publish_snapshot_best_effort(
    db: &DatabaseConnection,
    snapshot: &TodoGoalDetail,
    emitter: Option<&EventEmitter>,
    web_data_dir: Option<&Path>,
) -> Option<DateTime<Utc>> {
    let id = &snapshot.id;
    match publish(db, snapshot, web_data_dir).await {
        Ok(Some((version, published))) => {
            notify(db, id, "markdown_synced", emitter).await;
            (version == snapshot.write_version).then_some(published)
        }
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(target: "codeg_lib::db::service::todo_service::markdown", goal_id = id, %error, "TODO Markdown auto-sync failed");
            notify(db, id, "markdown_sync_failed", emitter).await;
            None
        }
    }
}

async fn notify(db: &DatabaseConnection, id: &str, reason: &str, emitter: Option<&EventEmitter>) {
    if let Some(emitter) = emitter {
        emit_goal_changed_sync(&AppDatabase { conn: db.clone() }, Some(emitter), id, reason).await;
    }
}

#[codeg_macros::boxed_async]
pub async fn sync_markdown_now(
    db: &AppDatabase,
    id: &str,
    req: SyncTodoMarkdownRequest,
    validate_path: Option<MarkdownPathValidator<'_>>,
) -> Result<TodoGoalDetail, DbError> {
    let _writer = lock_goal(id).await;
    let txn = publication_transaction(&db.conn).await?;
    let snapshot = read_goal(&txn, id).await?;
    require_version(id, snapshot.write_version, req.expected_version)?;
    let path = req
        .md_sync_path
        .or_else(|| snapshot.md_sync_path.clone())
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| DbError::Validation("mdSyncPath is required".into()))?;
    if let Some(validate) = validate_path {
        validate(Path::new(&path))?;
    }
    let file = prepare(&snapshot, PathBuf::from(&path)).await?;
    file.persist(&path).map_err(|error| error.error)?;
    let row = goal::ActiveModel {
        md_sync_enabled: Set(true),
        md_sync_path: Set(Some(path)),
        md_last_synced_at: Set(Some(Utc::now())),
        ..Default::default()
    };
    save_goal(&txn, id, snapshot.write_version, row).await?;
    let result = read_goal(&txn, id).await?;
    txn.commit()
        .await
        .map_err(|error| goal_write_error(error, id))?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::models::todo::{CreateTodoGoalRequest, UpdateTodoGoalRequest};
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn todo_stale_prepared_markdown_cannot_publish_after_disable_or_path_change() {
        for switch_path in [false, true] {
            let db = fresh_in_memory_db().await;
            let dir = tempfile::tempdir().unwrap();
            let old_path = dir.path().join("old.md");
            let new_path = dir.path().join("new.md");
            let old = old_path.to_string_lossy().into_owned();
            let new = new_path.to_string_lossy().into_owned();
            let initial = super::super::create_goal(
                &db,
                dir.path(),
                serde_json::from_value::<CreateTodoGoalRequest>(serde_json::json!({
                    "title": "Before", "mdSyncEnabled": true, "mdSyncPath": old,
                }))
                .unwrap(),
            )
            .await
            .unwrap();
            let id = initial.id.clone();
            let original = std::fs::read_to_string(&old_path).unwrap();
            let (ready, prepared) = oneshot::channel();
            let (release, released) = oneshot::channel();
            let automatic = tokio::spawn({
                let db = db.conn.clone();
                let old_path = old_path.clone();
                async move {
                    let mut snapshot = initial;
                    snapshot.title = "Stale candidate".into();
                    let file = prepare(&snapshot, old_path).await.unwrap();
                    ready.send(()).unwrap();
                    released.await.unwrap();
                    publish_prepared(&db, &snapshot, &old, file, None).await.unwrap()
                }
            });
            prepared.await.unwrap();
            let configured = super::super::update_goal(
                &db,
                &id,
                UpdateTodoGoalRequest {
                    title: Some("Configured".into()),
                    md_sync_enabled: (!switch_path).then_some(false),
                    md_sync_path: switch_path.then_some(Some(new.clone())),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
            release.send(()).unwrap();
            assert!(automatic.await.unwrap().is_none());
            assert_eq!(std::fs::read_to_string(&old_path).unwrap(), original);
            let live = get_goal_snapshot(&db.conn, &id).await.unwrap();
            assert_eq!(live.md_sync_enabled, switch_path);
            assert_eq!(live.md_sync_path, configured.md_sync_path);
            assert_eq!(live.write_version, configured.write_version);
            if switch_path {
                assert_eq!(live.md_sync_path.as_deref(), Some(new.as_str()));
                let content = std::fs::read_to_string(&new_path).unwrap();
                assert!(content.contains("Configured") && !content.contains("Stale candidate"));
            }
        }
    }

    #[tokio::test]
    async fn todo_automatic_markdown_updates_only_timestamp_and_failed_publish_keeps_edit() {
        let dir = tempfile::tempdir().unwrap();
        let db = fresh_in_memory_db().await;
        let path = dir.path().join("goal.md");
        let initial = super::super::create_goal(
            &db,
            dir.path(),
            serde_json::from_value::<CreateTodoGoalRequest>(serde_json::json!({
                "title": "Before", "mdSyncEnabled": true, "mdSyncPath": path,
            }))
            .unwrap(),
        )
        .await
        .unwrap();
        let snapshot = get_goal_snapshot(&db.conn, &initial.id).await.unwrap();
        let mut row: goal::ActiveModel = goal::Entity::find_by_id(&initial.id)
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap()
            .into();
        row.md_last_synced_at = Set(None);
        sea_orm::ActiveModelTrait::update(row, &db.conn)
            .await
            .unwrap();
        assert!(publish(&db.conn, &snapshot, None).await.unwrap().is_some());
        let published = get_goal_snapshot(&db.conn, &initial.id).await.unwrap();
        assert!(published.md_last_synced_at.is_some());
        assert_eq!(published.write_version, snapshot.write_version);
        assert_eq!(published.updated_at, snapshot.updated_at);
        assert_eq!(published.md_sync_enabled, snapshot.md_sync_enabled);
        assert_eq!(published.md_sync_path, snapshot.md_sync_path);
        let unwritable = dir.path().join("directory.md");
        std::fs::create_dir(&unwritable).unwrap();
        let after = super::super::update_goal(
            &db,
            &initial.id,
            UpdateTodoGoalRequest {
                title: Some("Retained".into()),
                md_sync_path: Some(Some(unwritable.to_string_lossy().into_owned())),
                ..Default::default()
            },
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(after.title, "Retained");
        assert_eq!(after.write_version, published.write_version + 1);
        assert_eq!(after.md_last_synced_at, published.md_last_synced_at);
        assert!(after.md_sync_enabled && unwritable.is_dir());
    }

    #[tokio::test]
    async fn todo_automatic_markdown_refreshes_content_after_an_attachment_version_bump() {
        use crate::models::todo::AddTodoAttachmentPathsRequest;
        let dir = tempfile::tempdir().unwrap();
        let db = fresh_in_memory_db().await;
        let path = dir.path().join("goal.md");
        let draft = serde_json::from_value(serde_json::json!({
            "title": "Goal", "mdSyncEnabled": true, "mdSyncPath": path,
        }))
        .unwrap();
        let older = super::super::create_goal(&db, dir.path(), draft)
            .await
            .unwrap();
        let reference = dir.path().join("new-reference.txt");
        std::fs::write(&reference, "A reference").unwrap();
        super::super::add_attachment_paths(
            &db,
            dir.path(),
            &older.id,
            AddTodoAttachmentPathsRequest {
                paths: vec![reference.to_string_lossy().into_owned()],
                storage_mode: "ref".into(),
            },
        )
        .await
        .unwrap();
        let (version, published) = publish(&db.conn, &older, None).await.unwrap().unwrap();
        assert_eq!(version, older.write_version + 1);
        assert!(std::fs::read_to_string(path)
            .unwrap()
            .contains("new-reference.txt"));
        assert_eq!(
            get_goal_snapshot(&db.conn, &older.id)
                .await
                .unwrap()
                .md_last_synced_at,
            Some(published)
        );
    }
}
