use std::collections::{BTreeSet, HashSet};

use chrono::Utc;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, Condition, ConnectionTrait,
    DatabaseConnection, DatabaseTransaction, DbBackend, EntityTrait, QueryFilter, QueryOrder,
    Statement, TransactionError, TransactionTrait,
};

use crate::db::error::{DbError, TodoUndoConflict};
use crate::models::todo::TodoConversationContext;
use crate::web::event_bridge::EventEmitter;

use super::{
    emit, emit_goal_changed_sync_for_conversations, event, goal, goal_write_error, json, link,
    only_owned_links, read_conversation_context, save_goal, spawn_markdown, state, todo_attachment,
    BeforeSnapshot, UndoVersions,
};

fn conflict(
    id: &str,
    reason: &'static str,
    expected: Option<i64>,
    current: Option<i64>,
) -> DbError {
    DbError::UndoConflict(vec![TodoUndoConflict {
        goal_id: Some(id.to_owned()),
        reason,
        expected_rev: expected,
        current_rev: current,
    }])
}

fn legacy_conflict(row: &event::Model, snapshot: Option<&BeforeSnapshot>) -> DbError {
    let mut ids: BTreeSet<_> = snapshot
        .into_iter()
        .flat_map(BeforeSnapshot::goal_ids)
        .map(Some)
        .collect();
    if ids.is_empty() {
        ids.insert(row.goal_id.as_deref());
    }
    let conflicts = ids
        .into_iter()
        .map(|id| TodoUndoConflict {
            goal_id: id.map(str::to_owned),
            reason: "legacy_version_unknown",
            expected_rev: None,
            current_rev: None,
        })
        .collect();
    DbError::UndoConflict(conflicts)
}

async fn target(
    txn: &DatabaseTransaction,
    versions: &UndoVersions,
    id: &str,
) -> Result<(goal::Model, i64), DbError> {
    let expected = versions
        .get(id)
        .copied()
        .ok_or_else(|| conflict(id, "legacy_version_unknown", None, None))?;
    let goal = goal::Entity::find_by_id(id)
        .one(txn)
        .await?
        .ok_or_else(|| conflict(id, "goal_missing", Some(expected), None))?;
    Ok((goal, expected))
}

fn undo_write_result(
    result: Result<(), DbError>,
    id: &str,
    expected: i64,
    current: i64,
) -> Result<(), DbError> {
    match result {
        Err(DbError::TodoVersionConflict(_)) => Err(conflict(
            id,
            "version_mismatch",
            Some(expected),
            Some(current),
        )),
        result => result,
    }
}

/// Live events can reference a created goal even when their active goal was
/// different. Match the operation and snapshot references as well as goal_id.
async fn live_turn_references_goal(
    txn: &DatabaseTransaction,
    row: &event::Model,
    id: &str,
    conversation_id: Option<i32>,
) -> Result<bool, DbError> {
    let result = txn.query_one(Statement::from_sql_and_values(DbBackend::Sqlite,
        "SELECT 1 FROM todo_conversation_turn_event AS other
         WHERE other.id <> ? AND other.reverted_at IS NULL
           AND (? IS NULL OR other.conversation_id = ?)
           AND (other.goal_id = ?
                OR EXISTS (SELECT 1 FROM json_tree(CASE WHEN json_valid(other.ops_json) THEN other.ops_json ELSE '[]' END) AS op
                           WHERE op.key = 'goalId' AND op.atom = ?)
                OR EXISTS (SELECT 1 FROM json_tree(CASE WHEN json_valid(other.before_snapshot_json) THEN other.before_snapshot_json ELSE '{}' END) AS snap
                           WHERE snap.atom = ? AND snap.key IN ('id', 'goal_id'))
                OR EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid(other.before_snapshot_json) THEN other.before_snapshot_json ELSE '{}' END, '$.created_links') AS old_link
                           WHERE CASE WHEN old_link.type = 'array' THEN json_extract(old_link.value, '$[0]') END = ?))
         LIMIT 1",
        [row.id.clone().into(), conversation_id.into(), conversation_id.into(),
         id.to_owned().into(), id.to_owned().into(), id.to_owned().into(), id.to_owned().into()],
    )).await?;
    Ok(result.is_some())
}

