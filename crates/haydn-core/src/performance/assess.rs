//! Every computed fact of a comparison: populations, measures, setup
//! differences, criteria, and preferences between passing variants.

use schemars::JsonSchema;
use serde::Serialize;

use super::selection::{Selection, select};
use super::verdict::{self, Relevance, SpeedupBound, Verdict};
use super::*;

#[derive(Serialize, JsonSchema)]
pub struct ComparisonReport {
    pub protocol: Protocol,
    pub declared_ms: u64,
    pub measurements: Vec<MeasurementReport>,
    pub preferences: Vec<Preference>,
    pub selection: Selection,
    /// Exactly one of faster, slower, no measurable difference, or
    /// inconclusive with its reasons.
    pub verdict: Verdict,
    /// What limits the number, as the agent recorded it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limiter: Option<Limiter>,
    /// The possible speedup, when the protocol declares the changed share.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speedup_bound: Option<SpeedupBound>,
    /// The micro change as a share of the end-to-end path.
    pub relevance: Relevance,
}

#[derive(Serialize, JsonSchema)]
pub struct MeasurementReport {
    pub recording: Recording,
    pub availability: Availability,
    /// Absent while the payload is unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub population: Option<PopulationReport>,
    pub measures: Vec<MeasureValue>,
    /// How the setup compares with the baseline of the same phase.
    pub setup: Setup,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub correctness: Option<Checked>,
    pub criteria: Vec<CriterionResult>,
    /// Absent for a baseline.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<Decision>,
    pub executed_by: ExecutedBy,
    /// What Haydn observed of the machine; absent for a set it did not run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<MachineReport>,
}

/// The machine a Haydn-run set was taken on, and whether it was busy.
#[derive(Serialize, JsonSchema)]
pub struct MachineReport {
    pub start: Load,
    pub end: Load,
    pub runner: String,
    pub container: String,
    pub start_load_per_core_bp: u64,
    pub end_load_per_core_bp: u64,
    /// The limit the protocol sets, in basis points of load per core.
    pub limit_bp: u64,
    /// The load per core exceeded the limit at the start or the end. This
    /// labels the set; it widens no interval.
    pub noisy: bool,
}

#[derive(Clone, Serialize, JsonSchema)]
pub struct PopulationReport {
    pub intended: Option<u64>,
    pub submitted: u64,
    pub succeeded: u64,
    pub failed: u64,
    pub timed_out: u64,
    /// Submitted work with no recorded outcome.
    pub unfinished: u64,
    /// Planned work never submitted; absent when the plan is unknown.
    pub unsubmitted: Option<u64>,
    pub status: PopulationStatus,
    pub arrival: ArrivalClaim,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PopulationStatus {
    Known,
    /// Planned work went unsubmitted, the plan is unknown, or submitted work
    /// has no outcome.
    Unknown,
}

/// The arrival claim the set supports.
#[derive(Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ArrivalClaim {
    Independent,
    /// Waiting cut or delayed submissions, so the independent-arrival claim
    /// is withheld.
    Withheld,
    /// Valid only for this many waiting clients.
    WaitingClients {
        clients: u32,
    },
}

#[derive(Serialize, JsonSchema)]
pub struct MeasureValue {
    pub measure: String,
    pub statistic: Statistic,
    /// The work the value is taken over.
    pub population: Population,
    pub count: u64,
    /// Timed-out work, which no latency includes.
    pub excluded_timed_out: u64,
    pub unit: String,
    /// Absent when the samples are not recorded.
    pub value: Option<u64>,
}

#[derive(Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Setup {
    Comparable,
    Differs {
        differences: Vec<Difference>,
    },
    /// No available baseline in the same phase.
    NoBaseline,
    Baseline,
}

