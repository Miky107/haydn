//! What a starting session is told (ADR 0055): the run bound to this
//! checkout and branch, other open runs of the repository, or that a
//! repository declaring verifiers has none. It reads records and the
//! repository and changes neither.

use std::path::Path;

use super::ports::RunnerOptions;
use super::status::next_action;
use super::*;
use crate::repository::policy_on_tree;
use crate::transfer::Ownership;
use crate::worktree::Checkout;

/// The most runs one message names.
const LISTED: usize = 5;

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
    let bound: Vec<&Run> = open.iter().filter(|run| binds(run, &here)).collect();
    if let (Some(records), [run]) = (records, bound.as_slice()) {
        let ownership = Ownership::from_records(&records.transfers(&run.id)?);
        let next = next_action(records, run, &ownership, runner, store)?;
        return Ok(Some(format!(
            "Haydn run {id} is open for this checkout and branch ({branch}); it is the only one. Its next action is `{action}`. When the user's request concerns this work, or asks to continue, continue this run without asking for its ID: use the `haydn` skill, run `continue{flag} --run {id} --request-id NEW_UUID --max-transitions 10` with a fresh UUID, and follow the `next_action` it returns. Commands for the operator stay with the operator.",
            id = run.id,
            branch = branch(&here),
            action = action_name(&next)?,
        )));
    }
    if !open.is_empty() {
        let listed: Vec<String> = open
            .iter()
            .take(LISTED)
            .map(|run| {
                let place = run.checkout.as_ref().map_or_else(
                    || run.repository.display().to_string(),
                    |bound| format!("{} on {}", bound.path.display(), branch(bound)),
                );
                format!("{} ({place})", run.id)
            })
            .collect();
        let more = open.len().saturating_sub(LISTED);
        let rest = if more == 0 {
            String::new()
        } else {
            format!(", and {more} more in `runs list{flag}`")
        };
        return Ok(Some(format!(
            "Haydn has open runs for this repository, and none is the only run bound to this checkout and branch ({}): {}{rest}. Do not pick one yourself. If the request concerns earlier work, ask the user which run to continue.",
            branch(&here),
            listed.join(", "),
        )));
    }
    let verifiers = declared(repository.as_ref())?;
    Ok((!verifiers.is_empty()).then(|| {
        format!(
            "This repository declares Haydn verifiers ({}) and no run is open for it. Before you edit files for a task that changes the repository, open a run: use the `haydn` skill and follow \"Start a run\". Questions and read-only work need no run.",
            verifiers.join(", "),
        )
    }))
}

/// The run opened in this checkout on the branch it has checked out. A
/// detached head or the default branch binds nothing.
fn binds(run: &Run, here: &Checkout) -> bool {
    run.checkout.as_ref().is_some_and(|bound| {
        bound.path == here.path
            && bound.branch == here.branch
            && here.branch.is_some()
            && here.branch != here.default_branch
    })
}

/// The verifier IDs the committed policy declares, unless it turns hooks off.
fn declared(repository: &dyn RepositoryView) -> Result<Vec<String>> {
    // An unborn branch has no policy yet.
    let Ok(tree) = repository.tree("HEAD") else {
        return Ok(Vec::new());
    };
    let policy = policy_on_tree(repository, &tree, &[], &[])?;
    if !policy.hooks.enabled {
        return Ok(Vec::new());
    }
    Ok(policy
        .verifications
        .into_iter()
        .map(|binding| binding.id)
        .collect())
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
