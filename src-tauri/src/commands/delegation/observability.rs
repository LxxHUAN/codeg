use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use chrono::{Duration, SecondsFormat, Utc};
use sea_orm::{DatabaseConnection, DbBackend, EntityTrait, FromQueryResult, Statement, Value};
use serde::{Deserialize, Serialize};

use crate::acp::delegation::broker::DelegationBroker;
use crate::acp::delegation::ledger::AUTH_RECOVERY_PROOF;
use crate::acp::delegation::workspace_lease::timeline_capacity;
use crate::app_error::{AppCommandError, AppErrorCode};
use crate::app_state::AppState;
use crate::db::entities::{conversation, folder, group_chat_room_state, personal_agent};
use crate::db::error::DbError;
use crate::group_chat::{room_run::GroupChatRuntime, timeline};
use crate::db::service::todo_service::ensure_web_path_allowed;

const PAGE_SIZE: u32 = 100;
const SQL_BATCH: usize = 100;
const HISTORY_DAYS: i64 = 30;
const HISTORY_LIMIT: usize = 500;

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegationObservabilityQuery {
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    pub status: Option<ObservabilityStatus>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservabilityStatus {
    Running,
    Queued,
    WaitingLock,
    BlockedApproval,
    FailedRetryable,
    Completed,
    Failed,
    Canceled,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservabilitySummary {
    running: u32,
    queued: u32,
    waiting_lock: u32,
    blocked_approval: u32,
    failed_retryable: u32,
}

impl ObservabilitySummary {
    fn count(&mut self, status: ObservabilityStatus) -> bool {
        use ObservabilityStatus::*;
        let count = match status {
            Running => &mut self.running,
            Queued => &mut self.queued,
            WaitingLock => &mut self.waiting_lock,
            BlockedApproval => &mut self.blocked_approval,
            FailedRetryable => &mut self.failed_retryable,
            Completed | Failed | Canceled => return false,
        };
        *count = count.saturating_add(1);
        true
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObservabilityItem {
    id: String,
    kind: String,
    status: ObservabilityStatus,
    folder_id: Option<i32>,
    project_name: Option<String>,
    agent_type: Option<String>,
    parent_conversation_id: Option<i32>,
    child_conversation_id: Option<i32>,
    source_turn_key: Option<String>,
    room_id: Option<String>,
    concurrency_used: Option<u32>,
    concurrency_limit: Option<u32>,
    degradation_reason: Option<String>,
    error_summary: Option<String>,
    updated_at: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegationObservabilityPage {
    items: Vec<ObservabilityItem>,
    summary: ObservabilitySummary,
    next_offset: Option<u32>,
}

#[derive(FromQueryResult)]
struct Candidate {
    id: String,
    kind: String,
    status: String,
    updated_at: String,
    parent_conversation_id: Option<i32>,
    child_conversation_id: Option<i32>,
    source_turn_key: Option<String>,
    room_id: Option<String>,
    folder_id: Option<i32>,
    project_name: Option<String>,
    agent_type: Option<String>,
    degradation_reason: Option<String>,
    error_code: Option<String>,
    workspace_key: Option<String>,
    dispatch_folder_id: Option<i32>,
    assistant_id: Option<i32>,
    attempt_epoch: i64,
    occupies_slot: bool,
    prioritized: bool,
    retryable: bool,
    private_run: bool,
    valid_scope: bool,
}

// Limits and cursors are applied to narrow records. The projection excludes
// prompts, result bodies, blocking details, lease holders, and raw errors.
static CANDIDATES: LazyLock<String> = LazyLock::new(|| format!(r#"
WITH ledger_rows AS (
    SELECT t.task_id AS id,
           CASE WHEN t.relation = 'start' AND t.attempt_epoch = 1 THEN 'delegation' ELSE 'followup' END AS kind,
           t.status, t.updated_at, t.parent_conversation_id, t.child_conversation_id,
           t.parent_turn_key AS source_turn_key, t.room_id, t.run_id, t.agent_type,
           t.downgrade_reason AS degradation_reason, t.error_code, t.workspace_key,
           NULL AS dispatch_folder_id, NULL AS assistant_id, t.attempt_epoch,
           (t.released_at IS NULL AND (t.status IN ('reserved', 'running', 'stopping')
                OR t.owner_instance IS NOT NULL)) AS occupies_slot,
           (t.status = 'failed' AND t.updated_at >= ?1 AND t.released_at IS NOT NULL
                AND t.result_state <> 'legacy_missing' AND t.auth_scope_json IS NOT NULL
                AND COALESCE(json_valid(t.task_spec_json), 0)
                AND CASE t.error_code
                    WHEN 'child_refusal' THEN 1
                    WHEN 'child_max_tokens' THEN 1
                    WHEN 'child_auth_required' THEN {AUTH_RECOVERY_PROOF}
                    ELSE 0 END
                AND EXISTS (SELECT 1 FROM delegation_task root WHERE root.task_id = t.root_task_id
                    AND root.root_task_id = root.task_id AND root.parent_conversation_id = t.parent_conversation_id
                    AND root.retry_hops < 2)) AS retryable,
           1 AS valid_scope
      FROM delegation_task t
), dispatch_scope AS (
    SELECT d.dispatch_id, d.folder_id, d.channel, r.status, r.conversation_id, r.reason_code, r.updated_at,
           r.assistant_message_id,
           (json_valid(d.target_json) AND json_valid(d.snapshot_json)) AS valid_json,
           CASE WHEN json_valid(d.target_json) THEN d.target_json ELSE '{{}}' END AS target,
           CASE WHEN json_valid(d.snapshot_json) THEN d.snapshot_json ELSE '{{}}' END AS snapshot
      FROM todo_dispatch d JOIN todo_dispatch_receipt r ON r.dispatch_id = d.dispatch_id
), dispatch_refs AS (
    SELECT d.*,
           CASE WHEN d.channel = 'continue_conversation' THEN
               COALESCE(json_extract(d.snapshot, '$.segment.conversationId'),
                        json_extract(d.target, '$.conversationId'), d.conversation_id) END AS source_id,
           json_extract(d.snapshot, '$.segment.room.roomId') AS source_room,
           CASE WHEN d.channel = 'assistant' THEN json_extract(d.target, '$.assistantId') END AS assistant_id
      FROM dispatch_scope d
), dispatch_rows AS (
    SELECT d.dispatch_id AS id, 'todo_dispatch' AS kind,
           CASE
               WHEN delivery.status = 'canceled' THEN 'canceled'
               WHEN d.status <> 'failed' AND delivery.status IS NOT NULL THEN CASE
                   WHEN delivery.status = 'queued' AND delivery.reason_code = 'workspace_lease_conflict' THEN 'waiting_lock'
                   WHEN delivery.status IN ('not_sent', 'rejected') THEN 'failed'
                   ELSE delivery.status END
               WHEN d.status = 'sent' AND d.channel = 'work_task' THEN CASE
                   WHEN task.status IN ('todo', 'queued', 'deferred', 'pending') THEN 'queued'
                   WHEN task.status IN ('preparing', 'running', 'in_progress', 'merging') THEN 'running'
                   WHEN task.status IN ('awaiting_input', 'review', 'waiting_approval', 'awaiting_approval', 'blocked_approval') THEN 'blocked_approval'
                   WHEN task.status IN ('done', 'completed') THEN 'completed'
                   WHEN task.status IN ('canceled', 'cancelled') THEN 'canceled'
                   WHEN task.status = 'failed' THEN 'failed'
                   ELSE 'delivery_unknown' END
               WHEN d.status = 'sent' AND d.channel = 'assistant' THEN CASE
                   WHEN message.status IN ('queued', 'pending') THEN 'queued'
                   WHEN batch.status = 'canceled' OR message.status IN ('canceled', 'cancelled') THEN 'canceled'
                   WHEN batch.status IN ('failed', 'interrupted') OR message.status IN ('failed', 'interrupted') THEN 'failed'
                   WHEN batch.status = 'completed' OR message.status IN ('answered', 'completed') THEN 'completed'
                   WHEN message.status IN ('delivered', 'running') THEN 'running'
                   ELSE 'delivery_unknown' END
               WHEN d.status = 'sent' AND d.channel IN ('new_conversation', 'continue_conversation')
                    AND COALESCE(d.conversation_id, d.source_id) IS NOT NULL
                    AND EXISTS (
                        SELECT 1 FROM delegation_workspace_lease fl
                         WHERE fl.released_at IS NULL
                           AND fl.holder_kind = 'foreground'
                           AND fl.holder_id LIKE ('conv:' || COALESCE(d.conversation_id, d.source_id) || ':%')
                    ) THEN 'running'
               ELSE d.status
           END AS status,
           MAX(d.updated_at, COALESCE(delivery.updated_at, d.updated_at),
               COALESCE(strftime('%Y-%m-%dT%H:%M:%fZ', task.updated_at), d.updated_at),
               COALESCE(strftime('%Y-%m-%dT%H:%M:%fZ', message.updated_at), d.updated_at),
               COALESCE(strftime('%Y-%m-%dT%H:%M:%fZ', batch.ended_at), d.updated_at)) AS updated_at,
           d.source_id AS parent_conversation_id, d.conversation_id AS child_conversation_id,
           json_extract(d.snapshot, '$.segment.lastTodoTurnKey') AS source_turn_key,
           d.source_room AS room_id, delivery.run_id,
           COALESCE(json_extract(d.snapshot, '$.segment.agentType'), json_extract(d.snapshot, '$.agentType'),
                    bot.agent_type) AS agent_type,
           NULL AS degradation_reason, COALESCE(d.reason_code, delivery.reason_code) AS error_code,
           NULL AS workspace_key, d.folder_id AS dispatch_folder_id, d.assistant_id,
           0 AS attempt_epoch, 0 AS occupies_slot,
           (d.status = 'failed' AND d.updated_at >= ?1 AND (
               COALESCE(d.reason_code, '') IN ('dispatch_interrupted_before_send', 'workspace_lease_conflict',
                       'room_lock_timeout', 'session_busy', 'turn_in_progress')
               OR (COALESCE(delivery.status, '') = 'not_sent' AND COALESCE(delivery.reason_code, '') <> 'delivery_unknown')
           )) AS retryable,
           (d.valid_json AND CASE d.channel
                WHEN 'continue_conversation' THEN d.source_id IS NOT NULL
                WHEN 'work_task' THEN d.folder_id IS NOT NULL
                WHEN 'assistant' THEN d.assistant_id IS NOT NULL
                ELSE 1 END) AS valid_scope
      FROM dispatch_refs d
      LEFT JOIN personal_agent bot ON bot.id = d.assistant_id AND bot.deleted_at IS NULL
      LEFT JOIN work_task task ON d.channel = 'work_task' AND task.todo_dispatch_id = d.dispatch_id
          AND task.folder_id = d.folder_id AND task.deleted_at IS NULL
      LEFT JOIN personal_agent_timeline message ON d.channel = 'assistant' AND message.id = d.assistant_message_id
          AND message.bot_id = d.assistant_id AND message.kind = 'owner'
      LEFT JOIN personal_agent_batch batch ON batch.id = message.batch_id AND batch.bot_id = message.bot_id
      LEFT JOIN room_delivery_receipt delivery ON delivery.receipt_id = (
          SELECT x.receipt_id FROM room_delivery_receipt x
           WHERE d.channel = 'continue_conversation' AND x.room_id = d.source_room
             AND x.request_id = 'todo-dispatch:' || d.dispatch_id
             AND x.binding_id IS NOT NULL
           ORDER BY x.updated_at DESC, x.receipt_id DESC LIMIT 1
      )
), records AS (
    SELECT * FROM ledger_rows UNION ALL SELECT * FROM dispatch_rows
), activity AS (
    SELECT records.*, status IN ('pending', 'queued', 'reserved', 'waiting_lock', 'blocked_approval',
                                  'sending', 'running', 'stopping') AS active
      FROM records
), eligible AS (
    SELECT activity.*, (active OR occupies_slot OR retryable) AS prioritized
      FROM activity WHERE active OR occupies_slot OR updated_at >= ?1
), batch AS (
    SELECT * FROM eligible
     WHERE ?2 IS NULL OR (prioritized, updated_at, kind, id) < (?2, ?3, ?4, ?5)
     ORDER BY prioritized DESC, updated_at DESC, kind DESC, id DESC LIMIT ?6
)
SELECT q.id, q.kind, q.status, q.updated_at, q.parent_conversation_id, q.child_conversation_id,
       q.source_turn_key, q.degradation_reason, q.error_code, q.workspace_key, q.dispatch_folder_id,
       q.assistant_id, q.attempt_epoch, q.occupies_slot, q.prioritized, q.retryable, q.valid_scope,
       COALESCE(q.agent_type, c.agent_type, p.agent_type) AS agent_type,
       COALESCE(q.room_id, p.group_room_id, c.group_room_id) AS room_id,
       project.id AS folder_id, COALESCE(NULLIF(project.alias, ''), project.name) AS project_name,
       (q.run_id IS NOT NULL AND (run.run_id IS NULL OR run.blind_state IN ('private', 'void'))) AS private_run
  FROM batch q
  LEFT JOIN conversation p ON p.id = q.parent_conversation_id
  LEFT JOIN conversation c ON c.id = q.child_conversation_id
  LEFT JOIN group_chat_room_state room ON room.room_id = COALESCE(q.room_id, p.group_room_id, c.group_room_id)
  LEFT JOIN room_run run ON run.room_id = q.room_id AND run.run_id = q.run_id
  LEFT JOIN folder target ON target.id = COALESCE(room.folder_id, q.dispatch_folder_id, p.folder_id, c.folder_id)
  LEFT JOIN folder project ON project.id = COALESCE(target.parent_id, target.id)
        AND project.deleted_at IS NULL AND project.kind = 'regular'
 ORDER BY q.prioritized DESC, q.updated_at DESC, q.kind DESC, q.id DESC
"#));

impl Candidate {
    fn status(&self, blocked: bool) -> ObservabilityStatus {
        use ObservabilityStatus::*;
        match self.status.as_str() {
            "reserved" | "pending" | "queued" => Queued,
            "waiting_lock" => WaitingLock,
            "blocked_approval" => BlockedApproval,
            "running" if blocked => BlockedApproval,
            "running" | "stopping" | "sending" => Running,
            "completed" | "sent" => Completed,
            "canceled" => Canceled,
            "failed" if self.retryable => FailedRetryable,
            _ => Failed,
        }
    }

    fn into_item(self, status: ObservabilityStatus) -> ObservabilityItem {
        ObservabilityItem {
            id: self.id,
            kind: self.kind,
            status,
            folder_id: self.folder_id,
            project_name: self.project_name,
            agent_type: self.agent_type,
            parent_conversation_id: self.parent_conversation_id,
            child_conversation_id: self.child_conversation_id,
            source_turn_key: self.source_turn_key,
            room_id: self.room_id,
            concurrency_used: None,
            concurrency_limit: None,
            degradation_reason: self.degradation_reason.and_then(reason_code),
            error_summary: self
                .error_code
                .or_else(|| {
                    (self.status == "delivery_unknown").then(|| "delivery_unknown".to_owned())
                })
                .and_then(reason_code),
            updated_at: self.updated_at,
        }
    }
}

fn reason_code(code: String) -> Option<String> {
    (!code.is_empty()
        && code.len() <= 96
        && code
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'))
    .then_some(code)
}

struct WebVisibility<'a> {
    app: &'a AppState,
    runtime: GroupChatRuntime,
    folder: HashMap<i32, bool>,
    conversation: HashMap<i32, bool>,
    room: HashMap<String, bool>,
    path: HashMap<String, bool>,
    assistant: HashMap<i32, bool>,
}

fn visible(result: Result<(), AppCommandError>) -> Result<bool, AppCommandError> {
    match result {
        Ok(()) => Ok(true),
        Err(error)
            if matches!(
                error.code,
                AppErrorCode::NotFound | AppErrorCode::PermissionDenied
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

impl<'a> WebVisibility<'a> {
    fn new(app: &'a AppState) -> Self {
        Self {
            app,
            runtime: GroupChatRuntime::for_web(app),
            folder: HashMap::new(),
            conversation: HashMap::new(),
            room: HashMap::new(),
            path: HashMap::new(),
            assistant: HashMap::new(),
        }
    }

    async fn allows(&mut self, row: &Candidate) -> Result<bool, AppCommandError> {
        if !row.valid_scope {
            return Ok(false);
        }
        if let Some(room) = &row.room_id {
            if !self.room_allowed(room).await? {
                return Ok(false);
            }
        }
        for cid in [row.parent_conversation_id, row.child_conversation_id]
            .into_iter()
            .flatten()
        {
            if !self.conversation_allowed(cid).await? {
                return Ok(false);
            }
        }
        for folder in [row.dispatch_folder_id, row.folder_id]
            .into_iter()
            .flatten()
        {
            if !self.folder_allowed(folder).await? {
                return Ok(false);
            }
        }
        if let Some(path) = &row.workspace_key {
            if !self.path_allowed(path).await? {
                return Ok(false);
            }
        }
        if let Some(assistant) = row.assistant_id {
            if !self.assistant_allowed(assistant).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn path_allowed(&mut self, path: &str) -> Result<bool, AppCommandError> {
        if let Some(allowed) = self.path.get(path) {
            return Ok(*allowed);
        }
        let allowed =
            match ensure_web_path_allowed(&self.app.db.conn, &self.app.data_dir, Path::new(path))
                .await
            {
                Ok(_) => true,
                Err(DbError::Validation(_) | DbError::Io(_)) => false,
                Err(error) => return Err(error.into()),
            };
        self.path.insert(path.to_owned(), allowed);
        Ok(allowed)
    }

    async fn folder_allowed(&mut self, id: i32) -> Result<bool, AppCommandError> {
        if let Some(allowed) = self.folder.get(&id) {
            return Ok(*allowed);
        }
        let mut allowed = false;
        if let Some(row) = folder::Entity::find_by_id(id)
            .one(&self.app.db.conn)
            .await
            .map_err(DbError::from)?
        {
            if row.deleted_at.is_none() && self.path_allowed(&row.path).await? {
                allowed = match row.parent_id {
                    Some(root) => folder::Entity::find_by_id(root)
                        .one(&self.app.db.conn)
                        .await
                        .map_err(DbError::from)?
                        .is_some_and(|row| {
                            row.deleted_at.is_none() && row.kind == folder::FolderKind::Regular
                        }),
                    None => true,
                };
            }
        }
        self.folder.insert(id, allowed);
        Ok(allowed)
    }

    async fn conversation_allowed(&mut self, id: i32) -> Result<bool, AppCommandError> {
        if let Some(allowed) = self.conversation.get(&id) {
            return Ok(*allowed);
        }
        let mut allowed = false;
        if let Some(row) = conversation::Entity::find_by_id(id)
            .one(&self.app.db.conn)
            .await
            .map_err(DbError::from)?
        {
            allowed = row.deleted_at.is_none()
                && self.folder_allowed(row.folder_id).await?
                && match row.origin_cwd.as_deref() {
                    Some(path) => self.path_allowed(path).await?,
                    None => true,
                }
                && match row.group_room_id.as_deref() {
                    Some(room) => self.room_allowed(room).await?,
                    None => true,
                }
                && visible(timeline::authorize_web_conversation(self.app, id).await)?;
        }
        self.conversation.insert(id, allowed);
        Ok(allowed)
    }

    async fn room_allowed(&mut self, id: &str) -> Result<bool, AppCommandError> {
        if let Some(allowed) = self.room.get(id) {
            return Ok(*allowed);
        }
        let mut allowed = false;
        if let Some(row) = group_chat_room_state::Entity::find_by_id(id.to_owned())
            .one(&self.app.db.conn)
            .await
            .map_err(DbError::from)?
        {
            if row.lifecycle == "active" && row.deleted_at.is_none() {
                allowed = match row.folder_id {
                    Some(folder) => self.folder_allowed(folder).await?,
                    None => true,
                } && visible(
                    timeline::authorized_room(&self.runtime, id)
                        .await
                        .map(|_| ()),
                )?;
            }
        }
        self.room.insert(id.to_owned(), allowed);
        Ok(allowed)
    }

    async fn assistant_allowed(&mut self, id: i32) -> Result<bool, AppCommandError> {
        if let Some(allowed) = self.assistant.get(&id) {
            return Ok(*allowed);
        }
        let mut allowed = false;
        if let Some(row) = personal_agent::Entity::find_by_id(id)
            .one(&self.app.db.conn)
            .await
            .map_err(DbError::from)?
        {
            let path = crate::personal_agent::workdir::workdir_of_bot(&self.app.data_dir, &row);
            allowed = row.deleted_at.is_none()
                && row.agent_type.is_some()
                && self.path_allowed(&path.to_string_lossy()).await?
                && match row.folder_id {
                    Some(folder) => self.folder_allowed(folder).await?,
                    None => true,
                };
        }
        self.assistant.insert(id, allowed);
        Ok(allowed)
    }
}

pub(crate) async fn list_observability(
    conn: &DatabaseConnection,
    broker: &DelegationBroker,
    web: Option<&AppState>,
    query: Option<DelegationObservabilityQuery>,
) -> Result<DelegationObservabilityPage, AppCommandError> {
    let query = query.unwrap_or_default();
    let limit = query.limit.unwrap_or(PAGE_SIZE).clamp(1, PAGE_SIZE);
    let offset = query.offset.unwrap_or_default();
    let since =
        (Utc::now() - Duration::days(HISTORY_DAYS)).to_rfc3339_opts(SecondsFormat::Millis, true);
    let mut visibility = web.map(WebVisibility::new);
    let mut page = DelegationObservabilityPage::default();
    let mut occupied = HashMap::<i32, u32>::new();
    let mut seen = HashSet::new();
    let mut after: Option<(bool, String, String, String)> = None;
    let mut history_seen = 0;
    let mut skip = offset;

    'scan: loop {
        let cursor = after.as_ref();
        let rows = Candidate::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            CANDIDATES.as_str(),
            [
                Value::from(since.as_str()),
                cursor.map(|cursor| cursor.0).into(),
                cursor.map(|cursor| cursor.1.as_str()).into(),
                cursor.map(|cursor| cursor.2.as_str()).into(),
                cursor.map(|cursor| cursor.3.as_str()).into(),
                (SQL_BATCH as i64).into(),
            ],
        ))
        .all(conn)
        .await
        .map_err(DbError::from)?;
        let last = rows.last().map(|row| {
            (
                row.prioritized,
                row.updated_at.clone(),
                row.kind.clone(),
                row.id.clone(),
            )
        });
        let mut authorized = Vec::with_capacity(rows.len());
        for row in rows {
            if !row.prioritized && (page.next_offset.is_some() || history_seen >= HISTORY_LIMIT) {
                break;
            }
            if row.private_run {
                continue;
            }
            if let Some(visibility) = &mut visibility {
                if !visibility.allows(&row).await? {
                    continue;
                }
            }
            // A task can move behind the cursor when it settles in another process.
            if seen.insert((row.kind == "todo_dispatch", row.id.clone())) {
                authorized.push(row);
            }
        }
        let running: Vec<_> = authorized
            .iter()
            .filter(|row| row.attempt_epoch > 0 && row.status == "running")
            .map(|row| (row.id.as_str(), row.attempt_epoch))
            .collect();
        let blocked = broker.observability_blocked(&running).await;
        for row in authorized {
            if row.occupies_slot {
                if let Some(parent) = row.parent_conversation_id {
                    let used = occupied.entry(parent).or_default();
                    *used = used.saturating_add(1);
                }
            }
            let status = row.status(blocked.contains(&row.id));
            if !page.summary.count(status) {
                if row.updated_at < since || history_seen >= HISTORY_LIMIT {
                    continue;
                }
                history_seen += 1;
            }
            if query.status.is_some_and(|filter| filter != status) {
                continue;
            }
            if skip > 0 {
                skip -= 1;
            } else if page.items.len() < limit as usize {
                page.items.push(row.into_item(status));
            } else {
                page.next_offset = Some(offset.saturating_add(limit));
            }
        }
        match last {
            Some(cursor)
                if cursor.0 || (page.next_offset.is_none() && history_seen < HISTORY_LIMIT) =>
            {
                after = Some(cursor)
            }
            _ => break 'scan,
        }
    }

    if page.items.iter().any(|row| row.kind != "todo_dispatch") {
        let limit = timeline_capacity(conn).await?;
        for item in &mut page.items {
            if item.kind != "todo_dispatch" {
                item.concurrency_used = item
                    .parent_conversation_id
                    .map(|id| occupied.get(&id).copied().unwrap_or(0));
                item.concurrency_limit = Some(limit);
            }
        }
    }
    Ok(page)
}

#[cfg(test)]
mod tests;
