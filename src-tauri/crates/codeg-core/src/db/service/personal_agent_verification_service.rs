//! Rounds of acceptance (7.5): one row per round, bound to the version it
//! checks — the task's run generation and the worktree's fingerprint — and
//! moved on only by conditional updates, so an old conclusion never lands on
//! a newer version.

use std::collections::HashMap;

use chrono::Utc;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::{NotSet, Set},
    ColumnTrait, Condition, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder,
};

use crate::db::entities::personal_agent_verification::{
    self as round, AcceptDecision, CheckVerdict, DecidedBy, VerificationState,
};
use crate::db::error::DbError;

pub mod development;

// A UI check is also an ordinary read-only check dispatch. Its link lives
// alongside the first check's evidence on the same round.
const QA_CHECK_ID: &str = "(CASE WHEN json_valid(check_evidence) THEN \
    CASE WHEN json_extract(check_evidence, '$.format') = 1 THEN \
    json_extract(check_evidence, '$.qa_check_id') END END)";

/// A round as it is opened.
#[derive(Debug, Clone)]
pub struct NewRound {
    pub bot_id: Option<i32>,
    pub dispatch_id: i32,
    pub round: i32,
    pub run_seq: i32,
    pub fingerprint: String,
    pub state: VerificationState,
    pub unchecked: bool,
    /// The version of its dispatch's bundle it is judged against.
    pub bundle_version: Option<i32>,
}

pub async fn create(conn: &DatabaseConnection, new: NewRound) -> Result<round::Model, DbError> {
    create_on(conn, new).await
}

/// [`create`] on any connection: the transaction that sends the round's
/// check out with it (M0-5).
pub async fn create_on<C: ConnectionTrait>(conn: &C, new: NewRound) -> Result<round::Model, DbError> {
    insert_round(conn, new, None).await
}

/// Record a development round that could not start its independent check.
pub async fn create_unchecked_development(
    conn: &DatabaseConnection,
    new: NewRound,
    evidence: &development::ReviewEvidence,
) -> Result<round::Model, DbError> {
    let evidence = serde_json::to_string(evidence).map_err(|e| DbError::Validation(e.to_string()))?;
    insert_round(conn, new, Some(evidence)).await
}

async fn insert_round<C: ConnectionTrait>(conn: &C, new: NewRound, unavailable: Option<String>) -> Result<round::Model, DbError> {
    let now = Utc::now();
    Ok(round::ActiveModel {
        id: NotSet,
        bot_id: Set(new.bot_id),
        dispatch_id: Set(new.dispatch_id),
        check_dispatch_id: Set(None),
        round: Set(new.round),
        run_seq: Set(new.run_seq),
        fingerprint: Set(new.fingerprint),
        state: Set(new.state),
        check_verdict: Set(unavailable.as_ref().map(|_| CheckVerdict::Unverified)),
        check_evidence: Set(unavailable),
        decision: Set(None),
        reason: Set(None),
        message: Set(None),
        question: Set(None),
        decided_by: Set(None),
        notice_id: Set(None),
        unchecked: Set(new.unchecked),
        delivered_head: Set(None),
        merge_commit: Set(None),
        version_guaranteed: Set(None),
        created_at: Set(now),
        updated_at: Set(now),
        decided_at: Set(None),
        bundle_version: Set(new.bundle_version),
        accepted_unverified: Set(false),
    }
    .insert(conn)
    .await?)
}