#[derive(Serialize, JsonSchema)]
pub struct Difference {
    pub condition: String,
    pub baseline: Option<String>,
    pub candidate: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct CriterionResult {
    pub criterion: String,
    pub required: bool,
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed: Option<Observed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<PendingReason>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Met,
    Failed,
    Pending,
}

#[derive(Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Observed {
    /// The rate in basis points of submitted work, rounded down.
    Rate {
        count: u64,
        of: u64,
        rate_bp: u64,
    },
    Count {
        value: u64,
    },
    Interval {
        low_bp: u64,
        high_bp: u64,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PendingReason {
    PayloadUnavailable,
    PopulationUnknown,
    SetupDiffers,
    NoBaseline,
    NothingSubmitted,
    CounterUnrecorded,
    NoInterval,
    IntervalSpansLimit,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Met,
    Failed,
    Pending,
    /// No required criterion is declared.
    Informative,
}

/// What an estimate between two candidates settles under the objective.
#[derive(Serialize, JsonSchema)]
pub struct Preference {
    pub measurement: String,
    pub against: String,
    pub measure: String,
    pub low_bp: u64,
    pub high_bp: u64,
    pub resolution: Resolution,
}

#[derive(Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Resolution {
    Preferred {
        variant: String,
        basis: Basis,
    },
    /// The evidence leaves the comparison open.
    Unresolved,
    /// A tradeoff the declared objective does not settle.
    Judgment {
        reason: String,
    },
}

#[derive(Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// Equivalent on the outcome with fewer maintenance obligations.
    FewerObligations,
    /// Lower on the objective measure.
    Faster,
}

pub fn assess(comparison: &Comparison, loaded: &[Loaded<'_>]) -> ComparisonReport {
    let protocol = &comparison.protocol;
    let measurements: Vec<MeasurementReport> = loaded
        .iter()
        .map(|item| measurement(protocol, item, baseline(loaded, item)))
        .collect();
    let preferences = preferences(protocol, loaded, &measurements);
    let selection = select(protocol, loaded, &measurements);
    let verdict::Judged {
        verdict,
        relevance,
        bound,
    } = verdict::judge(comparison, loaded, &measurements);
    ComparisonReport {
        protocol: protocol.clone(),
        declared_ms: comparison.declared_ms,
        measurements,
        preferences,
        selection,
        verdict,
        limiter: comparison.limiter.clone(),
        speedup_bound: bound,
        relevance,
    }
}

/// The latest available baseline set of the item's phase and base: the
/// base is the subject of the baseline Haydn ran in the item's round, so a
/// candidate is never compared with a baseline of another subject.
fn baseline<'a>(loaded: &'a [Loaded<'_>], item: &Loaded<'_>) -> Option<&'a MeasurementSet> {
    let phase = item.recording.phase;
    let subject = paired_subject(loaded, phase, item.recording.round);
    loaded
        .iter()
        .rev()
        .filter(|other| other.recording.role == Role::Baseline && other.recording.phase == phase)
        .filter_map(|other| other.set.as_ref())
        .find(|set| subject.is_none_or(|subject| set.subject == subject))
}

/// The subject of the baseline Haydn ran in `round` of the phase: what that
/// round's candidate was paired with. Absent for a set Haydn did not run.
pub(super) fn paired_subject<'a>(
    loaded: &'a [Loaded<'_>],
    phase: Phase,
    round: Option<u32>,
) -> Option<&'a str> {
    let round = round?;
    loaded
        .iter()
        .filter(|item| item.recording.role == Role::Baseline && item.recording.phase == phase)
        .find(|item| item.recording.round == Some(round))
        .and_then(|item| item.set.as_ref())
        .map(|set| set.subject.as_str())
}

