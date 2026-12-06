//! The run a session works, wherever its checkout is. A session whose agent
//! opens a run in another worktree (`haydn start --repo ../other`) stays in
//! the directory it began in, which binds no run, so its stops would be
//! judged by nothing. The hook records what the agent's own `haydn` commands
//! name, and the stop is held for the run it names last.
//!
//! Only words and records decide: the `--run` a `haydn` command carries, and
//! the `run_id` a `haydn start` printed. Nothing is inferred.

use super::ports::{Clock, RunStore, SessionRecord};
use super::shell::{commands, program};
use super::*;
use crate::detect::{Event, Observation};

/// The runs a shell command line and the output it printed name: the
/// `--run ID` (or `--run=ID`) of each `haydn` command in it, and, for a
/// `haydn start`, the `run_id` it printed. The output of any other command
/// names nothing.
pub(super) fn named_runs(command: &str, output: &str) -> Vec<String> {
    let mut named: Vec<String> = Vec::new();
    for words in commands(command)
        .iter()
        .filter(|words| program(words) == "haydn")
    {
        let words: Vec<&str> = words.iter().skip(1).map(String::as_str).collect();
        for (at, word) in words.iter().enumerate() {
            let id = match word.strip_prefix("--run=") {
                Some(id) => Some(id),
                None if *word == "--run" => words.get(at + 1).copied(),
                None => None,
            };
            named.extend(
                id.filter(|id| !id.is_empty() && !id.starts_with('-'))
                    .map(str::to_owned),
            );
        }
        if subcommand(&words) == Some("start") {
            named.extend(printed_run(output));
        }
    }
    named.dedup();
    named
}

/// The first word that is not one of the options every command takes.
fn subcommand<'a>(words: &[&'a str]) -> Option<&'a str> {
    let mut words = words.iter().copied();
    while let Some(word) = words.next() {
        match word {
            "--full" => {}
            "--if-revision" => {
                words.next();
            }
            option if option.starts_with("--if-revision=") => {}
            other => return Some(other),
        }
    }
    None
}

/// The value of the first `"run_id"` key in output that is JSON, or has some
/// before and after it, as a host wraps what a command printed.
fn printed_run(output: &str) -> Option<String> {
    let (_, after) = output.split_once("\"run_id\"")?;
    let after = after.trim_start().strip_prefix(':')?.trim_start();
    let value = after.strip_prefix('"')?;
    let end = value.find('"')?;
    Some(value[..end].to_owned())
}

/// Record that `session` follows each run its `haydn` command names, if the
/// store holds it. Naming a run again makes it the latest.
pub fn follow(
    store: &dyn RunStore,
    clock: &dyn Clock,
    session: &str,
    command: &str,
    output: &str,
) -> Result<()> {
    if !store.exists() {
        return Ok(());
    }
    let named = named_runs(command, output);
    if named.is_empty() {
        return Ok(());
    }
    let now = clock.now_ms();
    let tx = store.begin()?;
    for run in named {
        if tx.run_state(&run)?.is_none() {
            continue;
        }
        tx.replace_session_event(&SessionRecord {
            key: format!("follows:{run}"),
            session: session.to_owned(),
            run_id: Some(run.clone()),
            event: Event {
                observation: Observation::Follows { run },
                repo: None,
                tree: None,
                at_ms: now,
            },
        })?;
    }
    tx.commit()
}

/// The run `session` followed last that is still open and has not landed:
/// not archived, cancelled, transferred or delivered.
pub(super) fn followed(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    session: Option<&str>,
) -> Result<Option<Run>> {
    let Some(session) = session else {
        return Ok(None);
    };
    let mut follows: Vec<(u64, usize, String)> = records
        .session_events(Some(session), None, None)?
        .into_iter()
        .filter(|record| record.session == session)
        .enumerate()
        .filter_map(|(order, record)| match record.event.observation {
            Observation::Follows { run } => Some((record.event.at_ms, order, run)),
            _ => None,
        })
        .collect();
    if follows.is_empty() {
        return Ok(None);
    }
    follows.sort();
    let runs = super::hook::eligible_runs(records)?;
    let chosen = follows.into_iter().rev().find_map(|(_, _, id)| {
        let run = runs.iter().find(|run| run.id == id)?;
        let over = unmet::delivered(run)
            || run
                .checkout
                .as_ref()
                .is_some_and(|bound| super::hygiene::has_landed(repositories, bound));
        (!over).then_some(id)
    });
    Ok(chosen.and_then(|id| runs.into_iter().find(|run| run.id == id)))
}