#[derive(Default)]
struct UndoChanges {
    restored: HashSet<String>,
    deleted: HashSet<String>,
}

async fn undo_mutations(
    txn: &DatabaseTransaction,
    row: &event::Model,
    snapshot: &BeforeSnapshot,
    versions: &UndoVersions,
) -> Result<UndoChanges, DbError> {
    let mut changes = UndoChanges::default();
    let cid = row.conversation_id;
    for before in &snapshot.touched_goals {
        let id = &before.id;
        let (current, expected) = target(txn, versions, id).await?;
        let current_version = current.write_version;
        undo_write_result(
            save_goal(txn, id, expected, before.restore(current)).await,
            id,
            expected,
            current_version,
        )?;
        changes.restored.insert(id.clone());
    }
    for created in &snapshot.created_goals {
        let id = &created.goal_id;
        let (current, expected) = target(txn, versions, id).await?;
        let blocked = |reason| conflict(id, reason, Some(expected), Some(current.write_version));
        if todo_attachment::Entity::find()
            .filter(todo_attachment::Column::GoalId.eq(id))
            .one(txn)
            .await?
            .is_some()
        {
            return Err(blocked("has_attachments"));
        }
        if !only_owned_links(txn, id, row, snapshot).await? {
            return Err(blocked("link_not_exclusive"));
        }
        if state::Entity::find()
            .filter(state::Column::ConversationId.ne(cid))
            .filter(state::Column::ActiveGoalId.eq(id))
            .one(txn)
            .await?
            .is_some()
            || live_turn_references_goal(txn, row, id, None).await?
        {
            return Err(blocked("goal_referenced"));
        }
        let deleted = goal::Entity::delete_many()
            .filter(goal::Column::Id.eq(id))
            .filter(goal::Column::WriteVersion.eq(expected))
            .exec(txn)
            .await
            .map_err(|error| goal_write_error(error, id))
            .and_then(|result| {
                if result.rows_affected == 0 {
                    Err(DbError::TodoVersionConflict(id.clone()))
                } else {
                    Ok(())
                }
            });
        undo_write_result(deleted, id, expected, current.write_version)?;
        changes.deleted.insert(id.clone());
    }
    for created in &snapshot.created_links {
        let id = created.goal_id();
        if changes.deleted.contains(id) {
            continue;
        }
        let (current, expected) = target(txn, versions, id).await?;
        let current_version = current.write_version;
        let link = link::Entity::find()
            .filter(link::Column::ConversationId.eq(cid))
            .filter(link::Column::GoalId.eq(id))
            .one(txn)
            .await?
            .filter(|live| created.owns(live, row))
            .ok_or_else(|| conflict(id, "link_changed", Some(expected), Some(current_version)))?;
        if live_turn_references_goal(txn, row, id, Some(cid)).await? {
            return Err(conflict(
                id,
                "goal_referenced",
                Some(expected),
                Some(current_version),
            ));
        }
        // A goal already restored above passed the CAS in this same transaction.
        if changes.restored.insert(id.to_owned()) {
            undo_write_result(
                save_goal(txn, id, expected, current.into()).await,
                id,
                expected,
                current_version,
            )?;
        }
        link::Entity::delete_by_id(link.id).exec(txn).await?;
    }
    Ok(changes)
}

