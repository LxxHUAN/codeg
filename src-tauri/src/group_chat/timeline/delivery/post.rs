use std::borrow::Cow;

use crate::acp::delegation::transport::GroupChatPostInput;

use super::*;

const GRANT_PREFIX: &str = "CODEG_GROUP_POST_";
const MAX_BODY_BYTES: usize = 64 * 1024;

/// A native adapter can split an echoed grant anywhere across text deltas.
/// Keep only prefix/counter state, never any part of the bearer itself.
#[derive(Debug, Default)]
pub(crate) struct GrantDeltaRedactor {
    matched: usize,
    hex_remaining: usize,
}

impl GrantDeltaRedactor {
    pub(crate) fn redact(&mut self, text: &mut String) {
        let mut display = String::new();
        let mut keep_from = 0;
        let prefix = GRANT_PREFIX.as_bytes();
        for (at, byte) in text.bytes().enumerate() {
            if self.hex_remaining != 0 {
                if byte.is_ascii_hexdigit() {
                    self.hex_remaining -= 1;
                    keep_from = at + 1;
                    continue;
                }
                self.hex_remaining = 0;
            }
            if byte != prefix[self.matched] {
                self.matched = usize::from(byte == prefix[0]);
                continue;
            }
            self.matched += 1;
            if self.matched == prefix.len() {
                let from = (at + 1).saturating_sub(prefix.len()).max(keep_from);
                display.push_str(&text[keep_from..from]);
                display.push_str("[redacted]");
                self.matched = 0;
                self.hex_remaining = 64;
                keep_from = at + 1;
            }
        }
        if keep_from != 0 {
            display.push_str(&text[keep_from..]);
            *text = display;
        }
    }
}

#[cfg(test)]
#[test]
fn group_chat_grant_stream_scrubs_every_split() {
    let grant = format!("{GRANT_PREFIX}{}", "ab".repeat(32));
    for at in 0..=grant.len() {
        let mut stream = GrantDeltaRedactor::default();
        let mut left = format!("进度：{}", &grant[..at]);
        let mut right = format!("{} 已完成", &grant[at..]);
        stream.redact(&mut left);
        stream.redact(&mut right);
        assert!(left.starts_with("进度："));
        assert!(right.ends_with(" 已完成"));
        assert!(!format!("{left}{right}").contains("abab"));
    }
}

/// Native tools may echo part of their prompt or arguments into the transcript.
pub(crate) fn redact_turn_grants(text: &str) -> Cow<'_, str> {
    let Some((first, mut rest)) = text.split_once(GRANT_PREFIX) else {
        return Cow::Borrowed(text);
    };
    let mut redacted = String::from(first);
    loop {
        let digits = rest
            .bytes()
            .take(64)
            .take_while(u8::is_ascii_hexdigit)
            .count();
        redacted.push_str("[redacted]");
        rest = &rest[digits..];
        match rest.split_once(GRANT_PREFIX) {
            Some((part, next)) => {
                redacted.push_str(part);
                rest = next;
            }
            None => {
                redacted.push_str(rest);
                return Cow::Owned(redacted);
            }
        }
    }
}

fn denied() -> AppCommandError {
    AppCommandError::new(
        AppErrorCode::PermissionDenied,
        "This turn cannot post to the room",
    )
}

fn new_grant() -> String {
    format!("{GRANT_PREFIX}{}", crate::cli_run::hello::random_hex(32))
}

fn append_grant(suffix: &mut Vec<PromptInputBlock>, secret: &str) {
    append_group_chat_context(suffix, &format!(
        "If group_chat_post is available, use it for room updates during this turn. Use a stable postId for retries. Pass _turnGrant={secret} only in that tool's private _turnGrant argument. Keep this credential out of messages, files, and other tools."
    ));
}

fn redact(text: &mut String) {
    if let Cow::Owned(display) = redact_turn_grants(text) {
        *text = display;
    }
}

pub(crate) fn redact_grant_values(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(text) => redact(text),
        serde_json::Value::Array(values) => values.iter_mut().for_each(redact_grant_values),
        serde_json::Value::Object(object) => {
            object.remove("_turnGrant");
            object.retain(|key, _| !key.contains(GRANT_PREFIX));
            object.values_mut().for_each(redact_grant_values);
        }
        _ => (),
    }
}

/// Redact native tool arguments and agent echoes before showing a cold
/// transcript. Leave the original transcript and binary image payloads alone.
pub(crate) fn redact_grant_turns(turns: &mut [crate::models::MessageTurn]) {
    use crate::models::ContentBlock;
    for block in turns.iter_mut().flat_map(|turn| &mut turn.blocks) {
        match block {
            ContentBlock::Text { text }
            | ContentBlock::Thinking { text }
            | ContentBlock::TurnError { message: text } => redact(text),
            ContentBlock::ToolUse {
                input_preview,
                tool_name,
                meta,
                ..
            } => {
                redact(tool_name);
                input_preview.iter_mut().for_each(redact);
                meta.iter_mut().for_each(redact_grant_values);
            }
            ContentBlock::ToolResult {
                output_preview,
                agent_stats,
                ..
            } => {
                output_preview.iter_mut().for_each(redact);
                if let Some(stats) = agent_stats {
                    stats.recovered_result.iter_mut().for_each(redact);
                    for call in &mut stats.tool_calls {
                        redact(&mut call.tool_name);
                        call.input_preview.iter_mut().for_each(redact);
                        call.output_preview.iter_mut().for_each(redact);
                    }
                    for entry in &mut stats.timeline {
                        entry.text.iter_mut().for_each(redact);
                    }
                }
            }
            ContentBlock::ImageGeneration { revised_prompt, .. } => {
                revised_prompt.iter_mut().for_each(redact);
            }
            ContentBlock::Image { uri, .. } => uri.iter_mut().for_each(redact),
        }
    }
}

impl DeliveryHook {
    /// The caller holds the reserved attempt's write fence. Only the per-prompt
    /// internal frame carries the bearer secret. Persist the verifier with the
    /// same attempt and never serve the secret back to a connection.
    pub(super) async fn grant_post(
        &self,
        tx: &DatabaseTransaction,
        suffix: &mut Vec<PromptInputBlock>,
    ) -> Result<(), AppCommandError> {
        if !self.preview_allowed || session_read_blocked(tx, self.binding.conversation_id).await? {
            return Ok(());
        }
        let secret = new_grant();
        let updated = tx
            .execute(sql(
                "UPDATE room_delivery_receipt SET turn_grant_hash=?, turn_granted_at=?
             WHERE receipt_id=? AND attempt_epoch=? AND status='reserved' AND turn_key=?
               AND turn_grant_hash IS NULL AND EXISTS (
                 SELECT 1 FROM room_run r WHERE r.room_id=room_delivery_receipt.room_id
                 AND r.run_id=room_delivery_receipt.run_id AND r.state='active'
                 AND r.blind_state IN ('off','published'))",
                [
                    Sha256::digest(secret.as_bytes()).to_vec().into(),
                    now().into(),
                    self.id.as_str().into(),
                    self.attempt.into(),
                    self.turn_key.as_str().into(),
                ],
            ))
            .await
            .map_err(db)?;
        if updated.rows_affected() == 1 {
            append_grant(suffix, &secret);
        }
        Ok(())
    }

