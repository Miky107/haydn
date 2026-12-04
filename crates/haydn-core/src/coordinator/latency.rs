//! Verifier tiers from the receipts a run holds (ADR 0102).

use super::export::History;
use super::*;
use crate::latency::{Classified, classify};
use std::collections::BTreeMap;

/// How long each settled receipt of each verifier took, in milliseconds,
/// from the run's recorded history: the first revision that shows the
/// attempt running to the first that shows its receipt.
fn durations(records: &dyn Records, run: &Run) -> Result<BTreeMap<String, Vec<u64>>> {
    let history = History::read(records, &run.id)?;
    let mut found: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for attempt in &run.attempts {
        let ran = attempt.receipt.as_ref().is_some_and(|receipt| {
            matches!(
                receipt.outcome,
                Outcome::CommandSucceeded | Outcome::CommandFailed
            )
        });
        if !ran || attempt.input.is_some() || attempt.probe {
            continue;
        }
        let id = attempt.id.as_str();
        let launched = history.attempt_time(id, |seen| {
            seen.disposition == AttemptState::Running || seen.receipt.is_some()
        });
        let settled = history.attempt_time(id, |seen| seen.receipt.is_some());
        if let Some((launched, settled)) = launched.zip(settled)
            && settled >= launched
        {
            found
                .entry(attempt.binding.id.clone())
                .or_default()
                .push(settled - launched);
        }
    }
    Ok(found)
}

/// Each of the run's verifiers with its tier, in declaration order.
pub(super) fn tiers(records: &dyn Records, run: &Run) -> Result<Vec<Classified>> {
    let measured = durations(records, run)?;
    Ok(run
        .bindings
        .iter()
        .filter(|binding| binding.stage == "verify")
        .map(|binding| {
            classify(
                &run.latency,
                &binding.id,
                measured.get(&binding.id).map_or(&[][..], Vec::as_slice),
            )
        })
        .collect())
}
