//! The `[automation]` config table and the `manual` and `automatic` words of
//! the `approval` and `confirmation` policy keys, read and ignored (ADR 0106).
//! Haydn asks nobody, so every decision they once held back applies; a config
//! or policy that still names them stays valid.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The value of a key Haydn reads and ignores.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Automatic,
    Manual,
}

/// The `[automation]` table, read and ignored.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Automation {
    /// Read and ignored.
    #[serde(default)]
    pub approval: Mode,
    /// Read and ignored.
    #[serde(default)]
    pub delivery: Mode,
}
