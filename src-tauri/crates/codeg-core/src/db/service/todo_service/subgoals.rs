use std::collections::{HashMap, HashSet};

use chrono::Utc;
use sea_orm::{ConnectionTrait, DbBackend, FromQueryResult, Statement};
use uuid::Uuid;

use crate::db::{entities::todo_goal, error::DbError};
use crate::models::todo::TodoSubgoalIdentity;
use crate::todo_sync::{parse_subgoals_md, strip_internal_todo_comments, SubgoalBlock};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Source<'a> {
    Stored,
    ExternalMarkdown,
    Visual(&'a [TodoSubgoalIdentity]),
}

#[derive(Debug, PartialEq, Eq)]
struct TaskSnapshot {
    path: Vec<String>,
    level: usize,
    title: String,
    description: String,
    checked: bool,
}

impl TaskSnapshot {
    fn parent(&self) -> &[String] {
        &self.path[..self.path.len() - 1]
    }
}

#[derive(FromQueryResult)]
struct CurrentRow {
    id: String,
    goal_id: String,
    ordinal: i32,
    level: i32,
    title: String,
    description: String,
    checked: bool,
    path_json: String,
}

struct CurrentTask {
    id: String,
    ordinal: i32,
    snapshot: TaskSnapshot,
}

fn snapshots(markdown: &str) -> Vec<TaskSnapshot> {
    let mut heading = String::new();
    let mut parents = Vec::<(usize, String)>::new();
    parse_subgoals_md(markdown)
        .into_iter()
        .filter_map(|block| match block {
            SubgoalBlock::Task {
                level,
                text,
                checked,
                description,
            } => {
                parents.truncate(parents.partition_point(|(depth, _)| *depth < level));
                let title = strip_internal_todo_comments(&text).trim().to_owned();
                let normalized = title
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase();
                parents.push((level, format!("{level}:{normalized}")));
                let mut path = vec![heading.clone()];
                path.extend(parents.iter().map(|(_, title)| title.clone()));
                Some(TaskSnapshot {
                    path,
                    level,
                    title,
                    description: strip_internal_todo_comments(&description).trim().to_owned(),
                    checked,
                })
            }
            SubgoalBlock::Other { kind, raw } => {
                if kind != "blank" {
                    parents.clear();
                }
                if kind == "heading" {
                    heading = strip_internal_todo_comments(&raw).trim().to_lowercase();
                }
                None
            }
        })
        .collect()
}

fn current_task(row: CurrentRow) -> Result<CurrentTask, DbError> {
    let path = serde_json::from_str(&row.path_json)
        .map_err(|error| DbError::Validation(format!("Invalid TODO subgoal path: {error}")))?;
    Ok(CurrentTask {
        id: row.id,
        ordinal: row.ordinal,
        snapshot: TaskSnapshot {
            path,
            level: usize::try_from(row.level)
                .map_err(|_| DbError::Validation("Invalid TODO subgoal level".into()))?,
            title: row.title,
            description: row.description,
            checked: row.checked,
        },
    })
}

fn path_matches<'a>(
    tasks: impl IntoIterator<Item = (usize, &'a TaskSnapshot)>,
) -> HashMap<&'a [String], Vec<usize>> {
    let mut result: HashMap<&[String], Vec<usize>> = HashMap::new();
    for (idx, task) in tasks {
        result.entry(&task.path).or_default().push(idx);
    }
    result
}

fn sibling_counts<'a>(
    tasks: impl IntoIterator<Item = &'a TaskSnapshot>,
) -> HashMap<&'a [String], usize> {
    let mut counts = HashMap::new();
    for task in tasks {
        *counts.entry(task.parent()).or_default() += 1;
    }
    counts
}

fn unique_path(path: &[String], matches: &HashMap<&[String], Vec<usize>>) -> bool {
    // A child of indistinguishable parents cannot be matched by its own name.
    (2..=path.len()).all(|len| matches.get(&path[..len]).is_none_or(|rows| rows.len() == 1))
}

/// All callers hold the transaction containing the goal snapshot or write.
pub async fn active_identities<C: ConnectionTrait>(
    db: &C,
    goal_id: &str,
    markdown: &str,
) -> Result<Vec<TodoSubgoalIdentity>, DbError> {
    reconcile(db, goal_id, markdown, Source::Stored).await
}

pub(super) async fn active_for_goals<C: ConnectionTrait>(
    db: &C,
    rows: &[todo_goal::Model],
) -> Result<HashMap<String, Vec<TodoSubgoalIdentity>>, DbError> {
    let mut known: HashMap<String, Vec<CurrentTask>> = HashMap::new();
    // Stay below SQLite's parameter limit for large goal lists.
    for chunk in rows.chunks(400) {
        let params = vec!["?"; chunk.len()].join(",");
        let query = Statement::from_sql_and_values(
            DbBackend::Sqlite,
            format!(
                "SELECT id, goal_id, ordinal, level, title, description, checked, path_json FROM todo_subgoal
             WHERE retired_at IS NULL AND goal_id IN ({params}) ORDER BY ordinal",
            ),
            chunk.iter().map(|row| row.id.clone().into()),
        );
        for row in CurrentRow::find_by_statement(query).all(db).await? {
            known
                .entry(row.goal_id.clone())
                .or_default()
                .push(current_task(row)?);
        }
    }
    let mut result = HashMap::with_capacity(rows.len());
    for row in rows {
        let existing = known.remove(&row.id).unwrap_or_default();
        result.insert(
            row.id.clone(),
            reconcile_snapshot(
                db,
                &row.id,
                existing,
                snapshots(&row.subgoals_md),
                Source::Stored,
            )
            .await?,
        );
    }
    Ok(result)
}

