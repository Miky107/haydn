//! Performance comparisons of a run (ADR 0029). The protocol is recorded in
//! the run before any measurement; each measurement set is published to the
//! artifact store and indexed in the run, and every report reads the sets
//! back and checks them against their digests.

use super::ports::{ArtifactStore, RunContext};
use super::{load_run, record_run};
use crate::Result;
use crate::artifacts::{ArtifactRecord, ArtifactReference, Availability, LIMIT, Role, digest};
use crate::performance::{
    Comparison, ComparisonReport, Evidence, ExecutedBy, Limiter, Loaded, MeasurementSet, Protocol,
    Recording, assess,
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
    pub comparisons: Vec<ComparisonReport>,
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
    if let Some(measuring) = &protocol.measuring
        && !run.bindings.is_empty()
        && !run
            .bindings
            .iter()
            .any(|binding| binding.id == measuring.verifier)
    {
        return Err(format!(
            "the measuring verifier {} is not a verifier the run's policy declares",
            measuring.verifier
        )
        .into());
    }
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
        limiter: None,
    });
    record_run(tx.as_ref(), context.clock, &mut run, "performance_declared")?;
    tx.commit()?;
    Ok(recorded(&run, declared_ms, false))
}

/// Publish a set the agent measured and index it in its comparison. The
/// set is marked as the agent's: only `performance run` marks a set as
/// Haydn's.
pub fn record_measurement(
    context: RunContext<'_>,
    artifacts: &dyn ArtifactStore,
    run_id: &str,
    comparison: &str,
    set: MeasurementSet,
) -> Result<MeasurementRecorded> {
    if set.executed_by != ExecutedBy::Agent || set.execution.is_some() {
        return Err(
            "a published set is the agent's own measurement: it cannot claim to be run by Haydn; use `performance run`"
                .into(),
        );
    }
    publish(context, artifacts, run_id, comparison, set)
}

/// Publish a set Haydn ran, with the receipt of the attempt that ran it.
pub fn record_executed(
    context: RunContext<'_>,
    artifacts: &dyn ArtifactStore,
    run_id: &str,
    comparison: &str,
    set: MeasurementSet,
) -> Result<MeasurementRecorded> {
    if set.executed_by != ExecutedBy::Haydn || set.execution.is_none() {
        return Err("a set Haydn ran is marked as run by Haydn".into());
    }
    publish(context, artifacts, run_id, comparison, set)
}

