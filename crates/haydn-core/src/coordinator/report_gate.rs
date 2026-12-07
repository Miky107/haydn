//! Report gates (ADR 0069). A verifier that declares a report format is
//! compared with its own receipt on the run's base tree: the delta, the
//! bars touched units must meet, and what the operator waived. The result
//! is recorded in the run, so status, hooks and delivery read it without
//! the repository.

use super::*;
use crate::reports::{self, Condition, Debt, Evaluation, Format, Shortfall};
use crate::repository::RepositoryView;

/// A candidate was compared with the base and, when that was impossible,
/// why not.
#[derive(Deserialize, Serialize)]
pub(super) struct ReportGate {
    pub verifier: String,
    pub format: Format,
    /// The candidate tree.
    pub subject: String,
    pub candidate_attempt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_attempt: Option<String>,
    /// What the instrument was when it measured the candidate; a
    /// qualification holds only for the same one.
    #[serde(default)]
    pub verifier_identity: String,
    #[serde(default)]
    pub environment_identity: String,
    pub result: GateResult,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum GateResult {
    Compared { evaluation: Box<Evaluation> },
    Incomparable { reason: String, fix: String },
}

/// The operator's decision that one touched unit need not improve in this run.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Waiver {
    pub verifier: String,
    pub debt: String,
    /// What the unit measured when it was waived; a different value is a
    /// different debt.
    pub value: String,
    pub reason: String,
    /// The first millisecond it no longer holds; none means it does not end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
}

pub(super) const NOT_COMPARED: &str = "report_not_compared";
pub(super) const INCOMPARABLE: &str = "report_incomparable";
pub(super) const REGRESSED: &str = "report_regressed";
pub(super) const DEBT: &str = "report_debt";
pub(super) const UNQUALIFIED: &str = "report_unqualified";

/// The verdict a gate gives on `condition`: the reason it is unmet, or `None`.
/// A gate also needs a current qualification of its instrument.
pub(super) fn shortfall(
    run: &Run,
    verifier: &str,
    subject: Option<&str>,
    condition: Condition,
) -> Option<&'static str> {
    let Some(gate) = subject.and_then(|subject| latest(run, verifier, subject)) else {
        return Some(NOT_COMPARED);
    };
    match &gate.result {
        GateResult::Incomparable { .. } => Some(INCOMPARABLE),
        GateResult::Compared { evaluation } => evaluation
            .shortfall(condition, |debt| waived(run, verifier, debt))
            .map(|shortfall| match shortfall {
                Shortfall::Regressed => REGRESSED,
                Shortfall::Debt(_) => DEBT,
            })
            .or_else(|| (qualification(run, gate) != Standing::Current).then_some(UNQUALIFIED)),
    }
}

/// Whether the instrument that measured a gate was shown to catch a seeded fault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    /// A fault was caught by this verifier in this environment.
    Current,
    /// No fault was ever caught by this verifier.
    Missing,
    /// One was, but the verifier's command, report format or declared
    /// inputs have changed since.
    VerifierChanged,
    /// One was, but the environment has changed since.
    EnvironmentChanged,
    /// One was, but a path the lever covers has changed since (ADR 0075).
    CoverageChanged,
    /// A fault was caught, but an optional case run since (a control, a
    /// tool error, a threshold) showed the instrument misbehaving (ADR 0092).
    CaseFailed,
}

fn qualification(run: &Run, gate: &ReportGate) -> Standing {
    standing_by(
        run,
        &gate.verifier,
        &gate.verifier_identity,
        &gate.environment_identity,
    )
    .0
}

fn standing_by(
    run: &Run,
    verifier: &str,
    verifier_identity: &str,
    environment_identity: &str,
) -> (Standing, Option<String>) {
    let caught: Vec<&Qualification> = run
        .qualifications
        .iter()
        .filter(|found| found.verifier == verifier && found.detected_by.is_some())
        .collect();
    if let Some(found) = caught.iter().rev().find(|found| {
        found.verifier_identity == verifier_identity
            && found.environment_identity == environment_identity
    }) {
        let standing =
            if optional_case_failed(run, verifier, verifier_identity, environment_identity) {
                Standing::CaseFailed
            } else {
                Standing::Current
            };
        (standing, Some(found.attempt_id.clone()))
    } else if caught.is_empty() {
        (Standing::Missing, None)
    } else if caught
        .iter()
        .any(|found| found.verifier_identity == verifier_identity)
    {
        (Standing::EnvironmentChanged, None)
    } else {
        (Standing::VerifierChanged, None)
    }
}

/// The latest run of any optional case, for this very instrument, said it
/// misbehaved. A later run of the same case that behaves clears it.
fn optional_case_failed(
    run: &Run,
    verifier: &str,
    verifier_identity: &str,
    environment_identity: &str,
) -> bool {
    use crate::honest::QualCase;
    [
        QualCase::Control,
        QualCase::ToolError,
        QualCase::BelowThreshold,
    ]
    .into_iter()
    .any(|case| {
        run.qualifications
            .iter()
            .rev()
            .find(|found| {
                found.verifier == verifier
                    && found.case == case
                    && found.verifier_identity == verifier_identity
                    && found.environment_identity == environment_identity
            })
            .is_some_and(|found| found.behaved == Some(false))
    })
}

