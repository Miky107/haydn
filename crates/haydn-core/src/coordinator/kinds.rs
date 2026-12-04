//! Delivery gates a run's declared kind adds (ADR 0072). Each is read from
//! the run's receipts alone, so `status` and hooks judge it without the
//! repository; only a oneliner's size needs the trees, at delivery.

use super::report_gate;
use super::*;
use crate::kinds::WorkKind;
use crate::performance::Role;
use crate::reports::{Condition, Delta};

pub(super) const BUGFIX: &str = "bugfix_not_red_to_green";
pub(super) const FEATURE_CRITERIA: &str = "feature_needs_criteria";
pub(super) const FEATURE: &str = "feature_not_red_first";
pub(super) const REFACTOR_CHECKS: &str = "refactor_needs_checks";
pub(super) const REFACTOR: &str = "refactor_not_on_both_trees";
pub(super) const REFACTOR_OUTCOMES: &str = "refactor_outcomes_changed";
pub(super) const PERF: &str = "perf_not_measured";
pub(super) const TOO_LARGE: &str = "oneliner_too_large";

/// Matched attempts a measurement from attempts needs on each side, as
/// attribution does (ADR 0029).
const REPEATS: usize = 2;

/// What a kind leaves unmet on `subject`, as requirement and reason.
pub(super) fn shortfalls(run: &Run, subject: Option<&str>) -> Vec<(String, &'static str)> {
    let (Some(kind), Some(subject)) = (run.kind, subject) else {
        return Vec::new();
    };
    let mut unmet = Vec::new();
    match kind {
        WorkKind::Bugfix => {
            if !super::criteria::fixes_a_defect(run, subject) {
                unmet.push(("kind:bugfix".to_owned(), BUGFIX));
            }
            vacuous(run, subject, &mut unmet);
        }
        WorkKind::Feature => {
            if !super::criteria::any_open(run) {
                unmet.push(("kind:feature".to_owned(), FEATURE_CRITERIA));
            }
            for id in super::criteria::passed_without_failing_first(run, subject) {
                unmet.push((format!("kind:feature:{id}"), FEATURE));
            }
            vacuous(run, subject, &mut unmet);
        }
        WorkKind::Refactor => refactor(run, subject, &mut unmet),
        WorkKind::Perf => {
            if !measured(run, subject) {
                unmet.push(("kind:perf".to_owned(), PERF));
            }
        }
        // Only no-regression and boy-scout on touched units, which the
        // verifiers that declare a report already owe, and the size limit.
        WorkKind::Oneliner => {}
    }
    unmet
}

/// A new case must fail under a null-implementation fault: a patch that makes
/// the unit under test do nothing, applied with `check VERIFIER --fault`. The
/// agent writes the patch; Haydn judges only whether each added case failed.
/// Only features and bug fixes owe it, and only for verifiers that report
/// cases.
fn vacuous(run: &Run, subject: &str, unmet: &mut Vec<(String, &'static str)>) {
    let mut checks: Vec<&str> = run
        .delivery_policy
        .iter()
        .flat_map(|policy| policy.required_verifiers.iter().map(String::as_str))
        .chain(super::criteria::verifiers(run))
        .collect();
    checks.sort_unstable();
    checks.dedup();
    for verifier in checks {
        if let Some(reason) = super::honest_gate::vacuous_gate(run, verifier, subject) {
            unmet.push((format!("kind:vacuous:{verifier}"), reason));
        }
    }
}

/// A run of this kind needs no independent evaluation: the size limit and
/// the report gates are what hold it.
pub(super) fn waives_review(run: &Run) -> bool {
    run.kind == Some(WorkKind::Oneliner)
}

/// The finished passes of `verifier` on `tree`, as the run's policy declares
/// it. The run on the base that a report check makes is flagged as a probe so
/// it never becomes the candidate; it is still a run on the base.
fn passes<'a>(run: &'a Run, verifier: &str, tree: &str) -> Vec<&'a Attempt> {
    run.attempts
        .iter()
        .filter(|attempt| {
            (!attempt.probe || tree == run.baseline)
                && attempt.input.is_none()
                && attempt.subject == tree
                && attempt.binding.id == verifier
                && (attempt.source == ".haydn.toml" || run.bindings.is_empty())
                && attempt.disposition == AttemptState::Finished
                && attempt
                    .receipt
                    .as_ref()
                    .is_some_and(|receipt| receipt.outcome == Outcome::CommandSucceeded)
        })
        .collect()
}