fn measurement(
    protocol: &Protocol,
    item: &Loaded<'_>,
    baseline: Option<&MeasurementSet>,
) -> MeasurementReport {
    let candidate = item.recording.role == Role::Candidate;
    let Some(set) = &item.set else {
        let pending = |criterion: &Criterion| CriterionResult {
            criterion: criterion.id().to_owned(),
            required: criterion.required(),
            status: Status::Pending,
            observed: None,
            reason: Some(PendingReason::PayloadUnavailable),
        };
        return MeasurementReport {
            recording: item.recording.clone(),
            availability: item.availability,
            population: None,
            measures: Vec::new(),
            setup: if candidate {
                Setup::NoBaseline
            } else {
                Setup::Baseline
            },
            correctness: None,
            criteria: if candidate {
                protocol.criteria.iter().map(pending).collect()
            } else {
                Vec::new()
            },
            decision: candidate.then_some(Decision::Pending),
            executed_by: item.recording.executed_by,
            machine: None,
        };
    };
    let population = population(protocol, set);
    let setup = match (candidate, baseline) {
        (false, _) => Setup::Baseline,
        (true, None) => Setup::NoBaseline,
        (true, Some(baseline)) => setup(protocol, baseline, set),
    };
    let criteria: Vec<CriterionResult> = if candidate {
        protocol
            .criteria
            .iter()
            .map(|criterion| judge(criterion, set, &population, &setup, baseline))
            .collect()
    } else {
        Vec::new()
    };
    let decision = candidate.then(|| decide(set.correctness.status, &criteria));
    MeasurementReport {
        recording: item.recording.clone(),
        availability: item.availability,
        measures: protocol
            .measures
            .iter()
            .map(|measure| value(protocol, measure, set))
            .collect(),
        population: Some(population),
        setup,
        correctness: Some(set.correctness.status),
        criteria,
        decision,
        executed_by: set.executed_by,
        machine: set.execution.as_ref().map(|execution| {
            let machine = &execution.machine;
            MachineReport {
                start: machine.start,
                end: machine.end,
                runner: machine.runner.clone(),
                container: machine.container.clone(),
                start_load_per_core_bp: machine.start.per_core_bp(),
                end_load_per_core_bp: machine.end.per_core_bp(),
                limit_bp: protocol.noisy_limit_bp(),
                noisy: verdict::noisy(protocol, machine),
            }
        }),
    }
}

fn population(protocol: &Protocol, set: &MeasurementSet) -> PopulationReport {
    let counts = &set.counts;
    let unfinished = counts.submitted - counts.succeeded - counts.failed - counts.timed_out;
    let unsubmitted = counts.intended.map(|intended| intended - counts.submitted);
    let complete = unfinished == 0 && unsubmitted == Some(0);
    let arrival = match protocol.workload.arrival {
        Arrival::Independent if complete => ArrivalClaim::Independent,
        Arrival::Independent => ArrivalClaim::Withheld,
        Arrival::WaitingClients { clients } => ArrivalClaim::WaitingClients { clients },
    };
    // A closed loop's plan is the work its clients submitted.
    let known = match protocol.workload.arrival {
        Arrival::Independent => complete,
        Arrival::WaitingClients { .. } => unfinished == 0 && unsubmitted.is_none_or(|n| n == 0),
    };
    PopulationReport {
        intended: counts.intended,
        submitted: counts.submitted,
        succeeded: counts.succeeded,
        failed: counts.failed,
        timed_out: counts.timed_out,
        unfinished,
        unsubmitted,
        status: if known {
            PopulationStatus::Known
        } else {
            PopulationStatus::Unknown
        },
        arrival,
    }
}

/// A measure's samples, sorted, or `None` when they were not recorded.
pub(super) fn samples(measure: &Measure, set: &MeasurementSet) -> Option<Vec<u64>> {
    if let Some(series) = &measure.series {
        let mut samples = set
            .series
            .get(series)
            .filter(|found| !found.is_empty())?
            .clone();
        samples.sort_unstable();
        return Some(samples);
    }
    let latencies = &set.latencies;
    let mut samples = match measure.population {
        Population::Succeeded if latencies.succeeded.is_empty() && set.counts.succeeded > 0 => {
            return None;
        }
        Population::Succeeded => latencies.succeeded.clone(),
        Population::Finished
            if (latencies.succeeded.is_empty() && set.counts.succeeded > 0)
                || (latencies.failed.is_empty() && set.counts.failed > 0) =>
        {
            return None;
        }
        Population::Finished => [latencies.succeeded.as_slice(), &latencies.failed].concat(),
    };
    samples.sort_unstable();
    Some(samples)
}

pub(super) fn statistic(statistic: Statistic, sorted: &[u64]) -> Option<u64> {
    let last = sorted.len().checked_sub(1)?;
    Some(match statistic {
        Statistic::Percentile { p } => {
            let rank = (sorted.len() * p as usize).div_ceil(100).max(1);
            sorted[rank - 1]
        }
        Statistic::Mean => {
            let sum: u128 = sorted.iter().map(|&value| u128::from(value)).sum();
            u64::try_from(sum / sorted.len() as u128).unwrap_or(u64::MAX)
        }
        Statistic::Max => sorted[last],
    })
}

