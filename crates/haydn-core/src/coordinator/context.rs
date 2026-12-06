//! The context a command runs in (ADR 0079): the project, the worktree and
//! the branch. A run belongs to one context. A command that means "the run
//! of this context" resolves exactly that run, whatever other runs the
//! project holds, and says what it left alone, one line per run.
//!
//! A run keeps the commit its checkout was on when it opened. A branch
//! renamed in the same worktree keeps its run while that commit is an
//! ancestor of the branch's head, the old name is gone from every remote and
//! the run's work is not on the default branch yet; otherwise the mismatch is
//! reported and the run is named explicitly. A run whose commits are all on the
//! default branch has landed and binds nothing.
//!
//! This is the one rule that binds a run to a checkout: the commands and the
//! hooks (stop, edits, shell, egress) both read it through [`hold_over`].

use std::path::{Path, PathBuf};

use super::runs::RunStatus;
use super::*;
use crate::hygiene::GitFacts;
use crate::transfer::Ownership;
use crate::worktree::Checkout;

/// How many other contexts one message lists.
pub(super) const LISTED: usize = 5;

/// One run as seen from another context.
#[derive(Clone, Serialize, JsonSchema)]
pub struct ContextLine {
    pub worktree: PathBuf,
    pub branch: Option<String>,
    pub run_id: String,
    pub state: RunStatus,
    /// The same four facts as one line.
    pub line: String,
}

impl ContextLine {
    fn of(run: &Run, ownership: &Ownership, archived: bool) -> Self {
        let worktree = run
            .checkout
            .as_ref()
            .map_or_else(|| run.repository.clone(), |bound| bound.path.clone());
        let branch = run.checkout.as_ref().and_then(|bound| bound.branch.clone());
        let state = RunStatus::of(run, ownership, archived);
        let state_name = serde_json::to_value(state)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default();
        Self {
            line: format!(
                "{} · {} · run {} · {state_name}",
                worktree.display(),
                branch.as_deref().unwrap_or("a detached head"),
                run.id
            ),
            worktree,
            branch,
            run_id: run.id.clone(),
            state,
        }
    }
}

/// Why a run is bound to a context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Why {
    /// The checkout and branch the run opened in.
    Opened,
    /// A slice of the run is worked in this worktree.
    Slice,
    /// The branch was renamed, and the run's recorded head is an ancestor
    /// of this one's; carries the branch name the run recorded.
    Renamed(Option<String>),
    /// A detached checkout the run's branch was moved off of.
    Detached,
}

/// What a context holds.
pub(super) struct Held {
    /// The context itself.
    pub here: Option<Checkout>,
    /// Open runs bound to it.
    pub bound: Vec<(String, Why)>,
    /// Open runs of the same worktree on another branch that this branch
    /// does not continue.
    pub mismatched: Vec<ContextLine>,
    /// Open runs of the same project bound elsewhere.
    pub others: Vec<ContextLine>,
    /// The run delivered last in this context, for reading.
    pub finished: Option<String>,
}

impl Held {
    fn at(here: Option<Checkout>) -> Self {
        Self {
            here,
            bound: Vec::new(),
            mismatched: Vec::new(),
            others: Vec::new(),
            finished: None,
        }
    }
}

pub(super) fn hold(context: RunContext<'_>, directory: &Path) -> Result<Held> {
    let repository = context.repositories.open(directory)?;
    let Some(here) = repository.checkout()? else {
        return Ok(Held::at(None));
    };
    if !context.store.exists() {
        return Ok(Held::at(Some(here)));
    }
    let records = context.store.read()?;
    let runs = hook::eligible_runs(records.as_ref())?;
    hold_over(records.as_ref(), repository.as_ref(), here, &runs)
}

