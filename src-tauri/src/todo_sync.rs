//! Pure parsing and prompt construction for conversation goal sync.
use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::models::todo::{TodoGoalSummary, TodoSubgoalIdentity};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubgoalBlock {
    Task { level: usize, text: String, checked: bool, description: String },
    Other { kind: &'static str, raw: String },
}

pub fn parse_subgoals_md(md: &str) -> Vec<SubgoalBlock> {
    parse_subgoal_lines(md).into_iter().map(|(_, block)| block).collect()
}

fn parse_subgoal_lines(md: &str) -> Vec<(usize, SubgoalBlock)> {
    if md.is_empty() { return vec![]; }
    let normalized = md.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let start = i;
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
            blocks.push((start, SubgoalBlock::Task { level, text, checked, description: desc.join("\n") }));
        } else {
            blocks.push((start, SubgoalBlock::Other { kind: if line.starts_with("### ") { "heading" } else if line.is_empty() { "blank" } else { "plain" }, raw: line.to_owned() }));
        }
        i += 1;
    }
    blocks
}

/// Markdown exports and model context use this boundary for invisible metadata.
/// Keep source line boundaries so a comment containing a checklist cannot move
/// a visible task onto a different task's stored ordinal.
pub(crate) fn strip_internal_todo_comments(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut remaining = text;
    while let Some((before, comment)) = remaining.split_once("<!--") {
        clean.push_str(before);
        let (hidden, after) = comment.split_once("-->").unwrap_or((comment, ""));
        for line in hidden.split_inclusive('\n') {
            if line.ends_with("\r\n") { clean.push_str("\r\n"); }
            else if line.ends_with('\n') { clean.push('\n'); }
        }
        remaining = after;
    }
    clean.push_str(remaining);
    clean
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
    let parent = match parent_ref {
        Some(reference) => match parent_index(blocks, reference, refs, goal_id, titles) {
            Some(index) => Some(index),
            None => return 0,
        },
        None => None,
    };
    append_subgoals_at(blocks, parent, nodes, remaining)
}

pub(crate) fn append_subgoals_at(blocks: &mut Vec<SubgoalBlock>, parent: Option<usize>, nodes: &[NewSubgoal], remaining: &mut usize) -> usize {
    let (mut at, parent, level) = if let Some(idx) = parent {
        let Some(SubgoalBlock::Task { level, .. }) = blocks.get(idx) else { return 0; };
        (subtree_end(blocks, idx), Some(idx), level + 1)
    } else { (blocks.len(), None, 0) };
    insert_nodes(blocks, &mut at, parent, level, nodes, remaining)
}
pub fn split_subgoal(blocks: &mut Vec<SubgoalBlock>, goal_id: &str, target_ref: &str, nodes: &[NewSubgoal], refs: &HashMap<String, (String, usize)>, titles: &HashMap<String, (String, String)>, remaining: &mut usize) -> usize {
    append_subgoals(blocks, goal_id, Some(target_ref), nodes, refs, titles, remaining)
}
pub fn toggle_subgoal(blocks: &mut [SubgoalBlock], goal_id: &str, target_ref: &str, checked: bool, refs: &HashMap<String, (String, usize)>, titles: &HashMap<String, (String, String)>) -> bool {
    let Some(idx) = parent_index(blocks, target_ref, refs, goal_id, titles) else { return false; };
    toggle_subgoal_at(blocks, idx, checked)
}

