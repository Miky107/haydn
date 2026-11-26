//! Performance comparisons of a run (ADR 0029). The protocol is recorded in
//! the run before any measurement; each measurement set is published to the
//! artifact store and indexed in the run, and every report reads the sets
//! back and checks them against their digests.

use super::ports::{ArtifactStore, RunContext};
use super::{load_run, record_run};
use crate::Result;
use crate::artifacts::{ArtifactRecord, ArtifactReference, Availability, LIMIT, Role, digest};
use crate::performance::{
    Comparison, ComparisonReport, Loaded, MeasurementSet, Protocol, Recording, assess,
};

/// What `performance protocol` reports.
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct ProtocolRecorded {
    schema_version: u32,
    run_id: String,
    revision: String,
    comparison: String,
    declared_ms: u64,
    /// The same protocol was already declared; nothing changed.
    replayed: bool,
}

/// What `performance record` reports.
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct MeasurementRecorded {
    schema_version: u32,
    run_id: String,
    revision: String,
    comparison: String,
    recording: Recording,
    /// The same set was already recorded; nothing changed.
    replayed: bool,
}

/// What `performance report` reports.
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct PerformanceReport {
    schema_version: u32,
    run_id: String,
    revision: String,
    comparisons: Vec<ComparisonReport>,
}

fn existing(context: RunContext<'_>) -> Result<()> {
    if context.store.exists() {
        Ok(())
    } else {
        Err("run store does not exist".into())
    }
}

/// Record a comparison's protocol before its measurements.
pub fn declare_protocol(
    context: RunContext<'_>,
    run_id: &str,
    protocol: Protocol,
) -> Result<ProtocolRecorded> {
    existing(context)?;
    protocol.validate()?;
    let tx = context.store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("run does not exist")?;
    let recorded = |run: &super::Run, declared_ms, replayed| ProtocolRecorded {
        schema_version: 1,
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        comparison: protocol.id.clone(),
        declared_ms,
        replayed,
    };
    if let Some(found) = run
        .performance
        .iter()
        .find(|comparison| comparison.protocol.id == protocol.id)
    {
        if found.protocol != protocol {
            return Err(format!(
                "comparison {} is declared with another protocol; declare a new comparison id",
                protocol.id
            )
            .into());
        }
        return Ok(recorded(&run, found.declared_ms, true));
    }
    let declared_ms = context.clock.now_ms();
    run.performance.push(Comparison {
        protocol: protocol.clone(),
        declared_ms,
        measurements: Vec::new(),
    });
    record_run(tx.as_ref(), context.clock, &mut run, "performance_declared")?;
    tx.commit()?;
    Ok(recorded(&run, declared_ms, false))
}

/// Publish one measurement set and index it in its comparison.
pub fn record_measurement(
    context: RunContext<'_>,
    artifacts: &dyn ArtifactStore,
    run_id: &str,
    comparison: &str,
    set: MeasurementSet,
) -> Result<MeasurementRecorded> {
    existing(context)?;
    let bytes = serde_json::to_vec(&set)?;
    if bytes.len() > LIMIT {
        return Err("the measurement set exceeds the artifact limit".into());
    }
    let digest = digest(&bytes);
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?;
    drop(records);
    let declared = |run: &super::Run| {
        run.performance
            .iter()
            .position(|found| found.protocol.id == comparison)
            .ok_or_else(|| format!("comparison {comparison} is not declared"))
    };
    let index = declared(&run)?;
    let found = &run.performance[index];
    set.validate(&found.protocol, &found.measurements)?;
    if let Some(recording) = found.measurements.iter().find(|r| r.id == set.id) {
        if recording.digest != digest {
            return Err(format!(
                "measurement {} is recorded with other data; record a new measurement id",
                set.id
            )
            .into());
        }
        return Ok(MeasurementRecorded {
            schema_version: 1,
            run_id: run.id.clone(),
            revision: run.revision.to_string(),
            comparison: comparison.to_owned(),
            recording: recording.clone(),
            replayed: true,
        });
    }
    artifacts.put(&digest, &bytes)?;
    let tx = context.store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("run does not exist")?;
    let index = declared(&run)?;
    // A concurrent writer may have recorded sets since the read above.
    set.validate(
        &run.performance[index].protocol,
        &run.performance[index].measurements,
    )?;
    if run.performance[index]
        .measurements
        .iter()
        .any(|r| r.id == set.id)
    {
        return Err(format!("measurement {} was recorded concurrently", set.id).into());
    }
    let recorded_ms = context.clock.now_ms();
    let size = u64::try_from(bytes.len())?;
    tx.save_artifact(
        &ArtifactRecord {
            digest: digest.clone(),
            size,
            media_type: "application/json".into(),
            producer: "haydn performance".into(),
            published_ms: recorded_ms,
        },
        &ArtifactReference {
            run_id: run.id.clone(),
            role: Role::Measurement,
            attempt_id: Some(format!("{comparison}.{}", set.id)),
            preview_id: None,
            digest: digest.clone(),
        },
    )?;
    let recording = Recording {
        id: set.id,
        variant: set.variant,
        role: set.role,
        phase: set.phase,
        digest,
        size,
        recorded_ms,
        tuned_on: set.tuned_on,
    };
    run.performance[index].measurements.push(recording.clone());
    record_run(tx.as_ref(), context.clock, &mut run, "performance_recorded")?;
    tx.commit()?;
    Ok(MeasurementRecorded {
        schema_version: 1,
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        comparison: comparison.to_owned(),
        recording,
        replayed: false,
    })
}

/// Assess the run's comparisons, or one of them, from their published sets.
pub fn performance_report(
    context: RunContext<'_>,
    artifacts: &dyn ArtifactStore,
    run_id: &str,
    comparison: Option<&str>,
) -> Result<PerformanceReport> {
    existing(context)?;
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?;
    drop(records);
    let selected: Vec<&Comparison> = run
        .performance
        .iter()
        .filter(|found| comparison.is_none_or(|id| found.protocol.id == id))
        .collect();
    if let Some(id) = comparison
        && selected.is_empty()
    {
        return Err(format!("comparison {id} is not declared").into());
    }
    let mut comparisons = Vec::new();
    for found in selected {
        let mut loaded = Vec::new();
        for recording in &found.measurements {
            let (availability, set) = load(artifacts, recording)?;
            loaded.push(Loaded {
                recording,
                availability,
                set,
            });
        }
        comparisons.push(assess(found, &loaded));
    }
    Ok(PerformanceReport {
        schema_version: 1,
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        comparisons,
    })
}

/// Read a published set back; bytes that do not match the digest or the
/// format count as corrupt.
fn load(
    artifacts: &dyn ArtifactStore,
    recording: &Recording,
) -> Result<(Availability, Option<MeasurementSet>)> {
    Ok(match artifacts.get(&recording.digest, LIMIT)? {
        None => (Availability::Missing, None),
        Some(bytes) if bytes.len() <= LIMIT && digest(&bytes) == recording.digest => {
            match serde_json::from_slice(&bytes) {
                Ok(set) => (Availability::Available, Some(set)),
                Err(_) => (Availability::Corrupt, None),
            }
        }
        Some(_) => (Availability::Corrupt, None),
    })
}
