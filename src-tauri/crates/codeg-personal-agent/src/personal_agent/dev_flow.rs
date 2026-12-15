//! Only typed owner requests can opt a change task into development review.
//! Handoff sources are already resolved to their stored origin by named_inputs.
use super::dispatch::ValidDispatch;
use super::messages::TYPED_KEY;
use crate::db::entities::personal_agent_dispatch::DispatchMode;
use crate::db::entities::personal_agent_handoff_source::SourceKind;
use crate::db::service::personal_agent_verification_service::development::Policy;

const INTAKE: &str = include_str!("dev_skills/requirement-acceptance/SKILL.md");

fn command(body: &str) -> Option<&'static str> {
    let (prefix, rest) = body.trim_start().split_once(char::is_whitespace)?;
    if rest.trim().is_empty() {
        return None;
    }
    match prefix {
        "/dev" => Some("[codeg-dev:v1]"),
        "/dev-ui" => Some("[codeg-dev:v1:ui]"),
        _ => None,
    }
}

pub(super) fn owner_sop_note(
    row_id: i32,
    body: &str,
    data: Option<&serde_json::Value>,
) -> Option<String> {
    let marker = command(body)?;
    if !data?.get(TYPED_KEY)?.as_bool()? {
        return None;
    }
    let route = if marker == "[codeg-dev:v1:ui]" {
        "必须执行 UI 验收，首行 [codeg-dev:v1:ui]"
    } else {
        "自主判断是否加 UI 验收，首行 [codeg-dev:v1] 或 [codeg-dev:v1:ui]"
    };
    Some(format!(
        "{INTAKE}\nfor=#{row_id}; sources include #{row_id}; {route}"
    ))
}

pub(super) fn check_dispatch(valid: &ValidDispatch, primary: Option<&str>) -> Result<(), String> {
    // Historical owner messages provide context, not a new opt-in. A
    // clarification keeps the original /dev row as "for" and adds sources.
    let owner = valid
        .sources
        .iter()
        .rev()
        .filter(|s| s.kind == SourceKind::Owner)
        .find(|s| primary.is_none_or(|id| s.input_ref == id));
    let notes = valid.notes.as_deref().unwrap_or_default();
    let Some(marker) = owner.and_then(|s| command(&s.body)) else {
        return if notes.starts_with("[codeg-dev:") {
            Err("Development review requires a typed /dev or /dev-ui request in sources.".into())
        } else {
            Ok(())
        };
    };
    if valid.mode != DispatchMode::Task || valid.report || valid.folder_id.is_none() {
        return Err(
            "Use a change task with an explicit project_id for this development request.".into(),
        );
    }
    let correction = || {
        format!("Use notes starting with {marker}, then one R1 … R8 requirement per line and optional Focus: / Cases: lines.")
    };
    let policy = Policy::from_notes(Some(notes)).ok_or_else(correction)?;
    if marker == "[codeg-dev:v1:ui]" && !policy.ui {
        return Err(correction());
    }
    let hints = notes
        .lines()
        .skip(1)
        .filter(|line| {
            (line.starts_with("Focus: ") || (policy.ui && line.starts_with("Cases: ")))
                && line.chars().count() <= 160
        })
        .count();
    if policy.issue.is_some()
        || hints > 2
        || notes.lines().count() != policy.requirements.len() + hints + 1
    {
        return Err(correction());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_deliberate_owner_commands_get_instructions() {
        let typed = serde_json::json!({"typed":true});
        for text in [
            "hello",
            "/dev",
            "/dev-ui   ",
            "/developer foo",
            "quote /dev run",
        ] {
            assert!(owner_sop_note(1, text, Some(&typed)).is_none());
        }
        assert!(owner_sop_note(1, "/dev fix", None).is_none());
        assert!(owner_sop_note(2, " /dev-ui 修复", Some(&typed))
            .unwrap()
            .contains("[codeg-dev:v1:ui]"));
    }
}
