//! The case model (ADR 0092): the one place a case-level result lives.
//!
//! A case is a named unit of a verifier's work with an outcome of pass,
//! fail, skip or error. Haydn's metrics format, JUnit XML and any later
//! format map their input into [`Results`]; every rule about evidence,
//! flakiness and regressions reads only this model, so the same cases give
//! the same verdict whichever format carried them. Nothing here knows a
//! language or a test framework.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Context, Debt, Delta as AnyDelta, Improvements, Listing, Parts, Regression, Totals};
use crate::Result;

/// What one case did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Pass,
    Fail,
    Skip,
    /// The case could not finish: its own error, not an assertion.
    Error,
}

impl Outcome {
    pub fn parse(word: &str) -> Option<Self> {
        Some(match word {
            "pass" => Self::Pass,
            "fail" => Self::Fail,
            "skip" => Self::Skip,
            "error" => Self::Error,
            _ => return None,
        })
    }

    /// Fail and error both mean the case did not pass.
    pub fn failing(self) -> bool {
        matches!(self, Self::Fail | Self::Error)
    }

    /// Whether the case ran: a skipped case did not.
    pub fn ran(self) -> bool {
        self != Self::Skip
    }

    fn status(self) -> Status {
        match self {
            Self::Pass => Status::Passed,
            Self::Skip => Status::Skipped,
            Self::Fail | Self::Error => Status::Failed,
        }
    }

    fn rank(self) -> u8 {
        match self {
            Self::Pass => 0,
            Self::Skip => 1,
            Self::Fail => 2,
            Self::Error => 3,
        }
    }
}

/// A case as a format reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Case {
    pub name: String,
    pub outcome: Outcome,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Passed,
    Skipped,
    Failed,
}

#[derive(Debug, Clone, Copy)]
struct Observed {
    outcome: Outcome,
    instances: usize,
}

/// Every case a report holds, by name, with the worst outcome among its
/// instances and how many instances there are.
#[derive(Debug, Clone, Default)]
pub struct Results {
    cases: BTreeMap<String, Observed>,
    /// The run count the report states; derived from the cases otherwise.
    declared_run: Option<usize>,
}

impl Results {
    /// `declared_run` is the run count a format states beside its cases.
    pub fn new(cases: impl IntoIterator<Item = Case>, declared_run: Option<usize>) -> Result<Self> {
        let mut found: BTreeMap<String, Observed> = BTreeMap::new();
        for case in cases {
            let seen = found.entry(case.name).or_insert(Observed {
                outcome: case.outcome,
                instances: 0,
            });
            if case.outcome.rank() > seen.outcome.rank() {
                seen.outcome = case.outcome;
            }
            seen.instances += 1;
        }
        let results = Self {
            cases: found,
            declared_run,
        };
        if let Some(declared) = declared_run {
            let listed = results.listed_run();
            if declared < listed {
                return Err(format!(
                    "the report states {declared} cases run and lists {listed} that ran"
                )
                .into());
            }
        }
        Ok(results)
    }

    fn listed_run(&self) -> usize {
        self.cases
            .values()
            .filter(|observed| observed.outcome.ran())
            .map(|observed| observed.instances)
            .sum()
    }

    /// How many cases ran: the stated count, else the listed cases that did
    /// not skip.
    pub fn run_count(&self) -> usize {
        self.declared_run.unwrap_or_else(|| self.listed_run())
    }

    pub fn outcome(&self, name: &str) -> Option<Outcome> {
        self.cases.get(name).map(|observed| observed.outcome)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.cases.keys().map(String::as_str)
    }

    /// The names of the cases that did not pass or skip.
    pub fn failing(&self) -> Vec<String> {
        self.cases
            .iter()
            .filter(|(_, observed)| observed.outcome.failing())
            .map(|(name, _)| name.clone())
            .collect()
    }

    pub fn len(&self) -> usize {
        self.cases.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cases.is_empty()
    }

