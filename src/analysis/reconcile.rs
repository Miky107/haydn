//! Reconcile declared-unit observations that several providers report for
//! one file on one snapshot. Exact `(symbol, span)` matches agree; units
//! linked by a shared span or a shared symbol but differing in the other
//! form one conflict. A unit only some providers report is negative
//! evidence only against a provider that parsed the file.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::Serialize;

use crate::syntax_protocol::{Coverage, Span};

/// Who reported an inventory.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
pub struct Observer {
    pub source: ObserverSource,
    pub name: String,
    pub version: String,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verifier: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ObserverSource {
    BundledUnits,
    RepositoryReceipt,
    ProposalReceipt,
    LanguageServer,
}

/// One provider's units for one file; `coverage` is `None` when the
/// provider did not report the file.
pub struct Inventory {
    pub observer: Observer,
    pub coverage: Option<Coverage>,
    pub units: Vec<(Vec<String>, Span)>,
}

#[derive(Serialize, JsonSchema)]
pub struct SideReconciliation {
    pub observers: Vec<ObserverCoverage>,
    pub agreed: Vec<Agreement>,
    pub partial: Vec<Partial>,
    pub conflicts: Vec<Conflict>,
}

#[derive(Serialize, JsonSchema)]
pub struct ObserverCoverage {
    pub observer: Observer,
    pub coverage: Option<Coverage>,
}

/// A unit at least two providers, and every one that parsed the file,
/// report identically.
#[derive(Serialize, JsonSchema)]
pub struct Agreement {
    pub symbol: Vec<String>,
    pub span: Span,
    pub observers: Vec<Observer>,
}

/// A unit only some providers report, with how each other provider's
/// silence counts.
#[derive(Serialize, JsonSchema)]
pub struct Partial {
    pub symbol: Vec<String>,
    pub span: Span,
    pub observers: Vec<Observer>,
    pub silent: Vec<Silence>,
}

#[derive(Serialize, JsonSchema)]
pub struct Silence {
    pub observer: Observer,
    pub status: SilenceStatus,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SilenceStatus {
    /// The provider parsed the file and did not report the unit.
    OmittedUnderCoverage,
    /// The provider's coverage of the file cannot establish absence.
    OutsideCoverage,
}

/// Observations that share a span or a symbol but disagree on the other.
#[derive(Serialize, JsonSchema)]
pub struct Conflict {
    pub reasons: Vec<ConflictReason>,
    pub observations: Vec<Observation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConflictReason {
    SymbolDiffers,
    SpanDiffers,
    DuplicateWithinProvider,
}

#[derive(Serialize, JsonSchema)]
pub struct Observation {
    pub symbol: Vec<String>,
    pub span: Span,
    pub observers: Vec<Observer>,
}

type Key = (Vec<String>, Span);

pub fn reconcile(mut inventories: Vec<Inventory>) -> SideReconciliation {
    inventories.sort_by(|left, right| left.observer.cmp(&right.observer));
    let parsing: Vec<usize> = (0..inventories.len())
        .filter(|index| inventories[*index].coverage == Some(Coverage::Parsed))
        .collect();
    let mut keys = BTreeMap::<Key, BTreeSet<usize>>::new();
    let mut duplicates = BTreeSet::<Key>::new();
    for index in &parsing {
        let mut seen = BTreeMap::<&[String], &Span>::new();
        for (symbol, span) in &inventories[*index].units {
            if let Some(previous) = seen.insert(symbol, span) {
                duplicates.insert((symbol.clone(), *previous));
                duplicates.insert((symbol.clone(), *span));
            }
            keys.entry((symbol.clone(), *span))
                .or_default()
                .insert(*index);
        }
    }
    let ordered: Vec<&Key> = keys.keys().collect();
    let mut parent: Vec<usize> = (0..ordered.len()).collect();
    fn root(parent: &mut [usize], mut node: usize) -> usize {
        while parent[node] != node {
            parent[node] = parent[parent[node]];
            node = parent[node];
        }
        node
    }
    let mut by_symbol = BTreeMap::<&[String], usize>::new();
    let mut by_span = BTreeMap::<Span, usize>::new();
    for (index, (symbol, span)) in ordered.iter().enumerate() {
        for first in [
            *by_symbol.entry(symbol.as_slice()).or_insert(index),
            *by_span.entry(*span).or_insert(index),
        ] {
            let (left, right) = (root(&mut parent, first), root(&mut parent, index));
            parent[left.max(right)] = left.min(right);
        }
    }
    let mut groups = BTreeMap::<usize, Vec<usize>>::new();
    for index in 0..ordered.len() {
        groups
            .entry(root(&mut parent, index))
            .or_default()
            .push(index);
    }
    let observers = |indices: &BTreeSet<usize>| {
        indices
            .iter()
            .map(|index| inventories[*index].observer.clone())
            .collect::<Vec<_>>()
    };
    let mut result = SideReconciliation {
        observers: inventories
            .iter()
            .map(|inventory| ObserverCoverage {
                observer: inventory.observer.clone(),
                coverage: inventory.coverage,
            })
            .collect(),
        agreed: Vec::new(),
        partial: Vec::new(),
        conflicts: Vec::new(),
    };
    for members in groups.into_values() {
        if let [only] = members.as_slice() {
            let key = ordered[*only];
            let reporters = &keys[key];
            if reporters.len() > 1 && reporters.len() == parsing.len() {
                result.agreed.push(Agreement {
                    symbol: key.0.clone(),
                    span: key.1,
                    observers: observers(reporters),
                });
                continue;
            }
            result.partial.push(Partial {
                symbol: key.0.clone(),
                span: key.1,
                observers: observers(reporters),
                silent: (0..inventories.len())
                    .filter(|index| !reporters.contains(index))
                    .map(|index| Silence {
                        observer: inventories[index].observer.clone(),
                        status: if inventories[index].coverage == Some(Coverage::Parsed) {
                            SilenceStatus::OmittedUnderCoverage
                        } else {
                            SilenceStatus::OutsideCoverage
                        },
                    })
                    .collect(),
            });
            continue;
        }
        let mut reasons = BTreeSet::new();
        let group: Vec<&Key> = members.iter().map(|index| ordered[*index]).collect();
        for (position, left) in group.iter().enumerate() {
            for right in &group[position + 1..] {
                if left.0 == right.0 {
                    reasons.insert(ConflictReason::SpanDiffers);
                }
                if left.1 == right.1 {
                    reasons.insert(ConflictReason::SymbolDiffers);
                }
            }
            if duplicates.contains(*left) {
                reasons.insert(ConflictReason::DuplicateWithinProvider);
            }
        }
        result.conflicts.push(Conflict {
            reasons: reasons.into_iter().collect(),
            observations: group
                .into_iter()
                .map(|key| Observation {
                    symbol: key.0.clone(),
                    span: key.1,
                    observers: observers(&keys[key]),
                })
                .collect(),
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(start: usize, end: usize) -> Span {
        Span {
            start_byte: start,
            end_byte: end,
            start_line: 1,
            end_line: 1,
        }
    }

    fn observer(source: ObserverSource, name: &str) -> Observer {
        Observer {
            source,
            name: name.to_owned(),
            version: "1".to_owned(),
            method: "units".to_owned(),
            verifier: None,
        }
    }

    fn inventory(
        source: ObserverSource,
        name: &str,
        coverage: Option<Coverage>,
        units: &[(&str, usize, usize)],
    ) -> Inventory {
        Inventory {
            observer: observer(source, name),
            coverage,
            units: units
                .iter()
                .map(|(symbol, start, end)| (vec![(*symbol).to_owned()], span(*start, *end)))
                .collect(),
        }
    }

    /// A language-server stand-in: the real clangd adapter only answers
    /// single definition queries, so inventories here are fixed data.
    fn definitions(units: &[(&str, usize, usize)]) -> Inventory {
        inventory(
            ObserverSource::LanguageServer,
            "fake-definitions",
            Some(Coverage::Parsed),
            units,
        )
    }

    #[test]
    fn agreements_conflicts_and_coverage_are_separated() {
        let result = reconcile(vec![
            definitions(&[("run", 0, 10), ("stop", 20, 30), ("only", 40, 50)]),
            inventory(
                ObserverSource::BundledUnits,
                "bundled",
                Some(Coverage::Parsed),
                &[("run", 0, 10), ("stop", 20, 31), ("main", 60, 70)],
            ),
            inventory(
                ObserverSource::RepositoryReceipt,
                "repo",
                Some(Coverage::Parsed),
                &[("run", 0, 10), ("halt", 20, 30)],
            ),
        ]);
        let symbols = |items: Vec<&Vec<String>>| {
            items
                .into_iter()
                .map(|symbol| symbol.join("::"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            symbols(result.agreed.iter().map(|item| &item.symbol).collect()),
            ["run"]
        );
        assert_eq!(result.agreed[0].observers.len(), 3);
        assert_eq!(
            symbols(result.partial.iter().map(|item| &item.symbol).collect()),
            ["main", "only"]
        );
        assert!(result.partial.iter().all(|item| {
            item.silent.len() == 2
                && item
                    .silent
                    .iter()
                    .all(|silence| matches!(silence.status, SilenceStatus::OmittedUnderCoverage))
        }));
        assert_eq!(result.conflicts.len(), 1);
        assert_eq!(
            result.conflicts[0].reasons,
            [ConflictReason::SymbolDiffers, ConflictReason::SpanDiffers]
        );
        assert_eq!(result.conflicts[0].observations.len(), 3);
    }

    #[test]
    fn silence_outside_coverage_is_not_negative_evidence() {
        let result = reconcile(vec![
            inventory(
                ObserverSource::BundledUnits,
                "bundled",
                Some(Coverage::SyntaxError),
                &[],
            ),
            inventory(ObserverSource::RepositoryReceipt, "unreported", None, &[]),
            definitions(&[("run", 0, 10), ("run", 12, 20)]),
        ]);
        assert!(result.agreed.is_empty() && result.partial.is_empty());
        assert_eq!(
            result.conflicts[0].reasons,
            [
                ConflictReason::SpanDiffers,
                ConflictReason::DuplicateWithinProvider
            ]
        );
        let alone = reconcile(vec![
            inventory(
                ObserverSource::BundledUnits,
                "bundled",
                Some(Coverage::GrammarUnavailable),
                &[],
            ),
            definitions(&[("run", 0, 10)]),
        ]);
        assert!(alone.agreed.is_empty());
        assert!(matches!(
            alone.partial[0].silent[0].status,
            SilenceStatus::OutsideCoverage
        ));
    }
}
