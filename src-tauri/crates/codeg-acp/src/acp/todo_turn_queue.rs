use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sea_orm::{ConnectionTrait, DatabaseConnection, TransactionTrait};
use tokio::sync::{watch, RwLock};

use crate::acp::session_state::SessionState;
use crate::acp::types::AcpEvent;
use crate::db::entities::conversation::ConversationStatus;
use crate::db::error::{sqlite_extended_code, DbError};
use crate::db::service::{
    conversation_service,
    todo_service::{self, CommittedTodoTurn, TodoContextOmission},
};
use crate::todo_sync::PendingTodoTurnMeta;
use crate::acp::emit::emit_with_state_gated;
use crate::web::event_bridge::EventEmitter;

pub const CONTEXT_WAIT: Duration = Duration::from_millis(500);
const RETRY_DELAYS: [Duration; 2] = [Duration::from_millis(50), Duration::from_millis(150)];

#[derive(Debug, PartialEq, Eq)]
pub enum PreviousTurn {
    Ready,
    TimedOut,
    Failed,
}

type Completion = watch::Receiver<Option<bool>>;
type TurnCommit = (DatabaseConnection, EventEmitter, Option<CommittedTodoTurn>);

#[derive(Debug, Default)]
pub struct TodoTurnQueue {
    tails: Mutex<HashMap<i32, Completion>>,
    deferred_enables: Mutex<HashMap<(i32, i64), Arc<()>>>,
}

pub struct PendingTodoCompletion {
    pub queue: Arc<TodoTurnQueue>,
    pub db: DatabaseConnection,
    pub emitter: EventEmitter,
    pub conversation_id: i32,
    pub lineage_epoch: i64,
    pub turn_key: String,
    pub meta: Option<PendingTodoTurnMeta>,
    pub omission: TodoContextOmission,
}

impl std::fmt::Debug for PendingTodoCompletion {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PendingTodoCompletion")
            .field("conversation_id", &self.conversation_id)
            .field("turn_key", &self.turn_key)
            .finish_non_exhaustive()
    }
}

impl PendingTodoCompletion {
    pub fn enqueue(self, assistant_text: Option<String>) {
        let Self {
            queue,
            db,
            emitter,
            conversation_id,
            lineage_epoch,
            turn_key,
            meta,
            omission,
        } = self;
        queue.enqueue(conversation_id, async move {
            let outcome = retry_db_write(|| async {
                if let Some(meta) = &meta {
                    todo_service::commit_conversation_turn_todo(
                        &db,
                        meta,
                        assistant_text.as_deref(),
                    )
                    .await
                } else {
                    if omission == TodoContextOmission::TrackingDisabled {
                        todo_service::mark_conversation_turn_skipped(&db, conversation_id, &turn_key, lineage_epoch).await?;
                        Ok(None)
                    } else {
                        todo_service::mark_conversation_turn_omitted(
                            &db, conversation_id, &turn_key, lineage_epoch, omission, true,
                        ).await
                    }
                }
            })
            .await;
            match outcome {
                Ok(committed) => Some((db, emitter, committed)),
                Err(error) => {
                    tracing::warn!(target: "codeg_lib::acp::todo_turn_queue", conversation_id, %turn_key, %error, "TODO turn DB sync failed");
                    if let Some(meta) = &meta {
                        let reason = if matches!(error, DbError::TodoVersionConflict(_)) { "version_conflict" } else { "turn_sync_failed" };
                        match retry_db_write(|| todo_service::mark_conversation_turn_failed(&db, meta, reason)).await {
                            Ok(Some(committed)) => committed.after_commit(&db, &emitter),
                            Ok(None) => {},
                            Err(error) => tracing::warn!(target: "codeg_lib::acp::todo_turn_queue", conversation_id, %turn_key, %error, "TODO failure receipt write failed"),
                        }
                    }
                    todo_service::emit_turn_sync_status(
                        &emitter,
                        conversation_id,
                        "turn_sync_failed",
                    );
                    None
                }
            }
        });
    }
}

impl TodoTurnQueue {
    pub fn is_pending(&self, cid: i32) -> bool {
        self.tails.lock().unwrap().contains_key(&cid)
    }

    pub fn requested_tracking(
        &self,
        cid: i32,
        lineage_epoch: i64,
        request: Option<bool>,
    ) -> Option<bool> {
        let mut enables = self.deferred_enables.lock().unwrap();
        let key = (cid, lineage_epoch);
        if request == Some(false) {
            enables.remove(&key);
        }
        request.or_else(|| enables.contains_key(&key).then_some(true))
    }

