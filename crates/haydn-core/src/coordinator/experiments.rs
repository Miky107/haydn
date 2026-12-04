//! Bounded design experiments (ADR 0049). The agent runs each attempt and
//! reports what it observed. Haydn admits attempts under the experiment's
//! grant, budgets and deadlines, keeps every observation, and compares them.

mod arena;
mod observation;
mod report;
mod validation;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::Run;
use super::limits::{Assessment, Boundary, Decision};
use super::ports::{Clock, RunContext, Transaction};
use super::request::Input;
use super::response::{Disposition, Response, refuse, reject};
use super::{record_run, validate_id};
use crate::Result;
use crate::limits::{Budget, Deadline, Governs, Kind, Limit, Unit};

pub(super) use arena::{Arena, arena_of, arm_admission, chose, packet, rubric_frozen_by};
pub use arena::{
    ArenaArmSpec, ArenaPacket, ArenaScore, ArenaSpec, ArenaStep, ArmRef, JudgeAttestation,
    JudgeSubmission, JudgmentCriterion, JudoFacts, JudoPackets, JudoSpec, PairwiseReturn,
};
pub(super) use arena::{judo_facts, judo_packets};
pub use observation::{AttemptRecord, EffectOutcome, EffectReconciliation};
pub use report::ExperimentReport;
pub(super) use report::report;

const MAX_TEXT: usize = 2_000;
const MAX_ITEMS: usize = 32;

/// What an experiment must settle and how, declared before any attempt.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExperimentProtocol {
    /// The design decision the experiment informs.
    pub decision: String,
    /// The unresolved claim the sources leave open.
    pub question: String,
    /// The observation that would distinguish the alternatives.
    pub distinguishing_observation: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub constraints: Vec<String>,
    /// The material conditions every alternative is observed under.
    pub conditions: Vec<String>,
    /// The key every observation's numbers must carry; an observation under
    /// another key is not comparable (ADR 0102).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<crate::comparability::Key>,
    pub arms: Vec<ExperimentArm>,
    pub effects: ExperimentEffects,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<String>,
    /// Verifiers of the run whose existing observations the experiment reuses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reused_checks: Vec<String>,
    /// Attempts ceilings refuse admission; other units are reported only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub budgets: Vec<Budget>,
    /// `new_launches` runs from the experiment's opening, `running_work` from each admission.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deadlines: Vec<Deadline>,
    pub stop_condition: String,
    /// How temporary effects are removed.
    pub cleanup: String,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExperimentArm {
    pub id: String,
    pub role: ArmRole,
    pub description: String,
    /// A control's own conditions, such as an unrestricted read. Alternatives use the protocol's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conditions: Option<Vec<String>>,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ArmRole {
    Alternative,
    /// Separates a real violation from a setup failure, a shared error or the method.
    Control,
}

/// The effects the experiment needs, within the task's grant.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExperimentEffects {
    /// Reads only. Any reported write is outside the grant.
    ReadOnly,
    /// Writes confined to these scratch locations.
    Scratch { paths: Vec<String> },
    /// Writes shared state the current grant does not cover. It is not admitted.
    Shared { description: String },
}

