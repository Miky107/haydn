//! Resuming a context from the store (ADR 0079). Where a run stands is read
//! from its records, never from a transcript: the graph's nodes by the
//! worktree they run in, the latest decisions, hypotheses and rulings, the
//! receipts a working tree already has, and the other contexts of the
//! project, one line each and never mixed in.
//!
//! Long work also gets a framing block, generated when the run graph
//! estimates more work than the policy allows without one. It is told once
//! and never waits for an answer.

use std::path::{Path, PathBuf};

use super::assignments::AssignmentState;
use super::context::{ContextLine, Why, hold};
use super::hypotheses::HypothesisView;
use super::*;
use crate::detect::{EntryKind, Event, Observation};
use crate::gates::GateClass;

/// The most decisions, and rulings, a resume point quotes.
const LATEST: usize = 5;

/// The context a run is resumed in.
#[derive(Serialize, JsonSchema)]
pub struct ContextId {
    /// The object store every checkout of the project shares.
    pub project: PathBuf,
    pub worktree: PathBuf,
    pub branch: Option<String>,
}

/// The slices of a run that run in one worktree.
#[derive(Serialize, JsonSchema)]
pub struct Slices {
    /// The worktree the slices' branch is checked out in, when one is.
    pub worktree: Option<PathBuf>,
    pub branch: Option<String>,
    pub done: Vec<String>,
    /// Ready to start: every prerequisite is integrated.
    pub enabled: Vec<String>,
    /// Waiting for a prerequisite.
    pub waiting: Vec<String>,
    pub failed: Vec<String>,
}

/// A lease a fired node or an integration slot holds, read at the clock now
/// (ADR 0097).
#[derive(Serialize, JsonSchema)]
pub struct LeaseLine {
    /// `node:ID` or `slot:TARGET`.
    pub subject: String,
    pub lease: crate::lease::Reading,
}

/// A decision, as the journal recorded it.
#[derive(Serialize, JsonSchema)]
pub struct DecisionLine {
    pub text: String,
    pub because: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instead: Option<String>,
    /// The hypothesis it keeps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hypothesis: Option<String>,
}

/// A human ruling, in the user's own words.
#[derive(Serialize, JsonSchema)]
pub struct RulingLine {
    pub at: String,
    pub source: &'static str,
    /// What the user said, verbatim.
    pub text: String,
    /// The question it answered, when the host reported one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asked: Option<String>,
    /// `unattended` or `attended`, when the ruling set the run's mode (ADR 0089).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
}

/// A receipt on the working tree as it stands, so the check need not run
/// again.
#[derive(Serialize, JsonSchema)]
pub struct CurrentReceipt {
    pub verifier: String,
    pub attempt_id: String,
    pub outcome: String,
}

/// Where a context's run stands, from the store alone.
#[derive(Serialize, JsonSchema)]
pub struct Resume {
    pub context: ContextId,
    pub run_id: String,
    /// `opened`, `slice`, `renamed_branch` or `detached`.
    pub bound_by: &'static str,
    /// The branch name the run recorded, when this one renamed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renamed_from: Option<String>,
    /// The run's slices by the worktree each runs in.
    pub graph: Vec<Slices>,
    /// The leases of fired nodes and held slots, with their standing: a lease
    /// past its grace is orphaned, and `graph reclaim` returns the node.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leases: Vec<LeaseLine>,
    pub hypotheses: Vec<HypothesisView>,
    pub decisions: Vec<DecisionLine>,
    pub rulings: Vec<RulingLine>,
    /// Receipts whose tree is the working tree's, which need not be repeated.
    pub current_receipts: Vec<CurrentReceipt>,
    /// The framing of long work, when the plan calls for one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub framing: Option<String>,
    /// The latest pause the user asked for, with where the run goes next
    /// (ADR 0089).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub savepoint: Option<super::Savepoint>,
    /// Runs of this worktree on another branch that this one does not
    /// continue; their binding is the operator's to settle.
    pub unbound_here: Vec<ContextLine>,
    /// Other runs of the project, one line each, left alone.
    pub other_contexts: Vec<ContextLine>,
}

/// What `continue` prints: the steps it took, and where the context's run
/// stands afterwards, from the store alone.
#[derive(Serialize, JsonSchema)]
pub struct ContinueOutput {
    #[serde(flatten)]
    pub report: super::continuation::ContinueReport,
    pub resume: Resume,
    /// The status of the thread the run is, as `recall` lists it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread: Option<super::ThreadStatus>,
}

