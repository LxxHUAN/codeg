//! The board's side of acceptance (7.5): which tasks an assistant accepts,
//! the holds on the board's auto-merge and on a delivery to a pull request
//! until the version there passed, and what a delivery records. Moved here
//! from `personal_agent::acceptance` for the crate layering (the board's
//! engine calls them; `personal_agent::acceptance` re-exports them). Every
//! database read and write here happens whether or not an assistant runs in
//! this process; only telling the running personal agent (its acceptance
//! card, the re-review reminder) goes through [`pa_hooks`].

use std::collections::HashSet;

use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter};

use crate::db::entities::folder_command;
use crate::db::entities::personal_agent_dispatch::{
    self as dispatch_entity, DispatchMode, DispatchState,
};
use crate::db::entities::personal_agent_verification::{self as round_entity, DecidedBy, VerificationState};
use crate::db::entities::work_task;
use crate::db::service::personal_agent_service as svc;
use crate::db::service::personal_agent_verification_service as vsvc;
use crate::db::service::personal_agent_verification_service::development::Policy;
use crate::db::service::personal_agent_verification_service::RoundWrite;
use crate::db::AppDatabase;
use crate::models::personal_agent_prefs::{AccountView, Prefs};
use crate::models::work_task::{WorkTaskFolderSettings, WorkTaskPreflight};
use crate::personal_agent::read_check::OrFailed;
use crate::work_task::pa_hooks;

/// What the board's merge pump is told when a task waits for its
/// acceptance: a pause, not a failure — it writes no banner.
pub const MERGE_HOLD: &str = "waits for its acceptance to pass";

/// Whether a dispatch's work is accepted by its assistant: code work it
/// dispatched to the board, ready for review with changes to look at, the
/// owner's setting on. A report, a conversation's work, a forge item's task
/// are not.
pub fn wants_acceptance(
    d: &dispatch_entity::Model,
    task: &work_task::Model,
    prefs: &Prefs,
) -> bool {
    let development = Policy::from_notes(d.notes.as_deref()).is_some();
    d.mode == DispatchMode::Task
        && (development || prefs.accepts())
        && d.deliverable.as_deref() != Some("report")
        && d.state != DispatchState::HandedOver
        && task.personal_agent_dispatch_id == Some(d.id)
        // A forge task carries text strangers wrote; a round codeg itself
        // started on a watched pull request is the assistant's own work
        // (7.4), checked like any.
        && (task.source_kind.is_none() || d.pr_fix.is_some())
        && (development || task.files_changed != Some(0))
}

pub enum DevelopmentPreflight {
    Ready,
    Pending,
    Blocked(String),
}

/// An explicit owner recheck may retry a failed command on the same candidate.
/// Invalidate only the exact failed receipt that the caller read.
pub async fn retry_failed_development_preflight(
    db: &AppDatabase,
    task: &work_task::Model,
    fingerprint: &str,
) -> DevelopmentPreflight {
    let failed = task.preflight.as_deref().filter(|raw| {
        serde_json::from_str::<WorkTaskPreflight>(raw).is_ok_and(|light| light.status == "failed")
    });
    let Some((engine, failed)) = crate::work_task::engine().zip(failed) else {
        return development_preflight(db, task, fingerprint).await;
    };
    if !is_development_task(db, task).await {
        return development_preflight(db, task, fingerprint).await;
    }
    let settings = crate::db::service::work_task_service::settings_get_effective(&db.conn, task.folder_id).await;
    if let Ok(settings) = settings {
        if !matches!(resolve_preflight(&db.conn, task.folder_id, &settings).await, Ok(Some(PreflightCommand { line: Ok(_), .. }))) {
            return development_preflight(db, task, fingerprint).await;
        }
    } else {
        return DevelopmentPreflight::Blocked("The task's preflight settings could not be read.".into());
    }
    let cleared = work_task::Entity::update_many()
        .col_expr(work_task::Column::Preflight, Expr::value(None::<String>))
        .col_expr(work_task::Column::UpdatedAt, Expr::value(chrono::Utc::now()))
        .filter(work_task::Column::Id.eq(task.id))
        .filter(work_task::Column::Status.eq(work_task::WorkTaskStatus::Review))
        .filter(work_task::Column::RunSeq.eq(task.run_seq))
        .filter(work_task::Column::DeletedAt.is_null())
        .filter(work_task::Column::Preflight.eq(failed))
        .exec(&db.conn).await;
    match cleared {
        Ok(result) if result.rows_affected == 1 => {
            engine.request_development_preflight(task.id, task.run_seq);
            DevelopmentPreflight::Pending
        }
        Ok(_) => match crate::db::service::work_task_service::get_model(&db.conn, task.id).await {
            Ok(current) if current.status == work_task::WorkTaskStatus::Review && current.run_seq == task.run_seq => development_preflight(db, &current, fingerprint).await,
            _ => DevelopmentPreflight::Blocked("The task moved on during the preflight retry.".into()),
        },
        Err(_) => DevelopmentPreflight::Blocked("The failed preflight could not be retried.".into()),
    }
}

