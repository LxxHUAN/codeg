use super::*;
use crate::acp::delegation::types::FollowupKind;
use crate::db::service::app_metadata_service;

pub(in crate::acp::delegation) enum FollowupWindow {
    Clean,
    Existing {
        child_id: i32,
        folder_id: i32,
        session_id: String,
    },
    Handoff {
        child_id: i32,
        session_id: String,
        prompt: String,
    },
}

impl FollowupWindow {
    pub(super) fn source_child(&self) -> Option<i32> {
        match self {
            Self::Existing { child_id, .. } | Self::Handoff { child_id, .. } => Some(*child_id),
            Self::Clean => None,
        }
    }
}

pub(in crate::acp::delegation) struct Followup {
    pub source: task::Model,
    pub kind: FollowupKind,
    pub request_id: String,
    pub request_hash: String,
    pub window: FollowupWindow,
}

pub(super) async fn require_enabled(
    conn: &impl ConnectionTrait,
    followup: bool,
) -> Result<(), AppCommandError> {
    if app_metadata_service::get_value_conn(conn, "delegation.enabled")
        .await?
        .is_some_and(|value| value != "true")
    {
        return Err(AppCommandError::invalid_input("Delegation is disabled"));
    }
    if followup
        && app_metadata_service::get_value_conn(conn, "delegation_followup_tools")
            .await?
            .as_deref()
            != Some("true")
    {
        return Err(AppCommandError::invalid_input(
            "Delegation follow-up tools are disabled",
        ));
    }
    Ok(())
}

fn busy(message: &str) -> AppCommandError {
    AppCommandError::new(AppErrorCode::SessionBusy, message)
}

pub(super) async fn claim_child(
    tx: &DatabaseTransaction,
    child: i32,
    task_id: &str,
    epoch: i64,
) -> Result<(), AppCommandError> {
    if tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "SELECT 1 FROM delegation_workspace_lease WHERE holder_kind='foreground'
         AND released_at IS NULL AND holder_id LIKE ? LIMIT 1",
            [format!("conv:{child}:%").into()],
        ))
        .await
        .map_err(db_error)?
        .is_some()
    {
        return Err(busy("A foreground turn owns the child conversation"));
    }
    let result = tx
        .execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "INSERT INTO delegation_child_claim(child_conversation_id, task_id, attempt_epoch)
         VALUES(?, ?, ?) ON CONFLICT(child_conversation_id) DO NOTHING",
            [child.into(), task_id.into(), epoch.into()],
        ))
        .await
        .map_err(db_error)?;
    if result.rows_affected() != 1 {
        return Err(busy("Another delegation owns the child conversation"));
    }
    Ok(())
}

impl Followup {
    pub fn hash(kind: FollowupKind, source: &str, task: &str) -> String {
        let canonical = serde_json::json!([kind.relation(), source, task]).to_string();
        format!("{:x}", Sha256::digest(canonical.as_bytes()))
    }