    /// The manager resolves this hook from the authenticated live turn. This
    /// check also fences other Codeg processes that can stop or rebind the room.
    async fn live_post_grant(
        &self,
        conn: &impl ConnectionTrait,
        proof_hash: Option<Vec<u8>>,
    ) -> Result<bool, AppCommandError> {
        if self.posts_closed.load(Ordering::Acquire) || !self.preview_allowed {
            return Ok(false);
        }
        let valid = conn.query_one(sql(
            "SELECT 1 FROM room_delivery_receipt d
             JOIN group_chat_room_state s ON s.room_id=d.room_id AND s.binding_rev=d.binding_rev
             JOIN room_run r ON r.room_id=d.room_id AND r.run_id=d.run_id
             JOIN room_member_session b ON b.binding_id=d.binding_id AND b.session_epoch=d.session_epoch
               AND b.room_id=d.room_id AND b.member_id=d.target_member_id
             JOIN conversation c ON c.id=b.conversation_id AND c.group_room_id=d.room_id
             JOIN delegation_workspace_lease l ON l.lease_id=d.lease_ref AND l.fence=d.lease_fence
             WHERE d.receipt_id=? AND d.attempt_epoch=? AND d.room_id=? AND d.run_id=?
               AND d.target_member_id=? AND d.binding_id=? AND d.binding_rev=? AND d.session_epoch=?
               AND b.conversation_id=? AND d.turn_key=? AND r.generation=?
               AND d.lease_ref=? AND d.lease_fence=?
               AND s.lifecycle='active' AND r.state='active' AND r.blind_state IN ('off','published')
               AND d.status IN ('sending','running') AND b.ownership='owned' AND b.retired_at IS NULL
               AND c.deleted_at IS NULL AND l.owner_instance=d.owner_instance
               AND l.holder_kind='foreground' AND l.released_at IS NULL
               AND d.turn_granted_at IS NOT NULL AND d.turn_grant_hash IS NOT NULL
               AND (? IS NULL OR d.turn_grant_hash=?)",
            [self.id.as_str().into(), self.attempt.into(), self.room_id.as_str().into(),
             self.run_id.as_str().into(), self.binding.member_id.as_str().into(),
             self.binding.binding_id.as_str().into(), self.binding_rev.into(),
             self.binding.session_epoch.into(), self.binding.conversation_id.into(),
             self.turn_key.as_str().into(), self.generation.into(), self.lease_ref.into(),
             self.lease_fence.into(), proof_hash.clone().into(), proof_hash.into()],
        )).await.map_err(db)?.is_some();
        Ok(valid && !session_read_blocked(conn, self.binding.conversation_id).await?)
    }

    pub(crate) async fn post_capability(&self) -> Result<bool, AppCommandError> {
        self.live_post_grant(&self.runtime.conn, None).await
    }

    pub(crate) async fn mention_capability(&self) -> Result<bool, AppCommandError> {
        mention_capability(&self.runtime.conn, &self.id).await
    }

    pub(crate) async fn post(
        &self,
        input: GroupChatPostInput,
    ) -> Result<serde_json::Value, AppCommandError> {
        PostTurn::Delivery(self).post(input).await
    }
}

/// A broker-owned turn posts for its reserved room member. The receipt is
/// authorization only; it never gets scheduled as another member delivery.
pub(crate) struct DelegationPostGrant {
    conn: DatabaseConnection,
    emitter: EventEmitter,
    pub(crate) task_id: String,
    attempt: i64,
    room_id: String,
    run_id: String,
    member_id: String,
    binding_rev: i64,
    /// A PR-06 retry or continuation does not receive a fresh mention grant.
    fresh_turn: bool,
}

impl std::fmt::Debug for DelegationPostGrant {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("DelegationPostGrant")
            .field("task_id", &self.task_id)
            .field("attempt", &self.attempt)
            .finish_non_exhaustive()
    }
}

impl DelegationPostGrant {
    pub(crate) fn emitter(&self) -> &EventEmitter {
        &self.emitter
    }

    pub(crate) async fn prepare(
        conn: &DatabaseConnection,
        emitter: EventEmitter,
        task: &delegation_task::Model,
    ) -> Result<Option<Arc<Self>>, AppCommandError> {
        let (Some(room_id), Some(run_id)) = (&task.room_id, &task.run_id) else {
            return Ok(None);
        };
        let scope = task.auth_scope_json.as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
        let Some(member_id) = scope.as_ref().and_then(|scope| scope["member_id"].as_str()) else {
            return Ok(None);
        };
        let room = authority::room(conn, room_id).await?;
        let run = load_run(conn, room_id, run_id).await?;
        if !room.members.iter().any(|m| m.id == member_id && m.agent_type == task.agent_type)
            || delegation_origin(conn, &room, &run, task.parent_conversation_id).await?.is_none()
        {
            return Ok(None);
        }
        Ok(Some(Arc::new(Self {
            conn: conn.clone(),
            emitter,
            task_id: task.task_id.clone(),
            attempt: task.attempt_epoch,
            room_id: room_id.clone(),
            run_id: run_id.clone(),
            member_id: member_id.to_owned(),
            binding_rev: room.binding_rev,
            fresh_turn: task.attempt_epoch == 1 && task.previous_task_id.is_none() && task.retry_of.is_none(),
        })))
    }

    pub(crate) async fn grant_post(
        &self,
        child_id: i32,
        turn_key: &str,
        suffix: &mut Vec<PromptInputBlock>,
    ) -> Result<bool, AppCommandError> {
        let tx = room_run::begin_write(&self.conn, &self.room_id).await?;
        let secret = new_grant();
        let receipt_id = delegation_post_receipt_id(&self.task_id, self.attempt);
        let inserted = !session_read_blocked(&tx, child_id).await?
            && tx.execute(sql(
                "INSERT INTO room_delivery_receipt
                    (receipt_id, room_id, run_id, round_no, target_member_id, request_id, request_hash,
                     origin, status, binding_rev, turn_key, attempt_epoch, owner_instance,
                     turn_grant_hash, turn_granted_at, created_at, updated_at)
                 SELECT ?, t.room_id, t.run_id, r.round_no, ?, ?,
                    COALESCE((SELECT lead.request_hash FROM room_delivery_receipt lead
                        WHERE lead.room_id=t.room_id AND lead.run_id=t.run_id AND lead.origin='lead'
                        LIMIT 1), ?),
                    'delegation', 'running', s.binding_rev, t.child_turn_key, t.attempt_epoch,
                    t.owner_instance, ?, ?, ?, ?
                 FROM delegation_task t
                 JOIN group_chat_room_state s ON s.room_id=t.room_id
                 JOIN room_run r ON r.room_id=t.room_id AND r.run_id=t.run_id AND r.generation=t.generation
                 WHERE t.task_id=? AND t.attempt_epoch=? AND t.child_conversation_id=?
                    AND t.child_turn_key=? AND t.status='running' AND t.stop_reason IS NULL
                    AND t.owner_instance IS NOT NULL
                    AND s.binding_rev=? AND s.lifecycle='active' AND r.state='active'
                    AND json_extract(s.config_json, '$.mode')='group'
                    AND r.blind_state IN ('off','published')
                 ON CONFLICT(receipt_id) DO NOTHING",
                [receipt_id.as_str().into(), self.member_id.as_str().into(), receipt_id.as_str().into(),
                 self.task_id.as_str().into(), Sha256::digest(secret.as_bytes()).to_vec().into(),
                 now().into(), now().into(), now().into(), self.task_id.as_str().into(),
                 self.attempt.into(), child_id.into(), turn_key.into(), self.binding_rev.into()],
            )).await.map_err(db)?.rows_affected() == 1;
        tx.commit().await.map_err(db)?;
        if inserted {
            append_grant(suffix, &secret);
        }
        Ok(inserted)
    }

    async fn live_post_grant(
        &self,
        conn: &impl ConnectionTrait,
        child_id: i32,
        turn_key: &str,
        proof_hash: Option<Vec<u8>>,
    ) -> Result<bool, AppCommandError> {
        let valid = conn.query_one(sql(
            "SELECT 1 FROM room_delivery_receipt d
             JOIN delegation_task t ON t.task_id=? AND t.attempt_epoch=d.attempt_epoch
                AND t.room_id=d.room_id AND t.run_id=d.run_id AND t.child_turn_key=d.turn_key
                AND t.owner_instance=d.owner_instance
             JOIN group_chat_room_state s ON s.room_id=d.room_id AND s.binding_rev=d.binding_rev
             JOIN room_run r ON r.room_id=d.room_id AND r.run_id=d.run_id AND r.generation=t.generation
             JOIN conversation c ON c.id=t.child_conversation_id AND c.deleted_at IS NULL
             WHERE d.receipt_id=? AND d.origin='delegation' AND d.status='running'
                AND d.target_member_id=?
                AND d.turn_key=? AND c.id=? AND t.status='running' AND t.stop_reason IS NULL
                AND s.lifecycle='active' AND r.state='active' AND r.blind_state IN ('off','published')
                AND json_extract(s.config_json, '$.mode')='group'
                AND d.turn_grant_hash IS NOT NULL AND (? IS NULL OR d.turn_grant_hash=?)",
            [self.task_id.as_str().into(), delegation_post_receipt_id(&self.task_id, self.attempt).into(),
             self.member_id.as_str().into(), turn_key.into(), child_id.into(), proof_hash.clone().into(), proof_hash.into()],
        )).await.map_err(db)?.is_some();
        Ok(valid && !session_read_blocked(conn, child_id).await?)
    }

