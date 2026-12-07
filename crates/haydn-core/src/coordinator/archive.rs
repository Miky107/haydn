//! Archive a settled run and show its retained artifacts.
//!
//! Archival runs inside the store's writer transaction, so closing the run is
//! serialized with every launch and state change. Within it the core settles
//! each recorded execution through the container runtime, publishes the run
//! record and the attempts' retained outputs, and records the archive. From
//! the commit on, the store refuses every state change for the run.

use std::fmt::Write as _;
use std::path::Path;

use super::ports::{ArtifactStore, Clock, ContainerRuntime, Operator, RunStore, SnapshotStager};
use super::{AttemptState, load_run, obligations, record_run};
use crate::Result;
use crate::artifacts::{
    ArchiveRecord, ArchiveReport, ArtifactRecord, ArtifactReference, ArtifactView, Availability,
    CleanupDisposition, CleanupPolicy, CleanupRecord, LIMIT, PublishedArtifact, Role, VERSION,
    digest, validate_digest,
};
use crate::transfer::Ownership;

/// The ports archival writes through.
#[derive(Clone, Copy)]
pub struct Archival<'a> {
    pub store: &'a dyn RunStore,
    pub artifacts: &'a dyn ArtifactStore,
    pub clock: &'a dyn Clock,
    /// Required when the run holds an undischarged execution.
    pub runtime: Option<&'a dyn ContainerRuntime>,
    /// Discards the snapshots settled executions leave behind.
    pub stager: &'a dyn SnapshotStager,
}

struct Payload {
    role: Role,
    attempt_id: Option<String>,
    bytes: Vec<u8>,
    media_type: &'static str,
    producer: String,
    truncated: bool,
}

struct Owned<'a> {
    attempt_id: &'a str,
    runner: &'a str,
    /// The recorded execution; without one, any container labelled for the attempt is owned.
    execution_id: Option<String>,
    snapshot: Option<String>,
}

