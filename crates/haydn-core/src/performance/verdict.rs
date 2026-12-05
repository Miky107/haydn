//! The verdict of a comparison: exactly one of faster, slower, no
//! measurable difference, or inconclusive with every reason that applies.
//! Each rule is a fact about the records, so the same records always give
//! the same verdict. What limits the number, and whether a tuning is right,
//! stay the agent's judgment; Haydn checks that they are stated.

use schemars::JsonSchema;
use serde::Serialize;

use super::assess::{
    MeasurementReport, PopulationStatus, Setup, Status, measure_value, paired_subject,
};
use super::selection::primary;
use super::*;

/// The least possible ratio of a measure, in basis points, when a change
/// touches `share_bp` of the measured path: the touched share can vanish
/// and the rest stays.
fn floor_bp(share_bp: u32) -> u64 {
    UNCHANGED.saturating_sub(u64::from(share_bp))
}

/// The most speedup the change can give, in basis points of the baseline's
/// speed (Amdahl): `1 / (1 - share)`; 20000 is twice as fast. Absent when
/// the whole path is touched, which bounds nothing.
pub fn max_speedup_bp(share_bp: u32) -> Option<u64> {
    let floor = floor_bp(share_bp);
    (floor > 0).then(|| UNCHANGED * UNCHANGED / floor)
}

/// A measured ratio of the candidate's measure to the baseline's, in basis
/// points, that is faster than the bound allows.
pub fn past_bound(share_bp: u32, ratio_bp: u64) -> bool {
    ratio_bp < floor_bp(share_bp)
}

#[derive(Serialize, JsonSchema)]
pub struct Verdict {
    pub result: VerdictKind,
    /// Why the comparison is inconclusive; empty otherwise.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<Reason>,
    /// What the interval shows, whatever the reasons say about it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed: Option<Observation>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum VerdictKind {
    Faster,
    Slower,
    NoMeasurableDifference,
    Inconclusive,
}

#[derive(Serialize, JsonSchema)]
pub struct Reason {
    pub code: ReasonCode,
    pub text: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReasonCode {
    /// A difference is claimed and no limiter is recorded.
    NoLimiter,
    /// The improvement is larger than the changed share allows.
    PastAmdahlBound,
    /// A set lacks the work or error counts that say what was measured.
    MissingCounts,
    /// Every set of the basis was taken on a loaded machine.
    NoisySetsOnly,
    /// A set the agent ran, where Haydn's own are required.
    AgentExecuted,
    /// There is no interval to read a difference from.
    NoEstimate,
    /// The compared sets were taken under different conditions.
    SetupDiffers,
    /// A set's correctness is not verified.
    CorrectnessUnverified,
    /// A required criterion failed.
    CriteriaFailed,
    /// The protocol does not state how each side is configured.
    TuningUnstated,
}

impl ReasonCode {
    fn text(self) -> &'static str {
        match self {
            Self::NoLimiter => "no limiter recorded",
            Self::PastAmdahlBound => {
                "exceeds the possible speedup: this measured something other than the work"
            }
            Self::MissingCounts => "missing error or work counts",
            Self::NoisySetsOnly => "noisy sets only",
            Self::AgentExecuted => "agent-executed sets where Haydn-executed sets are required",
            Self::NoEstimate => "no interval to read a difference from",
            Self::SetupDiffers => "the compared sets were taken under different conditions",
            Self::CorrectnessUnverified => "a compared set's correctness is not verified",
            Self::CriteriaFailed => "a required criterion failed",
            Self::TuningUnstated => "the protocol does not state each side's tuning",
        }
    }
}

/// The interval the verdict reads, on the primary measure.
#[derive(Serialize, JsonSchema)]
pub struct Observation {
    pub measure: String,
    /// The candidate's measure against the baseline's, in basis points.
    pub low_bp: u64,
    pub high_bp: u64,
    pub source: Source,
    pub direction: Direction,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    /// The range of the ratios of the alternated baseline and candidate
    /// pairs: a distribution-free interval for their median that misses it
    /// with probability at most 2 / 2^pairs.
    Pairs { pairs: u32 },
    /// An interval the agent recorded with the candidate's set.
    Recorded { measurement: String },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Faster,
    Slower,
    /// The interval holds unchanged.
    Unchanged,
}

/// The possible speedup, when the protocol declares the changed share.
#[derive(Serialize, JsonSchema)]
pub struct SpeedupBound {
    pub changed_share_bp: u32,
    /// The most speedup the change can give; 20000 is twice as fast.
    /// Absent when the whole path is touched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_speedup_bp: Option<u64>,
}

/// How much of the end-to-end path the micro change is.
#[derive(Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Relevance {
    /// The protocol declares no end-to-end measure.
    NotMeasured { note: String },
    /// The measures cannot be read from the sets.
    Unavailable { note: String },
    Measured {
        micro: String,
        end_to_end: String,
        unit: String,
        /// What the micro measure is of the baseline's end-to-end value.
        micro_share_of_path_bp: u64,
        /// The time the candidate saves (negative: adds) on the micro
        /// measure, as a share of the baseline's end-to-end value.
        micro_change_share_of_path_bp: i64,
    },
}

