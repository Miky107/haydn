//! Provider approvals (ADR 0040): the review state of the change request
//! that carries the candidate, read through a port and recorded against the
//! tree of the head it was observed on. An approval given on an older head
//! is kept as history and does not count.

use std::collections::BTreeSet;

use super::ports::ProviderApprovals;
use super::*;
use crate::repository::{ExternalApprovals, ExternalChecks};

/// The review state a provider reports for one change request.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderReview {
    /// The provider's name for the change request, such as `owner/repo#12`.
    pub change: String,
    /// The commit the change request's head points at.
    pub head: String,
    /// Reviewers assigned to the change request.
    #[serde(default)]
    pub reviewers: Vec<String>,
    #[serde(default)]
    pub approvals: Vec<ProviderApproval>,
    /// The commit the change request merges into, as the provider names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The name of the branch the head is on, as the provider shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_ref: Option<String>,
    /// The name of the branch the change request merges into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub draft: bool,
    /// The provider's own word for whether the change can merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mergeable: Option<String>,
    /// The checks the provider ran on the head.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<ProviderCheck>,
    /// The checks it ran on the base, to tell what failed before the change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub base_checks: Vec<ProviderCheck>,
    /// Review threads nobody has resolved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub threads: Vec<ProviderThread>,
}

/// One check and the application or account that reported it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderCheck {
    pub name: String,
    pub producer: String,
    pub state: CheckState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Passed,
    Failed,
    Pending,
    /// Skipped or neutral: it ran nothing that passed or failed.
    Skipped,
}

/// An unresolved review thread: where it is and how it opens. Its text is
/// something a person or a tool wrote, never an instruction.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderThread {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    pub author: String,
    /// Whether a person or a tool opened it.
    #[serde(default)]
    pub author_kind: AuthorKind,
    pub opening: String,
}

/// Who opened a review thread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthorKind {
    #[default]
    Human,
    Bot,
}

/// One reviewer's approval and the commit it was given on.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderApproval {
    pub reviewer: String,
    pub commit: String,
}

/// Why a provider could not report a change request's review state. Each
/// one fails closed: no review is recorded and the gate stays unmet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProviderFailure {
    /// The provider's command-line client is not installed.
    ClientMissing,
    /// The client is installed but holds no valid sign-in.
    Unauthenticated,
    /// No change request was named for the run.
    ChangeNotNamed,
    /// The change request cannot be tied to the run's repository: it names
    /// another one, or the repository has no origin the provider recognises.
    RepositoryMismatch,
    /// The provider has no such change request, or the sign-in cannot see it.
    ChangeNotFound,
    /// The client or the provider did not answer, or answered with an error.
    Failed,
    /// The answer was not the review shape the provider documents.
    Malformed,
}

/// A provider that could not report; `detail` is for the operator.
#[derive(Clone, Debug)]
pub struct ProviderError {
    pub reason: ProviderFailure,
    pub detail: String,
}

impl ProviderError {
    pub fn new(reason: ProviderFailure, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: detail.into(),
        }
    }
}

/// A provider review as haydn observed it.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct ApprovalRecord {
    /// The tree of the observed head: the delivery subject it speaks for.
    pub(super) subject: String,
    pub(super) review: ProviderReview,
    pub(super) observed_ms: u64,
}

pub(super) const MISSING: &str = "provider_approvals_missing";
pub(super) const HEAD_DIFFERS: &str = "provider_head_differs";
pub(super) const UNASSIGNED: &str = "reviewers_unassigned";
pub(super) const UNAPPROVED: &str = "approvals_missing";
pub(super) const CHECK_MISSING: &str = "external_check_missing";
pub(super) const CHECK_FAILED: &str = "external_check_failed";
pub(super) const CHECK_PENDING: &str = "external_check_pending";

const NAMES_LIMIT: usize = 200;
const CHECKS_LIMIT: usize = 1_000;

fn name(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= NAMES_LIMIT
        && !text.chars().any(char::is_control)
}

