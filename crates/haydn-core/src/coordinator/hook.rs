//! `haydn hook`: the decision for one host hook event, read from the
//! active run's records alone. Without a store or an active run for the
//! session's directory, every event is allowed.

use std::path::Path;

use super::ports::RunnerOptions;
use super::status::{Actor, next_action};
use super::*;
use crate::transfer::Ownership;

/// A host hook event, reduced to what a decision needs.
pub enum HookEvent {
    /// The agent is about to stop; `active` when a stop hook already
    /// held it once in this turn.
    Stop { active: bool },
    /// A tool is about to write these absolute paths.
    Edit { paths: Vec<PathBuf> },
    /// A tool is about to run this shell command.
    Shell { command: String },
}

#[derive(Debug, PartialEq, Eq)]
pub enum HookVerdict {
    Allow,
    /// Hold the stop or deny the tool call, for this reason.
    Block(String),
}

pub fn hook(
    store: &dyn RunStore,
    runner: &dyn RunnerOptions,
    store_path: Option<&Path>,
    cwd: &Path,
    event: &HookEvent,
) -> Result<HookVerdict> {
    if !store.exists() {
        return Ok(HookVerdict::Allow);
    }
    let records = store.read()?;
    let Some(run) = active_run(records.as_ref(), cwd)? else {
        return Ok(HookVerdict::Allow);
    };
    if !run.hooks.enabled {
        return Ok(HookVerdict::Allow);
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
            let Some(command) = next
                .commands()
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
            let stdin = if command.stdin.is_some() {
                " with its request on stdin"
            } else {
                ""
            };
            HookVerdict::Block(format!(
                "haydn run {id} has unmet delivery gates: {}. Next action: `{}`{stdin}; `haydn status --run {id}` shows it in full.",
                unmet.join(", "),
                command.argv.join(" ")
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

/// The run whose repository holds `cwd`: the innermost one, preferring
/// one without a delivery for its latest candidate. Archived and
/// transferred runs take no part.
fn active_run(records: &dyn Records, cwd: &Path) -> Result<Option<Run>> {
    let mut best: Option<Run> = None;
    for (id, state) in records.runs()? {
        let run: Run = serde_json::from_str(&state)
            .map_err(|error| format!("run {id} has an unreadable record: {error}"))?;
        if !cwd.starts_with(&run.repository)
            || records.archive(&id)?.is_some()
            || matches!(
                Ownership::from_records(&records.transfers(&id)?),
                Ownership::Transferred { .. }
            )
        {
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
