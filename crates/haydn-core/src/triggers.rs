//! Triggers: one table from a condition the run record shows to the
//! guidance for it. A principle's rule is told inline, so the agent loads
//! nothing more; a technique is named, so the agent loads it when the
//! condition holds instead of when it remembers to.
//!
//! The conditions are read from facts the core already keeps: the criteria's
//! failed attempts, the journal, the declared comparisons, the verifiers'
//! paths, the disclosed weakenings and the declared generated outputs.
//! A correction has its owner already: the repeated-correction detector
//! names `haydn:prevent` when a correction is said twice, so it has no row. Nothing here detects anything new; this module only
//! says which guidance each of those facts calls for. Delivery is the
//! caller's: each condition is told once for a run (see
//! `coordinator::guidance`), so there is no nagging.

use crate::detect::CriterionFacts;
use crate::graph::paths_overlap;

/// What the run record shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    /// A criterion's check failed twice and nothing new was learned between.
    NoNewFact,
    /// A goal was recorded as the run's target.
    Target,
    /// A goal was recorded and a performance comparison is declared.
    MeasuredTarget,
    /// Open criteria whose verifiers cover disjoint paths.
    ParallelCriteria,
    /// A change that weakens how the work is judged was disclosed.
    Weakened,
    /// A path the repository declares as generated output changed.
    Interface,
}

/// One row: the condition, the name it is recorded under, and its guidance.
pub struct Row {
    pub condition: Condition,
    pub id: &'static str,
    pub guidance: &'static str,
}

/// The rule of the new-fact principle: one sentence that names the stop to
/// avoid. How to find the fact is the agent's; the principle's text has a
/// method to read when it wants one.
pub const NEW_FACT: &str = "A repeated attempt needs a new fact: test what both attempts assumed before changing the code.";

/// The rule of the preserve-consumers principle.
pub const PRESERVE_CONSUMERS: &str = "Keep what consumers rely on, including those outside the repository: list the observables and run the consumer query with `haydn:impact`; a published interface counts as used whatever the query says, and change one only with a migration, and disclose the break in the report.";

pub const TABLE: &[Row] = &[
    Row {
        condition: Condition::NoNewFact,
        id: "no_new_fact",
        guidance: NEW_FACT,
    },
    Row {
        condition: Condition::Target,
        id: "target",
        guidance: "The recorded target is pursued, not gated: attack what limits it and keep the best measured result. Compete attempts with `haydn:arena` only when two or more approaches are credible and only running them settles it; never relax a check to reach the target.",
    },
    Row {
        condition: Condition::MeasuredTarget,
        id: "measured_target",
        guidance: "The recorded target is a measure: judge each attempt with `haydn:performance` (a declared comparison; quote only what its report shows) and attack what limits the number. Compete attempts with `haydn:arena` only when two or more approaches are credible and only running them settles it; never relax a check to reach it.",
    },
    Row {
        condition: Condition::ParallelCriteria,
        id: "parallel_criteria",
        guidance: "Open criteria whose checks cover disjoint paths do not depend on each other. Split them with `haydn:parallel` (a run graph, one node per scope, landed one at a time) only when each slice repays a fresh agent's start-up reading and its report; carry small ones here, in turn.",
    },
    Row {
        condition: Condition::Weakened,
        id: "weakened",
        guidance: "A weakened check is a last resort, never a way to pass: restore the old expectation or tie the change to a requirement. The report names each weakening with its reason, and the run is not plainly verified.",
    },
    Row {
        condition: Condition::Interface,
        id: "interface",
        guidance: PRESERVE_CONSUMERS,
    },
];

impl Condition {
    pub fn row(self) -> &'static Row {
        TABLE
            .iter()
            .find(|row| row.condition == self)
            .expect("every condition has a row")
    }
}