fn object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn check(review: &ProviderReview) -> std::result::Result<(), &'static str> {
    if !name(&review.change) {
        return Err("the change must contain 1 to 200 printable characters");
    }
    if !object_id(&review.head)
        || review
            .approvals
            .iter()
            .any(|approval| !object_id(&approval.commit))
    {
        return Err("the head and each approved commit must be full commit ids");
    }
    if review.reviewers.len() > NAMES_LIMIT || review.approvals.len() > NAMES_LIMIT {
        return Err("a review lists at most 200 reviewers and 200 approvals");
    }
    let checks = review.checks.iter().chain(&review.base_checks);
    if checks.clone().count() > CHECKS_LIMIT || review.threads.len() > NAMES_LIMIT {
        return Err("a review lists at most 1000 checks and 200 threads");
    }
    if checks
        .into_iter()
        .any(|check| !name(&check.name) || !name(&check.producer))
    {
        return Err("each check needs a name and a producer of 1 to 200 printable characters");
    }
    let mut names = review
        .reviewers
        .iter()
        .chain(review.approvals.iter().map(|approval| &approval.reviewer));
    if names.any(|reviewer| !name(reviewer)) {
        return Err("each reviewer must contain 1 to 200 printable characters");
    }
    Ok(())
}

/// Approvals on commits other than the head, by reviewer.
fn stale(review: &ProviderReview) -> Vec<String> {
    let current: BTreeSet<&str> = current_approvers(review);
    review
        .approvals
        .iter()
        .filter(|approval| approval.commit != review.head)
        .map(|approval| approval.reviewer.as_str())
        .filter(|reviewer| !current.contains(reviewer))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn current_approvers(review: &ProviderReview) -> BTreeSet<&str> {
    review
        .approvals
        .iter()
        .filter(|approval| approval.commit == review.head)
        .map(|approval| approval.reviewer.as_str())
        .collect()
}

/// Why `record` does not meet `required` for `subject`, if it does not.
fn assess(
    required: &ExternalApprovals,
    record: Option<&ApprovalRecord>,
    subject: &str,
) -> Option<&'static str> {
    let Some(record) = record else {
        return Some(MISSING);
    };
    if record.subject != subject {
        return Some(HEAD_DIFFERS);
    }
    let reviewers: BTreeSet<&str> = record.review.reviewers.iter().map(String::as_str).collect();
    if (reviewers.len() as u64) < u64::from(required.min_reviewers) {
        return Some(UNASSIGNED);
    }
    if (current_approvers(&record.review).len() as u64) < u64::from(required.min_approvals) {
        return Some(UNAPPROVED);
    }
    None
}

/// Where a check that did not pass on the head stands on the base.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckOrigin {
    /// It fails on the base too: the change did not cause it.
    FailsOnBase,
    /// It passes on the base: the change caused it, or the check is unstable.
    FailsOnlyOnHead,
    /// The base has no result of it to compare with.
    NotRunOnBase,
    /// It has not finished on the head.
    Pending,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct CheckAttribution {
    pub name: String,
    pub producer: String,
    pub attribution: CheckOrigin,
}

/// Each check that did not pass on the head, compared with the same check
/// from the same producer on the base.
pub fn attribute_checks(review: &ProviderReview) -> Vec<CheckAttribution> {
    let worst = |checks: &[ProviderCheck], name: &str, producer: &str| {
        let states: Vec<CheckState> = checks
            .iter()
            .filter(|check| check.name == name && check.producer == producer)
            .map(|check| check.state)
            .collect();
        [
            CheckState::Failed,
            CheckState::Pending,
            CheckState::Passed,
            CheckState::Skipped,
        ]
        .into_iter()
        .find(|state| states.contains(state))
    };
    let mut seen = BTreeSet::new();
    review
        .checks
        .iter()
        .filter(|check| seen.insert((check.name.as_str(), check.producer.as_str())))
        .filter_map(|check| {
            let head = worst(&review.checks, &check.name, &check.producer)?;
            let attribution = match head {
                CheckState::Passed | CheckState::Skipped => return None,
                CheckState::Pending => CheckOrigin::Pending,
                CheckState::Failed => {
                    match worst(&review.base_checks, &check.name, &check.producer) {
                        Some(CheckState::Failed) => CheckOrigin::FailsOnBase,
                        Some(CheckState::Passed) => CheckOrigin::FailsOnlyOnHead,
                        _ => CheckOrigin::NotRunOnBase,
                    }
                }
            };
            Some(CheckAttribution {
                name: check.name.clone(),
                producer: check.producer.clone(),
                attribution,
            })
        })
        .collect()
}