pub fn archive_run(
    ports: Archival<'_>,
    operator: &dyn Operator,
    run_id: &str,
) -> Result<ArchiveReport> {
    operator.require_available()?;
    let records = ports.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    refuse_closed(records.as_ref(), run_id)?;
    if let Some(attempt) = run.attempts.iter().find(|attempt| {
        matches!(
            attempt.disposition,
            AttemptState::Approved | AttemptState::Running | AttemptState::OutcomeUnknown
        )
    }) {
        return Err(format!(
            "attempt {} has not settled; launch and reconcile it before archiving",
            attempt.id
        )
        .into());
    }
    let open = obligations::undischarged(records.as_ref(), run_id)?;
    let mut owned = Vec::new();
    for attempt in &run.attempts {
        let obligation = open.iter().find(|open| open.attempt_id == attempt.id);
        if obligation.is_none() && obligations::settled(records.as_ref(), run_id, &attempt.id)? {
            continue;
        }
        let execution = attempt.execution.as_ref();
        if execution.is_none() && obligation.is_none() {
            continue;
        }
        owned.push(Owned {
            attempt_id: &attempt.id,
            runner: attempt.runner.as_deref().unwrap_or_default(),
            execution_id: execution
                .map(|execution| execution.execution_id.clone())
                .or_else(|| obligation.and_then(|open| open.resource.clone())),
            snapshot: execution
                .and_then(|execution| execution.snapshot.as_ref())
                .map(|snapshot| snapshot.to_string_lossy().into_owned())
                .or_else(|| obligation.and_then(|open| open.snapshot.clone())),
        });
    }
    let runtime = match ports.runtime {
        Some(runtime) => Some((runtime, runtime.identity())),
        None if owned.is_empty() => None,
        None => {
            return Err(
                "the run holds undischarged executions; name their container \
                        runtime with --container-client and --container-socket"
                    .into(),
            );
        }
    };
    if let Some((_, identity)) = &runtime {
        for item in &owned {
            let runner = item.runner;
            if runner != identity && !runner.starts_with(&format!("{identity}:")) {
                return Err(format!(
                    "attempt {} ran on {runner}; archive the run with that runtime",
                    item.attempt_id
                )
                .into());
            }
        }
    }
    let state = records.run_state(run_id)?.ok_or("unknown run")?;
    let payloads = payloads(&run.attempts, state)?;
    let mut presentation = format!(
        "Archive run {run_id} at revision {}?\n\
         The store keeps the run's history and refuses every further change to it.\n\
         Retained artifacts: {}",
        run.revision,
        payloads.len()
    );
    if let Some((_, identity)) = &runtime {
        write!(presentation, "\nContainer runtime: {identity}")?;
    }
    for item in &owned {
        match &item.execution_id {
            Some(execution_id) => write!(
                presentation,
                "\nRemove if still owned: execution {execution_id} of attempt {}",
                item.attempt_id
            )?,
            None => write!(
                presentation,
                "\nRemove if still owned: containers labelled for attempt {}",
                item.attempt_id
            )?,
        }
    }
    if !operator.confirm(&presentation, "archive")? {
        return Err("archive declined at the terminal; nothing was recorded".into());
    }
    drop(records);

    let tx = ports.store.begin()?;
    let mut current = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    refuse_closed(tx.as_ref(), run_id)?;
    if current.revision != run.revision {
        return Err("run changed before archive; nothing was recorded".into());
    }
    let owner = tx.store_id()?.ok_or("run store has no identity")?;
    let mut cleanups = Vec::new();
    if let Some((runtime, identity)) = &runtime {
        for item in &owned {
            let (resource, disposition, preserved) = settle(*runtime, item)?;
            if let Some(snapshot) = &item.snapshot {
                ports.stager.discard(Path::new(snapshot));
            }
            cleanups.push(CleanupRecord {
                run_id: run_id.to_owned(),
                attempt_id: item.attempt_id.to_owned(),
                resource,
                runtime: identity.clone(),
                owner: owner.clone(),
                policy: CleanupPolicy::RemoveOwned,
                disposition,
                preserved,
                snapshot: item.snapshot.clone(),
                settled_ms: ports.clock.now_ms(),
            });
        }
    }
    let published_ms = ports.clock.now_ms();
    let mut artifacts = Vec::new();
    for payload in payloads {
        let digest = digest(&payload.bytes);
        ports.artifacts.put(&digest, &payload.bytes)?;
        let record = ArtifactRecord {
            digest: digest.clone(),
            size: u64::try_from(payload.bytes.len())?,
            media_type: payload.media_type.to_owned(),
            producer: payload.producer,
            published_ms,
        };
        tx.save_artifact(
            &record,
            &ArtifactReference {
                run_id: run_id.to_owned(),
                role: payload.role,
                attempt_id: payload.attempt_id.clone(),
                preview_id: None,
                digest: digest.clone(),
            },
        )?;
        artifacts.push(PublishedArtifact {
            role: payload.role,
            attempt_id: payload.attempt_id,
            digest,
            size: record.size,
            media_type: record.media_type,
            truncated: payload.truncated,
        });
    }
    for cleanup in &cleanups {
        tx.save_cleanup(cleanup)?;
    }
    let cleanups = tx.cleanups(run_id)?;
    record_run(tx.as_ref(), ports.clock, &mut current, "archived")?;
    let archived_ms = ports.clock.now_ms();
    tx.save_archive(&ArchiveRecord {
        run_id: run_id.to_owned(),
        revision: u64::try_from(current.revision)?,
        archived_ms,
    })?;
    tx.commit()?;
    Ok(ArchiveReport {
        schema_version: VERSION,
        run_id: run_id.to_owned(),
        archived_revision: current.revision.to_string(),
        archived_ms,
        artifacts,
        cleanups,
    })
}

