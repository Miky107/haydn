//! Which decisions Haydn records without asking the operator (ADR 0057).
//! A repository's root policy or the operator's own config can require
//! the confirmation again; either one is enough.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Who settles a decision that a policy allows to be automatic.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Automatic,
    Manual,
}

/// What the operator's side allows. Without one, every decision is theirs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Automation {
    /// Approve an attempt that runs in a container.
    #[serde(default)]
    pub approval: Mode,
    /// Record delivery of a candidate that meets every requirement.
    #[serde(default)]
    pub delivery: Mode,
}

impl Automation {
    pub const MANUAL: Self = Self {
        approval: Mode::Manual,
        delivery: Mode::Manual,
    };
}
