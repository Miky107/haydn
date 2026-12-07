//! The self-audit a worker's handoff carries (ADR 0102): what was asked, done,
//! verified (each with a receipt id), unverified and skipped. Haydn checks the
//! claims against the run: a "verified" item needs a passing receipt of that
//! run, and an open criterion nobody accounted for is added to "unverified".

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SelfAudit {
    /// What the assignment asked for.
    #[serde(default)]
    pub asked: Vec<String>,
    /// What was done.
    #[serde(default)]
    pub done: Vec<String>,
    /// Claims, each backed by a receipt id of the run.
    #[serde(default)]
    pub verified: Vec<Verified>,
    /// What no receipt shows, with what Haydn moved or added marked.
    #[serde(default)]
    pub unverified: Vec<Unverified>,
    /// What was left out, and why.
    #[serde(default)]
    pub skipped: Vec<String>,
    /// Changes that weakened how the work is judged, each with its reason
    /// (ADR 0106). Haydn fills it from the run; a run with any is verified
    /// with them, never plainly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weakened: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Verified {
    pub claim: String,
    /// The attempt id whose receipt shows it.
    pub receipt: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Unverified {
    pub claim: String,
    /// Set when Haydn moved or added the item, with the reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marked: Option<String>,
}

/// What the run shows of a receipt id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Receipt {
    Passed,
    Failed,
}

/// Check `audit` against the run's receipts (by attempt id) and the ids of
/// its open criteria.
pub fn check(
    audit: SelfAudit,
    receipts: &BTreeMap<String, Receipt>,
    open_criteria: &[String],
    weakened: &[String],
) -> SelfAudit {
    let mut checked = SelfAudit {
        verified: Vec::new(),
        weakened: weakened.to_vec(),
        ..audit
    };
    for item in audit.verified {
        let marked = match receipts.get(&item.receipt) {
            Some(Receipt::Passed) => {
                checked.verified.push(item);
                continue;
            }
            Some(Receipt::Failed) => {
                format!("moved from verified: receipt {} failed", item.receipt)
            }
            None => format!(
                "moved from verified: {} is no receipt of this run",
                item.receipt
            ),
        };
        checked.unverified.push(Unverified {
            claim: item.claim,
            marked: Some(marked),
        });
    }
    for id in open_criteria {
        let accounted = checked
            .unverified
            .iter()
            .any(|item| item.claim.contains(id));
        if !accounted {
            checked.unverified.push(Unverified {
                claim: format!("criterion {id}"),
                marked: Some(format!("added: criterion {id} has no evidence")),
            });
        }
    }
    checked
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audit(verified: &[(&str, &str)], unverified: &[&str]) -> SelfAudit {
        SelfAudit {
            verified: verified
                .iter()
                .map(|(claim, receipt)| Verified {
                    claim: (*claim).into(),
                    receipt: (*receipt).into(),
                })
                .collect(),
            unverified: unverified
                .iter()
                .map(|claim| Unverified {
                    claim: (*claim).into(),
                    marked: None,
                })
                .collect(),
            ..Default::default()
        }
    }

    fn receipts() -> BTreeMap<String, Receipt> {
        BTreeMap::from([
            ("ok".to_owned(), Receipt::Passed),
            ("bad".to_owned(), Receipt::Failed),
        ])
    }

    #[test]
    fn a_weakened_run_names_each_weakening_beside_its_verified_claims() {
        let weakened = ["removed criterion `c`: why".to_owned()];
        let checked = check(
            audit(&[("tests pass", "ok")], &[]),
            &receipts(),
            &[],
            &weakened,
        );
        assert_eq!(checked.verified.len(), 1);
        assert_eq!(checked.weakened, weakened);
    }

    #[test]
    fn a_claim_with_a_passing_receipt_stays_verified() {
        let checked = check(audit(&[("tests pass", "ok")], &[]), &receipts(), &[], &[]);
        assert_eq!(checked.verified.len(), 1);
        assert!(checked.unverified.is_empty());
    }

    #[test]
    fn a_claim_without_a_receipt_of_the_run_moves_to_unverified_and_is_marked() {
        let checked = check(audit(&[("it works", "ghost")], &[]), &receipts(), &[], &[]);
        assert!(checked.verified.is_empty());
        assert_eq!(checked.unverified[0].claim, "it works");
        assert!(
            checked.unverified[0]
                .marked
                .as_deref()
                .unwrap()
                .contains("ghost is no receipt of this run")
        );
    }

    #[test]
    fn a_claim_whose_receipt_failed_moves_too() {
        let checked = check(audit(&[("it works", "bad")], &[]), &receipts(), &[], &[]);
        assert!(checked.verified.is_empty());
        assert!(
            checked.unverified[0]
                .marked
                .as_deref()
                .unwrap()
                .contains("failed")
        );
    }

    #[test]
    fn an_open_criterion_nobody_listed_is_added_but_a_listed_one_is_not() {
        let open = ["c1".to_owned(), "c2".to_owned()];
        let checked = check(audit(&[], &["c1 needs a browser"]), &receipts(), &open, &[]);
        assert_eq!(checked.unverified.len(), 2);
        assert_eq!(checked.unverified[0].marked, None);
        assert!(
            checked.unverified[1]
                .marked
                .as_deref()
                .unwrap()
                .contains("c2")
        );
    }
}
