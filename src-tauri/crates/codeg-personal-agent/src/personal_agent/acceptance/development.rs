//! Candidate-bound independent review stages for opted-in tasks.

use std::io::Read;
use std::path::{Path, PathBuf};

use super::*;
use crate::db::service::personal_agent_verification_service::development::QaReference;

const CODE_REVIEW: &str = include_str!("skills/code-review/SKILL.md");
const PRODUCT_QA: &str = include_str!("skills/product-qa/SKILL.md");

pub(super) struct DevelopmentCheckContext<'a> {
    pub round: i32,
    pub version: i32,
    pub fingerprint: &'a str,
    pub role: ReviewRole,
}

fn retest(mut evidence: ReviewEvidence, policy: &Policy, role: ReviewRole) -> String {
    // An owner can click "send back" on the combined report. The click
    // doesn't turn the other reviewer's observations into owner instructions.
    match role {
        ReviewRole::Code => evidence.qa = None,
        ReviewRole::Qa => evidence.code = None,
    }
    evidence.summary(policy)
}

impl PersonalAgentEngine {
    pub(super) async fn open_development_round(
        &self,
        d: &dispatch_entity::Model,
        task: &work_task::Model,
        wt: &crate::models::FolderDetail,
        fingerprint: String,
        round: i32,
        policy: &Policy,
    ) {
        let new = NewRound {
            bot_id: d.bot_id,
            dispatch_id: d.id,
            round,
            run_seq: task.run_seq,
            fingerprint,
            state: VerificationState::Checking,
            unchecked: false,
            bundle_version: d.bundle_version,
        };
        let reason = match development_preflight(&self.db, task, &new.fingerprint).await {
            DevelopmentPreflight::Pending => return,
            DevelopmentPreflight::Blocked(reason) => reason,
            DevelopmentPreflight::Ready => match self.pick_checker(d, task).await {
                Some(checker) if policy.issue.is_none() => match self
                    .dispatch_check(
                        d,
                        task,
                        wt,
                        CheckRegistration::Start(new.clone()),
                        checker,
                        Some(policy),
                    )
                    .await
                {
                    Ok(round) => {
                        self.raise_acceptance_card(&round, d, NoticeState::Acted)
                            .await;
                        return;
                    }
                    Err(err) => format!("The independent code review could not start: {err}"),
                },
                _ => policy
                    .issue
                    .clone()
                    .unwrap_or_else(|| "No independent checker could be started.".into()),
            },
        };
        let mut evidence = ReviewEvidence::new(policy);
        evidence.code = Some(StageResults::unavailable(reason.clone()));
        if policy.ui {
            evidence.qa = Some(StageResults::unavailable(reason));
        }
        match vsvc::create_unchecked_development(
            &self.db.conn,
            NewRound {
                state: VerificationState::Deciding,
                unchecked: true,
                ..new
            },
            &evidence,
        )
        .await
        {
            Ok(round) => {
                self.raise_acceptance_card(&round, d, NoticeState::Acted)
                    .await;
                self.emit(PersonalAgentChange::Dispatch { id: d.id });
            }
            Err(err) => tracing::warn!(target: "codeg_lib::personal_agent::acceptance",
                "[personal_agent] development round d{} not opened: {err}", d.id),
        }
    }