/// The facts of a run's record that conditions read.
#[derive(Default)]
pub struct Facts<'a> {
    /// Open criteria with the finished failed attempts of their checks.
    pub criteria: &'a [CriterionFacts],
    /// How many attempts the run held when each journal entry and hypothesis
    /// was written: an entry between two attempts is a new fact.
    pub learned: &'a [u32],
    /// A goal was recorded with `log --tag target`.
    pub target: bool,
    /// The run declares a performance comparison.
    pub measure: bool,
    /// The paths each open criterion's verifier covers; empty for a
    /// criterion without a check, or a check that covers the repository.
    pub scopes: &'a [Vec<String>],
    /// A weakening was disclosed.
    pub weakened: bool,
    /// A path a declared generator owns was edited.
    pub interface: bool,
}

/// The conditions that hold, in table order.
pub fn observed(facts: &Facts) -> Vec<Condition> {
    let held = [
        (Condition::NoNewFact, no_new_fact(facts)),
        (Condition::Target, facts.target && !facts.measure),
        (Condition::MeasuredTarget, facts.target && facts.measure),
        (Condition::ParallelCriteria, independent(facts.scopes)),
        (Condition::Weakened, facts.weakened),
        (Condition::Interface, facts.interface),
    ];
    TABLE
        .iter()
        .filter(|row| {
            held.iter()
                .any(|(condition, holds)| *holds && *condition == row.condition)
        })
        .map(|row| row.condition)
        .collect()
}

/// A criterion whose two latest failed attempts have no journal entry or
/// hypothesis between them, by the run's attempt clock.
fn no_new_fact(facts: &Facts) -> bool {
    facts.criteria.iter().any(|criterion| {
        let [.., first, second] = criterion.failed.as_slice() else {
            return false;
        };
        !facts
            .learned
            .iter()
            .any(|&clock| clock > first.ordinal && clock <= second.ordinal)
    })
}

