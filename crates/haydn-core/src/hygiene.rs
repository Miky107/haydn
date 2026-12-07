//! State reconciled with git (ADR 0103): which pieces of a repository's
//! Haydn state have lost their git counterpart, which runs are stale, and
//! which runs are over. All are decided over values: the footprints runs
//! leave in git and the facts git reports, so each rule is checked without a
//! repository.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Serialize;

/// Days a run must be idle before `runs prune` may cancel it.
pub const DEFAULT_IDLE_DAYS: u64 = 14;

/// Days a run may sit untouched, whatever its state, before Haydn closes it
/// by itself at a session start. One constant: no setting sets it.
pub const ABANDONED_DAYS: u64 = 7;

/// How long a look at a run in another repository stands: a session start
/// looks at it again only after this.
pub const RECHECK_MS: u64 = 60 * 60 * 1000;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// Whole days since `last_ms`; none when nothing was recorded (which is not
/// evidence of idleness) or the clock reads before it.
pub fn idle_days(last_ms: Option<u64>, now_ms: u64) -> Option<u64> {
    Some(now_ms.checked_sub(last_ms?)? / DAY_MS)
}

/// What git holds, read with plumbing.
#[derive(Debug, Default, Clone)]
pub struct GitFacts {
    /// Local branches by short name.
    pub branches: BTreeSet<String>,
    /// Remote-tracking branches as `remote/name`.
    pub remote_branches: BTreeSet<String>,
    /// Checkouts that are worktrees of the repository and exist on disk.
    pub worktrees: BTreeSet<PathBuf>,
    /// Branches a worktree has checked out, including one with no commit yet.
    pub checked_out: BTreeSet<String>,
    /// The tree of every commit reachable from a ref; `None` when it was
    /// not read.
    pub trees: Option<BTreeSet<String>>,
    /// The commit each local and remote-tracking branch names, by full ref
    /// name, read with the refs; empty when it was not read.
    pub tips: BTreeMap<String, String>,
}

impl GitFacts {
    /// The branch exists on some ref, or a worktree is on it already.
    pub fn holds(&self, name: &str) -> bool {
        self.has_branch(name) || self.checked_out.contains(name)
    }

    /// The branch exists locally or on a remote-tracking ref.
    pub fn has_branch(&self, name: &str) -> bool {
        self.branches.contains(name)
            || self
                .remote_branches
                .iter()
                .any(|remote| remote.split_once('/').is_some_and(|(_, tail)| tail == name))
    }
}

