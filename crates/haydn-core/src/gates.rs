//! Gate enforcement modes and host hook policy, from the `[gates]` and
//! `[hooks]` tables of `.haydn.toml` and the pinned preset's gates.
//!
//! Each requirement class that holds delivery runs in one of the catalog's
//! three modes: `error` holds (the default), `warning` reports the unmet
//! requirement without holding, and `off` drops it. A verifier can carry
//! its own mode: the root policy's `[[gates.verifiers]]` entry, else the
//! preset's gate for it, else its class's mode. The root policy sets the
//! modes; a nested policy only tightens them for its scope. Integrity
//! requirements (the delivery policy, target, policy tree and task
//! revision) are not gates and always hold.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub use crate::catalog::{Gate, GateMode};

/// A requirement class a mode applies to.
#[derive(
    Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum GateClass {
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
    /// The reviewers and approvals the provider records for the head.
    ExternalApprovals,
    /// Work outside the run's bound checkout and branch, or on the
    /// repository's default branch. Reported, not held, by default.
    Worktree,
}

impl GateClass {
    pub const ALL: [GateClass; 8] = [
        GateClass::Verification,
        GateClass::Generated,
        GateClass::Findings,
        GateClass::Scope,
        GateClass::Review,
        GateClass::Budgets,
        GateClass::ExternalApprovals,
        GateClass::Worktree,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            GateClass::Verification => "verification",
            GateClass::Generated => "generated",
            GateClass::Findings => "findings",
            GateClass::Scope => "scope",
            GateClass::Review => "review",
            GateClass::Budgets => "budgets",
            GateClass::ExternalApprovals => "external_approvals",
            GateClass::Worktree => "worktree",
        }
    }

    /// The mode a class takes when no policy names it.
    pub fn default_mode(self) -> GateMode {
        match self {
            GateClass::Worktree => GateMode::Warning,
            _ => GateMode::Error,
        }
    }

    /// A verifier's own mode applies to these classes.
    fn per_verifier(self) -> bool {
        matches!(self, GateClass::Verification | GateClass::Generated)
    }
}

/// The `[gates]` table: one mode per requirement class, absent meaning
/// the class's default mode at the root and unchanged in a nested policy, and a mode per
/// verifier.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GateModes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<GateMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated: Option<GateMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub findings: Option<GateMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<GateMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<GateMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budgets: Option<GateMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_approvals: Option<GateMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<GateMode>,
    /// Modes for single verifiers, overriding their class's mode.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verifiers: Vec<Gate>,
}

impl GateModes {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The mode of a requirement class.
    pub fn mode(&self, class: GateClass) -> GateMode {
        self.slot(class).unwrap_or(class.default_mode())
    }

    pub fn enforced(&self, class: GateClass) -> bool {
        self.mode(class) == GateMode::Error
    }

    /// The mode of one requirement: a verifier's own mode when it has one,
    /// else its class's.
    pub fn requirement(&self, class: GateClass, requirement: &str) -> GateMode {
        self.verifiers
            .iter()
            .find(|gate| class.per_verifier() && gate.verifier == requirement)
            .map_or_else(|| self.mode(class), |gate| gate.mode)
    }

    fn slot(&self, class: GateClass) -> &Option<GateMode> {
        match class {
            GateClass::Verification => &self.verification,
            GateClass::Generated => &self.generated,
            GateClass::Findings => &self.findings,
            GateClass::Scope => &self.scope,
            GateClass::Review => &self.review,
            GateClass::Budgets => &self.budgets,
            GateClass::ExternalApprovals => &self.external_approvals,
            GateClass::Worktree => &self.worktree,
        }
    }

    fn slot_mut(&mut self, class: GateClass) -> &mut Option<GateMode> {
        match class {
            GateClass::Verification => &mut self.verification,
            GateClass::Generated => &mut self.generated,
            GateClass::Findings => &mut self.findings,
            GateClass::Scope => &mut self.scope,
            GateClass::Review => &mut self.review,
            GateClass::Budgets => &mut self.budgets,
            GateClass::ExternalApprovals => &mut self.external_approvals,
            GateClass::Worktree => &mut self.worktree,
        }
    }