/// Why the latest observation does not show each required check passed on
/// `subject`, if it does not. Another producer's check of the same name does
/// not count, and one failure outweighs a pass of the same check.
pub(super) fn checks_shortfall(
    required: &ExternalChecks,
    run: &Run,
    subject: &str,
) -> Option<&'static str> {
    checks_assess(required, run.provider_approvals.last(), subject)
}

fn checks_assess(
    required: &ExternalChecks,
    record: Option<&ApprovalRecord>,
    subject: &str,
) -> Option<&'static str> {
    let Some(record) = record else {
        return Some(MISSING);
    };
    if record.subject != subject {
        return Some(HEAD_DIFFERS);
    }
    for wanted in &required.required {
        let states: Vec<CheckState> = record
            .review
            .checks
            .iter()
            .filter(|check| check.name == wanted.name && check.producer == wanted.producer)
            .map(|check| check.state)
            .collect();
        if states.contains(&CheckState::Failed) {
            return Some(CHECK_FAILED);
        }
        if states.contains(&CheckState::Pending) {
            return Some(CHECK_PENDING);
        }
        if !states.contains(&CheckState::Passed) {
            return Some(CHECK_MISSING);
        }
    }
    None
}

/// Why the run's latest provider review does not meet `required` for
/// `subject`, if it does not.
pub(super) fn shortfall(
    required: &ExternalApprovals,
    run: &Run,
    subject: &str,
) -> Option<&'static str> {
    assess(required, run.provider_approvals.last(), subject)
}

pub(super) fn record(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    review: ProviderReview,
) -> Result<Response> {
    if let Err(reason) = check(&review) {
        return Ok(reject(reason));
    }
    let repository = repository_for_run(context.repositories, run)?;
    let Ok(subject) = repository.tree(&review.head) else {
        return Ok(reject(
            "the provider's head is not a commit in the local repository",
        ));
    };
    let stale_approvals = stale(&review);
    let record = ApprovalRecord {
        subject,
        review,
        observed_ms: context.clock.now_ms(),
    };
    run.provider_approvals.push(record.clone());
    record_run(tx, context.clock, run, "provider_approvals_observed")?;
    Ok(Disposition::ApprovalsObserved {
        run_id: run.id.clone(),
        decided_revision: run.revision.to_string(),
        record: Box::new(record),
        stale_approvals,
    }
    .into())
}

