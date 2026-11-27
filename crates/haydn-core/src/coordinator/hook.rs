//! `haydn hook`: the decision for one host hook event, read from the
//! active run's records alone. Without a store or an active run for the
//! session's directory, every event is allowed.

use std::path::Path;

use super::ports::{Clock, RunnerOptions};
use super::status::{Actor, handoff_advice, next_action};
use super::*;
use crate::gates::{GateClass, GateMode};
use crate::transfer::Ownership;

/// Compactions reported closer together than this count once: a host
/// compacts over several seconds, so a second report is the same event
/// reaching the hook twice.
const COMPACTION_DEBOUNCE_MS: u64 = 5_000;

/// A host hook event, reduced to what a decision needs.
pub enum HookEvent {
    /// The agent is about to stop; `active` when a stop hook already
    /// held it once in this turn.
    Stop { active: bool },
    /// A tool is about to write these absolute paths.
    Edit { paths: Vec<PathBuf> },
    /// A tool is about to run this shell command.
    Shell { command: String },
    /// A session starts or resumes; `compacted` when the host has just
    /// compacted its context.
    SessionStart { compacted: bool },
}

#[derive(Debug, PartialEq, Eq)]
pub enum HookVerdict {
    Allow,
    /// Hold the stop or deny the tool call, for this reason.
    Block(String),
    /// Let the event through and tell the agent this.
    Advise(String),
}

pub fn hook(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    runner: &dyn RunnerOptions,
    clock: &dyn Clock,
    store_path: Option<&Path>,
    cwd: &Path,
    event: &HookEvent,
) -> Result<HookVerdict> {
    if let HookEvent::SessionStart { compacted } = event {
        return session_start(
            store,
            repositories,
            runner,
            clock,
            store_path,
            cwd,
            *compacted,
        );
    }
    if !store.exists() {
        return Ok(HookVerdict::Allow);
    }
    let records = store.read()?;
    let Some(run) = active_run(records.as_ref(), cwd)? else {
        let sibling = bound_elsewhere(records.as_ref(), repositories, cwd)?;
        return Ok(sibling
            .and_then(|run| worktree_block(repositories, &run, cwd, event))
            .map_or(HookVerdict::Allow, HookVerdict::Block));
    };
    if !run.hooks.enabled {
        return Ok(HookVerdict::Allow);
    }
    if let Some(reason) = worktree_block(repositories, &run, cwd, event) {
        return Ok(HookVerdict::Block(reason));
    }
    let id = &run.id;
    Ok(match event {
        HookEvent::Stop { active } => {
            let holding = unmet::holding(&run);
            if *active || !run.hooks.stop || holding.is_empty() {
                return Ok(HookVerdict::Allow);
            }
            let ownership = Ownership::from_records(&records.transfers(id)?);
            let next = next_action(records.as_ref(), &run, &ownership, runner, store_path)?;
            let commands = next.commands();
            let Some(command) = commands
                .into_iter()
                .find(|command| matches!(command.actor, Actor::Agent))
            else {
                return Ok(HookVerdict::Allow);
            };
            let unmet: Vec<_> = holding
                .iter()
                .map(|unmet| {
                    format!(
                        "{} {} ({})",
                        unmet.gate.as_str(),
                        unmet.requirement,
                        unmet.reason
                    )
                })
                .collect();
            let step = match &next {
                // Settled by running a check, which needs no request.
                NextAction::SelectVerifier { .. } | NextAction::InterpretReceipt { .. } => {
                    "fix what is unmet, then run the `haydn` skill's `check VERIFIER`".to_owned()
                }
                _ => {
                    let stdin = if command.stdin.is_some() {
                        " with its request on stdin"
                    } else {
                        ""
                    };
                    format!("`{}`{stdin}", command.argv.join(" "))
                }
            };
            HookVerdict::Block(format!(
                "haydn run {id} has unmet delivery gates: {}. Next action: {step}; `haydn status --run {id}` shows it in full.",
                unmet.join(", "),
            ))
        }
        HookEvent::Edit { paths } if run.hooks.scope_edits => {
            let outside: Vec<_> = paths
                .iter()
                .filter_map(|path| path.strip_prefix(&run.repository).ok())
                .map(|path| path.to_string_lossy().into_owned())
                .filter(|path| !scope::in_scope(path, &run.scope))
                .collect();
            if outside.is_empty() {
                return Ok(HookVerdict::Allow);
            }
            HookVerdict::Block(format!(
                "haydn run {id} admits only {} and this edit writes {}. Keep the change in scope, or ask the operator to run `haydn revise-scope --run {id}`.",
                run.scope.join(", "),
                outside.join(", ")
            ))
        }
        HookEvent::Shell { command }
            if run.hooks.undelivered_commits
                && commits_or_pushes(command)
                && !unmet::delivered(&run) =>
        {
            HookVerdict::Block(format!(
                "haydn run {id} has no local delivery recorded for its latest candidate. Meet the delivery gates and record it with `haydn deliver --run {id}` before committing or pushing."
            ))
        }
        _ => HookVerdict::Allow,
    })
}

