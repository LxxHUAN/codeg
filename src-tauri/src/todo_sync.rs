//! Pure parsing and prompt construction for conversation goal sync.
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::models::todo::TodoGoalSummary;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubgoalBlock {
    Task { level: usize, text: String, checked: bool, description: String },
    Other { kind: &'static str, raw: String },
}

pub fn parse_subgoals_md(md: &str) -> Vec<SubgoalBlock> {
    if md.is_empty() { return vec![]; }
    let normalized = md.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let spaces = line.bytes().take_while(|c| *c == b' ').count();
        let task = spaces <= 8 && spaces % 2 == 0 &&
            (line[spaces..].starts_with("- [ ] ") || line[spaces..].starts_with("- [x] ") || line[spaces..].starts_with("- [X] "));
        if task {
            let level = spaces / 2;
            let checked = !line[spaces..].starts_with("- [ ] ");
            let text = line[spaces + 6..].to_owned();
            let mut desc = Vec::new();
            while i + 1 < lines.len() {
                let next = lines[i + 1];
                let nspaces = next.bytes().take_while(|c| *c == b' ').count();
                if nspaces != (level + 1) * 2 || !next[nspaces..].starts_with('>') { break; }
                let rest = &next[nspaces + 1..];
                desc.push(rest.strip_prefix(' ').unwrap_or(rest).to_owned());
                i += 1;
            }
            blocks.push(SubgoalBlock::Task { level, text, checked, description: desc.join("\n") });
        } else {
            blocks.push(SubgoalBlock::Other { kind: if line.starts_with("### ") { "heading" } else if line.is_empty() { "blank" } else { "plain" }, raw: line.to_owned() });
        }
        i += 1;
    }
    blocks
}