/// What one run keeps in git, as far as hygiene needs it.
#[derive(Debug, Clone)]
pub struct Footprint {
    pub run_id: String,
    /// The branch the run opened on, when it has one of its own.
    pub branch: Option<String>,
    /// The checkout the run is bound to.
    pub worktree: Option<PathBuf>,
    /// Active assignments as (id, slice branch).
    pub assignments: Vec<(String, String)>,
    /// Graph nodes as (id, worktree).
    pub nodes: Vec<(String, PathBuf)>,
    /// Bundles that no node or arena entry holds.
    pub orphan_bundles: Vec<String>,
    /// Trees receipts were recorded on.
    pub receipt_trees: Vec<String>,
    /// Nothing has run yet: the run still selects or awaits a verifier.
    pub early: bool,
    /// The last recorded change, in Unix epoch milliseconds; none when the
    /// run predates the record, which is not evidence of idleness.
    pub last_activity_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OrphanKind {
    RunBranch,
    RunWorktree,
    AssignmentBranch,
    NodeWorktree,
    Bundle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Orphan {
    pub kind: OrphanKind,
    pub run_id: String,
    /// The branch, path or bundle that is gone.
    pub subject: String,
    /// What to do about it.
    pub fix: String,
}

#[derive(Debug, Default)]
pub struct Orphans {
    pub found: Vec<Orphan>,
    /// Receipts whose tree no ref reaches; counted, not listed. `None`
    /// when the reachable trees were not read.
    pub unreachable_receipts: Option<usize>,
}

/// Every piece of `footprints` whose git counterpart is gone.
pub fn orphans(footprints: &[Footprint], git: &GitFacts) -> Orphans {
    let mut out = Orphans::default();
    let mut unreachable = 0;
    for run in footprints {
        let cancel = format!(
            "haydn runs prune --dry-run shows whether run {} qualifies",
            run.run_id
        );
        let mut add = |kind, subject: String, fix: String| {
            out.found.push(Orphan {
                kind,
                run_id: run.run_id.clone(),
                subject,
                fix,
            })
        };
        if let Some(branch) = run.branch.as_ref().filter(|branch| !git.has_branch(branch)) {
            add(
                OrphanKind::RunBranch,
                branch.clone(),
                format!(
                    "recreate branch {branch} to continue run {}; Haydn cancels the run by itself when the branch is gone from every ref",
                    run.run_id
                ),
            );
        }
        if let Some(path) = run
            .worktree
            .as_ref()
            .filter(|path| !git.worktrees.contains(*path))
        {
            add(
                OrphanKind::RunWorktree,
                path.display().to_string(),
                format!(
                    "run {} is bound to a checkout that is gone; `git worktree add` it again, or {cancel}",
                    run.run_id
                ),
            );
        }
        for (id, branch) in run
            .assignments
            .iter()
            .filter(|(_, branch)| !git.has_branch(branch))
        {
            add(
                OrphanKind::AssignmentBranch,
                format!("{id} on {branch}"),
                format!(
                    "recreate {branch}, or `haydn assignment retire --assignment {id} \"reason\"`"
                ),
            );
        }
        for (id, path) in run
            .nodes
            .iter()
            .filter(|(_, path)| !git.worktrees.contains(path))
        {
            add(
                OrphanKind::NodeWorktree,
                format!("{id} in {}", path.display()),
                format!("recreate the worktree for node {id}, or retire the node"),
            );
        }
        for bundle in &run.orphan_bundles {
            add(
                OrphanKind::Bundle,
                bundle.clone(),
                "attach the bundle to a node or arena entry, or drop it".to_owned(),
            );
        }
        if let Some(trees) = &git.trees {
            unreachable += run
                .receipt_trees
                .iter()
                .filter(|tree| !trees.contains(*tree))
                .count();
        }
    }
    out.unreachable_receipts = git.trees.as_ref().map(|_| unreachable);
    out
}

/// Why `runs prune` selects a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// No verifier ran and nothing has happened for the idle period.
    Early,
    /// The run's branch is gone from git.
    BranchLost,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Stale {
    pub run_id: String,
    pub cause: Cause,
    /// Whole days since the last recorded change.
    pub idle_days: u64,
}

/// The runs idle for at least `days` that are still early or lost their
/// branch. A run with no recorded activity is never selected.
pub fn stale(footprints: &[Footprint], git: &GitFacts, now_ms: u64, days: u64) -> Vec<Stale> {
    footprints
        .iter()
        .filter_map(|run| {
            let idle = idle_days(run.last_activity_ms, now_ms)?;
            if idle < days {
                return None;
            }
            let lost = run
                .branch
                .as_ref()
                .is_some_and(|branch| !git.has_branch(branch));
            let cause = if lost {
                Cause::BranchLost
            } else if run.early {
                Cause::Early
            } else {
                return None;
            };
            Some(Stale {
                run_id: run.run_id.clone(),
                cause,
                idle_days: idle,
            })
        })
        .collect()
}

/// Where a run's work went on the default branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Landing {
    /// Its commits are ancestors of the default branch.
    Commits(String),
    /// Merging its branch adds nothing to the default branch: its changes
    /// are there already, as after a squash or a rebase merge.
    Changes(String),
}

/// What a run's repository, checkout, branch and clock say about it, read
/// once and decided over values by [`ending`].
#[derive(Debug, Clone, Default)]
pub struct Standing {
    /// The repository the run opened in no longer exists.
    pub repository_gone: bool,
    /// The checkout the run opened in no longer exists.
    pub checkout_gone: Option<String>,
    /// The run's branch, which no ref names and no worktree is on.
    pub branch_gone: Option<String>,
    pub landed: Option<Landing>,
    /// Whole days since the run's last event or session event.
    pub idle_days: Option<u64>,
}

/// Why Haydn closes a run by itself, strongest reason first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    RepositoryGone,
    BranchGone(String),
    Landed(Landing),
    CheckoutGone { path: String, idle_days: u64 },
    Idle(u64),
}

impl Ending {
    /// The reason a closed run keeps.
    pub fn reason(&self) -> String {
        match self {
            Self::RepositoryGone => "its repository no longer exists".to_owned(),
            Self::BranchGone(branch) => format!("its branch {branch} no longer exists"),
            Self::Landed(Landing::Commits(onto)) => format!("its commits are on {onto}"),
            Self::Landed(Landing::Changes(onto)) => {
                format!("its changes are already on {onto} (merged, squashed or rebased)")
            }
            Self::CheckoutGone { path, idle_days } => {
                format!("its checkout {path} is gone and it has been idle {idle_days} days")
            }
            Self::Idle(days) => format!("it has been idle {days} days"),
        }
    }
}