/// A session starts: record a compaction against the active run, then say
/// which work is open here and whether that run asks for a handoff.
fn session_start(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    runner: &dyn RunnerOptions,
    clock: &dyn Clock,
    store_path: Option<&Path>,
    cwd: &Path,
    compacted: bool,
) -> Result<HookVerdict> {
    let mut messages = Vec::new();
    if !store.exists() {
        messages.extend(session::advice(
            None,
            repositories,
            runner,
            store_path,
            cwd,
        )?);
    } else {
        let active = active_run(store.read()?.as_ref(), cwd)?.filter(|run| run.hooks.enabled);
        if let Some(run) = active.as_ref().filter(|_| compacted) {
            let now = clock.now_ms();
            let tx = store.begin()?;
            let repeated = tx
                .last_compaction_ms(&run.id)?
                .is_some_and(|last| now.saturating_sub(last) < COMPACTION_DEBOUNCE_MS);
            if !repeated {
                tx.save_compaction(&run.id, now)?;
            }
            tx.commit()?;
        }
        let records = store.read()?;
        messages.extend(session::advice(
            Some(records.as_ref()),
            repositories,
            runner,
            store_path,
            cwd,
        )?);
        if let Some(run) = &active {
            messages.extend(
                handoff_advice(records.as_ref(), run, store_path)?
                    .map(|advice| advice.message(&run.id)),
            );
        }
    }
    Ok(if messages.is_empty() {
        HookVerdict::Allow
    } else {
        HookVerdict::Advise(messages.join("\n"))
    })
}

/// Deny an edit or a commit made outside the checkout and branch an
/// undelivered run is bound to, when its `worktree` gate is `error`.
/// Paths outside every checkout of the run's repository are left alone.
fn worktree_block(
    repositories: &dyn RepositoryProvider,
    run: &Run,
    cwd: &Path,
    event: &HookEvent,
) -> Option<String> {
    let bound = run.checkout.as_ref()?;
    if !run.hooks.enabled
        || run.gates.mode(GateClass::Worktree) != GateMode::Error
        || unmet::delivered(run)
    {
        return None;
    }
    let mut places: Vec<&Path> = match event {
        HookEvent::Edit { paths } => paths.iter().filter_map(|path| path.parent()).collect(),
        HookEvent::Shell { command } if commits_or_pushes(command) => vec![cwd],
        _ => return None,
    };
    places.dedup();
    let edited = match event {
        HookEvent::Edit { paths } => paths.as_slice(),
        _ => &[],
    };
    let mut outside = Vec::new();
    let issues: Vec<_> = places
        .into_iter()
        .filter_map(|place| checkout_of(repositories, place))
        .filter(|now| now.common_dir == bound.common_dir)
        .filter(|now| {
            // An assignment's worktree may write what the assignment declares.
            let Some(assignment) = super::assignments::worked_in(run, now) else {
                return true;
            };
            outside.extend(
                edited
                    .iter()
                    .filter_map(|path| path.strip_prefix(&now.path).ok())
                    .map(|path| path.to_string_lossy().into_owned())
                    .filter(|path| !scope::in_scope(path, &assignment.writes)),
            );
            false
        })
        .flat_map(|now| crate::worktree::assess(bound, Some(&now)))
        .collect();
    if !outside.is_empty() {
        return Some(format!(
            "haydn run {}: this worktree's assignment does not write {}. Keep to its writes, or retire it and assign the work again.",
            run.id,
            outside.join(", ")
        ));
    }
    let first = issues.first()?;
    let branch = bound.branch.as_deref().unwrap_or("a detached head");
    Some(format!(
        "haydn run {} is bound to {} on {branch}: {}. {} Or ask the operator to set `[gates] worktree` to `warning`.",
        run.id,
        bound.path.display(),
        issues
            .iter()
            .map(|issue| issue.detail.as_str())
            .collect::<Vec<_>>()
            .join("; "),
        crate::gates::hint(first.reason.as_str()),
    ))
}

