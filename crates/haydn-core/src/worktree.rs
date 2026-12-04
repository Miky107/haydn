//! Worktree binding: the checkout and branch a run opened in, and where
//! work has drifted from them since. The `worktree` gate decides whether
//! a drift holds delivery, is only reported, or is ignored.

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Where a checkout stands.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub struct Checkout {
    /// The checkout's top-level directory.
    pub path: PathBuf,
    /// The checked-out branch; absent on a detached head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The repository's default branch, when it can be told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    /// The object store every checkout of the repository shares.
    pub common_dir: PathBuf,
    /// The commit checked out when the checkout was read; absent on an
    /// unborn branch. A run keeps the one it opened on, so a renamed branch
    /// can still be recognised by ancestry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
}

impl Checkout {
    /// Another checkout of the same repository.
    pub fn sibling_of(&self, other: &Checkout) -> bool {
        self.common_dir == other.common_dir && self.path != other.path
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Drift {
    /// The work happens on the repository's default branch.
    DefaultBranch,
    /// The bound checkout now has another branch, or none, checked out;
    /// moving from the default branch to a branch of its own is not drift.
    BranchChanged,
    /// The work happens in another checkout of the repository.
    OtherCheckout,
    /// The bound checkout can no longer be read.
    CheckoutUnavailable,
}

impl Drift {
    pub fn as_str(self) -> &'static str {
        match self {
            Drift::DefaultBranch => "default_branch",
            Drift::BranchChanged => "branch_changed",
            Drift::OtherCheckout => "other_checkout",
            Drift::CheckoutUnavailable => "checkout_unavailable",
        }
    }
}

/// One way the work has drifted from the run's checkout.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub struct WorktreeIssue {
    pub reason: Drift,
    pub detail: String,
}

/// Compare the checkout a run is bound to with the one the work happens
/// in now; `None` when that checkout cannot be read.
pub fn assess(bound: &Checkout, now: Option<&Checkout>) -> Vec<WorktreeIssue> {
    let issue = |reason, detail: String| WorktreeIssue { reason, detail };
    let Some(now) = now else {
        return vec![issue(
            Drift::CheckoutUnavailable,
            format!("{} is no longer a readable checkout", bound.path.display()),
        )];
    };
    let default = now
        .default_branch
        .as_ref()
        .or(bound.default_branch.as_ref());
    // A run opened on the default branch is told to leave it for a branch
    // of its own in the same checkout, so that move is not drift.
    let opened_on_default = bound
        .branch
        .as_ref()
        .is_some_and(|name| Some(name) == default);
    let moved_off_default = opened_on_default
        && now
            .branch
            .as_ref()
            .is_some_and(|name| Some(name) != default);
    let mut issues = Vec::new();
    if now.path != bound.path {
        issues.push(issue(
            Drift::OtherCheckout,
            format!(
                "the run is bound to {} but the work happens in {}",
                bound.path.display(),
                now.path.display()
            ),
        ));
    } else if now.branch != bound.branch && !moved_off_default {
        issues.push(issue(
            Drift::BranchChanged,
            format!(
                "the run opened on {} and the checkout is now on {}",
                branch(&bound.branch),
                branch(&now.branch)
            ),
        ));
    }
    if let Some(current) = now.branch.as_ref().filter(|name| Some(*name) == default) {
        issues.push(issue(
            Drift::DefaultBranch,
            format!("{current} is the repository's default branch"),
        ));
    }
    issues
}

fn branch(name: &Option<String>) -> &str {
    name.as_deref().unwrap_or("a detached head")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkout(path: &str, branch: Option<&str>) -> Checkout {
        Checkout {
            path: path.into(),
            branch: branch.map(str::to_owned),
            default_branch: Some("main".into()),
            common_dir: "/r/.git".into(),
            head: None,
        }
    }

    fn reasons(bound: &Checkout, now: Option<&Checkout>) -> Vec<Drift> {
        assess(bound, now)
            .into_iter()
            .map(|issue| issue.reason)
            .collect()
    }

    #[test]
    fn drifts_are_named_against_the_bound_checkout() {
        let bound = checkout("/r", Some("topic"));
        assert!(reasons(&bound, Some(&bound)).is_empty());
        assert_eq!(
            reasons(&bound, Some(&checkout("/r", Some("main")))),
            [Drift::BranchChanged, Drift::DefaultBranch]
        );
        assert_eq!(
            reasons(&bound, Some(&checkout("/w", Some("topic")))),
            [Drift::OtherCheckout]
        );
        assert_eq!(
            reasons(&bound, Some(&checkout("/r", None))),
            [Drift::BranchChanged]
        );
        assert_eq!(reasons(&bound, None), [Drift::CheckoutUnavailable]);
        let on_main = checkout("/r", Some("main"));
        assert_eq!(reasons(&on_main, Some(&on_main)), [Drift::DefaultBranch]);
        assert!(reasons(&on_main, Some(&checkout("/r", Some("topic")))).is_empty());
        assert_eq!(
            reasons(&on_main, Some(&checkout("/r", None))),
            [Drift::BranchChanged]
        );
        // Only the default branch is left freely; any other branch is held.
        let on_task = checkout("/r", Some("task/a"));
        assert_eq!(
            reasons(&on_task, Some(&checkout("/r", Some("task/b")))),
            [Drift::BranchChanged]
        );
        assert_eq!(
            reasons(&on_main, Some(&checkout("/w", Some("task/a")))),
            [Drift::OtherCheckout]
        );
        assert!(checkout("/w", None).sibling_of(&bound));
        assert!(!bound.sibling_of(&bound));
    }
}
