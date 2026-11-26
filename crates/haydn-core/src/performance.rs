//! Performance comparisons (ADR 0029): a protocol declared before any
//! decision-bearing data, measurement sets kept as published payloads, and a
//! deterministic assessment of every candidate against the declared rules.
//!
//! Rates and ratios are integers in basis points. A rate is a share of the
//! submitted work; a ratio compares a measure with the same measure of
//! another measurement, so 10000 is unchanged and 10500 is 5% higher.

mod assess;
mod selection;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::artifacts::Availability;
use crate::coordinator::validate_id;

pub use assess::{
    ArrivalClaim, ComparisonReport, CriterionResult, Decision, Difference, MeasureValue,
    MeasurementReport, Observed, PendingReason, PopulationReport, PopulationStatus, Preference,
    Resolution, Setup, Status, assess,
};
pub use selection::{Claim, ConfirmationOutcome, Investigation, Selection, Target};

/// A ratio of equal measures, in basis points.
pub const UNCHANGED: u64 = 10_000;
const MAX_TEXT: usize = 2_000;
const MAX_ITEMS: usize = 64;
const MAX_SAMPLES: usize = 100_000;

/// What a comparison decides and how, declared before its measurements.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Protocol {
    /// The comparison identifier within the run.
    pub id: String,
    /// Measurement sets name the version they were taken under.
    pub version: u32,
    /// The outcome the comparison decides.
    pub outcome: String,
    pub workload: Workload,
    /// How the correctness of the measured work is observed.
    pub correctness: String,
    /// The unit of every latency sample, such as `ms`.
    pub latency_unit: String,
    /// Controlled conditions, such as fixtures, cache, warm-up, resources
    /// and order. Compared sets must record the same value for each.
    pub conditions: Vec<String>,
    #[serde(default)]
    pub measures: Vec<Measure>,
    #[serde(default)]
    pub criteria: Vec<Criterion>,
    pub objective: Objective,
    /// When two variants count as equivalent on the outcome.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equivalence: Option<Equivalence>,
    /// How an exploratory winner is confirmed with fresh data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<ConfirmationRule>,
    /// The user asked for a rough estimate rather than a confirmed claim.
    #[serde(default)]
    pub rough_estimate: bool,
    pub method: Method,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Workload {
    pub description: String,
    pub arrival: Arrival,
}