    pub(super) async fn authorize(
        &self,
        tx: &DatabaseTransaction,
        req: &DelegationRequest,
        workspace: &Workspace,
        room: Option<&DelegationRoom>,
        parent_task_id: Option<&str>,
        auth_scope: &str,
    ) -> Result<(), AppCommandError> {
        let source = task::Entity::find_by_id(&self.source.task_id)
            .one(tx)
            .await
            .map_err(db_error)?
            .ok_or_else(|| AppCommandError::not_found("Delegation not found"))?;
        if source.parent_conversation_id != req.parent_conversation_id
            || source.attempt_epoch != self.source.attempt_epoch
            || source.parent_task_id.as_deref() != parent_task_id
            || source.auth_scope_json.as_deref() != Some(auth_scope)
            || DelegationRoom::from_row(&source).as_ref() != room
            || source.workspace_key.as_deref() != Some(workspace.key())
            || source.agent_type != req.agent_type.as_wire()
            || source.assistant_snapshot != self.source.assistant_snapshot
            || source.task_spec_json != self.source.task_spec_json
            || source.result_state == "legacy_missing"
        {
            return Err(AppCommandError::invalid_input(
                "The original delegation authorization, workspace or lineage changed",
            ));
        }
        if source.released_at.is_none() {
            return Err(busy("The source delegation has not released its child"));
        }
        match self.kind {
            FollowupKind::Continue if source.status == "completed" => {
                if source.child_turn_key.is_none()
                    || source.child_transcript_tip.is_none()
                    || source.child_transcript_tip != self.source.child_transcript_tip
                {
                    return Err(busy("The source child turn cannot be verified"));
                }
                let newer = tx
                    .query_one_raw(Statement::from_sql_and_values(
                        DbBackend::Sqlite,
                        "SELECT 1 FROM delegation_task WHERE child_conversation_id=? AND task_id<>?
                     AND (released_at IS NULL OR started_at > ?) LIMIT 1",
                        [
                            source.child_conversation_id.into(),
                            source.task_id.into(),
                            source.finished_at.into(),
                        ],
                    ))
                    .await
                    .map_err(db_error)?;
                if newer.is_some() {
                    return Err(busy("The child conversation has another turn"));
                }
            }
            FollowupKind::Retry if source.status == "failed" => {
                match source.error_code.as_deref() {
                    Some("child_refusal" | "child_max_tokens") => {}
                    Some("child_auth_required") => {
                        if !verified_auth_recovery(tx, &source).await? {
                            return Err(AppCommandError::invalid_input(
                                "Authentication recovery has not been verified",
                            ));
                        }
                    }
                    _ => {
                        return Err(AppCommandError::invalid_input(
                            "This failure is not retryable",
                        ))
                    }
                }
                let charged = tx.execute_raw(Statement::from_sql_and_values(DbBackend::Sqlite,
                    "UPDATE delegation_task SET retry_hops=retry_hops+1, retry_hops_used=retry_hops+1
                     WHERE task_id=? AND root_task_id=task_id AND retry_hops<2",
                    [source.root_task_id.into()])).await.map_err(db_error)?;
                if charged.rows_affected() != 1 {
                    return Err(AppCommandError::invalid_input(
                        "The root delegation retry budget is exhausted",
                    ));
                }
            }
            _ => {
                return Err(AppCommandError::invalid_input(
                    "The task state does not allow this follow-up",
                ))
            }
        }
        Ok(())
    }
}

// Correlated to the source task (alias `t`). Recovery must use the same launch
// options and follow both the last matching failure and the last credential change.
pub const AUTH_RECOVERY_PROOF: &str = "EXISTS (
         WITH observations AS (
           SELECT attempt.status, attempt.error_code, attempt.started_at, attempt.finished_at
             FROM delegation_task attempt
            WHERE attempt.parent_conversation_id = t.parent_conversation_id
              AND attempt.agent_type = t.agent_type AND attempt.workspace_key IS t.workspace_key
              AND attempt.assistant_snapshot IS t.assistant_snapshot AND attempt.auth_scope_json IS t.auth_scope_json
              AND CASE WHEN json_valid(attempt.task_spec_json) THEN json_extract(attempt.task_spec_json, '$.launch_options') END
                  = CASE WHEN json_valid(t.task_spec_json) THEN json_extract(t.task_spec_json, '$.launch_options') END
              AND julianday(attempt.finished_at) >= julianday(t.finished_at)
         ), credential_change AS (
           SELECT MAX(MAX(COALESCE(julianday(s.updated_at),0), COALESCE(julianday(p.updated_at),0))) AS stamp
             FROM agent_setting s LEFT JOIN model_provider p ON p.id=s.model_provider_id
            WHERE s.agent_type = t.agent_type
         )
         SELECT 1 FROM observations o WHERE o.status='completed'
          AND julianday(o.started_at) > COALESCE((SELECT stamp FROM credential_change),0)
          AND julianday(o.started_at) > (SELECT MAX(julianday(finished_at))
              FROM observations WHERE status='failed' AND error_code='child_auth_required')
       )";