fn publish(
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
        executed_by: set.executed_by,
        attempt_id: set
            .execution
            .as_ref()
            .map(|execution| execution.attempt_id.clone()),
        round: set.execution.map(|execution| execution.round),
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

/// What `performance run` reports.
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct PerformanceRun {
    pub schema_version: u32,
    pub run_id: String,
    pub comparison: String,
    /// The sets Haydn ran and recorded, in the order it ran them.
    pub executed: Vec<ExecutedSet>,
    /// Why the alternation ended before every turn ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stopped: Option<Stopped>,
    /// The comparison as reported after the runs, with its verdict.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<ComparisonReport>,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct ExecutedSet {
    pub round: u32,
    pub role: crate::performance::Role,
    pub measurement: String,
    pub attempt_id: String,
    /// The tree the verifier ran on.
    pub tree: String,
    /// The load per core exceeded the protocol's limit at the start or end.
    pub noisy: bool,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct Stopped {
    pub round: u32,
    pub role: crate::performance::Role,
    pub reason: String,
    /// What `check` reported for the run that stopped the alternation.
    pub check: serde_json::Value,
}

/// What `performance limiter` reports.
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct LimiterRecorded {
    schema_version: u32,
    run_id: String,
    revision: String,
    comparison: String,
    limiter: Limiter,
    /// The same limiter was already recorded; nothing changed.
    replayed: bool,
}

/// Record what limits the measured path, with the artifact of a separate
/// profiling run that shows it. Haydn checks that the evidence exists and
/// is not one of the comparison's measuring runs; the agent decides what
/// the limiter is.
pub fn record_limiter(
    context: RunContext<'_>,
    artifacts: &dyn ArtifactStore,
    run_id: &str,
    comparison: &str,
    limiter: Limiter,
) -> Result<LimiterRecorded> {
    existing(context)?;
    limiter.validate()?;
    let tx = context.store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("run does not exist")?;
    let index = run
        .performance
        .iter()
        .position(|found| found.protocol.id == comparison)
        .ok_or_else(|| format!("comparison {comparison} is not declared"))?;
    match &limiter.evidence {
        Evidence::Artifact { digest } => {
            if artifacts.get(digest, LIMIT)?.is_none() {
                return Err(format!("no stored artifact {digest} to point at").into());
            }
        }
        Evidence::Attempt { attempt_id } => {
            let attempt = run
                .attempts
                .iter()
                .find(|attempt| attempt.id == *attempt_id)
                .ok_or_else(|| format!("the run has no attempt {attempt_id}"))?;
            let found = &run.performance[index];
            let measuring = found
                .protocol
                .measuring
                .as_ref()
                .is_some_and(|measuring| measuring.verifier == attempt.binding.id)
                || found
                    .measurements
                    .iter()
                    .any(|recording| recording.attempt_id.as_deref() == Some(attempt_id));
            if measuring {
                return Err(
                    "the limiter's evidence is a profiling run apart from the measuring runs; this attempt measured the comparison"
                        .into(),
                );
            }
            if attempt.receipt.is_none() {
                return Err(format!("attempt {attempt_id} has no receipt to point at").into());
            }
        }
    }
    let replayed = run.performance[index].limiter.as_ref() == Some(&limiter);
    if !replayed {
        run.performance[index].limiter = Some(limiter.clone());
        record_run(tx.as_ref(), context.clock, &mut run, "performance_limiter")?;
        tx.commit()?;
    }
    Ok(LimiterRecorded {
        schema_version: 1,
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        comparison: comparison.to_owned(),
        limiter,
        replayed,
    })
}

/// What `performance run` needs before it measures.
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct MeasuringPlan {
    pub verifier: String,
    pub protocol: Protocol,
    /// The tree the baseline side runs on.
    pub baseline: String,
    /// The alternation round the next set takes; rounds continue across
    /// invocations so a baseline and a candidate set pair by round.
    pub next_round: u32,
}

/// The measuring verifier of a declared comparison, the baseline tree and
/// the next round.
pub fn measuring_plan(
    context: RunContext<'_>,
    run_id: &str,
    comparison: &str,
) -> Result<MeasuringPlan> {
    existing(context)?;
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?;
    let found = run
        .performance
        .iter()
        .find(|found| found.protocol.id == comparison)
        .ok_or_else(|| format!("comparison {comparison} is not declared"))?;
    let verifier = found
        .protocol
        .measuring
        .as_ref()
        .map(|measuring| measuring.verifier.clone())
        .ok_or("the protocol names no measuring verifier: add `measuring` to the protocol, or publish the sets with `performance record`")?;
    let rounds = found
        .measurements
        .iter()
        .filter_map(|recording| recording.round)
        .max()
        .unwrap_or(0);
    Ok(MeasuringPlan {
        verifier,
        protocol: found.protocol.clone(),
        baseline: run.baseline.clone(),
        next_round: rounds + 1,
    })
}

/// A finished measuring attempt: its output and where it ran.
pub struct MeasuredAttempt {
    pub attempt_id: String,
    pub subject: String,
    pub succeeded: bool,
    pub stdout: String,
    pub truncated: bool,
    pub runner: String,
    pub container: String,
}

/// What an attempt printed, read from its receipt.
pub fn measured_attempt(
    context: RunContext<'_>,
    run_id: &str,
    attempt_id: &str,
) -> Result<MeasuredAttempt> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?;
    let attempt = run
        .attempts
        .iter()
        .find(|attempt| attempt.id == attempt_id)
        .ok_or("no such attempt")?;
    let mut receipt = attempt
        .receipt
        .clone()
        .ok_or("the measuring attempt has no receipt")?;
    receipt.redact();
    let output = receipt.exit().and_then(|exit| exit.stdout.as_ref());
    Ok(MeasuredAttempt {
        attempt_id: attempt.id.clone(),
        subject: attempt.subject.clone(),
        succeeded: receipt.outcome == super::Outcome::CommandSucceeded,
        stdout: output.map(|output| output.text.clone()).unwrap_or_default(),
        truncated: output.is_some_and(|output| output.truncated),
        runner: attempt.runner.clone().unwrap_or_default(),
        container: attempt
            .execution
            .as_ref()
            .map(|execution| execution.execution_id.clone())
            .unwrap_or_default(),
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
