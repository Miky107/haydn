//! Run budgets (ADR 0030) and deadlines (ADR 0045). Charges and clock readings
//! live in the run record, so admission and its charge commit together and a
//! replayed request reads the recorded decision instead of charging again.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::ports::{Clock, Transaction};
use super::response::{Disposition, Response, refuse, reject};
use super::{Attempt, AttemptState, Run, record_run};
use crate::Result;
use crate::limits::{
    Budget, Deadline, Governs, Kind, Start, Unit, validate_budgets, validate_deadlines,
};

#[derive(Default, Deserialize, Serialize)]
pub(super) struct RunLimits {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    budgets: Vec<Declared>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    charges: Vec<Charge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    deadlines: Vec<Deadline>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opened_at_ms: Option<u64>,
    /// The highest clock reading recorded. A lower reading leaves eligibility unresolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    latest_reading_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    starts: Vec<Started>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    observations: Vec<Observation>,
    /// Metered usage the agent or host reported, in arrival order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    reported: Vec<UsageReport>,
}

/// One metered usage report, charged to every budget in its unit that
/// covers its attempt's verifier.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct UsageReport {
    pub request_id: String,
    pub unit: Unit,
    pub amount: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Declared {
    pub source: Source,
    pub budget: Budget,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// Declared by the request that opened the run.
    Request,
    /// Declared by the repository policy the run was opened on.
    Policy,
}

#[derive(Clone, Deserialize, Serialize)]
struct Charge {
    budget_id: String,
    attempt_id: String,
    amount: u64,
}

#[derive(Clone, Deserialize, Serialize)]
struct Started {
    event: Start,
    subject: String,
    at_ms: u64,
}