async fn verified_auth_recovery(
    tx: &DatabaseTransaction,
    source: &task::Model,
) -> Result<bool, AppCommandError> {
    let proof = tx.query_one_raw(Statement::from_sql_and_values(DbBackend::Sqlite,
        format!("SELECT 1 FROM delegation_task t WHERE t.task_id = ? AND {AUTH_RECOVERY_PROOF}"),
        [source.task_id.as_str().into()])).await.map_err(db_error)?;
    Ok(proof.is_some())
}

impl DelegationLedger {
    pub(in crate::acp::delegation) async fn check_child_available(
        &self,
        child: i32,
    ) -> Result<(), AppCommandError> {
        if self
            .conn
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Sqlite,
                "SELECT 1 FROM delegation_child_claim WHERE child_conversation_id=?",
                [child.into()],
            ))
            .await
            .map_err(db_error)?
            .is_some()
        {
            return Err(busy("A delegation has reserved this child conversation"));
        }
        Ok(())
    }
    pub(in crate::acp::delegation) async fn require_followup(&self) -> Result<(), AppCommandError> {
        require_enabled(&self.conn, true).await
    }

    pub(in crate::acp::delegation) async fn replay_followup(
        &self,
        parent: &ParentTurn,
        request_id: &str,
        hash: &str,
    ) -> Result<Option<task::Model>, AppCommandError> {
        let (room, parent_task) = self
            .parent_scope(&self.conn, parent.conversation_id, parent.room.as_ref())
            .await?;
        let row = task::Entity::find()
            .filter(task::Column::ParentConversationId.eq(parent.conversation_id))
            .filter(task::Column::RequestId.eq(request_id))
            .one(&self.conn)
            .await
            .map_err(db_error)?;
        if let Some(row) = &row {
            if DelegationRoom::from_row(row) != room
                || row.request_hash.as_deref() != Some(hash)
                || row.parent_task_id.as_deref() != parent_task.as_ref().map(|p| p.task_id.as_str())
            {
                return Err(AppCommandError::new(
                    AppErrorCode::IdempotencyConflict,
                    "This request ID belongs to a different delegation",
                ));
            }
        }
        Ok(row)
    }

    async fn transcript(
        &self,
        child: i32,
        expected_result: Option<(&str, i64, i64)>,
    ) -> Result<(String, String, Option<crate::models::SessionStats>), AppCommandError> {
        let row = conversation::Entity::find_by_id(child)
            .filter(conversation::Column::DeletedAt.is_null())
            .one(&self.conn)
            .await
            .map_err(db_error)?
            .ok_or_else(|| busy("The child conversation is unavailable"))?;
        let agent = AgentType::from_wire(&row.agent_type)
            .ok_or_else(|| busy("The child agent is unavailable"))?;
        let session = row
            .external_id
            .ok_or_else(|| busy("The child session is unavailable"))?;
        // The ordinary folder view may repair a stale external ID. Here only
        // the exact native session is valid, and reading must never rebind it.
        let detail = crate::commands::conversations::get_conversation_core(
            &self.conn,
            agent,
            session.clone(),
        )
        .await?;
        if detail.summary.id != session {
            return Err(busy("The native child session was replaced"));
        }
        let last = detail
            .turns
            .last()
            .ok_or_else(|| busy("The child transcript has no recorded turns"))?;
        if !matches!(last.role, crate::models::TurnRole::Assistant) {
            return Err(busy(
                "The latest transcript turn is not a completed assistant turn",
            ));
        }
        if let Some((result, started_ms, finished_ms)) = expected_result {
            // Identical assistant text can occur in consecutive turns. Require
            // the native user/assistant pair to fall inside this attempt as well.
            let native_start = detail
                .turns
                .iter()
                .rev()
                .find(|turn| matches!(turn.role, crate::models::TurnRole::User))
                .map(|turn| turn.timestamp.timestamp_millis());
            let native_end = last
                .completed_at
                .unwrap_or(last.timestamp)
                .timestamp_millis();
            if !native_start.is_some_and(|time| time >= started_ms && time <= native_end)
                || native_end > finished_ms
            {
                return Err(busy(
                    "The native turn does not match the completed delegation attempt",
                ));
            }
            let text = last
                .blocks
                .iter()
                .filter_map(|block| match block {
                    crate::models::ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("");
            if result.trim().is_empty() || text.trim() != result.trim() {
                return Err(busy(
                    "The child transcript does not yet contain the completed result",
                ));
            }
        }
        let identity = serde_json::to_vec(&(
            &session,
            detail.turns.len(),
            &last.id,
            &last.agent_message_id,
            last.timestamp,
            &last.blocks,
        ))
        .map_err(|_| busy("The child transcript cannot be verified"))?;
        Ok((
            session,
            format!("{:x}", Sha256::digest(identity)),
            detail.session_stats,
        ))
    }

    pub(in crate::acp::delegation) async fn capture_transcript_tip(
        &self,
        row: &task::Model,
        result: &str,
    ) {
        if row.status != "completed"
            || row.agent_type != AgentType::Codex.as_wire()
            || row.child_transcript_tip.is_some()
            || row.released_at.is_some()
            || result.trim().is_empty()
            || row.result_text.as_deref() != Some(super::cap_completed_text(result).as_str())
        {
            return;
        }
        let (Some(child), Some(turn), Some(started), Some(finished)) = (
            row.child_conversation_id,
            &row.child_turn_key,
            &row.started_at,
            &row.finished_at,
        ) else {
            return;
        };
        let (Ok(started), Ok(finished)) = (
            chrono::DateTime::parse_from_rfc3339(started),
            chrono::DateTime::parse_from_rfc3339(finished),
        ) else {
            return;
        };
        let eligible = conversation::Entity::find_by_id(child)
            .filter(conversation::Column::DeletedAt.is_null())
            .filter(conversation::Column::ExternalId.is_not_null())
            .one(&self.conn)
            .await;
        if !matches!(eligible, Ok(Some(_))) {
            return;
        }
        // Native writers can flush at process exit. Retain the workspace and
        // child claim during this bounded readback, with no SQLite writer held.
        let read = async {
            loop {
                if let Ok((session, tip, _)) = self
                    .transcript(
                        child,
                        Some((
                            result,
                            started.timestamp_millis(),
                            finished.timestamp_millis(),
                        )),
                    )
                    .await
                {
                    return (session, tip);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        let Ok((session, tip)) = tokio::time::timeout(Duration::from_secs(3), read).await else {
            return;
        };
        if let Err(error) = self.conn.execute_raw(Statement::from_sql_and_values(DbBackend::Sqlite,
            "UPDATE delegation_task SET child_transcript_tip=? WHERE task_id=? AND attempt_epoch=? AND child_turn_key=?
             AND status='completed' AND child_conversation_id=? AND child_transcript_tip IS NULL AND released_at IS NULL
             AND EXISTS(SELECT 1 FROM conversation WHERE id=? AND external_id=? AND deleted_at IS NULL)
             AND NOT EXISTS(SELECT 1 FROM delegation_task old WHERE old.child_conversation_id=? AND old.task_id<>?
               AND old.child_transcript_tip=?)",
            [tip.clone().into(), row.task_id.as_str().into(), row.attempt_epoch.into(), turn.as_str().into(), child.into(),
             child.into(), session.into(), child.into(), row.task_id.as_str().into(), tip.into()])).await {
            tracing::warn!(target: "codeg_lib::acp::delegation::ledger::followup", %error, task_id=%row.task_id, "Unable to record child transcript");
        }
    }

    pub(in crate::acp::delegation) async fn continuation_window(
        &self,
        row: &task::Model,
        prompt: &str,
    ) -> Result<FollowupWindow, AppCommandError> {
        let child = row
            .child_conversation_id
            .ok_or_else(|| busy("Missing original child conversation"))?;
        let (native_session, tip, stats) = self.transcript(child, None).await?;
        if Some(&tip) != row.child_transcript_tip.as_ref() {
            return Err(busy(
                "The latest child turn differs from the referenced turn",
            ));
        }
        let (used, max) = stats
            .and_then(|stats| {
                stats
                    .context_window_used_tokens
                    .zip(stats.context_window_max_tokens)
            })
            .filter(|(_, max)| *max > 0)
            .ok_or_else(|| busy("The remaining child context budget is unknown"))?;
        let c = conversation::Entity::find_by_id(child)
            .filter(conversation::Column::DeletedAt.is_null())
            .one(&self.conn)
            .await
            .map_err(db_error)?
            .ok_or_else(|| busy("The child conversation is unavailable"))?;
        if c.agent_type != row.agent_type
            || c.external_id.as_deref() != Some(&native_session)
            || c.parent_id != Some(row.parent_conversation_id)
            || c.kind != conversation::ConversationKind::Delegate
        {
            return Err(busy("The child conversation changed ownership"));
        }
        let folder = crate::db::service::folder_service::get_folder_by_id(&self.conn, c.folder_id)
            .await?
            .ok_or_else(|| busy("The child workspace no longer exists"))?;
        let workspace = Workspace::resolve(folder.path.into(), None).await?;
        if row.workspace_key.as_deref() != Some(workspace.key()) {
            return Err(busy("The child workspace changed"));
        }
        let brief = row
            .assistant_snapshot
            .as_deref()
            .and_then(|raw| serde_json::from_str::<DelegationAssistant>(raw).ok())
            .and_then(|a| {
                crate::acp::agent_mentions::render_assistant_brief(&a.name, &a.instructions)
            });
        let source = format!(
            "Prior task {} (child {}, turn {}) reported:\n",
            row.task_id,
            child,
            row.child_turn_key.as_deref().unwrap_or("")
        );
        // Codex refuses a second client's native session/load with session_busy.
        // A fresh-window handoff must verify the source under the same lock.
        if c.agent_type != AgentType::Codex.as_wire() {
            return Err(busy(
                "The adapter cannot verify exclusive native child-session ownership",
            ));
        }
        let session_id = c
            .external_id
            .ok_or_else(|| busy("The original external session is unavailable"))?;
        if let Some(prompt) = handoff_prompt(
            used,
            max,
            prompt,
            &source,
            row.result_text.as_deref().unwrap_or_default(),
            brief.as_ref().map_or(0, String::len),
        )? {
            return Ok(FollowupWindow::Handoff {
                child_id: child,
                session_id,
                prompt,
            });
        }
        Ok(FollowupWindow::Existing {
            child_id: child,
            folder_id: c.folder_id,
            session_id,
        })
    }
}

/// Count incoming UTF-8 bytes as a conservative token bound. Keep room for
/// the assistant brief and a reply, including in a newly opened window.
fn handoff_prompt(
    used: u64,
    max: u64,
    task: &str,
    header: &str,
    result: &str,
    brief_bytes: usize,
) -> Result<Option<String>, AppCommandError> {
    let reserved = (task.len() as u64)
        .saturating_add(brief_bytes as u64)
        .saturating_add(1024);
    if used.saturating_add(reserved) < max {
        return Ok(None);
    }
    let label = "\n\nCurrent task:\n";
    let room = max
        .saturating_sub(reserved)
        .saturating_sub((header.len() + label.len()) as u64)
        .min(2048) as usize;
    if room < 4 {
        return Err(AppCommandError::invalid_input(
            "The task exceeds a fresh context window",
        ));
    }
    let mut end = room.min(result.len());
    while !result.is_char_boundary(end) {
        end -= 1;
    }
    Ok(Some(format!("{header}{}{label}{task}", &result[..end])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn delegation_auth_retry_requires_current_success_with_original_launch_options() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let tx = workspace_lease::begin_write(&db.conn).await.unwrap();
        for (id, status, error, minute, options) in [
            ("original", "failed", Some("child_auth_required"), 1, "a"),
            ("other", "completed", None, 2, "b"),
            ("recovered", "completed", None, 3, "a"),
            ("revoked", "failed", Some("child_auth_required"), 4, "a"),
            ("renewed", "completed", None, 5, "a"),
        ] {
            let at = format!("2026-03-01T10:{minute:02}:01Z");
            let spec = serde_json::json!({"launch_options":[options,{}]}).to_string();
            tx.execute_raw(Statement::from_sql_and_values(DbBackend::Sqlite,
                "INSERT INTO delegation_task(task_id,parent_conversation_id,parent_turn_key,agent_type,
                 root_task_id,status,error_code,started_at,finished_at,created_at,updated_at,task_spec_json)
                 VALUES(?,1,'turn','codex',?,?,?,?,?,'now','now',?)",
                [id.into(), id.into(), status.into(), error.into(), at.clone().into(), at.into(), spec.into()])).await.unwrap();
            let source = task::Entity::find_by_id("original")
                .one(&tx)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                verified_auth_recovery(&tx, &source).await.unwrap(),
                matches!(id, "recovered" | "renewed"),
                "{id}"
            );
        }
        tx.execute_raw(Statement::from_string(DbBackend::Sqlite,
            "INSERT INTO agent_setting(agent_type, registry_id, enabled, sort_order, created_at, updated_at)
             VALUES('codex', 'codex', 1, 0, '2026-03-01T10:06:00Z', '2026-03-01T10:06:00Z')
             ON CONFLICT(agent_type) DO UPDATE SET updated_at=excluded.updated_at")).await.unwrap();
        let source = task::Entity::find_by_id("original")
            .one(&tx)
            .await
            .unwrap()
            .unwrap();
        assert!(!verified_auth_recovery(&tx, &source).await.unwrap());
    }

    #[tokio::test]
    async fn delegation_followup_child_claim_survives_terminal_until_release() {
        let db = crate::db::test_helpers::fresh_in_memory_db().await;
        let dir = tempfile::tempdir().unwrap();
        let ledger = DelegationLedger::new(db.conn.clone(), dir.path().to_owned());
        for id in ["first", "second"] {
            db.conn.execute_raw(Statement::from_sql_and_values(DbBackend::Sqlite,
                "INSERT INTO delegation_task(task_id,parent_conversation_id,parent_turn_key,agent_type,
                 root_task_id,status,created_at,updated_at) VALUES(?,1,'turn','codex',?,'reserved','now','now')",
                [id.into(), id.into()])).await.unwrap();
        }
        let tx = workspace_lease::begin_write(&db.conn).await.unwrap();
        claim_child(&tx, 44, "first", 1).await.unwrap();
        tx.commit().await.unwrap();
        assert!(ledger.check_child_available(44).await.is_err());
        let tx = workspace_lease::begin_write(&db.conn).await.unwrap();
        let error = claim_child(&tx, 44, "second", 1).await.unwrap_err();
        assert_eq!(error.code, AppErrorCode::SessionBusy);
        tx.rollback().await.unwrap();
        ledger
            .finish("first", 1, &Terminal::canceled("stopped", Some(44)))
            .await
            .unwrap();
        assert!(ledger.check_child_available(44).await.is_err());
        assert!(!ledger.release("first", 2).await.unwrap());
        assert!(ledger.check_child_available(44).await.is_err());
        assert!(ledger.release("first", 1).await.unwrap());
        ledger.check_child_available(44).await.unwrap();
        let tx = workspace_lease::begin_write(&db.conn).await.unwrap();
        claim_child(&tx, 44, "second", 1).await.unwrap();
        tx.commit().await.unwrap();
    }

    #[test]
    fn delegation_followup_handoff_is_bounded_and_only_used_over_budget() {
        assert!(handoff_prompt(0, 4096, "task", "prior\n", "hello", 64)
            .unwrap()
            .is_none());
        let summary = "核对".repeat(4096);
        let prompt = handoff_prompt(3999, 4096, "task", "prior\n", &summary, 64)
            .unwrap()
            .unwrap();
        assert!(prompt.len() <= 2048 + "prior\n\n\nCurrent task:\ntask".len());
        assert!(prompt.starts_with("prior\n核对"));
        assert!(prompt.ends_with("\n\nCurrent task:\ntask"));
        assert!(handoff_prompt(0, 1024, "too long", "prior", "data", 80).is_err());
    }
}