/// The newest gate of `verifier` on any candidate.
fn newest<'a>(run: &'a Run, verifier: &str) -> Option<&'a ReportGate> {
    run.report_gates
        .iter()
        .rev()
        .find(|gate| gate.verifier == verifier)
}

/// Whether the verifier's qualification stands for the instrument as it was
/// last measured. Without a measurement there is nothing to compare, so any
/// caught fault stands.
pub(super) fn qualified(run: &Run, verifier: &str) -> bool {
    match newest(run, verifier) {
        Some(gate) => qualification(run, gate) == Standing::Current,
        None => run
            .qualifications
            .iter()
            .any(|found| found.verifier == verifier && found.detected_by.is_some()),
    }
}

/// The verifiers whose qualification a change of verifier or environment
/// made stale, each with what the instrument is now.
pub(super) fn stale(run: &Run) -> Vec<(String, String)> {
    let mut seen: Vec<&str> = Vec::new();
    let mut found = Vec::new();
    for gate in run.report_gates.iter().rev() {
        if seen.contains(&gate.verifier.as_str()) {
            continue;
        }
        seen.push(&gate.verifier);
        if matches!(
            qualification(run, gate),
            Standing::VerifierChanged | Standing::EnvironmentChanged
        ) {
            found.push((
                gate.verifier.clone(),
                format!("{}/{}", gate.verifier_identity, gate.environment_identity),
            ));
        }
    }
    found.reverse();
    found
}

/// How a verifier's instrument stands now, wherever it ran: whether a fault
/// it caught was seeded in this same command and environment, and that
/// fault's attempt. The environment is the latest finished run of it, even a
/// qualification's own; the command is the one the run's policy declares.
pub(super) fn standing_of(
    run: &Run,
    repository: &dyn RepositoryView,
    verifier: &str,
) -> Result<(Standing, Option<String>)> {
    let caught: Vec<&Qualification> = run
        .qualifications
        .iter()
        .filter(|found| found.verifier == verifier && found.detected_by.is_some())
        .collect();
    let latest = run.attempts.iter().rev().find(|attempt| {
        attempt.binding.id == verifier
            && attempt.disposition == AttemptState::Finished
            && attempt.input.is_none()
    });
    let (Some(binding), Some(latest)) = (
        run.bindings.iter().find(|binding| binding.id == verifier),
        latest,
    ) else {
        return Ok((Standing::Missing, None));
    };
    if caught.is_empty() {
        return Ok((Standing::Missing, None));
    }
    let environment = environment_identity(latest);
    let (mut same_command, mut same_environment) = (false, None);
    for found in caught.iter().rev() {
        let identity = verifier_identity(repository, binding, &found.subject)?;
        if identity != found.verifier_identity {
            continue;
        }
        same_command = true;
        if found.environment_identity == environment {
            same_environment = Some(found.attempt_id.clone());
            break;
        }
    }
    Ok(match (same_environment, same_command) {
        (Some(attempt), _) => (Standing::Current, Some(attempt)),
        (None, true) => (Standing::EnvironmentChanged, None),
        (None, false) => (Standing::VerifierChanged, None),
    })
}

pub(super) fn latest<'a>(run: &'a Run, verifier: &str, subject: &str) -> Option<&'a ReportGate> {
    run.report_gates
        .iter()
        .rev()
        .find(|gate| gate.verifier == verifier && gate.subject == subject)
}

/// What the report of `verifier` on `subject` shows against the run's base,
/// as a count of what got better and whether anything got worse; `None`
/// when it was not compared.
pub(super) fn movement(run: &Run, verifier: &str, subject: &str) -> Option<(usize, bool)> {
    let gate = latest(run, verifier, subject)?;
    let GateResult::Compared { evaluation } = &gate.result else {
        return None;
    };
    let better = &evaluation.improved;
    let counted = better.units_improved + better.results_fixed + better.cases_fixed;
    Some((counted + better.worst_touched.len(), evaluation.regression))
}

fn waived(run: &Run, verifier: &str, debt: &Debt) -> bool {
    run.report_waivers.iter().any(|waiver| {
        waiver.verifier == verifier
            && waiver.debt == debt.id
            && waiver.value == debt.value
            && super::rules::live(run, waiver.expires_ms)
    })
}

/// The latest finished attempt of `verifier` on `subject`.
pub(super) fn candidate<'a>(run: &'a Run, verifier: &str, subject: &str) -> Option<&'a Attempt> {
    run.attempts.iter().rev().find(|attempt| {
        attempt.binding.id == verifier
            && attempt.binding.report.is_some()
            && attempt.subject == subject
            && attempt.disposition == AttemptState::Finished
            && attempt.input.is_none()
    })
}

/// The receipt of the same verifier, command and report format on the
/// run's base tree: a recorded one, whoever asked for it.
pub(super) fn base_of<'a>(run: &'a Run, binding: &Binding) -> Option<&'a Attempt> {
    run.attempts.iter().rev().find(|attempt| {
        attempt.binding == *binding
            && attempt.subject == run.baseline
            && attempt.disposition == AttemptState::Finished
            && attempt.input.is_none()
            && attempt.receipt.is_some()
    })
}

