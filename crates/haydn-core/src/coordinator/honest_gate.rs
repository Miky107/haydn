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
        .any(|attempt| !attempt.probe && !attempt.selection.is_empty() && pass(attempt))
        && !all
            .iter()
            .any(|attempt| attempt.selection.is_empty() && pass(attempt))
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

/// A case the operator quarantined for this run.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Quarantined {
    pub verifier: String,
    pub case: String,
    pub reason: String,
}

/// The gate changes the case model reports (ADR 0093 §4): a case that passed
/// on the base tree and is skipped or gone on `subject`. It reads the run's
/// reports, so it holds for any report format. A quarantine is an operator
/// command, which is already the user's confirmation.
pub(super) fn case_effects(run: &Run, subject: &str) -> Vec<crate::gate_integrity::Effect> {
    use crate::gate_integrity::Effect;
    use crate::reports::cases::Outcome;
    let mut found = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for attempt in run
        .attempts
        .iter()
        .filter(|attempt| attempt.subject == subject)
    {
        let verifier = attempt.binding.id.as_str();
        if !seen.insert(verifier) {
            continue;
        }
        let Some(latest) = attempts(run, verifier, subject).into_iter().next_back() else {
            continue;
        };
        let Some(base) = base_of(run, &latest.binding).and_then(results_of) else {
            continue;
        };
        let now = results_of(latest);
        for name in base.names() {
            if base.outcome(name) != Some(Outcome::Pass) {
                continue;
            }
            let change = match now.as_ref().and_then(|results| results.outcome(name)) {
                Some(Outcome::Skip) => "passed on the base tree, skipped on the candidate",
                None if now.is_some() => {
                    "passed on the base tree, gone from the candidate's report"
                }
                _ => continue,
            };
            found.push(Effect::quarantine(verifier, name, change));
        }
    }
    found
}

/// [`case_effects`] of the run `run_id` on `subject`.
pub fn case_gate_effects(
    context: RunContext<'_>,
    run_id: &str,
    subject: &str,
) -> Result<Vec<crate::gate_integrity::Effect>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    Ok(case_effects(&run, subject))
}

/// The cases of `verifier` the operator quarantined in this run.
pub fn quarantined(
    context: RunContext<'_>,
    run_id: &str,
    verifier: &str,
) -> Result<std::collections::BTreeSet<String>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    Ok(run
        .quarantine
        .iter()
        .filter(|entry| entry.verifier == verifier)
        .map(|entry| entry.case.clone())
        .collect())
}

pub(super) fn quarantine(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    verifier: &str,
    case: &str,
    reason: String,
) -> Result<Response> {
    if reason.trim().is_empty()
        || reason.chars().count() > 500
        || reason.chars().any(char::is_control)
    {
        return Ok(reject("a quarantine needs a reason of 1 to 500 characters"));
    }
    if case.is_empty() || case.chars().any(char::is_control) {
        return Ok(reject("name the case to quarantine"));
    }
    if !run.bindings.iter().any(|binding| binding.id == verifier) {
        return Ok(reject(format!(
            "the policy declares no verifier {verifier}"
        )));
    }
    run.quarantine
        .retain(|entry| !(entry.verifier == verifier && entry.case == case));
    run.quarantine.push(Quarantined {
        verifier: verifier.to_owned(),
        case: case.to_owned(),
        reason,
    });
    record_run(tx, context.clock, run, "case_quarantined")?;
    Ok(Disposition::ReportRecorded {
        run_id: run.id.clone(),
        verifier: verifier.to_owned(),
        decided_revision: run.revision.to_string(),
    }
    .into())
}

/// The operator quarantines a case at the terminal.
pub fn quarantine_case(
    context: RunContext<'_>,
    operator: &dyn super::ports::Operator,
    run_id: String,
    request_id: String,
    verifier: String,
    case: String,
    reason: String,
) -> Result<Response> {
    validate_id(&request_id)?;
    let (revision, presentation) = {
        let conn = context.store.read()?;
        let run = load_run(conn.as_ref(), &run_id)?.ok_or("unknown run")?;
        (
            run.revision.to_string(),
            format!(
                "Quarantine a case known to flake. It still runs, up to 3 attempts, and never counts as a pass.\nRepository: {:?}\nRun: {}\nVerifier: {verifier}\nCase: {case}\nReason: {reason:?}",
                run.repository, run.id
            ),
        )
    };
    operator.require_available()?;
    if !operator.confirm(&presentation, "quarantine")? {
        return Ok(refuse(Disposition::Declined, "quarantine declined"));
    }
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id),
        request_id,
        expected_revision: Some(revision),
        input: Input::Quarantine {
            verifier,
            case,
            reason,
        },
    };
    dispatch(context, request, None, true)
}

/// What the newest finished attempt of `verifier` on `subject` showed.
pub struct Latest {
    /// The case-level result, when it printed one.
    pub results: Option<Results>,
    /// How the verifier selects cases, when it says.
    pub select: Vec<String>,
    pub passed: bool,
    /// The attempt ended as a failure of the command, not as a hang, a
    /// timeout or an environment fault.
    pub failed: bool,
}

pub fn latest_results(
    context: RunContext<'_>,
    run_id: &str,
    verifier: &str,
    subject: &str,
) -> Result<Option<Latest>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let Some(attempt) = attempts(&run, verifier, subject).into_iter().next_back() else {
        return Ok(None);
    };
    let outcome = attempt.receipt.as_ref().map(|receipt| receipt.outcome);
    Ok(Some(Latest {
        results: results_of(attempt),
        select: attempt
            .binding
            .report
            .as_ref()
            .map(|report| report.select.clone())
            .or_else(|| {
                run.bindings
                    .iter()
                    .find(|binding| binding.id == verifier)
                    .and_then(|binding| binding.report.as_ref())
                    .map(|report| report.select.clone())
            })
            .unwrap_or_default(),
        passed: outcome == Some(Outcome::CommandSucceeded),
        failed: outcome == Some(Outcome::CommandFailed)
            && !attempt
                .receipt
                .as_ref()
                .and_then(|receipt| receipt.cause())
                .is_some_and(Cause::is_environment),
    }))
}
