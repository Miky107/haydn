//! What weakens how the work is judged (ADR 0106).
//!
//! Haydn asks the user nothing, so a change that loosens its own checks
//! applies when the agent runs it. The guard is a disclosure the user cannot
//! miss: each such change is recorded with its reason, and `status`,
//! `deliver`, the self-audit and the report name it. [`classify`] is the one
//! place that decides whether a change weakens; every command that applies
//! one asks it, and nothing else decides.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::gates::{GateClass, GateMode, GateModes};

/// How a change weakens the judgement of the work.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// An acceptance criterion the task no longer states.
    RemovedCriterion,
    /// A verifier the policy no longer declares.
    RemovedVerifier,
    /// A property a formal lever no longer declares.
    RemovedProperty,
    /// A verifier whose binding or command differs: its earlier receipts no
    /// longer count, and what it runs is not what was reviewed.
    ChangedVerifier,
    /// A gate that holds less than it did: `error` to `warning` or `off`.
    RelaxedGate,
    /// A rule, a touched unit or a gate excused from holding.
    Waiver,
    /// A criterion dropped instead of met.
    DroppedCriterion,
    /// Content sent past the scanner's findings.
    EgressPastFindings,
}

impl Kind {
    /// The words a disclosure starts with.
    fn words(self) -> &'static str {
        match self {
            Self::RemovedCriterion => "removed criterion",
            Self::RemovedVerifier => "removed verifier",
            Self::RemovedProperty => "removed property",
            Self::ChangedVerifier => "changed verifier",
            Self::RelaxedGate => "relaxed gate",
            Self::Waiver => "waiver",
            Self::DroppedCriterion => "dropped criterion",
            Self::EgressPastFindings => "sent past scanner findings",
        }
    }
}

/// A change to how the work is judged, as the command that applies it sees it.
/// Strengthening and neutral changes are named too, so that [`classify`]
/// answers for every change and a new kind of change is a compile error
/// until someone decides which side it is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    RemovedCriterion(String),
    RemovedVerifier(String),
    RemovedProperty {
        verifier: String,
        property: String,
    },
    ChangedVerifier(String),
    /// A gate whose mode changed: relaxed when it dropped.
    GateMode {
        gate: String,
        from: GateMode,
        to: GateMode,
    },
    Waiver(String),
    DroppedCriterion(String),
    EgressPastFindings(String),
    /// A change to a gate's own inputs that was accepted: `relaxed` lowers a
    /// key, `bypass`, `pattern` and `quarantine` skip or suppress a check.
    GateChange {
        kind: String,
        subject: String,
    },
    AddedCriterion(String),
    AddedVerifier(String),
    AddedProperty {
        verifier: String,
        property: String,
    },
    /// A policy or environment file the run adopts, or the runner it uses.
    EnvironmentOrRunner(String),
    ScopeChanged,
}

/// Whether `change` weakens the judgement of the work, and how. This is the
/// one classifier: a strengthening or neutral change is `None`.
pub fn classify(change: &Change) -> Option<Weakening> {
    let (kind, subject) = match change {
        Change::RemovedCriterion(subject) => (Kind::RemovedCriterion, subject.clone()),
        Change::RemovedVerifier(subject) => (Kind::RemovedVerifier, subject.clone()),
        Change::RemovedProperty { verifier, property } => {
            (Kind::RemovedProperty, format!("{verifier}/{property}"))
        }
        Change::ChangedVerifier(subject) => (Kind::ChangedVerifier, subject.clone()),
        // A mode that did not drop is a neutral or stricter gate.
        Change::GateMode { from, to, .. } if to >= from => return None,
        Change::GateMode { gate, from, to } => (
            Kind::RelaxedGate,
            format!("{gate} {} to {}", mode(*from), mode(*to)),
        ),
        Change::Waiver(subject) => (Kind::Waiver, subject.clone()),
        Change::DroppedCriterion(subject) => (Kind::DroppedCriterion, subject.clone()),
        Change::EgressPastFindings(subject) => (Kind::EgressPastFindings, subject.clone()),
        Change::GateChange { kind, subject } if kind == "relaxed" => {
            (Kind::RelaxedGate, subject.clone())
        }
        Change::GateChange { subject, .. } => (Kind::Waiver, subject.clone()),
        Change::AddedCriterion(_)
        | Change::AddedVerifier(_)
        | Change::AddedProperty { .. }
        | Change::EnvironmentOrRunner(_)
        | Change::ScopeChanged => return None,
    };
    Some(Weakening {
        kind,
        subject,
        reason: String::new(),
    })
}

fn mode(mode: GateMode) -> &'static str {
    match mode {
        GateMode::Off => "off",
        GateMode::Warning => "warning",
        GateMode::Error => "error",
    }
}

/// A weakening that applied, with the reason the agent gave.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub struct Weakening {
    pub kind: Kind,
    /// What was weakened: a criterion id or text, a verifier, a gate.
    pub subject: String,
    pub reason: String,
}

impl Weakening {
    /// `removed criterion `pubsub-root-valid`: REASON`.
    pub fn describe(&self) -> String {
        let reason = self.reason.trim();
        if reason.is_empty() {
            format!("{} `{}`", self.kind.words(), self.subject)
        } else {
            format!("{} `{}`: {reason}", self.kind.words(), self.subject)
        }
    }
}

/// The weakenings among `changes`, each with `reason`.
pub fn weakenings(changes: &[Change], reason: &str) -> Vec<Weakening> {
    changes
        .iter()
        .filter_map(classify)
        .map(|weakening| Weakening {
            reason: reason.to_owned(),
            ..weakening
        })
        .collect()
}