    pub fn defer_enable(&self, cid: i32, lineage_epoch: i64) -> Arc<()> {
        let token = Arc::new(());
        self.deferred_enables
            .lock()
            .unwrap()
            .insert((cid, lineage_epoch), token.clone());
        token
    }

    pub async fn persist_enable(
        &self,
        db: &DatabaseConnection,
        emitter: &EventEmitter,
        cid: i32,
        lineage_epoch: i64,
        token: Arc<()>,
    ) -> Result<(), DbError> {
        let key = (cid, lineage_epoch);
        let result = retry_db_write(|| async {
            let txn = db.begin().await?;
            txn.execute_unprepared(
                "UPDATE todo_conversation_state SET tracking_enabled = tracking_enabled WHERE 0",
            )
            .await?;
            let current = self
                .deferred_enables
                .lock()
                .unwrap()
                .get(&key)
                .is_some_and(|value| Arc::ptr_eq(value, &token));
            if !current {
                txn.rollback().await?;
                return Ok(false);
            }
            let enabled =
                todo_service::configure_turn_tracking(&txn, None, cid, Some(true), lineage_epoch)
                    .await?;
            txn.commit().await?;
            Ok(enabled == Some(true))
        })
        .await;
        {
            let mut enables = self.deferred_enables.lock().unwrap();
            if enables
                .get(&key)
                .is_some_and(|value| Arc::ptr_eq(value, &token))
            {
                enables.remove(&key);
            }
        }
        if result? {
            todo_service::emit_turn_sync_status(emitter, cid, "tracking_changed");
        }
        Ok(())
    }

    // Registration is synchronous under the session write lock. The job
    // owns its payload until all attempts finish, including retry delays.
    fn enqueue(
        self: &Arc<Self>,
        cid: i32,
        job: impl Future<Output = Option<TurnCommit>> + Send + 'static,
    ) {
        self.schedule(cid, move |previous| async move {
            if let Some(previous) = previous {
                wait(previous).await;
            }
            let committed = job.await;
            (committed.is_some(), committed)
        });
    }

    // A timeout receipt starts immediately, even if the preceding turn
    // stalls. A cancelled prompt never enqueues a normal completion, so
    // the receipt itself must keep the queue pending until both finish.
    pub(super) fn track_timeout(
        self: &Arc<Self>,
        cid: i32,
        receipt: impl Future<Output = bool> + Send + 'static,
    ) {
        self.schedule(cid, move |previous| async move {
            let prior = async {
                match previous {
                    Some(previous) => wait(previous).await,
                    None => true,
                }
            };
            let (received, prior_ok) = tokio::join!(receipt, prior);
            (received && prior_ok, None)
        });
    }

    fn schedule<F>(
        self: &Arc<Self>,
        cid: i32,
        start: impl FnOnce(Option<Completion>) -> F + Send + 'static,
    ) where
        F: Future<Output = (bool, Option<TurnCommit>)> + Send + 'static,
    {
        let (finished, completion) = watch::channel(None);
        let previous = self.tails.lock().unwrap().insert(cid, completion.clone());
        let queue = Arc::clone(self);
        tokio::spawn(async move {
            let (ok, committed) = start(previous).await;
            finished.send_replace(Some(ok));
            {
                let mut tails = queue.tails.lock().unwrap();
                if tails
                    .get(&cid)
                    .is_some_and(|tail| tail.same_channel(&completion))
                {
                    tails.remove(&cid);
                }
            }
            if let Some((db, emitter, Some(committed))) = committed {
                committed.after_commit(&db, &emitter);
            }
        });
    }

    pub async fn wait_for_previous(&self, cid: i32, timeout: Duration) -> PreviousTurn {
        let tail = self.tails.lock().unwrap().get(&cid).cloned();
        let Some(tail) = tail else {
            return PreviousTurn::Ready;
        };
        match tokio::time::timeout(timeout, wait(tail)).await {
            Ok(true) => PreviousTurn::Ready,
            Ok(false) => PreviousTurn::Failed,
            Err(_) => PreviousTurn::TimedOut,
        }
    }

    #[cfg(test)]
    pub fn hold(
        self: &Arc<Self>,
        cid: i32,
        db: DatabaseConnection,
    ) -> tokio::sync::oneshot::Sender<()> {
        let (release, wait) = tokio::sync::oneshot::channel();
        self.enqueue(cid, async move {
            wait.await.unwrap();
            Some((db, EventEmitter::Noop, None))
        });
        release
    }
}

async fn wait(mut completion: Completion) -> bool {
    completion
        .wait_for(Option::is_some)
        .await
        .ok()
        .and_then(|result| *result)
        .unwrap_or(false)
}

