//! Cleanup obligations: recorded when a launch claims an attempt, completed as
//! its resources become known, and discharged by the first path that removes
//! them, whether recovery after the attempt settles or the run's archive.

use std::path::Path;

use super::ports::{Clock, Executor, Records, RunStore, Transaction};
use crate::Result;
use crate::artifacts::{CleanupDisposition, CleanupObligation, CleanupPolicy, CleanupRecord};

/// Take on the attempt's cleanup before anything is allocated for it.
pub(super) fn record(
    tx: &dyn Transaction,
    clock: &dyn Clock,
    run_id: &str,
    attempt_id: &str,
    runtime: &str,
) -> Result<()> {
    tx.save_obligation(&CleanupObligation {
        run_id: run_id.to_owned(),
        attempt_id: attempt_id.to_owned(),
        runtime: runtime.to_owned(),
        owner: tx.store_id()?.ok_or("run store has no identity")?,
        policy: CleanupPolicy::RemoveOwned,
        resource: None,
        snapshot: None,
        recorded_ms: clock.now_ms(),
    })
}

/// Name a resource the obligation now covers. Attempts launched before obligations were
/// recorded have none to complete.
pub(super) fn learn(
    tx: &dyn Transaction,
    run_id: &str,
    attempt_id: &str,
    resource: Option<&str>,
    snapshot: Option<&Path>,
) -> Result<()> {
    let Some(mut obligation) = find(tx, run_id, attempt_id)? else {
        return Ok(());
    };
    if let Some(resource) = resource {
        obligation.resource = Some(resource.to_owned());
    }
    if let Some(snapshot) = snapshot {
        obligation.snapshot = Some(snapshot.to_string_lossy().into_owned());
    }
    tx.save_obligation(&obligation)
}

/// Remove the execution and its snapshot, and record the discharge. A failed removal leaves
/// the obligation open for archive to settle.
pub(super) fn discharge(
    store: &dyn RunStore,
    clock: &dyn Clock,
    executor: Executor<'_>,
    run_id: &str,
    attempt_id: &str,
    execution_id: &str,
    snapshot: &Path,
) {
    if executor.backend.remove(execution_id).is_err() {
        return;
    }
    discard(executor, snapshot);
    record_discharge(
        store,
        clock,
        run_id,
        attempt_id,
        execution_id,
        snapshot,
        CleanupDisposition::Removed,
    );
}

/// Discharge an attempt whose launch recorded no execution: remove what it left in the
/// runtime besides an execution, discard the snapshot the obligation learned, and record
/// that no execution was there to remove. A failed removal leaves the obligation open for
/// archive to settle.
pub(super) fn discharge_unrecorded(
    store: &dyn RunStore,
    clock: &dyn Clock,
    executor: Executor<'_>,
    run_id: &str,
    attempt_id: &str,
) {
    if executor.backend.release(attempt_id).is_err() {
        return;
    }
    let snapshot = store
        .read()
        .and_then(|records| snapshot_of(records.as_ref(), run_id, attempt_id))
        .unwrap_or_default();
    discard(executor, &snapshot);
    record_discharge(
        store,
        clock,
        run_id,
        attempt_id,
        "",
        &snapshot,
        CleanupDisposition::Absent,
    );
}

/// The snapshot directory the obligation learned; a stager is never asked to discard an unknown one.
pub(super) fn snapshot_of(
    records: &dyn Records,
    run_id: &str,
    attempt_id: &str,
) -> Result<std::path::PathBuf> {
    Ok(find(records, run_id, attempt_id)?
        .and_then(|obligation| obligation.snapshot)
        .map(std::path::PathBuf::from)
        .unwrap_or_default())
}

fn discard(executor: Executor<'_>, snapshot: &Path) {
    if !snapshot.as_os_str().is_empty() {
        executor.stager.discard(snapshot);
    }
}

fn record_discharge(
    store: &dyn RunStore,
    clock: &dyn Clock,
    run_id: &str,
    attempt_id: &str,
    resource: &str,
    snapshot: &Path,
    disposition: CleanupDisposition,
) {
    let record = || -> Result<()> {
        let tx = store.begin()?;
        let Some(obligation) = find(tx.as_ref(), run_id, attempt_id)? else {
            return Ok(());
        };
        if settled(tx.as_ref(), run_id, attempt_id)? {
            return Ok(());
        }
        tx.save_cleanup(&CleanupRecord {
            run_id: run_id.to_owned(),
            attempt_id: attempt_id.to_owned(),
            resource: resource.to_owned(),
            runtime: obligation.runtime,
            owner: obligation.owner,
            policy: CleanupPolicy::RemoveOwned,
            disposition,
            preserved: Vec::new(),
            snapshot: (!snapshot.as_os_str().is_empty())
                .then(|| snapshot.to_string_lossy().into_owned()),
            settled_ms: clock.now_ms(),
        })?;
        tx.commit()
    };
    // The resources are gone either way; an unrecorded discharge stays open and archive
    // settles it as absent.
    let _ = record();
}

/// The run's obligations that no cleanup record has discharged.
pub(super) fn undischarged(records: &dyn Records, run_id: &str) -> Result<Vec<CleanupObligation>> {
    let cleanups = records.cleanups(run_id)?;
    Ok(records
        .obligations(run_id)?
        .into_iter()
        .filter(|obligation| {
            !cleanups
                .iter()
                .any(|cleanup| cleanup.attempt_id == obligation.attempt_id)
        })
        .collect())
}

pub(super) fn settled(records: &dyn Records, run_id: &str, attempt_id: &str) -> Result<bool> {
    Ok(records
        .cleanups(run_id)?
        .iter()
        .any(|cleanup| cleanup.attempt_id == attempt_id))
}

fn find(
    records: &dyn Records,
    run_id: &str,
    attempt_id: &str,
) -> Result<Option<CleanupObligation>> {
    Ok(records
        .obligations(run_id)?
        .into_iter()
        .find(|obligation| obligation.attempt_id == attempt_id))
}
