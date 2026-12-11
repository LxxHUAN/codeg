use std::collections::{HashMap, HashSet};
use std::future::Future;

use chrono::{DateTime, Days, SecondsFormat, Utc};
use sea_orm::{
    sea_query::{Expr, OnConflict},
    ActiveModelTrait,
    ActiveValue::Set,
    ColumnTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, QueryFilter,
    QuerySelect, Statement, TransactionTrait,
};
use sha2::{Digest, Sha256};

use super::sync::{conversation_ids_by_goal, parse_locked_fields};
use crate::app_error::AppCommandError;
use crate::db::entities::{
    todo_conversation_turn_event as event, todo_goal as goal, todo_goal_tombstone as tombstone,
};
use crate::db::error::DbError;
use crate::models::todo::*;
use crate::web::event_bridge::{emit_event, EventEmitter};

pub(super) const AUDIT_VERSION: i32 = 2;
pub(crate) const REVIEW_UPDATED_REASON: &str = "review_updated";

pub(super) fn encode(value: &impl serde::Serialize) -> Result<String, DbError> {
    serde_json::to_string(value).map_err(|error| DbError::Validation(error.to_string()))
}

pub(super) fn signature(row: &event::Model) -> String {
    let mut digest = Sha256::new();
    for field in [
        &row.id,
        &row.turn_key,
        row.source_turn_key.as_deref().unwrap_or(""),
        row.goal_id_snapshot
            .as_deref()
            .or(row.goal_id.as_deref())
            .unwrap_or(""),
        &row.relation,
        &row.source,
        &row.summary,
        &row.ops_json,
        &row.skipped_locked_json,
        &row.before_snapshot_json,
        row.after_snapshot_json.as_deref().unwrap_or(""),
        row.context_omitted_json.as_deref().unwrap_or(""),
        row.skipped_locked_preview_json.as_deref().unwrap_or(""),
    ] {
        digest.update((field.len() as u64).to_le_bytes());
        digest.update(field.as_bytes());
    }
    digest.update(row.schema_version.to_le_bytes());
    digest.update(row.omitted_count.to_le_bytes());
    if let Some(reverted) = row.reverted_at {
        digest.update(reverted.to_rfc3339());
    }
    format!("{:x}", digest.finalize())
}

pub(super) fn reset_review(row: &mut event::ActiveModel) {
    row.review_state = Set(TodoReviewState::Pending.as_str().to_owned());
    row.reviewed_at = Set(None);
    row.reviewed_by = Set(None);
    row.review_signature = Set(None);
}

fn timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(super) async fn capture_goals(
    db: &impl ConnectionTrait,
    rows: &[goal::Model],
) -> Result<Vec<TodoAuditGoalSnapshot>, DbError> {
    let ids: Vec<_> = rows.iter().map(|row| row.id.clone()).collect();
    let mut links = conversation_ids_by_goal(db, &ids).await?;
    let mut subgoals: HashMap<String, Vec<TodoSubgoalIdentity>> = HashMap::new();
    for chunk in ids.chunks(400) {
        let params = vec!["?"; chunk.len()].join(",");
        let query = Statement::from_sql_and_values(
            DbBackend::Sqlite,
            format!("SELECT goal_id, id, ordinal FROM todo_subgoal WHERE retired_at IS NULL AND goal_id IN ({params}) ORDER BY ordinal"),
            chunk.iter().cloned().map(Into::into),
        );
        for task in db.query_all(query).await? {
            subgoals
                .entry(task.try_get("", "goal_id")?)
                .or_default()
                .push(TodoSubgoalIdentity {
                    id: task.try_get("", "id")?,
                    ordinal: task.try_get("", "ordinal")?,
                });
        }
    }
    Ok(rows
        .iter()
        .map(|row| {
            let mut conversations = links.remove(&row.id).unwrap_or_default();
            conversations.sort_unstable();
            TodoAuditGoalSnapshot {
                id: row.id.clone(),
                title: row.title.clone(),
                description_md: row.description_md.clone(),
                subgoals_md: row.subgoals_md.clone(),
                status: row.status.clone(),
                priority: Some(row.priority.clone()),
                folder_id: row.folder_id,
                locked_fields: parse_locked_fields(&row.locked_fields_json),
                linked_conversation_ids: conversations,
                details: Some(TodoAuditGoalDetails {
                    origin: row.origin.clone(),
                    rev: row.rev,
                    write_version: row.write_version,
                    color: row.color.clone(),
                    due_date: row.due_date.clone(),
                    pinned: row.pinned,
                    tags: serde_json::from_str(&row.tags_json).unwrap_or_default(),
                    md_sync_enabled: row.md_sync_enabled,
                    md_sync_path: row.md_sync_path.clone(),
                    md_last_synced_at: row.md_last_synced_at,
                    sort_order: row.sort_order,
                    created_at: row.created_at,
                    updated_at: row.updated_at,
                    subgoals: subgoals.remove(&row.id).unwrap_or_default(),
                }),
            }
        })
        .collect())
}