async fn retry_db_write<T, F, Fut>(mut write: F) -> Result<T, DbError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, DbError>>,
{
    for delay in RETRY_DELAYS {
        match write().await {
            Err(error) if retryable(&error) => tokio::time::sleep(delay).await,
            result => return result,
        }
    }
    write().await
}

fn retryable(error: &DbError) -> bool {
    match error {
        DbError::Database(error) => {
            sqlite_extended_code(error).is_some_and(|code| matches!(code & 0xff, 5 | 6))
        } // SQLITE_BUSY / SQLITE_LOCKED
        DbError::TodoVersionConflict(_) => true,
        _ => false,
    }
}

/// Record the missed context as soon as the SQLite writer permits, even when
/// the agent cancels or disconnects before there is a normal completion.
pub async fn persist_context_timeout(
    db: &DatabaseConnection,
    emitter: &EventEmitter,
    conversation_id: i32,
    turn_key: &str,
    lineage_epoch: i64,
) -> Result<(), DbError> {
    let committed = retry_db_write(|| {
        todo_service::mark_conversation_turn_omitted(
            db,
            conversation_id,
            turn_key,
            lineage_epoch,
            TodoContextOmission::TimedOut,
            false,
        )
    })
    .await?;
    if let Some(committed) = committed { committed.after_commit(db, emitter); }
    Ok(())
}

