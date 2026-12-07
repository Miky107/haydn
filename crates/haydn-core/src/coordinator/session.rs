//! What a starting session is told (ADR 0055): the run bound to this
//! checkout and branch, other open runs of the repository, or that a
//! repository declaring verifiers has none. It reads records and the
//! repository and changes neither.

use std::path::Path;

use super::ports::RunnerOptions;
use super::status::next_action;
use super::*;
use crate::commands::Query;
use crate::repository::discover;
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
            "Haydn run {id} is open for this checkout and branch ({branch}); it is the only one. Its next action is `{action}`.{qualify} When the user's request concerns this work, or asks to continue, continue this run without asking for its ID: load the Haydn skill that fits the request (`build` to change code, `plan` to design or write tickets, `review`, or `haydn` to operate the run), run its checks with `check{flag} VERIFIER` and see the next step with `status{flag}`. Commands for the operator stay with the operator.",
            id = run.id,
            branch = branch(&here),
            action = action_name(&next)?,
            qualify = qualify,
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
            "Haydn has open runs for this repository, and none is the only run bound to this checkout and branch ({}): {}{rest}. Do not pick one yourself. If the request concerns earlier work, name the run you continue in your first reply.",
            branch(&here),
            listed.join(", "),
        )));
    }
    Ok(checks(repository.as_ref())?.map(|checks| {
        let found = match checks {
            Checks::Declared(ids) => {
                format!("This repository declares Haydn verifiers ({})", ids.join(", "))
            }
            Checks::Documented(commands) => format!(
                "This repository documents how it is tested ({}) and declares no Haydn verifier, so propose that documented command as the verifier",
                commands.join("; "),
            ),
        };
        format!(
            "{found}. No run is open for it. Before you edit files for a task that changes the repository, load the `build` skill and record there: `start`, then `check`. Questions and read-only work need no run."
        )
    }))
}

/// How a repository says it is checked.
enum Checks {
    /// Verifier IDs its committed policy declares.
    Declared(Vec<String>),
    /// Test commands its build files and workflows already run.
    Documented(Vec<String>),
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

/// The most documented commands one message quotes.
const QUOTED: usize = 3;
/// A longer command is left for `discover` to show.
const COMMAND: usize = 120;

/// The checks the committed tree names, unless its policy turns hooks off.
fn checks(repository: &dyn RepositoryView) -> Result<Option<Checks>> {
    // An unborn branch has no policy yet.
    let Ok(tree) = repository.tree("HEAD") else {
        return Ok(None);
    };
    let query = Query::new(Some("test".to_owned()), Vec::new(), Vec::new())?;
    let discovery = discover(repository, &tree, &[], query)?;
    if !discovery.policy.hooks.enabled {
        return Ok(None);
    }
    let declared: Vec<String> = discovery
        .policy
        .verifications
        .into_iter()
        .map(|binding| binding.id)
        .collect();
    if !declared.is_empty() {
        return Ok(Some(Checks::Declared(declared)));
    }
    let mut documented: Vec<String> = Vec::new();
    for (path, command) in discovery
        .command_discovery
        .iter()
        .flat_map(|report| report.documented())
    {
        let usable = command.len() <= COMMAND && !command.chars().any(char::is_control);
        if usable && documented.len() < QUOTED {
            documented.push(format!("`{command}` in {path}"));
        }
    }
    Ok((!documented.is_empty()).then_some(Checks::Documented(documented)))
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