/// How work arrives at the system under test.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Arrival {
    /// Work arrives on its own schedule; waiting must not delay or drop it.
    Independent,
    /// A fixed number of clients each wait for a reply before submitting
    /// again; claims are scoped to that loop.
    WaitingClients { clients: u32 },
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Measure {
    pub id: String,
    pub statistic: Statistic,
    pub population: Population,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Statistic {
    /// The nearest-rank percentile, `p` from 1 to 100.
    Percentile {
        p: u32,
    },
    /// The arithmetic mean, rounded down.
    Mean,
    Max,
}

/// The work a latency measure is taken over. Timed-out work has no latency
/// and is never part of one; its rate is reported beside it.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Population {
    Succeeded,
    /// Succeeded and failed work.
    Finished,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Criterion {
    /// The share of submitted work with this outcome stays within a limit.
    OutcomeRate {
        id: String,
        outcome: Bad,
        at_most_bp: u64,
        #[serde(default = "required")]
        required: bool,
    },
    /// An exact work count, such as calls or bytes, stays within bounds.
    Count {
        id: String,
        counter: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_least: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at_most: Option<u64>,
        #[serde(default = "required")]
        required: bool,
    },
    /// The candidate's measure against the baseline's stays within a ratio,
    /// judged on the estimated interval.
    Change {
        id: String,
        measure: String,
        at_most_bp: u64,
        #[serde(default = "required")]
        required: bool,
    },
}

fn required() -> bool {
    true
}

impl Criterion {
    pub fn id(&self) -> &str {
        match self {
            Self::OutcomeRate { id, .. } | Self::Count { id, .. } | Self::Change { id, .. } => id,
        }
    }

    pub fn required(&self) -> bool {
        match self {
            Self::OutcomeRate { required, .. }
            | Self::Count { required, .. }
            | Self::Change { required, .. } => *required,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Bad {
    Failed,
    TimedOut,
}

/// What decides between variants that both pass.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Objective {
    /// Among equivalent variants, fewer maintenance obligations win.
    Maintenance,
    /// The variant that is lower on this measure wins.
    Speed { measure: String },
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Equivalence {
    pub measure: String,
    /// Equivalent when the whole ratio interval lies within this distance
    /// of unchanged.
    pub within_bp: u64,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfirmationRule {
    /// Confirmation runs the investigation may spend in total.
    pub max_confirmations: u32,
    pub on_rejection: OnRejection,
    /// How confirmation data are sampled.
    pub sampling: String,
    /// When the investigation stops.
    pub stop_rule: String,
    /// How several comparisons are accounted for.
    pub multiple_comparisons: String,
}

/// What follows a confirmation that does not confirm.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnRejection {
    /// The next exploratory candidate becomes eligible.
    PromoteNext,
    /// The same candidate may be confirmed again.
    Repeat,
    /// The investigation closes.
    Close,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Method {
    pub source: MethodSource,
    pub description: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MethodSource {
    /// A method the repository already uses.
    Repository,
    /// A method the user approved for this comparison.
    UserApproved,
}

/// One measured run of the workload against one variant.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MeasurementSet {
    pub id: String,
    pub variant: String,
    pub role: Role,
    pub phase: Phase,
    pub protocol_version: u32,
    /// The measured code, such as a tree or commit identifier.
    pub subject: String,
    /// When the measured run started and finished, in Unix epoch milliseconds,
    /// as the measuring tool recorded it.
    pub started_ms: u64,
    pub finished_ms: u64,
    /// The value of each controlled condition.
    pub conditions: BTreeMap<String, String>,
    pub counts: Counts,
    /// Exact work counts, such as calls or bytes, by name.
    #[serde(default)]
    pub counters: BTreeMap<String, u64>,
    #[serde(default)]
    pub latencies: Latencies,
    pub correctness: Correctness,
    /// Maintenance obligations the variant adds, such as an invalidation path.
    #[serde(default)]
    pub obligations: Vec<String>,
    #[serde(default)]
    pub estimates: Vec<Estimate>,
    /// Measurement sets whose data tuned this variant.
    #[serde(default)]
    pub tuned_on: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Baseline,
    Candidate,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Exploratory,
    Confirmation,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Counts {
    /// The submissions the workload planned; absent when not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intended: Option<u64>,
    pub submitted: u64,
    pub succeeded: u64,
    pub failed: u64,
    pub timed_out: u64,
}

/// Latency samples in the protocol's unit. A list is empty or holds one
/// sample per counted item.
#[derive(Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Latencies {
    #[serde(default)]
    pub succeeded: Vec<u64>,
    #[serde(default)]
    pub failed: Vec<u64>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Correctness {
    pub status: Checked,
    pub evidence: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Checked {
    Verified,
    Failed,
    Unverified,
}

/// An interval estimate of this set's measure against another set's, as a
/// ratio in basis points.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Estimate {
    pub measure: String,
    pub against: String,
    pub low_bp: u64,
    pub high_bp: u64,
    /// How the interval was estimated.
    pub method: String,
}

/// A declared comparison and the index of its published measurement sets.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Comparison {
    pub protocol: Protocol,
    pub declared_ms: u64,
    #[serde(default)]
    pub measurements: Vec<Recording>,
}

/// Where a measurement set is published and what selection needs from it.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Recording {
    pub id: String,
    pub variant: String,
    pub role: Role,
    pub phase: Phase,
    pub digest: String,
    pub size: u64,
    pub recorded_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tuned_on: Vec<String>,
}

/// A recording and its payload as read back from the artifact store.
pub struct Loaded<'a> {
    pub recording: &'a Recording,
    pub availability: Availability,
    pub set: Option<MeasurementSet>,
}

fn text(field: &str, value: &str) -> Result<()> {
    if value.trim().is_empty()
        || value.chars().count() > MAX_TEXT
        || value.chars().any(char::is_control)
    {
        return Err(format!("{field} must contain 1 to {MAX_TEXT} printable characters").into());
    }
    Ok(())
}

fn items<T>(field: &str, values: &[T]) -> Result<()> {
    if values.len() > MAX_ITEMS {
        return Err(format!("{field} lists more than {MAX_ITEMS} items").into());
    }
    Ok(())
}

fn unique<'a>(field: &str, ids: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let mut seen = BTreeSet::new();
    for id in ids {
        validate_id(id).map_err(|_| format!("{field} {id:?} is not a valid identifier"))?;
        if !seen.insert(id) {
            return Err(format!("{field} {id} is declared twice").into());
        }
    }
    Ok(())
}

impl Protocol {
    pub fn validate(&self) -> Result<()> {
        unique("comparison", [self.id.as_str()])?;
        if self.version == 0 {
            return Err("protocol version starts at 1".into());
        }
        text("outcome", &self.outcome)?;
        text("workload description", &self.workload.description)?;
        if self.workload.arrival == (Arrival::WaitingClients { clients: 0 }) {
            return Err("waiting clients number at least one".into());
        }
        text("correctness", &self.correctness)?;
        text("latency unit", &self.latency_unit)?;
        text("method description", &self.method.description)?;
        items("conditions", &self.conditions)?;
        items("measures", &self.measures)?;
        items("criteria", &self.criteria)?;
        for condition in &self.conditions {
            text("condition", condition)?;
        }
        if self.conditions.iter().collect::<BTreeSet<_>>().len() != self.conditions.len() {
            return Err("a condition is declared twice".into());
        }
        unique(
            "measure",
            self.measures.iter().map(|measure| measure.id.as_str()),
        )?;
        unique("criterion", self.criteria.iter().map(Criterion::id))?;
        for measure in &self.measures {
            if let Statistic::Percentile { p } = measure.statistic
                && !(1..=100).contains(&p)
            {
                return Err("a percentile is between 1 and 100".into());
            }
        }
        let declared = |id: &str| -> Result<()> {
            if self.measures.iter().any(|measure| measure.id == id) {
                Ok(())
            } else {
                Err(format!("measure {id} is not declared").into())
            }
        };
        for criterion in &self.criteria {
            match criterion {
                Criterion::Count {
                    counter,
                    at_least,
                    at_most,
                    ..
                } => {
                    validate_id(counter).map_err(|_| "a counter name is an identifier")?;
                    match (at_least, at_most) {
                        (None, None) => return Err("a count criterion needs a bound".into()),
                        (Some(low), Some(high)) if low > high => {
                            return Err("a count criterion's bounds are inverted".into());
                        }
                        _ => {}
                    }
                }
                Criterion::Change { measure, .. } => declared(measure)?,
                Criterion::OutcomeRate { at_most_bp, .. } if *at_most_bp > UNCHANGED => {
                    return Err("a rate limit is at most 10000 basis points".into());
                }
                Criterion::OutcomeRate { .. } => {}
            }
        }
        if let Objective::Speed { measure } = &self.objective {
            declared(measure)?;
        }
        if let Some(equivalence) = &self.equivalence {
            declared(&equivalence.measure)?;
            if equivalence.within_bp >= UNCHANGED {
                return Err("an equivalence bound is below 10000 basis points".into());
            }
        }
        if let Some(rule) = &self.confirmation {
            if rule.max_confirmations == 0 {
                return Err("a confirmation rule allows at least one confirmation".into());
            }
            text("sampling", &rule.sampling)?;
            text("stop rule", &rule.stop_rule)?;
            text("multiple comparisons", &rule.multiple_comparisons)?;
        }
        Ok(())
    }
}

impl MeasurementSet {
    /// Check the set against its protocol and the sets recorded before it.
    pub fn validate(&self, protocol: &Protocol, earlier: &[Recording]) -> Result<()> {
        unique("measurement", [self.id.as_str()])?;
        validate_id(&self.variant).map_err(|_| "a variant name is an identifier")?;
        if self.protocol_version != protocol.version {
            return Err(format!(
                "the set was taken under protocol version {}, but version {} is declared",
                self.protocol_version, protocol.version
            )
            .into());
        }
        text("subject", &self.subject)?;
        text("correctness evidence", &self.correctness.evidence)?;
        if self.finished_ms < self.started_ms {
            return Err("a measured run finishes after it starts".into());
        }
        items("conditions", &self.conditions.keys().collect::<Vec<_>>())?;
        for (name, value) in &self.conditions {
            text("condition", name)?;
            text("condition value", value)?;
        }
        items("counters", &self.counters.keys().collect::<Vec<_>>())?;
        unique("counter", self.counters.keys().map(String::as_str))?;
        let counts = &self.counts;
        let settled = counts
            .succeeded
            .checked_add(counts.failed)
            .and_then(|sum| sum.checked_add(counts.timed_out))
            .ok_or("counts overflow")?;
        if settled > counts.submitted {
            return Err("succeeded, failed and timed-out work exceed the submissions".into());
        }
        if counts
            .intended
            .is_some_and(|intended| counts.submitted > intended)
        {
            return Err("submissions exceed the intended work".into());
        }
        for (name, samples, count) in [
            ("succeeded", &self.latencies.succeeded, counts.succeeded),
            ("failed", &self.latencies.failed, counts.failed),
        ] {
            if samples.len() > MAX_SAMPLES {
                return Err(format!("more than {MAX_SAMPLES} {name} latencies").into());
            }
            if !samples.is_empty() && u64::try_from(samples.len())? != count {
                return Err(format!("{name} latencies hold one sample per {name} item").into());
            }
        }
        items("obligations", &self.obligations)?;
        for obligation in &self.obligations {
            text("obligation", obligation)?;
        }
        items("estimates", &self.estimates)?;
        let known = |id: &str| earlier.iter().any(|recording| recording.id == id);
        for estimate in &self.estimates {
            if !protocol.measures.iter().any(|m| m.id == estimate.measure) {
                return Err(format!("measure {} is not declared", estimate.measure).into());
            }
            if !known(&estimate.against) {
                return Err(
                    format!("no recorded set {} to estimate against", estimate.against).into(),
                );
            }
            if estimate.low_bp > estimate.high_bp {
                return Err("an estimate's interval is inverted".into());
            }
            text("estimate method", &estimate.method)?;
        }
        items("tuned_on", &self.tuned_on)?;
        if let Some(missing) = self.tuned_on.iter().find(|id| !known(id)) {
            return Err(format!("no recorded set {missing} to have tuned on").into());
        }
        Ok(())
    }
}
