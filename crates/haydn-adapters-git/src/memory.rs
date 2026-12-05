//! Memory state beside a project's home, and the join of what was served
//! with what git recorded after (ADR 0096). Everything here is read from
//! Haydn's own directories, never from a repository's files, and a log that
//! cannot be read is an empty log.

use haydn_adapters_system::pathfs;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use haydn_adapters_system::config;
use haydn_core::Result;
use haydn_core::memory::{self, Coverage, Later, Outcome, Policy, Served};
use haydn_core::notes;
use haydn_core::repository::RepositoryView;
use serde::Serialize;

use super::Repository;

/// The most the files here are read, so that a runaway log cannot stall a hook.
pub(crate) const READ_LIMIT: u64 = 4 << 20;
/// The most served events the outcome join reads.
const JOIN_EVENTS: usize = 500;
/// The most commits read for one locus path.
const JOIN_HISTORY: usize = 200;

/// Where this project's memory state lives: beside the project's home, not in
/// it, because the home is a Git repository and the served log, the bindings
/// and the session markers are not policy.
pub fn directory(view: &Repository) -> Result<PathBuf> {
    let home = view.home()?;
    let name = home
        .directory
        .file_name()
        .ok_or("the project's home has no name")?;
    Ok(config::data_dir()?.join("memory").join(name))
}

/// The project's notes text in its home.
pub fn notes_text(view: &Repository) -> Result<Option<String>> {
    view.home()?.read(haydn_core::home::NOTES_FILE)
}

pub fn read(file: &Path) -> String {
    let Ok(opened) = pathfs::open(file) else {
        return String::new();
    };
    let mut text = String::new();
    // A log that cannot be read is an empty log: reading never fails.
    let _ = opened.take(READ_LIMIT).read_to_string(&mut text);
    text
}

pub fn policy() -> Policy {
    config::load_default()
        .map(|config| config.memory)
        .unwrap_or_default()
}

#[derive(Serialize)]
pub struct NoteOutcome {
    pub note: String,
    pub served: usize,
    pub reinforced: usize,
    pub contradicted: usize,
    pub neutral: usize,
}

#[derive(Serialize)]
pub struct Outcomes {
    pub schema_version: u32,
    pub served_events: usize,
    pub notes: Vec<NoteOutcome>,
    pub reinforced_notes: Vec<String>,
    pub coverage: Coverage,
}

/// What each note served in this repository came to, from git alone:
/// reinforced when later commits touched its locus, contradicted when they
/// reverted what it endorsed or it was then quarantined, neutral otherwise.
pub fn outcomes(view: &Repository, now_ms: u64) -> Result<Outcomes> {
    let policy = policy();
    let text = notes_text(view)?;
    let judged = notes::judged(view, notes::CHECKOUT, text.as_deref(), now_ms, &policy)?;
    let log = directory(view)?.join("served.jsonl");
    let events: Vec<Served> = memory::read_log(&read(&log));
    let skip = events.len().saturating_sub(JOIN_EVENTS);
    let mut coverage = Coverage::new(vec![format!("{} served events", events.len())]);
    coverage.truncated = skip > 0;
    let mut by_note: BTreeMap<String, NoteOutcome> = BTreeMap::new();
    for event in &events[skip..] {
        let Some(note) = judged.iter().find(|note| note.id() == event.note) else {
            continue;
        };
        let served_at = memory::epoch_seconds(&event.at).unwrap_or(i64::MAX);
        let tip = event
            .branch
            .as_deref()
            .filter(|branch| view.tree(branch).is_ok())
            .unwrap_or(notes::CHECKOUT);
        let mut later: BTreeMap<String, Later> = BTreeMap::new();
        let mut endorsed = Vec::new();
        for path in note.reach() {
            let history = view
                .history(tip, path, None, JOIN_HISTORY)
                .unwrap_or_default();
            coverage.partial |= history.len() == JOIN_HISTORY;
            for commit in history {
                let when = memory::epoch_seconds(&commit.date).unwrap_or(0);
                if when > served_at {
                    later.entry(commit.id.clone()).or_insert_with(|| Later {
                        id: commit.id.clone(),
                        touched_locus: true,
                        reverts: memory::reverted_by(&commit.message),
                    });
                } else {
                    endorsed.push(commit.id);
                }
            }
        }
        let later: Vec<Later> = later.into_values().collect();
        let outcome = memory::join(&later, &endorsed, note.quarantined().is_some());
        let row = by_note
            .entry(event.note.clone())
            .or_insert_with(|| NoteOutcome {
                note: event.note.clone(),
                served: 0,
                reinforced: 0,
                contradicted: 0,
                neutral: 0,
            });
        row.served += 1;
        match outcome {
            Outcome::Reinforced => row.reinforced += 1,
            Outcome::Contradicted => row.contradicted += 1,
            Outcome::Neutral => row.neutral += 1,
        }
    }
    let notes: Vec<NoteOutcome> = by_note.into_values().collect();
    let found = notes.len();
    Ok(Outcomes {
        schema_version: 1,
        served_events: events.len(),
        reinforced_notes: notes
            .iter()
            .filter(|row| row.reinforced > 0 && row.contradicted == 0)
            .map(|row| row.note.clone())
            .collect(),
        notes,
        coverage: coverage.conclude(found),
    })
}