pub(super) async fn is_development_task(db: &AppDatabase, task: &work_task::Model) -> bool {
    let Some(id) = task.personal_agent_dispatch_id else { return false; };
    svc::get_dispatch(&db.conn, id).await.ok().flatten()
        .is_some_and(|d| Policy::from_notes(d.notes.as_deref()).is_some())
}

pub(super) struct PreflightCommand {
    pub name: String,
    pub line: Result<String, String>,
}

pub(super) async fn resolve_preflight(
    conn: &DatabaseConnection,
    folder_id: i32,
    settings: &WorkTaskFolderSettings,
) -> Result<Option<PreflightCommand>, String> {
    if let Some(line) = settings.preflight_command.as_deref().map(str::trim).filter(|line| !line.is_empty()) {
        return Ok(Some(PreflightCommand { name: line.into(), line: Ok(line.into()) }));
    }
    let Some(id) = settings.preflight_command_id else { return Ok(None); };
    let command = folder_command::Entity::find_by_id(id).one(conn).await
        .map_err(|_| "The configured preflight command could not be read.")?
        .filter(|command| command.folder_id == folder_id)
        .ok_or("The configured preflight command is missing or belongs to a different project.")?;
    let line = if command.run_local {
        Err("it is set to run on the desktop's own computer".into())
    } else {
        Ok(command.command)
    };
    Ok(Some(PreflightCommand { name: command.name, line }))
}

// The existing opaque run token also binds a development preflight to its
// candidate. Its unique suffix still protects the native completion CAS.
pub(super) fn preflight_prefix(run_seq: i32, fingerprint: &str, command: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("development-v1:{run_seq}:{fingerprint}:{:x}:", Sha256::digest(command.as_bytes()))
}

pub(super) fn matches_preflight(light: &WorkTaskPreflight, prefix: &str) -> bool {
    light.run_id.as_deref().and_then(|id| id.strip_prefix(prefix))
        .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
}

/// Check the preflight receipt against the candidate read in this decision.
pub async fn development_preflight(
    db: &AppDatabase,
    task: &work_task::Model,
    fingerprint: &str,
) -> DevelopmentPreflight {
    use DevelopmentPreflight::{Blocked, Pending, Ready};
    let Ok(settings) = crate::db::service::work_task_service::settings_get_effective(&db.conn, task.folder_id).await else {
        return Blocked("The task's preflight settings could not be read.".into());
    };
    let line = match resolve_preflight(&db.conn, task.folder_id, &settings).await {
        Ok(None) => return Ready,
        Ok(Some(PreflightCommand { line: Ok(line), .. })) => line,
        Err(reason) | Ok(Some(PreflightCommand { line: Err(reason), .. })) => return Blocked(reason),
    };
    let prefix = preflight_prefix(task.run_seq, fingerprint, &line);
    let light = task.preflight.as_deref().and_then(|raw| serde_json::from_str::<WorkTaskPreflight>(raw).ok());
    if let Some(light) = light.filter(|light| matches_preflight(light, &prefix)) {
        match light.status.as_str() {
            "passed" if light.exit_code == Some(0) => return Ready,
            "failed" => return Blocked(format!("The task preflight did not pass (exit {}). See its board result.", light.exit_code.map(|code| code.to_string()).unwrap_or_else(|| "unavailable".into()))),
            "running" => {}
            _ => return Blocked("The task preflight has no successful execution receipt.".into()),
        }
    }
    if let Some(engine) = crate::work_task::engine() {
        engine.request_development_preflight(task.id, task.run_seq);
    }
    Pending
}

