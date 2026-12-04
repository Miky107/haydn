//! Design signals of a run's candidate (ADR 0082): git-derived facts and
//! the metric reports the run already gated, read without a verifier of
//! their own. A signal is a finding. Only a size crossing holds delivery,
//! until a recorded decision names the path.

use super::*;
use crate::detect::{EntryKind, Observation};
use crate::reports::Format;
use crate::signals::{self, Decision, Inputs, Signals};

/// What the run's journal records as decisions, oldest first.
fn decisions(records: &dyn Records, run: &str) -> Result<Vec<Decision>> {
    let mut decided = Vec::new();
    for record in records.session_events(None, Some(run), None)? {
        if record.run_id.as_deref() != Some(run) {
            continue;
        }
        if let Observation::Journal {
            entry: EntryKind::Decision,
            text,
            because: Some(because),
            instead,
            ..
        } = record.event.observation
        {
            decided.push(Decision {
                text,
                because,
                instead,
            });
        }
    }
    Ok(decided)
}

/// Each metrics verifier's report text on the base tree and on `subject`:
/// the receipts the report gate compares.
fn metric_pairs(run: &Run, subject: &str) -> Vec<(String, String, String)> {
    let mut pairs = Vec::new();
    for binding in &run.bindings {
        if binding.report.as_ref().map(|report| report.format) != Some(Format::Metrics) {
            continue;
        }
        let Some(candidate) = report_gate::candidate(run, &binding.id, subject) else {
            continue;
        };
        let Some(base) = report_gate::base_of(run, &candidate.binding) else {
            continue;
        };
        if let (Ok(base), Ok(candidate)) = (
            report_gate::report_text(base),
            report_gate::report_text(candidate),
        ) {
            pairs.push((binding.id.clone(), base.to_owned(), candidate.to_owned()));
        }
    }
    pairs
}

/// The signals of `subject` against the run's base tree. The history is
/// read from `base_ref`, which defaults to the delivery policy's target.
pub(super) fn of_subject(
    records: &dyn Records,
    repository: &dyn RepositoryView,
    run: &Run,
    subject: &str,
    base_ref: Option<&str>,
    candidate_ref: Option<&str>,
) -> Result<Signals> {
    let target = run
        .delivery_policy
        .as_ref()
        .map(|policy| policy.target_ref.as_str());
    let kind = run.kind.map(|kind| kind.as_str());
    Ok(signals::compute(&Inputs {
        repository,
        base_tree: &run.baseline,
        candidate_tree: subject,
        base_ref: base_ref.or(target),
        candidate_ref,
        policy: &run.design,
        work_kind: kind,
        metrics: metric_pairs(run, subject),
        decisions: decisions(records, &run.id)?,
    }))
}

/// `haydn quality signals` in a run: the run's base, thresholds, kind and
/// receipts. `subject` is a tree-ish; the run's latest checked tree when
/// omitted. `candidate_ref` names the commits that make the change.
pub fn signals_for_run(
    context: RunContext<'_>,
    run_id: &str,
    subject: Option<&str>,
    base_ref: Option<&str>,
    candidate_ref: Option<&str>,
) -> Result<Signals> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let repository = repository_for_run(context.repositories, &run)?;
    let tree = match subject {
        Some(subject) => repository.tree(subject)?,
        None => unmet::latest_subject(&run)
            .map(str::to_owned)
            .ok_or("nothing was checked in this run yet; name the candidate with --candidate")?,
    };
    // The commits that make the change are named by the caller, or are
    // HEAD's when HEAD holds the checked tree.
    let head = repository
        .tree("HEAD")
        .is_ok_and(|head| head == tree)
        .then_some("HEAD");
    of_subject(
        records.as_ref(),
        repository.as_ref(),
        &run,
        &tree,
        base_ref,
        candidate_ref.or(head),
    )
}

/// The `[design]` thresholds a run was opened with.
pub fn design_policy(context: RunContext<'_>, run_id: &str) -> Result<crate::signals::Policy> {
    let records = context.store.read()?;
    Ok(load_run(records.as_ref(), run_id)?
        .ok_or("unknown run")?
        .design)
}

/// `haydn quality signals` without a run: git facts only, default thresholds.
pub fn signals_standalone(
    repository: &dyn RepositoryView,
    base: &str,
    candidate: &str,
    policy: &crate::signals::Policy,
) -> Result<Signals> {
    Ok(signals::compute(&Inputs {
        repository,
        base_tree: &repository.tree(base)?,
        candidate_tree: &repository.tree(candidate)?,
        base_ref: Some(base),
        candidate_ref: Some(candidate),
        policy,
        work_kind: None,
        metrics: Vec::new(),
        decisions: Vec::new(),
    }))
}

/// The delivery holds the signals add, as requirement, reason and hint: a
/// file that crossed the size threshold with no decision naming it.
pub(super) fn size_blockers(
    records: &dyn Records,
    repository: &dyn RepositoryView,
    run: &Run,
    subject: &str,
) -> Result<Vec<(String, String, String)>> {
    let sizes = signals::changed_sizes(repository, &run.baseline, subject)?;
    let crossings = signals::size_crossings(&sizes, &run.design);
    let open = signals::unexplained(&crossings, &decisions(records, &run.id)?);
    Ok(open
        .into_iter()
        .map(|crossing| {
            (
                format!("design:size:{}", crossing.path),
                "size_crossing_undecided".to_owned(),
                crossing.refusal(&run.design),
            )
        })
        .collect())
}

/// The "Design signals" section of `haydn report`; empty when none fired.
pub(super) fn section(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    run: &Run,
    subject: &str,
) -> String {
    use std::fmt::Write as _;
    let Ok(repository) = repository_for_run(repositories, run) else {
        return String::new();
    };
    // The candidate's commits are named only when HEAD is the checked tree.
    let head = repository
        .tree("HEAD")
        .is_ok_and(|tree| tree == subject)
        .then_some("HEAD");
    let Ok(found) = of_subject(records, repository.as_ref(), run, subject, None, head) else {
        return String::new();
    };
    let lines = found.lines();
    if lines.is_empty() {
        return String::new();
    }
    let mut out = String::from("## Design signals\n\n");
    for line in lines {
        let _ = writeln!(out, "- {line}");
    }
    out.push('\n');
    out
}