    pub(super) async fn development_check_prompt(
        &self,
        d: &dispatch_entity::Model,
        task: &work_task::Model,
        wt: &crate::models::FolderDetail,
        policy: &Policy,
        ctx: DevelopmentCheckContext<'_>,
    ) -> Result<String, String> {
        let DevelopmentCheckContext {
            round,
            version,
            fingerprint,
            role,
        } = ctx;
        let (rules, hint, context_chars) = match role {
            ReviewRole::Code => (CODE_REVIEW, "Focus: ", 2_000),
            ReviewRole::Qa => (PRODUCT_QA, "Cases: ", 1_000),
        };
        // Answers may explicitly refer to an earlier proposal in the bundle.
        let answers = self.owner_answers(d.id).await;
        let bundle = crate::work_task::handoff_replay::review_text(
            &self.db.conn, d, version, answers.is_none().then_some(context_chars),
        ).await?;
        let focus = d
            .notes
            .as_deref()
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|s| s.starts_with(hint))
            .collect::<Vec<_>>()
            .join("\n");
        let requirements = policy
            .requirements
            .iter()
            .map(|r| format!("{} {}", r.id, r.label))
            .collect::<Vec<_>>()
            .join("\n");
        let instructions = rules.split_once("\n---").map_or(rules, |(_, body)| body).trim();
        let mut parts = vec![format!(
            "{instructions}\nCandidate {fingerprint} · version {version} · round {round}\n{focus}\n\n\
             {bundle}\nRequired checks:\n{requirements}"
        )];
        if let Some(answers) = answers {
            parts.push(answers);
        }
        if round > 1 {
            let previous = vsvc::rounds_of(&self.db.conn, d.id)
                .await
                .unwrap_or_default()
                .into_iter()
                .rev()
                .find(|r| r.state == VerificationState::Revised)
                .and_then(|r| match ReviewEvidence::read(&r) {
                    Some(evidence) => Some(retest(evidence, policy, role)),
                    None => r.message,
                })
                .filter(|m| !m.trim().is_empty());
            if let Some(previous) = previous {
                parts.push(format!(
                    "Prior independent findings to retest, in addition to every requirement:\n{}",
                    cut(&previous, WORDS_CHARS)
                ));
            }
        }
        if role == ReviewRole::Code {
            let changes = self.changes_text(task, wt).await;
            let mut preview = changes.lines().take(25).collect::<Vec<_>>().join("\n");
            if preview.len() < changes.len() || preview.chars().count() > 1_600 {
                preview = cut(&preview, 1_600);
                preview.push_str("\n[Partial file list. Inspect the full diff in the worktree.]");
            }
            parts.push(preview);
        }
        Ok(parts.join("\n\n"))
    }

    pub(super) async fn development_check_settled(
        &self,
        check: &dispatch_entity::Model,
        snapshot: &round_entity::Model,
        note: Option<String>,
        cause: &str,
        policy: &Policy,
    ) {
        let _one = self.accept_lock.lock().await;
        let Ok(Some(round)) = vsvc::get(&self.db.conn, snapshot.id).await else {
            return;
        };
        let mut evidence =
            ReviewEvidence::read(&round).unwrap_or_else(|| ReviewEvidence::new(policy));
        if round.state != VerificationState::Checking
            || evidence.qa_check_id.or(round.check_dispatch_id) != Some(check.id)
        {
            self.state.lock().await.check_texts.remove(&check.id);
            return;
        }
        match self.round_still_current(&round).await {
            Some(true) => {}
            Some(false) => {
                self.state.lock().await.check_texts.remove(&check.id);
                self.go_stale(&round).await;
                return;
            }
            None => return,
        }
        let Some((d, task)) = self.round_task(&round).await else {
            return;
        };
        let wt = self.worktree_of(&task).await;
        let current = match &wt {
            Some(wt) => crate::work_task::git::worktree_fingerprint(&wt.path)
                .await
                .ok(),
            None => None,
        };
        let Some(fingerprint) = current.as_deref().filter(|fp| *fp == round.fingerprint.as_str()) else {
            if let Ok(Some(moved)) = vsvc::move_round(
                &self.db.conn,
                round.id,
                &[VerificationState::Checking],
                VerificationState::Void,
                None,
                RoundWrite::default(),
            )
            .await
            {
                self.state.lock().await.check_texts.remove(&check.id);
                self.raise_acceptance_card(&moved, &d, NoticeState::Open)
                    .await;
                self.tell_acceptance(&d, &moved, AcceptNews::Voided).await;
            }
            return;
        };
        let role = if evidence.qa_check_id == Some(check.id) {
            ReviewRole::Qa
        } else {
            ReviewRole::Code
        };
        let owner_stopped = matches!(
            super::super::stop::stopped_by_of(check),
            Some(
                super::super::stop::StoppedBy::Owner
                    | super::super::stop::StoppedBy::OwnerInSession
            )
        );
        if check.state == DispatchState::Interrupted && !owner_stopped {
            self.state.lock().await.check_texts.remove(&check.id);
            self.go_stale(&round).await;
            return;
        }
        let preflight = development_preflight(&self.db, &task, fingerprint).await;
        let ready = matches!(&preflight, DevelopmentPreflight::Ready);
        let results = match preflight {
            DevelopmentPreflight::Ready if check.state == DispatchState::Completed => {
                let text = self.state.lock().await.check_texts.get(&check.id).cloned();
                let text = text.as_deref().or_else(|| {
                    check
                        .result_excerpt
                        .as_deref()
                        .filter(|excerpt| !excerpt.ends_with('…'))
                });
                match (role, text) {
                    (_, None) => StageResults::unavailable(
                        "The full independent result was unavailable after recovery.",
                    ),
                    (ReviewRole::Code, Some(text)) => StageResults::parse_code(policy, text),
                    (ReviewRole::Qa, Some(text)) => {
                        let desktop = std::env::var_os("CODEG_DESKTOP_RECEIPT").map(PathBuf::from);
                        StageResults::parse_qa(policy, text, |receipt| {
                            wt.as_ref().is_some_and(|wt| {
                                qa_receipt_matches(
                                    Path::new(&wt.path),
                                    desktop.as_deref(),
                                    &round.fingerprint,
                                    round.bundle_version.unwrap_or(1),
                                    receipt,
                                )
                            })
                        })
                    }
                }
            }
            DevelopmentPreflight::Ready => StageResults::unavailable(format!(
                "{} did not complete: {}",
                role.label(),
                note.or_else(|| check.error.clone())
                    .unwrap_or_else(|| super::super::engine::enum_str(&check.state))
            )),
            DevelopmentPreflight::Blocked(reason) => StageResults::unavailable(reason),
            DevelopmentPreflight::Pending => {
                StageResults::unavailable("Preflight has no result for this candidate yet.")
            }
        };
        let stage_verdict = results.verdict(policy);
        match role {
            ReviewRole::Code => evidence.code = Some(results),
            ReviewRole::Qa => evidence.qa = Some(results),
        }
        let report = CheckReport {
            verdict: stage_verdict,
            evidence: evidence.summary(policy),
        };
        if policy.ui && role == ReviewRole::Code {
            let mut why = "Product QA could not start for this candidate.".to_string();
            if !owner_stopped && ready {
                if let (Some(wt), Some(checker)) = (wt.as_ref(), self.pick_checker(&d, &task).await)
                {
                    let registration = CheckRegistration::Qa {
                        round: Box::new(round.clone()),
                        evidence: Box::new(evidence.clone()),
                    };
                    match self
                        .dispatch_check(&d, &task, wt, registration, checker, Some(policy))
                        .await
                    {
                        Ok(moved) => {
                            self.state.lock().await.check_texts.remove(&check.id);
                            self.post_check_card(check, &moved, Some(&report), cause)
                                .await;
                            self.refresh_acceptance_card(&moved).await;
                            return;
                        }
                        Err(err) => {
                            // The transaction may be durable even if acknowledgement failed.
                            if let Ok(Some(now)) = vsvc::get(&self.db.conn, round.id).await {
                                if ReviewEvidence::read(&now)
                                    .is_some_and(|e| e.qa_check_id.is_some())
                                {
                                    return;
                                }
                            }
                            why = format!("Product QA could not start: {err}");
                        }
                    }
                }
            }
            evidence.qa = Some(StageResults::unavailable(why));
        }
        let verdict = if ready {
            evidence.verdict(policy)
        } else {
            CheckVerdict::Unverified
        };
        let Ok(encoded) = serde_json::to_string(&evidence) else {
            return;
        };
        let to = if owner_stopped {
            VerificationState::Asked
        } else {
            VerificationState::Deciding
        };
        match vsvc::move_round(
            &self.db.conn,
            round.id,
            &[VerificationState::Checking],
            to,
            Some(TaskAt {
                task_id: task.id,
                run_seq: round.run_seq,
            }),
            RoundWrite {
                check_verdict: Some(Some(verdict)),
                check_evidence: Some(Some(encoded)),
                require_bundle: true,
                ..Default::default()
            },
        )
        .await
        {
            Ok(Some(moved)) => {
                self.state.lock().await.check_texts.remove(&check.id);
                self.post_check_card(check, &moved, Some(&report), cause)
                    .await;
                if owner_stopped {
                    self.raise_acceptance_card(&moved, &d, NoticeState::Open)
                        .await;
                } else {
                    self.refresh_acceptance_card(&moved).await;
                }
                self.emit(PersonalAgentChange::Dispatch { id: d.id });
            }
            Ok(None) => {
                if self.round_still_current(&round).await == Some(false) {
                    self.go_stale(&round).await;
                }
            }
            Err(err) => tracing::warn!(target: "codeg_lib::personal_agent::acceptance",
                "[personal_agent] development round {} not settled: {err}", round.id),
        }
    }
}