async fn restore_active_goal(
    txn: &DatabaseTransaction,
    row: &event::Model,
    snapshot: &BeforeSnapshot,
) -> Result<(), DbError> {
    let cid = row.conversation_id;
    let Some(current) = state::Entity::find_by_id(cid).one(txn).await? else {
        return Ok(());
    };
    let links = link::Entity::find().filter(link::Column::ConversationId.eq(cid));
    let current_linked = if let Some(id) = &current.active_goal_id {
        links
            .clone()
            .filter(link::Column::GoalId.eq(id))
            .one(txn)
            .await?
            .is_some()
    } else {
        false
    };
    let has_newer_active_event = event::Entity::find()
        .filter(event::Column::ConversationId.eq(cid))
        .filter(event::Column::RevertedAt.is_null())
        .filter(
            Condition::any()
                .add(event::Column::CreatedAt.gt(row.created_at))
                .add(
                    Condition::all()
                        .add(event::Column::CreatedAt.eq(row.created_at))
                        .add(event::Column::Id.gt(&row.id)),
                ),
        )
        .one(txn)
        .await?
        .is_some();
    if (!has_newer_active_event
        && (current.active_goal_id == snapshot.after_active_goal_id || !current_linked))
        || (current.active_goal_id.is_some() && !current_linked)
    {
        let active = if let Some(id) = &snapshot.previous_active_goal_id {
            if links
                .clone()
                .filter(link::Column::GoalId.eq(id))
                .one(txn)
                .await?
                .is_some()
            {
                Some(id.clone())
            } else {
                links
                    .order_by_desc(link::Column::CreatedAt)
                    .one(txn)
                    .await?
                    .map(|link| link.goal_id)
            }
        } else {
            None
        };
        let mut state: state::ActiveModel = current.into();
        state.active_goal_id = Set(active);
        state.updated_at = Set(Utc::now());
        state.update(txn).await?;
    }
    Ok(())
}

pub async fn undo_conversation_turn_event(
    db: &DatabaseConnection,
    event_id: &str,
    emitter: Option<&EventEmitter>,
) -> Result<TodoConversationContext, DbError> {
    let lookup = event_id.to_owned();
    let (context, changes) = db
        .transaction::<_, _, DbError>(|txn| {
            Box::pin(async move {
                // Acquire SQLite's writer before reading any state. A concurrent undo
                // then observes the stored reply, and a concurrent edit observes the CAS.
                txn.execute_unprepared(
                    "UPDATE todo_conversation_turn_event SET reverted_at = reverted_at WHERE 0",
                )
                .await?;
                let row = event::Entity::find_by_id(&lookup)
                    .one(txn)
                    .await?
                    .ok_or_else(|| DbError::NotFound(format!("TODO event {lookup}")))?;
                let cid = row.conversation_id;
                if row.reverted_at.is_some() {
                    let context = if let Some(result) = &row.undo_result_json {
                        serde_json::from_str(result)
                            .map_err(|error| DbError::Validation(error.to_string()))?
                    } else {
                        // Old releases already undid this event and never saved a reply.
                        let (context, _) = read_conversation_context(txn, cid).await?;
                        let mut event: event::ActiveModel = row.into();
                        event.undo_result_json = Set(Some(json(&context)?));
                        event.update(txn).await?;
                        context
                    };
                    return Ok((context, None));
                }
                let snapshot = serde_json::from_str::<BeforeSnapshot>(&row.before_snapshot_json);
                let Some(versions) = row
                    .undo_after_versions_json
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<UndoVersions>(raw).ok())
                else {
                    return Err(legacy_conflict(&row, snapshot.as_ref().ok()));
                };
                let snapshot = snapshot.map_err(|error| DbError::Validation(error.to_string()))?;
                let changes = undo_mutations(txn, &row, &snapshot, &versions).await?;
                restore_active_goal(txn, &row, &snapshot).await?;

                let reverted_at = Utc::now();
                let (mut context, _) = read_conversation_context(txn, cid).await?;
                if let Some(event) = context
                    .recent_events
                    .iter_mut()
                    .find(|event| event.id == lookup)
                {
                    event.reverted_at = Some(reverted_at);
                }
                let mut event: event::ActiveModel = row.into();
                event.reverted_at = Set(Some(reverted_at));
                event.undo_result_json = Set(Some(json(&context)?));
                event.update(txn).await?;
                Ok((context, Some(changes)))
            })
        })
        .await
        .map_err(|error| match error {
            TransactionError::Connection(error) => DbError::Database(error),
            TransactionError::Transaction(error) => error,
        })?;
    if let Some(changes) = changes {
        let cid = context.conversation_id;
        for id in changes.deleted {
            emit_goal_changed_sync_for_conversations(emitter, &id, "goal_deleted", &[cid]);
        }
        spawn_markdown(db, changes.restored, emitter, None);
        emit(
            emitter,
            cid,
            context.active_goal_id.clone(),
            Some(event_id.to_owned()),
        );
    }
    Ok(context)
}