/// What the verifier printed, when it printed all of it.
pub(super) fn report_text(attempt: &Attempt) -> std::result::Result<&str, String> {
    let receipt = attempt
        .receipt
        .as_ref()
        .ok_or("the attempt has no receipt")?;
    if !matches!(
        receipt.outcome,
        Outcome::CommandSucceeded | Outcome::CommandFailed
    ) {
        return Err(format!(
            "the attempt ended as {}, so its output is no report",
            serde_json::to_value(receipt.outcome)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default()
        ));
    }
    let stdout = receipt
        .exit()
        .and_then(|exit| exit.stdout.as_ref())
        .ok_or("the receipt kept no stdout")?;
    if stdout.truncated {
        return Err(
            "the receipt keeps at most 256 KiB of stdout and this report is longer: print a smaller report"
                .to_owned(),
        );
    }
    Ok(&stdout.text)
}

/// The base tree a verifier's receipt is compared with, when the run has
/// none for it yet.
pub(super) fn missing_base(run: &Run, verifier: &str) -> Option<String> {
    let binding = run
        .bindings
        .iter()
        .find(|binding| binding.id == verifier && binding.report.is_some())?;
    base_of(run, binding)
        .is_none()
        .then(|| run.baseline.clone())
}

/// What `attempt`'s receipt shows against the base's: the comparison, or why
/// there is none, with the base attempt it used.
///
/// A qualification run (`keyed` false) damages the tree on purpose, its
/// instrument's inputs included, so the key of its numbers is no question.
fn evaluate(
    run: &Run,
    repository: &dyn RepositoryView,
    attempt: &Attempt,
    keyed: bool,
) -> Result<(GateResult, Option<String>, Format)> {
    let verifier = &attempt.binding.id;
    let format = attempt
        .binding
        .report
        .as_ref()
        .map(|report| report.format)
        .ok_or("an attempt names a report")?;
    let base = base_of(run, &attempt.binding);
    let fix_check = format!("haydn check {verifier} --subject {}", run.baseline);
    let result = match base {
        None => GateResult::Incomparable {
            reason: format!(
                "no receipt of {verifier} with this command and format exists on the base tree {}",
                run.baseline
            ),
            fix: format!(
                "{fix_check}; when it reports no_runner, write the environment on the base or define it with `haydn environment facts`"
            ),
        },
        Some(base) => {
            let mismatch = if keyed {
                key_mismatch(repository, base, attempt).err()
            } else {
                None
            };
            let compared = mismatch
                .map_or(Ok(()), Err)
                .and_then(|()| {
                    report_text(base)
                        .map_err(|reason| format!("the base receipt is unusable: {reason}"))
                })
                .and_then(|base_text| {
                    let candidate_text = report_text(attempt)
                        .map_err(|reason| format!("the candidate receipt is unusable: {reason}"))?;
                    let changed =
                        reports::lines::between(repository, &run.baseline, &attempt.subject)
                            .map_err(|error| {
                                format!("the changed lines are unavailable: {error}")
                            })?;
                    reports::compare_text(
                        format,
                        base_text,
                        candidate_text,
                        &reports::Context {
                            changed: &changed,
                            bars: &run.report_bars,
                            quality: &run.quality,
                        },
                    )
                });
            match compared {
                Ok(evaluation) => GateResult::Compared {
                    evaluation: Box::new(evaluation),
                },
                Err(reason) => GateResult::Incomparable {
                    reason,
                    fix: format!(
                        "make {verifier} print a valid {} report on stdout, then `haydn check {verifier}` and `{fix_check}`",
                        format.as_str()
                    ),
                },
            }
        }
    };
    Ok((result, base.map(|base| base.id.clone()), format))
}

/// The key a report attempt's numbers were measured under (ADR 0102): the
/// time it was allowed, the environment it ran in and its instrument.
pub(super) fn key_of(
    repository: &dyn RepositoryView,
    attempt: &Attempt,
) -> Result<crate::comparability::Key> {
    Ok(crate::comparability::Key {
        budget: Some(format!(
            "timeout={}s",
            attempt
                .declared_resources()
                .and_then(|resources| resources.timeout_seconds)
                .unwrap_or(60)
        )),
        environment: Some(environment_identity(attempt)),
        evaluator: Some(verifier_identity(
            repository,
            &attempt.binding,
            &attempt.subject,
        )?),
        model: None,
    })
}

/// Why two attempts' numbers cannot be compared, when their keys differ.
fn key_mismatch(
    repository: &dyn RepositoryView,
    base: &Attempt,
    candidate: &Attempt,
) -> std::result::Result<(), String> {
    let keys = key_of(repository, base).and_then(|base| Ok((base, key_of(repository, candidate)?)));
    let (base, candidate) = keys.map_err(|error| format!("the keys are unavailable: {error}"))?;
    base.compare(&candidate).map_err(|error| error.label())
}

