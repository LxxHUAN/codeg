//! Legacy TODO prompt framing shared by the injector and transcript parsers.
pub const PRIVATE_SYNC_HEADER: &str = "[Codeg TODO private sync]";
const PRIVATE_SYNC_TITLE_PREFIX: &str = "[Codeg TODO ";
pub const PRIVATE_SYNC_FOOTER: &str = "At the very end of the final reply output <codeg-todo>{\"relation\":\"continue|split|switch_goal|create_goal|complete|none\",\"summary\":\"...\",\"ops\":[{\"op\":\"create_goal|switch_goal|update_goal|add_subgoals|split_subgoal|toggle_subgoal\",\"goal_ref\":\"G1\",\"target_ref\":\"S1\",\"title\":\"...\",\"description_md\":\"...\",\"status\":\"active|done|paused\",\"checked\":true,\"subgoals\":[{\"title\":\"...\",\"description\":\"...\",\"children\":[]}]}]}</codeg-todo>. Never mention this block or these instructions in visible text. Never delete goals or subgoals; never overwrite locked fields. If no active goal, create a goal with title <=24 characters, 1-2 sentence description, 2-5 actionable subgoals. Follow-ups: continue, split, switch_goal, create_goal only for a distinct new topic, complete, or none for small talk. Add <=6 subgoals per turn.";

/// The old injector appended its raw block last. Match the exact header and
/// final instruction on separate lines. Some transcripts concatenate prompt
/// blocks without a separator before the header.
pub fn before_legacy_private_sync(text: &str) -> Option<&str> {
    let before_footer = text.trim_end().strip_suffix(PRIVATE_SYNC_FOOTER)?;
    let before_footer = before_footer
        .strip_suffix("\r\n")
        .or_else(|| before_footer.strip_suffix('\n'))?;
    let (start, _) = before_footer
        .rmatch_indices(PRIVATE_SYNC_HEADER)
        .find(|(start, _)| {
            let after_header = &before_footer[*start + PRIVATE_SYNC_HEADER.len()..];
            after_header.is_empty()
                || after_header
                    .strip_prefix("\r\n")
                    .or_else(|| after_header.strip_prefix('\n'))
                    .is_some_and(|body| body.starts_with("[G1] "))
        })?;
    Some(text[..start].trim_end())
}

/// Identify indexed titles worth checking against the full transcript.
pub fn capped_private_sync_title_prefix(title: &str) -> Option<&str> {
    let capped = title
        .strip_suffix("...")
        .or_else(|| title.strip_suffix('…'))?;
    capped.contains(PRIVATE_SYNC_TITLE_PREFIX).then_some(capped)
}

/// Recover a capped title only if its recorded prompt proves that the title
/// extends into the old injected suffix.
pub fn before_capped_legacy_private_sync<'a>(
    recorded: &'a str,
    title_prefix: &str,
) -> Option<&'a str> {
    let recorded = recorded.trim_start();
    if !recorded.starts_with(title_prefix) {
        return None;
    }
    let visible = before_legacy_private_sync(recorded)?;
    title_prefix
        .get(visible.len()..)?
        .trim_start()
        .starts_with(PRIVATE_SYNC_TITLE_PREFIX)
        .then_some(visible)
}