/// The checkout holding `place`, from its nearest directory that opens.
fn checkout_of(
    repositories: &dyn RepositoryProvider,
    place: &Path,
) -> Option<crate::worktree::Checkout> {
    place.ancestors().find_map(|directory| {
        repositories
            .open(directory)
            .and_then(|repository| repository.checkout())
            .ok()
            .flatten()
    })
}

/// An undelivered run bound to another checkout of the repository that
/// holds `cwd`, for a session no run's repository contains.
fn bound_elsewhere(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    cwd: &Path,
) -> Result<Option<Run>> {
    let mut runs = eligible_runs(records)?
        .into_iter()
        .filter(|run| run.checkout.is_some() && !unmet::delivered(run))
        .peekable();
    if runs.peek().is_none() {
        return Ok(None);
    }
    let Some(here) = checkout_of(repositories, cwd) else {
        return Ok(None);
    };
    Ok(runs.find(|run| {
        run.checkout
            .as_ref()
            .is_some_and(|bound| bound.sibling_of(&here))
    }))
}

/// Runs neither archived nor transferred away.
pub(super) fn eligible_runs(records: &dyn Records) -> Result<Vec<Run>> {
    let mut runs = Vec::new();
    for (id, state) in records.runs()? {
        let run: Run = serde_json::from_str(&state)
            .map_err(|error| format!("run {id} has an unreadable record: {error}"))?;
        if records.archive(&id)?.is_some()
            || matches!(
                Ownership::from_records(&records.transfers(&id)?),
                Ownership::Transferred { .. }
            )
        {
            continue;
        }
        runs.push(run);
    }
    Ok(runs)
}

/// The run whose repository holds `cwd`: the innermost one, preferring
/// one without a delivery for its latest candidate. Archived and
/// transferred runs take no part.
fn active_run(records: &dyn Records, cwd: &Path) -> Result<Option<Run>> {
    let mut best: Option<Run> = None;
    for run in eligible_runs(records)? {
        if !cwd.starts_with(&run.repository) {
            continue;
        }
        let rank = |run: &Run| (run.repository.components().count(), !unmet::delivered(run));
        if best.as_ref().is_none_or(|best| rank(&run) >= rank(best)) {
            best = Some(run);
        }
    }
    Ok(best)
}

/// The shell command runs `git commit` or `git push` in any of its
/// pipeline or list segments.
fn commits_or_pushes(command: &str) -> bool {
    command
        .split([';', '&', '|', '\n', '(', ')', '`'])
        .any(|segment| {
            let mut words = segment
                .split_whitespace()
                .skip_while(|word| word.contains('=') && !word.starts_with('-'));
            if !words
                .next()
                .is_some_and(|word| word.rsplit('/').next() == Some("git"))
            {
                return false;
            }
            while let Some(word) = words.next() {
                match word {
                    "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" => {
                        words.next();
                    }
                    _ if word.starts_with('-') => {}
                    _ => return matches!(word, "commit" | "push"),
                }
            }
            false
        })
}

#[cfg(test)]
mod tests {
    use super::commits_or_pushes;

    #[test]
    fn git_commit_and_push_are_found_in_any_segment() {
        for command in [
            "git commit -m x",
            "git -C repo push origin main",
            "cargo test && git commit -am 'x'",
            "GIT_EDITOR=true /usr/bin/git -c core.x=y commit",
            "echo ok; git push",
        ] {
            assert!(commits_or_pushes(command), "{command}");
        }
        for command in [
            "git status",
            "git log --grep commit",
            "echo git commit",
            "gitk",
        ] {
            assert!(!commits_or_pushes(command), "{command}");
        }
    }
}