/// The ending that applies, if one does: the repository is gone; the work is
/// over (its branch is gone everywhere, or the default branch holds it); the
/// checkout is gone and the run idle for `days`; or the run idle for `days`
/// in any state.
pub fn ending(standing: &Standing, days: u64) -> Option<Ending> {
    if standing.repository_gone {
        return Some(Ending::RepositoryGone);
    }
    if let Some(branch) = &standing.branch_gone {
        return Some(Ending::BranchGone(branch.clone()));
    }
    if let Some(landing) = &standing.landed {
        return Some(Ending::Landed(landing.clone()));
    }
    let idle = standing.idle_days.filter(|idle| *idle >= days)?;
    Some(match &standing.checkout_gone {
        Some(path) => Ending::CheckoutGone {
            path: path.clone(),
            idle_days: idle,
        },
        None => Ending::Idle(idle),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn footprint(id: &str) -> Footprint {
        Footprint {
            run_id: id.to_owned(),
            branch: None,
            worktree: None,
            assignments: Vec::new(),
            nodes: Vec::new(),
            orphan_bundles: Vec::new(),
            receipt_trees: Vec::new(),
            early: false,
            last_activity_ms: None,
        }
    }

    fn git(branches: &[&str], remote: &[&str], worktrees: &[&str]) -> GitFacts {
        GitFacts {
            branches: branches.iter().map(|name| (*name).to_owned()).collect(),
            remote_branches: remote.iter().map(|name| (*name).to_owned()).collect(),
            worktrees: worktrees.iter().map(PathBuf::from).collect(),
            checked_out: BTreeSet::new(),
            trees: None,
            tips: BTreeMap::new(),
        }
    }

    fn kinds(found: &Orphans) -> Vec<OrphanKind> {
        found.found.iter().map(|orphan| orphan.kind).collect()
    }

    #[test]
    fn a_run_whose_branch_is_gone_is_an_orphan_unless_a_remote_ref_keeps_it() {
        let mut run = footprint("r");
        run.branch = Some("task/a".to_owned());
        assert_eq!(
            kinds(&orphans(&[run.clone()], &git(&[], &[], &[]))),
            [OrphanKind::RunBranch]
        );
        assert!(
            orphans(&[run.clone()], &git(&["task/a"], &[], &[]))
                .found
                .is_empty()
        );
        assert!(
            orphans(&[run.clone()], &git(&[], &["origin/task/a"], &[]))
                .found
                .is_empty()
        );
        // A remote-tracking ref of another name does not keep it.
        assert_eq!(
            kinds(&orphans(&[run], &git(&[], &["origin/task/b"], &[]))),
            [OrphanKind::RunBranch]
        );
    }

    #[test]
    fn a_branch_with_no_commit_yet_is_held_by_the_worktree_that_is_on_it() {
        let mut facts = git(&[], &[], &["/w/a"]);
        assert!(!facts.holds("task/a"));
        facts.checked_out.insert("task/a".to_owned());
        assert!(facts.holds("task/a"));
        assert!(!facts.has_branch("task/a"), "no ref names it yet");
    }

    #[test]
    fn a_worktree_that_git_no_longer_lists_is_an_orphan() {
        let mut run = footprint("r");
        run.worktree = Some("/w/a".into());
        assert_eq!(
            kinds(&orphans(&[run.clone()], &git(&[], &[], &["/w/b"]))),
            [OrphanKind::RunWorktree]
        );
        assert!(orphans(&[run], &git(&[], &[], &["/w/a"])).found.is_empty());
    }

    #[test]
    fn an_assignment_whose_slice_branch_is_gone_is_an_orphan() {
        let mut run = footprint("r");
        run.assignments = vec![
            ("a1".into(), "slice/x".into()),
            ("a2".into(), "slice/y".into()),
        ];
        let found = orphans(&[run], &git(&["slice/y"], &[], &[]));
        assert_eq!(kinds(&found), [OrphanKind::AssignmentBranch]);
        assert!(found.found[0].subject.starts_with("a1"));
    }

    #[test]
    fn a_node_whose_worktree_is_gone_is_an_orphan() {
        let mut run = footprint("r");
        run.nodes = vec![("n1".into(), "/w/n1".into()), ("n2".into(), "/w/n2".into())];
        let found = orphans(&[run], &git(&[], &[], &["/w/n2"]));
        assert_eq!(kinds(&found), [OrphanKind::NodeWorktree]);
    }

    #[test]
    fn a_bundle_with_no_holder_is_an_orphan() {
        let mut run = footprint("r");
        run.orphan_bundles = vec!["b1".into()];
        assert_eq!(
            kinds(&orphans(&[run], &git(&[], &[], &[]))),
            [OrphanKind::Bundle]
        );
    }

    #[test]
    fn receipts_on_unreachable_trees_are_counted_and_not_listed() {
        let mut run = footprint("r");
        run.receipt_trees = vec!["t1".into(), "t2".into(), "t3".into()];
        let mut facts = git(&[], &[], &[]);
        assert_eq!(orphans(&[run.clone()], &facts).unreachable_receipts, None);
        facts.trees = Some(["t2".to_owned()].into());
        let found = orphans(&[run], &facts);
        assert_eq!(found.unreachable_receipts, Some(2));
        assert!(found.found.is_empty());
    }

    #[test]
    fn prune_selects_only_idle_runs_that_are_early_or_lost_their_branch() {
        let now = 100 * DAY_MS;
        let run = |id: &str, idle_days: u64, early: bool, branch: &str| {
            let mut run = footprint(id);
            run.early = early;
            run.branch = Some(branch.to_owned());
            run.last_activity_ms = Some(now - idle_days * DAY_MS);
            run
        };
        let mut unrecorded = run("unrecorded", 30, true, "live");
        unrecorded.last_activity_ms = None;
        let runs = [
            run("idle-early", 20, true, "live"),
            run("fresh-early", 3, true, "live"),
            run("idle-working", 20, false, "live"),
            run("idle-lost", 20, false, "gone"),
            run("fresh-lost", 3, false, "gone"),
            run("boundary", 14, true, "live"),
            unrecorded,
        ];
        let picked = stale(&runs, &git(&["live"], &[], &[]), now, DEFAULT_IDLE_DAYS);
        let ids: Vec<_> = picked
            .iter()
            .map(|item| (item.run_id.as_str(), item.cause))
            .collect();
        assert_eq!(
            ids,
            [
                ("idle-early", Cause::Early),
                ("idle-lost", Cause::BranchLost),
                ("boundary", Cause::Early)
            ]
        );
    }

    #[test]
    fn a_run_ends_for_the_first_reason_that_holds_and_idleness_needs_the_whole_period() {
        let standing = |idle| Standing {
            idle_days: idle,
            ..Standing::default()
        };
        assert_eq!(ending(&standing(Some(6)), ABANDONED_DAYS), None);
        assert_eq!(
            ending(&standing(Some(7)), ABANDONED_DAYS),
            Some(Ending::Idle(7))
        );
        assert_eq!(ending(&standing(None), ABANDONED_DAYS), None, "unrecorded");
        let gone = |idle| Standing {
            checkout_gone: Some("/w".into()),
            idle_days: idle,
            ..Standing::default()
        };
        assert_eq!(ending(&gone(Some(6)), ABANDONED_DAYS), None);
        assert_eq!(
            ending(&gone(Some(9)), ABANDONED_DAYS),
            Some(Ending::CheckoutGone {
                path: "/w".into(),
                idle_days: 9
            })
        );
        let all = Standing {
            repository_gone: true,
            checkout_gone: Some("/w".into()),
            branch_gone: Some("b".into()),
            landed: Some(Landing::Commits("main".into())),
            idle_days: Some(30),
        };
        assert_eq!(ending(&all, ABANDONED_DAYS), Some(Ending::RepositoryGone));
        let all = Standing {
            repository_gone: false,
            ..all
        };
        assert_eq!(
            ending(&all, ABANDONED_DAYS),
            Some(Ending::BranchGone("b".into()))
        );
        let all = Standing {
            branch_gone: None,
            ..all
        };
        assert_eq!(
            ending(&all, ABANDONED_DAYS),
            Some(Ending::Landed(Landing::Commits("main".into())))
        );
    }

    #[test]
    fn idleness_is_whole_days_and_unrecorded_activity_is_not_idleness() {
        assert_eq!(idle_days(Some(0), 3 * DAY_MS + 5), Some(3));
        assert_eq!(idle_days(None, 3 * DAY_MS), None);
        assert_eq!(
            idle_days(Some(DAY_MS), 0),
            None,
            "a clock behind the record"
        );
    }
}