pub(super) async fn freeze_deleted_goal(
    txn: &sea_orm::DatabaseTransaction,
    row: &goal::Model,
    deleted_by: Option<&str>,
) -> Result<(), DbError> {
    event::Entity::update_many()
        .filter(event::Column::GoalId.eq(&row.id))
        .filter(event::Column::GoalIdSnapshot.is_null())
        .col_expr(
            event::Column::GoalIdSnapshot,
            Expr::col(event::Column::GoalId).into(),
        )
        .exec(txn)
        .await?;
    let snapshot = capture_goals(txn, std::slice::from_ref(row)).await?;
    let now = Utc::now();
    tombstone::Entity::insert(tombstone::ActiveModel {
        goal_id: Set(row.id.clone()),
        folder_id: Set(row.folder_id),
        title: Set(row.title.clone()),
        status: Set(row.status.clone()),
        snapshot_json: Set(encode(&snapshot[0])?),
        deleted_at: Set(timestamp(now)),
        expires_at: Set(timestamp(now + Days::new(180))),
        deleted_by: Set(deleted_by.map(str::to_owned)),
    })
    .on_conflict(
        OnConflict::column(tombstone::Column::GoalId)
            .update_columns([
                tombstone::Column::FolderId,
                tombstone::Column::Title,
                tombstone::Column::Status,
                tombstone::Column::SnapshotJson,
                tombstone::Column::DeletedAt,
                tombstone::Column::ExpiresAt,
                tombstone::Column::DeletedBy,
            ])
            .to_owned(),
    )
    .exec_without_returning(txn)
    .await?;
    Ok(())
}

pub(crate) async fn purge_expired_tombstones(
    db: &impl ConnectionTrait,
    now: DateTime<Utc>,
) -> Result<u64, DbError> {
    // The dispatch ledger keeps a separate delivery receipt. A missing receipt,
    // pending send, or unknown delivery still owns the goal reference.
    let result = db
        .execute(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "DELETE FROM todo_goal_tombstone WHERE expires_at <= ? AND NOT EXISTS (
            SELECT 1 FROM todo_dispatch AS d
            LEFT JOIN todo_dispatch_receipt AS r ON r.dispatch_id = d.dispatch_id
            WHERE d.goal_id = todo_goal_tombstone.goal_id
            AND COALESCE(r.status, 'pending') NOT IN ('sent', 'failed')
        )",
            [timestamp(now).into()],
        ))
        .await?;
    Ok(result.rows_affected())
}