fn bound_by(why: &Why) -> (&'static str, Option<String>) {
    match why {
        Why::Opened => ("opened", None),
        Why::Slice => ("slice", None),
        Why::Renamed(old) => ("renamed_branch", old.clone()),
        Why::Detached => ("detached", None),
    }
}

/// Read the resume point of `run` for the context of `directory`. `tree` is
/// the working tree as it stands, when it can be taken.
pub fn resume_point(
    context: RunContext<'_>,
    directory: &Path,
    run_id: &str,
    tree: Option<&str>,
) -> Result<Resume> {
    let held = hold(context, directory)?;
    let here = held
        .here
        .clone()
        .ok_or("this directory is not a checkout")?;
    let (why, renamed_from) = held
        .bound
        .iter()
        .find(|(id, _)| id == run_id)
        .map_or(("named", None), |(_, why)| bound_by(why));
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let repository = context.repositories.open(directory).ok();
    let view = repository.as_deref();
    let journal = records.session_events(None, Some(run_id), None)?;
    let decisions = decisions(&journal, run_id);
    let rulings = super::rulings::quoted(records.as_ref(), run_id)?
        .into_iter()
        .rev()
        .take(LATEST)
        .map(|ruling| RulingLine {
            at: super::rulings::instant(ruling.at_ms),
            source: ruling.source.as_str(),
            text: ruling.text,
            asked: ruling.asked,
            tag: ruling.tag,
        })
        .collect::<Vec<_>>();
    let leases = leases(context, &run)?;
    Ok(Resume {
        context: ContextId {
            project: here.common_dir.clone(),
            worktree: here.path.clone(),
            branch: here.branch.clone(),
        },
        run_id: run_id.to_owned(),
        bound_by: why,
        renamed_from,
        graph: slices(&run, view),
        leases,
        hypotheses: super::hypotheses::views(records.as_ref(), &run, view, tree)?,
        decisions,
        rulings: rulings.into_iter().rev().collect(),
        current_receipts: current_receipts(&run, tree),
        framing: framing(&run),
        savepoint: super::savepoint_of(records.as_ref(), run_id)?,
        unbound_here: held.mismatched,
        other_contexts: held.others,
    })
}

/// What each fired node and each held slot has leased, read through the one
/// function that answers it.
pub(super) fn leases(context: RunContext<'_>, run: &Run) -> Result<Vec<LeaseLine>> {
    let mut found = Vec::new();
    for node in &run.graph {
        if !matches!(node.progress, crate::graph::Progress::Fired { .. }) {
            continue;
        }
        if let Some(lease) = super::graph::node_lease_state(context, &run.id, &node.id)? {
            found.push(LeaseLine {
                subject: format!("node:{}", node.id),
                lease,
            });
        }
    }
    if !run.locks.is_empty() {
        for slot in super::graph::show_slots(context, &run.id)?.slots {
            found.push(LeaseLine {
                subject: format!("slot:{}", slot.target),
                lease: slot.lease,
            });
        }
    }
    Ok(found)
}

/// The latest decisions of the run.
fn decisions(journal: &[ports::SessionRecord], run: &str) -> Vec<DecisionLine> {
    let mut lines: Vec<DecisionLine> = journal
        .iter()
        .filter(|record| record.run_id.as_deref() == Some(run))
        .filter_map(|record| match &record.event.observation {
            Observation::Journal {
                entry: EntryKind::Decision,
                text,
                because,
                instead,
                hypothesis,
                ..
            } => Some(DecisionLine {
                text: text.clone(),
                because: because.clone().unwrap_or_default(),
                instead: instead.clone(),
                hypothesis: hypothesis.clone(),
            }),
            _ => None,
        })
        .collect();
    let excess = lines.len().saturating_sub(LATEST);
    lines.drain(..excess);
    lines
}