pub(super) fn measure_value(measure: &Measure, set: &MeasurementSet) -> Option<u64> {
    statistic(measure.statistic, &samples(measure, set)?)
}

fn value(protocol: &Protocol, measure: &Measure, set: &MeasurementSet) -> MeasureValue {
    let counts = &set.counts;
    MeasureValue {
        measure: measure.id.clone(),
        statistic: measure.statistic,
        population: measure.population,
        count: match (&measure.series, measure.population) {
            (Some(series), _) => set
                .series
                .get(series)
                .map_or(0, |samples| samples.len() as u64),
            (None, Population::Succeeded) => counts.succeeded,
            (None, Population::Finished) => counts.succeeded + counts.failed,
        },
        excluded_timed_out: counts.timed_out,
        unit: protocol.latency_unit.clone(),
        value: measure_value(measure, set),
    }
}

fn setup(protocol: &Protocol, baseline: &MeasurementSet, candidate: &MeasurementSet) -> Setup {
    let differences: Vec<Difference> = protocol
        .conditions
        .iter()
        .filter_map(|condition| {
            let before = baseline.conditions.get(condition);
            let after = candidate.conditions.get(condition);
            (before.is_none() || before != after).then(|| Difference {
                condition: condition.clone(),
                baseline: before.cloned(),
                candidate: after.cloned(),
            })
        })
        .collect();
    if differences.is_empty() {
        Setup::Comparable
    } else {
        Setup::Differs { differences }
    }
}

fn judge(
    criterion: &Criterion,
    set: &MeasurementSet,
    population: &PopulationReport,
    setup: &Setup,
    baseline: Option<&MeasurementSet>,
) -> CriterionResult {
    let result = |status, observed, reason| CriterionResult {
        criterion: criterion.id().to_owned(),
        required: criterion.required(),
        status,
        observed,
        reason,
    };
    let pending = |reason| result(Status::Pending, None, Some(reason));
    if matches!(setup, Setup::Differs { .. }) {
        return pending(PendingReason::SetupDiffers);
    }
    let within = |held: bool| if held { Status::Met } else { Status::Failed };
    match criterion {
        Criterion::OutcomeRate {
            outcome,
            at_most_bp,
            ..
        } => {
            let counts = &set.counts;
            if population.status == PopulationStatus::Unknown {
                return pending(PendingReason::PopulationUnknown);
            }
            if counts.submitted == 0 {
                return pending(PendingReason::NothingSubmitted);
            }
            let count = match outcome {
                Bad::Failed => counts.failed,
                Bad::TimedOut => counts.timed_out,
            };
            let scaled = u128::from(count) * u128::from(UNCHANGED);
            let held = scaled <= u128::from(*at_most_bp) * u128::from(counts.submitted);
            let rate_bp = u64::try_from(scaled / u128::from(counts.submitted)).unwrap_or(u64::MAX);
            let observed = Observed::Rate {
                count,
                of: counts.submitted,
                rate_bp,
            };
            result(within(held), Some(observed), None)
        }
        Criterion::Count {
            counter,
            at_least,
            at_most,
            ..
        } => {
            let Some(&value) = set.counters.get(counter) else {
                return pending(PendingReason::CounterUnrecorded);
            };
            let held =
                at_least.is_none_or(|low| value >= low) && at_most.is_none_or(|high| value <= high);
            result(within(held), Some(Observed::Count { value }), None)
        }
        Criterion::Change {
            measure,
            at_most_bp,
            ..
        } => {
            let Some(baseline) = baseline else {
                return pending(PendingReason::NoBaseline);
            };
            let Some(estimate) = set
                .estimates
                .iter()
                .find(|estimate| estimate.measure == *measure && estimate.against == baseline.id)
            else {
                return pending(PendingReason::NoInterval);
            };
            let observed = Some(Observed::Interval {
                low_bp: estimate.low_bp,
                high_bp: estimate.high_bp,
            });
            if estimate.high_bp <= *at_most_bp {
                result(Status::Met, observed, None)
            } else if estimate.low_bp > *at_most_bp {
                result(Status::Failed, observed, None)
            } else {
                result(
                    Status::Pending,
                    observed,
                    Some(PendingReason::IntervalSpansLimit),
                )
            }
        }
    }
}

