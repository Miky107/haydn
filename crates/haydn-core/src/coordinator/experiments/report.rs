//! The typed report of a run's experiments and how their arms compare.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    ArmRole, Experiment, ExperimentAttempt, ExperimentAttemptState, ObservedOutcome, StopReason,
};
use crate::coordinator::Run;
use crate::coordinator::limits::{DeadlineState, Enforcement, SubjectStatus, Usage};
use crate::coordinator::ports::Clock;
use crate::limits::{Budget, Deadline, Governs, Kind};

/// What `haydn experiments` reports for one run.
#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ExperimentReport {
    pub schema_version: u32,
    pub run_id: String,
    pub revision: String,
    /// The reading the deadline states were computed from. It is not recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at_ms: Option<u64>,
    pub experiments: Vec<ExperimentStatus>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ExperimentStatus {
    #[serde(flatten)]
    pub experiment: Experiment,
    pub budgets: Vec<ExperimentBudget>,
    pub deadlines: Vec<ExperimentDeadline>,
    pub comparison: Comparison,
    pub integration: Integration,
    /// Present when the experiment is an arena of competing arms (ADR 0073).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arena: Option<super::arena::ArenaStatus>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ExperimentBudget {
    pub budget: Budget,
    pub enforcement: Enforcement,
    pub usage: Usage,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ExperimentDeadline {
    #[serde(flatten)]
    pub deadline: Deadline,
    pub measured_from: ExperimentStart,
    pub subjects: Vec<SubjectStatus>,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExperimentStart {
    ExperimentOpened,
    AttemptAdmitted,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Comparison {
    /// Every alternative has a recorded attempt under the protocol's conditions.
    pub comparable: bool,
    pub arms: Vec<ArmComparison>,
    pub control: ControlState,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ArmComparison {
    pub arm: String,
    pub role: ArmRole,
    pub status: ArmStatus,
    pub attempt_ids: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ArmStatus {
    NotObserved,
    Satisfies,
    Violates,
    /// Qualifying attempts disagree.
    Inconsistent,
    /// Only setup failures were observed.
    FeasibilityUnresolved,
    /// A limit stopped every observation.
    Stopped,
    Inconclusive,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ControlState {
    NotDeclared,
    NotExercised,
    /// A control produced a qualifying satisfied or violated observation.
    Exercised,
    SetupFailed,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Integration {
    /// Applying a prototype to the product follows ordinary approval, review and verification.
    PendingApproval,
}

pub(in crate::coordinator) fn report(run: &Run, clock: &dyn Clock) -> ExperimentReport {
    let observed_at_ms = run
        .experiments
        .iter()
        .any(|experiment| !experiment.protocol.deadlines.is_empty())
        .then(|| clock.now_ms());
    ExperimentReport {
        schema_version: 1,
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        observed_at_ms,
        experiments: run
            .experiments
            .iter()
            .map(|experiment| ExperimentStatus {
                budgets: experiment.budgets(),
                deadlines: experiment
                    .protocol
                    .deadlines
                    .iter()
                    .map(|deadline| experiment.deadline_status(deadline, observed_at_ms))
                    .collect(),
                comparison: experiment.comparison(),
                integration: Integration::PendingApproval,
                arena: super::arena_of(run, &experiment.id)
                    .map(|arena| super::arena::status(run, arena, experiment)),
                experiment: experiment.clone(),
            })
            .collect(),
    }
}

impl Experiment {
    fn budgets(&self) -> Vec<ExperimentBudget> {
        let outstanding = self
            .attempts
            .iter()
            .filter(|attempt| attempt.state == ExperimentAttemptState::Admitted)
            .count() as u64;
        let settled = self.attempts.len() as u64 - outstanding;
        self.protocol
            .budgets
            .iter()
            .map(|budget| {
                if !budget.unit.managed() {
                    return ExperimentBudget {
                        budget: budget.clone(),
                        enforcement: Enforcement::Pending,
                        usage: Usage::Unknown,
                    };
                }
                let used = settled + outstanding;
                ExperimentBudget {
                    budget: budget.clone(),
                    enforcement: match budget.kind {
                        Kind::Ceiling => Enforcement::Enforced,
                        Kind::Target => Enforcement::Advisory,
                    },
                    usage: Usage::Counted {
                        settled,
                        outstanding,
                        released: 0,
                        available: budget.limit.saturating_sub(used),
                        breached: used > budget.limit,
                    },
                }
            })
            .collect()
    }

    fn deadline_status(&self, deadline: &Deadline, now: Option<u64>) -> ExperimentDeadline {
        let (measured_from, subjects) = match deadline.governs {
            Governs::RunningWork => (
                ExperimentStart::AttemptAdmitted,
                self.attempts
                    .iter()
                    .filter(|attempt| {
                        attempt.state == ExperimentAttemptState::Admitted
                            || attempt.stopped_by.contains(&deadline.id)
                    })
                    .map(|attempt| Some(attempt.id.clone()))
                    .collect(),
            ),
            _ => (ExperimentStart::ExperimentOpened, vec![None]),
        };
        let subjects = subjects
            .into_iter()
            .map(|subject: Option<String>| {
                let expires_at_ms = self.expires_at(deadline, subject.as_deref());
                let recorded = match &subject {
                    Some(id) => self.attempts.iter().any(|attempt| {
                        &attempt.id == id && attempt.stopped_by.contains(&deadline.id)
                    }),
                    None => matches!(
                        &self.stop,
                        Some(StopReason::DeadlineExpired { deadline_ids, .. })
                            if deadline_ids.contains(&deadline.id)
                    ),
                };
                let state = match (expires_at_ms, now, self.latest_reading_ms) {
                    _ if recorded => DeadlineState::Expired,
                    (None, ..) => DeadlineState::NotStarted,
                    (_, Some(now), Some(latest)) if now < latest => DeadlineState::Unresolved,
                    (Some(expiry), Some(now), _) if now >= expiry => DeadlineState::Expired,
                    _ => DeadlineState::Open,
                };
                SubjectStatus {
                    subject,
                    expires_at_ms,
                    state,
                }
            })
            .collect();
        ExperimentDeadline {
            deadline: deadline.clone(),
            measured_from,
            subjects,
        }
    }

    fn comparison(&self) -> Comparison {
        let arms: Vec<ArmComparison> = self
            .protocol
            .arms
            .iter()
            .map(|arm| {
                let attempts: Vec<&ExperimentAttempt> = self
                    .attempts
                    .iter()
                    .filter(|attempt| {
                        attempt.arm == arm.id && attempt.state == ExperimentAttemptState::Recorded
                    })
                    .collect();
                ArmComparison {
                    arm: arm.id.clone(),
                    role: arm.role,
                    status: arm_status(&attempts),
                    attempt_ids: attempts.iter().map(|attempt| attempt.id.clone()).collect(),
                }
            })
            .collect();
        let comparable = self
            .protocol
            .arms
            .iter()
            .filter(|arm| arm.role == ArmRole::Alternative)
            .all(|arm| {
                self.attempts.iter().any(|attempt| {
                    attempt.arm == arm.id
                        && attempt.state == ExperimentAttemptState::Recorded
                        && attempt.comparable == Some(true)
                })
            });
        let controls: Vec<&ArmComparison> = arms
            .iter()
            .filter(|arm| arm.role == ArmRole::Control)
            .collect();
        let control = if controls.is_empty() {
            ControlState::NotDeclared
        } else if controls.iter().any(|arm| {
            matches!(
                arm.status,
                ArmStatus::Satisfies | ArmStatus::Violates | ArmStatus::Inconsistent
            )
        }) {
            ControlState::Exercised
        } else if controls
            .iter()
            .any(|arm| arm.status == ArmStatus::FeasibilityUnresolved)
        {
            ControlState::SetupFailed
        } else {
            ControlState::NotExercised
        };
        Comparison {
            comparable,
            arms,
            control,
        }
    }
}

fn arm_status(attempts: &[&ExperimentAttempt]) -> ArmStatus {
    let qualifying = |outcome| {
        attempts
            .iter()
            .any(|attempt| attempt.qualifying() && attempt.outcome() == Some(outcome))
    };
    let any = |outcome| {
        attempts
            .iter()
            .any(|attempt| attempt.outcome() == Some(outcome))
    };
    match (
        qualifying(ObservedOutcome::Satisfied),
        qualifying(ObservedOutcome::Violated),
    ) {
        (true, true) => ArmStatus::Inconsistent,
        (true, false) => ArmStatus::Satisfies,
        (false, true) => ArmStatus::Violates,
        _ if any(ObservedOutcome::SetupFailure) => ArmStatus::FeasibilityUnresolved,
        _ if any(ObservedOutcome::Stopped)
            || attempts
                .iter()
                .any(|attempt| !attempt.stopped_by.is_empty()) =>
        {
            ArmStatus::Stopped
        }
        _ if attempts.is_empty() => ArmStatus::NotObserved,
        _ => ArmStatus::Inconclusive,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coordinator::experiments::ExperimentObservation;

    fn attempt(outcome: ObservedOutcome, comparable: bool) -> ExperimentAttempt {
        ExperimentAttempt {
            id: "a".into(),
            arm: "arm".into(),
            admitted_at_ms: 0,
            state: ExperimentAttemptState::Recorded,
            recorded_at_ms: Some(1),
            observation: Some(ExperimentObservation {
                outcome,
                observed: "o".into(),
                conditions: Vec::new(),
                key: None,
                writes: Vec::new(),
                effects: Vec::new(),
                evidence: Vec::new(),
                stop_condition_met: false,
            }),
            comparable: Some(comparable),
            not_comparable: None,
            stopped_by: Vec::new(),
            clock_unresolved: false,
            outside_grant: Vec::new(),
        }
    }

    #[test]
    fn only_qualifying_attempts_decide_an_arm() {
        let satisfied = attempt(ObservedOutcome::Satisfied, true);
        let violated = attempt(ObservedOutcome::Violated, true);
        let elsewhere = attempt(ObservedOutcome::Violated, false);
        let setup = attempt(ObservedOutcome::SetupFailure, true);
        assert_eq!(arm_status(&[]), ArmStatus::NotObserved);
        assert_eq!(arm_status(&[&satisfied, &elsewhere]), ArmStatus::Satisfies);
        assert_eq!(
            arm_status(&[&satisfied, &violated]),
            ArmStatus::Inconsistent
        );
        assert_eq!(
            arm_status(&[&setup, &elsewhere]),
            ArmStatus::FeasibilityUnresolved
        );
        assert_eq!(arm_status(&[&elsewhere]), ArmStatus::Inconclusive);
    }
}