/// What the instrument was: its command, report format and the content of
/// its declared inputs on `tree`.
pub(super) fn verifier_identity(
    repository: &dyn RepositoryView,
    binding: &Binding,
    tree: &str,
) -> Result<String> {
    use sha2::{Digest, Sha256};
    let entries = repository.entries(tree)?;
    let mut text = format!("{}\n", binding.argv.join("\u{1f}"));
    if let Some(report) = &binding.report {
        text.push_str(report.format.as_str());
        let mut inputs = report.inputs.clone();
        inputs.sort();
        for input in inputs {
            let object = entries
                .iter()
                .find(|entry| entry.path == input)
                .map_or("absent", |entry| entry.object.as_str());
            text.push_str(&format!("\n{input}={object}"));
        }
    }
    Ok(format!("{:x}", Sha256::digest(text.as_bytes())))
}

/// What the attempt ran in: the runner and the repository's environment.
pub(super) fn environment_identity(attempt: &Attempt) -> String {
    format!(
        "{}|{}",
        attempt.runner.as_deref().unwrap_or(""),
        attempt
            .environment
            .as_ref()
            .map_or("", |environment| environment.definition.as_str())
    )
}

/// Compare the candidate's receipt with the base's and record the result.
pub(super) fn compare(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    verifier: &str,
    subject: &str,
) -> Result<Response> {
    let repository = repository_for_run(context.repositories, run)?;
    let subject = repository.tree(subject)?;
    let Some(attempt) = candidate(run, verifier, &subject) else {
        return Ok(reject(format!(
            "no finished attempt of {verifier} with a declared report is on this candidate; run `haydn check {verifier}`"
        )));
    };
    let (result, base_attempt, format) = evaluate(run, repository.as_ref(), attempt, true)?;
    let record = ReportGate {
        verifier: verifier.to_owned(),
        format,
        subject: subject.clone(),
        candidate_attempt: attempt.id.clone(),
        base_attempt,
        verifier_identity: verifier_identity(repository.as_ref(), &attempt.binding, &subject)?,
        environment_identity: environment_identity(attempt),
        result,
    };
    // A qualification the repository already earned for this very
    // instrument and environment holds in this run too.
    if qualification(run, &record) != Standing::Current
        && let Some(earned) = inherited(
            tx,
            run,
            verifier,
            &record.verifier_identity,
            &record.environment_identity,
            None,
        )?
    {
        run.qualifications.push(earned);
    }
    run.report_gates
        .retain(|gate| !(gate.verifier == verifier && gate.subject == subject));
    run.report_gates.push(record);
    // Only the latest candidates matter; a long run keeps a short list.
    let excess = run.report_gates.len().saturating_sub(64);
    run.report_gates.drain(..excess);
    record_run(tx, context.clock, run, "report_compared")?;
    Ok(Disposition::ReportRecorded {
        run_id: run.id.clone(),
        verifier: verifier.to_owned(),
        decided_revision: run.revision.to_string(),
    }
    .into())
}

/// A seeded fault the verifier was shown to catch, or not (ADR 0069).
#[derive(Deserialize, Serialize)]
pub(super) struct Qualification {
    pub verifier: String,
    pub verifier_identity: String,
    pub environment_identity: String,
    /// Digest of the patch that seeded the fault.
    pub patch_digest: String,
    /// Digest of the files a lever covered on `subject` when the instrument
    /// was qualified; a later candidate that covers other bytes needs a new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<String>,
    /// The real past mistake the patch was taken from, when it was one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault_from: Option<FaultOrigin>,
    /// The candidate the patch was applied to, and the tree it made.
    pub subject: String,
    pub faulted: String,
    pub attempt_id: String,
    /// How the instrument noticed: `failed` (the command failed) or
    /// `regressed` (its report was worse than the base's). Absent when it
    /// noticed nothing, which qualifies nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_by: Option<String>,
    /// Which case this was: a fault, or one of the optional cases (ADR 0092).
    #[serde(default)]
    pub case: crate::honest::QualCase,
    /// Whether the check behaved as the case demands. Absent on records made
    /// before cases existed, which were all faults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behaved: Option<bool>,
    pub at_ms: u64,
}

/// The commit a fault patch was taken from (ADR 0080): the mistake itself, or
/// the fix that undid it, reversed.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
pub struct FaultOrigin {
    pub commit: String,
    /// The patch is the inverse of the commit, a fix.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub revert: bool,
}

