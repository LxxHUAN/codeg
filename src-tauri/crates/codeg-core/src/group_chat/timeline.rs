//! Visibility and redaction for cold transcripts (including non-room readers).
use std::borrow::Cow;
use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement};
use crate::app_error::AppCommandError;
const GRANT_PREFIX: &str = "CODEG_GROUP_POST_";

fn sql(query: &str, values: impl IntoIterator<Item = sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Sqlite, query, values)
}

fn db(error: DbErr) -> AppCommandError {
    AppCommandError::from(crate::db::error::DbError::from(error))
}

pub async fn session_read_blocked(
    conn: &impl ConnectionTrait,
    conversation_id: i32,
) -> Result<bool, AppCommandError> {
    Ok(conn.query_one_raw(sql(
        "SELECT 1 FROM room_run AS run
         WHERE run.blind_state IN ('private', 'void') AND (
            EXISTS (SELECT 1 FROM room_delivery_receipt AS d JOIN room_member_session AS b ON b.binding_id=d.binding_id
                    WHERE d.room_id=run.room_id AND d.run_id=run.run_id AND b.conversation_id=?)
            OR EXISTS (SELECT 1 FROM delegation_task AS t WHERE t.room_id=run.room_id AND t.run_id=run.run_id AND t.child_conversation_id=?)
            OR EXISTS (SELECT 1 FROM group_chat_message AS m WHERE m.room_id=run.room_id AND m.run_id=run.run_id
                       AND m.source_conversation_id=? AND m.visibility<>'public')
         ) LIMIT 1",
        [conversation_id.into(), conversation_id.into(), conversation_id.into()],
    )).await.map_err(db)?.is_some())
}

/// Native tools may echo part of their prompt or arguments into the transcript.
pub fn redact_turn_grants(text: &str) -> Cow<'_, str> {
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

fn redact(text: &mut String) {
    if let Cow::Owned(display) = redact_turn_grants(text) {
        *text = display;
    }
}

pub fn redact_grant_values(value: &mut serde_json::Value) {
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
pub fn redact_grant_turns(turns: &mut [crate::models::MessageTurn]) {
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
