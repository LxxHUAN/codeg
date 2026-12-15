//! Evidence for opted-in development tasks, stored on their native acceptance round.

use serde::{Deserialize, Serialize};

use crate::db::entities::personal_agent_verification::{CheckVerdict, Model};

const MAX_REQUIREMENTS: usize = 8;
const MAX_EVIDENCE_CHARS: usize = 220;
const EVIDENCE_FORMAT: u8 = 1;

#[derive(Debug, PartialEq, Eq)]
pub struct Requirement {
    pub id: String,
    pub label: String,
}

#[derive(Debug)]
pub struct Policy {
    pub ui: bool,
    pub requirements: Vec<Requirement>,
    pub issue: Option<String>,
}

impl Policy {
    /// Only an exact first-line marker opts in. A malformed marked task stays gated.
    pub fn from_notes(notes: Option<&str>) -> Option<Self> {
        let mut lines = notes?.lines();
        let ui = match lines.next()? {
            "[codeg-dev:v1]" => false,
            "[codeg-dev:v1:ui]" => true,
            _ => return None,
        };
        let mut requirements = Vec::new();
        let mut issue = None;
        for line in lines {
            let line = line.trim();
            let id = line.split_whitespace().next().unwrap_or_default();
            if !id
                .strip_prefix('R')
                .is_some_and(|suffix| suffix.starts_with(|c: char| c.is_ascii_digit()))
            {
                continue;
            }
            let expected = format!("R{}", requirements.len() + 1);
            let label = line
                .strip_prefix(id)
                .and_then(|tail| tail.strip_prefix(' '))
                .map(str::trim)
                .filter(|label| !label.is_empty());
            if id != expected || requirements.len() == MAX_REQUIREMENTS || label.is_none() {
                issue = Some(
                    "Acceptance requirements must be consecutive R1–R8 lines with a label.".into(),
                );
                break;
            }
            requirements.push(Requirement {
                id: id.into(),
                label: label.unwrap_or_default().into(),
            });
        }
        if requirements.is_empty() && issue.is_none() {
            issue = Some("The development task has no acceptance requirements.".into());
        }
        Some(Self {
            ui,
            requirements,
            issue,
        })
    }