pub fn serialize_subgoals_md(blocks: &[SubgoalBlock]) -> String {
    blocks.iter().map(|block| match block {
        SubgoalBlock::Other { raw, .. } => raw.clone(),
        SubgoalBlock::Task { level, text, checked, description } => {
            let level = (*level).min(4);
            let mut line = format!("{}- [{}] {}", "  ".repeat(level), if *checked { "x" } else { " " }, text);
            if !description.is_empty() {
                for desc in description.split('\n') { line.push_str(&format!("\n{}> {}", "  ".repeat(level + 1), desc)); }
            }
            line
        }
    }).collect::<Vec<_>>().join("\n")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct NewSubgoal {
    pub title: String,
    #[serde(default)] pub description: Option<String>,
    #[serde(default)] pub children: Vec<NewSubgoal>,
}

fn normalize_title(s: &str) -> String { s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase() }
fn parent_index(blocks: &[SubgoalBlock], reference: &str, refs: &HashMap<String, (String, usize)>, goal_id: &str, titles: &HashMap<String, (String, String)>) -> Option<usize> {
    let expected_title = titles.get(reference).and_then(|(gid, title)| (gid == goal_id).then_some(title));
    let idx = refs.get(reference).and_then(|(gid, idx)| (gid == goal_id).then_some(*idx));
    if let Some(idx) = idx {
        if matches!(blocks.get(idx), Some(SubgoalBlock::Task { text, .. }) if expected_title.map_or(true, |title| normalize_title(text) == normalize_title(title))) {
            return Some(idx);
        }
    }
    let title = expected_title?;
    let matches_title = |block: &SubgoalBlock| matches!(block, SubgoalBlock::Task { text, .. } if normalize_title(text) == normalize_title(title));
    if let Some(idx) = idx {
        if let Some(offset) = blocks[idx.min(blocks.len())..].iter().position(matches_title) { return Some(idx + offset); }
    }
    blocks.iter().position(matches_title)
}
fn subtree_end(blocks: &[SubgoalBlock], idx: usize) -> usize {
    let Some(SubgoalBlock::Task { level, .. }) = blocks.get(idx) else { return idx; };
    let mut end = idx + 1;
    while end < blocks.len() {
        match &blocks[end] {
            SubgoalBlock::Task { level: l, .. } if l <= level => break,
            SubgoalBlock::Other { kind: "heading" | "plain", .. } => break,
            _ => end += 1,
        }
    }
    end
}
fn insert_nodes(blocks: &mut Vec<SubgoalBlock>, at: &mut usize, parent: Option<usize>, level: usize, nodes: &[NewSubgoal], remaining: &mut usize) -> usize {
    if level > 4 { return 0; }
    let mut added = 0;
    for node in nodes {
        if *remaining == 0 { break; }
        let title = node.title.trim();
        if title.is_empty() { continue; }
        let key = normalize_title(title);
        let start = parent.map_or(0, |idx| idx + 1);
        let end = parent.map_or(blocks.len(), |idx| subtree_end(blocks, idx));
        let duplicate = blocks[start..end].iter().any(|b| {
            matches!(b, SubgoalBlock::Task { level: l, text, .. }
                if *l == level && normalize_title(text) == key)
        });
        if duplicate { continue; }
        let inserted = *at;
        blocks.insert(inserted, SubgoalBlock::Task { level, text: title.to_owned(), checked: false, description: node.description.clone().unwrap_or_default() });
        *at += 1; *remaining -= 1; added += 1;
        added += insert_nodes(blocks, at, Some(inserted), level + 1, &node.children, remaining);
    }
    added
}
pub fn append_subgoals(blocks: &mut Vec<SubgoalBlock>, goal_id: &str, parent_ref: Option<&str>, nodes: &[NewSubgoal], refs: &HashMap<String, (String, usize)>, titles: &HashMap<String, (String, String)>, remaining: &mut usize) -> usize {
    let (mut at, parent, level) = if let Some(reference) = parent_ref {
        let Some(idx) = parent_index(blocks, reference, refs, goal_id, titles) else { return 0; };
        let SubgoalBlock::Task { level, .. } = &blocks[idx] else { return 0; };
        (subtree_end(blocks, idx), Some(idx), level + 1)
    } else { (blocks.len(), None, 0) };
    insert_nodes(blocks, &mut at, parent, level, nodes, remaining)
}
pub fn split_subgoal(blocks: &mut Vec<SubgoalBlock>, goal_id: &str, target_ref: &str, nodes: &[NewSubgoal], refs: &HashMap<String, (String, usize)>, titles: &HashMap<String, (String, String)>, remaining: &mut usize) -> usize {
    append_subgoals(blocks, goal_id, Some(target_ref), nodes, refs, titles, remaining)
}
pub fn toggle_subgoal(blocks: &mut [SubgoalBlock], goal_id: &str, target_ref: &str, checked: bool, refs: &HashMap<String, (String, usize)>, titles: &HashMap<String, (String, String)>) -> bool {
    let Some(idx) = parent_index(blocks, target_ref, refs, goal_id, titles) else { return false; };
    let SubgoalBlock::Task { checked: old, .. } = &mut blocks[idx] else { return false; };
    if *old == checked { return false; }
    *old = checked; true
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AgentTodoPatch {
    #[serde(default)] pub relation: String,
    #[serde(default, alias = "reason")] pub summary: String,
    #[serde(default)] pub goal_ref: Option<String>,
    #[serde(default)] pub ops: Vec<GoalPatch>,
}
#[derive(Debug, Clone, Default, Deserialize)]
pub struct GoalPatch {
    pub op: String,
    #[serde(default)] pub goal_ref: Option<String>,
    #[serde(default)] pub target_ref: Option<String>,
    #[serde(default)] pub parent_ref: Option<String>,
    #[serde(default)] pub title: Option<String>,
    #[serde(default, alias = "description")] pub description_md: Option<String>,
    #[serde(default)] pub status: Option<String>,
    #[serde(default, alias = "children")] pub subgoals: Vec<NewSubgoal>,
    #[serde(default)] pub checked: Option<bool>,
}
pub fn extract_codeg_todo_block(text: &str) -> Option<AgentTodoPatch> {
    let lower = text.to_ascii_lowercase();
    let start = lower.rfind("<codeg-todo>")? + "<codeg-todo>".len();
    let end = lower[start..].find("</codeg-todo>")? + start;
    let mut raw = text[start..end].trim();
    if let Some(fenced) = raw.strip_prefix("```") {
        let (header, body) = fenced.split_once('\n')?;
        if !header.trim().is_empty() && !header.trim().eq_ignore_ascii_case("json") { return None; }
        raw = body.trim().strip_suffix("```")?.trim();
    }
    serde_json::from_str(raw).ok()
}

pub fn strip_codeg_todo_blocks(text: &str) -> String {
    let pattern = regex::Regex::new(r"(?is)<codeg-todo\s*/>|<codeg-todo(?:\s[^>]*)?>.*?</codeg-todo>|<codeg-todo(?:\s[^>]*)?>.*$|<codeg-tod[^>]*$|</codeg-todo>").expect("valid TODO tag regex");
    let mut ranges: Vec<(usize, usize)> = pattern.find_iter(text).map(|m| (m.start(), m.end())).collect();
    let tail_start = ranges.last().map(|(_, end)| *end).unwrap_or(0);
    let tail = text[tail_start..].to_ascii_lowercase();
    let open = "<codeg-todo>";
    for length in ("<codeg-tod".len()..open.len()).rev() {
        if tail.ends_with(&open[..length]) {
            ranges.push((text.len() - length, text.len()));
            break;
        }
    }
    let mut clean = text.to_owned();
    for (start, end) in ranges.into_iter().rev() {
        let (left, right) = clean.split_at(end);
        let before = &left[..start];
        if right.is_empty() {
            clean = before.trim_end().to_owned();
            continue;
        }
        let left_newlines = before.bytes().rev().take_while(|b| *b == b'\n').count();
        let right_newlines = right.bytes().take_while(|b| *b == b'\n').count();
        if left_newlines > 0 && right_newlines > 0 {
            clean = format!("{}{}{}", &before[..before.len() - left_newlines], "\n".repeat(left_newlines.max(right_newlines)), &right[right_newlines..]);
        } else {
            clean = format!("{before}{right}");
        }
    }
    clean
}

#[derive(Debug, Clone, Default)]
pub struct TodoTurnPromptMeta {
    pub goal_ref_map: HashMap<String, String>,
    pub subgoal_ref_map: HashMap<String, (String, usize)>,
    pub subgoal_title_map: HashMap<String, (String, String)>,
}
#[derive(Debug, Clone)]
pub struct PendingTodoTurnMeta {
    pub conversation_id: i32,
    pub turn_key: String,
    pub first_prompt_title: Option<String>,
    pub user_prompt_preview: Option<String>,
    pub goal_ref_map: HashMap<String, String>,
    pub subgoal_ref_map: HashMap<String, (String, usize)>,
    pub subgoal_title_map: HashMap<String, (String, String)>,
}

pub fn build_todo_prompt_suffix(active: Option<&TodoGoalSummary>, linked: &[TodoGoalSummary], recent: &[TodoGoalSummary]) -> (String, TodoTurnPromptMeta) {
    let mut meta = TodoTurnPromptMeta::default();
    let mut lines = vec!["[Codeg TODO private sync]".to_owned()];
    let mut count = 0;
    if let Some(goal) = active {
        count += 1; meta.goal_ref_map.insert("G1".into(), goal.id.clone());
        lines.push(format!("[G1] {} ({}) locked={}", goal.title, goal.status, goal.locked_fields.join(",")));
        let blocks = parse_subgoals_md(&goal.subgoals_md);
        let tasks: Vec<_> = blocks.iter().enumerate().filter_map(|(i,b)| if let SubgoalBlock::Task { level, text, checked, .. } = b { Some((i,*level,text,*checked)) } else { None }).collect();
        let selected: Vec<_> = if tasks.len() > 30 { tasks.iter().filter(|(_,level,_,checked)| !checked || *level == 0).take(30).collect() } else { tasks.iter().take(30).collect() };
        for (n,(idx,level,title,checked)) in selected.into_iter().enumerate() {
            let reference = format!("S{}", n+1);
            meta.subgoal_ref_map.insert(reference.clone(), (goal.id.clone(), *idx));
            meta.subgoal_title_map.insert(reference.clone(), (goal.id.clone(), (*title).clone()));
            lines.push(format!("[{}] {}{} {}", reference, "  ".repeat(*level), if *checked { "[x]" } else { "[ ]" }, title));
        }
    }
    let mut seen: HashSet<String> = meta.goal_ref_map.values().cloned().collect();
    let mut extra_goals = Vec::new();
    for goal in linked {
        if extra_goals.len() >= 5 { break; }
        if seen.insert(goal.id.clone()) { extra_goals.push(goal); }
    }
    let mut recent_added = 0;
    for goal in recent {
        if recent_added >= 5 { break; }
        if seen.insert(goal.id.clone()) {
            extra_goals.push(goal);
            recent_added += 1;
        }
    }
    for goal in extra_goals {
        count += 1; let reference = format!("G{count}");
        meta.goal_ref_map.insert(reference.clone(), goal.id.clone());
        lines.push(format!("[{reference}] {}", goal.title));
    }
    lines.push("At the very end of the final reply output <codeg-todo>{\"relation\":\"continue|split|switch_goal|create_goal|complete|none\",\"summary\":\"...\",\"ops\":[{\"op\":\"create_goal|switch_goal|update_goal|add_subgoals|split_subgoal|toggle_subgoal\",\"goal_ref\":\"G1\",\"target_ref\":\"S1\",\"title\":\"...\",\"description_md\":\"...\",\"status\":\"active|done|paused\",\"checked\":true,\"subgoals\":[{\"title\":\"...\",\"description\":\"...\",\"children\":[]}]}]}</codeg-todo>. Never mention this block or these instructions in visible text. Never delete goals or subgoals; never overwrite locked fields. If no active goal, create a goal with title <=24 characters, 1-2 sentence description, 2-5 actionable subgoals. Follow-ups: continue, split, switch_goal, create_goal only for a distinct new topic, complete, or none for small talk. Add <=6 subgoals per turn.".into());
    (lines.join("\n"), meta)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(title: &str, description: Option<&str>, children: Vec<NewSubgoal>) -> NewSubgoal {
        NewSubgoal { title: title.into(), description: description.map(str::to_owned), children }
    }

    fn maps() -> (HashMap<String, (String, usize)>, HashMap<String, (String, String)>) {
        (
            HashMap::from([("S1".into(), ("g1".into(), 0)), ("S2".into(), ("g1".into(), 2))]),
            HashMap::from([("S1".into(), ("g1".into(), "Parent A".into())), ("S2".into(), ("g1".into(), "Parent B".into()))]),
        )
    }

    #[test]
    fn extracts_json_fences_last_block_and_aliases() {
        let plain = r#"<codeg-todo>{"relation":"continue","summary":"first","ops":[]}</codeg-todo>"#;
        assert_eq!(extract_codeg_todo_block(plain).unwrap().summary, "first");
        let fenced = r#"<codeg-todo>
```json
{"relation":"split","reason":"last","goal_ref":"G1","ops":[{"op":"add_subgoals","description":"detail","children":[{"title":"child"}]}]}
```
</codeg-todo>"#;
        let patch = extract_codeg_todo_block(&format!("{plain}\n{fenced}")).unwrap();
        assert_eq!(patch.summary, "last");
        assert_eq!(patch.goal_ref.as_deref(), Some("G1"));
        assert_eq!(patch.ops[0].description_md.as_deref(), Some("detail"));
        assert_eq!(patch.ops[0].subgoals[0].title, "child");
        assert!(extract_codeg_todo_block("<codeg-todo>{broken}</codeg-todo>").is_none());
        assert!(extract_codeg_todo_block("no block").is_none());
    }

    #[test]
    fn markdown_round_trips_nested_tasks_and_collapsible_descriptions() {
        let md = "### Work\n- [ ] Parent\n  > first\n  > second\n  - [x] Child\n    > child detail\n- [ ] Next";
        let blocks = parse_subgoals_md(md);
        assert_eq!(serialize_subgoals_md(&blocks), md);
        assert!(matches!(&blocks[2], SubgoalBlock::Task { level: 1, checked: true, description, .. } if description == "child detail"));
        assert!(matches!(&blocks[1], SubgoalBlock::Task { description, .. } if description == "first\nsecond"));
    }

    #[test]
    fn append_deduplicates_only_siblings_and_respects_cap() {
        let mut blocks = parse_subgoals_md("- [ ] Parent A\n  - [ ] Shared\n- [ ] Parent B");
        let (refs, titles) = maps();
        let mut remaining = 2;
        assert_eq!(append_subgoals(&mut blocks, "g1", Some("S2"), &[
            node("Shared", Some("other parent"), vec![node("Nested", Some("detail"), vec![])]),
            node("Ignored", None, vec![]),
        ], &refs, &titles, &mut remaining), 2);
        assert_eq!(remaining, 0);
        let md = serialize_subgoals_md(&blocks);
        assert_eq!(md.matches("- [ ] Shared").count(), 2);
        assert!(md.contains("  > other parent\n    - [ ] Nested\n      > detail"));
        assert!(!md.contains("Ignored"));
        let mut more = 2;
        assert_eq!(append_subgoals(&mut blocks, "g1", Some("S2"), &[node(" shared ", None, vec![])], &refs, &titles, &mut more), 0);
        assert_eq!(more, 2);
    }

    #[test]
    fn split_and_toggle_use_goal_scoped_refs() {
        let mut blocks = parse_subgoals_md("- [ ] Parent A\n- [ ] Parent B");
        let (refs, titles) = maps();
        let mut remaining = 3;
        assert_eq!(split_subgoal(&mut blocks, "g1", "S1", &[node("Part", Some("why"), vec![node("Step", None, vec![])])], &refs, &titles, &mut remaining), 2);
        assert!(serialize_subgoals_md(&blocks).contains("  - [ ] Part\n    > why\n    - [ ] Step"));
        assert!(toggle_subgoal(&mut blocks, "g1", "S1", true, &refs, &titles));
        assert!(!toggle_subgoal(&mut blocks, "g1", "S1", true, &refs, &titles));
        assert!(!toggle_subgoal(&mut blocks, "other", "S1", false, &refs, &titles));
        assert!(serialize_subgoals_md(&blocks).starts_with("- [x] Parent A"));
    }

    #[test]
    fn tolerates_spaced_and_mixed_case_json_fences() {
        for header in ["``` json", "```JSON", "```Json", "```"] {
            let text = format!("<codeg-todo>\n{header}\n{{\"relation\":\"continue\",\"ops\":[]}}\n```\n</codeg-todo>");
            assert!(extract_codeg_todo_block(&text).is_some(), "{header}");
        }
    }

    #[test]
    fn strips_todo_tags_without_damaging_markdown_whitespace() {
        let text = "Paragraph A.\n\nParagraph B.\n\n```ts\nconst a = 1\n\nconst b = 2\n```\n\n<codeg-todo>{}</codeg-todo>";
        assert_eq!(strip_codeg_todo_blocks(text), "Paragraph A.\n\nParagraph B.\n\n```ts\nconst a = 1\n\nconst b = 2\n```");
        assert_eq!(strip_codeg_todo_blocks("Para 1.\n\n<codeg-todo>{}</codeg-todo>\n\nPara 2."), "Para 1.\n\nPara 2.");
        assert_eq!(strip_codeg_todo_blocks("Keep</CODEG-TODO> text<codeg-tod"), "Keep text");
        assert_eq!(strip_codeg_todo_blocks("A<codeg-todo/>B<CODEG-TODO />C"), "ABC");
        assert_eq!(strip_codeg_todo_blocks("A\n\n\n<codeg-todo>{}</codeg-todo>\n\n\n\nB"), "A\n\n\n\nB");
    }

    #[test]
    fn split_then_toggle_uses_title_after_index_shift() {
        let mut blocks = parse_subgoals_md("- [ ] Alpha\n- [ ] Beta");
        let refs = HashMap::from([("S1".into(), ("g1".into(), 0)), ("S2".into(), ("g1".into(), 1))]);
        let titles = HashMap::from([("S1".into(), ("g1".into(), "Alpha".into())), ("S2".into(), ("g1".into(), "Beta".into()))]);
        let mut remaining = 2;
        assert_eq!(split_subgoal(&mut blocks, "g1", "S1", &[node("First", None, vec![]), node("Second", None, vec![])], &refs, &titles, &mut remaining), 2);
        assert!(toggle_subgoal(&mut blocks, "g1", "S2", true, &refs, &titles));
        assert_eq!(serialize_subgoals_md(&blocks), "- [ ] Alpha\n  - [ ] First\n  - [ ] Second\n- [x] Beta");
    }

    fn goal(id: &str, title: &str) -> TodoGoalSummary {
        TodoGoalSummary { id: id.into(), title: title.into(), description_md: String::new(), subgoals_md: String::new(), status: "active".into(), folder_id: None, origin: "user".into(), locked_fields: vec![], rev: 1, linked_conversation_ids: vec![] }
    }

    #[test]
    fn prompt_maps_active_subgoals_locked_fields_linked_and_recent() {
        let mut active = goal("active", "Main");
        active.subgoals_md = "- [ ] Plan\n  - [x] Draft".into();
        active.locked_fields = vec!["title".into(), "description_md".into()];
        let linked = goal("linked", "Linked");
        let recent = goal("recent", "Recent");
        let (prompt, meta) = build_todo_prompt_suffix(Some(&active), &[linked.clone()], &[linked, recent]);
        assert!(prompt.contains("[G1] Main (active) locked=title,description_md"));
        assert!(prompt.contains("[S1] [ ] Plan"));
        assert!(prompt.contains("[S2]   [x] Draft"));
        assert!(prompt.contains("[G2] Linked"));
        assert!(prompt.contains("[G3] Recent"));
        assert_eq!(meta.goal_ref_map["G1"], "active");
        assert_eq!(meta.goal_ref_map["G2"], "linked");
        assert_eq!(meta.goal_ref_map["G3"], "recent");
        assert_eq!(meta.subgoal_ref_map["S2"], ("active".into(), 1));
    }
}