pub(super) struct Judged {
    pub verdict: Verdict,
    pub relevance: Relevance,
    pub bound: Option<SpeedupBound>,
}

/// The sets the verdict rests on.
struct Basis {
    baselines: Vec<usize>,
    candidates: Vec<usize>,
    interval: Option<(u64, u64, Source)>,
}

pub(super) fn judge(
    comparison: &Comparison,
    loaded: &[Loaded<'_>],
    reports: &[MeasurementReport],
) -> Judged {
    let protocol = &comparison.protocol;
    let basis = basis(protocol, loaded);
    let observed =
        primary(protocol)
            .zip(basis.interval.as_ref())
            .map(|(measure, (low, high, source))| Observation {
                measure: measure.id.clone(),
                low_bp: *low,
                high_bp: *high,
                source: source.clone(),
                direction: if *high < UNCHANGED {
                    Direction::Faster
                } else if *low > UNCHANGED {
                    Direction::Slower
                } else {
                    Direction::Unchanged
                },
            });
    let bound = protocol.changed_share_bp.map(|share| SpeedupBound {
        changed_share_bp: share,
        max_speedup_bp: max_speedup_bp(share),
    });
    let mut codes = Vec::new();
    let claimed = observed
        .as_ref()
        .is_some_and(|found| found.direction != Direction::Unchanged);
    if claimed && comparison.limiter.is_none() {
        codes.push(ReasonCode::NoLimiter);
    }
    if let (Some(found), Some(share)) = (&observed, protocol.changed_share_bp)
        && found.direction == Direction::Faster
        && past_bound(share, found.high_bp)
    {
        codes.push(ReasonCode::PastAmdahlBound);
    }
    let sets: Vec<usize> = basis
        .baselines
        .iter()
        .chain(&basis.candidates)
        .copied()
        .collect();
    let counter_missing = |index: usize| {
        loaded[index].recording.role == Role::Candidate
            && loaded[index].set.as_ref().is_some_and(|set| {
                protocol.criteria.iter().any(|criterion| {
                    matches!(criterion, Criterion::Count { counter, .. }
                        if !set.counters.contains_key(counter))
                })
            })
    };
    if sets.iter().any(|&index| {
        reports[index].population.as_ref().is_none_or(|population| {
            population.status == PopulationStatus::Unknown || population.submitted == 0
        }) || counter_missing(index)
    }) {
        codes.push(ReasonCode::MissingCounts);
    }
    let noise: Vec<bool> = sets
        .iter()
        .filter_map(|&index| loaded[index].set.as_ref()?.execution.as_ref())
        .map(|execution| noisy(protocol, &execution.machine))
        .collect();
    if !noise.is_empty() && noise.iter().all(|noisy| *noisy) {
        codes.push(ReasonCode::NoisySetsOnly);
    }
    if !protocol.rough_estimate
        && loaded
            .iter()
            .any(|item| item.recording.executed_by == ExecutedBy::Agent)
    {
        codes.push(ReasonCode::AgentExecuted);
    }
    if observed.is_none() {
        codes.push(ReasonCode::NoEstimate);
    }
    if basis
        .candidates
        .iter()
        .any(|&index| matches!(reports[index].setup, Setup::Differs { .. }))
    {
        codes.push(ReasonCode::SetupDiffers);
    }
    if sets
        .iter()
        .any(|&index| reports[index].correctness != Some(Checked::Verified))
    {
        codes.push(ReasonCode::CorrectnessUnverified);
    }
    if basis.candidates.iter().any(|&index| {
        reports[index]
            .criteria
            .iter()
            .any(|result| result.required && result.status == Status::Failed)
    }) {
        codes.push(ReasonCode::CriteriaFailed);
    }
    if protocol.tuning.is_none() {
        codes.push(ReasonCode::TuningUnstated);
    }
    let result = if !codes.is_empty() {
        VerdictKind::Inconclusive
    } else {
        match observed.as_ref().map(|found| found.direction) {
            Some(Direction::Faster) => VerdictKind::Faster,
            Some(Direction::Slower) => VerdictKind::Slower,
            _ => VerdictKind::NoMeasurableDifference,
        }
    };
    Judged {
        verdict: Verdict {
            result,
            reasons: codes
                .into_iter()
                .map(|code| Reason {
                    code,
                    text: code.text().to_owned(),
                })
                .collect(),
            observed,
        },
        relevance: relevance(protocol, loaded, &basis),
        bound,
    }
}

/// A Haydn-run set taken while the machine was busy at its start or end.
pub fn noisy(protocol: &Protocol, machine: &Machine) -> bool {
    let limit = protocol.noisy_limit_bp();
    machine.start.per_core_bp() > limit || machine.end.per_core_bp() > limit
}

/// The sets and interval of the latest candidate's phase and base: the
/// alternated pairs Haydn ran against that candidate's base when there are
/// enough, else the latest candidate against
/// the latest baseline with the interval its set records.
fn basis(protocol: &Protocol, loaded: &[Loaded<'_>]) -> Basis {
    let Some(latest) = loaded
        .iter()
        .rposition(|item| item.recording.role == Role::Candidate && item.set.is_some())
    else {
        return Basis {
            baselines: Vec::new(),
            candidates: Vec::new(),
            interval: None,
        };
    };
    let phase = loaded[latest].recording.phase;
    let base = paired_subject(loaded, phase, loaded[latest].recording.round);
    let in_phase = |role: Role| -> Vec<usize> {
        loaded
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                item.set.as_ref().is_some_and(|set| {
                    item.recording.role == role
                        && item.recording.phase == phase
                        && (role != Role::Baseline || base.is_none_or(|base| set.subject == base))
                })
            })
            .map(|(index, _)| index)
            .collect()
    };
    let round = |index: usize| {
        loaded[index]
            .set
            .as_ref()
            .and_then(|set| set.execution.as_ref())
            .map(|execution| execution.round)
    };
    let measure = primary(protocol);
    let floor = if protocol.rough_estimate {
        1
    } else {
        MIN_SAMPLES as usize
    };
    let candidates = in_phase(Role::Candidate);
    let mut pairs = Vec::new();
    for base in in_phase(Role::Baseline) {
        let Some(wanted) = round(base) else { continue };
        if let Some(&cand) = candidates
            .iter()
            .rev()
            .find(|&&cand| round(cand) == Some(wanted))
        {
            pairs.push((base, cand));
        }
    }
    if !pairs.is_empty() {
        let ratios: Vec<u64> = measure
            .map(|measure| {
                pairs
                    .iter()
                    .filter_map(|&(base, cand)| {
                        let before = measure_value(measure, loaded[base].set.as_ref()?)?;
                        let after = measure_value(measure, loaded[cand].set.as_ref()?)?;
                        (before > 0).then(|| {
                            u64::try_from(
                                u128::from(after) * u128::from(UNCHANGED) / u128::from(before),
                            )
                            .unwrap_or(u64::MAX)
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let interval = (ratios.len() >= floor)
            .then(|| {
                Some((
                    *ratios.iter().min()?,
                    *ratios.iter().max()?,
                    Source::Pairs {
                        pairs: u32::try_from(ratios.len()).unwrap_or(u32::MAX),
                    },
                ))
            })
            .flatten();
        return Basis {
            baselines: pairs.iter().map(|pair| pair.0).collect(),
            candidates: pairs.iter().map(|pair| pair.1).collect(),
            interval,
        };
    }
    let baseline = loaded.iter().rposition(|item| {
        item.set.is_some() && item.recording.role == Role::Baseline && item.recording.phase == phase
    });
    let set = loaded[latest].set.as_ref().expect("a loaded candidate");
    let interval = baseline.zip(measure).and_then(|(base, measure)| {
        let against = &loaded[base].recording.id;
        set.estimates
            .iter()
            .find(|estimate| estimate.measure == measure.id && estimate.against == *against)
            .map(|estimate| {
                (
                    estimate.low_bp,
                    estimate.high_bp,
                    Source::Recorded {
                        measurement: set.id.clone(),
                    },
                )
            })
    });
    Basis {
        baselines: baseline.into_iter().collect(),
        candidates: vec![latest],
        interval,
    }
}

/// The lower middle of the values.
fn median(mut values: Vec<u64>) -> Option<u64> {
    values.sort_unstable();
    values.get(values.len().checked_sub(1)? / 2).copied()
}

fn relevance(protocol: &Protocol, loaded: &[Loaded<'_>], basis: &Basis) -> Relevance {
    let Some(path) = &protocol.end_to_end else {
        return Relevance::NotMeasured {
            note: "relevance was not measured: the protocol declares no end-to-end measure".into(),
        };
    };
    let value = |id: &str, indexes: &[usize]| {
        let measure = protocol.measures.iter().find(|measure| measure.id == id)?;
        median(
            indexes
                .iter()
                .filter_map(|&index| measure_value(measure, loaded[index].set.as_ref()?))
                .collect(),
        )
    };
    let (Some(micro_before), Some(micro_after), Some(path_before)) = (
        value(&path.micro, &basis.baselines),
        value(&path.micro, &basis.candidates),
        value(&path.end_to_end, &basis.baselines),
    ) else {
        return Relevance::Unavailable {
            note: "relevance was not measured: the sets do not hold both measures".into(),
        };
    };
    if path_before == 0 {
        return Relevance::Unavailable {
            note: "relevance was not measured: the baseline's end-to-end value is zero".into(),
        };
    }
    let share = |value: i128| value * i128::from(UNCHANGED) / i128::from(path_before);
    Relevance::Measured {
        micro: path.micro.clone(),
        end_to_end: path.end_to_end.clone(),
        unit: protocol.latency_unit.clone(),
        micro_share_of_path_bp: u64::try_from(share(i128::from(micro_before))).unwrap_or(u64::MAX),
        micro_change_share_of_path_bp: i64::try_from(share(
            i128::from(micro_before) - i128::from(micro_after),
        ))
        .unwrap_or(i64::MAX),
    }
}