/// The run's slices, by the worktree each runs in. A slice without a work
/// branch runs in the run's own worktree.
fn slices(run: &Run, repository: Option<&dyn RepositoryView>) -> Vec<Slices> {
    let own = run.checkout.as_ref();
    let mut groups: Vec<Slices> = Vec::new();
    for assignment in &run.assignments {
        let branch = assignment
            .work_branch
            .clone()
            .or_else(|| own.and_then(|bound| bound.branch.clone()));
        let worktree = match (&assignment.work_branch, own) {
            (Some(name), _) => repository.and_then(|view| view.worktree_of(name).ok().flatten()),
            (None, Some(bound)) => Some(bound.path.clone()),
            (None, None) => None,
        };
        let index = match groups
            .iter()
            .position(|group| group.branch == branch && group.worktree == worktree)
        {
            Some(index) => index,
            None => {
                groups.push(Slices {
                    worktree,
                    branch,
                    done: Vec::new(),
                    enabled: Vec::new(),
                    waiting: Vec::new(),
                    failed: Vec::new(),
                });
                groups.len() - 1
            }
        };
        let id = assignment.id.clone();
        let group = &mut groups[index];
        match &assignment.state {
            AssignmentState::Integrated { .. } => group.done.push(id),
            AssignmentState::Retired { .. } => group.failed.push(id),
            AssignmentState::Active => {
                let ready = assignment.prerequisites.iter().all(|before| {
                    run.assignments.iter().any(|other| {
                        other.id == *before
                            && matches!(other.state, AssignmentState::Integrated { .. })
                    })
                });
                if ready {
                    group.enabled.push(id);
                } else {
                    group.waiting.push(id);
                }
            }
        }
    }
    groups
}

/// The latest finished result of each check on `tree`.
fn current_receipts(run: &Run, tree: Option<&str>) -> Vec<CurrentReceipt> {
    let Some(tree) = tree else {
        return Vec::new();
    };
    let mut seen: Vec<&str> = Vec::new();
    let mut found = Vec::new();
    for attempt in run.attempts.iter().rev() {
        if attempt.subject != tree
            || attempt.probe
            || attempt.input.is_some()
            || attempt.disposition != AttemptState::Finished
            || seen.contains(&attempt.binding.id.as_str())
        {
            continue;
        }
        let Some(receipt) = &attempt.receipt else {
            continue;
        };
        seen.push(&attempt.binding.id);
        found.push(CurrentReceipt {
            verifier: attempt.binding.id.clone(),
            attempt_id: attempt.id.clone(),
            outcome: serde_json::to_value(receipt.outcome)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default(),
        });
    }
    found.reverse();
    found
}

/// What the run graph estimates for a run: the work, and the chain that
/// bounds it.
pub(super) struct Plan {
    /// The nodes of the graph.
    pub nodes: usize,
    /// Total work still to do, the sum of the nodes' estimates.
    pub t1: u64,
    /// The longest chain of dependent work.
    pub t_inf: u64,
    /// The longest chain, first node to last.
    pub order: Vec<String>,
}

/// The run graph's plan for `run`: none when the graph is empty or its nodes
/// wait for each other, and then no run is framed.
pub(super) fn plan(run: &Run) -> Option<Plan> {
    let found = crate::graph::plan(&run.graph, run.graph_policy.sequential_below())?;
    if found.nodes == 0 {
        return None;
    }
    Some(Plan {
        nodes: found.nodes,
        t1: found.work,
        t_inf: found.span,
        order: found.critical_path,
    })
}

/// The framing of long work: what done is, how much there is, how rigorous
/// to be, and in what order, when the plan's total work passes the policy's
/// threshold.
pub(super) fn framing(run: &Run) -> Option<String> {
    framed(run, &plan(run)?)
}