/// What the agent observed for one admitted attempt.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExperimentObservation {
    pub outcome: ObservedOutcome,
    pub observed: String,
    /// The material conditions the attempt ran under.
    pub conditions: Vec<String>,
    /// What the attempt's numbers were measured under, when the protocol
    /// declares a key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<crate::comparability::Key>,
    /// Paths the attempt wrote.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writes: Vec<String>,
    /// Temporary effects still live after the attempt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<EffectDeclaration>,
    /// References to retained evidence, such as logs or digests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stop_condition_met: bool,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ObservedOutcome {
    /// The arm met the design constraint.
    Satisfied,
    /// A measured breach of the design constraint.
    Violated,
    /// A dependency or fixture was unavailable; feasibility stays unresolved.
    SetupFailure,
    /// A time or work limit stopped the observation before it completed.
    Stopped,
    Inconclusive,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EffectDeclaration {
    pub id: String,
    pub description: String,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExperimentConclusion {
    /// What the observations establish about the choice.
    pub finding: String,
    /// An alternative the basis supports; the applicable authority still chooses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_arm: Option<String>,
    pub basis: Vec<ConclusionBasis>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unresolved: Vec<String>,
    /// Production-facing criteria the experiment's conditions do not establish.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_criteria: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConclusionBasis {
    /// A recorded attempt of this experiment.
    Attempt { attempt_id: String },
    /// A finished run attempt of a reused check.
    Check { attempt_id: String },
}

/// One experiment as the run records it.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Experiment {
    pub id: String,
    pub protocol: ExperimentProtocol,
    pub opened_at_ms: u64,
    pub state: ExperimentState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_admitted: Option<NotAdmitted>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<StopReason>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<ExperimentAttempt>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<ExperimentEffect>,
    /// Clock readings that decided a deadline, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub readings: Vec<Reading>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_reading_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<ExperimentConclusion>,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExperimentState {
    Open,
    NotAdmitted,
    /// A limit, the grant or the stop condition ended admission. Recording continues.
    Stopped,
    Concluded,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum NotAdmitted {
    /// The experiment needs shared effects outside the grant; the question stays open.
    SharedEffects { description: String },
    RunDeadlineExpired {
        deadline_ids: Vec<String>,
        observed_at_ms: u64,
    },
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum StopReason {
    BudgetExhausted {
        budget_id: String,
        limit: u64,
        used: u64,
    },
    DeadlineExpired {
        deadline_ids: Vec<String>,
        observed_at_ms: u64,
    },
    /// A `new_launches` deadline of the run expired.
    RunDeadlineExpired {
        deadline_ids: Vec<String>,
        observed_at_ms: u64,
    },
    OutsideGrant {
        attempt_id: String,
        writes: Vec<String>,
    },
    StopConditionMet {
        attempt_id: String,
    },
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct ExperimentAttempt {
    pub id: String,
    pub arm: String,
    pub admitted_at_ms: u64,
    pub state: ExperimentAttemptState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_at_ms: Option<u64>,
    /// Retained even when a limit stopped the attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation: Option<ExperimentObservation>,
    /// Whether the attempt ran under its arm's conditions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparable: Option<bool>,
    /// Why the attempt's key does not match the protocol's, as a label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_comparable: Option<String>,
    /// `running_work` deadlines that expired before the observation was recorded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stopped_by: Vec<String>,
    /// The reading was behind a recorded one, so the deadline is unresolved.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clock_unresolved: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outside_grant: Vec<String>,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExperimentAttemptState {
    Admitted,
    Recorded,
    /// Admitted and never recorded before the conclusion.
    Abandoned,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct ExperimentEffect {
    pub id: String,
    pub attempt_id: String,
    pub description: String,
    pub state: EffectState,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum EffectState {
    Live,
    Removed,
    Retained { reason: String },
    CleanupFailed { reason: String },
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Reading {
    pub at_ms: u64,
    pub boundary: ExperimentBoundary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(flatten)]
    pub decision: Decision,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExperimentBoundary {
    Admit,
    Record,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ExperimentDecision {
    pub run_id: String,
    pub experiment_id: String,
    pub decided_revision: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ExperimentRefusal {
    pub run_id: String,
    pub experiment_id: String,
    pub decided_revision: String,
    pub reason: NotAdmitted,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ExperimentStop {
    pub run_id: String,
    pub experiment_id: String,
    pub decided_revision: String,
    pub stop: StopReason,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct AttemptAdmission {
    pub run_id: String,
    pub experiment_id: String,
    pub attempt_id: String,
    pub decided_revision: String,
}

pub(super) fn submit(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    input: Input,
) -> Result<Response> {
    match input {
        Input::OpenExperiment { protocol } => open(context, tx, run, *protocol),
        Input::AdmitExperimentAttempt { .. } | Input::RecordExperimentAttempt { .. }
            if input_arena(run, &input) =>
        {
            Ok(refuse(
                Disposition::Conflict,
                "an arena takes an arm's attempt only through `haydn arena report`",
            ))
        }
        Input::OpenArena { spec } => arena::open(context, tx, run, *spec),
        Input::AddArenaCriterion {
            experiment_id,
            criterion,
        } => arena::add_criterion(context, tx, run, &experiment_id, criterion),
        Input::ReportArenaArm {
            experiment_id,
            arm,
            commit,
        } => arena::report_arm(context, tx, run, &experiment_id, &arm, &commit),
        Input::RecordArenaJudgment {
            experiment_id,
            judge,
            scores,
        } => arena::record_judgment(context, tx, run, &experiment_id, judge, scores),
        Input::DecideArena {
            experiment_id,
            arm,
            reason,
        } => arena::decide(context, tx, run, &experiment_id, &arm, reason),
        Input::RecordArenaPairwise {
            experiment_id,
            returned,
            standing,
        } => arena::record_pairwise(context, tx, run, &experiment_id, returned, standing),
        Input::AdmitExperimentAttempt { experiment_id, arm } => {
            admit(context, tx, run, &experiment_id, &arm)
        }
        Input::RecordExperimentAttempt {
            experiment_id,
            attempt_id,
            observation,
        } => observation::record(
            context.clock,
            tx,
            run,
            &experiment_id,
            &attempt_id,
            observation,
        ),
        Input::ReconcileExperimentEffect {
            experiment_id,
            effect_id,
            outcome,
        } => observation::reconcile(context.clock, tx, run, &experiment_id, &effect_id, outcome),
        Input::ConcludeExperiment {
            experiment_id,
            conclusion,
        } => observation::conclude(context.clock, tx, run, &experiment_id, conclusion),
        _ => Err("invalid experiment input".into()),
    }
}

/// Whether the input names an experiment that is an arena.
fn input_arena(run: &Run, input: &Input) -> bool {
    match input {
        Input::AdmitExperimentAttempt { experiment_id, .. }
        | Input::RecordExperimentAttempt { experiment_id, .. } => {
            arena_of(run, experiment_id).is_some()
        }
        _ => false,
    }
}

fn open(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    protocol: ExperimentProtocol,
) -> Result<Response> {
    if run.experiments.len() >= MAX_ITEMS {
        return Ok(reject("experiment count exceeds the limit"));
    }
    if let Err(error) = validation::validate_protocol(run, &protocol) {
        return Ok(reject(error.to_string()));
    }
    let not_admitted = match &protocol.effects {
        ExperimentEffects::Shared { description } => Some(NotAdmitted::SharedEffects {
            description: description.clone(),
        }),
        _ => match run.limits.assess(
            context.clock,
            Boundary::Experiment,
            Governs::NewLaunches,
            None,
        ) {
            Assessment::Open => None,
            Assessment::Expired {
                deadline_ids,
                at_ms,
            } => Some(NotAdmitted::RunDeadlineExpired {
                deadline_ids,
                observed_at_ms: at_ms,
            }),
            Assessment::Unresolved => return unresolved(context.clock, tx, run),
        },
    };
    let opened_at_ms = context.clock.now_ms();
    let experiment = Experiment {
        id: context.ids.new_id(),
        protocol,
        opened_at_ms,
        state: match not_admitted {
            Some(_) => ExperimentState::NotAdmitted,
            None => ExperimentState::Open,
        },
        not_admitted: not_admitted.clone(),
        stop: None,
        attempts: Vec::new(),
        effects: Vec::new(),
        readings: Vec::new(),
        latest_reading_ms: Some(opened_at_ms),
        conclusion: None,
    };
    let experiment_id = experiment.id.clone();
    run.experiments.push(experiment);
    Ok(match not_admitted {
        Some(reason) => {
            record_run(tx, context.clock, run, "experiment_not_admitted")?;
            Disposition::ExperimentNotAdmitted(ExperimentRefusal {
                run_id: run.id.clone(),
                experiment_id,
                decided_revision: run.revision.to_string(),
                reason,
            })
        }
        None => {
            record_run(tx, context.clock, run, "experiment_opened")?;
            Disposition::ExperimentOpened(ExperimentDecision {
                run_id: run.id.clone(),
                experiment_id,
                decided_revision: run.revision.to_string(),
            })
        }
    }
    .into())
}

fn admit(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    experiment_id: &str,
    arm: &str,
) -> Result<Response> {
    validate_id(experiment_id)?;
    let Some(index) = position(run, experiment_id) else {
        return Ok(refuse(Disposition::Pending, "experiment does not exist"));
    };
    let experiment = &run.experiments[index];
    if experiment.state != ExperimentState::Open {
        return Ok(refuse(
            Disposition::Conflict,
            "the experiment admits no further attempts",
        ));
    }
    if !experiment
        .protocol
        .arms
        .iter()
        .any(|declared| declared.id == arm)
    {
        return Ok(reject("the protocol declares no such arm"));
    }
    match run.limits.assess(
        context.clock,
        Boundary::Experiment,
        Governs::NewLaunches,
        None,
    ) {
        Assessment::Open => {}
        Assessment::Expired {
            deadline_ids,
            at_ms,
        } => {
            return stop(
                context.clock,
                tx,
                run,
                index,
                StopReason::RunDeadlineExpired {
                    deadline_ids,
                    observed_at_ms: at_ms,
                },
            );
        }
        Assessment::Unresolved => return unresolved(context.clock, tx, run),
    }
    let now = context.clock.now_ms();
    let experiment = &mut run.experiments[index];
    match experiment.assess(now, ExperimentBoundary::Admit, Governs::NewLaunches, None) {
        Assessment::Open => {}
        Assessment::Expired {
            deadline_ids,
            at_ms,
        } => {
            return stop(
                context.clock,
                tx,
                run,
                index,
                StopReason::DeadlineExpired {
                    deadline_ids,
                    observed_at_ms: at_ms,
                },
            );
        }
        Assessment::Unresolved => return unresolved(context.clock, tx, run),
    }
    if let Some(reason) = experiment.exhausted() {
        return stop(context.clock, tx, run, index, reason);
    }
    let attempt_id = context.ids.new_id();
    experiment.attempts.push(ExperimentAttempt {
        id: attempt_id.clone(),
        arm: arm.to_owned(),
        admitted_at_ms: now,
        state: ExperimentAttemptState::Admitted,
        recorded_at_ms: None,
        observation: None,
        comparable: None,
        not_comparable: None,
        stopped_by: Vec::new(),
        clock_unresolved: false,
        outside_grant: Vec::new(),
    });
    record_run(tx, context.clock, run, "experiment_attempt_admitted")?;
    Ok(Disposition::ExperimentAttemptAdmitted(AttemptAdmission {
        run_id: run.id.clone(),
        experiment_id: experiment_id.to_owned(),
        attempt_id,
        decided_revision: run.revision.to_string(),
    })
    .into())
}

fn stop(
    clock: &dyn Clock,
    tx: &dyn Transaction,
    run: &mut Run,
    index: usize,
    reason: StopReason,
) -> Result<Response> {
    let experiment = &mut run.experiments[index];
    experiment.state = ExperimentState::Stopped;
    experiment.stop = Some(reason.clone());
    let experiment_id = experiment.id.clone();
    record_run(tx, clock, run, "experiment_stopped")?;
    Ok(Disposition::ExperimentStopped(ExperimentStop {
        run_id: run.id.clone(),
        experiment_id,
        decided_revision: run.revision.to_string(),
        stop: reason,
    })
    .into())
}

fn unresolved(clock: &dyn Clock, tx: &dyn Transaction, run: &mut Run) -> Result<Response> {
    record_run(tx, clock, run, "clock_unresolved")?;
    Ok(refuse(
        Disposition::Pending,
        "the clock reading is behind a recorded reading; deadline eligibility is unresolved",
    ))
}

fn position(run: &Run, experiment_id: &str) -> Option<usize> {
    run.experiments
        .iter()
        .position(|experiment| experiment.id == experiment_id)
}

impl Experiment {
    /// Check the deadlines that govern `governs` against `at_ms`, recording the reading.
    fn assess(
        &mut self,
        at_ms: u64,
        boundary: ExperimentBoundary,
        governs: Governs,
        subject: Option<&str>,
    ) -> Assessment {
        if !self
            .protocol
            .deadlines
            .iter()
            .any(|deadline| deadline.governs == governs)
        {
            return Assessment::Open;
        }
        let decision = match self.latest_reading_ms {
            Some(latest) if at_ms < latest => Decision::ClockDiscontinuity {
                latest_reading_ms: latest,
            },
            _ => {
                self.latest_reading_ms = Some(at_ms);
                let deadline_ids: Vec<String> = self
                    .protocol
                    .deadlines
                    .iter()
                    .filter(|deadline| deadline.governs == governs)
                    .filter(|deadline| {
                        self.expires_at(deadline, subject)
                            .is_some_and(|expiry| at_ms >= expiry)
                    })
                    .map(|deadline| deadline.id.clone())
                    .collect();
                if deadline_ids.is_empty() {
                    Decision::Eligible
                } else {
                    Decision::Expired { deadline_ids }
                }
            }
        };
        self.readings.push(Reading {
            at_ms,
            boundary,
            subject: subject.map(str::to_owned),
            decision: decision.clone(),
        });
        match decision {
            Decision::Eligible => Assessment::Open,
            Decision::Expired { deadline_ids } => Assessment::Expired {
                deadline_ids,
                at_ms,
            },
            Decision::ClockDiscontinuity { .. } => Assessment::Unresolved,
        }
    }

    fn expires_at(&self, deadline: &Deadline, subject: Option<&str>) -> Option<u64> {
        let started = match deadline.governs {
            Governs::RunningWork => self
                .attempts
                .iter()
                .find(|attempt| Some(attempt.id.as_str()) == subject)
                .map(|attempt| attempt.admitted_at_ms),
            _ => Some(self.opened_at_ms),
        };
        match deadline.limit {
            Limit::Calendar { expires_at_ms } => Some(expires_at_ms),
            limit => started.map(|started| limit.expires_at(started)),
        }
    }

    /// The first attempts ceiling one more admission would exceed.
    fn exhausted(&self) -> Option<StopReason> {
        let used = self.attempts.len() as u64;
        self.protocol
            .budgets
            .iter()
            .filter(|budget| budget.unit == Unit::Attempts && budget.kind == Kind::Ceiling)
            .find(|budget| used.saturating_add(1) > budget.limit)
            .map(|budget| StopReason::BudgetExhausted {
                budget_id: budget.id.clone(),
                limit: budget.limit,
                used,
            })
    }
}
