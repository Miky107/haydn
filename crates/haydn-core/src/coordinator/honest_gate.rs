//! Honest-check gates (ADR 0092). A receipt says what was proven, never
//! more: zero cases, a flaky case, an environment failure, a hung process, a
//! narrowed run and a vacuous new test each keep a check from counting as a
//! pass. Every rule reads the run's attempts through the case model, so it
//! holds for any report format and knows no language.

use super::report_gate::base_of;
use super::*;
use crate::honest::{self, Cause, Evidence};
use crate::reports::{self, cases::Results};

pub(super) const NO_EVIDENCE: &str = "no_evidence";
pub(super) const FLAKY: &str = "flaky_case";
pub(super) const ENVIRONMENT: &str = "environment_cause";
pub(super) const HUNG: &str = "check_hung";
pub(super) const NARROWED: &str = "criterion_narrowed";
pub(super) const VACUOUS: &str = "vacuous_new_test";
pub(super) const UNPROVEN: &str = "new_test_unproven";

/// What a finished attempt's stdout says about its cases, when it says any.
pub(super) fn results_of(attempt: &Attempt) -> Option<Results> {
    let format = attempt.binding.report.as_ref()?.format;
    let stdout = attempt.receipt.as_ref()?.exit()?.stdout.as_ref()?;
    if stdout.truncated {
        return None;
    }
    reports::case_results(format, &stdout.text)
}

/// What the attempt's case-level result proves against the same verifier's on
/// the run's base tree. No case-level report is "case count unknown".
pub(super) fn evidence_of(run: &Run, attempt: &Attempt) -> Evidence {
    let base = base_of(run, &attempt.binding).and_then(results_of);
    honest::assess(results_of(attempt).as_ref(), base.as_ref())
}

fn declared(attempt: &Attempt, run: &Run) -> bool {
    attempt.source == ".haydn.toml" || run.bindings.is_empty()
}

/// The finished attempts of `verifier` on `subject`, oldest first.
fn attempts<'a>(run: &'a Run, verifier: &str, subject: &str) -> Vec<&'a Attempt> {
    run.attempts
        .iter()
        .filter(|attempt| {
            attempt.binding.id == verifier
                && attempt.subject == subject
                && attempt.disposition == AttemptState::Finished
                && attempt.input.is_none()
                && attempt.receipt.is_some()
                && declared(attempt, run)
        })
        .collect()
}

/// The cases that failed in one attempt on `subject` and passed in a later
/// one on the very same tree: a deterministic check does not do that.
pub(super) fn flaky_cases(run: &Run, verifier: &str, subject: &str) -> Vec<String> {
    let mut failed = std::collections::BTreeSet::new();
    let mut flaky = std::collections::BTreeSet::new();
    for attempt in attempts(run, verifier, subject) {
        let Some(results) = results_of(attempt) else {
            continue;
        };
        for name in results.names() {
            match results.outcome(name) {
                Some(crate::reports::cases::Outcome::Pass) if failed.contains(name) => {
                    flaky.insert(name.to_owned());
                }
                Some(outcome) if outcome.failing() => {
                    failed.insert(name.to_owned());
                }
                _ => {}
            }
        }
    }
    flaky.into_iter().collect()
}

/// Why the newest un-narrowed attempt of `verifier` on `subject` is not a
/// pass the gate can count, or `None`.
pub(super) fn shortfall(run: &Run, verifier: &str, subject: Option<&str>) -> Option<&'static str> {
    let subject = subject?;
    let all = attempts(run, verifier, subject);
    let last = all
        .iter()
        .rev()
        .find(|attempt| !attempt.probe && attempt.selection.is_empty())?;
    let receipt = last.receipt.as_ref()?;
    if receipt.outcome == Outcome::Hung {
        return Some(HUNG);
    }
    if receipt.cause().is_some_and(Cause::is_environment) {
        return Some(ENVIRONMENT);
    }
    if !flaky_cases(run, verifier, subject).is_empty() {
        return Some(FLAKY);
    }
    if receipt.outcome == Outcome::CommandSucceeded && evidence_of(run, last).blocks() {
        return Some(NO_EVIDENCE);
    }
    None
}

/// A passing attempt exists on `subject`, but only from a narrowed run.
pub(super) fn narrowed_only(run: &Run, verifier: &str, subject: Option<&str>) -> bool {
    let Some(subject) = subject else {
        return false;
    };
    let pass = |attempt: &&Attempt| {
        attempt
            .receipt
            .as_ref()
            .is_some_and(|receipt| receipt.outcome == Outcome::CommandSucceeded)
    };
    let all = attempts(run, verifier, subject);
    all.iter()
        .any(|attempt| !attempt.selection.is_empty() && pass(&attempt))
        && !all
            .iter()
            .any(|attempt| attempt.selection.is_empty() && pass(&attempt))
}

/// What a check shows in the words of `check` and `report`: the evidence, the
/// cause, flaky cases and the narrowing.
#[derive(Debug, Serialize)]
pub struct Section {
    pub verifier: String,
    pub evidence: Evidence,
    /// The label a verifier with no case-level report carries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<Cause>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub advice: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub flaky: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub selection: Vec<String>,
    pub hung: bool,
    /// The reason the gate holds, when it does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked: Option<&'static str>,
}

pub fn section(
    context: RunContext<'_>,
    run_id: &str,
    verifier: &str,
    subject: &str,
) -> Result<Option<Section>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let all = attempts(&run, verifier, subject);
    let Some(last) = all.last() else {
        return Ok(None);
    };
    let receipt = last.receipt.as_ref();
    let evidence = evidence_of(&run, last);
    let cause = receipt.and_then(|receipt| receipt.cause()).cloned();
    Ok(Some(Section {
        verifier: verifier.to_owned(),
        label: (evidence == Evidence::Unknown).then_some(honest::CASE_COUNT_UNKNOWN),
        evidence,
        advice: cause.as_ref().and_then(Cause::advice),
        cause,
        flaky: flaky_cases(&run, verifier, subject),
        selection: last.selection.clone(),
        hung: receipt.is_some_and(|receipt| receipt.outcome == Outcome::Hung),
        blocked: shortfall(&run, verifier, Some(subject)),
    }))
}

/// The cases the change adds and how each fares under the faults the run
/// qualified the verifier with: what a vacuous new test is read from.
pub(super) fn vacuous_gate(run: &Run, verifier: &str, subject: &str) -> Option<&'static str> {
    let candidate = attempts(run, verifier, subject)
        .into_iter()
        .rev()
        .find(|attempt| !attempt.probe && attempt.selection.is_empty())?;
    let now = results_of(candidate)?;
    let base = base_of(run, &candidate.binding).and_then(results_of)?;
    let added = honest::added_cases(&base, &now);
    if added.is_empty() {
        return None;
    }
    let mut proven = false;
    let mut vacuous = false;
    for found in run
        .qualifications
        .iter()
        .filter(|found| found.verifier == verifier && found.subject == subject)
    {
        let Some(faulted) = run
            .attempts
            .iter()
            .find(|attempt| attempt.id == found.attempt_id)
            .and_then(results_of)
        else {
            continue;
        };
        if honest::vacuous(&added, &faulted).is_empty() {
            proven = true;
        } else {
            vacuous = true;
        }
    }
    if proven {
        None
    } else if vacuous {
        Some(VACUOUS)
    } else {
        Some(UNPROVEN)
    }
}
