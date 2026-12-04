//! Review finding dispositions (ADR 0017): each finding of an observed
//! review is corrected, refuted, left unresolved, or deferred, and
//! delivery stays pending until every finding has one that still applies.

use std::collections::BTreeSet;
use std::path::Path;

use super::evaluation::{RecordedFinding, recorded_findings, reviewed};
use super::*;
use crate::review::Finding;

/// How a finding was settled. Refuting or deferring a finding takes the
/// local operator's confirmation.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum FindingDisposition {
    /// A later candidate fixes the finding, and the evidence checks it.
    Corrected {
        subject: String,
        verified_by: Evidence,
    },
    /// The finding still stands; delivery stays pending.
    Unresolved { reason: String },
    /// Evidence on the reviewed candidate shows the finding does not hold.
    Refuted { reason: String, evidence: Evidence },
    /// Accepted for now under the operator's authority.
    Deferred {
        reason: String,
        /// What the deferral covers.
        scope: String,
        /// What should bring the finding back.
        revisit: String,
    },
}

/// A recorded observation that supports a disposition.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Evidence {
    /// A finished attempt whose command succeeded on the subject.
    Attempt { attempt_id: String },
    /// An observed review of the subject that does not repeat the finding.
    Evaluation { evaluation_id: String },
}

impl FindingDisposition {
    pub(super) fn needs_operator(&self) -> bool {
        matches!(self, Self::Refuted { .. } | Self::Deferred { .. })
    }

    fn check_text(&self) -> std::result::Result<(), &'static str> {
        let fields: &[&String] = match self {
            Self::Corrected { .. } => &[],
            Self::Unresolved { reason } | Self::Refuted { reason, .. } => &[reason],
            Self::Deferred {
                reason,
                scope,
                revisit,
            } => &[reason, scope, revisit],
        };
        if fields.iter().any(|text| {
            text.trim().is_empty()
                || text.chars().count() > 2000
                || text.chars().any(char::is_control)
        }) {
            return Err("disposition text must contain 1 to 2000 printable characters");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Authority {
    Agent,
    LocalOperator,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct RecordedDisposition {
    finding_id: String,
    /// The criterion the disposition answers, `path` or `path#anchor`.
    criterion: String,
    /// The reviewed candidate the finding was raised on.
    finding_subject: String,
    disposition: FindingDisposition,
    authority: Authority,
}

pub(super) fn dispose(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    finding_id: String,
    criterion: String,
    disposition: FindingDisposition,
) -> Result<Response> {
    let repo = repository_for_run(context.repositories, run)?;
    let findings = recorded_findings(run);
    let Some(found) = findings.iter().find(|found| found.id == finding_id) else {
        return Ok(reject("the run records no such finding"));
    };
    if !found
        .criteria
        .contains(&criterion.split('#').next().unwrap_or(""))
    {
        return Ok(reject("the review was not judged against this criterion"));
    }
    if let Err(reason) = disposition.check_text() {
        return Ok(reject(reason));
    }
    if matches!(disposition, FindingDisposition::Corrected { .. })
        && super::interrogation::owns(run, &finding_id)
    {
        return Ok(reject(
            "a proven break is corrected when its criterion is met on a later candidate",
        ));
    }
    let finding_subject = found.subject.to_owned();
    let disposition = match disposition {
        FindingDisposition::Corrected {
            subject,
            verified_by,
        } => {
            let subject = repo.tree(&subject)?;
            if subject == finding_subject {
                return Ok(reject(
                    "a correction is a candidate other than the reviewed one",
                ));
            }
            if !supports(run, &verified_by, &subject, found.finding) {
                return Ok(reject(
                    "the evidence does not check the correction on its candidate",
                ));
            }
            if let Evidence::Attempt { attempt_id } = &verified_by
                && let Err(reason) = distinguishes(run, attempt_id, &finding_subject, found.finding)
            {
                return Ok(reject(reason));
            }
            FindingDisposition::Corrected {
                subject,
                verified_by,
            }
        }
        FindingDisposition::Refuted { reason, evidence } => {
            if !supports(run, &evidence, &finding_subject, found.finding) {
                return Ok(reject(
                    "the evidence does not refute the finding on the reviewed candidate",
                ));
            }
            FindingDisposition::Refuted { reason, evidence }
        }
        other => other,
    };
    let authority = if disposition.needs_operator() {
        Authority::LocalOperator
    } else {
        Authority::Agent
    };
    drop(findings);
    let recorded = RecordedDisposition {
        finding_id,
        criterion,
        finding_subject,
        disposition,
        authority,
    };
    run.finding_dispositions.push(recorded.clone());
    record_run(tx, context.clock, run, "finding_disposed")?;
    Ok(Disposition::FindingDisposed {
        run_id: run.id.clone(),
        decided_revision: run.revision.to_string(),
        finding: recorded,
    }
    .into())
}

/// Whether `evidence` is a successful check of `subject` that does not
/// repeat `finding`.
fn supports(run: &Run, evidence: &Evidence, subject: &str, finding: &Finding) -> bool {
    match evidence {
        Evidence::Attempt { attempt_id } => run.attempts.iter().any(|attempt| {
            attempt.id == *attempt_id
                && attempt.subject == subject
                && attempt.input.is_none()
                && attempt.disposition == AttemptState::Finished
                && attempt
                    .receipt
                    .as_ref()
                    .is_some_and(|receipt| receipt.outcome == Outcome::CommandSucceeded)
        }),
        Evidence::Evaluation { evaluation_id } => {
            reviewed(run, evaluation_id).is_some_and(|(reviewed, review)| {
                reviewed == subject
                    && !review.findings.iter().any(|other| {
                        other.title() == finding.title() && other.path() == finding.path()
                    })
            })
        }
    }
}

/// Whether the attempt's verifier covers the finding's path and failed on
/// the reviewed candidate, so that its success shows the correction.
fn distinguishes(
    run: &Run,
    attempt_id: &str,
    reviewed: &str,
    finding: &Finding,
) -> std::result::Result<(), &'static str> {
    let Some(attempt) = run.attempts.iter().find(|attempt| attempt.id == attempt_id) else {
        return Err("the run records no such attempt");
    };
    if !attempt.binding.applies_to(&[finding.path().to_owned()]) {
        return Err("the verifier does not cover the finding's path");
    }
    let failed = run.attempts.iter().any(|before| {
        before.binding.id == attempt.binding.id
            && before.subject == reviewed
            && before.input.is_none()
            && before.disposition == AttemptState::Finished
            && before
                .receipt
                .as_ref()
                .is_some_and(|receipt| receipt.outcome == Outcome::CommandFailed)
    });
    if !failed {
        return Err("the verifier must fail on the reviewed candidate to show the correction");
    }
    Ok(())
}

/// The latest disposition of a finding, whoever settled it.
pub(super) fn disposition<'a>(run: &'a Run, finding_id: &str) -> Option<&'a FindingDisposition> {
    latest(run, finding_id).map(|recorded| &recorded.disposition)
}