/// What the checkout `here` holds among `runs`, the runs the store has not
/// archived, cancelled or transferred. The one rule that binds a run to a
/// checkout: the commands and the hooks both read it here.
///
/// A run whose commits are all on the default branch has landed and binds
/// nothing. Git is asked only when a run could bind or be a rename.
pub(super) fn hold_over(
    records: &dyn Records,
    repository: &dyn RepositoryView,
    here: Checkout,
    runs: &[Run],
) -> Result<Held> {
    let mut held = Held::at(Some(here.clone()));
    let facts = std::cell::OnceCell::new();
    let git = || facts.get_or_init(|| repository.facts(false).ok()).as_ref();
    let landed = |run: &Run| {
        let (Some(bound), Some(git)) = (&run.checkout, git()) else {
            return false;
        };
        super::hygiene::landed(repository, git, bound, here.default_branch.as_deref())
    };
    let mut finished: Option<(u64, String)> = None;
    let mut open: Vec<&Run> = Vec::new();
    for run in runs {
        let delivered = unmet::delivered(run);
        let why = if session::binds(run, &here) {
            Some(Why::Opened)
        } else if super::assignments::worked_in(run, &here).is_some() {
            Some(Why::Slice)
        } else {
            None
        };
        let Some(why) = why else {
            open.push(run);
            continue;
        };
        if delivered {
            let renewed = run.lease.map_or(0, |lease| lease.renewed_at_ms());
            if finished
                .as_ref()
                .is_none_or(|(latest, _)| renewed >= *latest)
            {
                finished = Some((renewed, run.id.clone()));
            }
        } else if !landed(run) {
            held.bound.push((run.id.clone(), why));
        }
    }
    held.finished = finished.map(|(_, run)| run);
    for run in open {
        let delivered = unmet::delivered(run);
        let same_project = match &run.checkout {
            Some(bound) => bound.common_dir == here.common_dir,
            None => run.repository == repository.root(),
        };
        if delivered || !same_project {
            continue;
        }
        let in_this_worktree = run
            .checkout
            .as_ref()
            .is_some_and(|bound| bound.path == here.path);
        if in_this_worktree {
            let bound = run.checkout.as_ref().expect("checked above");
            // A checkout detached to let `integrate` move its branch still
            // works the run it was bound to.
            if here.branch.is_none() {
                if !landed(run) {
                    held.bound.push((run.id.clone(), Why::Detached));
                }
                continue;
            }
            if renamed(repository, bound, &here, git()) {
                held.bound
                    .push((run.id.clone(), Why::Renamed(bound.branch.clone())));
                continue;
            }
        }
        let ownership = Ownership::from_records(&records.transfers(&run.id)?);
        let line = ContextLine::of(run, &ownership, false);
        if in_this_worktree {
            held.mismatched.push(line);
        } else if run.hooks.enabled {
            held.others.push(line);
        }
    }
    Ok(held)
}

/// `here` is the branch `bound` was renamed to: same worktree, another name
/// that is not the default branch, the name the run recorded is gone, and the
/// head the run recorded is contained in this head. A branch that merely
/// starts from the same commit while the old one still exists, locally or on a
/// remote, is another branch, and so is one cut after the run's work landed:
/// the run is over, and any branch from the default branch contains its base.
fn renamed(
    repository: &dyn RepositoryView,
    bound: &Checkout,
    here: &Checkout,
    git: Option<&GitFacts>,
) -> bool {
    let (Some(old), Some(new), Some(name)) = (&bound.head, &here.head, &bound.branch) else {
        return false;
    };
    here.branch.is_some()
        && here.branch != bound.branch
        && here.branch != here.default_branch
        && repository.tree(&format!("refs/heads/{name}")).is_err()
        && git.is_none_or(|git| {
            !git.has_branch(name)
                && !super::hygiene::landed(repository, git, bound, here.default_branch.as_deref())
        })
        && repository.is_ancestor(old, new).unwrap_or(false)
}

/// The run a command in `directory` means, or why none is.
pub(super) fn resolve(context: RunContext<'_>, directory: &Path, reading: bool) -> Result<String> {
    let none = "no run is open for this checkout and branch; open one with `start`";
    if !context.store.exists() {
        return Err(none.into());
    }
    let held = hold(context, directory)?;
    match held.bound.as_slice() {
        [(run, _)] => Ok(run.clone()),
        [] => {
            if reading && let Some(run) = held.finished {
                return Ok(run);
            }
            let mut message = none.to_owned();
            if let Some(line) = held.mismatched.first() {
                message.push_str(&format!(
                    "; this worktree holds run {} opened on {}, and this branch is not shown to be its rename (the old name must be gone and its recorded head an ancestor of this one), so it is not picked: name it with --run, or leave the binding to the operator",
                    line.run_id,
                    line.branch.as_deref().unwrap_or("a detached head"),
                ));
            }
            message.push_str(&listing(&held.others));
            Err(message.into())
        }
        several => {
            let ids: Vec<&str> = several.iter().map(|(run, _)| run.as_str()).collect();
            Err(format!(
                "several runs are bound to this branch; name one with --run: {}",
                ids.join(", ")
            )
            .into())
        }
    }
}

/// The other contexts, one line each, as the tail of a message.
pub(super) fn listing(others: &[ContextLine]) -> String {
    if others.is_empty() {
        return String::new();
    }
    let mut text = String::from("; other contexts of this project, left alone:");
    for line in others.iter().take(LISTED) {
        text.push_str("\n  ");
        text.push_str(&line.line);
    }
    if others.len() > LISTED {
        text.push_str(&format!("\n  and {} more", others.len() - LISTED));
    }
    text
}
