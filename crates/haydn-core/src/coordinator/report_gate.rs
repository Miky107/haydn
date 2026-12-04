//! Report gates (ADR 0069). A verifier that declares a report format is
//! compared with its own receipt on the run's base tree: the delta, the
//! bars touched units must meet, and what the operator waived. The result
//! is recorded in the run, so status, hooks and delivery read it without
//! the repository.

use super::*;
use crate::reports::{self, Condition, Debt, Evaluation, Format, Shortfall};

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
}

pub(super) const NOT_COMPARED: &str = "report_not_compared";
pub(super) const INCOMPARABLE: &str = "report_incomparable";
pub(super) const REGRESSED: &str = "report_regressed";
pub(super) const DEBT: &str = "report_debt";

/// The verdict a gate gives on `condition`: the reason it is unmet, or `None`.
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
            }),
    }
}

pub(super) fn latest<'a>(run: &'a Run, verifier: &str, subject: &str) -> Option<&'a ReportGate> {
    run.report_gates
        .iter()
        .rev()
        .find(|gate| gate.verifier == verifier && gate.subject == subject)
}

fn waived(run: &Run, verifier: &str, debt: &Debt) -> bool {
    run.report_waivers.iter().any(|waiver| {
        waiver.verifier == verifier && waiver.debt == debt.id && waiver.value == debt.value
    })
}

/// The latest finished attempt of `verifier` on `subject`.
fn candidate<'a>(run: &'a Run, verifier: &str, subject: &str) -> Option<&'a Attempt> {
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
fn report_text(attempt: &Attempt) -> std::result::Result<&str, String> {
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
    let format = attempt
        .binding
        .report
        .map(|report| report.format)
        .ok_or("a candidate attempt names a report")?;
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
            let compared = report_text(base)
                .map_err(|reason| format!("the base receipt is unusable: {reason}"))
                .and_then(|base_text| {
                    let candidate_text = report_text(attempt)
                        .map_err(|reason| format!("the candidate receipt is unusable: {reason}"))?;
                    let changed =
                        reports::lines::between(repository.as_ref(), &run.baseline, &subject)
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
    let record = ReportGate {
        verifier: verifier.to_owned(),
        format,
        subject: subject.clone(),
        candidate_attempt: attempt.id.clone(),
        base_attempt: base.map(|base| base.id.clone()),
        result,
    };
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

/// Record the operator's waiver of one debt on the latest candidate.
pub(super) fn waive(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    verifier: &str,
    debt: &str,
    reason: String,
) -> Result<Response> {
    if reason.trim().is_empty()
        || reason.chars().count() > 500
        || reason.chars().any(char::is_control)
    {
        return Ok(reject("a waiver needs a reason of 1 to 500 characters"));
    }
    let subject = unmet::latest_subject(run).map(str::to_owned);
    let owed = subject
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
        });
    let Some(owed) = owed else {
        return Ok(reject(format!(
            "{verifier} owes no debt {debt:?} on the latest candidate; list the debts with `haydn check {verifier}`"
        )));
    };
    run.report_waivers
        .retain(|waiver| !(waiver.verifier == verifier && waiver.debt == owed.id));
    run.report_waivers.push(Waiver {
        verifier: verifier.to_owned(),
        debt: owed.id,
        value: owed.value,
        reason,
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
    #[serde(flatten)]
    pub outcome: SectionOutcome,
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
    /// What the operator runs to waive it.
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
    Ok(Some(Section {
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
pub fn waive_debt(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: String,
    request_id: String,
    verifier: String,
    debt: String,
    reason: String,
) -> Result<Response> {
    validate_id(&request_id)?;
    let (revision, presentation) = {
        let conn = context.store.read()?;
        let run = load_run(conn.as_ref(), &run_id)?.ok_or("unknown run")?;
        let subject =
            unmet::latest_subject(&run).and_then(|subject| latest(&run, &verifier, subject));
        let owed = subject.and_then(|gate| match &gate.result {
            GateResult::Compared { evaluation } => {
                evaluation.debts.items.iter().find(|owed| owed.id == debt)
            }
            GateResult::Incomparable { .. } => None,
        });
        let Some(owed) = owed else {
            return Ok(reject(format!(
                "{verifier} owes no debt {debt:?} on the latest candidate; list the debts with `haydn check {verifier}`"
            )));
        };
        (
            run.revision.to_string(),
            format!(
                "Waive a touched unit's improvement; the code stays as it is.\nRepository: {:?}\nRun: {}\nVerifier: {verifier}\nUnit: {}\nOwes: {}\nNow: {}\nReason: {reason:?}",
                run.repository, run.id, owed.unit, owed.detail, owed.value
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
        },
    };
    dispatch(context, request, None, true)
}

fn submit_now_report(context: RunContext<'_>, run_id: &str, input: Input) -> Result<Response> {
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
            let _ = writeln!(
                out,
                "- `{}` {} (was {}): {}",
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
        binding.report.map_or("", |report| report.format.as_str())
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
