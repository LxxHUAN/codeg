use std::{fs::File, path::Path};

use super::*;

pub(in crate::group_chat) fn snapshot(room: &rooms::Model) -> GroupChatMentionPolicySnapshot {
    GroupChatMentionPolicySnapshot {
        state_rev: room.state_rev.to_string(),
        mention_policy_rev: room.mention_policy_rev.to_string(),
        mention_enable_after_seq: room.mention_enable_after_seq.to_string(),
        policy: GroupChatMentionPolicy {
            allow_member_mentions: room.allow_member_mentions,
            max_mentions_per_post: room.max_mentions_per_post,
            max_mention_hops: room.max_mention_hops,
            max_member_triggers_per_round: room.max_member_triggers_per_round,
            max_member_triggers_per_run: room.max_member_triggers_per_run,
        },
    }
}

/// Cross-process ordering between authoritative controls and the actual
/// synchronous ACP enqueue. Never hold this file lock while starting an
/// adapter or waiting for its I/O. The caller must already own any workspace
/// reservation it needs.
pub(crate) async fn lock_handoff(data_dir: &Path, room_id: &str) -> Result<File, AppCommandError> {
    use crate::group_chat::{
        open_lock_file, room_key, rooms_dir, run_blocking, wait_for_lock, ROOM_LOCK_WAIT,
    };
    let root = data_dir.to_owned();
    let name = format!(".handoff-{}.lock", room_key(room_id));
    let file = run_blocking(move || open_lock_file(&rooms_dir(&root, true)?.join(name))).await?;
    Ok(wait_for_lock(file, ROOM_LOCK_WAIT).await?)
}

pub(crate) async fn set_policy(
    runtime: GroupChatRuntime,
    request: GroupChatSetMentionPolicyRequest,
) -> Result<GroupChatMentionPolicySnapshot, AppCommandError> {
    let room_id = &request.room_id;
    let visible = authorized_room(&runtime, room_id).await?;
    let expected = revision(&request.expected_mention_policy_rev)?;
    let gate = lock_handoff(&runtime.data_dir, room_id).await?;
    let tx = room_run::begin_write(&runtime.conn, room_id).await?;
    let room = active(&tx, room_id).await?;
    unchanged(&visible, &room)?;
    if visible.mode == GroupChatMode::Team {
        return Err(AppCommandError::new(
            AppErrorCode::NotSupportedInTeamMode,
            "Team rooms do not support member mentions",
        ));
    }
    if room.mention_policy_rev != expected {
        return Err(AppCommandError::new(
            AppErrorCode::MentionPolicyRevConflict,
            "The member mention policy changed",
        )
        .with_data(json!(snapshot(&room))));
    }
    let old = snapshot(&room);
    let policy = GroupChatMentionPolicy {
        allow_member_mentions: request.allow_member_mentions,
        max_mentions_per_post: request
            .max_mentions_per_post
            .unwrap_or(room.max_mentions_per_post),
        max_mention_hops: request.max_mention_hops.unwrap_or(room.max_mention_hops),
        max_member_triggers_per_round: request
            .max_member_triggers_per_round
            .unwrap_or(room.max_member_triggers_per_round),
        max_member_triggers_per_run: request
            .max_member_triggers_per_run
            .unwrap_or(room.max_member_triggers_per_run),
    };
    if policy == old.policy {
        tx.commit().await.map_err(db)?;
        return Ok(old);
    }
    if !(1..=5).contains(&policy.max_mentions_per_post)
        || !(1..=5).contains(&policy.max_mention_hops)
        || !(1..=12).contains(&policy.max_member_triggers_per_round)
        || !(1..=24).contains(&policy.max_member_triggers_per_run)
    {
        return Err(invalid("Member mention limits are out of range"));
    }
    let after = if policy.allow_member_mentions && !room.allow_member_mentions {
        room.last_public_seq
    } else {
        room.mention_enable_after_seq
    };
    let next = expected
        .checked_add(1)
        .ok_or_else(|| invalid("Member mention policy revision exhausted"))?;
    let updated = tx
        .execute(sql(
            "UPDATE group_chat_room_state SET allow_member_mentions=?, mention_policy_rev=?,
         mention_enable_after_seq=?, max_mentions_per_post=?, max_mention_hops=?,
         max_member_triggers_per_round=?, max_member_triggers_per_run=?
         WHERE room_id=? AND mention_policy_rev=?",
            [
                policy.allow_member_mentions.into(),
                next.into(),
                after.into(),
                policy.max_mentions_per_post.into(),
                policy.max_mention_hops.into(),
                policy.max_member_triggers_per_round.into(),
                policy.max_member_triggers_per_run.into(),
                room_id.as_str().into(),
                expected.into(),
            ],
        ))
        .await
        .map_err(db)?;
    if updated.rows_affected() != 1 {
        return Err(AppCommandError::new(
            AppErrorCode::MentionPolicyRevConflict,
            "The member mention policy changed",
        ));
    }
    // A budget edit also invalidates the previous turn grants. Charge every
    // admitted pair even when its execution never reaches the transport.
    revoke_pending(&tx, room_id, None, "mention_disabled").await?;
    let state_rev = room_run::bump(&tx, room_id).await?;
    authority::bump_projection(&tx).await?;
    tx.commit().await.map_err(db)?;
    drop(gate);
    crate::acp::delegation::listener::notify_tools_changed();
    notify(&runtime.emitter, room_id);
    authority::project_best_effort(&runtime.conn, &runtime.data_dir).await;
    Ok(GroupChatMentionPolicySnapshot {
        state_rev: state_rev.to_string(),
        mention_policy_rev: next.to_string(),
        mention_enable_after_seq: after.to_string(),
        policy,
    })
}