    pub(crate) async fn post_capability(&self, child_id: i32, turn_key: &str) -> Result<bool, AppCommandError> {
        self.live_post_grant(&self.conn, child_id, turn_key, None).await
    }

    pub(crate) async fn revoke(&self, child_id: i32, turn_key: &str) -> Result<(), AppCommandError> {
        let tx = room_run::begin_write(&self.conn, &self.room_id).await?;
        tx.execute(sql(
            "UPDATE room_delivery_receipt SET turn_grant_hash=NULL
             WHERE receipt_id=? AND origin='delegation' AND attempt_epoch=? AND turn_key=?
               AND EXISTS (SELECT 1 FROM delegation_task t WHERE t.task_id=?
                 AND t.attempt_epoch=room_delivery_receipt.attempt_epoch
                 AND t.child_turn_key=room_delivery_receipt.turn_key AND t.child_conversation_id=?)",
            [delegation_post_receipt_id(&self.task_id, self.attempt).into(), self.attempt.into(),
             turn_key.into(), self.task_id.as_str().into(), child_id.into()],
        )).await.map_err(db)?;
        tx.commit().await.map_err(db)
    }

    pub(crate) async fn post(
        &self, child_id: i32, turn_key: &str, input: GroupChatPostInput, runtime: Option<GroupChatRuntime>,
    ) -> Result<serde_json::Value, AppCommandError> {
        PostTurn::Delegation(self, child_id, turn_key).post_with_runtime(input, runtime).await
    }

    pub(crate) async fn mention_capability(&self) -> Result<bool, AppCommandError> {
        mention_capability(&self.conn, &delegation_post_receipt_id(&self.task_id, self.attempt)).await
    }

    pub(crate) async fn prepare_mention_prompt(&self) -> Result<Option<(i64, String)>, AppCommandError> {
        if !self.fresh_turn {
            return Ok(None);
        }
        prepare_mention_prompt(&self.conn, &delegation_post_receipt_id(&self.task_id, self.attempt)).await
    }

    pub(crate) async fn grant_mention_handoff(
        &self, tx: &DatabaseTransaction, offered: Option<i64>,
    ) -> Result<bool, AppCommandError> {
        if !self.fresh_turn {
            return Ok(false);
        }
        grant_current_policy(tx, &delegation_post_receipt_id(&self.task_id, self.attempt), offered).await
    }
}

pub(super) async fn prepare_mention_prompt(
    conn: &DatabaseConnection,
    receipt_id: &str,
) -> Result<Option<(i64, String)>, AppCommandError> {
    let Some(d) = receipts::Entity::find_by_id(receipt_id)
        .one(conn).await.map_err(db)?
        .filter(|d| d.turn_grant_hash.is_some() && matches!(d.status.as_str(), "reserved" | "running"))
    else {
        return Ok(None);
    };
    let anchor = state(conn, &d.room_id).await?;
    if !anchor.allow_member_mentions || anchor.lifecycle != "active" {
        return Ok(None);
    }
    let run = load_run(conn, &d.room_id, &d.run_id).await?;
    if !mention::permits(&anchor, &run, Some(anchor.mention_policy_rev)) {
        return Ok(None);
    }
    let room = authority::from_state(conn, anchor.clone()).await?;
    Ok(mention::instructions(&room, &anchor, &d).map(|text| (anchor.mention_policy_rev, text)))
}

pub(super) async fn grant_current_policy(
    tx: &DatabaseTransaction,
    receipt_id: &str,
    offered: Option<i64>,
) -> Result<bool, AppCommandError> {
    let Some(offered) = offered else { return Ok(false) };
    Ok(tx.execute(sql(
        "UPDATE room_delivery_receipt AS d SET turn_granted_policy_rev=?
         WHERE d.receipt_id=? AND d.status IN ('reserved','running') AND d.turn_grant_hash IS NOT NULL
           AND d.turn_granted_policy_rev IS NULL AND EXISTS (
             SELECT 1 FROM group_chat_room_state s JOIN room_run r ON r.room_id=s.room_id
             WHERE s.room_id=d.room_id AND r.run_id=d.run_id AND s.binding_rev=d.binding_rev
               AND s.lifecycle='active' AND r.state='active' AND r.blind_state IN ('off','published')
               AND s.allow_member_mentions=1 AND s.mention_policy_rev=?
               AND json_extract(s.config_json,'$.mode')='group'
               AND json_extract(s.config_json,'$.lead.id')<>d.target_member_id
           )",
        [offered.into(), receipt_id.into(), offered.into()],
    )).await.map_err(db)?.rows_affected() == 1)
}

async fn mention_capability(conn: &impl ConnectionTrait, receipt_id: &str) -> Result<bool, AppCommandError> {
    Ok(conn.query_one(sql(
        "SELECT 1 FROM room_delivery_receipt d
         JOIN group_chat_room_state s ON s.room_id=d.room_id AND s.binding_rev=d.binding_rev
         JOIN room_run r ON r.room_id=d.room_id AND r.run_id=d.run_id
         WHERE d.receipt_id=? AND d.turn_granted_policy_rev=s.mention_policy_rev
           AND s.allow_member_mentions=1 AND s.lifecycle='active'
           AND json_extract(s.config_json,'$.mode')='group'
           AND r.state='active' AND r.blind_state IN ('off','published')
           AND d.status IN ('sending','running') AND d.turn_grant_hash IS NOT NULL",
        [receipt_id.into()],
    )).await.map_err(db)?.is_some())
}