#[derive(serde::Deserialize)]
struct QaReceipt {
    requirement: String,
    version: i32,
    #[serde(default)]
    component: bool,
    kind: String,
    status: CheckVerdict,
    candidate: String,
    evidence: String,
    receipt: String,
}

fn qa_receipt_matches(
    worktree: &Path,
    desktop: Option<&Path>,
    fingerprint: &str,
    version: i32,
    reference: QaReference<'_>,
) -> bool {
    let path = if reference.kind == "browser" {
        let Some(path) = browser_receipt_path(worktree, reference.id) else {
            return false;
        };
        path
    } else {
        let Some(path) = desktop else {
            return false;
        };
        if path.is_dir() {
            path.join(format!("{}.json", reference.requirement))
        } else {
            path.to_path_buf()
        }
    };
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let receipt: QaReceipt = match serde_json::from_reader(file.take(64 * 1024)) {
        Ok(receipt) => receipt,
        Err(_) => return false,
    };
    receipt.kind == reference.kind
        && receipt.requirement == reference.requirement
        && receipt.version == version
        && (!receipt.component || reference.component)
        && receipt.status == reference.verdict
        && receipt.candidate == fingerprint
        && receipt.receipt == reference.id
        && !receipt.evidence.trim().is_empty()
}

fn browser_receipt_path(worktree: &Path, id: &str) -> Option<PathBuf> {
    if !uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id) {
        return None;
    }
    let worktree = worktree.canonicalize().ok()?;
    let logs = worktree.join("logs").join("dev-qa").canonicalize().ok()?;
    let path = logs.join(format!("{id}.json")).canonicalize().ok()?;
    (logs.starts_with(&worktree) && path.starts_with(&logs)).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn development_retest_keeps_the_two_roles_independent() {
        let policy = Policy::from_notes(Some("[codeg-dev:v1:ui]\nR1 Switch")).unwrap();
        let mut both = ReviewEvidence::new(&policy);
        both.code = Some(StageResults::parse_code(&policy, "R1 FAIL | source=a:1 | observed=logic"));
        both.qa = Some(StageResults::parse_qa(&policy, "R1 UNVERIFIED | missing-screen", |_| false));
        let code = retest(both.clone(), &policy, ReviewRole::Code);
        let qa = retest(both, &policy, ReviewRole::Qa);
        assert!(code.contains("logic") && !code.contains("missing-screen"));
        assert!(qa.contains("missing-screen") && !qa.contains("logic"));
    }

    #[test]
    fn qa_reports_require_matching_desktop_and_browser_receipt_files() {
        let temp = tempfile::tempdir().unwrap();
        let worktree = temp.path();
        let desktop = worktree.join("external.json");
        let logs = worktree.join("logs/dev-qa");
        std::fs::create_dir_all(&logs).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let browser = logs.join(format!("{id}.json"));
        let reference = |kind| QaReference {
            kind,
            id: &id,
            verdict: CheckVerdict::Pass,
            component: false,
            requirement: "R1",
        };
        assert!(!qa_receipt_matches(
            worktree,
            Some(&desktop),
            "a",
            1,
            reference("desktop")
        ));
        assert!(!qa_receipt_matches(
            worktree,
            None,
            "a",
            1,
            reference("browser")
        ));
        let write = |path: &Path,
                     kind: &str,
                     candidate: &str,
                     receipt: &str,
                     status: &str,
                     evidence: &str| {
            std::fs::write(path, json!({ "kind": kind, "candidate": candidate, "receipt": receipt, "version": 1, "requirement":"R1",
                "status": status, "evidence": evidence }).to_string()).unwrap();
        };
        for (kind, path) in [("browser", &browser), ("desktop", &desktop)] {
            for (candidate, receipt, status, evidence) in [
                ("other", id.as_str(), "pass", "clicked"),
                ("a", "wrong-id", "pass", "clicked"),
                ("a", id.as_str(), "fail", "clicked"),
                ("a", id.as_str(), "pass", " "),
            ] {
                write(path, kind, candidate, receipt, status, evidence);
                assert!(!qa_receipt_matches(
                    worktree,
                    Some(&desktop),
                    "a",
                    1,
                    reference(kind)
                ));
            }
            write(path, kind, "a", &id, "pass", "clicked");
            assert!(qa_receipt_matches(
                worktree,
                Some(&desktop),
                "a",
                1,
                reference(kind)
            ));
            assert!(!qa_receipt_matches(
                worktree,
                Some(&desktop),
                "a",
                1,
                QaReference {
                    requirement: "R2",
                    ..reference(kind)
                }
            ));
            assert!(!qa_receipt_matches(
                worktree,
                Some(&desktop),
                "a",
                2,
                reference(kind)
            ));
        }
        assert!(browser_receipt_path(worktree, "../../external").is_none());
        assert!(!qa_receipt_matches(
            worktree,
            Some(&browser),
            "a",
            1,
            reference("desktop")
        ));
    }
}
