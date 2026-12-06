//! State reconciled with git (ADR 0103): the footprint each run leaves in
//! git, the stale runs `runs prune` cancels once the operator confirms, and
//! the one line a session start says about them.

use std::path::Path;

use super::ports::SessionRecord;
use super::runs::RunStatus;
use super::*;
use crate::hygiene::{self, Footprint, GitFacts, Stale};
use crate::transfer::Ownership;
use crate::worktree::Checkout;

/// A run the operator cancelled; it stays readable and takes no more work.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct Cancelled {
    pub reason: String,
    pub at_ms: u64,
}

/// The event `record_run` accepts on a cancelled run: its own cancellation.
const CANCELLED_EVENT: &str = "run_cancelled";

pub(super) fn refuse_cancelled(run: &Run, event: &str) -> Result<()> {
    if run.cancelled.is_some() && event != CANCELLED_EVENT {
        return Err(format!("run {} was cancelled and takes no more work", run.id).into());
    }
    Ok(())
}

/// The graph nodes whose owner said which worktree it works in, as (node,
/// path): the lease a fired node holds records it (ADR 0097).
fn node_worktrees(run: &Run) -> Vec<(String, std::path::PathBuf)> {
    run.graph
        .iter()
        .filter_map(|node| match &node.progress {
            crate::graph::Progress::Fired {
                lease: Some(lease), ..
            } => Some((
                node.id.clone(),
                std::path::PathBuf::from(lease.worktree.as_ref()?),
            )),
            _ => None,
        })
        .collect()
}

/// The bundles of rejected attempts that no graph node, assignment or arena
/// arm of the run holds (ADR 0099).
fn unattached_bundles(run: &Run) -> Vec<String> {
    run.bundles
        .iter()
        .filter(|bundle| {
            let held = match bundle.subject.split_once(':') {
                Some(("node", id)) => run.graph.iter().any(|node| node.id == id),
                Some(("assignment", id)) => run.assignments.iter().any(|item| item.id == id),
                Some(("arm", arm)) => run.arenas.iter().any(|arena| {
                    arena
                        .arms
                        .iter()
                        .any(|held| format!("{}/{}", arena.experiment_id, held.id) == arm)
                }),
                _ => false,
            };
            !held
        })
        .map(|bundle| bundle.subject.clone())
        .collect()
}

/// The footprints of this repository's open runs: neither archived,
/// transferred, cancelled nor delivered.
pub fn footprints(records: &dyn Records, view: &dyn RepositoryView) -> Result<Vec<Footprint>> {
    let Some(here) = view.checkout()? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for run in super::hook::eligible_runs(records)? {
        let same = match &run.checkout {
            Some(bound) => bound.common_dir == here.common_dir,
            None => run.repository == view.root(),
        };
        if !same || unmet::delivered(&run) {
            continue;
        }
        let ownership = Ownership::from_records(&records.transfers(&run.id)?);
        let status = RunStatus::of(&run, &ownership, false);
        out.push(Footprint {
            branch: run.checkout.as_ref().and_then(|bound| {
                let branch = bound.branch.as_ref()?;
                (Some(branch) != bound.default_branch.as_ref()).then(|| branch.clone())
            }),
            worktree: run.checkout.as_ref().map(|bound| bound.path.clone()),
            assignments: run
                .assignments
                .iter()
                .filter(|item| item.state == assignments::AssignmentState::Active)
                .filter_map(|item| Some((item.id.clone(), item.work_branch.clone()?)))
                .collect(),
            nodes: node_worktrees(&run),
            orphan_bundles: unattached_bundles(&run),
            receipt_trees: run
                .attempts
                .iter()
                .filter(|attempt| attempt.receipt.is_some())
                .map(|attempt| attempt.subject.clone())
                .collect(),
            early: matches!(status, RunStatus::SelectVerifier | RunStatus::AwaitApproval),
            last_activity_ms: run.lease.map(|lease| lease.renewed_at_ms()),
            run_id: run.id,
        });
    }
    Ok(out)
}

/// What `runs prune` reports.
#[derive(Serialize, JsonSchema)]
pub struct PruneReport {
    schema_version: u32,
    idle_days: u64,
    dry_run: bool,
    /// The runs that qualify.
    selected: Vec<Stale>,
    /// Whether the operator confirmed; `false` without a question asked.
    confirmed: bool,
    /// The runs this call cancelled.
    cancelled: Vec<String>,
}

fn selection(
    records: &dyn Records,
    view: &dyn RepositoryView,
    now_ms: u64,
    days: u64,
) -> Result<Vec<Stale>> {
    let footprints = footprints(records, view)?;
    let git: GitFacts = view.facts(false)?;
    Ok(hygiene::stale(&footprints, &git, now_ms, days))
}