    /// Add the preset's gates beneath the root's: a verifier the root
    /// names keeps the root's mode. Only verifiers the preset still
    /// supplies take its gate.
    pub fn beneath(&mut self, preset: &[Gate], supplied: &[String]) {
        for gate in preset {
            if supplied.contains(&gate.verifier)
                && !self
                    .verifiers
                    .iter()
                    .any(|own| own.verifier == gate.verifier)
            {
                self.verifiers.push(gate.clone());
            }
        }
    }

    /// Apply a nested policy's modes: each may raise a mode, never lower
    /// it. Returns the gates and verifiers the nested policy tried to
    /// loosen.
    pub fn tighten(&mut self, nested: &GateModes) -> Vec<String> {
        let mut loosened = Vec::new();
        for class in GateClass::ALL {
            let Some(declared) = *nested.slot(class) else {
                continue;
            };
            let current = self.mode(class);
            if declared > current {
                *self.slot_mut(class) = Some(declared);
            } else if declared < current {
                loosened.push(class.as_str().to_owned());
            }
        }
        let mut own: BTreeMap<_, _> = self
            .verifiers
            .iter()
            .map(|gate| (gate.verifier.clone(), gate.mode))
            .collect();
        for gate in &nested.verifiers {
            let current = own
                .get(&gate.verifier)
                .copied()
                .unwrap_or_else(|| self.mode(GateClass::Verification));
            if gate.mode > current {
                own.insert(gate.verifier.clone(), gate.mode);
            } else if gate.mode < current {
                loosened.push(format!("verifier {}", gate.verifier));
            }
        }
        self.verifiers = own
            .into_iter()
            .map(|(verifier, mode)| Gate { verifier, mode })
            .collect();
        loosened
    }
}

/// An unmet requirement a `warning` mode reports instead of holding.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub struct GateWarning {
    pub gate: GateClass,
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
        assert!(GateMode::Off < GateMode::Warning && GateMode::Warning < GateMode::Error);
        assert_eq!(GateModes::default().mode(GateClass::Scope), GateMode::Error);
        assert_eq!(
            GateModes::default().mode(GateClass::Worktree),
            GateMode::Warning
        );
    }

    #[test]
    fn a_nested_policy_only_tightens() {
        let mut root: GateModes = toml::from_str(
            "scope = \"off\"\nfindings = \"warning\"\n\
             [[verifiers]]\nverifier = \"fmt\"\nmode = \"off\"",
        )
        .unwrap();
        let nested: GateModes = toml::from_str(
            "scope = \"warning\"\nreview = \"off\"\n\
             [[verifiers]]\nverifier = \"fmt\"\nmode = \"warning\"\n\
             [[verifiers]]\nverifier = \"lint\"\nmode = \"off\"",
        )
        .unwrap();
        let loosened = root.tighten(&nested);
        assert_eq!(root.scope, Some(GateMode::Warning));
        assert_eq!(root.findings, Some(GateMode::Warning));
        assert_eq!(root.mode(GateClass::Review), GateMode::Error);
        assert_eq!(
            root.requirement(GateClass::Verification, "fmt"),
            GateMode::Warning
        );
        assert_eq!(loosened, ["review", "verifier lint"]);
    }

    #[test]
    fn a_verifier_mode_applies_to_its_receipts_only() {
        let mut modes = GateModes {
            verification: Some(GateMode::Warning),
            ..GateModes::default()
        };
        let preset = [Gate {
            verifier: "fmt".into(),
            mode: GateMode::Off,
        }];
        modes.beneath(&preset, &["fmt".into()]);
        assert_eq!(
            modes.requirement(GateClass::Verification, "fmt"),
            GateMode::Off
        );
        assert_eq!(
            modes.requirement(GateClass::Verification, "test"),
            GateMode::Warning
        );
        assert_eq!(modes.requirement(GateClass::Scope, "fmt"), GateMode::Error);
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
            scope: Some(GateMode::Warning),
            ..GateModes::default()
        };
        assert_eq!(
            serde_json::to_string(&modes).unwrap(),
            r#"{"scope":"warning"}"#
        );
        assert!(HookPolicy::default().is_default());
    }
}
