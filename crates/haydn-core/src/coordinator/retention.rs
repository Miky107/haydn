//! Reclaim payloads and request records once retention has elapsed for every run holding them.
//!
//! A payload is held while any run referencing it is unarchived, including a run transferred
//! away, and for the run's retention after its archive. A payload no run references counts its
//! retention from publication. Expirations and retirements share one writer transaction; the
//! payload bytes are removed after it commits, so a removal that fails is retried by the next
//! prune.

use std::collections::BTreeMap;

use super::ports::{ArtifactStore, Clock, Records, RunStore};
use super::runs::request_run_id;
use super::{Run, load_run};
use crate::Result;
use crate::artifacts::{Expiration, PruneReport, RetentionPolicy, RetiredRequest, VERSION};

/// The ports pruning writes through.
#[derive(Clone, Copy)]
pub struct Pruning<'a> {
    pub store: &'a dyn RunStore,
    pub artifacts: &'a dyn ArtifactStore,
    pub clock: &'a dyn Clock,
}

/// The runner identities of the attempts of every run that is still open:
/// not archived and not cancelled. An image one of them names must stay.
pub fn open_runner_identities(store: &dyn RunStore) -> Result<Vec<String>> {
    if !store.exists() {
        return Ok(Vec::new());
    }
    let records = store.read()?;
    let mut identities = Vec::new();
    for (id, state) in records.runs()? {
        let run: Run = serde_json::from_str(&state)
            .map_err(|error| format!("run {id} has an unreadable record: {error}"))?;
        let ownership = crate::transfer::Ownership::from_records(&records.transfers(&id)?);
        let status = super::runs::RunStatus::of(&run, &ownership, records.archive(&id)?.is_some());
        if matches!(
            status,
            super::runs::RunStatus::Archived | super::runs::RunStatus::Cancelled
        ) {
            continue;
        }
        identities.extend(
            run.attempts
                .iter()
                .filter_map(|attempt| attempt.runner.clone()),
        );
    }
    Ok(identities)
}

pub fn prune_artifacts(ports: Pruning<'_>) -> Result<PruneReport> {
    let now = ports.clock.now_ms();
    let mut report = PruneReport {
        schema_version: VERSION,
        pruned_ms: now,
        expired: Vec::new(),
        retired_requests: Vec::new(),
    };
    if !ports.store.exists() {
        return Ok(report);
    }
    let tx = ports.store.begin()?;
    let mut deadlines = Deadlines::default();
    let mut reclaim = Vec::new();
    for record in tx.artifacts()? {
        if tx.expiration(&record.digest)?.is_some() {
            reclaim.push(record.digest);
            continue;
        }
        let mut due = Some(Due {
            at_ms: record
                .published_ms
                .saturating_add(RetentionPolicy::default().ms()),
            retention_ms: RetentionPolicy::default().ms(),
        });
        let references: Vec<_> = tx
            .artifact_references(&record.digest)?
            .into_iter()
            .filter(|reference| reference.run_id != crate::artifacts::OUTPUT_RUN)
            .collect();
        if !references.is_empty() {
            due = None;
            for reference in references {
                match deadlines.of(tx.as_ref(), &reference.run_id)? {
                    Some(run) if due.is_none_or(|due| run.at_ms > due.at_ms) => due = Some(run),
                    Some(_) => {}
                    None => {
                        due = None;
                        break;
                    }
                }
            }
        }
        let Some(due) = due.filter(|due| now >= due.at_ms) else {
            continue;
        };
        let expiration = Expiration {
            digest: record.digest.clone(),
            expired_ms: now,
            retention_ms: due.retention_ms,
        };
        tx.save_expiration(&expiration)?;
        reclaim.push(record.digest);
        report.expired.push(expiration);
    }
    for (request_id, payload, result) in tx.requests()? {
        let Some(run_id) = request_run_id(&payload, &result)? else {
            continue;
        };
        if !deadlines
            .of(tx.as_ref(), &run_id)?
            .is_some_and(|due| now >= due.at_ms)
        {
            continue;
        }
        let retired = RetiredRequest {
            request_id,
            run_id,
            retired_ms: now,
        };
        tx.retire_request(&retired)?;
        report.retired_requests.push(retired);
    }
    tx.commit()?;
    for digest in reclaim {
        ports.artifacts.remove(&digest)?;
    }
    Ok(report)
}

#[derive(Clone, Copy)]
struct Due {
    at_ms: u64,
    retention_ms: u64,
}

/// When each run's retention ends; none while the run is unarchived.
#[derive(Default)]
struct Deadlines(BTreeMap<String, Option<Due>>);

impl Deadlines {
    fn of(&mut self, records: &dyn Records, run_id: &str) -> Result<Option<Due>> {
        if let Some(due) = self.0.get(run_id) {
            return Ok(*due);
        }
        let due = match records.archive(run_id)? {
            None => None,
            Some(archive) => {
                let retention = load_run(records, run_id)?
                    .and_then(|run| run.retention)
                    .unwrap_or_default()
                    .ms();
                Some(Due {
                    at_ms: archive.archived_ms.saturating_add(retention),
                    retention_ms: retention,
                })
            }
        };
        self.0.insert(run_id.to_owned(), due);
        Ok(due)
    }
}
