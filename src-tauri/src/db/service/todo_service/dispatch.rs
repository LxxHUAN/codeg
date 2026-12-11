use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{SecondsFormat, Utc};
use sea_orm::{
    ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction,
    DbBackend, EntityTrait, FromQueryResult, QueryFilter, QueryOrder, Statement, TransactionTrait,
    Value,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::acp::execution_identity::ExecutionIdentity;
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::db::entities::{
    agent_setting, conversation, folder, personal_agent, personal_agent_timeline, room_delivery_receipt, todo_attachment,
    todo_conversation_turn_event as turn_event, todo_goal as goal, todo_goal_conversation as link,
    work_task,
};
use crate::db::error::DbError;
use crate::db::AppDatabase;
use crate::group_chat::room_run::GroupChatRuntime;
use crate::models::todo::{dispatch::*, TodoGoalDetail};
use crate::models::AgentType;
use crate::todo_sync::{
    parse_subgoals_md, serialize_subgoals_md, strip_internal_todo_comments, SubgoalBlock,
};
use crate::web::event_bridge::EventEmitter;
use crate::web::handlers::todo::ensure_web_path_allowed;

use super::{markdown, policy, require_goal, require_version, save_goal, subgoals};

mod delivery;
#[cfg(test)]
mod tests;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SegmentSnapshot {
    conversation_id: i32,
    agent_type: AgentType,
    session_id: Option<String>,
    folder_id: i32,
    title: Option<String>,
    message_count: i32,
    last_todo_turn_key: Option<String>,
    last_todo_summary: Option<String>,
    room: Option<crate::group_chat::timeline::TodoContinuationRoom>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DispatchSnapshot {
    prompt: String,
    task_title: String,
    agent_type: Option<AgentType>,
    segment: Option<SegmentSnapshot>,
    #[serde(default)]
    attachment_paths: Vec<String>,
    #[serde(default)]
    web: Option<bool>,
}

#[derive(FromQueryResult)]
struct StoredDispatch {
    dispatch_id: String,
    idempotency_key: String,
    request_hash: String,
    goal_id: String,
    subgoal_id: Option<String>,
    goal_title_snapshot: String,
    snapshot_write_version: i64,
    folder_id: Option<i32>,
    channel: String,
    target_json: String,
    attachment_ids_json: String,
    snapshot_json: String,
    status: String,
    owner_instance: String,
    conversation_id: Option<i32>,
    work_task_id: Option<i32>,
    assistant_message_id: Option<i32>,
    reason_code: Option<String>,
    created_at: String,
    updated_at: String,
}

impl StoredDispatch {
    fn channel(&self) -> Result<TodoDispatchChannel, AppCommandError> {
        from_json(&format!("\"{}\"", self.channel))
    }

    fn receipt(self) -> Result<TodoDispatchReceipt, AppCommandError> {
        let channel = self.channel()?;
        let snapshot: DispatchSnapshot = from_json(&self.snapshot_json)?;
        Ok(TodoDispatchReceipt {
            dispatch_id: self.dispatch_id,
            idempotency_key: self.idempotency_key,
            goal_id: self.goal_id,
            subgoal_id: self.subgoal_id,
            goal_title_snapshot: self.goal_title_snapshot,
            write_version: self.snapshot_write_version.to_string(),
            channel,
            target: from_json(&self.target_json)?,
            attachment_ids: from_json(&self.attachment_ids_json)?,
            status: from_json(&format!("\"{}\"", self.status))?,
            conversation_id: self.conversation_id,
            work_task_id: self.work_task_id,
            assistant_message_id: self.assistant_message_id,
            room_id: snapshot
                .segment
                .and_then(|segment| segment.room)
                .map(|room| room.room_id),
            reason_code: self.reason_code,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

struct Reservation {
    row: StoredDispatch,
    accepted: bool,
    reopened_goal: Option<TodoGoalDetail>,
}

fn sql(text: &str, values: impl IntoIterator<Item = Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, text, values)
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn to_json(value: &impl Serialize) -> Result<String, AppCommandError> {
    serde_json::to_string(value).map_err(|err| AppCommandError::database_error(err.to_string()))
}

fn from_json<T: DeserializeOwned>(json: &str) -> Result<T, AppCommandError> {
    serde_json::from_str(json).map_err(|err| AppCommandError::database_error(err.to_string()))
}

fn current_owner() -> Result<String, AppCommandError> {
    let owner = ExecutionIdentity::capture(std::process::id())?
        .ok_or_else(|| AppCommandError::io_error("Cannot identify the TODO dispatch process"))?;
    to_json(&owner)
}

const SELECT: &str = "SELECT d.*, r.status, r.owner_instance, r.conversation_id, r.work_task_id,
    r.assistant_message_id, r.reason_code, r.updated_at FROM todo_dispatch d
    JOIN todo_dispatch_receipt r ON r.dispatch_id=d.dispatch_id";

async fn stored(db: &impl ConnectionTrait, id: &str) -> Result<StoredDispatch, AppCommandError> {
    StoredDispatch::find_by_statement(sql(&format!("{SELECT} WHERE d.dispatch_id=?"), [id.into()]))
        .one(db)
        .await
        .map_err(DbError::from)?
        .ok_or_else(|| DbError::NotFound(format!("TODO dispatch {id}")).into())
}

async fn writer(db: &DatabaseConnection) -> Result<DatabaseTransaction, AppCommandError> {
    let tx = db.begin().await.map_err(DbError::from)?;
    let enabled = tx
        .query_one(sql("PRAGMA foreign_keys", []))
        .await
        .map_err(DbError::from)?
        .map(|row| row.try_get::<i32>("", "foreign_keys"))
        .transpose()
        .map_err(DbError::from)?;
    if enabled != Some(1) {
        return Err(AppCommandError::database_error(
            "SQLite foreign keys are disabled",
        ));
    }
    // Acquire the SQLite write lock before reading the idempotency key or version.
    tx.execute_unprepared("UPDATE todo_dispatch SET request_hash=request_hash WHERE 0")
        .await
        .map_err(DbError::from)?;
    Ok(tx)
}

fn version(text: &str) -> Result<i64, AppCommandError> {
    text.parse::<i64>()
        .ok()
        .filter(|v| *v >= 0 && text == v.to_string())
        .ok_or_else(|| {
            AppCommandError::invalid_input("expectedWriteVersion must be a decimal string")
        })
}

fn validate_target(request: &TodoDispatchRequest) -> Result<(), AppCommandError> {
    let TodoDispatchTarget {
        conversation_id,
        change_description,
        folder_id,
        agent_type,
        assistant_id,
    } = &request.target;
    let valid = match request.channel {
        TodoDispatchChannel::ContinueConversation => {
            conversation_id.is_some_and(|id| id > 0)
                && change_description
                    .as_ref()
                    .is_some_and(|text| !text.trim().is_empty())
                && folder_id.is_none()
                && agent_type.is_none()
                && assistant_id.is_none()
        }
        TodoDispatchChannel::NewConversation => {
            folder_id.is_none_or(|id| id > 0)
                && conversation_id.is_none()
                && assistant_id.is_none()
                && change_description.is_none()
        }
        TodoDispatchChannel::WorkTask => {
            folder_id.is_some_and(|id| id > 0)
                && conversation_id.is_none()
                && agent_type.is_none()
                && assistant_id.is_none()
                && change_description.is_none()
        }
        TodoDispatchChannel::Assistant => {
            assistant_id.is_some_and(|id| id > 0)
                && folder_id.is_none()
                && agent_type.is_none()
                && conversation_id.is_none()
                && change_description.is_none()
        }
    };
    if !valid {
        return Err(AppCommandError::invalid_input(
            "Invalid target for the selected TODO dispatch channel",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct ChecklistSelection {
    stored_index: usize,
    visible_ordinal: usize,
}

fn visible_checklist_ordinal(markdown: &str, stored_ordinal: usize) -> Option<usize> {
    let clean = strip_internal_todo_comments(markdown);
    let task_line = |line: &str| {
        matches!(
            parse_subgoals_md(line).first(),
            Some(SubgoalBlock::Task { .. })
        )
    };
    let mut stored = 0;
    let mut visible = 0;
    for (source, scrubbed) in markdown.lines().zip(clean.lines()) {
        let is_visible = task_line(scrubbed);
        if task_line(source) {
            if stored == stored_ordinal {
                return is_visible.then_some(visible);
            }
            stored += 1;
        }
        if is_visible {
            visible += 1;
        }
    }
    None
}

async fn selected_block(
    db: &impl ConnectionTrait,
    row: &goal::Model,
    subgoal_id: Option<&str>,
    subgoals: &[SubgoalBlock],
) -> Result<Option<ChecklistSelection>, AppCommandError> {
    let Some(subgoal_id) = subgoal_id else {
        return Ok(None);
    };
    let identities = subgoals::active_identities(db, &row.id, &row.subgoals_md).await?;
    let identity = identities
        .into_iter()
        .find(|identity| identity.id == subgoal_id)
        .ok_or_else(|| DbError::NotFound("Active subgoal on the selected TODO goal".into()))?;
    let ordinal = identity.ordinal as usize;
    // Stored IDs include legacy checklist lines inside multiline comments.
    // Compare source lines before slicing a subtree to keep comments hidden.
    let visible_ordinal =
        visible_checklist_ordinal(&row.subgoals_md, ordinal).ok_or_else(|| {
            AppCommandError::invalid_input(
                "The selected TODO subgoal is hidden in a Markdown comment",
            )
        })?;
    subgoals
        .iter()
        .enumerate()
        .filter(|(_, item)| matches!(item, SubgoalBlock::Task { .. }))
        .nth(ordinal)
        .map(|(index, _)| {
            Some(ChecklistSelection {
                stored_index: index,
                visible_ordinal,
            })
        })
        .ok_or_else(|| AppCommandError::database_error("Active TODO subgoal has no checklist item"))
}

async fn reopen(
    tx: &DatabaseTransaction,
    row: &mut goal::Model,
    blocks: &mut [SubgoalBlock],
    selected: Option<ChecklistSelection>,
) -> Result<(), AppCommandError> {
    let old_version = row.write_version;
    row.write_version = old_version
        .checked_add(1)
        .ok_or_else(|| AppCommandError::database_error("TODO write version exhausted"))?;
    row.rev = row
        .rev
        .checked_add(1)
        .ok_or_else(|| AppCommandError::database_error("TODO revision exhausted"))?;
    row.status = "active".into();
    row.updated_at = Utc::now();
    if let Some(SubgoalBlock::Task {
        checked: checked @ true,
        ..
    }) = selected.and_then(|item| blocks.get_mut(item.stored_index))
    {
        *checked = false;
        row.subgoals_md = serialize_subgoals_md(blocks);
    }
    let active = goal::ActiveModel {
        status: Set(row.status.clone()),
        subgoals_md: Set(row.subgoals_md.clone()),
        rev: Set(row.rev),
        updated_at: Set(row.updated_at),
        ..Default::default()
    };
    save_goal(tx, &row.id, old_version, active).await?;
    Ok(())
}

async fn target_folder(
    db: &impl ConnectionTrait,
    id: i32,
    root_required: bool,
) -> Result<folder::Model, AppCommandError> {
    folder::Entity::find_by_id(id)
        .one(db)
        .await
        .map_err(DbError::from)?
        .filter(|folder| {
            folder.deleted_at.is_none()
                && folder.kind == folder::FolderKind::Regular
                && (!root_required || folder.parent_id.is_none())
        })
        .ok_or_else(|| DbError::NotFound(format!("Project folder {id}")).into())
}

async fn check_web_path(
    db: &impl ConnectionTrait,
    web_data_dir: Option<&Path>,
    path: &str,
) -> Result<(), AppCommandError> {
    if let Some(dir) = web_data_dir {
        ensure_web_path_allowed(db, dir, Path::new(path)).await?;
    }
    Ok(())
}

async fn check_assistant(
    db: &impl ConnectionTrait,
    id: i32,
    web_data_dir: Option<&Path>,
) -> Result<(), AppCommandError> {
    let bot = personal_agent::Entity::find_by_id(id)
        .one(db).await.map_err(DbError::from)?
        .filter(|bot| bot.deleted_at.is_none() && bot.agent_type.is_some())
        .ok_or_else(|| DbError::NotFound("Configured assistant for TODO dispatch".into()))?;
    if let Some(dir) = web_data_dir {
        let workdir = crate::personal_agent::workdir::workdir_of_bot(dir, &bot);
        ensure_web_path_allowed(db, dir, &workdir).await?;
        if let Some(id) = bot.folder_id {
            let folder = folder::Entity::find_by_id(id)
                .filter(folder::Column::DeletedAt.is_null())
                .one(db).await.map_err(DbError::from)?
                .ok_or_else(|| DbError::NotFound("Assistant workspace".into()))?;
            ensure_web_path_allowed(db, dir, Path::new(&folder.path)).await?;
        }
    }
    Ok(())
}

async fn choose_agent(
    db: &impl ConnectionTrait,
    requested: Option<AgentType>,
    folder: Option<&folder::Model>,
) -> Result<AgentType, AppCommandError> {
    if let Some(agent) = requested.or_else(|| {
        folder
            .and_then(|row| row.default_agent_type.as_deref())
            .and_then(AgentType::from_wire)
    }) {
        return Ok(agent);
    }
    let agents = agent_setting::Entity::find()
        .filter(agent_setting::Column::Enabled.eq(true))
        .order_by_asc(agent_setting::Column::SortOrder)
        .all(db)
        .await
        .map_err(DbError::from)?;
    agents
        .iter()
        .find_map(|row| AgentType::from_wire(&row.agent_type))
        .ok_or_else(|| AppCommandError::invalid_input("Choose an agent for the new conversation"))
}

async fn continuation(
    db: &impl ConnectionTrait,
    goal_id: &str,
    cid: i32,
) -> Result<SegmentSnapshot, AppCommandError> {
    let missing =
        || AppCommandError::not_found(format!("Conversation linked to TODO goal {goal_id}"));
    let linked = link::Entity::find()
        .filter(link::Column::GoalId.eq(goal_id))
        .filter(link::Column::ConversationId.eq(cid))
        .one(db)
        .await
        .map_err(DbError::from)?;
    if linked.is_none() {
        return Err(missing());
    }
    let row = conversation::Entity::find_by_id(cid)
        .one(db)
        .await
        .map_err(DbError::from)?
        .filter(|row| row.deleted_at.is_none())
        .ok_or_else(missing)?;
    if row.parent_id.is_some() || row.kind == conversation::ConversationKind::Personal {
        return Err(AppCommandError::new(
            AppErrorCode::SessionBusy,
            "Use the owner of this conversation to continue it",
        ));
    }
    let task_bindings =
        crate::db::service::work_task_service::task_bindings_for_conversations(db, &[cid]).await?;
    if !task_bindings.is_empty() {
        return Err(AppCommandError::new(
            AppErrorCode::RoomTaskOwned,
            "The task board owns this conversation",
        )
        .with_data(serde_json::json!({
            "blockingConversationIds": [cid],
            "taskIds": task_bindings.iter().map(|(id, _)| id.to_string()).collect::<Vec<_>>(),
        })));
    }
    let agent_type = AgentType::from_wire(&row.agent_type)
        .ok_or_else(|| AppCommandError::invalid_input("Conversation agent is unavailable"))?;
    let event = turn_event::Entity::find()
        .filter(turn_event::Column::ConversationId.eq(cid))
        .filter(turn_event::Column::GoalId.eq(goal_id))
        .filter(turn_event::Column::RevertedAt.is_null())
        .filter(turn_event::Column::Source.ne("system"))
        .order_by_desc(turn_event::Column::CreatedAt)
        .order_by_desc(turn_event::Column::Id)
        .one(db)
        .await
        .map_err(DbError::from)?;
    let room = match row.group_room_id.as_deref() {
        Some(room_id) => {
            Some(crate::group_chat::timeline::todo_continuation_room(db, room_id, cid).await?)
        }
        None => None,
    };
    Ok(SegmentSnapshot {
        conversation_id: cid,
        agent_type,
        session_id: row.external_id,
        folder_id: row.folder_id,
        title: row.title,
        message_count: row.message_count,
        last_todo_turn_key: event.as_ref().map(|row| row.turn_key.clone()),
        last_todo_summary: event.map(|row| row.summary),
        room,
    })
}

async fn attachment_paths(
    db: &impl ConnectionTrait,
    goal_id: &str,
    ids: &[String],
) -> Result<Vec<(String, String)>, AppCommandError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = todo_attachment::Entity::find()
        .filter(todo_attachment::Column::GoalId.eq(goal_id))
        .all(db)
        .await
        .map_err(DbError::from)?;
    let by_id: HashMap<_, _> = rows.iter().map(|row| (row.id.as_str(), row)).collect();
    let mut seen = HashSet::new();
    ids.iter()
        .map(|id| {
            if !seen.insert(id) {
                return Err(AppCommandError::invalid_input(
                    "Duplicate TODO attachment ID",
                ));
            }
            let row = by_id
                .get(id.as_str())
                .ok_or_else(|| DbError::NotFound("Attachment on the selected TODO goal".into()))?;
            Ok((
                row.display_name.clone(),
                super::attachment_path(row).to_owned(),
            ))
        })
        .collect()
}

fn prompt_snapshot(
    row: &goal::Model,
    selected: Option<ChecklistSelection>,
    segment: Option<&SegmentSnapshot>,
    changes: Option<&str>,
    attachments: &[(String, String)],
) -> Result<(String, String), AppCommandError> {
    let title = strip_internal_todo_comments(&row.title);
    let description = strip_internal_todo_comments(&row.description_md);
    let scrubbed = strip_internal_todo_comments(&row.subgoals_md);
    let (task_title, checklist) = match selected {
        Some(item) => {
            let blocks = parse_subgoals_md(&scrubbed);
            let (index, level, task_title) = blocks
                .iter()
                .enumerate()
                .filter_map(|(index, block)| match block {
                    SubgoalBlock::Task { level, text, .. } => Some((index, level, text.clone())),
                    _ => None,
                })
                .nth(item.visible_ordinal)
                .ok_or_else(|| {
                    AppCommandError::invalid_input("The selected TODO subgoal cannot be dispatched")
                })?;
            let count = 1 + blocks[index + 1..]
                .iter()
                .take_while(|item| match item {
                    SubgoalBlock::Task { level: child, .. } => child > level,
                    SubgoalBlock::Other { kind, .. } => *kind == "blank",
                })
                .count();
            (
                task_title,
                serialize_subgoals_md(&blocks[index..index + count]),
            )
        }
        None => (title.clone(), scrubbed),
    };
    let mut prompt = format!("Work on the following TODO goal.\n\n# {title}\n\n{description}");
    if !checklist.is_empty() {
        prompt.push_str(&format!(
            "\n\n## Checklist\n{}",
            strip_internal_todo_comments(&checklist)
        ));
    }
    if let Some(segment) = segment {
        prompt.push_str("\n\n## Previous conversation segment");
        if let Some(title) = &segment.title {
            prompt.push_str(&format!("\n{}", strip_internal_todo_comments(title)));
        }
        prompt.push_str(&format!(
            "\nMessages at dispatch: {}",
            segment.message_count
        ));
        if let Some(summary) = &segment.last_todo_summary {
            prompt.push_str(&format!("\n{}", strip_internal_todo_comments(summary)));
        }
    }
    if let Some(changes) = changes {
        prompt.push_str(&format!(
            "\n\n## Requested changes\n{}",
            strip_internal_todo_comments(changes)
        ));
    }
    if !attachments.is_empty() {
        prompt.push_str("\n\n## Selected attachments");
        for (name, path) in attachments {
            prompt.push_str(&format!("\n- {name}: {path}"));
        }
    }
    Ok((strip_internal_todo_comments(&prompt), task_title))
}

async fn require_enabled(db: &impl ConnectionTrait) -> Result<(), AppCommandError> {
    if !policy::enabled(db).await? {
        return Err(AppCommandError::new(
            AppErrorCode::PermissionDenied,
            "TODO policy v2 is disabled",
        ));
    }
    Ok(())
}

async fn reserve(
    db: &DatabaseConnection,
    req: &TodoDispatchRequest,
    owner: &str,
    web_data_dir: Option<&Path>,
) -> Result<Reservation, AppCommandError> {
    if req.idempotency_key.trim().is_empty() || req.idempotency_key.len() > 128 {
        return Err(AppCommandError::invalid_input(
            "Invalid TODO dispatch idempotency key",
        ));
    }
    let tx = writer(db).await?;
    let hash = format!("{:x}", Sha256::digest(to_json(req)?));
    let replay = StoredDispatch::find_by_statement(sql(
        &format!("{SELECT} WHERE d.idempotency_key=?"),
        [req.idempotency_key.as_str().into()],
    ))
    .one(&tx)
    .await
    .map_err(DbError::from)?;
    if let Some(row) = replay {
        if row.request_hash != hash {
            return Err(AppCommandError::new(
                AppErrorCode::IdempotencyConflict,
                "TODO dispatch idempotency key has a different request",
            ));
        }
        tx.commit().await.map_err(DbError::from)?;
        return Ok(Reservation {
            row,
            accepted: false,
            reopened_goal: None,
        });
    }

    require_enabled(&tx).await?;
    let expected = version(&req.expected_write_version)?;
    validate_target(req)?;
    let mut row = require_goal(&tx, &req.goal_id).await?;
    require_version(&row.id, row.write_version, Some(expected))?;
    if let Some(path) = &row.md_sync_path {
        check_web_path(&tx, web_data_dir, path).await?;
    }
    let attachments = attachment_paths(&tx, &row.id, &req.attachment_ids).await?;
    for (_, path) in &attachments {
        check_web_path(&tx, web_data_dir, path).await?;
    }
    let mut blocks = parse_subgoals_md(&row.subgoals_md);
    let selected = selected_block(&tx, &row, req.subgoal_id.as_deref(), &blocks).await?;
    let mut folder_id = req.target.folder_id.or(row.folder_id);
    let mut agent_type = None;
    let mut segment = None;
    match req.channel {
        TodoDispatchChannel::WorkTask => {
            let folder = target_folder(&tx, req.target.folder_id.unwrap(), true).await?;
            check_web_path(&tx, web_data_dir, &folder.path).await?;
        }
        TodoDispatchChannel::NewConversation => {
            let folder = match req.target.folder_id {
                Some(id) => Some(target_folder(&tx, id, false).await?),
                None => None,
            };
            if let Some(folder) = &folder {
                check_web_path(&tx, web_data_dir, &folder.path).await?;
            }
            agent_type = Some(choose_agent(&tx, req.target.agent_type, folder.as_ref()).await?);
        }
        TodoDispatchChannel::ContinueConversation => {
            let frozen = continuation(&tx, &row.id, req.target.conversation_id.unwrap()).await?;
            folder_id = Some(frozen.folder_id);
            segment = Some(frozen);
        }
        TodoDispatchChannel::Assistant => {
            check_assistant(&tx, req.target.assistant_id.unwrap(), web_data_dir).await?;
        }
    }
    let reopened_goal = if req.reopen {
        reopen(&tx, &mut row, &mut blocks, selected).await?;
        Some(super::read_goal(&tx, &row.id).await?)
    } else {
        None
    };
    let (prompt, task_title) = prompt_snapshot(
        &row,
        selected,
        segment.as_ref(),
        req.target.change_description.as_deref(),
        &attachments,
    )?;
    let snapshot = DispatchSnapshot {
        prompt,
        task_title,
        agent_type,
        segment,
        attachment_paths: attachments.into_iter().map(|(_, path)| path).collect(),
        web: Some(web_data_dir.is_some()),
    };
    let id = uuid::Uuid::new_v4().to_string();
    let created = now();
    tx.execute(sql(
        "INSERT INTO todo_dispatch (dispatch_id,idempotency_key,request_hash,goal_id,subgoal_id,
            expected_write_version,snapshot_write_version,reopened,channel,target_json,attachment_ids_json,
            goal_title_snapshot,snapshot_json,folder_id,created_at) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        [id.as_str().into(), req.idempotency_key.as_str().into(), hash.into(), row.id.into(),
            req.subgoal_id.clone().into(), expected.into(), row.write_version.into(), req.reopen.into(),
            req.channel.as_str().into(), to_json(&req.target)?.into(), to_json(&req.attachment_ids)?.into(),
            row.title.into(), to_json(&snapshot)?.into(), folder_id.into(), created.as_str().into()],
    )).await.map_err(DbError::from)?;
    tx.execute(sql(
        "INSERT INTO todo_dispatch_receipt (dispatch_id,status,owner_instance,conversation_id,updated_at)
         VALUES (?,'pending',?,?,?)",
        [id.as_str().into(), owner.into(), req.target.conversation_id.into(), created.into()],
    )).await.map_err(DbError::from)?;
    let row = stored(&tx, &id).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok(Reservation {
        row,
        accepted: true,
        reopened_goal,
    })
}

async fn claim(db: &DatabaseConnection, id: &str, owner: &str) -> Result<bool, AppCommandError> {
    let change = db
        .execute(sql(
            "UPDATE todo_dispatch_receipt SET status='sending',updated_at=?
         WHERE dispatch_id=? AND status='pending' AND owner_instance=?",
            [now().into(), id.into(), owner.into()],
        ))
        .await
        .map_err(DbError::from)?;
    Ok(change.rows_affected() == 1)
}

async fn settle(
    db: &impl ConnectionTrait,
    id: &str,
    status: &'static str,
    reason: Option<&str>,
    work_task_id: Option<i32>,
    assistant_message_id: Option<i32>,
) -> Result<(), AppCommandError> {
    db.execute(sql(
        "UPDATE todo_dispatch_receipt SET status=?,reason_code=?,work_task_id=?,
            assistant_message_id=?,updated_at=? WHERE dispatch_id=? AND status IN ('pending','sending')",
        [status.into(), reason.map(str::to_owned).into(), work_task_id.into(),
            assistant_message_id.into(), now().into(), id.into()],
    )).await.map_err(DbError::from)?;
    Ok(())
}

pub(crate) const DISPATCH_REF_PREFIX: &str = "todo-dispatch:";

pub(crate) fn dispatch_ref(dispatch_id: &str) -> String {
    format!("{DISPATCH_REF_PREFIX}{dispatch_id}")
}

pub(crate) async fn record_work_task_in(
    db: &impl ConnectionTrait,
    dispatch_id: &str,
    task_id: i32,
) -> Result<(), DbError> {
    let result = db
        .execute(sql(
            "UPDATE todo_dispatch_receipt SET status='sent',work_task_id=?,updated_at=?
         WHERE dispatch_id=? AND status='sending'",
            [task_id.into(), now().into(), dispatch_id.into()],
        ))
        .await?;
    if result.rows_affected() != 1 {
        return Err(DbError::Conflict(
            "TODO dispatch no longer owns work-task delivery".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn record_assistant_in(
    db: &impl ConnectionTrait,
    dispatch_id: &str,
    message_id: i32,
) -> Result<(), DbError> {
    let result = db
        .execute(sql(
            "UPDATE todo_dispatch_receipt SET status='sent',assistant_message_id=?,updated_at=?
         WHERE dispatch_id=? AND status='sending'",
            [message_id.into(), now().into(), dispatch_id.into()],
        ))
        .await?;
    if result.rows_affected() != 1 {
        return Err(DbError::Conflict(
            "TODO dispatch no longer owns assistant delivery".into(),
        ));
    }
    Ok(())
}

pub(crate) async fn fail_queued_assistant_in(
    db: &impl ConnectionTrait,
    id: &str,
    message_id: i32,
) -> Result<bool, DbError> {
    let result = db.execute(sql(
        "UPDATE todo_dispatch_receipt SET status='failed',reason_code='task_execution_failed',updated_at=?
         WHERE dispatch_id=? AND assistant_message_id=? AND status='sent'
           AND EXISTS (SELECT 1 FROM personal_agent_timeline WHERE id=? AND status='queued')",
        [now().into(), id.into(), message_id.into(), message_id.into()],
    )).await?;
    Ok(result.rows_affected() == 1)
}

async fn bind_conversation_in(
    db: &impl ConnectionTrait,
    row: &StoredDispatch,
    cid: i32,
    folder_id: Option<i32>,
) -> Result<(), AppCommandError> {
    let prior = link::Entity::find()
        .filter(link::Column::ConversationId.eq(cid))
        .one(db)
        .await
        .map_err(DbError::from)?;
    super::sync::ensure_link(db, cid, &row.goal_id, prior.is_none()).await?;
    policy::mark_dispatch_tracking(db, cid, &row.goal_id, folder_id).await?;
    db.execute(sql(
        "UPDATE todo_dispatch_receipt SET conversation_id=?,updated_at=? WHERE dispatch_id=?",
        [cid.into(), now().into(), row.dispatch_id.as_str().into()],
    ))
    .await
    .map_err(DbError::from)?;
    Ok(())
}

pub(crate) async fn admit_conversation_turn(
    db: &DatabaseConnection,
    dispatch_id: &str,
    cid: i32,
    first_prompt_title: Option<String>,
    user_prompt_preview: Option<String>,
) -> Result<(String, Option<(String, crate::todo_sync::PendingTodoTurnMeta)>), AppCommandError> {
    let tx = writer(db).await?;
    let row = stored(&tx, dispatch_id).await?;
    let snapshot: DispatchSnapshot = from_json(&row.snapshot_json)?;
    let segment = snapshot.segment.filter(|segment| segment.room.is_none()
        && segment.conversation_id == cid && row.status == "sending" && row.conversation_id == Some(cid));
    let Some(segment) = segment else {
        return Err(AppCommandError::new(
            AppErrorCode::GroupChatSessionChanged, "The original TODO dispatch target changed",
        ));
    };
    let current = continuation(&tx, &row.goal_id, cid).await?;
    if current.room.is_some() || current.folder_id != segment.folder_id || current.agent_type != segment.agent_type {
        return Err(AppCommandError::new(
            AppErrorCode::GroupChatSessionChanged, "The original conversation segment changed",
        ));
    }
    bind_conversation_in(&tx, &row, cid, Some(current.folder_id)).await?;
    let injection = super::sync::build_turn_injection_in(
        &tx, cid, dispatch_id.to_owned(), first_prompt_title, user_prompt_preview,
    ).await?;
    tx.commit().await.map_err(DbError::from)?;
    Ok((row.goal_id, injection))
}

pub(crate) async fn emit_link_change(db: &DatabaseConnection, emitter: &EventEmitter, goal_id: &str) {
    super::emit_goal_changed_sync(
        &AppDatabase { conn: db.clone() },
        Some(emitter),
        goal_id,
        "todo_dispatch_linked",
    )
    .await;
}

pub(crate) async fn record_work_task_web_source(
    db: &impl ConnectionTrait,
    dispatch_id: &str,
) -> Result<(), DbError> {
    db.execute(sql(
        "UPDATE todo_dispatch SET snapshot_json=json_set(snapshot_json, '$.web', json('true')) WHERE dispatch_id=?",
        [dispatch_id.into()],
    )).await?;
    Ok(())
}

pub(crate) async fn bind_work_task_conversation(
    db: &DatabaseConnection,
    emitter: &EventEmitter,
    task: &work_task::Model,
    cid: i32,
) -> Result<Option<bool>, AppCommandError> {
    let Some(id) = task.todo_dispatch_id.as_deref() else {
        return Ok(None);
    };
    let tx = writer(db).await?;
    let row = stored(&tx, id).await?;
    if row.work_task_id != Some(task.id) || row.status != "sent" {
        return Err(AppCommandError::database_error(
            "Work-task TODO dispatch link is inconsistent",
        ));
    }
    if goal::Entity::find_by_id(&row.goal_id)
        .one(&tx)
        .await
        .map_err(DbError::from)?
        .is_none()
    {
        // The task board owns its recorded task even after TODO goal deletion.
        return Ok(None);
    }
    // Legacy receipts do not identify a trusted desktop origin.
    let web = from_json::<DispatchSnapshot>(&row.snapshot_json)?.web.unwrap_or(true);
    bind_conversation_in(&tx, &row, cid, Some(task.folder_id)).await?;
    tx.commit().await.map_err(DbError::from)?;
    emit_link_change(db, emitter, &row.goal_id).await;
    Ok(Some(web))
}

pub(crate) async fn bind_assistant_conversation(
    db: &DatabaseConnection,
    emitter: &EventEmitter,
    dispatch_id: &str,
    message_id: i32,
    cid: i32,
) -> Result<bool, AppCommandError> {
    let tx = writer(db).await?;
    let row = stored(&tx, dispatch_id).await?;
    if row.assistant_message_id != Some(message_id) || row.status != "sent" {
        return Err(AppCommandError::database_error(
            "Assistant TODO dispatch link is inconsistent",
        ));
    }
    if goal::Entity::find_by_id(&row.goal_id)
        .one(&tx)
        .await
        .map_err(DbError::from)?
        .is_none()
    {
        return Ok(false);
    }
    bind_conversation_in(&tx, &row, cid, row.folder_id).await?;
    tx.commit().await.map_err(DbError::from)?;
    emit_link_change(db, emitter, &row.goal_id).await;
    Ok(true)
}

pub(crate) async fn check_room_delivery_in(
    db: &impl ConnectionTrait,
    dispatch_id: &str,
    cid: i32,
) -> Result<(), AppCommandError> {
    let row = stored(db, dispatch_id).await?;
    if row.status != "sending" || row.conversation_id != Some(cid) {
        return Err(AppCommandError::new(
            AppErrorCode::GroupChatSessionChanged,
            "The original TODO dispatch target changed",
        ));
    }
    let linked = link::Entity::find()
        .filter(link::Column::ConversationId.eq(cid))
        .filter(link::Column::GoalId.eq(&row.goal_id))
        .one(db)
        .await
        .map_err(DbError::from)?;
    if linked.is_none() {
        return Err(DbError::NotFound("Original TODO room conversation link".into()).into());
    }
    Ok(())
}

pub(crate) async fn record_room_outcome_in(
    db: &impl ConnectionTrait,
    delivery: &room_delivery_receipt::Model,
    status: &str,
    reason: Option<&str>,
    confirmed: bool,
) -> Result<bool, AppCommandError> {
    let Some(id) = delivery.request_id.strip_prefix(DISPATCH_REF_PREFIX)
        .filter(|_| delivery.binding_id.is_some()) else { return Ok(false); };
    let (status, reason) = if confirmed || delivery.confirmed_at.is_some() {
        ("sent", None)
    } else {
        match status {
            "not_sent" | "failed" | "rejected" | "canceled" => ("failed", reason.or(Some(status))),
            "delivery_unknown" => ("delivery_unknown", reason),
            _ => return Ok(false),
        }
    };
    let changed = db.execute(sql(
        "UPDATE todo_dispatch_receipt SET status=?,reason_code=?,updated_at=?
         WHERE dispatch_id=? AND status IN ('pending','sending','delivery_unknown') AND status<>?",
        [status.into(), reason.into(), now().into(), id.into(), status.into()],
    )).await.map_err(DbError::from)?;
    Ok(changed.rows_affected() == 1)
}

pub(crate) async fn emit_room_outcome(
    runtime: &GroupChatRuntime,
    delivery: &room_delivery_receipt::Model,
) {
    if let Some(id) = delivery.request_id.strip_prefix(DISPATCH_REF_PREFIX) {
        if let Err(error) = delivery::emit_receipt(runtime, id).await {
            tracing::warn!(dispatch_id = id, %error, "TODO room dispatch receipt could not be emitted");
        }
    }
}

async fn reconcile(
    db: &DatabaseConnection,
    row: StoredDispatch,
) -> Result<StoredDispatch, AppCommandError> {
    if !matches!(row.status.as_str(), "pending" | "sending" | "delivery_unknown") {
        return Ok(row);
    }
    let id = &row.dispatch_id;
    let snapshot: DispatchSnapshot = from_json(&row.snapshot_json)?;
    if let Some(room) = snapshot.segment.and_then(|segment| segment.room) {
        let room_delivery = room_delivery_receipt::Entity::find()
            .filter(room_delivery_receipt::Column::RequestId.eq(dispatch_ref(id)))
            .filter(room_delivery_receipt::Column::RoomId.eq(room.room_id))
            .filter(room_delivery_receipt::Column::BindingId.is_not_null())
            .one(db).await.map_err(DbError::from)?;
        if let Some(delivery) = room_delivery {
            if record_room_outcome_in(db, &delivery, &delivery.status, delivery.reason_code.as_deref(), false).await? {
                return stored(db, id).await;
            }
            // The room owns work that has been reserved, even across restarts.
            return Ok(row);
        }
    }
    if row.status == "delivery_unknown" {
        return Ok(row);
    }
    let owner: ExecutionIdentity = from_json(&row.owner_instance)?;
    if !owner.reconcile_release().await? {
        return Ok(row);
    }
    let task = work_task::Entity::find()
        .filter(work_task::Column::TodoDispatchId.eq(id))
        .one(db)
        .await
        .map_err(DbError::from)?;
    let assistant = personal_agent_timeline::Entity::find()
        .filter(personal_agent_timeline::Column::RefId.eq(dispatch_ref(id)))
        .filter(
            personal_agent_timeline::Column::Kind.eq(personal_agent_timeline::TimelineKind::Owner),
        )
        .one(db)
        .await
        .map_err(DbError::from)?;
    let (status, reason) = if task.is_some() || assistant.is_some() {
        ("sent", None)
    } else if row.status == "pending" {
        ("failed", Some("dispatch_interrupted_before_send"))
    } else {
        ("delivery_unknown", Some("dispatch_interrupted"))
    };
    settle(
        db,
        id,
        status,
        reason,
        task.map(|task| task.id),
        assistant.map(|message| message.id),
    )
    .await?;
    stored(db, id).await
}

pub(crate) async fn submit(
    runtime: GroupChatRuntime,
    req: TodoDispatchRequest,
) -> Result<TodoDispatchReceipt, AppCommandError> {
    // Keep acceptance and worker launch together if an HTTP caller disconnects
    // just as the reservation commits. Only process loss can interrupt the pair.
    crate::commands::personal_agent::on_own_task(async move {
        let owner = current_owner()?;
        let web_data_dir = runtime.web.then(|| runtime.data_dir.clone());
        let result = reserve(&runtime.conn, &req, &owner, web_data_dir.as_deref()).await?;
        if !result.accepted {
            return reconcile(&runtime.conn, result.row).await?.receipt();
        }
        let id = result.row.dispatch_id.clone();
        let conn = runtime.conn.clone();
        if let Some(goal) = result.reopened_goal {
            let conn = conn.clone();
            let emitter = runtime.emitter.clone();
            tokio::spawn(async move {
                let db = AppDatabase { conn };
                super::emit_goal_changed_sync(
                    &db,
                    Some(&emitter),
                    &goal.id,
                    "todo_dispatch_reopen",
                )
                .await;
                markdown::publish_snapshot_best_effort(&db.conn, &goal, Some(&emitter), web_data_dir.as_deref()).await;
            });
        }
        // Replays and crash reconciliation settle receipts without launching.
        tokio::spawn(async move {
            if let Err(error) = delivery::deliver(runtime, result.row, &owner).await {
                tracing::warn!(error = %error, "TODO dispatch receipt could not be finalized");
            }
        });
        get_dispatch(&conn, &id).await
    })
    .await
}

pub(crate) async fn get_dispatch(
    db: &DatabaseConnection,
    id: &str,
) -> Result<TodoDispatchReceipt, AppCommandError> {
    reconcile(db, stored(db, id).await?).await?.receipt()
}

pub(crate) async fn list_dispatches(
    db: &DatabaseConnection,
    goal_id: &str,
) -> Result<Vec<TodoDispatchReceipt>, AppCommandError> {
    let rows = StoredDispatch::find_by_statement(sql(
        &format!("{SELECT} WHERE d.goal_id=? ORDER BY d.created_at DESC, d.dispatch_id DESC"),
        [goal_id.into()],
    ))
    .all(db)
    .await
    .map_err(DbError::from)?;
    let mut receipts = Vec::with_capacity(rows.len());
    for row in rows {
        receipts.push(reconcile(db, row).await?.receipt()?);
    }
    Ok(receipts)
}

pub(crate) async fn reopen_goal(
    db: &AppDatabase,
    emitter: &EventEmitter,
    req: TodoReopenGoalRequest,
    web_data_dir: Option<&Path>,
) -> Result<TodoGoalDetail, AppCommandError> {
    let tx = writer(&db.conn).await?;
    require_enabled(&tx).await?;
    let mut row = require_goal(&tx, &req.goal_id).await?;
    require_version(
        &row.id,
        row.write_version,
        Some(version(&req.expected_write_version)?),
    )?;
    if let Some(path) = &row.md_sync_path {
        check_web_path(&tx, web_data_dir, path).await?;
    }
    let mut blocks = parse_subgoals_md(&row.subgoals_md);
    let selected = selected_block(&tx, &row, req.subgoal_id.as_deref(), &blocks).await?;
    reopen(&tx, &mut row, &mut blocks, selected).await?;
    let mut detail = super::read_goal(&tx, &row.id).await?;
    tx.commit().await.map_err(DbError::from)?;
    if let Some(published) =
        markdown::publish_snapshot_best_effort(&db.conn, &detail, Some(emitter), web_data_dir).await
    {
        detail.md_last_synced_at = Some(published);
    }
    super::emit_goal_changed_sync(db, Some(emitter), &row.id, "todo_dispatch_reopen").await;
    Ok(detail)
}
