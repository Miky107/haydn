//! The run a session works, wherever its checkout is. A session whose agent
//! opens a run in another worktree (`haydn start --repo ../other`) stays in
//! the directory it began in, which binds no run, so its stops would be
//! judged by nothing. The hook records what the agent's own `haydn` commands
//! name, and the stop is held for the run it names last.
//!
//! Only words and records decide: the `--run` a `haydn` command carries, and
//! the `run_id` a `haydn start` printed. Nothing is inferred.
//!
//! A followed run holds a stop only while the session still works it: once
//! its edits or its `haydn` commands are in another checkout, the follow is
//! context, not a hold, until the session names the run again.

use std::collections::BTreeSet;

use super::ports::{Clock, RunStore, SessionRecord, Transaction};
use super::shell::{commands, program};
use super::*;
use crate::detect::{Event, Observation};

/// Commands that only read a run. Looking a run up is not working it, so
/// they name no run to follow: a session that looks into another project's
/// run never has its stops held for that run.
const LOOKUPS: &[&str] = &[
    "status",
    "report",
    "runs",
    "history",
    "cases",
    "budget",
    "request",
    "artifact",
    "recall",
    "receipt",
    "evidence",
    "findings",
    "gates",
    "schema",
    "review-schema",
    "version",
    "glossary",
    "doctor",
];

/// The runs a shell command line and the output it printed name: the
/// `--run ID` (or `--run=ID`) of each `haydn` command in it that acts on a
/// run, and, for a `haydn start`, the `run_id` it printed. A lookup and the
/// output of any other command name nothing.
pub(super) fn named_runs(command: &str, output: &str) -> Vec<String> {
    let mut named: Vec<String> = Vec::new();
    for words in commands(command)
        .iter()
        .filter(|words| program(words) == "haydn")
    {
        let words: Vec<&str> = words.iter().skip(1).map(String::as_str).collect();
        if subcommand(&words).is_some_and(|name| LOOKUPS.contains(&name)) {
            continue;
        }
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
/// store holds it. Naming a run again makes it the latest. A `haydn` command
/// that names none records the checkout it ran in as where the session works.
pub fn follow(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    session: &str,
    cwd: &Path,
    command: &str,
    output: &str,
) -> Result<()> {
    if !store.exists() {
        return Ok(());
    }
    let named = named_runs(command, output);
    let at = if named.is_empty() {
        haydn_place(repositories, cwd, command)
    } else {
        None
    };
    if named.is_empty() && at.is_none() {
        return Ok(());
    }
    let now = clock.now_ms();
    let tx = store.begin()?;
    for run in named {
        if tx.run_state(&run)?.is_some() {
            file_follows(tx.as_ref(), session, run, now)?;
        }
    }
    if let Some(root) = at {
        file_worked(tx.as_ref(), session, root, now)?;
    }
    tx.commit()
}

/// Record that `session` edited `paths`: it works in the checkout of the
/// first one Haydn can place.
pub fn edited(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    session: &str,
    paths: &[PathBuf],
) -> Result<()> {
    if !store.exists() {
        return Ok(());
    }
    let Some(root) = paths.iter().find_map(|path| {
        super::guard::root_of(repositories, path.parent()?)
            .map(|root| root.to_string_lossy().into_owned())
    }) else {
        return Ok(());
    };
    let tx = store.begin()?;
    file_worked(tx.as_ref(), session, root, clock.now_ms())?;
    tx.commit()
}

/// Record that the user's turn names runs the store holds: the session works
/// them from here on.
pub fn turn(store: &dyn RunStore, clock: &dyn Clock, session: &str, text: &str) -> Result<()> {
    if !store.exists() {
        return Ok(());
    }
    let words: BTreeSet<&str> = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .collect();
    let named: Vec<String> = super::hook::eligible_runs(store.read()?.as_ref())?
        .into_iter()
        .filter(|run| words.contains(run.id.as_str()))
        .map(|run| run.id)
        .collect();
    if named.is_empty() {
        return Ok(());
    }
    let tx = store.begin()?;
    for id in named {
        file_follows(tx.as_ref(), session, id, clock.now_ms())?;
    }
    tx.commit()
}

fn file_follows(tx: &dyn Transaction, session: &str, run: String, at_ms: u64) -> Result<()> {
    tx.replace_session_event(&SessionRecord {
        key: format!("follows:{run}"),
        session: session.to_owned(),
        run_id: Some(run.clone()),
        event: Event {
            observation: Observation::Follows { run },
            repo: None,
            tree: None,
            at_ms,
        },
    })
}

fn file_worked(tx: &dyn Transaction, session: &str, root: String, at_ms: u64) -> Result<()> {
    tx.replace_session_event(&SessionRecord {
        key: "worked".to_owned(),
        session: session.to_owned(),
        run_id: None,
        event: Event {
            observation: Observation::Worked,
            repo: Some(root),
            tree: None,
            at_ms,
        },
    })
}

/// The checkout the first `haydn` command of `command` runs in: `cwd` moved by
/// the `cd` before it.
fn haydn_place(repositories: &dyn RepositoryProvider, cwd: &Path, command: &str) -> Option<String> {
    let mut moved: Vec<String> = Vec::new();
    for words in commands(command) {
        match program(&words) {
            "cd" | "pushd" => moved.push(words.get(1).cloned().unwrap_or_else(|| "~".to_owned())),
            "haydn" => {
                let mut scratch = super::guard::Scratch::of(repositories);
                scratch.literals = super::shell::literal_variables(command);
                let place = super::guard::acts_in(repositories, cwd, &moved, &scratch)?;
                return super::guard::root_of(repositories, &place)
                    .map(|root| root.to_string_lossy().into_owned());
            }
            _ => {}
        }
    }
    None
}

/// Whether work in the checkout `root` is work on `run`.
fn works(run: &Run, root: &str) -> bool {
    run.checkout
        .as_ref()
        .is_some_and(|bound| bound.path == Path::new(root))
        || run.repository == Path::new(root)
}

/// The run `session` followed last that is still open, has not landed (not
/// archived, cancelled, transferred or delivered) and is still the work in
/// hand: the session has not worked in another checkout since it named it.
pub(super) fn followed(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    session: Option<&str>,
) -> Result<Option<Run>> {
    let Some(session) = session else {
        return Ok(None);
    };
    let mut follows: Vec<(u64, usize, String)> = Vec::new();
    let mut worked: Option<(u64, String)> = None;
    for (order, record) in records
        .session_events(Some(session), None, None)?
        .into_iter()
        .filter(|record| record.session == session)
        .enumerate()
    {
        match record.event.observation {
            Observation::Follows { run } => follows.push((record.event.at_ms, order, run)),
            Observation::Worked => {
                if let Some(root) = record.event.repo
                    && worked
                        .as_ref()
                        .is_none_or(|(at, _)| record.event.at_ms >= *at)
                {
                    worked = Some((record.event.at_ms, root));
                }
            }
            _ => {}
        }
    }
    if follows.is_empty() {
        return Ok(None);
    }
    follows.sort();
    let runs = super::hook::eligible_runs(records)?;
    let chosen = follows.into_iter().rev().find_map(|(at, _, id)| {
        let run = runs.iter().find(|run| run.id == id)?;
        let over = unmet::delivered(run)
            || run
                .checkout
                .as_ref()
                .is_some_and(|bound| super::hygiene::has_landed(repositories, bound));
        let left = worked
            .as_ref()
            .is_some_and(|(since, root)| *since > at && !works(run, root));
        (!over && !left).then_some(id)
    });
    Ok(chosen.and_then(|id| runs.into_iter().find(|run| run.id == id)))
}