/// Where a round stands, for the PR ladder (8.5) and the cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptView {
    /// Being checked, or waiting on its assistant's conclusion.
    Checking,
    /// The owner's call.
    Asked,
    /// Accepted for the version there now.
    Accepted,
    /// Wanted, not open: the worktree changed after its check or its
    /// acceptance, and nobody checks it again on their own.
    Changed,
}

/// One dispatch's view, from its latest round.
pub fn view_of(latest: Option<&round_entity::Model>, task: &work_task::Model) -> AcceptView {
    match latest {
        Some(r) if r.state == VerificationState::Accepted && r.run_seq == task.run_seq => {
            AcceptView::Accepted
        }
        Some(r) if r.state == VerificationState::Asked && r.run_seq == task.run_seq => {
            AcceptView::Asked
        }
        Some(r)
            if matches!(
                r.state,
                VerificationState::Void | VerificationState::Changed
            ) && r.run_seq == task.run_seq =>
        {
            AcceptView::Changed
        }
        _ => AcceptView::Checking,
    }
}

pub fn view_for_dispatch(latest: Option<&round_entity::Model>, task: &work_task::Model, d: &dispatch_entity::Model) -> AcceptView {
    let view = view_of(latest, task);
    if let (Some(policy), Some(round)) = (Policy::from_notes(d.notes.as_deref()), latest) {
        if view == AcceptView::Accepted && !policy.verifies(round) && !owner_exception(round) {
            return AcceptView::Checking;
        }
        if round.bundle_version != d.bundle_version { return AcceptView::Changed; }
    }
    view
}

fn owner_exception(round: &round_entity::Model) -> bool {
    round.state == VerificationState::Accepted
        && round.accepted_unverified
        && round.decided_by == Some(DecidedBy::Owner)
}

/// The account's settings, read without an engine (the board asks).
pub async fn account_of(db: &AppDatabase) -> AccountView {
    match svc::primary_bot(&db.conn).await.or_failed() {
        Some(p) => AccountView::from_settings(&p.settings),
        None => AccountView::default(),
    }
}

/// Of `tasks` (in review), those the board's auto-merge must leave alone
/// for now: their assistant accepts them, and the version there has not
/// passed (7.5).
pub async fn merge_holds(db: &AppDatabase, tasks: &[work_task::Model]) -> HashSet<i32> {
    let mut out = HashSet::new();
    let ours: Vec<&work_task::Model> = tasks
        .iter()
        .filter(|t| t.personal_agent_dispatch_id.is_some())
        .collect();
    if ours.is_empty() {
        return out;
    }
    let prefs = account_of(db).await.prefs;
    for t in ours {
        let Some(id) = t.personal_agent_dispatch_id else {
            continue;
        };
        let d = match svc::get_dispatch(&db.conn, id).await {
            Ok(Some(d)) => d,
            Ok(None) => continue,
            Err(_) => { out.insert(t.id); continue; }
        };
        if !wants_acceptance(&d, t, &prefs) {
            continue;
        }
        let latest = vsvc::latest_of(&db.conn, &[d.id]).await.unwrap_or_default();
        let round = latest.get(&d.id);
        if view_for_dispatch(round, t, &d) != AcceptView::Accepted
            || Policy::from_notes(d.notes.as_deref()).is_some_and(|policy| {
                !round.is_some_and(|round| policy.verifies(round))
            })
        {
            out.insert(t.id);
        }
    }
    out
}

