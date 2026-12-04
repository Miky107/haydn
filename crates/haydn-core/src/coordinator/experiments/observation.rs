//! Recording attempt observations, reconciling their effects, and
//! concluding an experiment.

use std::path::{Component, Path};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::validation::{text, texts};
use super::{
    ArmRole, ConclusionBasis, EffectState, Experiment, ExperimentArm, ExperimentAttempt,
    ExperimentAttemptState, ExperimentBoundary, ExperimentConclusion, ExperimentDecision,
    ExperimentEffect, ExperimentEffects, ExperimentObservation, ExperimentState, MAX_ITEMS,
    ObservedOutcome, StopReason, position,
};
use crate::Result;
use crate::coordinator::limits::Assessment;
use crate::coordinator::ports::{Clock, Transaction};
use crate::coordinator::response::{Disposition, Response, refuse, reject};
use crate::coordinator::{AttemptState, Run, record_run, validate_id};
use crate::limits::Governs;

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum EffectOutcome {
    Removed,
    /// Kept on purpose, for example as evidence.
    Retained {
        reason: String,
    },
    /// Cleanup failed; the effect still blocks the conclusion.
    CleanupFailed {
        reason: String,
    },
}

impl EffectState {
    fn unresolved(&self) -> bool {
        matches!(self, Self::Live | Self::CleanupFailed { .. })
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct AttemptRecord {
    pub run_id: String,
    pub experiment_id: String,
    pub attempt_id: String,
    pub decided_revision: String,
    /// Comparable, inside the grant, and not stopped by a deadline.
    pub qualifying: bool,
    pub comparable: bool,
    /// `not comparable: KEY FIELDS differ`, when the key is why.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_comparable: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stopped_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outside_grant: Vec<String>,
    /// Set when this observation stopped the experiment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<StopReason>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct EffectReconciliation {
    pub run_id: String,
    pub experiment_id: String,
    pub effect_id: String,
    pub decided_revision: String,
    pub state: EffectState,
}

pub(super) fn record(
    clock: &dyn Clock,
    tx: &dyn Transaction,
    run: &mut Run,
    experiment_id: &str,
    attempt_id: &str,
    observation: ExperimentObservation,
) -> Result<Response> {
    validate_id(experiment_id)?;
    validate_id(attempt_id)?;
    let Some(index) = position(run, experiment_id) else {
        return Ok(refuse(Disposition::Pending, "experiment does not exist"));
    };
    let experiment = &mut run.experiments[index];
    if experiment.state == ExperimentState::Concluded {
        return Ok(refuse(Disposition::Conflict, "the experiment is concluded"));
    }
    let Some(slot) = experiment
        .attempts
        .iter()
        .position(|attempt| attempt.id == attempt_id)
    else {
        return Ok(refuse(Disposition::Pending, "attempt does not exist"));
    };
    if experiment.attempts[slot].state != ExperimentAttemptState::Admitted {
        return Ok(refuse(
            Disposition::Conflict,
            "the attempt is already recorded",
        ));
    }
    if let Err(error) = validate_observation(experiment, &observation) {
        return Ok(reject(error.to_string()));
    }
    let now = clock.now_ms();
    let (stopped_by, clock_unresolved) = match experiment.assess(
        now,
        ExperimentBoundary::Record,
        Governs::RunningWork,
        Some(attempt_id),
    ) {
        Assessment::Open => (Vec::new(), false),
        Assessment::Expired { deadline_ids, .. } => (deadline_ids, false),
        Assessment::Unresolved => (Vec::new(), true),
    };
    let outside = outside_grant(&experiment.protocol.effects, &observation.writes);
    let arm = experiment.attempts[slot].arm.clone();
    let not_comparable = key_mismatch(experiment.protocol.key.as_ref(), observation.key.as_ref());
    let comparable = not_comparable.is_none()
        && same_conditions(
            experiment.expected_conditions(&arm),
            &observation.conditions,
        );
    experiment
        .effects
        .extend(observation.effects.iter().map(|effect| ExperimentEffect {
            id: effect.id.clone(),
            attempt_id: attempt_id.to_owned(),
            description: effect.description.clone(),
            state: EffectState::Live,
        }));
    let stop_condition_met = observation.stop_condition_met;
    let attempt = &mut experiment.attempts[slot];
    attempt.state = ExperimentAttemptState::Recorded;
    attempt.recorded_at_ms = Some(now);
    attempt.observation = Some(observation);
    attempt.comparable = Some(comparable);
    attempt.not_comparable = not_comparable.clone();
    attempt.stopped_by = stopped_by.clone();
    attempt.clock_unresolved = clock_unresolved;
    attempt.outside_grant = outside.clone();
    let qualifying = attempt.qualifying();
    let stop = (experiment.state == ExperimentState::Open)
        .then(|| {
            if !outside.is_empty() {
                Some(StopReason::OutsideGrant {
                    attempt_id: attempt_id.to_owned(),
                    writes: outside.clone(),
                })
            } else {
                stop_condition_met.then(|| StopReason::StopConditionMet {
                    attempt_id: attempt_id.to_owned(),
                })
            }
        })
        .flatten();
    if let Some(reason) = &stop {
        experiment.state = ExperimentState::Stopped;
        experiment.stop = Some(reason.clone());
    }
    record_run(tx, clock, run, "experiment_attempt_recorded")?;
    Ok(
        Disposition::ExperimentAttemptRecorded(Box::new(AttemptRecord {
            run_id: run.id.clone(),
            experiment_id: experiment_id.to_owned(),
            attempt_id: attempt_id.to_owned(),
            decided_revision: run.revision.to_string(),
            qualifying,
            comparable,
            not_comparable,
            stopped_by,
            outside_grant: outside,
            stop,
        }))
        .into(),
    )
}

pub(super) fn reconcile(
    clock: &dyn Clock,
    tx: &dyn Transaction,
    run: &mut Run,
    experiment_id: &str,
    effect_id: &str,
    outcome: EffectOutcome,
) -> Result<Response> {
    validate_id(experiment_id)?;
    validate_id(effect_id)?;
    let Some(index) = position(run, experiment_id) else {
        return Ok(refuse(Disposition::Pending, "experiment does not exist"));
    };
    let Some(effect) = run.experiments[index]
        .effects
        .iter_mut()
        .find(|effect| effect.id == effect_id)
    else {
        return Ok(refuse(Disposition::Pending, "effect does not exist"));
    };
    if !effect.state.unresolved() {
        return Ok(refuse(
            Disposition::Conflict,
            "the effect is already reconciled",
        ));
    }
    let state = match outcome {
        EffectOutcome::Removed => EffectState::Removed,
        EffectOutcome::Retained { reason } => EffectState::Retained { reason },
        EffectOutcome::CleanupFailed { reason } => EffectState::CleanupFailed { reason },
    };
    if let EffectState::Retained { reason } | EffectState::CleanupFailed { reason } = &state
        && let Err(error) = text("reason", reason)
    {
        return Ok(reject(error.to_string()));
    }
    effect.state = state.clone();
    record_run(tx, clock, run, "experiment_effect_reconciled")?;
    Ok(
        Disposition::ExperimentEffectReconciled(EffectReconciliation {
            run_id: run.id.clone(),
            experiment_id: experiment_id.to_owned(),
            effect_id: effect_id.to_owned(),
            decided_revision: run.revision.to_string(),
            state,
        })
        .into(),
    )
}

pub(super) fn conclude(
    clock: &dyn Clock,
    tx: &dyn Transaction,
    run: &mut Run,
    experiment_id: &str,
    conclusion: ExperimentConclusion,
) -> Result<Response> {
    validate_id(experiment_id)?;
    let Some(index) = position(run, experiment_id) else {
        return Ok(refuse(Disposition::Pending, "experiment does not exist"));
    };
    let experiment = &run.experiments[index];
    if experiment.state == ExperimentState::Concluded {
        return Ok(refuse(
            Disposition::Conflict,
            "the experiment is already concluded",
        ));
    }
    let live: Vec<&str> = experiment
        .effects
        .iter()
        .filter(|effect| effect.state.unresolved())
        .map(|effect| effect.id.as_str())
        .collect();
    if !live.is_empty() {
        return Ok(refuse(
            Disposition::Pending,
            format!(
                "reconcile the live effects before concluding: {}",
                live.join(", ")
            ),
        ));
    }
    if let Err(error) = validate_conclusion(run, experiment, &conclusion) {
        return Ok(reject(error.to_string()));
    }
    let experiment = &mut run.experiments[index];
    for attempt in &mut experiment.attempts {
        if attempt.state == ExperimentAttemptState::Admitted {
            attempt.state = ExperimentAttemptState::Abandoned;
        }
    }
    experiment.state = ExperimentState::Concluded;
    experiment.conclusion = Some(conclusion);
    record_run(tx, clock, run, "experiment_concluded")?;
    Ok(Disposition::ExperimentConcluded(ExperimentDecision {
        run_id: run.id.clone(),
        experiment_id: experiment_id.to_owned(),
        decided_revision: run.revision.to_string(),
    })
    .into())
}

impl Experiment {
    pub(super) fn arm(&self, id: &str) -> Option<&ExperimentArm> {
        self.protocol.arms.iter().find(|arm| arm.id == id)
    }

    fn expected_conditions(&self, arm: &str) -> &[String] {
        self.arm(arm)
            .and_then(|arm| arm.conditions.as_deref())
            .unwrap_or(&self.protocol.conditions)
    }
}

impl ExperimentAttempt {
    /// Whether the observation can support a comparison.
    pub(super) fn qualifying(&self) -> bool {
        self.state == ExperimentAttemptState::Recorded
            && self.comparable == Some(true)
            && self.stopped_by.is_empty()
            && !self.clock_unresolved
            && self.outside_grant.is_empty()
    }

    pub(super) fn outcome(&self) -> Option<ObservedOutcome> {
        self.observation
            .as_ref()
            .map(|observation| observation.outcome)
    }
}

/// The label for an observation whose key is not the protocol's, if it
/// declares one. An observation without a key never matches a declared one.
fn key_mismatch(
    expected: Option<&crate::comparability::Key>,
    observed: Option<&crate::comparability::Key>,
) -> Option<String> {
    let expected = expected?;
    let none = crate::comparability::Key::default();
    expected
        .compare(observed.unwrap_or(&none))
        .err()
        .map(|error| error.label())
}

fn same_conditions(expected: &[String], observed: &[String]) -> bool {
    let mut expected = expected.to_vec();
    let mut observed = observed.to_vec();
    expected.sort();
    expected.dedup();
    observed.sort();
    observed.dedup();
    expected == observed
}

fn outside_grant(effects: &ExperimentEffects, writes: &[String]) -> Vec<String> {
    writes
        .iter()
        .filter(|write| match effects {
            ExperimentEffects::Scratch { paths } => {
                let write = Path::new(write.as_str());
                write
                    .components()
                    .any(|component| component == Component::ParentDir)
                    || !paths.iter().any(|path| write.starts_with(path))
            }
            ExperimentEffects::ReadOnly | ExperimentEffects::Shared { .. } => true,
        })
        .cloned()
        .collect()
}

fn validate_observation(
    experiment: &Experiment,
    observation: &ExperimentObservation,
) -> Result<()> {
    text("observed", &observation.observed)?;
    texts("conditions", &observation.conditions)?;
    texts("writes", &observation.writes)?;
    texts("evidence", &observation.evidence)?;
    if observation.effects.len() > MAX_ITEMS
        || experiment.effects.len() + observation.effects.len() > MAX_ITEMS * MAX_ITEMS
    {
        return Err("effect count exceeds the limit".into());
    }
    for (index, effect) in observation.effects.iter().enumerate() {
        validate_id(&effect.id)?;
        text("effect description", &effect.description)?;
        if observation.effects[..index]
            .iter()
            .any(|other| other.id == effect.id)
            || experiment.effects.iter().any(|other| other.id == effect.id)
        {
            return Err(format!("duplicate effect id {}", effect.id).into());
        }
    }
    Ok(())
}

fn validate_conclusion(
    run: &Run,
    experiment: &Experiment,
    conclusion: &ExperimentConclusion,
) -> Result<()> {
    text("finding", &conclusion.finding)?;
    texts("assumptions", &conclusion.assumptions)?;
    texts("unresolved", &conclusion.unresolved)?;
    texts("pending_criteria", &conclusion.pending_criteria)?;
    if conclusion.basis.len() > MAX_ITEMS {
        return Err(format!("basis lists more than {MAX_ITEMS} items").into());
    }
    let mut supported = Vec::new();
    let mut checked = false;
    for basis in &conclusion.basis {
        match basis {
            ConclusionBasis::Attempt { attempt_id } => {
                let attempt = experiment
                    .attempts
                    .iter()
                    .find(|attempt| &attempt.id == attempt_id)
                    .filter(|attempt| attempt.state == ExperimentAttemptState::Recorded)
                    .ok_or(format!(
                        "basis attempt {attempt_id} is not a recorded attempt"
                    ))?;
                if attempt.qualifying() && attempt.outcome() == Some(ObservedOutcome::Satisfied) {
                    supported.push(attempt.arm.as_str());
                }
            }
            ConclusionBasis::Check { attempt_id } => {
                run.attempts
                    .iter()
                    .find(|attempt| &attempt.id == attempt_id)
                    .filter(|attempt| {
                        attempt.disposition == AttemptState::Finished
                            && attempt.input.is_none()
                            && experiment
                                .protocol
                                .reused_checks
                                .contains(&attempt.binding.id)
                    })
                    .ok_or(format!(
                        "basis check {attempt_id} is not a finished attempt of a reused check"
                    ))?;
                checked = true;
            }
        }
    }
    if let Some(preferred) = &conclusion.preferred_arm {
        match experiment.arm(preferred) {
            Some(arm) if arm.role == ArmRole::Alternative => {}
            _ => return Err("the preferred arm must be a declared alternative".into()),
        }
        if !checked && !supported.contains(&preferred.as_str()) {
            return Err(
                "the preferred arm needs a qualifying satisfied attempt or a reused check in the basis"
                    .into(),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn conditions_compare_as_sets() {
        assert!(same_conditions(
            &strings(&["a", "b"]),
            &strings(&["b", "a", "a"])
        ));
        assert!(!same_conditions(&strings(&["a"]), &strings(&["a", "b"])));
    }

    #[test]
    fn writes_must_stay_inside_the_scratch_grant() {
        let scratch = ExperimentEffects::Scratch {
            paths: strings(&["target/x"]),
        };
        let writes = strings(&["target/x/out", "target/x/../y", "target/xy", "src/a.rs"]);
        assert_eq!(
            outside_grant(&scratch, &writes),
            strings(&["target/x/../y", "target/xy", "src/a.rs"])
        );
        assert_eq!(
            outside_grant(&ExperimentEffects::ReadOnly, &strings(&["target/x/out"])),
            strings(&["target/x/out"])
        );
    }
}