pub(in crate::group_chat) async fn revoke_pending(
    tx: &DatabaseTransaction,
    room_id: &str,
    run_id: Option<&str>,
    reason: &str,
) -> Result<(), AppCommandError> {
    // Only a pre-handoff reservation may be released here. Its anchor
    // proves the owner, fence and lease group for all covered paths.
    tx.execute(sql(
        "UPDATE delegation_workspace_lease SET released_at=?
         WHERE released_at IS NULL AND holder_kind='foreground' AND lease_group_id IN (
            SELECT l.lease_group_id FROM room_delivery_receipt d
            JOIN delegation_workspace_lease l ON l.lease_id=d.lease_ref AND l.fence=d.lease_fence
              AND l.owner_instance=d.owner_instance
              AND l.holder_kind='foreground'
            WHERE d.room_id=? AND (? IS NULL OR d.run_id=?)
              AND d.origin='member_mention' AND d.status='reserved'
         )",
        [now().into(), room_id.into(), run_id.into(), run_id.into()],
    ))
    .await
    .map_err(db)?;
    tx.execute(sql(
        "UPDATE room_delivery_receipt SET status=?, reason_code=?, updated_at=?
         WHERE room_id=? AND (? IS NULL OR run_id=?)
           AND origin='member_mention' AND status IN ('queued','reserved')",
        [
            if reason == "mention_disabled" {
                "canceled_policy"
            } else {
                "canceled"
            }
            .into(),
            reason.into(),
            now().into(),
            room_id.into(),
            run_id.into(),
            run_id.into(),
        ],
    ))
    .await
    .map_err(db)?;
    Ok(())
}

pub(super) fn permits(room: &rooms::Model, run: &runs::Model, granted: Option<i64>) -> bool {
    room.lifecycle == "active"
        && run.state == "active"
        && matches!(run.blind_state.as_str(), "off" | "published")
        && room.allow_member_mentions
        && granted == Some(room.mention_policy_rev)
}