/// The board's auto-merge is about to land `task` (under the folder's git
/// lock): only the version accepted lands. `Ok` lets it go on; the hold
/// reads as a pause to the pump (it contains [`MERGE_HOLD`]), not a failure.
/// A worktree that changed after its acceptance marks the round so — its
/// card offers to check it again.
pub async fn merge_gate(
    db: &AppDatabase,
    task: &work_task::Model,
    wt_path: &str,
) -> Result<(), String> {
    merge_gate_checked(db, task, wt_path).await.map(|_| ())
}

/// Carry a development round into the same write that claims its landing.
pub(super) async fn merge_gate_checked(
    db: &AppDatabase,
    task: &work_task::Model,
    wt_path: &str,
) -> Result<Option<i32>, String> {
    let Some(id) = task.personal_agent_dispatch_id else {
        return Ok(None);
    };
    let Some(d) = svc::get_dispatch(&db.conn, id).await
        .map_err(|e| format!("this task {MERGE_HOLD}: could not read dispatch ({e})"))? else { return Ok(None); };
    if let Some(policy) = Policy::from_notes(d.notes.as_deref()) {
        let round = development_landing_gate(db, task, Some(wt_path), &d, &policy, false).await?;
        record_guaranteed(db, round.id).await;
        return Ok(Some(round.id));
    }
    if !wants_acceptance(&d, task, &account_of(db).await.prefs) {
        return Ok(None);
    }
    let latest = vsvc::latest_of(&db.conn, &[d.id]).await.unwrap_or_default();
    let Some(round) = latest
        .get(&d.id)
        .filter(|r| r.state == VerificationState::Accepted && r.run_seq == task.run_seq)
    else {
        return Err(format!("this task {MERGE_HOLD}"));
    };
    // Accepted against the owner's words before they were added to.
    if round.bundle_version != d.bundle_version {
        stale_for_update(db, d.id).await;
        return Err(format!(
            "this task {MERGE_HOLD}: the requirement was updated after its acceptance"
        ));
    }
    let now = crate::work_task::git::worktree_fingerprint(wt_path)
        .await
        .map_err(|e| format!("this task {MERGE_HOLD}: its worktree could not be read ({e})"))?;
    if now != round.fingerprint {
        changed_after(db, round).await;
        return Err(format!(
            "this task {MERGE_HOLD}: its worktree changed after it was accepted"
        ));
    }
    record_guaranteed(db, round.id).await;
    Ok(None)
}

async fn record_guaranteed(db: &AppDatabase, round_id: i32) {
    let _ = vsvc::write_round(
        &db.conn,
        round_id,
        RoundWrite {
            version_guaranteed: Some(Some(true)),
            ..Default::default()
        },
    )
    .await;
}

/// An explicit merge or no-changes completion validates the same candidate
/// for development tasks. An owner exception applies only to local actions.
pub(super) async fn manual_landing_gate(db: &AppDatabase, task: &work_task::Model, wt_path: Option<&str>) -> Result<Option<i32>, String> {
    if let Some(id) = task.personal_agent_dispatch_id {
        if let Some(d) = svc::get_dispatch(&db.conn, id).await
            .map_err(|e| format!("this task {MERGE_HOLD}: could not read dispatch ({e})"))? {
            if let Some(policy) = Policy::from_notes(d.notes.as_deref()) {
                let round = development_landing_gate(db, task, wt_path, &d, &policy, true).await?;
                return Ok(Some(round.id));
            }
        }
    }
    Ok(None)
}