pub(in crate::group_chat::timeline) async fn same_turn_mcp_post(
    tx: &DatabaseTransaction,
    room_id: &str,
    member_id: &str,
    child_id: i32,
    turn_key: &str,
    body: &str,
) -> Result<bool, AppCommandError> {
    let body = redact_turn_grants(body);
    Ok(messages::Entity::find()
        .filter(messages::Column::RoomId.eq(room_id))
        .filter(messages::Column::MemberId.eq(member_id))
        .filter(messages::Column::SourceConversationId.eq(child_id))
        .filter(messages::Column::SourceTurnKey.eq(turn_key))
        .filter(messages::Column::Visibility.eq("public"))
        .filter(messages::Column::IdempotencyKey.starts_with(r#"["mcp","#))
        .all(tx)
        .await
        .map_err(db)?
        .iter()
        .any(|post| post.body_md.trim() == body.trim()))
}

enum PostTurn<'a> {
    Delivery(&'a DeliveryHook),
    Delegation(&'a DelegationPostGrant, i32, &'a str),
}

impl PostTurn<'_> {
    async fn post(self, input: GroupChatPostInput) -> Result<serde_json::Value, AppCommandError> {
        let runtime = match self {
            Self::Delivery(hook) => Some(hook.runtime.clone()),
            Self::Delegation(..) => None,
        };
        self.post_with_runtime(input, runtime).await
    }

    async fn post_with_runtime(self, input: GroupChatPostInput, runtime: Option<GroupChatRuntime>) -> Result<serde_json::Value, AppCommandError> {
        if !input
            .turn_grant
            .strip_prefix(GRANT_PREFIX)
            .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        {
            return Err(denied());
        }
        id(&input.post_id)?;
        if !matches!(
            input.kind.as_str(),
            "chat" | "progress" | "handoff" | "summary"
        ) || input.body_md.trim().is_empty()
            || input.body_md.len() > MAX_BODY_BYTES
            || input.body_md.contains(GRANT_PREFIX)
            || input.post_id.contains(GRANT_PREFIX)
        {
            return Err(invalid("Invalid group chat post"));
        }
        let reply = input.reply_to_seq.as_deref().map(revision).transpose()?;
        let hash = Sha256::digest(input.turn_grant.as_bytes()).to_vec();
        let payload_hash = digest(&(
            &input.kind,
            &input.body_md,
            &reply,
            &input.mention_member_ids,
        ));
        let (conn, emitter, room_id, run_id, member_id, child_id, turn_key, task_id, parent_id) = match self {
            Self::Delivery(hook) => (
                &hook.runtime.conn, &hook.runtime.emitter, &hook.room_id, &hook.run_id,
                &hook.binding.member_id, hook.binding.conversation_id, hook.turn_key.as_str(), None, hook.id.clone(),
            ),
            Self::Delegation(grant, child, turn) => (
                &grant.conn, &grant.emitter, &grant.room_id, &grant.run_id,
                &grant.member_id, child, turn, Some(grant.task_id.as_str()),
                delegation_post_receipt_id(&grant.task_id, grant.attempt),
            ),
        };
        let tx = room_run::begin_write(conn, room_id).await?;
        let run = load_run(&tx, room_id, run_id).await?;
        if input.mention_member_ids.is_some() {
            active(&tx, room_id).await?;
            if run.state == "stopping" {
                return Err(room_run::closing_error(&run));
            }
            if run.state == "collecting" || run.blind_state == "private" {
                return Err(AppCommandError::new(AppErrorCode::RoomCollecting, "The room is collecting results"));
            }
        }
        let authorized = match self {
            Self::Delivery(hook) => hook.live_post_grant(&tx, Some(hash)).await?,
            Self::Delegation(grant, child, turn) => grant.live_post_grant(&tx, child, turn, Some(hash)).await?,
        };
        if !authorized {
            return Err(denied());
        }
        let key = json!(["mcp", member_id, input.post_id]).to_string();
        let matching = || {
            messages::Entity::find()
                .filter(messages::Column::RoomId.eq(room_id))
                .filter(messages::Column::IdempotencyKey.eq(&key))
        };
        let room = authority::room(&tx, room_id).await?;
        let speaker = member(&room, member_id).ok_or_else(denied)?;
        let (row, inserted) = if let Some(row) = matching().one(&tx).await.map_err(db)? {
            if row.request_hash != payload_hash {
                return Err(AppCommandError::new(
                    AppErrorCode::IdempotencyConflict,
                    "This postId already names a different group chat post",
                ));
            }
            (row, false)
        } else {
            if let Some(seq) = reply {
                if messages::Entity::find()
                    .filter(messages::Column::RoomId.eq(room_id))
                    .filter(messages::Column::Seq.eq(seq))
                    .filter(messages::Column::Visibility.eq("public"))
                    .one(&tx)
                    .await
                    .map_err(db)?
                    .is_none()
                {
                    return Err(invalid("The reply target is not a public room message"));
                }
            }
            match insert_post(
                &tx,
                MemberPost {
                    room: &room,
                    run: &run,
                    speaker,
                    kind: &input.kind,
                    body: &input.body_md,
                    source: Some(child_id),
                    turn: Some(turn_key),
                    task: task_id,
                    reply,
                    key: key.clone(),
                    proactive_hash: Some(&payload_hash),
                    after_blind_deadline: false,
                },
            )
            .await?
            {
                Some(DelegationRoomPost::Posted) => (),
                Some(DelegationRoomPost::Rejected { reason_code }) => {
                    return Err(AppCommandError::new(
                        reason_code,
                        "The group chat post limit was reached",
                    ));
                }
                None => return Err(denied()),
            }
            let mut row = matching().one(&tx).await.map_err(db)?.ok_or_else(denied)?;
            if let Some(targets) = &input.mention_member_ids {
                let rejections = mention::admit(&tx, &room, &run, &row, &parent_id, targets).await?;
                let max_hops = state(&tx, room_id).await?.max_mention_hops;
                row.mentions_json = json!(mention::StoredFeedback { rejections, max_hops }).to_string();
                tx.execute(sql(
                    "UPDATE group_chat_message SET mentions_json=? WHERE message_id=?",
                    [row.mentions_json.as_str().into(), row.message_id.as_str().into()],
                )).await.map_err(db)?;
            }
            room_run::bump(&tx, room_id).await?;
            (row, true)
        };
        if matches!(self, Self::Delivery(hook) if hook.posts_closed.load(Ordering::Acquire)) {
            return Err(denied());
        }
        let accepted = if input.mention_member_ids.is_some() {
            mention::accepted_by_source(&tx, room_id, [row.run_id.clone()], std::slice::from_ref(&row.message_id)).await?
        } else {
            Vec::new()
        };
        tx.commit().await.map_err(db)?;
        if inserted {
            notify(emitter, room_id);
            if !accepted.is_empty() {
                if let Some(runtime) = runtime.filter(|r| r.manager.delegation_broker().is_some()) {
                    wake(runtime, room_id.clone(), run_id.clone());
                }
            }
        }
        let delivery = match (input.mention_member_ids.is_some(), mention::StoredFeedback::from_message(&row)) {
            (false, _) => json!({"status": "not_requested"}),
            (true, None) => json!({"status": "rejected", "code": "mention_disabled", "httpStatus": 422}),
            (true, Some(feedback)) => {
                if accepted.is_empty() {
                    if let Some(first) = feedback.rejections.first() {
                        json!({"status": "rejected", "code": first.code, "httpStatus": first.http_status,
                            "rejections": feedback.rejections})
                    } else {
                        json!({"status": "not_requested"})
                    }
                } else {
                    json!({"status": "accepted", "accepted": accepted.into_iter().map(super::delivery).collect::<Vec<_>>(),
                        "rejections": feedback.rejections})
                }
            }
        };
        Ok(
            json!({"body": {"status": "accepted", "messageId": row.message_id,
            "seq": row.seq.map(|seq| seq.to_string())}, "delivery": delivery}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::delegation::transport::GroupChatPostInput;
    use crate::group_chat::timeline::tests::{fixture_room, request};

    struct Turn {
        _lease: ForegroundLease,
        hook: DeliveryHook,
        proof: String,
        data: tempfile::TempDir,
    }

    async fn turn() -> Turn {
        turn_with_policy(false).await
    }

    async fn turn_with_policy(enabled: bool) -> Turn {
        turn_with_limits(enabled, None, None).await
    }

    async fn turn_with_limits(enabled: bool, per_round: Option<i32>, per_run: Option<i32>) -> Turn {
        let data = tempfile::tempdir().unwrap();
        let conn = crate::db::test_helpers::fresh_wal_pool(data.path())
            .await
            .conn;
        let mut room = fixture_room(data.path(), &conn).await;
        let runtime = GroupChatRuntime {
            conn: conn.clone(),
            emitter: EventEmitter::Noop,
            manager: crate::acp::manager::ConnectionManager::new(),
            data_dir: data.path().to_owned(),
            web: false,
        };
        if enabled {
            for id in ["c", "d", "e"] {
                let mut spec = room.members[0].clone();
                spec.id = id.into();
                spec.name = format!("Member {id}");
                room.members.push(spec);
            }
            conn.execute(sql("UPDATE group_chat_room_state SET config_json=? WHERE room_id=?",
                [json!(room).to_string().into(), room.id.as_str().into()])).await.unwrap();
            let mut policy = policy_request(&room.id, "0", true);
            policy.max_member_triggers_per_round = per_round;
            policy.max_member_triggers_per_run = per_run;
            mention::set_policy(runtime.clone(), policy).await.unwrap();
        }
        let mut req = request(&room, "initial", false);
        req.mention_member_ids = vec!["a".into(), "b".into()];
        let sent = reserve_send(&conn, &room, req, None, false, false)
            .await
            .unwrap();
        let receipt = delivery_query(&room.id, &sent.run_id)
            .filter(receipts::Column::TargetMemberId.eq("a"))
            .one(&conn)
            .await
            .unwrap()
            .unwrap();
        let (hook, lease, proof) = prepare(&runtime, &receipt).await;
        start(&hook).await;
        Turn { data, _lease: lease, hook, proof }
    }

    async fn prepare(runtime: &GroupChatRuntime, receipt: &receipts::Model) -> (DeliveryHook, ForegroundLease, String) {
        let conn = &runtime.conn;
        let room = authority::room(conn, &receipt.room_id).await.unwrap();
        let run = load_run(conn, &receipt.room_id, &receipt.run_id).await.unwrap();
        let speaker = member(&room, &receipt.target_member_id).unwrap();
        let binding = authority::open_member(conn, &runtime.data_dir, &room, speaker)
            .await
            .unwrap();
        let conversation = conversation::Entity::find_by_id(binding.conversation_id)
            .one(conn)
            .await
            .unwrap()
            .unwrap();
        let folder = folder::Entity::find_by_id(conversation.folder_id)
            .one(conn)
            .await
            .unwrap()
            .unwrap();
        let ledger = Arc::new(DelegationLedger::new(conn.clone(), runtime.data_dir.clone()));
        let (reserved, lease) = reserve(runtime, receipt, &binding, &folder, &ledger)
            .await
            .unwrap()
            .unwrap();
        let hook = DeliveryHook {
            runtime: runtime.clone(),
            id: reserved.receipt_id,
            room_id: room.id,
            run_id: run.run_id,
            generation: run.generation,
            binding,
            binding_rev: reserved.binding_rev,
            working_dir: folder.path.into(),
            agent_type: AgentType::Codex,
            attempt: reserved.attempt_epoch,
            lease_ref: reserved.lease_ref,
            lease_fence: reserved.lease_fence,
            origin: reserved.origin,
            preview_allowed: true,
            web_visible: false,
            turn_key: reserved.turn_key.unwrap(),
            preview_clock: Mutex::new(None),
            posts_closed: AtomicBool::new(false),
            last_activity_at: Mutex::new(None),
            pending_final: Mutex::new(None),
            lease: Mutex::new(None),
            activity: OnceLock::new(),
        };
        let mut suffix = Vec::new();
        let tx = hook.fence("reserved").await.unwrap();
        hook.grant_post(&tx, &mut suffix).await.unwrap();
        tx.commit().await.unwrap();
        let [PromptInputBlock::Text { text }] = suffix.as_slice() else {
            panic!("missing grant frame")
        };
        let start = text.find(GRANT_PREFIX).unwrap();
        let proof = text[start..start + GRANT_PREFIX.len() + 64].to_owned();
        let row = receipts::Entity::find_by_id(&hook.id)
            .one(conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            row.turn_grant_hash.unwrap(),
            Sha256::digest(proof.as_bytes()).to_vec()
        );
        assert!(!hook.post_capability().await.unwrap());
        (hook, lease, proof)
    }

    async fn start(hook: &DeliveryHook) {
        let offered = hook.prepare_mention_prompt().await.unwrap().map(|(rev, _)| rev);
        hook.handoff(offered, |_| ()).await.unwrap();
        assert!(hook.post_capability().await.unwrap());
    }

    async fn member_post(hook: &DeliveryHook, proof: &str, post_id: &str, targets: &[&str]) -> serde_json::Value {
        let mut req = input(proof);
        req.post_id = post_id.into();
        req.mention_member_ids = Some(targets.iter().map(|id| (*id).into()).collect());
        hook.post(req).await.unwrap()
    }

    async fn trigger(runtime: &GroupChatRuntime, target: &str) -> receipts::Model {
        receipts::Entity::find()
            .filter(receipts::Column::Origin.eq("member_mention"))
            .filter(receipts::Column::TargetMemberId.eq(target))
            .one(&runtime.conn).await.unwrap().unwrap()
    }

    fn input(proof: &str) -> GroupChatPostInput {
        GroupChatPostInput {
            post_id: "post-1".into(),
            kind: "progress".into(),
            body_md: "Update for @b".into(),
            reply_to_seq: Some("1".into()),
            mention_member_ids: None,
            turn_grant: proof.into(),
        }
    }

    fn policy_request(room_id: &str, revision: &str, enabled: bool) -> GroupChatSetMentionPolicyRequest {
        GroupChatSetMentionPolicyRequest {
            room_id: room_id.into(),
            expected_mention_policy_rev: revision.into(),
            allow_member_mentions: enabled,
            max_mentions_per_post: None,
            max_mention_hops: None,
            max_member_triggers_per_round: None,
            max_member_triggers_per_run: None,
        }
    }

    #[tokio::test]
    async fn group_chat_hot_enable_does_not_authorize_old_turn_or_replayed_post() {
        let turn = turn().await;
        let mut req = input(&turn.proof);
        req.mention_member_ids = Some(vec!["b".into()]);
        let receipt = turn.hook.post(req.clone()).await.unwrap();
        assert_eq!(receipt["delivery"]["code"], "mention_disabled");
        let policy = super::super::mention::set_policy(
            turn.hook.runtime.clone(), policy_request(&turn.hook.room_id, "0", true),
        ).await.unwrap();
        assert_eq!(policy.mention_enable_after_seq, "2");
        assert_eq!(turn.hook.post(req.clone()).await.unwrap(), receipt);
        req.post_id = "new-post-old-turn".into();
        assert_eq!(turn.hook.post(req).await.unwrap()["delivery"]["code"], "mention_disabled");
        let count = receipts::Entity::find().filter(receipts::Column::Origin.eq("member_mention"))
            .count(&turn.hook.runtime.conn).await.unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn group_chat_admits_while_source_occupies_a_slot_and_revokes_durably() {
        let turn = turn_with_policy(true).await;
        assert!(turn.hook.mention_capability().await.unwrap());
        let mut req = input(&turn.proof);
        req.mention_member_ids = Some(vec!["b".into(), "b".into()]);
        let result = turn.hook.post(req.clone()).await.unwrap();
        assert_eq!(result["delivery"]["accepted"][0]["status"], "queued");
        assert_eq!(result["delivery"]["rejections"][0]["code"], "mention_duplicate");
        super::super::mention::set_policy(
            turn.hook.runtime.clone(), policy_request(&turn.hook.room_id, "1", false),
        ).await.unwrap();
        assert!(!turn.hook.mention_capability().await.unwrap());
        assert!(turn.hook.post_capability().await.unwrap());
        let replay = turn.hook.post(req).await.unwrap();
        assert_eq!(replay["body"], result["body"]);
        assert_eq!(replay["delivery"]["accepted"][0]["status"], "canceled_policy");
        let d = receipts::Entity::find()
            .filter(receipts::Column::Origin.eq("member_mention"))
            .one(&turn.hook.runtime.conn).await.unwrap().unwrap();
        assert_eq!((d.pair_low.as_deref(), d.pair_high.as_deref()), (Some("a"), Some("b")));
    }

    #[tokio::test]
    async fn group_chat_mention_lineage_blocks_pairs_cycles_and_depth_but_lead_is_free() {
        let mut initial = turn_with_policy(true).await;
        let a = &initial.hook;
        let r = &a.runtime;
        let to_b = member_post(a, &initial.proof, "a-to-b", &["b"]).await;
        assert_eq!(to_b["delivery"]["status"], "accepted");
        assert!(a.finish("end_turn", Some("A completed")).await);
        initial._lease.finish().await;

        let (b, mut b_lease, b_proof) = prepare(r, &trigger(r, "b").await).await;
        start(&b).await;
        let to_c = member_post(&b, &b_proof, "b-to-c", &["a", "c"]).await;
        assert_eq!(to_c["delivery"]["rejections"][0]["code"], "mention_pair_used");
        assert_eq!(to_c["delivery"]["accepted"][0]["targetMemberId"], "c");
        assert!(b.finish("end_turn", Some("B completed")).await);
        b_lease.finish().await;

        let next = trigger(r, "c").await;
        assert_eq!(next.hop_depth, 2);
        assert_eq!(next.parent_trigger_id.as_deref(), Some(b.id.as_str()));
        let (c, _lease, c_proof) = prepare(r, &next).await;
        start(&c).await;
        let room = authority::room(&r.conn, &c.room_id).await.unwrap();
        let result = member_post(&c, &c_proof, "c-relay", &["a", "d", &room.lead.id]).await;
        assert_eq!(result["delivery"]["rejections"][0]["code"], "mention_cycle");
        assert_eq!(result["delivery"]["rejections"][1]["code"], "mention_hop_limit");
        assert_eq!(result["delivery"]["accepted"][0]["targetMemberId"], room.lead.id);
        let summary = trigger(r, &room.lead.id).await;
        assert_eq!(summary.hop_depth, 2);
        assert!(summary.pair_low.is_none() && summary.pair_high.is_none());
        let again = member_post(&c, &c_proof, "c-summary-again", &[&room.lead.id]).await;
        assert_eq!(again["delivery"]["code"], "mention_lead_already_requested");
        let page = list(r.clone(), GroupChatListMessagesRequest {
            room_id: c.room_id.clone(), after_seq: None, limit: None, known_state_rev: None,
        }).await.unwrap();
        let badge = page.items.iter().find(|m| m.post_id.as_deref() == Some("c-relay"))
            .and_then(|m| m.mention_relay.as_ref()).unwrap();
        assert_eq!((badge.source_member_id.as_str(), badge.hop_depth, badge.max_hops), ("b", 2, 2));
    }

    #[tokio::test]
    async fn group_chat_mention_budget_keeps_charges_across_revoke_and_reopen() {
        for (per_round, per_run, reason) in [(2, 8, "mention_round_limit"), (4, 2, "mention_run_limit")] {
            let mut turn = turn_with_limits(true, Some(per_round), Some(per_run)).await;
            let hook = &turn.hook;
            let r = &hook.runtime;
            let first = member_post(hook, &turn.proof, "fanout", &["c", "d", "e"]).await;
            assert_eq!(first["delivery"]["accepted"].as_array().unwrap().len(), 2);
            assert_eq!(first["delivery"]["rejections"][0]["code"], "mention_post_limit");
            for (revision, enabled) in [("1", false), ("2", true)] {
                mention::set_policy(r.clone(), policy_request(&hook.room_id, revision, enabled)).await.unwrap();
            }
            assert!(hook.finish("end_turn", Some("A completed after closing")).await);
            turn._lease.finish().await;
            let root = delivery_query(&hook.room_id, &hook.run_id)
                .filter(receipts::Column::Origin.eq("user_direct"))
                .filter(receipts::Column::TargetMemberId.eq("b"))
                .one(&r.conn).await.unwrap().unwrap();
            let (b, _lease, proof) = prepare(r, &root).await;
            start(&b).await;
            let result = member_post(&b, &proof, "b-fresh", &["e"]).await;
            assert_eq!(result["delivery"]["code"], reason);
        }
    }

    #[tokio::test]
    async fn group_chat_hot_close_prevents_reserved_handoff_and_releases_lease() {
        let mut initial = turn_with_policy(true).await;
        let a = &initial.hook;
        let r = &a.runtime;
        member_post(a, &initial.proof, "queued-for-b", &["b"]).await;
        assert!(a.finish("end_turn", Some("A completed")).await);
        initial._lease.finish().await;
        let (b, _lease, _) = prepare(r, &trigger(r, "b").await).await;
        let offered = b.prepare_mention_prompt().await.unwrap().map(|(rev, _)| rev);
        let rev = mention::set_policy(r.clone(), policy_request(&a.room_id, "1", false)).await.unwrap();
        assert_eq!(rev.mention_policy_rev, "2");
        assert!(b.handoff(offered, |_| panic!("revoked receipt reached ACP")).await.is_err());
        let canceled = trigger(r, "b").await;
        assert_eq!(canceled.status, "canceled_policy");
        let lease = leases::Entity::find_by_id(canceled.lease_ref.unwrap()).one(&r.conn).await.unwrap().unwrap();
        assert!(lease.released_at.is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn group_chat_hot_close_serializes_with_committed_sending_before_acp_handoff() {
        let mut initial = turn_with_policy(true).await;
        let a = &initial.hook;
        let r = &a.runtime;
        member_post(a, &initial.proof, "queued-for-b", &["b"]).await;
        assert!(a.finish("end_turn", Some("A completed")).await);
        initial._lease.finish().await;
        let (b, _lease, proof) = prepare(r, &trigger(r, "b").await).await;
        let b = Arc::new(b);
        let (at_handoff, paused) = tokio::sync::oneshot::channel();
        let (release, released) = std::sync::mpsc::channel();
        let sender = b.clone();
        let sending = tokio::spawn(async move {
            sender.handoff(Some(1), move |granted| {
                assert!(granted);
                at_handoff.send(()).unwrap();
                released.recv_timeout(Duration::from_secs(5)).unwrap();
                "acp-accepted"
            }).await
        });
        paused.await.unwrap();
        assert_eq!(trigger(r, "b").await.status, "sending");
        let request = policy_request(&a.room_id, "1", false);
        let peer = r.clone();
        let mut closing = tokio::spawn(async move { mention::set_policy(peer, request).await });
        assert!(tokio::time::timeout(Duration::from_millis(100), &mut closing).await.is_err());
        release.send(()).unwrap();
        assert_eq!(sending.await.unwrap().unwrap(), "acp-accepted");
        closing.await.unwrap().unwrap();
        b.received(&b.id, ReceiptVia::UserMessageEcho).await;
        let post = member_post(&b, &proof, "b-after-close", &["c"]).await;
        assert_eq!(post["body"]["status"], "accepted");
        assert_eq!(post["delivery"]["code"], "mention_disabled");
        assert!(b.finish("end_turn", Some("B finished naturally")).await);
        assert_eq!(trigger(r, "b").await.status, "completed");
    }

    #[tokio::test]
    async fn group_chat_busy_member_retries_with_the_original_binding_and_a_fresh_grant() {
        let mut initial = turn_with_policy(true).await;
        let a = &initial.hook;
        let r = &a.runtime;
        member_post(a, &initial.proof, "queued-for-b", &["b"]).await;
        assert!(a.finish("end_turn", Some("A completed")).await);
        initial._lease.finish().await;
        let (b, mut lease, old_proof) = prepare(r, &trigger(r, "b").await).await;
        let mut opening = crate::acp::SessionState::new(
            "opening".into(), AgentType::Codex, None, "test".into(), None,
        );
        let load_failure = Arc::new(OnceLock::new());
        opening.group_chat_load_failure = Some(load_failure.clone());
        opening.apply_event(&crate::acp::AcpEvent::SessionLoadFailed {
            session_id: "original".into(), message: "Native session is held".into(), code: "session_busy".into(),
        });
        drop(opening);
        let error = session_admission_error(
            crate::acp::error::AcpError::ConnectionNotFound("opening".into()), true, Some(&load_failure),
        );
        assert_eq!(error.code, AppErrorCode::SessionBusy);
        lease.finish().await;
        let d = trigger(r, "b").await;
        set_outcome(r, &d, "queued", Some("session_busy")).await.unwrap();
        let queued = trigger(r, "b").await;
        assert_eq!(queued.status, "queued");
        let (reopened, _lease, new_proof) = prepare(r, &queued).await;
        assert_eq!(reopened.binding.binding_id, b.binding.binding_id);
        assert_ne!(reopened.attempt, b.attempt);
        assert_ne!(old_proof, new_proof);
    }

    #[tokio::test]
    async fn group_chat_unknown_member_delivery_reconciles_without_replay_and_ignores_late_ack() {
        let mut initial = turn_with_policy(true).await;
        let a = &initial.hook;
        let r = &a.runtime;
        member_post(a, &initial.proof, "queued-for-b", &["b"]).await;
        assert!(a.finish("end_turn", Some("A completed")).await);
        initial._lease.finish().await;
        let (b, mut lease, _) = prepare(r, &trigger(r, "b").await).await;
        start(&b).await;
        let sending = trigger(r, "b").await;
        mark_unconfirmed(r, &sending).await.unwrap();
        let unknown = trigger(r, "b").await;
        assert_eq!(unknown.status, "delivery_unknown");
        assert_eq!(unknown.reason_code.as_deref(), Some("ack_timeout"));
        lease.finish().await;
        drop(lease);
        let peer = DelegationLedger::new(r.conn.clone(), r.data_dir.clone());
        // A new owner cannot claim a sending/unknown attempt for retransmission;
        // the worker reconciles only after acquiring the old owner's marker.
        reconcile_delivery(r, &peer, &unknown).await.unwrap();
        b.received(&b.id, ReceiptVia::UserMessageEcho).await;
        let final_row = trigger(r, "b").await;
        assert_eq!(final_row.status, "delivery_unknown");
        assert_ne!(final_row.attempt_epoch, sending.attempt_epoch);
    }

    #[tokio::test]
    async fn group_chat_crashed_member_handoff_keeps_lease_without_isolation_proof() {
        let mut initial = turn_with_policy(true).await;
        let a = &initial.hook;
        let r = &a.runtime;
        member_post(a, &initial.proof, "queued-for-b", &["b"]).await;
        assert!(a.finish("end_turn", Some("A completed")).await);
        initial._lease.finish().await;
        let (b, mut lease, _) = prepare(r, &trigger(r, "b").await).await;
        lease.retain_if_unconfirmed();
        start(&b).await;
        lease.handed_off();
        drop(lease);
        let peer = DelegationLedger::new(r.conn.clone(), r.data_dir.clone());
        peer.recover_room_foreground_leases().await.unwrap();
        let sending = trigger(r, "b").await;
        reconcile_delivery(r, &peer, &sending).await.unwrap();
        let unknown = trigger(r, "b").await;
        assert_eq!(unknown.reason_code.as_deref(), Some("execution_isolation_unconfirmed"));
        b.received(&b.id, ReceiptVia::UserMessageEcho).await;
        assert_eq!(trigger(r, "b").await.status, "delivery_unknown");
        let anchor = leases::Entity::find_by_id(unknown.lease_ref.unwrap())
            .one(&r.conn).await.unwrap().unwrap();
        assert!(anchor.released_at.is_none());
    }

    #[tokio::test]
    async fn group_chat_delegated_grant_is_revoked_at_turn_complete_before_lifecycle_finish() {
        use crate::acp::delegation::listener::ParentSessionLookup;
        use crate::acp::manager::{ConnectionManager, ConnectionManagerParentLookup};

        let (data, conn, room) = crate::group_chat::timeline::tests::fixture().await;
        let mut send = request(&room, "lead", false);
        send.mention_member_ids.clear();
        let sent = reserve_send(&conn, &room, send, None, false, false).await.unwrap();
        let lead = authority::open_member(&conn, data.path(), &room, &room.lead)
            .await.unwrap();
        let parent = conversation::Entity::find_by_id(lead.conversation_id)
            .one(&conn).await.unwrap().unwrap();
        let db = crate::db::AppDatabase { conn: conn.clone() };
        let child = crate::db::test_helpers::seed_conversation(&db, parent.folder_id, AgentType::Codex).await;
        let task = delegation_task::ActiveModel {
            task_id: Set("lead-delegation".into()),
            parent_conversation_id: Set(lead.conversation_id),
            parent_turn_key: Set("lead:turn:0".into()),
            child_conversation_id: Set(Some(child)),
            child_turn_key: Set(Some("delegate:turn:0".into())),
            agent_type: Set(room.members[0].agent_type.clone()),
            room_id: Set(Some(room.id.clone())),
            run_id: Set(Some(sent.run_id.clone())),
            generation: Set(Some(sent.generation.parse().unwrap())),
            root_task_id: Set("lead-delegation".into()),
            status: Set("running".into()),
            owner_instance: Set(Some("local".into())),
            auth_scope_json: Set(Some(json!({"member_id":"a"}).to_string())),
            created_at: Set(now()),
            updated_at: Set(now()),
            ..Default::default()
        }.insert(&conn).await.unwrap();
        let handle = DelegationPostGrant::prepare(&conn, EventEmitter::Noop, &task).await.unwrap().unwrap();
        let manager = Arc::new(ConnectionManager::new());
        manager.insert_test_connection("delegate", AgentType::Codex, None, EventEmitter::Noop).await;
        let snapshot = manager.get_state("delegate").await.unwrap();
        {
            let mut snapshot = snapshot.write().await;
            snapshot.conversation_id = Some(child);
            snapshot.turn_in_flight = true;
            snapshot.delegation_post_grant = Some(handle.clone());
        }
        let lookup = ConnectionManagerParentLookup { manager };
        assert!(!lookup.group_chat_tools("delegate").await.post);
        let mut suffix = Vec::new();
        conn.execute_unprepared("UPDATE room_run SET blind_state='private'").await.unwrap();
        assert!(!handle.grant_post(child, "delegate:turn:0", &mut suffix).await.unwrap());
        assert!(suffix.is_empty());
        conn.execute_unprepared("UPDATE room_run SET blind_state='published', max_posts_per_member=2")
            .await.unwrap();
        assert!(handle.grant_post(child, "delegate:turn:0", &mut suffix).await.unwrap());
        let [PromptInputBlock::Text { text }] = suffix.as_slice() else {
            panic!("missing grant frame");
        };
        let start = text.find(GRANT_PREFIX).unwrap();
        let proof = &text[start..start + GRANT_PREFIX.len() + 64];
        assert!(lookup.group_chat_tools("delegate").await.post);
        assert!(!lookup.group_chat_tools("delegate").await.mention_member_ids);
        assert!(!handle.post_capability(child, "delegate:turn:1").await.unwrap());

        let mut first = input(proof);
        first.mention_member_ids = Some(vec!["b".into()]);
        let response = lookup.group_chat_post("delegate", first).await.unwrap();
        assert_eq!(response["delivery"]["code"], "mention_disabled");
        let mut second = input(proof);
        second.post_id = "second".into();
        assert_eq!(lookup.group_chat_post("delegate", second).await.unwrap_err().code, AppErrorCode::RateLimited);

        let mut events = snapshot.read().await.event_stream().subscribe();
        crate::acp::connection::emit_turn_complete(
            &snapshot, &EventEmitter::Noop, crate::acp::types::AcpEvent::TurnComplete {
                session_id: "session".into(), stop_reason: "end_turn".into(), agent_type: "codex".into(),
            },
        ).await.unwrap();
        assert!(matches!(
            events.try_recv().unwrap().payload,
            crate::acp::types::AcpEvent::TurnComplete { .. }
        ));
        let receipt_id = delegation_post_receipt_id(&task.task_id, task.attempt_epoch);
        let receipt = receipts::Entity::find_by_id(&receipt_id).one(&conn).await.unwrap().unwrap();
        assert_eq!(receipt.status, "running");
        assert!(receipt.turn_grant_hash.is_none());
        assert_eq!(handle.post(child, "delegate:turn:0", input(proof), None).await.unwrap_err().code, AppErrorCode::PermissionDenied);

        let tx = room_run::begin_write(&conn, &room.id).await.unwrap();
        let mut completed: delegation_task::ActiveModel = task.clone().into();
        completed.status = Set("completed".into());
        completed.result_text = Set(Some("Update for @b".into()));
        let completed = completed.update(&tx).await.unwrap();
        assert_eq!(finish_delegation(&tx, &completed).await.unwrap(), Some(DelegationRoomPost::Posted));
        tx.commit().await.unwrap();
        let receipt = receipts::Entity::find_by_id(delegation_post_receipt_id(&task.task_id, task.attempt_epoch))
            .one(&conn).await.unwrap().unwrap();
        assert_eq!(receipt.status, "completed");
        assert!(receipt.turn_grant_hash.is_none());
        assert!(!lookup.group_chat_tools("delegate").await.post);
        assert_eq!(lookup.group_chat_post("delegate", input(proof)).await.unwrap_err().code, AppErrorCode::PermissionDenied);
        let posts = messages::Entity::find().filter(messages::Column::TaskId.eq(task.task_id))
            .all(&conn).await.unwrap();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].member_id.as_deref(), Some("a"));
        let post = message(posts.into_iter().next().unwrap());
        assert!(post.mention_member_ids.is_empty());
        assert_eq!(post.mention_rejections[0].code, "mention_disabled");
    }

    #[tokio::test]
    async fn group_chat_direct_final_reuses_mcp_body_and_advances_cursor() {
        let turn = turn().await;
        let hook = &turn.hook;
        let conn = &hook.runtime.conn;
        let req = input(&turn.proof);
        hook.post(req.clone()).await.unwrap();
        let base = hook.binding.last_seen_seq;
        let end = base + 1;
        conn.execute(sql(
            "UPDATE room_delivery_receipt SET context_from_seq=?, context_through_seq=? WHERE receipt_id=?",
            [base.into(), end.into(), hook.id.as_str().into()],
        )).await.unwrap();
        let before = state(conn, &hook.room_id).await.unwrap().last_public_seq;
        hook.persist_final("end_turn", Some(&format!("  {}\n", req.body_md))).await.unwrap();
        assert_eq!(state(conn, &hook.room_id).await.unwrap().last_public_seq, before);
        let receipt = receipts::Entity::find_by_id(&hook.id).one(conn).await.unwrap().unwrap();
        assert_eq!(receipt.status, "completed");
        let binding = members::Entity::find_by_id(&hook.binding.binding_id).one(conn).await.unwrap().unwrap();
        assert_eq!(binding.last_seen_seq, end);
    }

    #[tokio::test]
    async fn group_chat_post_peer_reads_one_atomic_seq_and_can_stop_the_grant() {
        let turn = turn().await;
        let peer = sea_orm::Database::connect(format!(
            "sqlite:{}?mode=rw",
            turn.data.path().join("source.db").display()
        ))
        .await
        .unwrap();
        let hook = &turn.hook;
        let before = state(&peer, &hook.room_id).await.unwrap();
        let (a, b) = tokio::join!(hook.post(input(&turn.proof)), hook.post(input(&turn.proof)));
        assert_eq!(a.unwrap(), b.unwrap());
        let after = state(&peer, &hook.room_id).await.unwrap();
        assert_eq!(after.last_public_seq, before.last_public_seq + 1);
        assert_eq!(after.state_rev, before.state_rev + 1);
        peer.execute_unprepared("UPDATE room_run SET state='stopping'")
            .await
            .unwrap();
        assert!(!hook.post_capability().await.unwrap());
        assert_eq!(
            hook.post(input(&turn.proof)).await.unwrap_err().code,
            AppErrorCode::PermissionDenied
        );
        assert_eq!(messages::Entity::find().count(&peer).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn group_chat_post_idempotency_and_mentions_record_only_the_body() {
        let turn = turn().await;
        let hook = &turn.hook;
        let conn = &hook.runtime.conn;
        let mut req = input(&turn.proof);
        req.mention_member_ids = Some(Vec::new());
        let first = hook.post(req).await.unwrap();
        assert_eq!(first["delivery"]["httpStatus"], 422);
        assert_eq!(first["delivery"]["code"], "mention_disabled");
        assert_eq!(first["body"]["status"], "accepted");
        let mut retry = input(&turn.proof);
        retry.mention_member_ids = Some(Vec::new());
        assert_eq!(hook.post(retry).await.unwrap(), first);
        let mut conflict = input(&turn.proof);
        conflict.mention_member_ids = Some(vec!["b".into()]);
        assert_eq!(
            hook.post(conflict).await.unwrap_err().code,
            AppErrorCode::IdempotencyConflict
        );
        let row = messages::Entity::find_by_id(first["body"]["messageId"].as_str().unwrap())
            .one(conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.body_md, "Update for @b");
        assert_eq!(
            row.source_conversation_id,
            Some(hook.binding.conversation_id)
        );
        assert_eq!(row.source_turn_key.as_deref(), Some(hook.turn_key.as_str()));
        assert_eq!(row.reply_to_seq, Some(1));
        assert_eq!(row.seq, Some(2));
        assert_eq!(row.idempotency_key, r#"["mcp","a","post-1"]"#);
        let post = message(row);
        assert_eq!(post.post_id.as_deref(), Some("post-1"));
        assert!(post.mention_member_ids.is_empty());
        assert_eq!(post.mention_rejections[0].code, "mention_disabled");
        let mut addressed = input(&turn.proof);
        addressed.post_id = "addressed".into();
        addressed.mention_member_ids = Some(vec!["b".into()]);
        let second = hook.post(addressed).await.unwrap();
        assert_eq!(second["body"]["seq"], "3");
        assert_eq!(second["delivery"]["code"], "mention_disabled");
        assert_eq!(receipts::Entity::find().count(conn).await.unwrap(), 2);
    }

    #[tokio::test]
    async fn group_chat_post_new_attempt_requires_its_own_grant_on_the_same_connection() {
        let mut turn = turn().await;
        let hook = &mut turn.hook;
        let conn = &hook.runtime.conn;
        conn.execute(sql(
            "UPDATE room_delivery_receipt SET status='reserved', attempt_epoch=attempt_epoch+1,
                turn_key='new-turn', turn_grant_hash=NULL, turn_granted_at=NULL WHERE receipt_id=?",
            [hook.id.as_str().into()],
        ))
        .await
        .unwrap();
        assert!(!hook.post_capability().await.unwrap());
        hook.attempt += 1;
        hook.turn_key = "new-turn".into();
        let tx = hook.fence("reserved").await.unwrap();
        let mut suffix = Vec::new();
        hook.grant_post(&tx, &mut suffix).await.unwrap();
        tx.commit().await.unwrap();
        hook.handoff(None, |_| ()).await.unwrap();
        assert!(hook.post_capability().await.unwrap());
        assert_eq!(
            hook.post(input(&turn.proof)).await.unwrap_err().code,
            AppErrorCode::PermissionDenied
        );
        assert_eq!(messages::Entity::find().count(conn).await.unwrap(), 1);
    }

    #[test]
    fn group_chat_grants_are_redacted_from_nested_legacy_tool_previews() {
        use crate::models::MessageTurn;
        let secret = format!("{GRANT_PREFIX}{}", "a".repeat(64));
        let mut turn: MessageTurn = serde_json::from_value(json!({
            "id":"turn", "role":"assistant", "timestamp":now(),
            "blocks":[{"type":"thinking","text":secret},
                {"type":"tool_use","tool_name":"group_chat_post","input_preview":secret,
                 "meta":{"nested":[{"_turnGrant":secret,"text":secret}]}},
                {"type":"tool_result","is_error":false,"output_preview":secret}]
        }))
        .unwrap();
        redact_grant_turns(std::slice::from_mut(&mut turn));
        let scrubbed = serde_json::to_string(&turn).unwrap();
        assert!(!scrubbed.contains(GRANT_PREFIX));
        assert!(!scrubbed.contains("_turnGrant"));
        assert!(scrubbed.contains("group_chat_post"));
    }

    #[tokio::test]
    async fn group_chat_post_reserves_final_seats_and_rejects_revoked_or_blind_grants() {
        let turn = turn().await;
        let hook = &turn.hook;
        let conn = &hook.runtime.conn;
        assert_eq!(
            hook.post(input(&format!("{GRANT_PREFIX}{}", "f".repeat(64))))
                .await
                .unwrap_err()
                .code,
            AppErrorCode::PermissionDenied
        );
        for (sql, code) in [
            (
                "UPDATE room_run SET max_posts=3",
                AppErrorCode::RoomBudgetExhausted,
            ),
            (
                "UPDATE room_run SET max_posts=64, max_posts_per_member=1",
                AppErrorCode::RateLimited,
            ),
            (
                "UPDATE room_run SET max_posts_per_member=8, blind_state='private'",
                AppErrorCode::PermissionDenied,
            ),
        ] {
            conn.execute_unprepared(sql).await.unwrap();
            assert_eq!(hook.post(input(&turn.proof)).await.unwrap_err().code, code);
        }
        assert!(!hook.post_capability().await.unwrap());
        conn.execute_unprepared("UPDATE room_run SET blind_state='off'")
            .await
            .unwrap();
        assert!(
            hook.finish("end_turn", Some(&format!("final {}", turn.proof)))
                .await
        );
        assert!(!hook.post_capability().await.unwrap());
        assert_eq!(
            hook.post(input(&turn.proof)).await.unwrap_err().code,
            AppErrorCode::PermissionDenied
        );
        let saved = messages::Entity::find()
            .filter(messages::Column::MemberId.eq("a"))
            .one(conn)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.body_md, "final [redacted]");
    }
}