pub(super) fn delivery_permitted(
    room: &rooms::Model,
    run: &runs::Model,
    d: &receipts::Model,
) -> bool {
    d.origin != "member_mention"
        || (permits(room, run, d.policy_rev)
            && d.trigger_seq
                .is_some_and(|seq| seq > room.mention_enable_after_seq))
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StoredFeedback {
    pub(super) rejections: Vec<GroupChatMentionRejection>,
    pub(super) max_hops: i32,
}

impl StoredFeedback {
    pub(super) fn from_message(message: &messages::Model) -> Option<Self> {
        serde_json::from_str(&message.mentions_json).ok()
    }
}

pub(super) async fn accepted_by_source(
    conn: &impl ConnectionTrait,
    room_id: &str,
    run_ids: impl IntoIterator<Item = String>,
    source_ids: &[String],
) -> Result<Vec<receipts::Model>, AppCommandError> {
    if source_ids.is_empty() {
        return Ok(Vec::new());
    }
    receipts::Entity::find()
        .filter(receipts::Column::RoomId.eq(room_id))
        .filter(receipts::Column::RunId.is_in(run_ids))
        .filter(receipts::Column::Origin.eq("member_mention"))
        .filter(receipts::Column::SourceMessageId.is_in(source_ids.iter().cloned()))
        .order_by_asc(receipts::Column::TargetMemberId)
        .all(conn)
        .await
        .map_err(db)
}

pub(super) async fn project_messages(
    tx: &DatabaseTransaction,
    room_id: &str,
    rows: Vec<messages::Model>,
) -> Result<Vec<GroupChatTimelineMessage>, AppCommandError> {
    use std::collections::HashMap;

    let source_ids: Vec<_> = rows
        .iter()
        .filter(|m| m.mentions_json.starts_with('{'))
        .map(|m| m.message_id.clone())
        .collect();
    let run_ids: HashSet<_> = rows.iter().map(|m| m.run_id.clone()).collect();
    let mut by_source = HashMap::<String, Vec<GroupChatDelivery>>::new();
    for d in accepted_by_source(tx, room_id, run_ids.iter().cloned(), &source_ids).await? {
        if let Some(source) = d.source_message_id.clone() {
            by_source.entry(source).or_default().push(delivery(d));
        }
    }
    let turn_keys: HashSet<_> = rows
        .iter()
        .filter_map(|m| m.source_turn_key.clone())
        .collect();
    let mut relays = HashMap::new();
    if !turn_keys.is_empty() {
        let deliveries = receipts::Entity::find()
            .filter(receipts::Column::RoomId.eq(room_id))
            .filter(receipts::Column::RunId.is_in(run_ids))
            .filter(receipts::Column::Origin.eq("member_mention"))
            .filter(receipts::Column::PairLow.is_not_null())
            .filter(receipts::Column::TurnKey.is_in(turn_keys))
            .all(tx)
            .await
            .map_err(db)?;
        let source_ids: HashSet<_> = deliveries
            .iter()
            .filter_map(|d| d.source_message_id.clone())
            .collect();
        let mut sources = HashMap::new();
        if !source_ids.is_empty() {
            for source in messages::Entity::find()
                .filter(messages::Column::RoomId.eq(room_id))
                .filter(messages::Column::Visibility.eq("public"))
                .filter(messages::Column::MessageId.is_in(source_ids))
                .all(tx)
                .await
                .map_err(db)?
            {
                sources.insert(source.message_id.clone(), source);
            }
        }
        for d in deliveries {
            let source = d.source_message_id.as_ref().and_then(|id| sources.get(id));
            if let (Some(turn), Some(source), Some(member), Some(seq)) =
                (d.turn_key, source, d.source_member_id, d.trigger_seq)
            {
                let Some(feedback) = StoredFeedback::from_message(source) else {
                    continue;
                };
                let name = serde_json::from_str::<serde_json::Value>(&source.sender_snapshot_json)
                    .ok()
                    .and_then(|snapshot| snapshot["name"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| member.clone());
                relays.insert(
                    (d.run_id, d.target_member_id, turn),
                    GroupChatMentionRelay {
                        source_message_id: source.message_id.clone(),
                        source_seq: seq.to_string(),
                        source_member_id: member,
                        source_member_name: name,
                        hop_depth: d.hop_depth,
                        max_hops: feedback.max_hops,
                    },
                );
            }
        }
    }
    Ok(rows
        .into_iter()
        .map(|row| {
            let mut m = message(row);
            if let (Some(member), Some(turn)) = (&m.member_id, &m.source_turn_key) {
                // One turn can publish multiple posts, all replying to the same source.
                m.mention_relay = relays
                    .get(&(m.run_id.clone(), member.clone(), turn.clone()))
                    .cloned();
            }
            m.mention_deliveries = by_source.remove(&m.message_id).unwrap_or_default();
            m
        })
        .collect())
}

fn rejected(target: Option<&str>, code: &str, http_status: u16) -> GroupChatMentionRejection {
    GroupChatMentionRejection {
        target_member_id: target.map(str::to_owned),
        code: code.into(),
        http_status,
    }
}

pub(super) async fn has_final_capacity(
    tx: &DatabaseTransaction,
    run: &runs::Model,
    member_id: &str,
) -> Result<bool, AppCommandError> {
    let posts = messages::Entity::find()
        .filter(messages::Column::RoomId.eq(&run.room_id))
        .filter(messages::Column::RunId.eq(&run.run_id));
    Ok(posts.clone().count(tx).await.map_err(db)?
        + remaining(tx, &run.room_id, &run.run_id).await?
        < run.max_posts as u64
        && posts
            .filter(messages::Column::MemberId.eq(member_id))
            .count(tx)
            .await
            .map_err(db)?
            + remaining_finals(tx, &run.room_id, &run.run_id, Some(member_id)).await?
            < run.max_posts_per_member as u64)
}

pub(super) async fn admit(
    tx: &DatabaseTransaction,
    room: &GroupChatRoom,
    run: &runs::Model,
    post: &messages::Model,
    parent_id: &str,
    targets: &[String],
) -> Result<Vec<GroupChatMentionRejection>, AppCommandError> {
    if room.mode != GroupChatMode::Group {
        return Ok(vec![rejected(None, "not_supported_in_team_mode", 422)]);
    }
    let anchor = state(tx, &room.id).await?;
    let parent = receipts::Entity::find_by_id(parent_id)
        .one(tx)
        .await
        .map_err(db)?
        .filter(|d| {
            d.room_id == room.id
                && d.run_id == run.run_id
                && post.member_id.as_deref() == Some(d.target_member_id.as_str())
        });
    let Some(parent) = parent.filter(|d| {
        permits(&anchor, run, d.turn_granted_policy_rev)
            && post.visibility == "public"
            && post
                .seq
                .is_some_and(|seq| seq > anchor.mention_enable_after_seq)
    }) else {
        return Ok(vec![rejected(None, "mention_disabled", 422)]);
    };
    if targets.len() > 64 {
        return Ok(vec![rejected(None, "invalid_input", 400)]);
    }

    let rows = receipts::Entity::find()
        .filter(receipts::Column::RoomId.eq(&room.id))
        .filter(receipts::Column::RunId.eq(&run.run_id))
        .filter(receipts::Column::Origin.eq("member_mention"))
        .all(tx)
        .await
        .map_err(db)?;
    let mut used_run = rows.iter().filter(|d| d.pair_low.is_some()).count() as i32;
    let mut used_round = rows
        .iter()
        .filter(|d| d.pair_low.is_some() && d.round_no == run.round_no)
        .count() as i32;
    let mut lead_used = rows
        .iter()
        .any(|d| d.target_member_id == room.lead.id && d.pair_low.is_none());
    let sender = parent.target_member_id.as_str();
    let mut ancestors = HashSet::new();
    let mut cursor = Some(&parent);
    let mut visited = HashSet::new();
    while let Some(receipt) = cursor.filter(|d| visited.insert(d.receipt_id.as_str())) {
        ancestors.insert(receipt.target_member_id.as_str());
        ancestors.extend(receipt.source_member_id.as_deref());
        cursor = receipt
            .parent_trigger_id
            .as_deref()
            .and_then(|id| rows.iter().find(|d| d.receipt_id == id));
    }
    let mut edges: Vec<(&str, &str)> = rows
        .iter()
        .filter(|d| d.pair_low.is_some())
        .filter_map(|d| Some((d.source_member_id.as_deref()?, d.target_member_id.as_str())))
        .collect();
    let mut seen = HashSet::new();
    let mut fanout = 0;
    let mut rejections = Vec::new();
    for target in targets.iter().map(String::as_str) {
        let lead = target == room.lead.id;
        let depth = parent.hop_depth + i64::from(!lead);
        let pair = if sender < target {
            (sender, target)
        } else {
            (target, sender)
        };
        let failure = if !seen.insert(target) {
            Some(("mention_duplicate", 409))
        } else if target == sender || member(room, target).is_none() {
            Some(("mention_invalid_target", 422))
        } else if lead {
            lead_used.then_some(("mention_lead_already_requested", 409))
        } else if edges.iter().any(|&(a, b)| (a, b) == pair || (b, a) == pair) {
            Some(("mention_pair_used", 409))
        } else if ancestors.contains(target) || reaches(&edges, target, sender) {
            // Covers every ancestral path, including cycles assembled by
            // independent direct turns in the same run.
            Some(("mention_cycle", 409))
        } else if depth > i64::from(anchor.max_mention_hops) {
            Some(("mention_hop_limit", 422))
        } else if fanout >= anchor.max_mentions_per_post {
            Some(("mention_post_limit", 422))
        } else if used_round >= anchor.max_member_triggers_per_round {
            Some(("mention_round_limit", 422))
        } else if used_run >= anchor.max_member_triggers_per_run {
            Some(("mention_run_limit", 422))
        } else {
            None
        };
        if let Some((code, status)) = failure {
            rejections.push(rejected(
                member(room, target).map(|m| m.id.as_str()),
                code,
                status,
            ));
            continue;
        }

        let seq = post.seq.expect("mention source is public");
        // Keep capacity for existing final replies and for the new target.
        // This bound is separate from the Phase C counters.
        if !has_final_capacity(tx, run, target).await? {
            rejections.push(rejected(Some(target), "room_budget_exhausted", 422));
            continue;
        }
        let request_id = format!(
            "{}:{}",
            if lead {
                "member-summary"
            } else {
                "member-mention"
            },
            post.message_id
        );
        let ts = now();
        receipts::ActiveModel {
            receipt_id: Set(Uuid::new_v4().to_string()),
            room_id: Set(room.id.clone()),
            run_id: Set(run.run_id.clone()),
            round_no: Set(run.round_no),
            target_member_id: Set(target.into()),
            request_id: Set(request_id),
            request_hash: Set(parent.request_hash.clone()),
            origin: Set("member_mention".into()),
            binding_rev: Set(anchor.binding_rev),
            source_message_id: Set(Some(post.message_id.clone())),
            source_member_id: Set(Some(sender.into())),
            parent_trigger_id: Set(Some(parent.receipt_id.clone())),
            hop_depth: Set(depth),
            policy_rev: Set(Some(anchor.mention_policy_rev)),
            pair_low: Set((!lead).then(|| pair.0.into())),
            pair_high: Set((!lead).then(|| pair.1.into())),
            trigger_seq: Set(Some(seq)),
            turn_key: Set(Some(Uuid::new_v4().to_string())),
            created_at: Set(ts.clone()),
            updated_at: Set(ts),
            ..Default::default()
        }
        .insert(tx)
        .await
        .map_err(db)?;
        if lead {
            lead_used = true;
        } else {
            edges.push((sender, target));
            fanout += 1;
            used_round += 1;
            used_run += 1;
        }
    }
    Ok(rejections)
}

fn reaches(edges: &[(&str, &str)], from: &str, to: &str) -> bool {
    let mut seen = HashSet::new();
    let mut pending = vec![from];
    while let Some(node) = pending.pop() {
        if node == to {
            return true;
        }
        if seen.insert(node) {
            pending.extend(edges.iter().filter_map(|&(a, b)| (a == node).then_some(b)));
        }
    }
    false
}

/// The room's run is deliberately kept independent from the model's text.
pub(super) fn instructions(
    room: &GroupChatRoom,
    anchor: &rooms::Model,
    d: &receipts::Model,
) -> Option<String> {
    if room.mode != GroupChatMode::Group || d.target_member_id == room.lead.id {
        return None;
    }
    let ids: Vec<_> = room
        .members
        .iter()
        .filter(|m| m.id != d.target_member_id)
        .map(|m| &m.id)
        .collect();
    Some(format!(
        "Use group_chat_post with mentionMemberIds only when a member should reply. Active member IDs: {}. Remaining relay hops: {}. At most {} member recipients per post. To request a summary without using a hop, use the lead ID {}.",
        json!(ids), (i64::from(anchor.max_mention_hops) - d.hop_depth).max(0),
        anchor.max_mentions_per_post, json!(room.lead.id)
    ))
}