/// A qualification another run of the repository recorded for the same
/// verifier and environment identity.
/// With `coverage`, only one made on those very covered bytes.
pub(super) fn inherited(
    records: &dyn Records,
    run: &Run,
    verifier: &str,
    verifier_identity: &str,
    environment_identity: &str,
    coverage: Option<&str>,
) -> Result<Option<Qualification>> {
    for (id, state) in records.runs()? {
        if id == run.id {
            continue;
        }
        let Ok(other) = serde_json::from_str::<Run>(&state) else {
            continue;
        };
        if other.repository != run.repository {
            continue;
        }
        if let Some(found) = other.qualifications.into_iter().rev().find(|found| {
            found.verifier == verifier
                && found.detected_by.is_some()
                && found.verifier_identity == verifier_identity
                && found.environment_identity == environment_identity
                && coverage.is_none_or(|coverage| found.coverage.as_deref() == Some(coverage))
        }) {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// Record what the verifier did on a tree with a seeded fault.
fn refusal(case: crate::honest::QualCase) -> String {
    use crate::honest::QualCase::*;
    match case {
        Fault => "the instrument did not detect the seeded fault",
        Control => "the instrument failed or regressed on a change with no violation",
        ToolError => "the instrument passed although its own command or input was broken",
        BelowThreshold => "the instrument did not pass a change just under its threshold",
    }
    .to_owned()
}

/// Every case the verifier's qualification has run, the latest of each kind.
pub(super) fn cases_ran(run: &Run, verifier: &str) -> Vec<super::response::QualRan> {
    let mut latest: Vec<super::response::QualRan> = Vec::new();
    for found in run
        .qualifications
        .iter()
        .filter(|found| found.verifier == verifier)
    {
        let behaved = found.behaved.unwrap_or(found.detected_by.is_some());
        match latest.iter_mut().find(|ran| ran.case == found.case) {
            Some(ran) => ran.behaved = behaved,
            None => latest.push(super::response::QualRan {
                case: found.case,
                behaved,
            }),
        }
    }
    latest
}

#[allow(clippy::too_many_arguments)]
pub(super) fn qualify(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    verifier: &str,
    subject: &str,
    faulted: &str,
    patch_digest: &str,
    fault_from: Option<FaultOrigin>,
    case: crate::honest::QualCase,
) -> Result<Response> {
    let repository = repository_for_run(context.repositories, run)?;
    let (subject, faulted) = (repository.tree(subject)?, repository.tree(faulted)?);
    let Some(attempt) = run.attempts.iter().rev().find(|attempt| {
        attempt.binding.id == verifier
            && attempt.subject == faulted
            && attempt.disposition == AttemptState::Finished
            && attempt.input.is_none()
    }) else {
        return Ok(reject(format!(
            "no finished attempt of {verifier} is on the faulted tree; run `haydn check {verifier} --fault PATCH`"
        )));
    };
    let outcome = attempt.receipt.as_ref().map(|receipt| receipt.outcome);
    if !matches!(
        outcome,
        Some(Outcome::CommandFailed | Outcome::CommandSucceeded)
    ) {
        return Ok(reject(format!(
            "the {} run of {verifier} neither passed nor failed, so it shows nothing; run `haydn check {verifier}` with the same option again",
            case.as_str()
        )));
    }
    let command_passed = outcome == Some(Outcome::CommandSucceeded);
    let compared = if attempt.binding.report.is_some() && command_passed {
        Some(evaluate(run, repository.as_ref(), attempt, false)?.0)
    } else {
        None
    };
    let regressed = matches!(
        &compared,
        Some(GateResult::Compared { evaluation }) if evaluation.regression
    );
    let owes = matches!(
        &compared,
        Some(GateResult::Compared { evaluation })
            if evaluation.unwaived(|debt| waived(run, verifier, debt)) > 0
    );
    // A report that does not compare is no usable report, and a case-level
    // result that proves nothing is no pass.
    let no_evidence = attempt.binding.report.is_some()
        && command_passed
        && (matches!(&compared, Some(GateResult::Incomparable { .. }))
            || super::honest_gate::evidence_of(run, attempt).blocks());
    let behaved = crate::honest::judge(
        case,
        &crate::honest::Observed {
            command_passed,
            regressed,
            no_evidence,
            owes,
        },
    );
    let detected_by =
        (case == crate::honest::QualCase::Fault && behaved).then_some(if command_passed {
            "regressed"
        } else {
            "failed"
        });
    let coverage = match run
        .bindings
        .iter()
        .find(|binding| binding.id == verifier)
        .and_then(|binding| binding.lever.as_deref())
    {
        Some(lever) => {
            let covered = lever.coverage(verifier, &repository.entries(&subject)?);
            if covered.files == 0 {
                return Ok(reject(format!(
                    "the covers of {verifier} select no file on this candidate, so a qualification would guard nothing; fix `covers` in [[verifications]] of the home's policy.toml"
                )));
            }
            Some(covered.digest)
        }
        None => None,
    };
    let record = Qualification {
        coverage,
        verifier: verifier.to_owned(),
        verifier_identity: verifier_identity(repository.as_ref(), &attempt.binding, &subject)?,
        environment_identity: environment_identity(attempt),
        patch_digest: patch_digest.to_owned(),
        fault_from,
        subject,
        faulted,
        attempt_id: attempt.id.clone(),
        detected_by: detected_by.map(str::to_owned),
        case,
        behaved: Some(behaved),
        at_ms: context.clock.now_ms(),
    };
    run.qualifications.push(record);
    let excess = run.qualifications.len().saturating_sub(32);
    run.qualifications.drain(..excess);
    record_run(tx, context.clock, run, "instrument_qualified")?;
    Ok(Disposition::QualificationRecorded {
        run_id: run.id.clone(),
        verifier: verifier.to_owned(),
        detected_by: detected_by.map(str::to_owned),
        patch_digest: patch_digest.to_owned(),
        refused: (!behaved).then(|| refusal(case)),
        case,
        behaved,
        cases_ran: cases_ran(run, verifier),
        decided_revision: run.revision.to_string(),
    }
    .into())
}

/// Record the operator's waiver of one debt on the latest candidate.
pub(super) fn waive(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    verifier: &str,
    debt: &str,
    reason: String,
    expires_ms: Option<u64>,
) -> Result<Response> {
    if reason.trim().is_empty()
        || reason.chars().count() > 500
        || reason.chars().any(char::is_control)
    {
        return Ok(reject("a waiver needs a reason of 1 to 500 characters"));
    }
    let subject = unmet::latest_subject(run).map(str::to_owned);
    let owed = if verifier == super::quality::WAIVER_VERIFIER {
        super::quality::survivor_debt(tx, context.repositories, run, debt)?
    } else {
        subject
            .as_deref()
            .and_then(|subject| latest(run, verifier, subject))
            .and_then(|gate| match &gate.result {
                GateResult::Compared { evaluation } => evaluation
                    .debts
                    .items
                    .iter()
                    .find(|owed| owed.id == debt)
                    .cloned(),
                GateResult::Incomparable { .. } => None,
            })
    };
    let Some(owed) = owed else {
        return Ok(reject(format!(
            "{verifier} owes no debt {debt:?} on the latest candidate; list the debts with `haydn check {verifier}`"
        )));
    };
    run.weakenings.extend(crate::weakening::weakenings(
        &[crate::weakening::Change::Waiver(format!(
            "{verifier} debt {}",
            owed.id
        ))],
        &reason,
    ));
    run.report_waivers
        .retain(|waiver| !(waiver.verifier == verifier && waiver.debt == owed.id));
    run.report_waivers.push(Waiver {
        verifier: verifier.to_owned(),
        debt: owed.id,
        value: owed.value,
        reason,
        expires_ms,
    });
    record_run(tx, context.clock, run, "report_debt_waived")?;
    Ok(Disposition::ReportRecorded {
        run_id: run.id.clone(),
        verifier: verifier.to_owned(),
        decided_revision: run.revision.to_string(),
    }
    .into())
}

/// The `report` of a `check`: the format, both receipts, the delta and
/// whether it regressed, or why it is incomparable.
#[derive(Serialize)]
pub struct Section {
    pub format: Format,
    pub base: Option<String>,
    pub candidate: String,
    /// Whether the instrument was shown to catch a seeded fault.
    pub qualification: Qualified,
    #[serde(flatten)]
    pub outcome: SectionOutcome,
}

#[derive(Serialize)]
pub struct Qualified {
    pub status: Standing,
    /// The command that qualifies it, when it is not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SectionOutcome {
    Compared {
        regression: bool,
        /// Whether the boy-scout gate holds: no regression and no unwaived debt.
        gate_met: bool,
        regressions: reports::Listing<reports::Regression>,
        debts: Vec<DebtLine>,
        improved: serde_json::Value,
        delta: serde_json::Value,
        waived: Vec<WaivedLine>,
    },
    Incomparable {
        reason: String,
        fix: String,
    },
}

#[derive(Serialize)]
pub struct DebtLine {
    #[serde(flatten)]
    pub debt: Debt,
    /// The command that waives it, which the user confirms in the chat.
    pub waive: String,
}

#[derive(Serialize)]
pub struct WaivedLine {
    pub id: String,
    pub reason: String,
}

/// The section for `verifier` on `subject`; `None` when it was not compared.
pub fn section(
    context: RunContext<'_>,
    run_id: &str,
    verifier: &str,
    subject: &str,
) -> Result<Option<Section>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let subject = repository_for_run(context.repositories, &run)?.tree(subject)?;
    let Some(gate) = latest(&run, verifier, &subject) else {
        return Ok(None);
    };
    let outcome = match &gate.result {
        GateResult::Incomparable { reason, fix } => SectionOutcome::Incomparable {
            reason: reason.clone(),
            fix: fix.clone(),
        },
        GateResult::Compared { evaluation } => {
            let debts = evaluation
                .debts
                .items
                .iter()
                .filter(|debt| !waived(&run, verifier, debt))
                .map(|debt| DebtLine {
                    waive: format!(
                        "haydn criterion waive --verifier {verifier} --debt {} --reason REASON",
                        shell_word(&debt.id)
                    ),
                    debt: debt.clone(),
                })
                .collect();
            SectionOutcome::Compared {
                regression: evaluation.regression,
                gate_met: shortfall(&run, verifier, Some(&subject), Condition::BoyScout).is_none(),
                regressions: reports::Listing {
                    count: evaluation.regressions.count,
                    items: evaluation.regressions.items.clone(),
                },
                debts,
                improved: serde_json::to_value(&evaluation.improved)?,
                delta: serde_json::to_value(&evaluation.delta)?,
                waived: run
                    .report_waivers
                    .iter()
                    .filter(|waiver| waiver.verifier == verifier)
                    .map(|waiver| WaivedLine {
                        id: waiver.debt.clone(),
                        reason: waiver.reason.clone(),
                    })
                    .collect(),
            }
        }
    };
    let standing = qualification(&run, gate);
    Ok(Some(Section {
        qualification: Qualified {
            status: standing,
            fix: (standing != Standing::Current).then(|| {
                format!(
                    "haydn check {verifier} --fault PATCH, with a patch that breaks what {verifier} guards; it must fail or report a regression"
                )
            }),
        },
        format: gate.format,
        base: gate.base_attempt.clone(),
        candidate: gate.candidate_attempt.clone(),
        outcome,
    }))
}

fn shell_word(word: &str) -> String {
    if word
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:/".contains(&byte))
    {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// Whether `verifier` declares a report, and the base tree to compare with
/// when the run has no receipt of it there yet.
pub fn base_needed(
    context: RunContext<'_>,
    run_id: &str,
    verifier: &str,
    subject: &str,
) -> Result<Option<String>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let subject = repository_for_run(context.repositories, &run)?.tree(subject)?;
    if subject == run.baseline {
        return Ok(None);
    }
    Ok(missing_base(&run, verifier))
}

/// Whether the run's policy declares a report for `verifier`.
pub fn declares_report(context: RunContext<'_>, run_id: &str, verifier: &str) -> Result<bool> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    Ok(run
        .bindings
        .iter()
        .any(|binding| binding.id == verifier && binding.report.is_some()))
}

/// The words of a verifier's command and its declared inputs: the files
/// `check --tool-error` may break. The command's own name is not one.
pub fn verifier_files(
    context: RunContext<'_>,
    run_id: &str,
    verifier: &str,
) -> Result<(Vec<String>, Vec<String>)> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let binding = run
        .bindings
        .iter()
        .find(|binding| binding.id == verifier)
        .ok_or("the policy declares no such verifier")?;
    Ok((
        binding
            .report
            .as_ref()
            .map(|report| report.inputs.clone())
            .unwrap_or_default(),
        binding.argv.clone(),
    ))
}

/// Compare `verifier`'s receipt on `subject` with the one on the run's base.
pub fn compare_report(
    context: RunContext<'_>,
    run_id: &str,
    verifier: &str,
    subject: &str,
) -> Result<Response> {
    submit_now_report(
        context,
        run_id,
        Input::CompareReport {
            verifier: verifier.to_owned(),
            subject: subject.to_owned(),
        },
    )
}

/// The operator's waiver of one touched unit's debt, confirmed at the terminal.
#[allow(clippy::too_many_arguments)]
pub fn waive_debt(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: String,
    request_id: String,
    verifier: String,
    debt: String,
    reason: String,
    expires: Option<String>,
) -> Result<Response> {
    validate_id(&request_id)?;
    let expires_ms = expires
        .as_deref()
        .map(crate::lessons::parse_day)
        .transpose()?;
    if expires_ms.is_some_and(|end| end <= context.clock.now_ms()) {
        return Ok(reject("a waiver must expire after today"));
    }
    let (revision, presentation) = {
        let conn = context.store.read()?;
        let run = load_run(conn.as_ref(), &run_id)?.ok_or("unknown run")?;
        let subject =
            unmet::latest_subject(&run).and_then(|subject| latest(&run, &verifier, subject));
        let owed = if verifier == super::quality::WAIVER_VERIFIER {
            super::quality::survivor_debt(conn.as_ref(), context.repositories, &run, &debt)?
        } else {
            subject.and_then(|gate| match &gate.result {
                GateResult::Compared { evaluation } => evaluation
                    .debts
                    .items
                    .iter()
                    .find(|owed| owed.id == debt)
                    .cloned(),
                GateResult::Incomparable { .. } => None,
            })
        };
        let Some(owed) = owed else {
            return Ok(reject(format!(
                "{verifier} owes no debt {debt:?} on the latest candidate; list the debts with `haydn check {verifier}`"
            )));
        };
        (
            run.revision.to_string(),
            format!(
                "Waive a touched unit's improvement; the code stays as it is.\nRepository: {:?}\nRun: {}\nVerifier: {verifier}\nUnit: {}\nOwes: {}\nNow: {}\nReason: {reason:?}\nExpires: {}",
                run.repository,
                run.id,
                owed.unit,
                owed.detail,
                owed.value,
                expires.as_deref().unwrap_or("never"),
            ),
        )
    };
    operator.require_available()?;
    if !operator.confirm(&presentation, "waive")? {
        return Ok(refuse(Disposition::Declined, "waiver declined"));
    }
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id),
        request_id,
        expected_revision: Some(revision),
        input: Input::WaiveDebt {
            verifier,
            debt,
            reason,
            expires_ms,
        },
    };
    dispatch(context, request, None, true)
}

