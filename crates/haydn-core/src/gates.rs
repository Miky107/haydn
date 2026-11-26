//! Gate enforcement modes and host hook policy, from the `[gates]` and
//! `[hooks]` tables of `.haydn.toml`.
//!
//! Each requirement class that holds delivery runs in one of three modes:
//! `error` holds (the default), `warning` reports the unmet requirement
//! without holding, and `off` drops it. The root policy sets the modes; a
//! nested policy only tightens them for its scope. Integrity requirements
//! (the delivery policy, target, policy tree and task revision) are not
//! gates and always hold.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How an unmet requirement of one class is enforced.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// The requirement is dropped from every report.
    Off,
    /// The requirement is reported as a warning and does not hold.
    Warning,
    /// The requirement holds delivery and the next action.
    #[default]
    Error,
}

/// A requirement class a mode applies to.
#[derive(
    Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Gate {
    /// Successful receipts from the delivery policy's required verifiers.
    Verification,
    /// Regenerated outputs that match their declared generated regions.
    Generated,
    /// Review findings without a disposition, or left unresolved.
    Findings,
    /// Candidate changes outside the run's admitted scope.
    Scope,
    /// The independent review the delivery policy requires.
    Review,
    /// Metered budget ceilings that hold new work.
    Budgets,
}

impl Gate {
    pub const ALL: [Gate; 6] = [
        Gate::Verification,
        Gate::Generated,
        Gate::Findings,
        Gate::Scope,
        Gate::Review,
        Gate::Budgets,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Gate::Verification => "verification",
            Gate::Generated => "generated",
            Gate::Findings => "findings",
            Gate::Scope => "scope",
            Gate::Review => "review",
            Gate::Budgets => "budgets",
        }
    }
}

/// The `[gates]` table: one mode per requirement class.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GateModes {
    #[serde(default, skip_serializing_if = "is_error")]
    pub verification: Mode,
    #[serde(default, skip_serializing_if = "is_error")]
    pub generated: Mode,
    #[serde(default, skip_serializing_if = "is_error")]
    pub findings: Mode,
    #[serde(default, skip_serializing_if = "is_error")]
    pub scope: Mode,
    #[serde(default, skip_serializing_if = "is_error")]
    pub review: Mode,
    #[serde(default, skip_serializing_if = "is_error")]
    pub budgets: Mode,
}

fn is_error(mode: &Mode) -> bool {
    *mode == Mode::Error
}

impl GateModes {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn mode(&self, gate: Gate) -> Mode {
        *self.slot(gate)
    }

    pub fn enforced(&self, gate: Gate) -> bool {
        self.mode(gate) == Mode::Error
    }

    fn slot(&self, gate: Gate) -> &Mode {
        match gate {
            Gate::Verification => &self.verification,
            Gate::Generated => &self.generated,
            Gate::Findings => &self.findings,
            Gate::Scope => &self.scope,
            Gate::Review => &self.review,
            Gate::Budgets => &self.budgets,
        }
    }

    fn slot_mut(&mut self, gate: Gate) -> &mut Mode {
        match gate {
            Gate::Verification => &mut self.verification,
            Gate::Generated => &mut self.generated,
            Gate::Findings => &mut self.findings,
            Gate::Scope => &mut self.scope,
            Gate::Review => &mut self.review,
            Gate::Budgets => &mut self.budgets,
        }
    }

    /// Apply a nested policy's modes: each may raise a mode, never lower
    /// it. Returns the gates the nested policy tried to loosen.
    pub fn tighten(&mut self, nested: &GateModes) -> Vec<Gate> {
        let mut loosened = Vec::new();
        for gate in Gate::ALL {
            let declared = nested.mode(gate);
            let current = self.slot_mut(gate);
            if declared > *current {
                *current = declared;
            } else if declared < *current {
                loosened.push(gate);
            }
        }
        loosened
    }
}

/// An unmet requirement a `warning` mode reports instead of holding.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub struct GateWarning {
    pub gate: Gate,
    /// The requirement as a delivery blocker names it, such as a verifier
    /// id, `scope` or `finding:ID`.
    pub requirement: String,
    pub reason: String,
}

/// The `[hooks]` table: what `haydn hook` enforces in a host session.
/// Root policy only.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HookPolicy {
    /// `false` makes every hook a silent allow.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Hold the agent from stopping while an `error` gate it can act on
    /// is unmet.
    #[serde(default = "yes")]
    pub stop: bool,
    /// Deny file edits outside the active run's admitted scope.
    #[serde(default)]
    pub scope_edits: bool,
    /// Deny `git commit` and `git push` while the candidate is undelivered.
    #[serde(default)]
    pub undelivered_commits: bool,
}

fn yes() -> bool {
    true
}

impl Default for HookPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            stop: true,
            scope_edits: false,
            undelivered_commits: false,
        }
    }
}

impl HookPolicy {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_order_off_below_warning_below_error() {
        assert!(Mode::Off < Mode::Warning && Mode::Warning < Mode::Error);
        assert_eq!(GateModes::default().mode(Gate::Scope), Mode::Error);
    }

    #[test]
    fn a_nested_policy_only_tightens() {
        let mut root: GateModes =
            toml::from_str("scope = \"off\"\nfindings = \"warning\"").unwrap();
        let nested: GateModes =
            toml::from_str("scope = \"warning\"\nfindings = \"off\"\nreview = \"off\"").unwrap();
        let loosened = root.tighten(&nested);
        assert_eq!(root.scope, Mode::Warning);
        assert_eq!(root.findings, Mode::Warning);
        assert_eq!(root.review, Mode::Error);
        assert_eq!(loosened, vec![Gate::Findings, Gate::Review]);
    }

    #[test]
    fn unknown_gates_and_modes_are_rejected() {
        assert!(toml::from_str::<GateModes>("isolation = \"off\"").is_err());
        assert!(toml::from_str::<GateModes>("scope = \"ignore\"").is_err());
        assert!(toml::from_str::<HookPolicy>("stop = 1").is_err());
    }

    #[test]
    fn default_modes_serialize_to_nothing() {
        let modes = GateModes {
            scope: Mode::Warning,
            ..GateModes::default()
        };
        assert_eq!(
            serde_json::to_string(&modes).unwrap(),
            r#"{"scope":"warning"}"#
        );
        assert!(HookPolicy::default().is_default());
    }
}