/// One clock reading and the decision it supported.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Observation {
    pub at_ms: u64,
    pub boundary: Boundary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(flatten)]
    pub decision: Decision,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Boundary {
    Reserve,
    Launch,
    Start,
    Reconcile,
    CheckpointHeld,
    /// Opening a design experiment or admitting one of its attempts.
    Experiment,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum Decision {
    Eligible,
    Expired {
        deadline_ids: Vec<String>,
    },
    /// The reading was behind `latest_reading_ms`.
    ClockDiscontinuity {
        latest_reading_ms: u64,
    },
}

/// What a deadline check decided at one boundary.
pub(super) enum Assessment {
    /// No deadline governs the boundary, or none has expired.
    Open,
    Expired {
        deadline_ids: Vec<String>,
        at_ms: u64,
    },
    /// The clock cannot establish eligibility; the action stays pending.
    Unresolved,
}

/// A ceiling that refuses one more admission.
pub(super) struct Exhausted {
    pub budget_id: String,
    pub limit: u64,
    pub settled: u64,
    pub outstanding: u64,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChargeState {
    /// Admitted and not launched; released if the attempt can no longer start.
    Reserved,
    /// Launched and not settled; it counts until the attempt settles.
    Launched,
    Settled,
    Released,
}

impl RunLimits {
    pub fn open(
        clock: &dyn Clock,
        policy: Vec<Budget>,
        request: Vec<Budget>,
        deadlines: Vec<Deadline>,
    ) -> Result<Self> {
        let budgets: Vec<Declared> = policy
            .into_iter()
            .map(|budget| Declared {
                source: Source::Policy,
                budget,
            })
            .chain(request.into_iter().map(|budget| Declared {
                source: Source::Request,
                budget,
            }))
            .collect();
        validate_budgets(&budgets.iter().map(|d| d.budget.clone()).collect::<Vec<_>>())?;
        validate_deadlines(&deadlines)?;
        let opened_at_ms = (!deadlines.is_empty()).then(|| clock.now_ms());
        Ok(Self {
            budgets,
            deadlines,
            opened_at_ms,
            latest_reading_ms: opened_at_ms,
            ..Self::default()
        })
    }

    pub fn is_empty(&self) -> bool {
        self.budgets.is_empty() && self.deadlines.is_empty()
    }

    pub fn governs(&self, governs: Governs) -> bool {
        self.deadlines
            .iter()
            .any(|deadline| deadline.governs == governs)
    }

    /// Reserve one charge per applicable budget, or name the ceiling it
    /// would exceed. A waived budget gate still records the charges.
    pub fn admit(
        &mut self,
        attempts: &[Attempt],
        verifier: &str,
        attempt_id: &str,
        enforce: bool,
    ) -> std::result::Result<(), Exhausted> {
        if enforce {
            self.exhausted(attempts, verifier, 1).map_or(Ok(()), Err)?;
        }
        let charges: Vec<Charge> = self
            .applicable(verifier)
            .map(|declared| Charge {
                budget_id: declared.budget.id.clone(),
                attempt_id: attempt_id.to_owned(),
                amount: 1,
            })
            .collect();
        self.charges.extend(charges);
        Ok(())
    }

    /// The first enforced ceiling the counted usage plus `adding` exceeds,
    /// or a metered ceiling reported usage has reached.
    pub fn exhausted(
        &self,
        attempts: &[Attempt],
        verifier: &str,
        adding: u64,
    ) -> Option<Exhausted> {
        if let Some(held) = self.metered_held(Some(verifier)).into_iter().next() {
            return Some(held);
        }
        self.applicable(verifier)
            .filter(|declared| declared.budget.kind == Kind::Ceiling)
            .find_map(|declared| {
                let counted = self.counted(&declared.budget.id, attempts);
                let used = counted.settled + counted.outstanding;
                (used.saturating_add(adding) > declared.budget.limit).then(|| Exhausted {
                    budget_id: declared.budget.id.clone(),
                    limit: declared.budget.limit,
                    settled: counted.settled,
                    outstanding: counted.outstanding,
                })
            })
    }

    /// Record a metered usage report. A charge without a qualified bound
    /// cannot be refused, so it is recorded even past the ceiling.
    pub fn report_usage(&mut self, report: UsageReport) {
        self.reported.push(report);
    }

    /// Metered ceilings whose reported usage has reached the limit, so no
    /// new work fits. `None` takes only run-wide budgets; a verifier also
    /// takes its assignment budgets.
    pub fn metered_held(&self, verifier: Option<&str>) -> Vec<Exhausted> {
        self.budgets
            .iter()
            .filter(|declared| {
                !declared.budget.unit.managed()
                    && declared.budget.kind == Kind::Ceiling
                    && declared
                        .budget
                        .verifier
                        .as_deref()
                        .is_none_or(|id| Some(id) == verifier)
            })
            .filter_map(|declared| {
                let reported = self.reported_for(&declared.budget)?;
                (reported >= declared.budget.limit).then(|| Exhausted {
                    budget_id: declared.budget.id.clone(),
                    limit: declared.budget.limit,
                    settled: reported,
                    outstanding: 0,
                })
            })
            .collect()
    }

    /// The reported usage a metered budget covers, or `None` before any report.
    fn reported_for(&self, budget: &Budget) -> Option<u64> {
        let mut covered = self
            .reported
            .iter()
            .filter(|report| covers(budget, report))
            .peekable();
        covered.peek()?;
        Some(covered.fold(0u64, |sum, report| sum.saturating_add(report.amount)))
    }

    fn applicable(&self, verifier: &str) -> impl Iterator<Item = &Declared> {
        self.budgets.iter().filter(move |declared| {
            declared.budget.unit.managed()
                && declared
                    .budget
                    .verifier
                    .as_deref()
                    .is_none_or(|id| id == verifier)
        })
    }

    fn counted(&self, budget_id: &str, attempts: &[Attempt]) -> Counted {
        let mut counted = Counted::default();
        for charge in self.charges.iter().filter(|c| c.budget_id == budget_id) {
            let slot = match charge_state(attempts, &charge.attempt_id) {
                ChargeState::Settled => &mut counted.settled,
                ChargeState::Reserved | ChargeState::Launched => &mut counted.outstanding,
                ChargeState::Released => &mut counted.released,
            };
            *slot = slot.saturating_add(charge.amount);
        }
        counted
    }

    /// Record when an event an elapsed deadline measures from happened.
    pub fn mark_start(&mut self, clock: &dyn Clock, event: Start, subject: &str) {
        if !self
            .deadlines
            .iter()
            .any(|deadline| deadline.governs.starts_at() == event)
            || self.started(event, subject)
        {
            return;
        }
        let at_ms = clock.now_ms();
        self.latest_reading_ms = self.latest_reading_ms.max(Some(at_ms));
        self.starts.push(Started {
            event,
            subject: subject.to_owned(),
            at_ms,
        });
    }

    /// Check the deadlines that govern `governs` for `subject`, recording the reading and decision.
    pub fn assess(
        &mut self,
        clock: &dyn Clock,
        boundary: Boundary,
        governs: Governs,
        subject: Option<&str>,
    ) -> Assessment {
        if !self.governs(governs) {
            return Assessment::Open;
        }
        let at_ms = clock.now_ms();
        let recorded = self.recorded_expiries(governs, subject);
        let decision = match self.latest_reading_ms {
            Some(latest) if at_ms < latest => Decision::ClockDiscontinuity {
                latest_reading_ms: latest,
            },
            _ => {
                self.latest_reading_ms = Some(at_ms);
                let mut expired = recorded.clone();
                for deadline in self.deadlines.iter().filter(|d| d.governs == governs) {
                    if !expired.contains(&deadline.id)
                        && self
                            .expires_at(deadline, subject)
                            .is_some_and(|expiry| at_ms >= expiry)
                    {
                        expired.push(deadline.id.clone());
                    }
                }
                if expired.is_empty() {
                    Decision::Eligible
                } else {
                    Decision::Expired {
                        deadline_ids: expired,
                    }
                }
            }
        };
        self.observations.push(Observation {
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
            // A recorded expiry stands: a reversed clock cannot restore the grant.
            Decision::ClockDiscontinuity { .. } if !recorded.is_empty() => Assessment::Expired {
                deadline_ids: recorded,
                at_ms,
            },
            Decision::ClockDiscontinuity { .. } => Assessment::Unresolved,
        }
    }

    fn recorded_expiries(&self, governs: Governs, subject: Option<&str>) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        for observation in &self.observations {
            if let Decision::Expired { deadline_ids } = &observation.decision
                && observation.subject.as_deref() == subject
            {
                for id in deadline_ids {
                    if !ids.contains(id)
                        && self
                            .deadlines
                            .iter()
                            .any(|deadline| &deadline.id == id && deadline.governs == governs)
                    {
                        ids.push(id.clone());
                    }
                }
            }
        }
        ids
    }

    fn expires_at(&self, deadline: &Deadline, subject: Option<&str>) -> Option<u64> {
        let started = match deadline.governs.starts_at() {
            Start::RunOpened => self.opened_at_ms,
            event => self
                .starts
                .iter()
                .find(|start| start.event == event && Some(start.subject.as_str()) == subject)
                .map(|start| start.at_ms),
        };
        match deadline.limit {
            crate::limits::Limit::Calendar { expires_at_ms } => Some(expires_at_ms),
            limit => started.map(|started| limit.expires_at(started)),
        }
    }

    /// The run's clock as the agent is shown it: seconds since the run
    /// opened, and seconds from then to its earliest `new_launches` deadline.
    /// `None` when the run declares no such deadline.
    pub(super) fn clock(&self, now_ms: u64) -> Option<(u64, u64)> {
        let opened = self.opened_at_ms?;
        let expires = self
            .deadlines
            .iter()
            .filter(|deadline| deadline.governs == Governs::NewLaunches)
            .filter_map(|deadline| self.expires_at(deadline, None))
            .min()?;
        Some((
            now_ms.saturating_sub(opened) / 1000,
            expires.saturating_sub(opened) / 1000,
        ))
    }

    fn started(&self, event: Start, subject: &str) -> bool {
        self.starts
            .iter()
            .any(|start| start.event == event && start.subject == subject)
    }
}

fn covers(budget: &Budget, report: &UsageReport) -> bool {
    report.unit == budget.unit
        && budget
            .verifier
            .as_ref()
            .is_none_or(|id| report.verifier.as_ref() == Some(id))
}

/// Record a metered usage report against the run's budgets. The request id
/// makes it idempotent: a replay reads the recorded response.
pub(super) fn report_usage(
    clock: &dyn Clock,
    tx: &dyn Transaction,
    run: &mut Run,
    request_id: &str,
    unit: Unit,
    amount: u64,
    attempt_id: Option<String>,
) -> Result<Response> {
    if unit.managed() {
        return Ok(reject("the coordinator counts attempts itself"));
    }
    if amount == 0 {
        return Ok(reject("a usage report charges at least one unit"));
    }
    let verifier = match &attempt_id {
        None => None,
        Some(id) => match run.attempts.iter().find(|attempt| &attempt.id == id) {
            Some(attempt) => Some(attempt.binding.id.clone()),
            None => return Ok(refuse(Disposition::Pending, "attempt does not exist")),
        },
    };
    run.limits.report_usage(UsageReport {
        request_id: request_id.to_owned(),
        unit,
        amount,
        attempt_id: attempt_id.clone(),
        verifier: verifier.clone(),
    });
    record_run(tx, clock, run, "usage_reported")?;
    Ok(Disposition::UsageRecorded {
        run_id: run.id.clone(),
        attempt_id,
        decided_revision: run.revision.to_string(),
        held_budget_ids: run
            .limits
            .metered_held(verifier.as_deref())
            .into_iter()
            .map(|held| held.budget_id)
            .collect(),
    }
    .into())
}

#[derive(Default)]
struct Counted {
    settled: u64,
    outstanding: u64,
    released: u64,
}

fn charge_state(attempts: &[Attempt], attempt_id: &str) -> ChargeState {
    match attempts
        .iter()
        .find(|attempt| attempt.id == attempt_id)
        .map(|attempt| attempt.disposition)
    {
        Some(AttemptState::Reserved | AttemptState::Approved) => ChargeState::Reserved,
        Some(AttemptState::Running | AttemptState::OutcomeUnknown) => ChargeState::Launched,
        Some(AttemptState::Finished) => ChargeState::Settled,
        // An unknown attempt keeps its charge until its outcome is established.
        Some(AttemptState::Retired) => ChargeState::Released,
        None => ChargeState::Launched,
    }
}

/// What `haydn budget` reports for one run.
#[derive(Deserialize, Serialize, JsonSchema)]
pub struct BudgetReport {
    pub schema_version: u32,
    pub run_id: String,
    pub revision: String,
    /// The reading the deadline states were computed from. It is not recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at_ms: Option<u64>,
    pub budgets: Vec<BudgetStatus>,
    pub deadlines: Vec<DeadlineStatus>,
    /// Recorded clock readings and the decisions they supported, oldest first.
    pub observations: Vec<Observation>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct BudgetStatus {
    #[serde(flatten)]
    pub declared: Declared,
    pub enforcement: Enforcement,
    pub usage: Usage,
    pub charges: Vec<ChargeStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reports: Vec<UsageReport>,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Enforcement {
    /// Admission refuses work that would exceed the limit.
    Enforced,
    /// A target: usage is reported without refusing work.
    Advisory,
    /// The unit has no qualified per-admission bound; nothing is charged or refused.
    Pending,
    /// New work holds once reported usage reaches the ceiling. A launch's
    /// charge is not bounded, so reported usage can pass it.
    Reported,
    /// Readings are recorded at the boundary, but haydn cannot act on expiry there.
    Observed,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Usage {
    Counted {
        settled: u64,
        outstanding: u64,
        released: u64,
        available: u64,
        breached: bool,
    },
    /// Usage in a metered unit the host does not observe.
    Unknown,
    /// The sum of the usage reports this budget covers.
    Reported {
        reported: u64,
        available: u64,
        breached: bool,
    },
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ChargeStatus {
    pub attempt_id: String,
    pub amount: u64,
    pub state: ChargeState,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct DeadlineStatus {
    #[serde(flatten)]
    pub deadline: Deadline,
    pub measured_from: Start,
    pub enforcement: Enforcement,
    pub subjects: Vec<SubjectStatus>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct SubjectStatus {
    /// The attempt or checkpoint; absent for the run itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    pub state: DeadlineState,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeadlineState {
    Open,
    /// An expiry is recorded, or the reading is at or past the expiry.
    Expired,
    /// The elapsed limit's starting event has not been recorded.
    NotStarted,
    /// The reading is behind a recorded reading.
    Unresolved,
}

impl RunLimits {
    pub(super) fn report(
        &self,
        run_id: &str,
        revision: i64,
        attempts: &[Attempt],
        clock: &dyn Clock,
    ) -> BudgetReport {
        let budgets = self
            .budgets
            .iter()
            .map(|declared| {
                let budget = &declared.budget;
                if !budget.unit.managed() {
                    let usage = match self.reported_for(budget) {
                        None => Usage::Unknown,
                        Some(reported) => Usage::Reported {
                            reported,
                            available: budget.limit.saturating_sub(reported),
                            breached: reported > budget.limit,
                        },
                    };
                    return BudgetStatus {
                        declared: declared.clone(),
                        enforcement: match budget.kind {
                            Kind::Ceiling => Enforcement::Reported,
                            Kind::Target => Enforcement::Advisory,
                        },
                        usage,
                        charges: Vec::new(),
                        reports: self
                            .reported
                            .iter()
                            .filter(|report| covers(budget, report))
                            .cloned()
                            .collect(),
                    };
                }
                let counted = self.counted(&budget.id, attempts);
                let used = counted.settled.saturating_add(counted.outstanding);
                BudgetStatus {
                    declared: declared.clone(),
                    enforcement: match budget.kind {
                        Kind::Ceiling => Enforcement::Enforced,
                        Kind::Target => Enforcement::Advisory,
                    },
                    usage: Usage::Counted {
                        settled: counted.settled,
                        outstanding: counted.outstanding,
                        released: counted.released,
                        available: budget.limit.saturating_sub(used),
                        breached: used > budget.limit,
                    },
                    charges: self
                        .charges
                        .iter()
                        .filter(|charge| charge.budget_id == budget.id)
                        .map(|charge| ChargeStatus {
                            attempt_id: charge.attempt_id.clone(),
                            amount: charge.amount,
                            state: charge_state(attempts, &charge.attempt_id),
                        })
                        .collect(),
                    reports: Vec::new(),
                }
            })
            .collect();
        let observed_at_ms = (!self.deadlines.is_empty()).then(|| clock.now_ms());
        let deadlines = self
            .deadlines
            .iter()
            .map(|deadline| self.deadline_status(deadline, attempts, observed_at_ms))
            .collect();
        BudgetReport {
            schema_version: 1,
            run_id: run_id.to_owned(),
            revision: revision.to_string(),
            observed_at_ms,
            budgets,
            deadlines,
            observations: self.observations.clone(),
        }
    }

    fn deadline_status(
        &self,
        deadline: &Deadline,
        attempts: &[Attempt],
        now: Option<u64>,
    ) -> DeadlineStatus {
        let measured_from = deadline.governs.starts_at();
        let subjects: Vec<Option<String>> = match measured_from {
            Start::RunOpened => vec![None],
            Start::AttemptLaunched => attempts
                .iter()
                .filter(|attempt| self.started(measured_from, &attempt.id))
                .map(|attempt| Some(attempt.id.clone()))
                .collect(),
            Start::CheckpointHeld => self
                .starts
                .iter()
                .filter(|start| start.event == measured_from)
                .map(|start| Some(start.subject.clone()))
                .collect(),
        };
        let subjects = subjects
            .into_iter()
            .map(|subject| {
                let expires_at_ms = self.expires_at(deadline, subject.as_deref());
                let recorded = self
                    .recorded_expiries(deadline.governs, subject.as_deref())
                    .contains(&deadline.id);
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
        DeadlineStatus {
            deadline: deadline.clone(),
            measured_from,
            enforcement: match deadline.governs {
                Governs::CheckpointHolds => Enforcement::Observed,
                Governs::NewLaunches | Governs::RunningWork => Enforcement::Enforced,
            },
            subjects,
        }
    }
}