/// Round `id`, accepted, was accepted with nothing confirming it: marked
/// so. The round when it was.
pub async fn mark_accepted_unverified(
    conn: &DatabaseConnection,
    id: i32,
) -> Result<Option<round::Model>, DbError> {
    let res = round::Entity::update_many()
        .col_expr(round::Column::AcceptedUnverified, Expr::value(true))
        .col_expr(round::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(round::Column::Id.eq(id))
        .filter(round::Column::State.eq(VerificationState::Accepted))
        .exec(conn)
        .await?;
    if res.rows_affected == 0 {
        return Ok(None);
    }
    get(conn, id).await
}

/// [`get`] on any connection (a transaction).
pub async fn get_on<C: ConnectionTrait>(conn: &C, id: i32) -> Result<Option<round::Model>, DbError> {
    Ok(round::Entity::find_by_id(id).one(conn).await?)
}

pub async fn get(conn: &DatabaseConnection, id: i32) -> Result<Option<round::Model>, DbError> {
    Ok(round::Entity::find_by_id(id).one(conn).await?)
}

/// The round a check dispatch was sent out for.
pub async fn of_check(
    conn: &DatabaseConnection,
    check_dispatch_id: i32,
) -> Result<Option<round::Model>, DbError> {
    let code = round::Entity::find()
        .filter(round::Column::CheckDispatchId.eq(check_dispatch_id))
        .one(conn)
        .await?;
    if code.is_some() {
        return Ok(code);
    }
    Ok(round::Entity::find()
        .filter(Expr::cust_with_values(format!("{QA_CHECK_ID} = ?"), [check_dispatch_id]))
        .one(conn)
        .await?)
}

/// The rounds the checks `check_ids` were sent out for, by check.
pub async fn of_checks(
    conn: &DatabaseConnection,
    check_ids: &[i32],
) -> Result<HashMap<i32, round::Model>, DbError> {
    if check_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders = vec!["?"; check_ids.len()].join(", ");
    let rows = round::Entity::find()
        .filter(Condition::any()
            .add(round::Column::CheckDispatchId.is_in(check_ids.to_vec()))
            .add(Expr::cust_with_values(format!("{QA_CHECK_ID} IN ({placeholders})"), check_ids.iter().copied())))
        .all(conn)
        .await?;
    let mut out = HashMap::new();
    for r in rows {
        let qa_id = development::ReviewEvidence::read(&r).and_then(|e| e.qa_check_id);
        for id in [r.check_dispatch_id, qa_id].into_iter().flatten() {
            if check_ids.contains(&id) { out.insert(id, r.clone()); }
        }
    }
    Ok(out)
}

/// Every round of one piece of work, oldest first.
pub async fn rounds_of(
    conn: &DatabaseConnection,
    dispatch_id: i32,
) -> Result<Vec<round::Model>, DbError> {
    Ok(round::Entity::find()
        .filter(round::Column::DispatchId.eq(dispatch_id))
        .order_by_asc(round::Column::Id)
        .all(conn)
        .await?)
}

/// The latest round of each of `dispatch_ids` that has one.
pub async fn latest_of(
    conn: &DatabaseConnection,
    dispatch_ids: &[i32],
) -> Result<HashMap<i32, round::Model>, DbError> {
    if dispatch_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = round::Entity::find()
        .filter(round::Column::DispatchId.is_in(dispatch_ids.to_vec()))
        .order_by_asc(round::Column::Id)
        .all(conn)
        .await?;
    let mut out = HashMap::new();
    for r in rows {
        out.insert(r.dispatch_id, r);
    }
    Ok(out)
}

/// Every round of `bot` still waiting on a conclusion (any assistant's when
/// `None`).
pub async fn open_rounds(
    conn: &DatabaseConnection,
    bot: Option<i32>,
) -> Result<Vec<round::Model>, DbError> {
    let mut q = round::Entity::find().filter(round::Column::State.is_in([
        VerificationState::Checking,
        VerificationState::Deciding,
        VerificationState::Asked,
    ]));
    if let Some(b) = bot {
        q = q.filter(round::Column::BotId.eq(b));
    }
    Ok(q.order_by_asc(round::Column::Id).all(conn).await?)
}

/// What a move writes besides the state. `None` leaves a column as it is.
#[derive(Debug, Clone, Default)]
pub struct RoundWrite {
    pub check_dispatch_id: Option<Option<i32>>,
    pub run_seq: Option<i32>,
    pub check_verdict: Option<Option<CheckVerdict>>,
    pub check_evidence: Option<Option<String>>,
    pub decision: Option<Option<AcceptDecision>>,
    pub reason: Option<Option<String>>,
    pub message: Option<Option<String>>,
    pub question: Option<Option<String>>,
    pub decided_by: Option<Option<DecidedBy>>,
    pub notice_id: Option<Option<i32>>,
    pub delivered_head: Option<Option<String>>,
    pub merge_commit: Option<Option<String>>,
    pub version_guaranteed: Option<Option<bool>>,
    /// Whether nobody checked it independently (the card says so).
    pub unchecked: Option<bool>,
    /// An explicit owner exception is recorded in the same write as acceptance.
    pub accepted_unverified: Option<bool>,
    /// Further condition a task-bound write on the frozen handoff version.
    pub require_bundle: bool,
    /// Stamp `decided_at` now.
    pub decided: bool,
}

/// The task generation a move is conditioned on: the task is still in
/// review at that run — checked in the same statement as the round's state,
/// so the two cannot drift apart between the check and the write.
#[derive(Debug, Clone, Copy)]
pub struct TaskAt {
    pub task_id: i32,
    pub run_seq: i32,
}

/// Move round `id` to `to` while it is in one of `from` (and, with `task`,
/// while that task is in review at that run). Returns the row when it moved.
pub async fn move_round(
    conn: &DatabaseConnection,
    id: i32,
    from: &[VerificationState],
    to: VerificationState,
    task: Option<TaskAt>,
    write: RoundWrite,
) -> Result<Option<round::Model>, DbError> {
    apply(conn, id, Some((from, to)), task, write).await
}

/// Write to round `id` whatever its state (what a merge or a delivery
/// records on a concluded round, the card it got).
pub async fn write_round(
    conn: &DatabaseConnection,
    id: i32,
    write: RoundWrite,
) -> Result<Option<round::Model>, DbError> {
    apply(conn, id, None, None, write).await
}

/// Name round `id`'s check, dispatch `check` — while the round is checking
/// with no check named yet (M0-5). In the transaction that creates the
/// check, so that at no moment is the check work of its own; or, healing a
/// round a crash left between the two (written before that was one step),
/// with the check its card says it sent. Whether it was named.
pub async fn link_check_on<C: ConnectionTrait>(
    conn: &C,
    id: i32,
    check: i32,
) -> Result<bool, DbError> {
    let res = round::Entity::update_many()
        .col_expr(round::Column::CheckDispatchId, Expr::value(Some(check)))
        .col_expr(round::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(round::Column::Id.eq(id))
        .filter(round::Column::State.eq(VerificationState::Checking))
        .filter(round::Column::CheckDispatchId.is_null())
        .exec(conn)
        .await?;
    Ok(res.rows_affected == 1)
}

/// Publish QA's dispatch link and the preceding code result together. The
/// caller creates its dispatch and timeline row in the same transaction.
pub async fn link_development_qa_on<C: ConnectionTrait>(
    conn: &C,
    round: &round::Model,
    task_id: i32,
    evidence: String,
) -> Result<bool, DbError> {
    let Some(check_id) = round.check_dispatch_id else { return Ok(false); };
    let res = round::Entity::update_many()
        .col_expr(round::Column::CheckEvidence, Expr::value(evidence))
        .col_expr(round::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(round::Column::Id.eq(round.id))
        .filter(round::Column::State.eq(VerificationState::Checking))
        .filter(round::Column::CheckDispatchId.eq(check_id))
        .filter(round::Column::CheckEvidence.is_null())
        .filter(still_at(TaskAt { task_id, run_seq: round.run_seq }, true))
        .exec(conn)
        .await?;
    Ok(res.rows_affected == 1)
}

/// A checking round with no check named, and none to be found: the
/// assistant decides on what there is, and the card says it was not
/// checked (M0-5) — while the round is still so, in one statement. Returns
/// the round when it moved; `None`, when it had moved on meanwhile.
pub async fn abandon_unlinked_check(
    conn: &DatabaseConnection,
    id: i32,
) -> Result<Option<round::Model>, DbError> {
    let res = round::Entity::update_many()
        .col_expr(round::Column::State, Expr::value(VerificationState::Deciding))
        .col_expr(round::Column::Unchecked, Expr::value(true))
        .col_expr(
            round::Column::CheckVerdict,
            Expr::value(Some(CheckVerdict::Unverified)),
        )
        .col_expr(
            round::Column::CheckEvidence,
            Expr::value(Some(
                "codeg stopped before its check was sent".to_string(),
            )),
        )
        .col_expr(round::Column::UpdatedAt, Expr::value(Utc::now()))
        .filter(round::Column::Id.eq(id))
        .filter(round::Column::State.eq(VerificationState::Checking))
        .filter(round::Column::CheckDispatchId.is_null())
        .exec(conn)
        .await?;
    if res.rows_affected != 1 {
        return Ok(None);
    }
    get(conn, id).await
}

async fn apply(
    conn: &DatabaseConnection,
    id: i32,
    moving: Option<(&[VerificationState], VerificationState)>,
    task: Option<TaskAt>,
    write: RoundWrite,
) -> Result<Option<round::Model>, DbError> {
    let now = Utc::now();
    let mut update = round::Entity::update_many()
        .col_expr(round::Column::UpdatedAt, Expr::value(now))
        .filter(round::Column::Id.eq(id));
    if let Some((from, to)) = moving {
        update = update
            .col_expr(round::Column::State, Expr::value(to))
            .filter(round::Column::State.is_in(from.to_vec()));
    }
    if let Some(t) = task {
        update = update.filter(still_at(t, write.require_bundle));
    }
    if let Some(v) = write.check_dispatch_id {
        update = update.col_expr(round::Column::CheckDispatchId, Expr::value(v));
    }
    if let Some(v) = write.run_seq {
        update = update.col_expr(round::Column::RunSeq, Expr::value(v));
    }
    if let Some(v) = write.check_verdict {
        update = update.col_expr(round::Column::CheckVerdict, Expr::value(v));
    }
    if let Some(v) = write.check_evidence {
        update = update.col_expr(round::Column::CheckEvidence, Expr::value(v));
    }
    if let Some(v) = write.decision {
        update = update.col_expr(round::Column::Decision, Expr::value(v));
    }
    if let Some(v) = write.reason {
        update = update.col_expr(round::Column::Reason, Expr::value(v));
    }
    if let Some(v) = write.message {
        update = update.col_expr(round::Column::Message, Expr::value(v));
    }
    if let Some(v) = write.question {
        update = update.col_expr(round::Column::Question, Expr::value(v));
    }
    if let Some(v) = write.decided_by {
        update = update.col_expr(round::Column::DecidedBy, Expr::value(v));
    }
    if let Some(v) = write.notice_id {
        update = update.col_expr(round::Column::NoticeId, Expr::value(v));
    }
    if let Some(v) = write.delivered_head {
        update = update.col_expr(round::Column::DeliveredHead, Expr::value(v));
    }
    if let Some(v) = write.merge_commit {
        update = update.col_expr(round::Column::MergeCommit, Expr::value(v));
    }
    if let Some(v) = write.version_guaranteed {
        update = update.col_expr(round::Column::VersionGuaranteed, Expr::value(v));
    }
    if let Some(v) = write.unchecked {
        update = update.col_expr(round::Column::Unchecked, Expr::value(v));
    }
    if let Some(v) = write.accepted_unverified {
        update = update.col_expr(round::Column::AcceptedUnverified, Expr::value(v));
    }
    if write.decided {
        update = update.col_expr(round::Column::DecidedAt, Expr::value(Some(now)));
    }
    let res = update.exec(conn).await?;
    if res.rows_affected != 1 {
        return Ok(None);
    }
    get(conn, id).await
}

fn still_at(t: TaskAt, require_bundle: bool) -> sea_orm::sea_query::SimpleExpr {
    let task = "EXISTS (SELECT 1 FROM work_task WHERE work_task.id = ? AND work_task.status = 'review' \
                AND work_task.run_seq = ? AND work_task.deleted_at IS NULL";
    let condition = if require_bundle {
        format!("{task} AND work_task.deferred_at IS NULL AND EXISTS (\
            SELECT 1 FROM personal_agent_dispatch AS dispatch \
            WHERE dispatch.id = personal_agent_verification.dispatch_id \
            AND dispatch.id = work_task.personal_agent_dispatch_id \
            AND dispatch.work_task_id = work_task.id \
            AND dispatch.bundle_version IS personal_agent_verification.bundle_version))")
    } else {
        format!("{task})")
    };
    Expr::cust_with_values(condition, [t.task_id, t.run_seq])
}