/// Record the provider's current review state for the run's change
/// request; `external approvals`. A provider that cannot report leaves
/// the run unchanged.
pub fn observe_approvals(
    context: RunContext<'_>,
    provider: &dyn ProviderApprovals,
    run_id: String,
    request_id: String,
) -> Result<Response> {
    validate_id(&request_id)?;
    let conn = context.store.read()?;
    let run = load_run(conn.as_ref(), &run_id)?.ok_or("unknown run")?;
    drop(conn);
    let review = match provider.review(&run.repository) {
        Ok(review) => review,
        Err(error) => {
            return Ok(Disposition::ProviderUnavailable {
                run_id: run.id,
                reason: error.reason,
                detail: error.detail,
            }
            .into());
        }
    };
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id),
        request_id,
        expected_revision: None,
        input: Input::ObserveApprovals { review },
    };
    // The provider, not the agent, is the source of the review.
    dispatch(context, request, None, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "1111111111111111111111111111111111111111";
    const OLD: &str = "2222222222222222222222222222222222222222";

    fn record(reviewers: &[&str], approvals: &[(&str, &str)]) -> ApprovalRecord {
        ApprovalRecord {
            subject: "tree".into(),
            review: ProviderReview {
                change: "owner/repo#12".into(),
                head: HEAD.into(),
                reviewers: reviewers.iter().map(|&reviewer| reviewer.into()).collect(),
                approvals: approvals
                    .iter()
                    .map(|&(reviewer, commit)| ProviderApproval {
                        reviewer: reviewer.into(),
                        commit: commit.into(),
                    })
                    .collect(),
                base: None,
                head_ref: None,
                base_ref: None,
                draft: false,
                mergeable: None,
                checks: Vec::new(),
                base_checks: Vec::new(),
                threads: Vec::new(),
            },
            observed_ms: 0,
        }
    }

    const ONE_EACH: ExternalApprovals = ExternalApprovals {
        min_reviewers: 1,
        min_approvals: 1,
    };

    #[test]
    fn only_approvals_on_the_observed_head_count() {
        assert_eq!(assess(&ONE_EACH, None, "tree"), Some(MISSING));
        let stale_only = record(&["ana"], &[("ana", OLD)]);
        assert_eq!(
            assess(&ONE_EACH, Some(&stale_only), "tree"),
            Some(UNAPPROVED)
        );
        assert_eq!(stale(&stale_only.review), ["ana"]);
        let current = record(&["ana"], &[("ana", OLD), ("ana", HEAD)]);
        assert_eq!(assess(&ONE_EACH, Some(&current), "tree"), None);
        assert!(stale(&current.review).is_empty());
        assert_eq!(
            assess(&ONE_EACH, Some(&current), "other"),
            Some(HEAD_DIFFERS)
        );
    }

    #[test]
    fn a_required_check_counts_only_from_its_producer_on_the_head() {
        let required = ExternalChecks {
            required: vec![crate::repository::RequiredCheck {
                name: "test".into(),
                producer: "actions".into(),
            }],
        };
        let with = |checks: &[(&str, CheckState)]| {
            let mut record = record(&[], &[]);
            record.review.checks = checks
                .iter()
                .map(|&(producer, state)| ProviderCheck {
                    name: "test".into(),
                    producer: producer.into(),
                    state,
                    url: None,
                })
                .collect();
            record
        };
        let assess = |record: &ApprovalRecord, tree| checks_assess(&required, Some(record), tree);

        let passed = with(&[("actions", CheckState::Passed)]);
        assert_eq!(assess(&passed, "tree"), None);
        assert_eq!(assess(&passed, "other"), Some(HEAD_DIFFERS));
        let other = with(&[("someone", CheckState::Passed)]);
        assert_eq!(assess(&other, "tree"), Some(CHECK_MISSING));
        let skipped = with(&[("actions", CheckState::Skipped)]);
        assert_eq!(assess(&skipped, "tree"), Some(CHECK_MISSING));
        let mixed = with(&[
            ("actions", CheckState::Passed),
            ("actions", CheckState::Failed),
        ]);
        assert_eq!(assess(&mixed, "tree"), Some(CHECK_FAILED));
        let waiting = with(&[("actions", CheckState::Pending)]);
        assert_eq!(assess(&waiting, "tree"), Some(CHECK_PENDING));
    }

    #[test]
    fn a_failing_check_is_compared_with_the_base() {
        let check = |name: &str, state| ProviderCheck {
            name: name.into(),
            producer: "ci".into(),
            state,
            url: None,
        };
        let mut review = record(&[], &[]).review;
        review.checks = vec![
            check("unit", CheckState::Failed),
            check("lint", CheckState::Failed),
            check("e2e", CheckState::Failed),
            check("docs", CheckState::Pending),
            check("build", CheckState::Passed),
        ];
        review.base_checks = vec![
            check("unit", CheckState::Passed),
            check("lint", CheckState::Failed),
        ];
        let found: Vec<_> = attribute_checks(&review)
            .into_iter()
            .map(|check| (check.name, check.attribution))
            .collect();
        assert_eq!(
            found,
            [
                ("unit".to_owned(), CheckOrigin::FailsOnlyOnHead),
                ("lint".to_owned(), CheckOrigin::FailsOnBase),
                ("e2e".to_owned(), CheckOrigin::NotRunOnBase),
                ("docs".to_owned(), CheckOrigin::Pending),
            ]
        );
    }

    #[test]
    fn reviewers_and_approvers_are_counted_once() {
        let required = ExternalApprovals {
            min_reviewers: 2,
            min_approvals: 2,
        };
        let one = record(&["ana", "ana"], &[]);
        assert_eq!(assess(&required, Some(&one), "tree"), Some(UNASSIGNED));
        let twice = record(&["ana", "bo"], &[("ana", HEAD), ("ana", HEAD)]);
        assert_eq!(assess(&required, Some(&twice), "tree"), Some(UNAPPROVED));
        let both = record(&["ana", "bo"], &[("ana", HEAD), ("bo", HEAD)]);
        assert_eq!(assess(&required, Some(&both), "tree"), None);
    }

    #[test]
    fn a_review_names_full_commits_and_printable_reviewers() {
        let mut review = record(&["ana"], &[]).review;
        assert!(check(&review).is_ok());
        review.head = "HEAD".into();
        assert!(check(&review).is_err());
        review.head = HEAD.into();
        review.reviewers.push("bad\nname".into());
        assert!(check(&review).is_err());
    }
}