pub(crate) async fn get_goal_tombstone<F, G>(
    db: &DatabaseConnection,
    goal_id: &str,
    authorize_folder: impl Fn(Option<i32>) -> F,
    authorize_conversation: impl Fn(i32) -> G,
) -> Result<TodoGoalTombstoneResult, AppCommandError>
where
    F: Future<Output = Result<bool, AppCommandError>>,
    G: Future<Output = Result<bool, AppCommandError>>,
{
    use TodoGoalTombstoneResult::{Available, Expired, NotFound};
    let row = tombstone::Entity::find_by_id(goal_id)
        .one(db)
        .await
        .map_err(DbError::from)?;
    let project_bound = row.as_ref().is_some_and(|row| row.folder_id.is_some());
    if let Some(row) = row.as_ref().filter(|_| project_bound) {
        if !authorize_folder(row.folder_id).await? {
            return Ok(NotFound);
        }
    }
    if row.is_none()
        && goal::Entity::find_by_id(goal_id)
            .select_only()
            .column(goal::Column::Id)
            .into_tuple::<String>()
            .one(db)
            .await
            .map_err(DbError::from)?
            .is_some()
    {
        return Ok(NotFound);
    }
    let mut allowed = project_bound;
    let mut linked = Vec::new();
    let snapshot = row
        .as_ref()
        .map(|row| serde_json::from_str::<TodoAuditGoalSnapshot>(&row.snapshot_json));
    if let Some(Ok(snapshot)) = &snapshot {
        for &cid in &snapshot.linked_conversation_ids {
            if authorize_conversation(cid).await? {
                linked.push(cid);
            }
        }
        allowed |= !linked.is_empty();
    }
    if !allowed {
        // Event references survive deletion and GC even when the live FK is nulled.
        let conversations = event::Entity::find()
            .filter(event::Column::GoalIdSnapshot.eq(goal_id))
            .select_only()
            .column(event::Column::ConversationId)
            .distinct()
            .into_tuple::<i32>()
            .all(db)
            .await
            .map_err(DbError::from)?;
        for cid in conversations {
            if authorize_conversation(cid).await? {
                allowed = true;
                break;
            }
        }
    }
    if !allowed {
        if row.is_none() && has_visible_secondary_event(db, goal_id, &authorize_conversation).await? {
            return Ok(Expired);
        }
        return Ok(NotFound);
    }
    let Some(row) = row else {
        return Ok(Expired);
    };
    if row.expires_at <= timestamp(Utc::now()) {
        return Ok(Expired);
    }
    let mut snapshot = snapshot
        .expect("loaded with tombstone row")
        .map_err(|error| DbError::Validation(error.to_string()))?;
    snapshot.linked_conversation_ids = linked;
    Ok(Available {
        tombstone: Box::new(TodoGoalTombstone {
            goal_id: row.goal_id,
            folder_id: row.folder_id,
            title: row.title,
            status: row.status,
            snapshot,
            deleted_at: row.deleted_at,
            expires_at: row.expires_at,
            deleted_by: row.deleted_by,
        }),
    })
}