pub(super) fn submit_now_report(
    context: RunContext<'_>,
    run_id: &str,
    input: Input,
) -> Result<Response> {
    let revision = {
        let records = context.store.read()?;
        let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
        run.revision.to_string()
    };
    dispatch(
        context,
        Request::Submit {
            schema_version: 1,
            run_id: Some(run_id.to_owned()),
            request_id: context.ids.new_id(),
            expected_revision: Some(revision),
            input,
        },
        None,
        false,
    )
}

/// The opening of `haydn report`: what got better on the latest candidate,
/// per verifier, then what the operator waived. Empty when no verifier
/// declares a report.
pub(super) fn improved_text(run: &Run, subject: &str) -> String {
    use std::fmt::Write as _;
    let gates: Vec<&ReportGate> = run
        .report_gates
        .iter()
        .filter(|gate| gate.subject == subject)
        .collect();
    if gates.is_empty() {
        return String::new();
    }
    let mut out = String::from("## Improved\n\n");
    let mut any = false;
    for gate in gates {
        let GateResult::Compared { evaluation } = &gate.result else {
            let _ = writeln!(
                out,
                "- `{}`: not compared with the base ({})",
                gate.verifier,
                match &gate.result {
                    GateResult::Incomparable { reason, .. } => reason.as_str(),
                    GateResult::Compared { .. } => "",
                }
            );
            continue;
        };
        let better = &evaluation.improved;
        let mut parts = Vec::new();
        for worst in &better.worst_touched {
            parts.push(format!(
                "worst touched {}: {} \u{2192} {}",
                worst.score, worst.before, worst.after
            ));
        }
        if better.units_improved > 0 {
            parts.push(format!("{} units improved", better.units_improved));
        }
        if better.results_fixed > 0 {
            parts.push(format!("{} results fixed", better.results_fixed));
        }
        if better.cases_added > 0 {
            parts.push(format!("{} cases added", better.cases_added));
        }
        if better.cases_fixed > 0 {
            parts.push(format!("{} cases fixed", better.cases_fixed));
        }
        if parts.is_empty() {
            continue;
        }
        any = true;
        let _ = writeln!(out, "- `{}`: {}", gate.verifier, parts.join("; "));
    }
    if !any {
        out.push_str("Nothing measurably better on this candidate.\n");
    }
    let waived: Vec<&Waiver> = run.report_waivers.iter().collect();
    if !waived.is_empty() {
        out.push_str("\n### Waived by the operator\n\n");
        for waiver in waived {
            let until = waiver.expires_ms.map_or_else(String::new, |end| {
                format!(" (until {})", crate::lessons::day_of(end))
            });
            let _ = writeln!(
                out,
                "- `{}` {} (was {}): {}{until}",
                waiver.verifier, waiver.debt, waiver.value, waiver.reason
            );
        }
    }
    out.push('\n');
    out
}