async fn development_landing_gate(
    db: &AppDatabase,
    task: &work_task::Model,
    wt_path: Option<&str>,
    d: &dispatch_entity::Model,
    policy: &Policy,
    allow_owner_exception: bool,
) -> Result<round_entity::Model, String> {
    let hold = || format!("this task {MERGE_HOLD}: the current development candidate needs acceptance");
    let current = crate::db::service::work_task_service::get_model(&db.conn, task.id).await
        .map_err(|e| format!("{} ({e})", hold()))?;
    if current.status != work_task::WorkTaskStatus::Review || current.run_seq != task.run_seq
        || current.personal_agent_dispatch_id != Some(d.id)
    {
        return Err(hold());
    }
    let round = vsvc::latest_of(&db.conn, &[d.id]).await
        .map_err(|e| format!("{} ({e})", hold()))?
        .remove(&d.id)
        .filter(|r| r.state == VerificationState::Accepted && r.run_seq == task.run_seq)
        .ok_or_else(hold)?;
    if round.bundle_version != d.bundle_version {
        stale_for_update(db, d.id).await;
        return Err(format!("{}: the requirement was updated", hold()));
    }
    if !(policy.verifies(&round) || (allow_owner_exception && owner_exception(&round))) {
        return Err(hold());
    }
    let path = wt_path.ok_or_else(|| format!("{}: the candidate worktree is missing", hold()))?;
    let now = crate::work_task::git::worktree_fingerprint(path).await
        .map_err(|e| format!("{}: its worktree could not be read ({e})", hold()))?;
    if now != round.fingerprint {
        changed_after(db, &round).await;
        return Err(format!("{}: its worktree changed after acceptance", hold()));
    }
    if !(allow_owner_exception && owner_exception(&round))
        && !matches!(development_preflight(db, &current, &now).await, DevelopmentPreflight::Ready)
    {
        return Err(format!("{}: the task preflight has not passed", hold()));
    }
    Ok(round)
}

/// A delivery to a pull request is about to push `task`: when its version
/// was accepted, only that version goes — and the round it passed in is
/// returned, for the head the push records. Without an accepted round, the
/// owner's delivery is theirs.
pub async fn delivery_gate(
    db: &AppDatabase,
    task: &work_task::Model,
    wt_path: &str,
) -> Result<Option<i32>, String> {
    delivery_gate_checked(db, task, wt_path).await.map(|round| round.map(|round| round.id))
}

pub(super) struct DeliveryRound {
    pub id: i32,
    pub bind_to_round: bool,
}

pub(super) async fn delivery_gate_checked(
    db: &AppDatabase,
    task: &work_task::Model,
    wt_path: &str,
) -> Result<Option<DeliveryRound>, String> {
    let Some(id) = task.personal_agent_dispatch_id else {
        return Ok(None);
    };
    let dispatch = svc::get_dispatch(&db.conn, id).await
        .map_err(|e| format!("this task {MERGE_HOLD}: could not read dispatch ({e})"))?;
    if let Some(d) = &dispatch {
        if let Some(policy) = Policy::from_notes(d.notes.as_deref()) {
            let round = development_landing_gate(db, task, Some(wt_path), d, &policy, false).await?;
            return Ok(Some(DeliveryRound { id: round.id, bind_to_round: true }));
        }
    }
    let latest = vsvc::latest_of(&db.conn, &[id]).await.unwrap_or_default();
    let Some(round) = latest
        .get(&id)
        .filter(|r| r.state == VerificationState::Accepted && r.run_seq == task.run_seq)
    else {
        return Ok(None);
    };
    let current = dispatch.and_then(|d| d.bundle_version);
    if current.is_some() && round.bundle_version != current {
        stale_for_update(db, id).await;
        return Err(
            "the requirement was updated after its acceptance — let it be checked again, then \
             deliver"
                .to_string(),
        );
    }
    let now = crate::work_task::git::worktree_fingerprint(wt_path)
        .await
        .map_err(|e| {
            format!("could not read the task worktree to compare it with what was accepted: {e}")
        })?;
    if now != round.fingerprint {
        changed_after(db, round).await;
        return Err(
            "the task worktree changed after its acceptance — have it checked again (its \
             acceptance card), then deliver"
                .to_string(),
        );
    }
    Ok(Some(DeliveryRound { id: round.id, bind_to_round: false }))
}