/// The latest disposition of each finding.
fn latest<'a>(run: &'a Run, finding_id: &str) -> Option<&'a RecordedDisposition> {
    run.finding_dispositions
        .iter()
        .rev()
        .find(|recorded| recorded.finding_id == finding_id)
}

/// Findings with no disposition, or one that leaves them unresolved.
pub(super) fn open_findings(run: &Run) -> Vec<(RecordedFinding<'_>, bool)> {
    recorded_findings(run)
        .into_iter()
        .filter(|found| !found.by_criterion && found.finding.blocks())
        .filter_map(
            |found| match latest(run, &found.id).map(|recorded| &recorded.disposition) {
                None => Some((found, false)),
                Some(FindingDisposition::Unresolved { .. }) => Some((found, true)),
                Some(_) => None,
            },
        )
        .collect()
}

/// Each finding that holds delivery of `subject`, with the reason.
pub(super) fn finding_blockers(
    repo: &dyn RepositoryView,
    run: &Run,
    subject: &str,
) -> Result<Vec<(String, &'static str)>> {
    let touched = |base: &str, candidate: &str| -> Result<BTreeSet<String>> {
        if base == candidate {
            return Ok(BTreeSet::new());
        }
        Ok(repo
            .changes(base, candidate)?
            .into_iter()
            .map(|change| change.path)
            .collect())
    };
    let mut blockers = Vec::new();
    for found in recorded_findings(run) {
        // A note is reported and holds nothing: only a demonstrable effect blocks.
        if found.by_criterion || !found.finding.blocks() {
            continue;
        }
        let path = found.finding.path();
        let reason = match latest(run, &found.id).map(|recorded| &recorded.disposition) {
            None => Some("finding_undisposed"),
            Some(FindingDisposition::Unresolved { .. }) => Some("finding_unresolved"),
            Some(FindingDisposition::Deferred { .. }) => None,
            Some(FindingDisposition::Refuted { .. }) => touched(found.subject, subject)?
                .iter()
                .any(|changed| Path::new(changed).starts_with(path))
                .then_some("finding_disposition_stale"),
            Some(FindingDisposition::Corrected {
                subject: corrected, ..
            }) => {
                let mut relevant = touched(found.subject, corrected)?;
                relevant.insert(path.to_owned());
                touched(corrected, subject)?
                    .iter()
                    .any(|changed| relevant.contains(changed))
                    .then_some("finding_disposition_stale")
            }
        };
        if let Some(reason) = reason {
            blockers.push((format!("finding:{}", found.id), reason));
        }
    }
    Ok(blockers)
}

