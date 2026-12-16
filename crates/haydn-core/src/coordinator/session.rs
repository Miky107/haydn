//! What a starting session is told (ADR 0055): the one run bound to this
//! checkout and branch, once, when the session starts. Nothing else is said
//! at a session start or later: not other open runs, not what a repository
//! declares or documents. It reads records and the repository and changes
//! neither.

use std::path::Path;

use super::ports::RunnerOptions;
use super::status::next_action;
use super::*;
use crate::transfer::Ownership;
use crate::worktree::Checkout;

/// The advice for a session starting in `cwd`, when there is any.
pub(super) fn advice(
    records: Option<&dyn Records>,
    repositories: &dyn RepositoryProvider,
    runner: &dyn RunnerOptions,
    store: Option<&Path>,
    cwd: &Path,
) -> Result<Option<String>> {
    // Outside a repository there is nothing to say.
    let Ok(repository) = repositories.open(cwd) else {
        return Ok(None);
    };
    let Some(here) = repository.checkout().ok().flatten() else {
        return Ok(None);
    };
    let mut open = Vec::new();
    if let Some(records) = records {
        for run in super::hook::eligible_runs(records)? {
            let same = match &run.checkout {
                Some(bound) => bound.common_dir == here.common_dir,
                None => run.repository == repository.root(),
            };
            if same && run.hooks.enabled && !unmet::delivered(&run) {
                open.push(run);
            }
        }
    }
    let flag = store.map_or_else(String::new, |path| format!(" --store {}", path.display()));
    if let Some((run, assignment)) = open
        .iter()
        .find_map(|run| Some((run, super::assignments::worked_in(run, &here)?)))
    {
        return Ok(Some(format!(
            "This worktree ({branch}) works assignment {assignment} of Haydn run {run}. Change only {writes}; run its checks here with `check{flag} VERIFIER`, commit on this branch, and leave integration to the run's checkout.",
            branch = branch(&here),
            assignment = assignment.id,
            run = run.id,
            writes = assignment.writes.join(", "),
        )));
    }
    let bound: Vec<&Run> = open.iter().filter(|run| binds(run, &here)).collect();
    if let (Some(records), [run]) = (records, bound.as_slice()) {
        let ownership = Ownership::from_records(&records.transfers(&run.id)?);
        let next = next_action(records, run, &ownership, runner, store)?;
        // The step an unqualified reviewer needs is worth quoting, not only naming.
        let qualify = match &next {
            super::status::NextAction::QualifyReviewer { commands, .. } => format!(
                " Qualify the reviewer first: {}.",
                commands
                    .iter()
                    .map(|command| format!("`{}`", command.argv.join(" ")))
                    .collect::<Vec<_>>()
                    .join(", then ")
            ),
            _ => String::new(),
        };
        return Ok(Some(format!(
            "Haydn run {id} is open for this checkout and branch ({branch}); it is the only one. Its next action is `{action}`.{qualify} When the user's request concerns this work, or asks to continue, continue this run without asking for its ID: load the most specific Haydn skill whose description matches the request, run its checks with `check{flag} VERIFIER` and see the next step with `status{flag}`. Commands for the operator stay with the operator.",
            id = run.id,
            branch = branch(&here),
            action = action_name(&next)?,
            qualify = qualify,
        )));
    }
    Ok(None)
}

/// The run opened in this checkout on the branch it has checked out. A
/// detached head or the default branch binds nothing.
pub(super) fn binds(run: &Run, here: &Checkout) -> bool {
    run.checkout.as_ref().is_some_and(|bound| {
        bound.path == here.path
            && bound.branch == here.branch
            && here.branch.is_some()
            && here.branch != here.default_branch
    })
}

/// [`binds`] for a checkout read without Git: its path and branch, the
/// default branch being the one the run recorded when it opened.
pub(super) fn binds_at(run: &Run, path: &Path, branch: Option<&str>) -> bool {
    run.checkout.as_ref().is_some_and(|bound| {
        bound.path == path
            && branch.is_some()
            && bound.branch.as_deref() == branch
            && branch != bound.default_branch.as_deref()
    })
}

fn branch(checkout: &Checkout) -> &str {
    checkout.branch.as_deref().unwrap_or("a detached head")
}

/// The wire name of a next action.
fn action_name(action: &NextAction) -> Result<String> {
    Ok(serde_json::to_value(action)?["action"]
        .as_str()
        .ok_or("next action has no name")?
        .to_owned())
}