/// The accepted version was pushed: `head` is what the pull request carries.
pub async fn delivered(db: &AppDatabase, round_id: i32, head: &str) {
    let _ = vsvc::write_round(
        &db.conn,
        round_id,
        RoundWrite {
            delivered_head: Some(Some(head.to_string())),
            ..Default::default()
        },
    )
    .await;
    if let Some(hooks) = pa_hooks::hooks() {
        if let Ok(Some(r)) = vsvc::get(&db.conn, round_id).await {
            hooks.refresh_acceptance_card(&r).await;
        }
    }
}

/// The owner's words were added to after a round was opened or accepted:
/// it is stale, and its card says so.
pub async fn stale_for_update(db: &AppDatabase, dispatch_id: i32) {
    let staled =
        crate::db::service::personal_agent_handoff_service::stale_for_update(&db.conn, dispatch_id)
            .await
            .unwrap_or_default();
    tracing::info!(
        target: "codeg_lib::personal_agent::acceptance",
        "pa.handoff: dispatch d{dispatch_id}: {} round(s) stale, the requirement was updated",
        staled.len()
    );
    if let Some(hooks) = pa_hooks::hooks() {
        for r in &staled {
            hooks.refresh_acceptance_card(r).await;
        }
    }
}

/// What was accepted is not what is there: the round says so, and its card
/// offers to check it again.
async fn changed_after(db: &AppDatabase, round: &round_entity::Model) {
    let moved = vsvc::move_round(
        &db.conn,
        round.id,
        &[VerificationState::Accepted],
        VerificationState::Changed,
        None,
        RoundWrite::default(),
    )
    .await
    .ok()
    .flatten();
    if let (Some(r), Some(hooks)) = (moved, pa_hooks::hooks()) {
        hooks.round_changed(&r).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::service::personal_agent_service::{Lineage, NewDispatch};
    use crate::db::service::personal_agent_verification_service::NewRound;
    use crate::db::test_helpers::fresh_in_memory_db;

    /// A round of a task dispatch of its own, in `state`.
    async fn round_in(db: &AppDatabase, state: VerificationState) -> round_entity::Model {
        let d = svc::create_dispatch(
            &db.conn,
            NewDispatch {
                bot_id: 1,
                mode: DispatchMode::Task,
                work_snapshot_json: "{}".into(),
                folder_id: None,
                deliverable: None,
                title: "t".into(),
                prompt: "p".into(),
                origin_batch_id: None,
                on_done: None,
                lineage: Lineage::default(),
                notes: None,
                sources: Vec::new(),
                pr_fix: None,
                is_check: false,
            },
        )
        .await
        .expect("dispatch");
        vsvc::create(
            &db.conn,
            NewRound {
                bot_id: Some(1),
                dispatch_id: d.id,
                round: 1,
                run_seq: 1,
                fingerprint: "f".into(),
                state,
                unchecked: false,
                bundle_version: Some(1),
            },
        )
        .await
        .expect("round")
    }

    /// With no personal agent running in this process (no hooks installed),
    /// the rounds are written all the same: the head a delivery pushed, an
    /// accepted round whose worktree changed, a round gone stale.
    #[tokio::test]
    async fn with_no_personal_agent_the_rounds_are_written_all_the_same() {
        assert!(pa_hooks::hooks().is_none(), "no test installs the process's hooks");
        let db = fresh_in_memory_db().await;
        let r = round_in(&db, VerificationState::Accepted).await;
        delivered(&db, r.id, "abc123").await;
        let r = vsvc::get(&db.conn, r.id).await.unwrap().unwrap();
        assert_eq!(r.delivered_head.as_deref(), Some("abc123"));
        changed_after(&db, &r).await;
        let r = vsvc::get(&db.conn, r.id).await.unwrap().unwrap();
        assert_eq!(r.state, VerificationState::Changed);
        let s = round_in(&db, VerificationState::Accepted).await;
        stale_for_update(&db, s.dispatch_id).await;
        let s = vsvc::get(&db.conn, s.id).await.unwrap().unwrap();
        assert_eq!(s.state, VerificationState::Stale);
    }
}