fn decide(correctness: Checked, criteria: &[CriterionResult]) -> Decision {
    let required = || criteria.iter().filter(|result| result.required);
    if correctness == Checked::Failed || required().any(|result| result.status == Status::Failed) {
        Decision::Failed
    } else if correctness == Checked::Unverified
        || required().any(|result| result.status == Status::Pending)
    {
        Decision::Pending
    } else if required().next().is_none() {
        Decision::Informative
    } else {
        Decision::Met
    }
}

fn preferences(
    protocol: &Protocol,
    loaded: &[Loaded<'_>],
    reports: &[MeasurementReport],
) -> Vec<Preference> {
    let failed = |index: usize| reports[index].decision == Some(Decision::Failed);
    let mut preferences = Vec::new();
    for (index, item) in loaded.iter().enumerate() {
        let Some(set) = &item.set else { continue };
        if set.role != Role::Candidate || failed(index) {
            continue;
        }
        for estimate in &set.estimates {
            let Some(other) = loaded.iter().position(|other| {
                other.recording.id == estimate.against
                    && other.recording.role == Role::Candidate
                    && other.recording.phase == set.phase
            }) else {
                continue;
            };
            let Some(against) = &loaded[other].set else {
                continue;
            };
            if failed(other) {
                continue;
            }
            if let Some(resolution) = resolve(protocol, set, against, estimate) {
                preferences.push(Preference {
                    measurement: set.id.clone(),
                    against: against.id.clone(),
                    measure: estimate.measure.clone(),
                    low_bp: estimate.low_bp,
                    high_bp: estimate.high_bp,
                    resolution,
                });
            }
        }
    }
    preferences
}

/// Which variant the objective prefers, or `None` when the estimate is not
/// on the measure the objective or equivalence rule names.
fn resolve(
    protocol: &Protocol,
    this: &MeasurementSet,
    that: &MeasurementSet,
    estimate: &Estimate,
) -> Option<Resolution> {
    let faster = if estimate.high_bp < UNCHANGED {
        Some(this)
    } else if estimate.low_bp > UNCHANGED {
        Some(that)
    } else {
        None
    };
    let preferred = |set: &MeasurementSet, basis| Resolution::Preferred {
        variant: set.variant.clone(),
        basis,
    };
    match &protocol.objective {
        Objective::Speed { measure } if *measure == estimate.measure => {
            Some(faster.map_or(Resolution::Unresolved, |set| preferred(set, Basis::Faster)))
        }
        Objective::Speed { .. } => None,
        Objective::Maintenance => {
            let equivalence = protocol.equivalence.as_ref()?;
            if equivalence.measure != estimate.measure {
                return None;
            }
            let low = UNCHANGED - equivalence.within_bp;
            let high = UNCHANGED + equivalence.within_bp;
            let (mine, theirs) = (this.obligations.len(), that.obligations.len());
            Some(if estimate.low_bp >= low && estimate.high_bp <= high {
                match mine.cmp(&theirs) {
                    std::cmp::Ordering::Less => preferred(this, Basis::FewerObligations),
                    std::cmp::Ordering::Greater => preferred(that, Basis::FewerObligations),
                    std::cmp::Ordering::Equal => Resolution::Judgment {
                        reason: "equivalent variants carry as many obligations".into(),
                    },
                }
            } else if estimate.high_bp < low || estimate.low_bp > high {
                let faster = faster.expect("an interval outside the bound excludes unchanged");
                let slower = if std::ptr::eq(faster, this) {
                    that
                } else {
                    this
                };
                if faster.obligations.len() <= slower.obligations.len() {
                    preferred(faster, Basis::Faster)
                } else {
                    Resolution::Judgment {
                        reason: "the faster variant carries more obligations".into(),
                    }
                }
            } else {
                Resolution::Unresolved
            })
        }
    }
}