/// What a delivered candidate's reports totalled, kept in the delivery so a
/// later delivery in the repository can be held to it (the ratchet).
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct Recorded {
    pub verifier: String,
    /// The verifier's command and format when it measured.
    pub identity: String,
    pub totals: reports::Totals,
}

fn identity(binding: &Binding) -> String {
    format!(
        "{}|{}",
        binding.argv.join("\u{1f}"),
        binding
            .report
            .as_ref()
            .map_or("", |report| report.format.as_str())
    )
}

/// The totals of every compared report on `subject`.
pub(super) fn totals_of(run: &Run, subject: &str) -> Vec<Recorded> {
    run.report_gates
        .iter()
        .filter(|gate| gate.subject == subject)
        .filter_map(|gate| {
            let GateResult::Compared { evaluation } = &gate.result else {
                return None;
            };
            let attempt = run
                .attempts
                .iter()
                .find(|attempt| attempt.id == gate.candidate_attempt)?;
            Some(Recorded {
                verifier: gate.verifier.clone(),
                identity: identity(&attempt.binding),
                totals: evaluation.totals.clone(),
            })
        })
        .collect()
}

/// Verifiers whose totals on `subject` are worse than at the repository's
/// last delivery of the same verifier and command: (verifier, what got worse).
pub(super) fn ratchet(
    records: &dyn Records,
    run: &Run,
    subject: &str,
) -> Result<Vec<(String, Vec<String>)>> {
    let now = totals_of(run, subject);
    if now.is_empty() {
        return Ok(Vec::new());
    }
    let mut others = Vec::new();
    for (id, state) in records.runs()? {
        if id == run.id {
            continue;
        }
        if let Ok(other) = serde_json::from_str::<Run>(&state)
            && other.repository == run.repository
        {
            others.push(other);
        }
    }
    let mut held = Vec::new();
    for current in now {
        let last = others
            .iter()
            .chain(std::iter::once(run))
            .flat_map(|other| other.deliveries.iter())
            .filter(|delivery| delivery.evidence.subject != subject)
            .filter_map(|delivery| {
                let seen = delivery.report_totals.iter().find(|seen| {
                    seen.verifier == current.verifier && seen.identity == current.identity
                })?;
                Some((delivery.at_ms, seen))
            })
            .max_by_key(|(at_ms, _)| *at_ms);
        if let Some((_, last)) = last {
            let worse = current.totals.worse_than(&last.totals);
            if !worse.is_empty() {
                held.push((current.verifier, worse));
            }
        }
    }
    Ok(held)
}

/// Record what `verifier` did on `faulted`, the candidate `subject` with the
/// patch of digest `patch_digest` applied.
#[allow(clippy::too_many_arguments)]
pub fn qualify_instrument(
    context: RunContext<'_>,
    run_id: &str,
    verifier: &str,
    subject: &str,
    faulted: &str,
    patch: &[u8],
    fault_from: Option<FaultOrigin>,
    case: crate::honest::QualCase,
) -> Result<Response> {
    use sha2::{Digest, Sha256};
    submit_now_report(
        context,
        run_id,
        Input::Qualify {
            verifier: verifier.to_owned(),
            subject: subject.to_owned(),
            faulted: faulted.to_owned(),
            patch_digest: format!("{:x}", Sha256::digest(patch)),
            fault_from,
            case,
        },
    )
}
