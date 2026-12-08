//! The guidance a run's record calls for (`triggers`): the conditions are
//! read from the run and its journal, and each is told once for the run, by
//! whichever agent-facing output comes first after it holds. A condition is
//! told when its key is first filed, so a repeat of `status`, `continue` or
//! a hook says nothing more.

use std::path::Path;

use super::observe;
use super::ports::{Clock, Records, RunStore, SessionRecord, Transaction};
use super::*;
use crate::detect::{Detector, EntryKind, Event, Observation};
use crate::triggers::{self, Condition, Facts};

/// The conditions the run's record shows, told or not.
fn observed(records: &dyn Records, run: &Run) -> Result<Vec<Condition>> {
    let events: Vec<Event> = records
        .run_events(&run.id)?
        .into_iter()
        .filter(|record| record.run_id.as_deref() == Some(run.id.as_str()))
        .map(|record| record.event)
        .collect();
    let criteria = observe::facts(run, String::new())?.criteria;
    let learned: Vec<u32> = events
        .iter()
        .filter_map(|event| match &event.observation {
            Observation::Journal { attached, .. } => attached.attempts,
            Observation::Hypothesis { attempts, .. } => *attempts,
            _ => None,
        })
        .collect();
    let scopes: Vec<Vec<String>> = super::criteria::open_ids(run)
        .iter()
        .filter_map(|id| super::criteria::check_of(run, id))
        .filter_map(|(verifier, _)| run.bindings.iter().find(|binding| binding.id == verifier))
        .map(|binding| binding.path_prefixes.clone())
        .collect();
    let generated: Vec<&Vec<String>> = run
        .bindings
        .iter()
        .filter_map(|binding| binding.regeneration.as_ref().map(|made| &made.outputs))
        .collect();
    let facts = Facts {
        criteria: &criteria,
        learned: &learned,
        target: events.iter().any(|event| {
            matches!(&event.observation,
                Observation::Journal { entry, tag: Some(tag), .. }
                    if *entry != EntryKind::Ruling && tag == "target")
        }),
        measure: !run.performance.is_empty(),
        scopes: &scopes,
        weakened: !run.weakenings.is_empty(),
        interface: events.iter().any(|event| match &event.observation {
            Observation::Edit { paths, .. } => paths.iter().any(|path| {
                generated
                    .iter()
                    .any(|outputs| crate::generated::under(path, outputs))
            }),
            _ => false,
        }),
    };
    Ok(triggers::observed(&facts))
}

/// The key a condition is told under for a run.
fn key(run: &str, condition: Condition) -> String {
    format!("trigger:{run}:{}", condition.row().id)
}

fn told(records: &dyn Records, run: &str, condition: Condition) -> Result<bool> {
    let key = key(run, condition);
    Ok(records
        .run_events(run)?
        .iter()
        .any(|record| record.key == key))
}

/// The conditions that hold and were not told yet.
pub(super) fn due(records: &dyn Records, run: &Run) -> Result<Vec<Condition>> {
    let mut due = Vec::new();
    for condition in observed(records, run)? {
        if !told(records, &run.id, condition)? {
            due.push(condition);
        }
    }
    Ok(due)
}

/// What a held stop carries: a hold says what is unmet and the next step, so
/// the guidance that coaches how to reason waits for an output that is not a
/// stop, and is not marked told here.
pub(super) fn due_at_stop(records: &dyn Records, run: &Run) -> Result<Vec<Condition>> {
    Ok(due(records, run)?
        .into_iter()
        .filter(|condition| *condition != Condition::NoNewFact)
        .collect())
}

/// Mark `condition` told for the run; false when it already was.
pub(super) fn mark(
    tx: &dyn Transaction,
    clock: &dyn Clock,
    run: &str,
    condition: Condition,
) -> Result<bool> {
    tx.save_session_event(&SessionRecord {
        key: key(run, condition),
        session: String::new(),
        run_id: Some(run.to_owned()),
        event: Event {
            observation: Observation::Decision {
                detector: Detector::Trigger,
                scope: condition.row().id.to_owned(),
            },
            repo: None,
            tree: None,
            at_ms: clock.now_ms(),
        },
    })
}

/// Tell what the run's record calls for and has not yet been told, and
/// remember it. The text is the guidance of each condition, in table order.
pub(super) fn tell(tx: &dyn Transaction, clock: &dyn Clock, run: &Run) -> Result<Vec<String>> {
    let mut said = Vec::new();
    for condition in due(tx, run)? {
        if mark(tx, clock, &run.id, condition)? {
            said.push(condition.row().guidance.to_owned());
        }
    }
    Ok(said)
}

/// `tell` for a run read from the store, in its own transaction. A store that
/// cannot be written says nothing, so a guidance is never told twice.
pub fn tell_run(store: &dyn RunStore, clock: &dyn Clock, run_id: &str) -> Vec<String> {
    let attempt = || -> Result<Vec<String>> {
        if !store.exists() {
            return Ok(Vec::new());
        }
        let tx = store.begin()?;
        let Some(run) = load_run(tx.as_ref(), run_id)? else {
            return Ok(Vec::new());
        };
        let said = tell(tx.as_ref(), clock, &run)?;
        tx.commit()?;
        Ok(said)
    };
    attempt().unwrap_or_default()
}

/// What the run bound to `cwd` is told after a command ran there, as one
/// note, or nothing.
pub fn note_for(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    cwd: &Path,
) -> Option<String> {
    if !store.exists() {
        return None;
    }
    let id = {
        let records = store.read().ok()?;
        super::hook::active_run(records.as_ref(), repositories, cwd)
            .ok()??
            .id
    };
    let said = tell_run(store, clock, &id);
    (!said.is_empty()).then(|| format!("Haydn: {}", said.join(" ")))
}
