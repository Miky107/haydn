//! Run budgets (ADR 0030) and deadlines (ADR 0045) as a request or the
//! repository policy declares them. The coordinator enforces them.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Result;

/// The most budgets or deadlines one run can declare from each source.
pub const MAX_DECLARED: usize = 32;

/// A cumulative limit over the lifetime of the run, or of one verifier's
/// attempts within it.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub id: String,
    pub unit: Unit,
    pub limit: u64,
    #[serde(default)]
    pub kind: Kind,
    /// An assignment limit: only attempts of this verifier charge it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    /// Managed attempt admissions, which the coordinator counts itself.
    Attempts,
    /// Metered model tokens. No qualified bound exists for them yet.
    Tokens,
    /// Metered provider cost in millionths of a currency unit. No qualified bound exists yet.
    CostMicros,
}

impl Unit {
    /// Whether the coordinator can bound each admission's charge in this unit.
    pub fn managed(self) -> bool {
        matches!(self, Self::Attempts)
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Refuses admission that would exceed the limit.
    #[default]
    Ceiling,
    /// Reports progress against the limit without refusing.
    Target,
}

/// A time limit on one boundary.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Deadline {
    pub id: String,
    pub governs: Governs,
    pub limit: Limit,
}

/// The boundary a deadline is checked at.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Governs {
    /// Reservation, launch, and the backend start of new attempts.
    NewLaunches,
    /// Each attempt after its launch claim.
    RunningWork,
    /// Each checkpoint while it holds launches.
    CheckpointHolds,
}

impl Governs {
    /// The recorded event an elapsed limit is measured from.
    pub fn starts_at(self) -> Start {
        match self {
            Self::NewLaunches => Start::RunOpened,
            Self::RunningWork => Start::AttemptLaunched,
            Self::CheckpointHolds => Start::CheckpointHeld,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Start {
    RunOpened,
    AttemptLaunched,
    CheckpointHeld,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(tag = "measure", rename_all = "snake_case", deny_unknown_fields)]
pub enum Limit {
    /// Expires at a time in Unix epoch milliseconds.
    Calendar { expires_at_ms: u64 },
    /// Expires this long after the event the deadline starts at.
    Elapsed { duration_ms: u64 },
}

impl Limit {
    /// The expiry for an event recorded at `started_ms`.
    pub fn expires_at(self, started_ms: u64) -> u64 {
        match self {
            Self::Calendar { expires_at_ms } => expires_at_ms,
            Self::Elapsed { duration_ms } => started_ms.saturating_add(duration_ms),
        }
    }
}

pub fn validate_budgets(budgets: &[Budget]) -> Result<()> {
    if budgets.len() > MAX_DECLARED {
        return Err("budget count exceeds the limit".into());
    }
    let mut ids = BTreeSet::new();
    for budget in budgets {
        validate_name(&budget.id)?;
        if let Some(verifier) = &budget.verifier {
            validate_name(verifier)?;
        }
        if !ids.insert(budget.id.as_str()) {
            return Err(format!("duplicate budget id {}", budget.id).into());
        }
    }
    Ok(())
}

pub fn validate_deadlines(deadlines: &[Deadline]) -> Result<()> {
    if deadlines.len() > MAX_DECLARED {
        return Err("deadline count exceeds the limit".into());
    }
    let mut ids = BTreeSet::new();
    for deadline in deadlines {
        validate_name(&deadline.id)?;
        if matches!(deadline.limit, Limit::Elapsed { duration_ms: 0 }) {
            return Err(format!("deadline {} has no duration", deadline.id).into());
        }
        if !ids.insert(deadline.id.as_str()) {
            return Err(format!("duplicate deadline id {}", deadline.id).into());
        }
    }
    Ok(())
}

fn validate_name(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    {
        return Err(format!("invalid limit identifier {id:?}").into());
    }
    Ok(())
}