/// Each weakening once, in the order first recorded.
pub fn distinct(found: &[Weakening]) -> Vec<&Weakening> {
    let mut seen = BTreeSet::new();
    found
        .iter()
        .filter(|weakening| {
            seen.insert((
                weakening.kind as u8,
                weakening.subject.as_str(),
                weakening.reason.as_str(),
            ))
        })
        .collect()
}

/// One line for a run's weakenings: `with 1 weakened check: removed criterion
/// `x`: why`. `None` when nothing weakened.
pub fn summary(found: &[Weakening]) -> Option<String> {
    let found = distinct(found);
    if found.is_empty() {
        return None;
    }
    let count = found.len();
    let each: Vec<String> = found.iter().map(|weakening| weakening.describe()).collect();
    Some(format!(
        "with {count} weakened check{}: {}",
        if count == 1 { "" } else { "s" },
        each.join("; ")
    ))
}

/// The gate modes of `after` that hold less than they did in `before`, and
/// the ones that hold the same or more, as [`Change`]s.
pub fn gate_changes(before: &GateModes, after: &GateModes) -> Vec<Change> {
    let mut changes = Vec::new();
    for class in GateClass::ALL {
        let (from, to) = (before.mode(class), after.mode(class));
        if from != to {
            changes.push(Change::GateMode {
                gate: class.as_str().to_owned(),
                from,
                to,
            });
        }
    }
    let named: BTreeSet<&str> = before
        .verifiers
        .iter()
        .chain(&after.verifiers)
        .map(|gate| gate.verifier.as_str())
        .collect();
    for verifier in named {
        let (from, to) = (
            before.requirement(GateClass::Verification, verifier),
            after.requirement(GateClass::Verification, verifier),
        );
        if from != to {
            changes.push(Change::GateMode {
                gate: format!("verification of {verifier}"),
                from,
                to,
            });
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gates::Gate;

    fn one(change: Change, reason: &str) -> Vec<String> {
        weakenings(&[change], reason)
            .iter()
            .map(Weakening::describe)
            .collect()
    }

    #[test]
    fn each_kind_of_weakening_is_named_with_its_reason() {
        let cases = [
            (
                Change::RemovedCriterion("pubsub-root-valid".into()),
                "removed criterion `pubsub-root-valid`: why",
            ),
            (
                Change::RemovedVerifier("lint".into()),
                "removed verifier `lint`: why",
            ),
            (
                Change::RemovedProperty {
                    verifier: "model".into(),
                    property: "no-lost-update".into(),
                },
                "removed property `model/no-lost-update`: why",
            ),
            (
                Change::ChangedVerifier("unit".into()),
                "changed verifier `unit`: why",
            ),
            (
                Change::GateMode {
                    gate: "criteria".into(),
                    from: GateMode::Error,
                    to: GateMode::Warning,
                },
                "relaxed gate `criteria error to warning`: why",
            ),
            (Change::Waiver("rule R1".into()), "waiver `rule R1`: why"),
            (
                Change::DroppedCriterion("c1".into()),
                "dropped criterion `c1`: why",
            ),
            (
                Change::EgressPastFindings("2 findings".into()),
                "sent past scanner findings `2 findings`: why",
            ),
            (
                Change::GateChange {
                    kind: "relaxed".into(),
                    subject: "ci.yml: retries 0 -> 3".into(),
                },
                "relaxed gate `ci.yml: retries 0 -> 3`: why",
            ),
            (
                Change::GateChange {
                    kind: "quarantine".into(),
                    subject: "t.rs: case_a".into(),
                },
                "waiver `t.rs: case_a`: why",
            ),
        ];
        for (change, said) in cases {
            assert_eq!(one(change.clone(), "why"), [said], "{change:?}");
        }
    }

    #[test]
    fn a_strengthening_or_neutral_change_is_not_a_weakening() {
        for change in [
            Change::AddedCriterion("c".into()),
            Change::AddedVerifier("v".into()),
            Change::AddedProperty {
                verifier: "v".into(),
                property: "p".into(),
            },
            Change::EnvironmentOrRunner("Containerfile".into()),
            Change::ScopeChanged,
            Change::GateMode {
                gate: "criteria".into(),
                from: GateMode::Warning,
                to: GateMode::Error,
            },
            Change::GateMode {
                gate: "criteria".into(),
                from: GateMode::Error,
                to: GateMode::Error,
            },
        ] {
            assert_eq!(classify(&change), None, "{change:?}");
        }
    }

    #[test]
    fn a_gate_that_drops_to_warning_or_off_weakens_and_one_that_rises_does_not() {
        let strict = GateModes::default();
        let warned = GateModes {
            criteria: Some(GateMode::Warning),
            verifiers: vec![Gate {
                verifier: "unit".into(),
                mode: GateMode::Off,
            }],
            ..GateModes::default()
        };
        let down: Vec<String> = weakenings(&gate_changes(&strict, &warned), "r")
            .iter()
            .map(Weakening::describe)
            .collect();
        assert_eq!(
            down,
            [
                "relaxed gate `criteria error to warning`: r",
                "relaxed gate `verification of unit error to off`: r"
            ]
        );
        assert!(weakenings(&gate_changes(&warned, &strict), "r").is_empty());
    }

    #[test]
    fn a_summary_counts_each_weakening_once() {
        let found = weakenings(
            &[
                Change::RemovedCriterion("a".into()),
                Change::RemovedCriterion("a".into()),
            ],
            "r",
        );
        assert_eq!(
            summary(&found).as_deref(),
            Some("with 1 weakened check: removed criterion `a`: r")
        );
        assert_eq!(summary(&[]), None);
    }
}
