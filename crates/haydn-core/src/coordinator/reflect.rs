//! What reflection reads from the store (ADR 0088): a run's events, how its
//! criteria and checks came out, and what its kind left unmet. The pure
//! extraction is `crate::reflect`.

use std::collections::{BTreeMap, BTreeSet};

use super::*;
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