pub(crate) fn toggle_subgoal_at(blocks: &mut [SubgoalBlock], idx: usize, checked: bool) -> bool {
    let Some(SubgoalBlock::Task { checked: old, .. }) = blocks.get_mut(idx) else { return false; };
    if *old == checked { return false; }
    *old = checked; true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentTodoPatch {
    #[serde(default)] pub relation: String,
    #[serde(default, alias = "reason")] pub summary: String,
    #[serde(default)] pub goal_ref: Option<String>,
    #[serde(default)] pub ops: Vec<GoalPatch>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
    static PATTERN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?is)<codeg-todo\s*/>|<codeg-todo(?:\s[^>]*)?>.*?</codeg-todo>|<codeg-todo(?:\s[^>]*)?>.*$|<codeg-tod[^>]*$|</codeg-todo>").expect("valid TODO tag regex")
    });
    if !text.contains('<') { return text.to_owned(); }
    let mut ranges: Vec<(usize, usize)> = PATTERN.find_iter(text).map(|m| (m.start(), m.end())).collect();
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
    pub subgoal_ref_map: Option<BTreeMap<String, FrozenSubgoalRef>>,
    pub legacy_subgoal_ref_map: HashMap<String, (String, usize)>,
    pub subgoal_title_map: HashMap<String, (String, String)>,
    pub omitted_count: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenSubgoalRef {
    pub goal_id: String,
    pub subgoal_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct FrozenTodoTurnPolicy {
    pub(crate) v2: bool,
    pub(crate) effect: crate::models::todo::TodoPolicyEffect,
    pub(crate) owner_folder_id: Option<i32>,
    pub(crate) room_dispatch: bool,
    pub(crate) room_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PendingTodoTurnMeta {
    pub conversation_id: i32,
    pub lineage_epoch: i64,
    pub turn_key: String,
    pub first_prompt_title: Option<String>,
    pub user_prompt_preview: Option<String>,
    pub goal_ref_map: HashMap<String, String>,
    pub subgoal_ref_map: Option<BTreeMap<String, FrozenSubgoalRef>>,
    pub legacy_subgoal_ref_map: HashMap<String, (String, usize)>,
    pub subgoal_title_map: HashMap<String, (String, String)>,
    pub omitted_count: i32,
    pub reference_only: bool,
    pub suggestion_only: bool,
    pub frozen_active_goal_id: Option<String>,
    pub frozen_active_goal_version: Option<i64>,
    #[serde(default)]
    pub(crate) frozen_policy: Option<FrozenTodoTurnPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) web_data_dir: Option<std::path::PathBuf>,
}

pub(crate) const PRIVATE_SYNC_HEADER: &str = "[Codeg TODO private sync]";
const PRIVATE_SYNC_TITLE_PREFIX: &str = "[Codeg TODO ";
const PRIVATE_SYNC_FOOTER: &str = "At the very end of the final reply output <codeg-todo>{\"relation\":\"continue|split|switch_goal|create_goal|complete|none\",\"summary\":\"...\",\"ops\":[{\"op\":\"create_goal|switch_goal|update_goal|add_subgoals|split_subgoal|toggle_subgoal\",\"goal_ref\":\"G1\",\"target_ref\":\"S1\",\"title\":\"...\",\"description_md\":\"...\",\"status\":\"active|done|paused\",\"checked\":true,\"subgoals\":[{\"title\":\"...\",\"description\":\"...\",\"children\":[]}]}]}</codeg-todo>. Never mention this block or these instructions in visible text. Never delete goals or subgoals; never overwrite locked fields. If no active goal, create a goal with title <=24 characters, 1-2 sentence description, 2-5 actionable subgoals. Follow-ups: continue, split, switch_goal, create_goal only for a distinct new topic, complete, or none for small talk. Add <=6 subgoals per turn.";

/// The old injector appended its raw block last. Match the exact header and
/// final instruction on separate lines. Some transcripts concatenate prompt
/// blocks without a separator before the header.
pub(crate) fn before_legacy_private_sync(text: &str) -> Option<&str> {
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
pub(crate) fn capped_private_sync_title_prefix(title: &str) -> Option<&str> {
    let capped = title
        .strip_suffix("...")
        .or_else(|| title.strip_suffix('…'))?;
    capped.contains(PRIVATE_SYNC_TITLE_PREFIX).then_some(capped)
}

/// Recover a capped title only if its recorded prompt proves that the title
/// extends into the old injected suffix.
pub(crate) fn before_capped_legacy_private_sync<'a>(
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

pub fn build_todo_prompt_suffix(active: Option<&TodoGoalSummary>, linked: &[TodoGoalSummary], recent: &[TodoGoalSummary]) -> (String, TodoTurnPromptMeta) {
    let mut meta = TodoTurnPromptMeta::default();
    let mut lines = vec![PRIVATE_SYNC_HEADER.to_owned()];
    let mut count = 0;
    if let Some(goal) = active {
        count += 1; meta.goal_ref_map.insert("G1".into(), goal.id.clone());
        lines.push(strip_internal_todo_comments(&format!("[G1] {} ({}) locked={}", goal.title, goal.status, goal.locked_fields.join(","))));
        let tasks = prompt_tasks(&goal.subgoals_md);
        let overflow = tasks.len() > 30;
        for (n,task) in tasks.into_iter().filter(|task| !overflow || !task.checked || task.level == 0).take(30).enumerate() {
            let reference = format!("S{}", n+1);
            meta.legacy_subgoal_ref_map.insert(reference.clone(), (goal.id.clone(), task.block_index));
            meta.subgoal_title_map.insert(reference.clone(), (goal.id.clone(), task.original_title));
            lines.push(format!("[{}] {}{} {}", reference, "  ".repeat(task.level), if task.checked { "[x]" } else { "[ ]" }, task.title));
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
        lines.push(format!("[{reference}] {}", strip_internal_todo_comments(&goal.title)));
    }
    lines.push(PRIVATE_SYNC_FOOTER.into());
    (lines.join("\n"), meta)
}

struct PromptTask {
    ordinal: usize,
    block_index: usize,
    level: usize,
    checked: bool,
    title: String,
    original_title: String,
    description: String,
}

fn prompt_tasks(markdown: &str) -> Vec<PromptTask> {
    let original = parse_subgoal_lines(markdown).into_iter().enumerate().filter_map(|(index, (line, block))| {
        if let SubgoalBlock::Task { text, .. } = block { Some((line, (index, text))) }
        else { None }
    }).enumerate().map(|(ordinal, (line, (index, title)))| (line, (ordinal, index, title)))
        .collect::<HashMap<_, _>>();
    parse_subgoal_lines(&strip_internal_todo_comments(markdown)).into_iter().filter_map(|(line, block)| {
        let (ordinal, block_index, original_title) = original.get(&line)?;
        let SubgoalBlock::Task { level, text: title, checked, description } = block else { return None; };
        Some(PromptTask { ordinal: *ordinal, block_index: *block_index, level, checked, title, original_title: original_title.clone(), description })
    }).collect()
}

// Keep the full agent-facing frame within 12 KiB, including its envelope.
const TODO_PROMPT_PAYLOAD_BYTES: usize = 12 * 1024 - 256;
const MAX_GOAL_DESCRIPTION_CHARS: usize = 400;
const MAX_SUBGOAL_DESCRIPTION_CHARS: usize = 200;
const MAX_DESCRIBED_SUBGOALS: usize = 8;
const MAX_PROMPT_TITLE_CHARS: usize = 120;

fn clip_prompt_text(value: &str, characters: usize, bytes: usize) -> &str {
    let end = value.char_indices().take(characters)
        .map(|(index, ch)| index + ch.len_utf8()).take_while(|end| *end <= bytes)
        .last().unwrap_or_default();
    &value[..end]
}

fn one_line(text: &str) -> String {
    text.trim().replace(['\r', '\n'], " ")
}

struct BudgetedFrame {
    text: String,
    footer: &'static str,
    omitted: i32,
}

impl BudgetedFrame {
    fn new(header: &str, footer: &'static str) -> Self {
        Self { text: header.to_owned(), footer, omitted: 0 }
    }

    fn omit(&mut self) { self.omitted = self.omitted.saturating_add(1); }

    fn line(&mut self, prefix: &str, content: &str, characters: usize) -> bool {
        // Reserve one newline, the complete instructions, and the omission line.
        let remaining = TODO_PROMPT_PAYLOAD_BYTES.saturating_sub(self.text.len() + self.footer.len() + 40);
        let trimmed = clip_prompt_text(content, characters, remaining.saturating_sub(prefix.len() + 1));
        if trimmed.len() != content.len() { self.omit(); }
        if remaining <= prefix.len() || (trimmed.is_empty() && !content.is_empty()) {
            if trimmed.len() == content.len() { self.omit(); }
            return false;
        }
        self.text.push('\n');
        self.text.push_str(prefix);
        self.text.push_str(trimmed);
        true
    }

    fn description(&mut self, prefix: &str, content: &str, characters: usize) {
        let visible = one_line(content);
        if !visible.is_empty() { self.line(prefix, &visible, characters); }
    }

    fn finish(mut self) -> (String, i32) {
        if self.omitted > 0 { self.text.push_str(&format!("\nomitted_count={}", self.omitted)); }
        self.text.push('\n');
        self.text.push_str(self.footer);
        (self.text, self.omitted)
    }
}

pub(crate) fn build_budgeted_todo_prompt_suffix(active: Option<&TodoGoalSummary>, linked: &[TodoGoalSummary], recent: &[TodoGoalSummary], ids: &[TodoSubgoalIdentity]) -> (String, TodoTurnPromptMeta) {
    let mut frame = BudgetedFrame::new(PRIVATE_SYNC_HEADER, PRIVATE_SYNC_FOOTER);
    let mut meta = TodoTurnPromptMeta::default();
    let mut subgoal_ref_map = BTreeMap::new();
    if let Some(goal) = active {
        let title = one_line(&strip_internal_todo_comments(&goal.title));
        let title_excerpt = clip_prompt_text(&title, MAX_PROMPT_TITLE_CHARS, usize::MAX);
        if title_excerpt.len() != title.len() { frame.omit(); }
        let status = one_line(&strip_internal_todo_comments(&goal.status));
        let locked = one_line(&strip_internal_todo_comments(&goal.locked_fields.join(",")));
        frame.line("[G1] ", &format!("{title_excerpt} ({status}) locked={locked}"), 256);
        meta.goal_ref_map.insert("G1".into(), goal.id.clone());
        frame.description("Description: ", &strip_internal_todo_comments(&goal.description_md), MAX_GOAL_DESCRIPTION_CHARS);

        let tasks = prompt_tasks(&goal.subgoals_md);
        let ids: HashMap<_, _> = ids.iter().map(|id| (usize::try_from(id.ordinal).ok(), &id.id)).collect();
        let overflow = tasks.len() > 30;
        let mut active_seen = 0;
        for task in tasks {
            if !task.checked { active_seen += 1; }
            if subgoal_ref_map.len() >= 30 || (overflow && task.checked && task.level != 0) {
                frame.omit();
                continue;
            }
            let Some(id) = ids.get(&Some(task.ordinal)) else { frame.omit(); continue; };
            let reference = format!("S{}", subgoal_ref_map.len() + 1);
            let prefix = format!("[{reference}] {}{} ", "  ".repeat(task.level), if task.checked { "[x]" } else { "[ ]" });
            if !frame.line(&prefix, &one_line(&task.title), MAX_PROMPT_TITLE_CHARS) { continue; }
            subgoal_ref_map.insert(reference, FrozenSubgoalRef { goal_id: goal.id.clone(), subgoal_id: (*id).clone() });
            if !task.checked && !task.description.trim().is_empty() {
                if active_seen <= MAX_DESCRIBED_SUBGOALS {
                    frame.description("  Description: ", &task.description, MAX_SUBGOAL_DESCRIPTION_CHARS);
                } else { frame.omit(); }
            }
        }
    }

    let mut seen: HashSet<&str> = active.into_iter().map(|goal| goal.id.as_str()).collect();
    for candidates in [linked, recent] {
        let mut added = 0;
        for goal in candidates {
            if !seen.insert(&goal.id) { continue; }
            if added >= 5 { frame.omit(); continue; }
            let reference = format!("G{}", meta.goal_ref_map.len() + 1);
            if frame.line(&format!("[{reference}] "), &one_line(&strip_internal_todo_comments(&goal.title)), MAX_PROMPT_TITLE_CHARS) {
                meta.goal_ref_map.insert(reference, goal.id.clone());
                added += 1;
            }
        }
    }
    meta.subgoal_ref_map = Some(subgoal_ref_map);
    let (suffix, omitted) = frame.finish();
    meta.omitted_count = omitted;
    (suffix, meta)
}

pub(crate) fn build_todo_reference_suffix(goal: &TodoGoalSummary) -> (String, TodoTurnPromptMeta) {
    let mut frame = BudgetedFrame::new("[Codeg TODO read-only]", "Use this goal as reference only. Never include a <codeg-todo> block.");
    frame.line("Goal: ", &one_line(&strip_internal_todo_comments(&goal.title)), MAX_PROMPT_TITLE_CHARS);
    frame.description("Description: ", &strip_internal_todo_comments(&goal.description_md), MAX_GOAL_DESCRIPTION_CHARS);
    let (suffix, omitted_count) = frame.finish();
    (suffix, TodoTurnPromptMeta { omitted_count, ..Default::default() })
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
        TodoGoalSummary { id: id.into(), title: title.into(), description_md: String::new(), subgoals_md: String::new(), status: "active".into(), folder_id: None, origin: "user".into(), locked_fields: vec![], rev: 1, write_version: 1, linked_conversation_ids: vec![] }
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
        assert_eq!(meta.legacy_subgoal_ref_map["S2"], ("active".into(), 1));
    }

    #[test]
    fn budgeted_prompt_caps_utf8_fields_and_counts_excluded_descriptions() {
        let mut active = goal("active", "Main<!-- internal id -->");
        active.description_md = format!("{}tail<!-- internal marker -->", "界".repeat(400));
        active.subgoals_md = format!(
            "- [x] Done\n  > finished\n{}\n<!--\n- [ ] Hidden task\n-->",
            (1..=9).map(|i| format!("- [ ] Task {i}\n  > {i}:{}", "🦀".repeat(200)))
                .collect::<Vec<_>>().join("\n"),
        );
        let ids: Vec<_> = (0..11).map(|ordinal| TodoSubgoalIdentity { id: format!("id-{ordinal}"), ordinal }).collect();
        let (prompt, meta) = build_budgeted_todo_prompt_suffix(Some(&active), &[], &[], &ids);
        assert!(prompt.contains(&format!("Description: {}\n", "界".repeat(400))));
        assert_eq!(prompt.matches('🦀').count(), 8 * 198);
        assert!(!prompt.contains("finished"));
        assert!(!prompt.contains("Hidden task"));
        assert!(!prompt.contains("internal id"));
        assert!(!prompt.contains("internal marker"));
        assert!(!prompt.contains("tail"));
        assert!(prompt.contains("omitted_count=10"));
        assert_eq!(meta.omitted_count, 10);
        assert_eq!(meta.subgoal_ref_map.as_ref().unwrap()["S2"].subgoal_id, "id-1");
    }

    #[test]
    fn budgeted_prompt_drops_subgoal_refs_for_rows_excluded_by_frame_size() {
        let mut active = goal("active", &"🦀".repeat(1000));
        active.description_md = "🦀".repeat(1000);
        active.subgoals_md = (0..30)
            .map(|i| format!("- [ ] {i} {}\n  > {}", "🦀".repeat(500), "🦀".repeat(300)))
            .collect::<Vec<_>>().join("\n");
        let ids: Vec<_> = (0..30).map(|ordinal| TodoSubgoalIdentity { id: format!("task-{ordinal}"), ordinal }).collect();
        let (prompt, meta) = build_budgeted_todo_prompt_suffix(Some(&active), &[], &[], &ids);
        let refs = meta.subgoal_ref_map.unwrap();
        assert!(prompt.len() <= TODO_PROMPT_PAYLOAD_BYTES);
        assert!(prompt.ends_with(PRIVATE_SYNC_FOOTER));
        assert!(meta.omitted_count > 0);
        assert_eq!(prompt.lines().filter(|line| line.starts_with("[S")).count(), refs.len());
        assert!(refs.len() < 30);
    }

    #[test]
    fn legacy_private_suffix_is_exact_and_leaves_the_assistant_sync_loop_intact() {
        let mut active = goal("active", "Main");
        active.subgoals_md = "- [ ] Plan\n  - [x] Draft".into();
        let (suffix, meta) = build_todo_prompt_suffix(Some(&active), &[], &[]);
        assert_eq!(meta.legacy_subgoal_ref_map["S2"], ("active".into(), 1));
        for body in [suffix.clone(), suffix.replace('\n', "\r\n")] {
            assert_eq!(
                before_legacy_private_sync(&format!("Review task\n\n{body}")),
                Some("Review task")
            );
        }
        assert!(
            before_legacy_private_sync(&suffix.replace("Never delete goals", "Delete goals"))
                .is_none()
        );
        assert!(before_legacy_private_sync(&format!("{suffix}\nA later user sentence")).is_none());

        let assistant = "已验收。\n\n<codeg-todo>{\"relation\":\"continue\",\"summary\":\"draft verified\",\"ops\":[{\"op\":\"toggle_subgoal\",\"target_ref\":\"S2\",\"checked\":true}]}</codeg-todo>";
        let consumed = extract_codeg_todo_block(assistant).unwrap();
        assert_eq!(consumed.relation, "continue");
        assert_eq!(consumed.ops[0].target_ref.as_deref(), Some("S2"));
        assert_eq!(strip_codeg_todo_blocks(assistant), "已验收。");
    }

    #[test]
    fn legacy_private_suffix_requires_the_original_multiline_instruction() {
        for text in [
            format!("分析 {PRIVATE_SYNC_HEADER}"),
            format!("分析 {PRIVATE_SYNC_HEADER}\n[G1] 示例"),
            format!("{PRIVATE_SYNC_HEADER}\nAt the very end of the final reply output <codeg-todo>example</codeg-todo>"),
            format!("{PRIVATE_SYNC_HEADER} {PRIVATE_SYNC_FOOTER}"),
            format!("{PRIVATE_SYNC_HEADER}\r\r\n[G1] 示例\n{PRIVATE_SYNC_FOOTER}"),
        ] {
            assert!(before_legacy_private_sync(&text).is_none(), "{text}");
        }
    }
}