/// Two open criteria whose scopes name paths and share none.
fn independent(scopes: &[Vec<String>]) -> bool {
    let named: Vec<&Vec<String>> = scopes
        .iter()
        .filter(|scope| !scope.is_empty() && scope.iter().all(|path| !path.is_empty()))
        .collect();
    named.iter().enumerate().any(|(at, mine)| {
        named[at + 1..].iter().any(|theirs| {
            !mine
                .iter()
                .any(|path| theirs.iter().any(|other| paths_overlap(path, other)))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::FailedAttempt;

    fn criterion(id: &str, failed: &[u32]) -> CriterionFacts {
        CriterionFacts {
            id: id.to_owned(),
            met: false,
            failed: failed
                .iter()
                .map(|&ordinal| FailedAttempt {
                    ordinal,
                    id: format!("a{ordinal}"),
                })
                .collect(),
        }
    }

    fn scope(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|path| (*path).to_owned()).collect()
    }

    #[test]
    fn nothing_holds_without_a_condition() {
        assert!(observed(&Facts::default()).is_empty());
    }

    #[test]
    fn two_failures_with_nothing_learned_between_them_hold() {
        let criteria = [criterion("c", &[0, 1])];
        let facts = Facts {
            criteria: &criteria,
            ..Facts::default()
        };
        assert_eq!(observed(&facts), [Condition::NoNewFact]);
    }

    #[test]
    fn one_failure_does_not_hold() {
        let criteria = [criterion("c", &[0])];
        let facts = Facts {
            criteria: &criteria,
            ..Facts::default()
        };
        assert!(observed(&facts).is_empty());
    }

    #[test]
    fn an_entry_between_the_failures_is_a_new_fact() {
        let criteria = [criterion("c", &[0, 2])];
        for clock in [1, 2] {
            let facts = Facts {
                criteria: &criteria,
                learned: &[clock],
                ..Facts::default()
            };
            assert!(observed(&facts).is_empty(), "clock {clock}");
        }
    }

    #[test]
    fn an_entry_before_the_first_or_after_the_second_failure_is_not_between() {
        let criteria = [criterion("c", &[1, 2])];
        for clock in [0, 1, 3] {
            let facts = Facts {
                criteria: &criteria,
                learned: &[clock],
                ..Facts::default()
            };
            assert_eq!(observed(&facts), [Condition::NoNewFact], "clock {clock}");
        }
    }

    #[test]
    fn only_the_latest_two_failures_are_judged() {
        let criteria = [criterion("c", &[0, 2, 3])];
        let facts = Facts {
            criteria: &criteria,
            learned: &[1],
            ..Facts::default()
        };
        assert_eq!(observed(&facts), [Condition::NoNewFact]);
    }

    #[test]
    fn a_target_names_the_arena_and_a_measured_one_the_comparison_too() {
        let plain = Facts {
            target: true,
            ..Facts::default()
        };
        assert_eq!(observed(&plain), [Condition::Target]);
        let measured = Facts {
            target: true,
            measure: true,
            ..Facts::default()
        };
        assert_eq!(observed(&measured), [Condition::MeasuredTarget]);
        assert!(Condition::Target.row().guidance.contains("haydn:arena"));
        let text = Condition::MeasuredTarget.row().guidance;
        assert!(text.contains("haydn:arena") && text.contains("haydn:performance"));
        assert!(
            observed(&Facts {
                measure: true,
                ..Facts::default()
            })
            .is_empty()
        );
    }

    #[test]
    fn criteria_over_disjoint_paths_are_independent() {
        let scopes = [scope(&["crates/a"]), scope(&["crates/b"])];
        let facts = Facts {
            scopes: &scopes,
            ..Facts::default()
        };
        assert_eq!(observed(&facts), [Condition::ParallelCriteria]);
        assert!(
            Condition::ParallelCriteria
                .row()
                .guidance
                .contains("haydn:parallel")
        );
    }

    #[test]
    fn overlapping_unnamed_or_single_scopes_are_not_independent() {
        for scopes in [
            vec![scope(&["crates/a"]), scope(&["crates/a/src"])],
            vec![scope(&["crates/a"]), scope(&[])],
            vec![scope(&["crates/a"]), scope(&[""])],
            vec![scope(&["crates/a"])],
            vec![scope(&["crates/a", "docs"]), scope(&["docs/x", "crates/b"])],
        ] {
            let facts = Facts {
                scopes: &scopes,
                ..Facts::default()
            };
            assert!(observed(&facts).is_empty(), "{scopes:?}");
        }
    }

    #[test]
    fn a_weakening_and_an_interface_each_hold_alone() {
        let weakened = Facts {
            weakened: true,
            ..Facts::default()
        };
        assert_eq!(observed(&weakened), [Condition::Weakened]);
        let interface = Facts {
            interface: true,
            ..Facts::default()
        };
        assert_eq!(observed(&interface), [Condition::Interface]);
        assert!(Condition::Interface.row().guidance.contains("haydn:impact"));
    }

    #[test]
    fn delegation_is_named_for_when_it_pays_never_as_a_standing_order() {
        for condition in [
            Condition::Target,
            Condition::MeasuredTarget,
            Condition::ParallelCriteria,
        ] {
            let text = condition.row().guidance;
            assert!(text.contains("only when"), "{text}");
            for order in ["start competing", "carry them in parallel"] {
                assert!(!text.contains(order), "{text}");
            }
        }
        assert!(
            Condition::Target
                .row()
                .guidance
                .contains("two or more approaches are credible")
        );
        assert!(
            Condition::ParallelCriteria
                .row()
                .guidance
                .contains("repays")
        );
    }

    #[test]
    fn every_row_is_one_or_two_sentences_with_a_unique_id() {
        let mut ids = std::collections::BTreeSet::new();
        for row in TABLE {
            assert!(ids.insert(row.id), "{} repeats", row.id);
            assert_eq!(row.condition.row().id, row.id);
            let sentences = row.guidance.matches(". ").count() + 1;
            assert!(sentences <= 2, "{}: {sentences} sentences", row.id);
        }
    }
}