    fn count(&self, status: Status) -> f64 {
        self.cases
            .values()
            .filter(|observed| observed.outcome.status() == status)
            .count() as f64
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Delta {
    /// Cases the base report has and the candidate does not.
    pub disappeared: Listing<String>,
    /// Cases whose status changed to one other than passed.
    pub worsened: Listing<Worsened>,
    /// Cases only the candidate has.
    pub added: Listing<Added>,
    /// Cases that stopped failing or skipping.
    pub improved: Listing<String>,
    pub unchanged: usize,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Worsened {
    pub case: String,
    pub base: Status,
    pub candidate: Status,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Added {
    pub case: String,
    pub status: Status,
}

/// What case results contribute to an evaluation.
pub(super) struct CaseParts {
    pub delta: Delta,
    pub regressions: Vec<Regression>,
    pub debts: Vec<Debt>,
    pub improvements: Improvements,
    pub totals: Totals,
}

/// Compare the candidate's cases with the base's. A case that disappeared,
/// fewer instances of a case, or a case neither what it was nor passed is a
/// regression; a newly skipped case is a debt.
pub(super) fn compare(base: &Results, candidate: &Results, context: &Context<'_>) -> CaseParts {
    let (mut disappeared, mut worsened, mut added, mut improved) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut regressions = Vec::new();
    let mut unchanged = 0;
    for (name, before) in &base.cases {
        let Some(after) = candidate.cases.get(name) else {
            regressions.push(Regression::new(
                name,
                "case_disappeared",
                "the base report has this case and the candidate report does not",
            ));
            disappeared.push(name.clone());
            continue;
        };
        if after.instances < before.instances {
            regressions.push(Regression::new(
                name,
                "instances_disappeared",
                format!(
                    "{} instances of this case in the base report, {} in the candidate",
                    before.instances, after.instances
                ),
            ));
        }
        let (was, now) = (before.outcome.status(), after.outcome.status());
        if now == was {
            unchanged += 1;
        } else if now == Status::Passed {
            improved.push(name.clone());
        } else {
            regressions.push(Regression::new(
                name,
                "case_worsened",
                format!(
                    "{} in the base report, {} in the candidate",
                    word(was),
                    word(now)
                ),
            ));
            worsened.push(Worsened {
                case: name.clone(),
                base: was,
                candidate: now,
            });
        }
    }
    for (name, after) in &candidate.cases {
        if !base.cases.contains_key(name) {
            added.push(Added {
                case: name.clone(),
                status: after.outcome.status(),
            });
        }
    }
    // The bar: no case skipped that the base did not skip.
    let debts = candidate
        .cases
        .iter()
        .filter(|(name, after)| {
            after.outcome.status() == Status::Skipped
                && base
                    .cases
                    .get(*name)
                    .is_none_or(|before| before.outcome.status() != Status::Skipped)
        })
        .map(|(name, _)| Debt {
            id: format!("junit:{name}"),
            unit: name.clone(),
            detail: "a case the candidate skips and the base did not".to_owned(),
            value: "skipped".to_owned(),
        })
        .skip(context.bars.skipped())
        .collect();
    CaseParts {
        totals: Totals {
            lower: BTreeMap::from([
                ("failed".to_owned(), candidate.count(Status::Failed)),
                ("skipped".to_owned(), candidate.count(Status::Skipped)),
            ]),
            higher: BTreeMap::from([("cases".to_owned(), candidate.len() as f64)]),
        },
        improvements: Improvements {
            cases_added: added.len(),
            cases_fixed: improved.len(),
            ..Improvements::default()
        },
        delta: Delta {
            disappeared: Listing::new(disappeared),
            worsened: Listing::new(worsened),
            added: Listing::new(added),
            improved: Listing::new(improved),
            unchanged,
        },
        regressions,
        debts,
    }
}

impl CaseParts {
    pub(super) fn into_parts(self) -> Parts {
        Parts {
            delta: AnyDelta::Junit(self.delta),
            regressions: self.regressions,
            debts: self.debts,
            improvements: self.improvements,
            totals: self.totals,
        }
    }
}

fn word(status: Status) -> &'static str {
    match status {
        Status::Passed => "passed",
        Status::Skipped => "skipped",
        Status::Failed => "failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn results(cases: &[(&str, Outcome)]) -> Results {
        Results::new(
            cases.iter().map(|(name, outcome)| Case {
                name: (*name).to_owned(),
                outcome: *outcome,
            }),
            None,
        )
        .unwrap()
    }

    #[test]
    fn the_run_count_excludes_skips_and_counts_instances() {
        let found = results(&[
            ("a", Outcome::Pass),
            ("a", Outcome::Pass),
            ("b", Outcome::Skip),
            ("c", Outcome::Error),
        ]);
        assert_eq!(found.run_count(), 3);
        assert_eq!(found.len(), 3);
        assert_eq!(found.failing(), ["c"]);
    }

    #[test]
    fn a_stated_run_count_wins_but_cannot_undercount_the_listed_cases() {
        let case = |name: &str| Case {
            name: name.to_owned(),
            outcome: Outcome::Pass,
        };
        assert_eq!(Results::new([case("a")], Some(40)).unwrap().run_count(), 40);
        assert!(Results::new([case("a"), case("b")], Some(1)).is_err());
        assert_eq!(Results::new([], Some(0)).unwrap().run_count(), 0);
    }

    #[test]
    fn a_repeated_case_keeps_its_worst_outcome() {
        let found = results(&[("a", Outcome::Pass), ("a", Outcome::Fail)]);
        assert_eq!(found.outcome("a"), Some(Outcome::Fail));
    }
}
