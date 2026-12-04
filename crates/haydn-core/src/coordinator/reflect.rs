//! What reflection reads from the store (ADR 0088): a run's events, how its
//! criteria and checks came out, and what its kind left unmet. The pure
//! extraction is `crate::reflect`.

use std::collections::{BTreeMap, BTreeSet};

use super::ports::SessionRecord;
use super::*;
use crate::detect::{Event, Observation};
use crate::notes::Correction;
use crate::reflect::{Facts, Recorded};

/// The facts of `run_id`, with the corrections its notes hold and the
/// lessons other projects kept, which the caller read.
pub fn reflect_facts(
    context: RunContext<'_>,
    run_id: &str,
    notes: Vec<Correction>,
    elsewhere: BTreeSet<String>,
) -> Result<Facts> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let events = records
        .run_events(run_id)?
        .into_iter()
        .map(|record| Recorded {
            run_bound: record.run_id.as_deref() == Some(run_id),
            key: record.key,
            event: record.event,
        })
        .collect();
    let results: BTreeMap<_, _> = run
        .attempts
        .iter()
        .filter(|attempt| {
            attempt.disposition == AttemptState::Finished && attempt.receipt.is_some()
        })
        .map(|attempt| {
            (
                attempt.id.clone(),
                super::trail::check_result(&run, attempt),
            )
        })
        .collect();
    let shortfalls = super::kinds::shortfalls(&run, super::unmet::latest_subject(&run))
        .into_iter()
        .map(|(requirement, reason)| (requirement, reason.to_owned()))
        .collect();
    Ok(Facts {
        events,
        notes,
        criteria: super::observe::facts(&run, String::new())?.criteria,
        shortfalls,
        results,
        elsewhere,
    })
}

/// File that a correction note was written, under the run bound to
/// `directory`, or the checkout when none is. Nothing is filed, and no
/// store is made, when there is no store yet. Returns the run it belongs to.
pub fn record_correction(
    context: RunContext<'_>,
    directory: &Path,
    note: &str,
    repeats: &[String],
) -> Result<Option<String>> {
    if !context.store.exists() {
        return Ok(None);
    }
    let repo = context
        .repositories
        .open(directory)
        .ok()
        .map(|repository| repository.root().to_string_lossy().into_owned());
    let run = super::porcelain::current_run(context, directory, None).ok();
    let tx = context.store.begin()?;
    tx.save_session_event(&SessionRecord {
        key: format!(
            "correction:{}:{note}",
            run.as_deref().or(repo.as_deref()).unwrap_or_default()
        ),
        session: String::new(),
        run_id: run.clone(),
        event: Event {
            observation: Observation::Correction {
                note: note.to_owned(),
                repeats: repeats.to_vec(),
            },
            repo,
            tree: None,
            at_ms: context.clock.now_ms(),
        },
    })?;
    tx.commit()?;
    Ok(run)
}
