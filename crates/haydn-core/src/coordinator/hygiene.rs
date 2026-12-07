//! State reconciled with git (ADR 0103): the footprint each run leaves in
//! git, the stale runs `runs prune` cancels once the operator confirms, and
//! the one line a session start says about them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::archive::Archival;
use super::ports::SessionRecord;
use super::runs::RunStatus;
use super::*;
use crate::hygiene::{self, Footprint, GitFacts, Stale};
use crate::repository::RepositoryView;
use crate::transfer::Ownership;
use crate::worktree::Checkout;

/// What archiving a settled run writes through, besides the store: where its
/// retained outputs go and where its snapshots were staged.
#[derive(Clone, Copy)]
pub struct Shelf<'a> {
    pub artifacts: &'a dyn super::ports::ArtifactStore,
    pub stager: &'a dyn super::ports::SnapshotStager,
}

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
            last_activity_ms: last_activity_ms(
                &run,
                &records.session_events(None, Some(&run.id), None)?,
            ),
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

/// Cancel this repository's stale runs. With `dry_run` it only lists them.
/// Nothing is deleted.
pub fn prune_runs(
    context: RunContext<'_>,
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

/// The commits of a run's branch that the default branch may hold: the run's
/// tip, and the refs of the default branch, local and remote. The tip is the
/// run's branch, else the same name on a remote, so a deleted local branch
/// does not hide it. A run with no commit beyond its base has no work: a
/// fresh run's head is its base, and the base is usually on the default
/// branch already.
struct Work {
    tip: String,
    /// The ref the tip was read from.
    tip_ref: String,
    /// The head the run opened on.
    base: String,
    onto: Vec<String>,
    /// The name of the default branch.
    default: String,
}

impl Work {
    /// The tip is not beyond the head the run opened on: a branch set back
    /// holds no work of the run, whatever the default branch holds. Asked
    /// only of a run about to be taken for landed.
    fn behind(&self, view: &dyn RepositoryView) -> bool {
        view.is_ancestor(&self.tip, &self.base).unwrap_or(true)
    }
}

fn work_of(
    view: &dyn RepositoryView,
    git: &GitFacts,
    bound: &Checkout,
    default: Option<&str>,
) -> Option<Work> {
    let (branch, base) = (bound.branch.as_deref()?, bound.head.as_deref()?);
    let default = default.or(bound.default_branch.as_deref())?;
    if branch == default {
        return None;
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
    // The commits the refs name were read with them; a view that did not
    // read them is asked.
    let (tip_ref, tip) = own
        .into_iter()
        .chain(remote(branch))
        .find_map(|reference| {
            let commit = git
                .tips
                .get(&reference)
                .cloned()
                .or_else(|| view.commit(&reference).ok())?;
            Some((reference, commit))
        })?;
    if tip == base {
        return None;
    }
    Some(Work {
        tip,
        tip_ref,
        base: base.to_owned(),
        onto: git
            .branches
            .contains(default)
            .then(|| format!("refs/heads/{default}"))
            .into_iter()
            .chain(remote(default))
            .collect(),
        default: default.to_owned(),
    })
}

/// The commits a run made beyond the head it opened on are all on the default
/// branch, local or upstream: it landed. This is the cheap reading a hook
/// takes on every event; [`landing`] also reads a squash or a rebase merge.
pub(super) fn landed(
    view: &dyn RepositoryView,
    git: &GitFacts,
    bound: &Checkout,
    default: Option<&str>,
) -> bool {
    work_of(view, git, bound, default).is_some_and(|work| {
        !work.behind(view)
            && work
                .onto
                .iter()
                .any(|reference| view.is_ancestor(&work.tip, reference).unwrap_or(false))
    })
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

/// The topic of the session event that records a look at a run, kept apart
/// from the run's own records: a look is not activity.
const CHECKED: &str = "run-checked";

fn is_look(record: &SessionRecord) -> bool {
    matches!(&record.event.observation, crate::detect::Observation::Brief { topic } if topic == CHECKED)
}

/// What a run's records say, read once: when it was last touched, and when
/// Haydn last looked at it.
struct Records_ {
    last_activity_ms: Option<u64>,
    looked_ms: Option<u64>,
}

/// When the run last changed or was last worked: the later of its last
/// recorded change and its latest session event. The one reading `runs
/// prune` and the session-start pass share.
fn last_activity_ms(run: &Run, events: &[SessionRecord]) -> Option<u64> {
    let own = |record: &&SessionRecord| {
        record.run_id.as_deref() == Some(run.id.as_str()) && !is_look(record)
    };
    run.lease.map(|lease| lease.renewed_at_ms()).max(
        events
            .iter()
            .filter(own)
            .map(|record| record.event.at_ms)
            .max(),
    )
}

fn read_records(run: &Run, events: &[SessionRecord]) -> Records_ {
    Records_ {
        last_activity_ms: last_activity_ms(run, events),
        looked_ms: events
            .iter()
            .filter(|record| record.run_id.as_deref() == Some(run.id.as_str()) && is_look(record))
            .map(|record| record.event.at_ms)
            .max(),
    }
}

/// A repository's git facts, read once for the whole pass.
struct Repo {
    view: Box<dyn RepositoryView>,
    git: GitFacts,
    /// The branches each default ref already holds, asked once per ref.
    merged: BTreeMap<String, Option<BTreeSet<String>>>,
}

impl Repo {
    /// How the default branch holds the run's work, if it does: the commits
    /// are its ancestors, or merging the branch into it adds nothing. The
    /// second reading is git's own in-memory merge (`merge-tree`): it covers a
    /// squash and a rebase merge, which leave none of the branch's commits
    /// among the default branch's ancestors, and it is decided by what git
    /// computes, not by comparing patches (`git cherry` misses a squash of
    /// several commits, whose single patch matches none of theirs). A branch
    /// the default branch has since changed in the same place conflicts,
    /// which adds something: that run stays open until it idles. The
    /// ancestors of a default ref are listed once for every branch of the
    /// repository.
    fn landing(&mut self, bound: &Checkout) -> Option<hygiene::Landing> {
        let work = work_of(self.view.as_ref(), &self.git, bound, None)?;
        let mut contained = false;
        for reference in &work.onto {
            let merged = self
                .merged
                .entry(reference.clone())
                .or_insert_with(|| self.view.merged_into(reference).ok());
            let ancestor = match merged {
                Some(merged) => merged.contains(&work.tip_ref),
                None => self.view.is_ancestor(&work.tip, reference).unwrap_or(false),
            };
            if ancestor {
                return (!work.behind(self.view.as_ref()))
                    .then_some(hygiene::Landing::Commits(work.default));
            }
            // A default branch still at the head the run opened on has taken
            // nothing in since: no merge can have brought the work there.
            let unmoved = self.git.tips.get(reference) == Some(&work.base);
            contained = contained
                || (!unmoved
                    && self
                        .view
                        .merges_to_nothing(reference, &work.tip)
                        .unwrap_or(false));
        }
        (contained && !work.behind(self.view.as_ref()))
            .then_some(hygiene::Landing::Changes(work.default))
    }
}

/// The repositories of the pass, each read at most once, however many runs
/// it holds.
struct Repos<'a> {
    provider: &'a dyn RepositoryProvider,
    read: BTreeMap<PathBuf, Repo>,
}

impl Repos<'_> {
    fn exists(&self, path: &Path) -> bool {
        self.provider.nearest_directory(path).as_deref() == Some(path)
    }

    /// The repository whose objects live in `common`, opened through the
    /// first of `near` that is a checkout of it. `None` when none can be
    /// read.
    fn of(&mut self, common: &Path, near: &[&Path]) -> Option<&mut Repo> {
        if !self.read.contains_key(common) {
            let view = near
                .iter()
                .copied()
                .chain(common.parent())
                .find_map(|path| self.provider.open(path).ok())?;
            let git = view.facts(false).ok()?;
            self.read.insert(
                common.to_owned(),
                Repo {
                    view,
                    git,
                    merged: BTreeMap::new(),
                },
            );
        }
        self.read.get_mut(common)
    }
}

/// Whether the run holds work that is going on: an attempt that may still be
/// running, which only a reconcile through the container runtime can settle,
/// or a lease some agent holds on a node or a slot.
fn held(records: &dyn Records, run: &Run, now_ms: u64) -> Result<bool> {
    Ok(run.attempts.iter().any(|attempt| {
        matches!(
            attempt.disposition,
            AttemptState::Running | AttemptState::OutcomeUnknown
        )
    }) || super::graph::leased(records, run, now_ms)?)
}

/// A run to close, and how.
struct Closing {
    id: String,
    revision: i64,
    /// The repository's name, and the run's branch when it has one.
    repository: String,
    branch: Option<String>,
    ending: hygiene::Ending,
    /// Verified or delivered: archived, keeping its outputs.
    settled: bool,
}

/// The name of the project whose objects live in `common`.
fn project_name(common: &Path) -> String {
    let named = if common.file_name().is_some_and(|name| name == ".git") {
        common.parent().unwrap_or(common)
    } else {
        common
    };
    named.file_name().map_or_else(
        || common.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Close the runs that are over or abandoned, in every repository of the
/// store, and say so to the agent: a run whose repository is gone; whose
/// branch no longer exists, locally and on every remote; whose work the
/// default branch holds, whole or squashed; whose checkout is gone and which
/// has been idle for [`hygiene::ABANDONED_DAYS`]; or which has been idle that
/// long in any state. A settled run is archived, keeping its outputs; any
/// other is cancelled with its reason. A run that holds work in progress is
/// left alone. No checkout can continue a closed run, and none may stand
/// among the open runs a session chooses between. Nothing is deleted and a
/// closed run stays readable. The message is the agent's, said once because
/// the run is not open afterwards.
///
/// The session's own repository is read every time. A run elsewhere is
/// looked at once an hour (`hygiene::RECHECK_MS`), and each repository's git
/// facts are read once however many runs it holds.
pub(super) fn retire_ended(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    shelf: Option<Shelf<'_>>,
    cwd: &Path,
) -> Result<Option<String>> {
    if !store.exists() {
        return Ok(None);
    }
    let now = clock.now_ms();
    let here = repositories
        .open(cwd)
        .ok()
        .and_then(|view| view.checkout().ok().flatten())
        .map(|here| here.common_dir);
    let mut repos = Repos {
        provider: repositories,
        read: BTreeMap::new(),
    };
    let records = store.read()?;
    let mut closing = Vec::new();
    let mut looked = Vec::new();
    for run in super::hook::eligible_runs(records.as_ref())? {
        let bound = run.checkout.as_ref();
        let (common, path) = match bound {
            Some(bound) => (bound.common_dir.as_path(), bound.path.as_path()),
            None => (run.repository.as_path(), run.repository.as_path()),
        };
        let own = here.as_deref() == Some(common);
        let events = records.session_events(None, Some(&run.id), None)?;
        let seen = read_records(&run, &events);
        if !own
            && seen
                .looked_ms
                .is_some_and(|at| now.saturating_sub(at) < hygiene::RECHECK_MS)
        {
            continue;
        }
        if held(records.as_ref(), &run, now)? {
            continue;
        }
        if !own {
            looked.push(run.id.clone());
        }
        let mut standing = hygiene::Standing {
            repository_gone: bound.is_some() && !repos.exists(common),
            checkout_gone: (!repos.exists(path)).then(|| path.display().to_string()),
            idle_days: hygiene::idle_days(seen.last_activity_ms, now),
            ..hygiene::Standing::default()
        };
        let branch = bound.and_then(|bound| {
            let branch = bound.branch.as_ref()?;
            (Some(branch) != bound.default_branch.as_ref()).then(|| branch.clone())
        });
        if let (Some(bound), Some(branch), false) = (bound, &branch, standing.repository_gone)
            && let Some(repo) = repos.of(common, &[path])
        {
            if !repo.git.holds(branch) {
                standing.branch_gone = Some(branch.clone());
            } else {
                standing.landed = repo.landing(bound);
            }
        }
        let Some(ending) = hygiene::ending(&standing, hygiene::ABANDONED_DAYS) else {
            continue;
        };
        let ownership = Ownership::from_records(&records.transfers(&run.id)?);
        closing.push(Closing {
            repository: project_name(common),
            settled: matches!(
                RunStatus::of(&run, &ownership, false),
                RunStatus::Verified | RunStatus::Delivered
            ),
            id: run.id,
            revision: run.revision,
            branch,
            ending,
        });
    }
    drop(records);
    if closing.is_empty() && looked.is_empty() {
        return Ok(None);
    }
    let mut closed = Vec::new();
    let tx = store.begin()?;
    for item in closing.iter().filter(|item| !item.settled) {
        let Some(mut run) = load_run(tx.as_ref(), &item.id)? else {
            continue;
        };
        if run.cancelled.is_some() || run.revision != item.revision {
            continue;
        }
        run.cancelled = Some(Cancelled {
            reason: item.ending.reason(),
            at_ms: clock.now_ms(),
        });
        record_run(tx.as_ref(), clock, &mut run, CANCELLED_EVENT)?;
        closed.push((item, "cancelled"));
    }
    tx.commit()?;
    for item in closing.iter().filter(|item| item.settled) {
        let Some(shelf) = shelf else {
            continue;
        };
        let ports = Archival {
            store,
            artifacts: shelf.artifacts,
            clock,
            runtime: None,
            stager: shelf.stager,
        };
        // A run that cannot be archived without its container runtime, or
        // that changed since it was read, stays open.
        if super::archive::archive_run_because(ports, &item.id, Some(&item.ending.reason())).is_ok()
        {
            closed.push((item, "archived"));
        }
    }
    let marks = looked
        .iter()
        .filter(|id| !closed.iter().any(|(item, _)| item.id == **id))
        .collect::<Vec<_>>();
    if !marks.is_empty() {
        let tx = store.begin()?;
        for id in marks {
            tx.replace_session_event(&SessionRecord {
                key: format!("{CHECKED}:{id}"),
                session: String::new(),
                run_id: Some(id.clone()),
                event: crate::detect::Event {
                    observation: crate::detect::Observation::Brief {
                        topic: CHECKED.to_owned(),
                    },
                    repo: None,
                    tree: None,
                    at_ms: now,
                },
            })?;
        }
        tx.commit()?;
    }
    Ok(told(&closed))
}

/// What a session start tells about the runs Haydn just closed, one sentence
/// for each way a run ended: each run's short id, its repository and its
/// branch.
fn told(closed: &[(&Closing, &str)]) -> Option<String> {
    let mut groups: BTreeMap<(&str, String), Vec<String>> = BTreeMap::new();
    for (item, verb) in closed {
        let phrase = match &item.ending {
            hygiene::Ending::RepositoryGone => "whose repository no longer exists".to_owned(),
            hygiene::Ending::BranchGone(_) => "whose branch no longer exists".to_owned(),
            hygiene::Ending::Landed(hygiene::Landing::Commits(onto)) => {
                format!("whose commits are already on {onto}")
            }
            hygiene::Ending::Landed(hygiene::Landing::Changes(onto)) => {
                format!("whose changes are already on {onto}")
            }
            hygiene::Ending::CheckoutGone { .. } => format!(
                "whose checkout is gone and that sat idle for {} days or more",
                hygiene::ABANDONED_DAYS
            ),
            hygiene::Ending::Idle(_) => {
                format!("that sat idle for {} days or more", hygiene::ABANDONED_DAYS)
            }
        };
        let short = &item.id[..item.id.len().min(SHORT)];
        let entry = match &item.branch {
            Some(branch) => format!("{short} ({}, {branch})", item.repository),
            None => format!("{short} ({})", item.repository),
        };
        groups.entry((verb, phrase)).or_default().push(entry);
    }
    let messages = groups
        .into_iter()
        .map(|((verb, phrase), entries)| {
            let next = if phrase.starts_with("whose commits") || phrase.starts_with("whose changes")
            {
                " Work that continues needs a new run: `start` on a new branch."
            } else if phrase.starts_with("whose branch") {
                " Work that continues needs a new run: `start` on its branch."
            } else {
                ""
            };
            format!(
                "Haydn {verb} {} {phrase}: {}. Nothing was deleted and each stays readable (`haydn runs list`).{next}",
                runs(entries.len()),
                listed(entries.iter()),
            )
        })
        .collect::<Vec<_>>();
    (!messages.is_empty()).then(|| messages.join("\n"))
}

/// How much of a run's identifier a message names.
const SHORT: usize = 8;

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