fn refactor(run: &Run, subject: &str, unmet: &mut Vec<(String, &'static str)>) {
    // The checks the run declares: what delivery requires and what its
    // criteria are proved by.
    let mut checks: Vec<&str> = run
        .delivery_policy
        .iter()
        .flat_map(|policy| policy.required_verifiers.iter().map(String::as_str))
        .chain(super::criteria::verifiers(run))
        .collect();
    checks.sort_unstable();
    checks.dedup();
    if checks.is_empty() {
        unmet.push(("kind:refactor".to_owned(), REFACTOR_CHECKS));
    }
    for verifier in checks {
        let requirement = format!("kind:refactor:{verifier}");
        let after = passes(run, verifier, subject);
        let same_on_base = passes(run, verifier, &run.baseline)
            .iter()
            .any(|before| after.iter().any(|now| now.binding == before.binding));
        if !same_on_base {
            unmet.push((requirement, REFACTOR));
            continue;
        }
        let Some(binding) = run.bindings.iter().find(|binding| binding.id == verifier) else {
            continue;
        };
        let Some(report) = &binding.report else {
            continue;
        };
        if report.format == crate::reports::Format::Junit
            && let Some(gate) = report_gate::latest(run, verifier, subject)
            && let report_gate::GateResult::Compared { evaluation } = &gate.result
            && let Delta::Junit(delta) = &evaluation.delta
            && delta.disappeared.count + delta.worsened.count + delta.improved.count > 0
        {
            unmet.push((requirement.clone(), REFACTOR_OUTCOMES));
        }
        // The boy-scout gate holds on whatever a refactor touched.
        if let Some(reason) =
            report_gate::shortfall(run, verifier, Some(subject), Condition::BoyScout)
        {
            unmet.push((requirement, reason));
        }
    }
}

/// A baseline-versus-candidate measurement exists: a performance comparison
/// with a recording of each role, or the same command run alike on both trees
/// at least as often as attribution needs.
fn measured(run: &Run, subject: &str) -> bool {
    let compared = run.performance.iter().any(|comparison| {
        [Role::Baseline, Role::Candidate].iter().all(|role| {
            comparison
                .measurements
                .iter()
                .any(|recording| recording.role == *role)
        })
    });
    compared
        || run.bindings.iter().any(|binding| {
            let matched = |tree: &str| {
                let mut runners: Vec<(Option<&str>, usize)> = Vec::new();
                for attempt in passes(run, &binding.id, tree)
                    .into_iter()
                    .filter(|attempt| attempt.binding == *binding)
                {
                    let runner = attempt.runner.as_deref();
                    match runners.iter_mut().find(|(known, _)| *known == runner) {
                        Some((_, count)) => *count += 1,
                        None => runners.push((runner, 1)),
                    }
                }
                runners
            };
            let after = matched(subject);
            matched(&run.baseline).iter().any(|(runner, before)| {
                *before >= REPEATS
                    && after
                        .iter()
                        .any(|(now, count)| now == runner && *count >= REPEATS)
            })
        })
}

/// Why a oneliner's candidate is too large, in words that name the way out.
pub(super) fn too_large(
    repository: &dyn crate::repository::RepositoryView,
    run: &Run,
    subject: &str,
) -> Result<Option<String>> {
    if run.kind != Some(WorkKind::Oneliner) {
        return Ok(None);
    }
    let size = crate::kinds::size(repository, &run.baseline, subject)?;
    let limits = run.work_kind_limits;
    if size.files <= limits.oneliner_max_files && size.lines <= limits.oneliner_max_lines {
        return Ok(None);
    }
    let lines = if size.lines == u32::MAX {
        "lines that cannot be counted".to_owned()
    } else {
        format!("{} changed lines", size.lines)
    };
    Ok(Some(format!(
        "a oneliner may change {} file(s) and {} line(s); this candidate changes {} file(s) and {lines}. Split it, or open the work as a bugfix, feature or refactor with `haydn start --kind KIND` after archiving this run",
        limits.oneliner_max_files, limits.oneliner_max_lines, size.files
    )))
}