async fn has_visible_secondary_event<G>(
    db: &DatabaseConnection,
    goal_id: &str,
    authorize_conversation: &impl Fn(i32) -> G,
) -> Result<bool, AppCommandError>
where
    G: Future<Output = Result<bool, AppCommandError>>,
{
    // The before snapshot is the snake_case undo format, including legacy link tuples.
    // The after snapshot is the camelCase audit view. Match only fields that name goals.
    let query = Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "WITH snapshots AS (
            SELECT conversation_id,
                   CASE WHEN json_valid(ops_json) THEN ops_json END AS ops,
                   CASE WHEN json_valid(before_snapshot_json) THEN before_snapshot_json END AS prior,
                   CASE WHEN json_valid(after_snapshot_json) THEN after_snapshot_json END AS current
              FROM todo_conversation_turn_event
        )
        SELECT DISTINCT conversation_id FROM snapshots WHERE EXISTS (
            SELECT 1 FROM json_each(ops) WHERE CASE WHEN type = 'object' THEN json_extract(value, '$.goalId') END = ?1
            UNION ALL
            SELECT 1 FROM json_each(prior, '$.touched_goals') WHERE CASE WHEN type = 'object' THEN json_extract(value, '$.id') END = ?1
            UNION ALL
            SELECT 1 FROM json_each(prior, '$.created_goals') WHERE CASE WHEN type = 'object' THEN json_extract(value, '$.goal_id') END = ?1
            UNION ALL
            SELECT 1 FROM json_each(prior, '$.created_links') WHERE CASE type
                WHEN 'object' THEN json_extract(value, '$.goal_id')
                WHEN 'array' THEN json_extract(value, '$[0]') END = ?1
            UNION ALL
            SELECT 1 FROM json_each(current, '$.goals') WHERE CASE WHEN type = 'object' THEN json_extract(value, '$.id') END = ?1
            UNION ALL
            SELECT 1 FROM json_each(current, '$.createdGoalIds') WHERE type = 'text' AND value = ?1
            UNION ALL
            SELECT 1 WHERE json_extract(prior, '$.previous_active_goal_id') = ?1
            UNION ALL
            SELECT 1 WHERE json_extract(current, '$.activeGoalId') = ?1
        )",
        [goal_id.into()],
    );
    for row in db.query_all(query).await.map_err(DbError::from)? {
        let cid = row.try_get("", "conversation_id").map_err(DbError::from)?;
        if authorize_conversation(cid).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) async fn review_turn_events<F>(
    db: &DatabaseConnection,
    emitter: &EventEmitter,
    actor: &str,
    request: TodoReviewTurnEventsRequest,
    mut authorize: impl FnMut(i32) -> F,
    require_visible: bool,
) -> Result<TodoReviewTurnEventsResult, AppCommandError>
where
    F: Future<Output = Result<bool, AppCommandError>>,
{
    if request.items.len() > 200 {
        return Err(AppCommandError::invalid_input(
            "Review at most 200 events per request",
        ));
    }
    let mut result = TodoReviewTurnEventsResult::default();
    if request.items.is_empty() {
        return Ok(result);
    }
    let scopes: HashMap<String, i32> = event::Entity::find()
        .filter(event::Column::Id.is_in(request.items.iter().map(|item| &item.event_id)))
        .select_only()
        .columns([event::Column::Id, event::Column::ConversationId])
        .into_tuple()
        .all(db)
        .await
        .map_err(DbError::from)?
        .into_iter()
        .collect();
    if require_visible
        && request
            .items
            .iter()
            .any(|item| !scopes.contains_key(&item.event_id))
    {
        return Err(AppCommandError::not_found("TODO event not found"));
    }
    for cid in scopes.values().copied().collect::<HashSet<_>>() {
        if !authorize(cid).await? {
            return Err(AppCommandError::not_found("TODO event not found"));
        }
    }

    let txn = db.begin().await.map_err(DbError::from)?;
    // Serialize with undo, rebind and concurrent reviewers before the signature check.
    txn.execute_unprepared(
        "UPDATE todo_conversation_turn_event SET review_state = review_state WHERE 0",
    )
    .await
    .map_err(DbError::from)?;
    let mut rows: HashMap<_, _> = event::Entity::find()
        .filter(event::Column::Id.is_in(scopes.keys()))
        .all(&txn)
        .await
        .map_err(DbError::from)?
        .into_iter()
        .map(|row| (row.id.clone(), row))
        .collect();
    let mut changed = None;
    let mut seen = HashSet::new();
    let now = timestamp(Utc::now());
    for item in request.items {
        let mut skip = |reason: &str| {
            result.skipped.push(TodoReviewTurnEventSkip {
                event_id: item.event_id.clone(),
                reason: reason.to_owned(),
            })
        };
        if !seen.insert(item.event_id.clone()) {
            skip("duplicate");
            continue;
        }
        let Some(row) = rows.remove(&item.event_id) else {
            skip("not_found");
            continue;
        };
        let cid = row.conversation_id;
        if scopes.get(&item.event_id) != Some(&cid) {
            skip("scope_changed");
            continue;
        }
        if signature(&row) != item.signature {
            skip("signature_mismatch");
            continue;
        }
        let current = TodoReviewState::from_stored(&row.review_state);
        if current == item.state {
            skip("unchanged");
            continue;
        }
        if request.pending_only && current != TodoReviewState::Pending {
            skip("not_pending");
            continue;
        }
        let mut update: event::ActiveModel = row.into();
        let reviewed = item.state != TodoReviewState::Pending;
        update.review_state = Set(item.state.as_str().to_owned());
        update.reviewed_at = Set(reviewed.then(|| now.clone()));
        update.reviewed_by = Set(reviewed.then(|| actor.to_owned()));
        update.review_signature = Set(reviewed.then_some(item.signature));
        update.update(&txn).await.map_err(DbError::from)?;
        changed = Some(match changed {
            None => (cid, Some(item.event_id.clone())),
            Some((previous, _)) if previous == cid => (cid, None),
            Some(_) => (0, None),
        });
        result.updated.push(item.event_id);
    }
    txn.commit().await.map_err(DbError::from)?;
    if let Some((conversation_id, event_id)) = changed {
        emit_event(
            emitter,
            "todo://conversation-sync",
            TodoConversationSyncEventPayload {
                conversation_id,
                event_id,
                active_goal_id: None,
                reason: Some(REVIEW_UPDATED_REASON.into()),
            },
        );
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::{fresh_in_memory_db, seed_conversation, seed_folder};
    use crate::models::AgentType;
    use serde_json::json;

    #[tokio::test]
    async fn deleting_goal_freezes_state_and_references_in_the_delete_transaction() {
        let db = fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let folder = seed_folder(&db, dir.path().to_str().unwrap()).await;
        let cid = seed_conversation(&db, folder, AgentType::Codex).await;
        let goal = super::super::create_goal(&db, dir.path(), serde_json::from_value(json!({
            "title": "Frozen goal", "descriptionMd": "Receipt evidence", "subgoalsMd": "- [x] Verify",
            "folderId": folder, "priority": "p0",
        })).unwrap()).await.unwrap();
        super::super::sync::link_conversation_goal(
            &db.conn,
            LinkConversationGoalRequest {
                conversation_id: cid,
                goal_id: goal.id.clone(),
                set_active: Some(true),
            },
            None,
        )
        .await
        .unwrap();
        event::ActiveModel {
            id: Set("old-event".into()),
            conversation_id: Set(cid),
            turn_key: Set("old-turn".into()),
            goal_id: Set(Some(goal.id.clone())),
            relation: Set("continue".into()),
            source: Set("agent".into()),
            created_at: Set(Utc::now()),
            ..Default::default()
        }
        .insert(&db.conn)
        .await
        .unwrap();

        db.conn
            .execute_unprepared(
                "CREATE TRIGGER reject_goal_delete BEFORE DELETE ON todo_goal
            BEGIN SELECT RAISE(ABORT, 'fixture rollback'); END",
            )
            .await
            .unwrap();
        assert!(
            super::super::delete_goal(&db, dir.path(), &goal.id, None, Some("desktop"))
                .await
                .is_err()
        );
        assert!(tombstone::Entity::find_by_id(&goal.id)
            .one(&db.conn)
            .await
            .unwrap()
            .is_none());
        assert!(event::Entity::find_by_id("old-event")
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap()
            .goal_id_snapshot
            .is_none());
        db.conn
            .execute_unprepared("DROP TRIGGER reject_goal_delete")
            .await
            .unwrap();

        assert_eq!(
            super::super::delete_goal(&db, dir.path(), &goal.id, None, Some("desktop"))
                .await
                .unwrap(),
            [cid]
        );
        let row = event::Entity::find_by_id("old-event")
            .one(&db.conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.schema_version, 1);
        assert!(row.goal_id.is_none());
        assert_eq!(row.goal_id_snapshot.as_deref(), Some(goal.id.as_str()));
        let get = || {
            get_goal_tombstone(
                &db.conn,
                &goal.id,
                |_| std::future::ready(Ok(true)),
                |_| std::future::ready(Ok(true)),
            )
        };
        let TodoGoalTombstoneResult::Available { tombstone: saved } = get().await.unwrap() else {
            panic!("snapshot missing");
        };
        assert_eq!(saved.snapshot.title, "Frozen goal");
        assert_eq!(saved.snapshot.description_md, "Receipt evidence");
        assert_eq!(saved.snapshot.subgoals_md, "- [x] Verify");
        assert_eq!(saved.snapshot.priority.as_deref(), Some("p0"));
        assert_eq!(saved.snapshot.linked_conversation_ids, [cid]);
        assert_eq!(saved.deleted_by.as_deref(), Some("desktop"));
        let deleted = DateTime::parse_from_rfc3339(&saved.deleted_at)
            .unwrap()
            .to_utc();
        let expires = DateTime::parse_from_rfc3339(&saved.expires_at)
            .unwrap()
            .to_utc();
        assert_eq!(expires - deleted, chrono::Duration::days(180));
        assert_eq!(
            purge_expired_tombstones(&db.conn, expires - chrono::Duration::milliseconds(1))
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            purge_expired_tombstones(&db.conn, expires).await.unwrap(),
            1
        );
        assert!(matches!(
            get().await.unwrap(),
            TodoGoalTombstoneResult::Expired
        ));
    }
}