pub(super) async fn reconcile<C: ConnectionTrait>(
    db: &C,
    goal_id: &str,
    markdown: &str,
    source: Source<'_>,
) -> Result<Vec<TodoSubgoalIdentity>, DbError> {
    let query = Statement::from_sql_and_values(
        DbBackend::Sqlite,
        "SELECT id, goal_id, ordinal, level, title, description, checked, path_json FROM todo_subgoal
         WHERE goal_id = ? AND retired_at IS NULL ORDER BY ordinal",
        [goal_id.into()],
    );
    let current = CurrentRow::find_by_statement(query)
        .all(db)
        .await?
        .into_iter()
        .map(current_task)
        .collect::<Result<_, _>>()?;
    reconcile_snapshot(db, goal_id, current, snapshots(markdown), source).await
}

async fn reconcile_snapshot<C: ConnectionTrait>(
    db: &C,
    goal_id: &str,
    current: Vec<CurrentTask>,
    next: Vec<TaskSnapshot>,
    source: Source<'_>,
) -> Result<Vec<TodoSubgoalIdentity>, DbError> {
    let mut explicit = HashMap::new();
    let mut claimed = HashSet::new();
    if let Source::Visual(identities) = source {
        let by_id: HashMap<_, _> = current.iter().enumerate()
            .map(|(index, row)| (row.id.as_str(), index)).collect();
        for identity in identities {
            let old = by_id.get(identity.id.as_str()).copied()
                .ok_or_else(|| DbError::Validation("Visual edit references an inactive subgoal".into()))?;
            let ordinal = usize::try_from(identity.ordinal).ok()
                .filter(|ordinal| *ordinal < next.len())
                .ok_or_else(|| DbError::Validation("Invalid visual subgoal ordinal".into()))?;
            if !claimed.insert(old) || explicit.insert(ordinal, old).is_some() {
                return Err(DbError::Validation("Duplicate visual subgoal identity or ordinal".into()));
            }
        }
    }
    if explicit.is_empty() && current.len() == next.len() && current.iter().zip(&next).all(|(a, b)| a.snapshot == *b) {
        return Ok(current
            .into_iter()
            .map(|row| TodoSubgoalIdentity {
                id: row.id,
                ordinal: row.ordinal,
            })
            .collect());
    }

    let old_paths = path_matches(
        current
            .iter()
            .enumerate()
            .map(|(idx, row)| (idx, &row.snapshot)),
    );
    let new_paths = path_matches(next.iter().enumerate());
    let old_counts = sibling_counts(current.iter().map(|row| &row.snapshot));
    let new_counts = sibling_counts(&next);
    let mut replaced_scopes = HashSet::new();
    if source == Source::ExternalMarkdown {
        let loses_siblings: HashSet<_> = current.iter()
            .map(|row| &row.snapshot)
            .filter(|task| old_paths.get(task.path.as_slice()).map(Vec::len)
                > new_paths.get(task.path.as_slice()).map(Vec::len))
            .map(TaskSnapshot::parent).collect();
        replaced_scopes.extend(next.iter()
            .filter(|task| loses_siblings.contains(task.parent())
                && new_paths.get(task.path.as_slice()).map(Vec::len)
                    > old_paths.get(task.path.as_slice()).map(Vec::len))
            .map(TaskSnapshot::parent));
    }
    let mut ambiguous = Vec::new();
    let reuses = next
        .iter()
        .enumerate()
        .map(|(idx, task)| {
            if let Some(&index) = explicit.get(&idx) {
                return Some(index);
            }
            let path = task.path.as_slice();
            let previous = old_paths.get(path);
            let unique = unique_path(path, &old_paths) && unique_path(path, &new_paths);
            if source == Source::ExternalMarkdown {
                let old_count = old_counts.get(task.parent()).copied().unwrap_or_default();
                let changed_siblings = old_count > 0
                    && (new_counts.get(task.parent()) != Some(&old_count)
                        || replaced_scopes.contains(task.parent()));
                // A smaller or larger sibling group can be a merge or split of the old tasks.
                // An unchanged ancestor must also be uniquely matchable.
                let changed_ancestors = (2..task.path.len()).any(|len| {
                    let scope = &task.path[..len - 1];
                    let ancestor = &task.path[..len];
                    let old = old_paths.get(ancestor).and_then(|rows| rows.first());
                    let new = new_paths.get(ancestor).and_then(|rows| rows.first());
                    old.zip(new).is_none_or(|(&old, &new)| {
                        current[old].snapshot.description != next[new].description
                    }) || old_counts.get(scope) != new_counts.get(scope)
                        || replaced_scopes.contains(scope)
                });
                let changed_content = previous
                    .and_then(|rows| rows.first())
                    .is_some_and(|&row| current[row].snapshot.description != task.description);
                if !unique
                    || changed_siblings
                    || (old_count > 0 && changed_ancestors)
                    || changed_content
                    || (old_count > 0 && previous.is_none())
                {
                    ambiguous.push(idx);
                    return None;
                }
            }
            if unique {
                return previous.and_then(|rows| rows.first().copied());
            }
            // Unchanged duplicate siblings keep their positions within their own
            // group. Otherwise only unique descriptions under a known parent can
            // distinguish them. A repeated label by itself supplies no identity.
            let old = previous?;
            let new = new_paths.get(path)?;
            let parent = &path[..path.len() - 1];
            if !unique_path(parent, &old_paths) || !unique_path(parent, &new_paths) {
                return None;
            }
            if old.len() == new.len()
                && old
                    .iter()
                    .zip(new)
                    .all(|(&a, &b)| current[a].snapshot == next[b])
            {
                return new
                    .iter()
                    .position(|&row| row == idx)
                    .map(|position| old[position]);
            }
            let mut matches = old
                .iter()
                .copied()
                .filter(|&row| current[row].snapshot.description == task.description);
            let candidate = matches.next()?;
            (matches.next().is_none()
                && new
                    .iter()
                    .filter(|&&row| next[row].description == task.description)
                    .count()
                    == 1)
                .then_some(candidate)
        })
        .enumerate()
        .map(|(ordinal, old)| old.filter(|old| !claimed.contains(old) || explicit.contains_key(&ordinal)))
        .collect::<Vec<_>>();

    let now = Utc::now().to_rfc3339();
    let layout_changed = current.len() != next.len()
        || reuses
            .iter()
            .enumerate()
            .any(|(idx, old)| *old != Some(idx));
    if layout_changed && !current.is_empty() {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            "UPDATE todo_subgoal SET retired_at = ?, updated_at = ? WHERE goal_id = ? AND retired_at IS NULL",
            [now.clone().into(), now.clone().into(), goal_id.into()],
        ))
        .await?;
    }
    let mut active = Vec::with_capacity(next.len());
    for (idx, (task, old)) in next.iter().zip(&reuses).enumerate() {
        let ordinal =
            i32::try_from(idx).map_err(|_| DbError::Validation("Too many TODO subgoals".into()))?;
        let level = i32::try_from(task.level).map_err(|_| {
            DbError::Validation("TODO subgoal nesting exceeds its supported range".into())
        })?;
        let id = if let Some(old) = old.map(|idx| &current[idx]) {
            if layout_changed || &old.snapshot != task {
                db.execute_raw(Statement::from_sql_and_values(
                    DbBackend::Sqlite,
                    "UPDATE todo_subgoal SET ordinal = ?, level = ?, title = ?, description = ?,
                        checked = ?, path_json = ?, updated_at = ?, retired_at = NULL WHERE id = ?",
                    [
                        ordinal.into(),
                        level.into(),
                        task.title.clone().into(),
                        task.description.clone().into(),
                        task.checked.into(),
                        path_json(task)?.into(),
                        now.clone().into(),
                        old.id.clone().into(),
                    ],
                ))
                .await?;
            }
            old.id.clone()
        } else {
            let id = Uuid::new_v4().to_string();
            db.execute_raw(Statement::from_sql_and_values(DbBackend::Sqlite,
                "INSERT INTO todo_subgoal (id, goal_id, ordinal, level, title, description, checked, path_json, created_at, updated_at)
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                [id.clone().into(), goal_id.into(), ordinal.into(), level.into(), task.title.clone().into(),
                    task.description.clone().into(), task.checked.into(), path_json(task)?.into(), now.clone().into(), now.clone().into()],
            )).await?;
            id
        };
        active.push(TodoSubgoalIdentity { id, ordinal });
    }
    if !ambiguous.is_empty() {
        let kept: HashSet<_> = reuses.iter().flatten().collect();
        let retired: Vec<_> = current
            .iter()
            .enumerate()
            .filter(|(idx, _)| !kept.contains(idx))
            .map(|(_, row)| row.id.as_str())
            .collect();
        let allocated: Vec<_> = ambiguous.into_iter().map(|idx| &active[idx]).collect();
        let detail = serde_json::json!({ "retiredIds": retired, "allocated": allocated });
        db.execute_raw(Statement::from_sql_and_values(DbBackend::Sqlite,
            "INSERT INTO todo_subgoal_reconcile_audit (id, goal_id, reason, detail_json, created_at)
             VALUES (?, ?, 'external_identity_ambiguous', ?, ?)",
            [Uuid::new_v4().to_string().into(), goal_id.into(), detail.to_string().into(), now.into()],
        )).await?;
    }
    Ok(active)
}

fn path_json(task: &TaskSnapshot) -> Result<String, DbError> {
    serde_json::to_string(&task.path).map_err(|error| DbError::Validation(error.to_string()))
}