pub(super) fn refuse_closed(records: &dyn super::ports::Records, run_id: &str) -> Result<()> {
    if let Some(archive) = records.archive(run_id)? {
        return Err(format!("run {run_id} was archived at revision {}", archive.revision).into());
    }
    if let Ownership::Transferred { store_id, revision } =
        Ownership::from_records(&records.transfers(run_id)?)
    {
        return Err(format!(
            "run {run_id} was transferred to store {store_id} at revision {revision}; \
             archive it in that store"
        )
        .into());
    }
    Ok(())
}

/// The recorded state and every retained attempt output, each within the publication limit.
fn payloads(attempts: &[super::Attempt], state: String) -> Result<Vec<Payload>> {
    let mut payloads = vec![Payload {
        role: Role::RunRecord,
        attempt_id: None,
        bytes: state.into_bytes(),
        media_type: "application/json",
        producer: "haydn".into(),
        truncated: false,
    }];
    for attempt in attempts {
        let Some(exit) = attempt.receipt.as_ref().and_then(|receipt| receipt.exit()) else {
            continue;
        };
        for (role, output) in [(Role::Stdout, &exit.stdout), (Role::Stderr, &exit.stderr)] {
            if let Some(output) = output {
                payloads.push(Payload {
                    role,
                    attempt_id: Some(attempt.id.clone()),
                    bytes: output.text.clone().into_bytes(),
                    media_type: "text/plain; charset=utf-8",
                    producer: exit.source.clone(),
                    truncated: output.truncated,
                });
            }
        }
    }
    if let Some(payload) = payloads.iter().find(|payload| payload.bytes.len() > LIMIT) {
        return Err(format!(
            "{} artifact exceeds the {LIMIT}-byte publication limit; nothing was recorded",
            payload.role.as_str()
        )
        .into());
    }
    Ok(payloads)
}

/// Remove the recorded execution only by its exact identity and while its label still names the
/// attempt. Anything else under the attempt's name is a replacement and stays. Without a
/// recorded identity, the first container labelled for the attempt is the one it allocated.
fn settle(
    runtime: &dyn ContainerRuntime,
    owned: &Owned<'_>,
) -> Result<(String, CleanupDisposition, Vec<String>)> {
    let mut resource = owned.execution_id.clone().unwrap_or_default();
    let mut disposition = CleanupDisposition::Absent;
    let mut preserved = Vec::new();
    for container in runtime.named_for(owned.attempt_id)? {
        let labelled = container.attempt.as_deref() == Some(owned.attempt_id);
        let recorded = owned
            .execution_id
            .as_deref()
            .is_none_or(|id| id == container.id);
        if labelled && recorded && disposition == CleanupDisposition::Absent {
            runtime.remove(&container.id)?;
            resource = container.id;
            disposition = CleanupDisposition::Removed;
        } else {
            preserved.push(container.id);
        }
    }
    Ok((resource, disposition, preserved))
}

/// Deliver a catalogued payload after checking its bytes against the digest.
pub fn show_artifact(
    store: &dyn RunStore,
    artifacts: &dyn ArtifactStore,
    wanted: &str,
) -> Result<ArtifactView> {
    validate_digest(wanted)?;
    let unknown = || format!("artifact {wanted} is not catalogued in this store");
    if !store.exists() {
        return Err(unknown().into());
    }
    let records = store.read()?;
    let record = records.artifact(wanted)?.ok_or_else(unknown)?;
    let references = records.artifact_references(wanted)?;
    let expiration = records.expiration(wanted)?;
    drop(records);
    let expired_ms = expiration.as_ref().map(|expired| expired.expired_ms);
    let (availability, content) = match artifacts.get(wanted, LIMIT)? {
        None if expiration.is_some() => (Availability::Expired, None),
        None => (Availability::Missing, None),
        Some(bytes) if bytes.len() <= LIMIT && digest(&bytes) == wanted => {
            (Availability::Available, String::from_utf8(bytes).ok())
        }
        Some(_) => (Availability::Corrupt, None),
    };
    Ok(ArtifactView {
        schema_version: VERSION,
        record,
        availability,
        expired_ms,
        references,
        content,
    })
}