/// A timed-out send can reach the agent while the previous TODO task owns
/// SQLite's writer. Reserve the writer off the send path, then verify that
/// this turn still owns the gate before publishing InProgress.
pub async fn persist_timed_out_send(
    db: &DatabaseConnection,
    state: &Arc<RwLock<SessionState>>,
    emitter: &EventEmitter,
    cid: i32,
    turn_key: &str,
    admitted_at: u64,
) -> Result<(), DbError> {
    let in_flight = |s: &SessionState| {
        s.conversation_id == Some(cid)
            && s.turns_completed == admitted_at
            && s.turn_in_flight
            && s.pending_todo_turn
                .as_ref()
                .is_some_and(|turn| turn.turn_key == turn_key)
    };
    let just_finished = |s: &SessionState| {
        s.conversation_id == Some(cid)
            && s.turns_completed == admitted_at.saturating_add(1)
            && !s.turn_in_flight
    };

    for _ in 0..3 {
        let txn = db.begin().await?;
        txn.execute_unprepared("UPDATE conversation SET id = id WHERE 0")
            .await?;
        let Ok(guard) = state.try_read() else {
            // Do not wait for a session writer while owning the SQL writer.
            txn.rollback().await?;
            tokio::task::yield_now().await;
            continue;
        };
        let running = in_flight(&guard);
        let finished = just_finished(&guard);
        if !running && !finished {
            drop(guard);
            txn.rollback().await?;
            return Ok(());
        }
        let mut status = None;
        if running {
            conversation_service::update_status(&txn, cid, ConversationStatus::InProgress).await?;
            status = Some(ConversationStatus::InProgress);
        } else if guard
            .recent_events_retained_after(0)
            .iter()
            .rev()
            .find_map(|event| {
                if let AcpEvent::TurnComplete { stop_reason, .. } = &event.payload {
                    Some(stop_reason.as_str())
                } else {
                    None
                }
            })
            == Some("cancelled")
        {
            // cancel() normally transitions InProgress. The deferred send may
            // have finished before that state could be written to SQLite.
            for expected in [
                ConversationStatus::PendingReview,
                ConversationStatus::InProgress,
            ] {
                if conversation_service::update_status_if(
                    &txn,
                    cid,
                    expected,
                    ConversationStatus::Cancelled,
                )
                .await?
                {
                    status = Some(ConversationStatus::Cancelled);
                    break;
                }
            }
        }
        txn.commit().await?;
        drop(guard);
        if let Some(status) = status {
            emit_with_state_gated(
                state,
                emitter,
                AcpEvent::ConversationStatusChanged {
                    conversation_id: cid,
                    status,
                },
                |s| {
                    if running {
                        in_flight(s)
                    } else {
                        just_finished(s)
                    }
                },
            )
            .await;
        }
        return Ok(());
    }
    tracing::warn!(target: "codeg_lib::acp::todo_turn_queue", conversation_id = cid, %turn_key, "Session never became available for deferred TODO send updates");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::entities::todo_conversation_state;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::models::agent::AgentType;
    use sea_orm::{ConnectionTrait, EntityTrait};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::{oneshot, Notify};

    #[tokio::test]
    async fn cancelled_timeout_receipt_starts_now_and_remains_part_of_the_queue() {
        let queue = Arc::new(TodoTurnQueue::default());
        let db = fresh_in_memory_db().await.conn;
        let release = queue.hold(1, db);
        let previous = queue.tails.lock().unwrap()[&1].clone();
        let (started, starting) = oneshot::channel();
        let (finish, finishing) = oneshot::channel();
        queue.track_timeout(1, async move {
            started.send(()).unwrap();
            finishing.await.unwrap()
        });
        tokio::time::timeout(Duration::from_secs(3), starting).await.unwrap().unwrap();
        release.send(()).unwrap();
        assert!(wait(previous).await);
        assert_eq!(queue.wait_for_previous(1, Duration::ZERO).await, PreviousTurn::TimedOut);
        assert_eq!(queue.wait_for_previous(2, Duration::ZERO).await, PreviousTurn::Ready);
        finish.send(true).unwrap();
        assert_eq!(queue.wait_for_previous(1, Duration::from_secs(3)).await, PreviousTurn::Ready);
    }

    #[tokio::test]
    async fn todo_queue_keeps_db_order_during_retry_and_deduplicates_non_events() {
        let db = fresh_in_memory_db().await.conn;
        let app = crate::db::AppDatabase { conn: db.clone() };
        let folder = seed_folder(&app, "/tmp/consecutive-todo-retries").await;
        let cid = seed_conversation(&app, folder, AgentType::Codex).await;
        todo_service::configure_turn_tracking(&db, None, cid, Some(true), 1)
            .await
            .unwrap();
        let meta = |key: &str| PendingTodoTurnMeta {
            conversation_id: cid,
            lineage_epoch: 1,
            turn_key: key.into(),
            ..Default::default()
        };
        let first = meta("first");
        let none = r#"<codeg-todo>{"relation":"none","ops":[]}</codeg-todo>"#;
        let queue = Arc::new(TodoTurnQueue::default());
        let attempted = Arc::new(Notify::new());
        let attempts = Arc::new(AtomicUsize::new(0));
        let release_retry = Arc::new(Notify::new());
        let (second_started, second) = oneshot::channel();
        queue.enqueue(cid, {
            let (db, attempts, attempted, release_retry) = (
                db.clone(),
                attempts.clone(),
                attempted.clone(),
                release_retry.clone(),
            );
            let first = first.clone();
            async move {
                let committed = retry_db_write(|| async {
                    if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                        attempted.notify_one();
                        return Err(DbError::TodoVersionConflict(
                            "retryable stale snapshot".into(),
                        ));
                    }
                    release_retry.notified().await;
                    todo_service::commit_conversation_turn_todo(&db, &first, Some(none)).await
                })
                .await
                .unwrap();
                assert!(committed.is_none());
                Some((db, EventEmitter::Noop, committed))
            }
        });
        attempted.notified().await;
        queue.enqueue(cid, {
            let db = db.clone();
            let meta = meta("second");
            async move {
                let previous = todo_conversation_state::Entity::find_by_id(cid)
                    .one(&db)
                    .await
                    .unwrap()
                    .unwrap();
                second_started.send(previous.last_synced_turn_key).unwrap();
                let committed = todo_service::commit_conversation_turn_todo(&db, &meta, Some(none))
                    .await
                    .unwrap();
                Some((db, EventEmitter::Noop, committed))
            }
        });
        assert_eq!(
            queue
                .wait_for_previous(cid, Duration::from_millis(25))
                .await,
            PreviousTurn::TimedOut
        );
        assert!(todo_conversation_state::Entity::find_by_id(cid)
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .last_synced_turn_key
            .is_none());
        assert_eq!(
            queue
                .wait_for_previous(cid + 100, Duration::from_millis(25))
                .await,
            PreviousTurn::Ready
        );
        release_retry.notify_one();
        assert_eq!(second.await.unwrap().as_deref(), Some("first"));
        assert_eq!(
            queue.wait_for_previous(cid, Duration::from_secs(3)).await,
            PreviousTurn::Ready
        );
        let create = r#"<codeg-todo>{"relation":"create_goal","ops":[{"op":"create_goal","title":"Duplicate"}]}</codeg-todo>"#;
        assert!(
            todo_service::commit_conversation_turn_todo(&db, &first, Some(create))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        let state = todo_conversation_state::Entity::find_by_id(cid)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(state.last_synced_turn_key.as_deref(), Some("second"));
        assert!(todo_service::list_turn_events(&db, None)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            db.query_all_raw(sea_orm::Statement::from_string(
                sea_orm::DbBackend::Sqlite,
                "SELECT * FROM todo_conversation_turn_receipt"
            ))
            .await
            .unwrap()
            .len(),
            2
        );
    }
}