fn framed(run: &Run, plan: &Plan) -> Option<String> {
    use std::fmt::Write as _;
    if plan.t1 <= u64::from(run.work_kind_limits.framing_above_t1) {
        return None;
    }
    let mut out = String::from(
        "Framing for long work, generated from the run; no answer is needed and work goes on.\n",
    );
    out.push_str("- Done when:");
    let open: Vec<_> = super::criteria::states(run)
        .into_iter()
        .filter_map(|state| serde_json::to_value(&state).ok())
        .filter(|value| value["state"] != "dropped")
        .map(|value| {
            format!(
                "{}: {}",
                value["id"].as_str().unwrap_or_default(),
                value["statement"].as_str().unwrap_or_default()
            )
        })
        .collect();
    if open.is_empty() {
        out.push_str(" no criterion is recorded yet; record each with `haydn criterion add`.\n");
    } else {
        out.push('\n');
        for line in open {
            let _ = writeln!(out, "  - {line}");
        }
    }
    let _ = writeln!(
        out,
        "- Scope: {} nodes, T1 = {}, T∞ = {}.",
        plan.nodes, plan.t1, plan.t_inf
    );
    let gates: Vec<&str> = GateClass::ALL
        .into_iter()
        .filter(|class| run.gates.enforced(*class))
        .map(GateClass::as_str)
        .collect();
    let rigor = match run.kind {
        Some(kind) => format!(
            "{}; {}",
            kind.as_str(),
            match kind {
                crate::kinds::WorkKind::Bugfix =>
                    "its check fails on the base and passes on the candidate",
                crate::kinds::WorkKind::Feature => "each criterion's check fails before it passes",
                crate::kinds::WorkKind::Refactor =>
                    "the same checks pass on the base and the candidate",
                crate::kinds::WorkKind::Perf => "measured on both trees",
                crate::kinds::WorkKind::Oneliner => "within the size limit",
            }
        ),
        None => "no kind declared".to_owned(),
    };
    let _ = writeln!(out, "- Rigor: {rigor}; gates held: {}.", gates.join(", "));
    let _ = writeln!(out, "- Critical path: {}.", plan.order.join(" → "));
    Some(out)
}

/// The framing, the first time it is asked for in a run: a record keeps it
/// from being told twice.
pub(super) fn framing_once(tx: &dyn Transaction, run: &Run, at_ms: u64) -> Result<Option<String>> {
    told_once(tx, run, framing(run), at_ms)
}

pub(super) fn told_once(
    tx: &dyn Transaction,
    run: &Run,
    framing: Option<String>,
    at_ms: u64,
) -> Result<Option<String>> {
    let Some(text) = framing else {
        return Ok(None);
    };
    let told = tx.save_session_event(&ports::SessionRecord {
        key: "framing".to_owned(),
        session: String::new(),
        run_id: Some(run.id.clone()),
        event: Event {
            observation: Observation::Framed,
            repo: None,
            tree: None,
            at_ms,
        },
    })?;
    Ok(told.then_some(text))
}

/// The sections of `report` that come from the resume point: framing,
/// hypotheses and rulings.
pub(super) fn sections(
    records: &dyn Records,
    run: &Run,
    repository: Option<&dyn RepositoryView>,
    tree: Option<&str>,
) -> Result<String> {
    use std::fmt::Write as _;
    let mut out = String::new();
    if let Some(text) = framing(run) {
        let _ = write!(out, "\n## Framing\n\n{text}");
    }
    let views = super::hypotheses::views(records, run, repository, tree)?;
    if !views.is_empty() {
        out.push_str("\n## Hypotheses\n\n");
        for view in views {
            let state = serde_json::to_value(view.state)?;
            let detail = view
                .detail
                .map_or_else(String::new, |detail| format!(" — {detail}"));
            let criterion = view
                .criterion
                .map_or_else(String::new, |id| format!(" [criterion {id}]"));
            let _ = writeln!(
                out,
                "- {}{criterion}: {} ({}){detail}",
                view.id,
                view.text,
                state.as_str().unwrap_or_default().replace('_', " ")
            );
        }
    }
    out.push_str(&super::rulings::section(&super::rulings::quoted(
        records, &run.id,
    )?));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(t1: u64) -> Plan {
        Plan {
            nodes: 12,
            t1,
            t_inf: 5,
            order: vec!["parse".into(), "store".into(), "report".into()],
        }
    }

    #[test]
    fn a_run_with_no_graph_has_no_plan_and_no_framing() {
        let run = super::super::tests::finished_run();
        assert!(super::plan(&run).is_none());
        assert!(framing(&run).is_none());
    }

    #[test]
    fn long_work_is_framed_from_the_run_and_short_work_is_not() {
        let run = super::super::tests::finished_run();
        let limit = u64::from(run.work_kind_limits.framing_above_t1);
        assert!(framed(&run, &plan(limit)).is_none(), "at the threshold");
        let text = framed(&run, &plan(limit + 1)).expect("above the threshold");
        for expected in [
            "Done when:",
            "it passes",
            "Scope: 12 nodes, T1 = 11, T∞ = 5.",
            "Rigor: no kind declared; gates held:",
            "Critical path: parse → store → report.",
            "no answer is needed",
        ] {
            assert!(text.contains(expected), "{expected:?} missing from {text}");
        }
    }
}