    pub fn verifies(&self, round: &Model) -> bool {
        let Some(record) = ReviewEvidence::read(round) else {
            return false;
        };
        !round.unchecked
            && !round.accepted_unverified
            && round.check_verdict == Some(CheckVerdict::Pass)
            && round.check_dispatch_id.is_some()
            && (!self.ui
                || (record.qa_check_id.is_some() && record.qa_check_id != round.check_dispatch_id))
            && record.verdict(self) == CheckVerdict::Pass
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewRole {
    Code,
    Qa,
}

impl ReviewRole {
    pub fn label(self) -> &'static str {
        match self {
            Self::Code => "Code review",
            Self::Qa => "Product QA",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct ResultItem {
    id: String,
    status: CheckVerdict,
    evidence: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct StageResults {
    items: Vec<ResultItem>,
    note: Option<String>,
}

pub struct QaReference<'a> {
    pub requirement: &'a str,
    pub component: bool,
    pub kind: &'static str,
    pub id: &'a str,
    pub verdict: CheckVerdict,
}

impl StageResults {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            items: Vec::new(),
            note: Some(reason.into()),
        }
    }

    pub fn parse_code(policy: &Policy, text: &str) -> Self {
        Self::parse(policy, ReviewRole::Code, text, |_| false)
    }

    pub fn parse_qa(policy: &Policy, text: &str, verify: impl Fn(QaReference<'_>) -> bool) -> Self {
        Self::parse(policy, ReviewRole::Qa, text, verify)
    }

    fn parse(
        policy: &Policy,
        role: ReviewRole,
        text: &str,
        verify: impl Fn(QaReference<'_>) -> bool,
    ) -> Self {
        let items = policy
            .requirements
            .iter()
            .map(|requirement| {
                let mut entries = text.lines().filter_map(|line| {
                    let (id, body) = line.trim().split_once(' ')?;
                    let body = body.trim();
                    let status = body.split_once('|')?.0.trim();
                    (id == requirement.id && matches!(status, "PASS" | "FAIL" | "UNVERIFIED"))
                        .then_some(body)
                });
                let result = match (entries.next(), entries.next()) {
                    (Some(entry), None) => parse_item(requirement, role, entry, &verify),
                    (None, _) => (
                        CheckVerdict::Unverified,
                        "The check did not report this requirement.",
                    ),
                    _ => (
                        CheckVerdict::Unverified,
                        "The check reported conflicting or duplicate results.",
                    ),
                };
                let mut evidence = String::new();
                if role == ReviewRole::Qa && result.0 != CheckVerdict::Unverified {
                    if let Some(receipt) = field(result.1, "receipt") {
                        evidence.push_str(&format!("{receipt} | "));
                    }
                }
                evidence.extend(
                    result
                        .1
                        .chars()
                        .take(MAX_EVIDENCE_CHARS.saturating_sub(evidence.chars().count())),
                );
                ResultItem {
                    id: requirement.id.clone(),
                    status: result.0,
                    evidence,
                }
            })
            .collect();
        Self { items, note: None }
    }

    fn item(&self, requirement: &Requirement) -> (CheckVerdict, &str) {
        self.items
            .iter()
            .find(|item| item.id == requirement.id && !item.evidence.trim().is_empty())
            .map(|item| (item.status, item.evidence.as_str()))
            .unwrap_or((
                CheckVerdict::Unverified,
                self.note
                    .as_deref()
                    .unwrap_or("The check gave no evidence."),
            ))
    }

    pub fn verdict(&self, policy: &Policy) -> CheckVerdict {
        check_verdict(
            policy
                .requirements
                .iter()
                .map(|requirement| self.item(requirement).0),
        )
    }
}

fn parse_item<'a>(
    requirement: &Requirement,
    role: ReviewRole,
    line: &'a str,
    verify: &impl Fn(QaReference<'_>) -> bool,
) -> (CheckVerdict, &'a str) {
    let Some((status, evidence)) = line.split_once('|') else {
        return (
            CheckVerdict::Unverified,
            "The result has no evidence field.",
        );
    };
    let evidence = evidence.trim();
    if evidence.is_empty() {
        return (CheckVerdict::Unverified, "The result has no evidence.");
    }
    let status = match status.trim() {
        "PASS" => CheckVerdict::Pass,
        "FAIL" => CheckVerdict::Fail,
        "UNVERIFIED" => return (CheckVerdict::Unverified, evidence),
        _ => {
            return (
                CheckVerdict::Unverified,
                "The result did not use a recognized status.",
            )
        }
    };
    let supported = match role {
        ReviewRole::Code => code_evidence(evidence, status),
        ReviewRole::Qa => qa_evidence(requirement, evidence, status, verify),
    };
    if supported {
        (status, evidence)
    } else {
        (CheckVerdict::Unverified, match role {
            ReviewRole::Code => "No independent source observation or executed check was cited.",
            ReviewRole::Qa => "No matching recorded UI operation, observed outcome and receipt could be verified.",
        })
    }
}

fn fields<'a>(evidence: &'a str, name: &'static str) -> impl Iterator<Item = &'a str> + 'a {
    evidence
        .split('|')
        .filter_map(|part| part.trim().split_once('='))
        .filter_map(move |(key, value)| (key == name).then_some(value.trim()))
}

fn field<'a>(evidence: &'a str, name: &'static str) -> Option<&'a str> {
    let mut fields = fields(evidence, name);
    let value = fields.next();
    if fields.next().is_some() {
        return None;
    }
    value.filter(|value| !value.is_empty() && !matches!(*value, "-" | "N/A" | "none" | "unknown"))
}

fn code_evidence(evidence: &str, verdict: CheckVerdict) -> bool {
    let source = field(evidence, "source").is_some_and(|source| {
        source.rsplit_once(':').is_some_and(|(file, line)| {
            let (first, last) = line.trim().split_once('-').unwrap_or((line, line));
            !file.trim().is_empty()
                && first
                    .parse::<u32>()
                    .is_ok_and(|n| n > 0 && last.parse::<u32>().is_ok_and(|end| end >= n))
        })
    });
    let mut exits = fields(evidence, "exit");
    let raw_exit = exits.next();
    let exit = raw_exit.and_then(|exit| exit.parse::<i32>().ok());
    if exits.next().is_some()
        || (verdict == CheckVerdict::Pass && raw_exit.is_some() && exit != Some(0))
    {
        return false;
    }
    let run = field(evidence, "command").is_some() && exit.is_some();
    field(evidence, "observed").is_some() && (source || run)
}

fn qa_evidence(
    requirement: &Requirement,
    evidence: &str,
    verdict: CheckVerdict,
    verify: &impl Fn(QaReference<'_>) -> bool,
) -> bool {
    let label = requirement.label.to_lowercase();
    let desktop = [
        "[desktop]",
        "webview",
        "tauri",
        "desktop app",
        "native window",
        "桌面",
        "系统窗口",
    ]
    .iter()
    .any(|term| label.contains(*term));
    field(evidence, "operation").is_some()
        && field(evidence, "observed").is_some()
        && field(evidence, "receipt").is_some_and(|receipt| {
            let Some((kind, id)) = receipt.split_once(':') else {
                return false;
            };
            let kind = match kind {
                "desktop" => "desktop",
                "browser" if !desktop => "browser",
                _ => return false,
            };
            let component = label.trim_start().starts_with("[component]");
            !id.is_empty()
                && id.len() <= 120
                && verify(QaReference {
                    kind,
                    id,
                    verdict,
                    component,
                    requirement: &requirement.id,
                })
        })
}

fn check_verdict(results: impl Iterator<Item = CheckVerdict>) -> CheckVerdict {
    let mut all_pass = None;
    for status in results {
        if status == CheckVerdict::Fail {
            return CheckVerdict::Fail;
        }
        all_pass = Some(all_pass.unwrap_or(true) && status == CheckVerdict::Pass);
    }
    if all_pass == Some(true) {
        CheckVerdict::Pass
    } else {
        CheckVerdict::Unverified
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ReviewEvidence {
    format: u8,
    ui: bool,
    pub code: Option<StageResults>,
    pub qa: Option<StageResults>,
    pub qa_check_id: Option<i32>,
}

impl ReviewEvidence {
    pub fn new(policy: &Policy) -> Self {
        Self {
            format: EVIDENCE_FORMAT,
            ui: policy.ui,
            code: None,
            qa: None,
            qa_check_id: None,
        }
    }

    pub fn read(round: &Model) -> Option<Self> {
        let record = serde_json::from_str::<Self>(round.check_evidence.as_deref()?).ok()?;
        (record.format == EVIDENCE_FORMAT).then_some(record)
    }

    pub fn stage(&self, role: ReviewRole) -> Option<&StageResults> {
        match role {
            ReviewRole::Code => self.code.as_ref(),
            ReviewRole::Qa => self.qa.as_ref(),
        }
    }

    pub fn verdict(&self, policy: &Policy) -> CheckVerdict {
        if policy.issue.is_some() || self.ui != policy.ui {
            return CheckVerdict::Unverified;
        }
        check_verdict(self.roles().iter().map(|role| {
            self.stage(*role)
                .map(|stage| stage.verdict(policy))
                .unwrap_or(CheckVerdict::Unverified)
        }))
    }

    fn roles(&self) -> &[ReviewRole] {
        if self.ui {
            &[ReviewRole::Code, ReviewRole::Qa]
        } else {
            &[ReviewRole::Code]
        }
    }

    /// Aggregate every failing or unverified item's evidence in one follow-up.
    pub fn summary(&self, policy: &Policy) -> String {
        if let Some(issue) = &policy.issue {
            return issue.clone();
        }
        let mut lines = Vec::new();
        for &role in self.roles() {
            let Some(stage) = self.stage(role) else {
                continue;
            };
            if let Some(note) = &stage.note {
                lines.push(format!("{}: {note}", role.label()));
                continue;
            }
            for requirement in &policy.requirements {
                let (status, evidence) = stage.item(requirement);
                let status = match status {
                    CheckVerdict::Pass => continue,
                    CheckVerdict::Fail => "FAIL",
                    CheckVerdict::Unverified => "UNVERIFIED",
                };
                lines.push(format!(
                    "{} {status} [{}] {evidence}",
                    requirement.id,
                    role.label()
                ));
            }
        }
        lines.join("\n")
    }

    pub fn items(&self, policy: &Policy, inactive: Option<&str>) -> Vec<ReviewItem> {
        policy
            .requirements
            .iter()
            .map(|requirement| {
                let mut evidence = Vec::new();
                let status = if let Some(reason) = inactive {
                    evidence.push(reason.to_string());
                    "unverified"
                } else {
                    let stages: Vec<_> = self
                        .roles()
                        .iter()
                        .map(|&role| {
                            self.stage(role).map(|stage| {
                                let (status, proof) = stage.item(requirement);
                                evidence.push(format!("{}: {proof}", role.label()));
                                status
                            })
                        })
                        .collect();
                    if stages.contains(&Some(CheckVerdict::Fail)) {
                        "fail"
                    } else if stages.contains(&Some(CheckVerdict::Unverified)) {
                        "unverified"
                    } else if stages.contains(&None) {
                        "pending"
                    } else {
                        "pass"
                    }
                };
                ReviewItem {
                    id: requirement.id.clone(),
                    label: requirement.label.clone(),
                    status,
                    evidence: evidence.join("\n"),
                }
            })
            .collect()
    }
}

#[derive(Serialize)]
pub struct ReviewItem {
    id: String,
    label: String,
    status: &'static str,
    evidence: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> Policy {
        Policy::from_notes(Some(
            "[codeg-dev:v1:ui]\nR1 Display the active goal\nR2 [desktop] Switch windows",
        ))
        .unwrap()
    }

    #[test]
    fn only_the_exact_first_line_opts_in_and_bad_requirements_stay_gated() {
        assert!(Policy::from_notes(Some("ordinary note\n[codeg-dev:v1]\nR1 A")).is_none());
        assert!(Policy::from_notes(Some(" [codeg-dev:v1]\nR1 A")).is_none());
        assert!(Policy::from_notes(Some("[codeg-dev:v1]\nR1 A\nR1 B"))
            .unwrap()
            .issue
            .is_some());
        assert!(Policy::from_notes(Some("[codeg-dev:v1]\nR2 B"))
            .unwrap()
            .issue
            .is_some());
        assert!(Policy::from_notes(Some("[codeg-dev:v1]\nR1"))
            .unwrap()
            .issue
            .is_some());
        assert!(Policy::from_notes(Some("[codeg-dev:v1]\r\nR1 A\r\n"))
            .unwrap()
            .issue
            .is_none());
    }

    #[test]
    fn a_nominal_pass_with_no_proof_or_duplicate_results_cannot_pass() {
        let policy = policy();
        let report = StageResults::parse_code(&policy,
            "R1 background context\nR1 PASS | source=view.ts:2-4 | observed=visible\nR2 PASS | command=check | exit=0 | observed=ok");
        assert_eq!(report.verdict(&policy), CheckVerdict::Pass);
        let empty = StageResults::parse_code(&policy, "R1 PASS | looks good\nR2 PASS");
        assert_eq!(empty.verdict(&policy), CheckVerdict::Unverified);
        let duplicate = StageResults::parse_code(
            &policy,
            "R1 PASS | source=src/view.ts:42 | observed=active scope only\n\
             R1 FAIL | command=pnpm test | exit=1 | observed=old scope leaked\n\
             R2 PASS | source=windows.rs:18 | observed=active window updates",
        );
        assert_eq!(duplicate.verdict(&policy), CheckVerdict::Unverified);
        let bad_exit = StageResults::parse_code(
            &policy,
            "R1 PASS | source=src/view.ts:42 | command=pnpm test | exit=1 | observed=failed\n\
             R2 PASS | source=windows.rs:18 | observed=active window updates",
        );
        assert_eq!(bad_exit.verdict(&policy), CheckVerdict::Unverified);
    }

    #[test]
    fn ui_requires_both_reviews_and_desktop_requires_its_own_receipt() {
        let policy = policy();
        let mut evidence = ReviewEvidence::new(&policy);
        evidence.code = Some(StageResults::parse_code(
            &policy,
            "R1 PASS | source=src/view.ts:42 | observed=active scope only\n\
             R2 PASS | source=windows.rs:18 | observed=active window updates",
        ));
        assert_eq!(evidence.items(&policy, None)[0].status, "pending");
        assert_eq!(evidence.verdict(&policy), CheckVerdict::Unverified);
        evidence.qa = Some(StageResults::parse_qa(&policy,
            "R1 PASS | operation=opened task page and switched sessions | observed=active task only | receipt=browser:case 12\n\
             R2 PASS | operation=switched windows | observed=active window changed | receipt=browser:case 13", |_| true));
        assert_eq!(evidence.items(&policy, None)[0].status, "pass");
        assert_eq!(evidence.verdict(&policy), CheckVerdict::Unverified);
        let both = "R1 PASS | operation=opened task page and switched sessions | observed=active task only | receipt=browser:case 12\n\
                    R2 PASS | operation=switched native windows | observed=active window changed | receipt=desktop:case 13";
        evidence.qa = Some(StageResults::parse_qa(&policy, both, |_| false));
        assert_eq!(evidence.verdict(&policy), CheckVerdict::Unverified);
        evidence.qa = Some(StageResults::parse_qa(&policy,
            "R1 PASS | operation=opened task page and switched sessions | observed=active task only | receipt=browser:case 12\n\
             R2 PASS | operation=switched native windows | observed=active window changed | receipt=desktop:case 13",
             |receipt| matches!((receipt.kind, receipt.id, receipt.verdict),
                 ("browser", "case 12", CheckVerdict::Pass) | ("desktop", "case 13", CheckVerdict::Pass))));
        assert_eq!(evidence.verdict(&policy), CheckVerdict::Pass);
        assert_eq!(
            evidence.items(&policy, Some("stale"))[0].status,
            "unverified"
        );
    }

    #[test]
    fn failed_checks_are_aggregated_without_promoting_unverified_items() {
        let policy = policy();
        let mut evidence = ReviewEvidence::new(&policy);
        evidence.code = Some(StageResults::parse_code(&policy,
            "R1 FAIL | source=src/view.ts:42 | observed=former goal visible\nR2 UNVERIFIED | no desk"));
        evidence.qa = Some(StageResults::parse_qa(&policy,
            "R1 UNVERIFIED | page unavailable\n\
             R2 FAIL | operation=switched native windows | observed=window lost focus | receipt=desktop:case 13", |_| true));
        assert_eq!(evidence.verdict(&policy), CheckVerdict::Fail);
        let message = evidence.summary(&policy);
        assert!(message.contains("R1 FAIL [Code review]"));
        assert!(message.contains("R2 FAIL [Product QA]"));
        assert!(message.contains("R2 UNVERIFIED [Code review]"));
    }
}