/// Cancel this repository's stale runs after the operator confirms. With
/// `dry_run` it only lists them. Nothing is deleted.
pub fn prune_runs(
    context: RunContext<'_>,
    operator: &dyn Operator,
    cwd: &Path,
    days: u64,
    dry_run: bool,
) -> Result<PruneReport> {
    let view = context.repositories.open(cwd)?;
    let report = |selected, confirmed, cancelled| PruneReport {
        schema_version: 1,
        idle_days: days,
        dry_run,
        selected,
        confirmed,
        cancelled,
    };
    if !context.store.exists() {
        return Ok(report(Vec::new(), false, Vec::new()));
    }
    let selected = selection(
        context.store.read()?.as_ref(),
        view.as_ref(),
        context.clock.now_ms(),
        days,
    )?;
    if dry_run || selected.is_empty() {
        return Ok(report(selected, false, Vec::new()));
    }
    operator.require_available()?;
    let lines: Vec<String> = selected
        .iter()
        .map(|item| {
            let cause = match item.cause {
                hygiene::Cause::Early => "never past its first step",
                hygiene::Cause::BranchLost => "its branch is gone",
            };
            format!("- {} ({cause}; idle {} days)", item.run_id, item.idle_days)
        })
        .collect();
    let presentation = format!(
        "Cancel {} run(s) of {}, idle for {days} days or more:\n{}\nA cancelled run stays readable and takes no more work. Nothing is deleted.",
        selected.len(),
        view.root().display(),
        lines.join("\n")
    );
    if !operator.confirm(&presentation, "prune")? {
        return Ok(report(selected, false, Vec::new()));
    }
    let tx = context.store.begin()?;
    let mut cancelled = Vec::new();
    for item in &selected {
        let Some(mut run) = load_run(tx.as_ref(), &item.run_id)? else {
            continue;
        };
        if run.cancelled.is_some() {
            continue;
        }
        run.cancelled = Some(Cancelled {
            reason: format!("pruned: idle {} days", item.idle_days),
            at_ms: context.clock.now_ms(),
        });
        record_run(tx.as_ref(), context.clock, &mut run, CANCELLED_EVENT)?;
        cancelled.push(item.run_id.clone());
    }
    tx.commit()?;
    Ok(report(selected, true, cancelled))
}

/// Whether the run's work is over: its branch and, with it, its commits.
enum Ending {
    /// The branch exists nowhere, locally or on a remote.
    Lost,
    /// The branch holds commits beyond the run's base and the default branch
    /// (this one) already has them all.
    Landed(String),
}

/// The commits a run made beyond the head it opened on are all on the default
/// branch, local or upstream: it landed. The tip is the run's branch, else
/// the same name on a remote, so a deleted local branch does not hide it. A
/// run with no commit beyond its base has not landed: a fresh run's head is
/// its base, and the base is usually on the default branch already.
pub(super) fn landed(
    view: &dyn RepositoryView,
    git: &GitFacts,
    bound: &Checkout,
    default: Option<&str>,
) -> bool {
    let (Some(branch), Some(base)) = (bound.branch.as_deref(), bound.head.as_deref()) else {
        return false;
    };
    let Some(default) = default.or(bound.default_branch.as_deref()) else {
        return false;
    };
    if branch == default {
        return false;
    }
    let remote = |name: &str| {
        git.remote_branches
            .iter()
            .filter(|found| found.split_once('/').is_some_and(|(_, tail)| tail == name))
            .map(|found| format!("refs/remotes/{found}"))
            .collect::<Vec<_>>()
    };
    let own = git
        .branches
        .contains(branch)
        .then(|| format!("refs/heads/{branch}"));
    let Some(tip) = own
        .into_iter()
        .chain(remote(branch))
        .find_map(|reference| view.commit(&reference).ok())
    else {
        return false;
    };
    if view.is_ancestor(&tip, base).unwrap_or(true) {
        return false;
    }
    git.branches
        .contains(default)
        .then(|| format!("refs/heads/{default}"))
        .into_iter()
        .chain(remote(default))
        .any(|reference| view.is_ancestor(&tip, &reference).unwrap_or(false))
}

/// [`landed`] for a run, read from the checkout it opened in; a repository
/// that cannot be read says nothing landed.
pub(super) fn has_landed(repositories: &dyn RepositoryProvider, bound: &Checkout) -> bool {
    let Ok(view) = repositories.open(&bound.path) else {
        return false;
    };
    let (Ok(git), Ok(here)) = (view.facts(false), view.checkout()) else {
        return false;
    };
    landed(
        view.as_ref(),
        &git,
        bound,
        here.and_then(|here| here.default_branch).as_deref(),
    )
}