/// Refute or defer a finding at an interactive local terminal.
#[allow(clippy::too_many_arguments)]
pub fn dispose_finding(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: String,
    revision: String,
    request_id: String,
    finding_id: String,
    criterion: String,
    disposition: FindingDisposition,
) -> Result<Response> {
    validate_id(&request_id)?;
    let word = match &disposition {
        FindingDisposition::Refuted { .. } => "refute",
        FindingDisposition::Deferred { .. } => "defer",
        _ => return Err("the operator refutes or defers a finding".into()),
    };
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id.clone()),
        request_id: request_id.clone(),
        expected_revision: Some(revision.clone()),
        input: Input::DisposeFinding {
            finding_id: finding_id.clone(),
            criterion: criterion.clone(),
            disposition: disposition.clone(),
        },
    };
    let conn = context.store.read()?;
    if let Some(result) = replay(
        conn.as_ref(),
        &request_id,
        &serde_json::to_string(&request)?,
    )? {
        return Ok(result);
    }
    let run = load_run(conn.as_ref(), &run_id)?.ok_or("unknown run")?;
    if revision != run.revision.to_string() {
        return Ok(refuse(
            Disposition::Stale,
            "a finding disposition requires the current run revision",
        ));
    }
    let findings = recorded_findings(&run);
    let Some(found) = findings.iter().find(|found| found.id == finding_id) else {
        return Ok(reject("the run records no such finding"));
    };
    operator.require_available()?;
    let presentation = format!(
        "Confirm the disposition of a review finding.\nRepository: {:?}\nRun: {}\nRevision: {}\nFinding: {}\nTitle: {:?}\nPath: {}\nReviewed candidate: {}\nCriterion: {}\nDisposition: {}",
        run.repository,
        run.id,
        revision,
        found.id,
        found.finding.title(),
        found.finding.path(),
        found.subject,
        criterion,
        serde_json::to_string(&disposition)?,
    );
    if !operator.confirm(&presentation, word)? {
        return Ok(refuse(
            Disposition::Declined,
            "finding disposition declined",
        ));
    }
    drop(findings);
    drop(conn);
    dispatch(context, request, None, true)
}

/// What `findings` reports: every finding of the run's observed reviews
/// and its latest disposition.
#[derive(Serialize, JsonSchema)]
pub struct FindingReport {
    schema_version: u32,
    run_id: String,
    revision: String,
    findings: Vec<FindingEntry>,
    /// Every break an adversary claimed, what Haydn's rerun showed and what
    /// the judge decided (ADR 0076).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    interrogations: Vec<super::interrogation::Summary>,
}

#[derive(Serialize, JsonSchema)]
struct FindingEntry {
    /// `<evaluation id>.<n>`, numbered from 1 in review order.
    finding_id: String,
    evaluation_id: String,
    /// The reviewed candidate tree.
    subject: String,
    /// The criteria the review was judged against.
    criteria: Vec<String>,
    finding: Finding,
    /// Whether it holds delivery: only a demonstrable effect does (ADR 0098).
    blocks: bool,
    disposition: Option<RecordedDisposition>,
}

pub(super) fn report(run: &Run) -> FindingReport {
    FindingReport {
        schema_version: 1,
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        interrogations: super::interrogation::summaries(run),
        findings: recorded_findings(run)
            .into_iter()
            .map(|found| FindingEntry {
                blocks: found.by_criterion || found.finding.blocks(),
                disposition: latest(run, &found.id).cloned(),
                finding_id: found.id,
                evaluation_id: found.evaluation_id.to_owned(),
                subject: found.subject.to_owned(),
                criteria: found.criteria.into_iter().map(str::to_owned).collect(),
                finding: found.finding.clone(),
            })
            .collect(),
    }
}