/// Cancel this repository's runs that are over, and say so to the agent: a
/// run whose branch no longer exists, locally and on every remote, and a run
/// whose commits are all on the default branch. No checkout can continue
/// either, and neither may stand among the open runs a session chooses
/// between. Nothing is deleted and a cancelled run stays readable. The message
/// is the agent's, said once because the run is not open afterwards.
pub(super) fn retire_ended(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    cwd: &Path,
) -> Result<Option<String>> {
    if !store.exists() {
        return Ok(None);
    }
    let Ok(view) = repositories.open(cwd) else {
        return Ok(None);
    };
    let Ok(git) = view.facts(false) else {
        return Ok(None);
    };
    let default = view
        .checkout()
        .ok()
        .flatten()
        .and_then(|here| here.default_branch);
    let records = store.read()?;
    let mut ended: Vec<(String, String, Ending)> = Vec::new();
    for footprint in footprints(records.as_ref(), view.as_ref())? {
        let Some(branch) = footprint.branch else {
            continue;
        };
        let ending = if !git.holds(&branch) {
            Ending::Lost
        } else if let Some(bound) = load_run(records.as_ref(), &footprint.run_id)?
            .and_then(|run| run.checkout)
            .filter(|bound| landed(view.as_ref(), &git, bound, default.as_deref()))
        {
            Ending::Landed(
                default
                    .clone()
                    .or(bound.default_branch)
                    .unwrap_or_else(|| "the default branch".to_owned()),
            )
        } else {
            continue;
        };
        ended.push((footprint.run_id, branch, ending));
    }
    drop(records);
    if ended.is_empty() {
        return Ok(None);
    }
    let tx = store.begin()?;
    let (mut lost, mut onto): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let mut default_name = String::new();
    for (id, branch, ending) in ended {
        let Some(mut run) = load_run(tx.as_ref(), &id)? else {
            continue;
        };
        if run.cancelled.is_some() {
            continue;
        }
        let reason = match ending {
            Ending::Lost => {
                lost.push(format!("{id} ({branch})"));
                format!("its branch {branch} no longer exists")
            }
            Ending::Landed(default) => {
                onto.push(format!("{id} ({branch})"));
                let reason = format!("its commits are on {default}");
                default_name = default;
                reason
            }
        };
        run.cancelled = Some(Cancelled {
            reason,
            at_ms: clock.now_ms(),
        });
        record_run(tx.as_ref(), clock, &mut run, CANCELLED_EVENT)?;
    }
    tx.commit()?;
    let mut messages = Vec::new();
    if !lost.is_empty() {
        messages.push(format!(
            "Haydn cancelled {} whose branch no longer exists: {}. Nothing was deleted and each stays readable. Work that continues needs a new run: `start` on its branch.",
            runs(lost.len()),
            listed(lost.iter()),
        ));
    }
    if !onto.is_empty() {
        messages.push(format!(
            "Haydn cancelled {} whose commits are already on {default_name}: {}. Nothing was deleted and each stays readable. Work that continues needs a new run: `start` on a new branch.",
            runs(onto.len()),
            listed(onto.iter()),
        ));
    }
    Ok((!messages.is_empty()).then(|| messages.join("\n")))
}

/// "1 run" or "3 runs".
fn runs(count: usize) -> String {
    format!("{count} run{}", if count == 1 { "" } else { "s" })
}

/// The first few names, then how many more.
fn listed<'a>(names: impl ExactSizeIterator<Item = &'a String>) -> String {
    let more = names.len().saturating_sub(LISTED);
    let shown = names.take(LISTED).cloned().collect::<Vec<_>>().join(", ");
    if more == 0 {
        shown
    } else {
        format!("{shown}, and {more} more")
    }
}

/// The most runs one message names.
const LISTED: usize = 5;

/// The topic `stale_note` files so a session hears it once.
const BRIEF: &str = "stale-runs";

/// The line a starting session hears when the repository has stale runs,
/// once per session. A compaction continues the session, so it hears
/// nothing again.
pub(super) fn stale_note(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    store_path: Option<&Path>,
    cwd: &Path,
    session: Option<&str>,
    compacted: bool,
) -> Result<Option<String>> {
    if compacted || !store.exists() {
        return Ok(None);
    }
    let Ok(view) = repositories.open(cwd) else {
        return Ok(None);
    };
    let now = clock.now_ms();
    // A repository git cannot describe has no stale runs to name.
    let Ok(stale) = selection(
        store.read()?.as_ref(),
        view.as_ref(),
        now,
        hygiene::DEFAULT_IDLE_DAYS,
    ) else {
        return Ok(None);
    };
    if stale.is_empty() {
        return Ok(None);
    }
    if let Some(session) = session {
        let tx = store.begin()?;
        let fresh = tx.save_session_event(&SessionRecord {
            key: format!("brief:{BRIEF}"),
            session: session.to_owned(),
            run_id: None,
            event: crate::detect::Event {
                observation: crate::detect::Observation::Brief {
                    topic: BRIEF.to_owned(),
                },
                repo: Some(view.root().to_string_lossy().into_owned()),
                tree: None,
                at_ms: now,
            },
        })?;
        tx.commit()?;
        if !fresh {
            return Ok(None);
        }
    }
    let flag = store_path.map_or_else(String::new, |path| format!(" --store {}", path.display()));
    Ok(Some(format!(
        "{} stale run{}: `haydn runs prune --dry-run{flag}`",
        stale.len(),
        if stale.len() == 1 { "" } else { "s" }
    )))
}
