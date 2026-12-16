//! Unattended work (ADR 0089): the rules that keep an agent going toward
//! its criteria when the user said they are away, and that stop only at the
//! user's own action.
//!
//! Everything here is a pure function over values the caller reads from the
//! run, the store and the repository ([ADR 0052]); it reads no clock and
//! touches no file or process. The caller supplies the facts ([`Autonomy`]),
//! the recorded events carry the user's words, and each function returns a
//! [`Verdict`] or a list of paths.
//!
//! [ADR 0052]: https://example.invalid/0052

use std::collections::BTreeSet;
use std::path::Path;

use crate::detect::{Event, Observation, RulingSource};

/// The tag of a ruling that puts the run on its own: the user said they are
/// away and the work should go on to its criteria.
pub const UNATTENDED: &str = "unattended";
/// The tag of a ruling that ends it: the user is back.
pub const ATTENDED: &str = "attended";
/// The tag of a journal entry in which the agent reports a problem with the
/// task or the environment that it must not work past: access that was
/// withheld, a credential, a denial. It is a report, never a question: the
/// run's report lists it, and nobody answers during the run.
pub const BLOCKER: &str = "blocker";
/// Rounds of checks that must move nothing before a plateau is named, when
/// the policy does not say.
pub const DEFAULT_PLATEAU_ROUNDS: u32 = 3;

/// What only the user can do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitingKind {
    /// The change waits for people at the provider: a review or the merge.
    Merge,
    /// The working tree holds a conflict that needs a rebase the user decides.
    Conflict,
    /// A pause the user asked for.
    Hold,
}

impl Waiting {}

/// One thing the run waits on the user for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub kind: WaitingKind,
    /// What it is, in one line: the conflict, the hold.
    pub what: String,
}

/// One finished check of an open criterion, in the order they ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Round {
    pub attempt: String,
    pub criterion: String,
    /// The check moved toward green: it was red and is green, it is red
    /// with fewer failing cases, or a declared report improved.
    pub moved: bool,
}

/// Work another unit owns: an assignment or a graph node with writes, or
/// another run on its own branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    pub owner: String,
    pub writes: Vec<String>,
}

/// What the unattended rules read about a run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Autonomy {
    /// The next step, in one line: from `graph next` when the run has ready
    /// nodes, else from `continue`.
    pub next: Option<String>,
    /// What waits on the user.
    pub waiting: Vec<Waiting>,
    /// The finished checks of open criteria, oldest first.
    pub rounds: Vec<Round>,
    /// Flat rounds before a plateau; 0 stands for the default.
    pub plateau_rounds: u32,
    /// The paths the run may change; none means the whole repository.
    pub scope: Vec<String>,
    /// Work split off the run.
    pub claims: Vec<Claim>,
}

/// The user's standing instruction about the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unattended {
    /// When the ruling was recorded.
    pub ruled_ms: u64,
}

/// Whether the latest mode ruling puts the run on its own. A ruling counts
/// only when Haydn copied the user's words into it; the agent supplies none.
pub fn unattended(events: &[Event]) -> Option<Unattended> {
    events
        .iter()
        .rev()
        .find_map(|event| match &event.observation {
            Observation::Ruling {
                source: RulingSource::Marked,
                tag: Some(tag),
                ..
            } if tag == UNATTENDED => Some(Some(Unattended {
                ruled_ms: event.at_ms,
            })),
            Observation::Ruling {
                source: RulingSource::Marked,
                tag: Some(tag),
                ..
            } if tag == ATTENDED => Some(None),
            _ => None,
        })
        .flatten()
}

/// When the user last spoke in this context: what a turn is, for the rules
/// that speak once for each.
pub fn turn(events: &[Event]) -> Option<u64> {
    events
        .iter()
        .rev()
        .find(|event| matches!(event.observation, Observation::UserTurn { .. }))
        .map(|event| event.at_ms)
}

/// Whether the user's last turn came after the one that set the mode: a
/// pause needs words the user said later, not the ones that began the work.
pub fn spoke_since_ruling(events: &[Event]) -> bool {
    match (unattended(events), turn(events)) {
        (Some(mode), Some(turn)) => turn > mode.ruled_ms,
        _ => false,
    }
}

fn covers(prefix: &str, path: &str) -> bool {
    Path::new(path).starts_with(prefix)
}

/// The edited paths outside `scope`; an empty scope is the whole repository.
pub fn outside(edited: &BTreeSet<String>, scope: &[String]) -> Vec<String> {
    if scope.is_empty() {
        return Vec::new();
    }
    edited
        .iter()
        .filter(|path| !scope.iter().any(|prefix| covers(prefix, path)))
        .cloned()
        .collect()
}

/// How an out-of-scope path was settled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Settled {
    /// A scope revision now covers it.
    Revised,
    /// Another unit owns the work, on its own branch.
    Split(String),
    /// The candidate no longer differs from the base there.
    Reverted,
}

/// The way `path`, which was edited, is settled, or `None` when it is not.
/// `scope` is the run's scope as it stands, so a recorded revision shows as
/// a path it now covers. `changed` is every path the candidate changes from
/// the base, or `None` when that is not known, so nothing counts as reverted.
pub fn settled(
    path: &str,
    scope: &[String],
    claims: &[Claim],
    changed: Option<&BTreeSet<String>>,
) -> Option<Settled> {
    if scope.is_empty() || scope.iter().any(|prefix| covers(prefix, path)) {
        return Some(Settled::Revised);
    }
    if let Some(claim) = claims.iter().find(|claim| {
        claim
            .writes
            .iter()
            .any(|write| crate::graph::paths_overlap(write, path))
    }) {
        return Some(Settled::Split(claim.owner.clone()));
    }
    changed
        .is_some_and(|changed| !changed.contains(path))
        .then_some(Settled::Reverted)
}

/// The edited paths that no revision, split or revert has settled.
pub fn unresolved(
    edited: &BTreeSet<String>,
    scope: &[String],
    claims: &[Claim],
    changed: Option<&BTreeSet<String>>,
) -> Vec<String> {
    outside(edited, scope)
        .into_iter()
        .filter(|path| settled(path, scope, claims, changed).is_none())
        .collect()
}

/// The three ways out, as a refusal says them.
pub const WAYS_OUT: &str = "split it into its own assignment or graph node on its own branch and take it out of this candidate; record a scope revision with a reason (`haydn revise-scope`); or revert it so the candidate no longer differs from the base there";

/// What delivery says for one unresolved path.
pub fn refusal(run: &str, path: &str, scope: &[String]) -> String {
    format!(
        "{path} was edited outside run {run}'s scope ({}); {WAYS_OUT}",
        scope.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(observation: Observation, at_ms: u64) -> Event {
        Event {
            observation,
            repo: Some("/r".to_owned()),
            tree: None,
            at_ms,
        }
    }

    fn ruling(tag: &str, source: RulingSource, at_ms: u64) -> Event {
        event(
            Observation::Ruling {
                text: "keep going, I am away".to_owned(),
                source,
                asked: None,
                tag: Some(tag.to_owned()),
            },
            at_ms,
        )
    }

    fn user_turn(at_ms: u64) -> Event {
        event(
            Observation::UserTurn {
                text: "ok".to_owned(),
            },
            at_ms,
        )
    }

    fn away() -> Vec<Event> {
        vec![
            user_turn(10),
            ruling(UNATTENDED, RulingSource::Marked, 11),
            user_turn(20),
        ]
    }

    #[test]
    fn the_mode_comes_from_the_latest_marked_ruling() {
        assert_eq!(unattended(&[]), None);
        assert!(unattended(&away()).is_some());
        let mut back = away();
        back.push(ruling(ATTENDED, RulingSource::Marked, 30));
        assert_eq!(unattended(&back), None);
        back.push(ruling(UNATTENDED, RulingSource::Marked, 40));
        assert_eq!(unattended(&back), Some(Unattended { ruled_ms: 40 }));
        // A ruling that is not a copy of the user's words sets nothing.
        let borrowed = [ruling(UNATTENDED, RulingSource::Approval, 5)];
        assert_eq!(unattended(&borrowed), None);
        let untagged = [event(
            Observation::Ruling {
                text: "x".into(),
                source: RulingSource::Marked,
                asked: None,
                tag: None,
            },
            5,
        )];
        assert_eq!(unattended(&untagged), None);
    }

    #[test]
    fn a_pause_needs_a_turn_after_the_one_that_set_the_mode() {
        let mut events = vec![user_turn(10), ruling(UNATTENDED, RulingSource::Marked, 11)];
        assert!(!spoke_since_ruling(&events));
        events.push(user_turn(20));
        assert!(spoke_since_ruling(&events));
        assert!(!spoke_since_ruling(&[user_turn(5)]));
    }

    fn edited(paths: &[&str]) -> BTreeSet<String> {
        paths.iter().map(|path| (*path).to_owned()).collect()
    }

    fn scope(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|path| (*path).to_owned()).collect()
    }

    #[test]
    fn only_paths_outside_a_declared_scope_are_out_of_scope() {
        let paths = edited(&["src/a.rs", "docs/x.md", "srcx/b.rs"]);
        assert_eq!(
            outside(&paths, &scope(&["src"])),
            ["docs/x.md", "srcx/b.rs"]
        );
        assert!(outside(&paths, &[]).is_empty(), "no scope, no declaration");
    }

    #[test]
    fn a_path_is_settled_by_a_revision_a_split_or_a_revert_and_by_nothing_else() {
        let narrow = scope(&["src"]);
        let wide = scope(&["src", "docs"]);
        let changed = edited(&["docs/x.md", "src/a.rs"]);
        // Unsettled: still changed, outside, not claimed.
        assert_eq!(settled("docs/x.md", &narrow, &[], Some(&changed)), None);
        assert_eq!(settled("docs/x.md", &narrow, &[], None), None);
        // A revision that now covers it.
        assert_eq!(
            settled("docs/x.md", &wide, &[], Some(&changed)),
            Some(Settled::Revised)
        );
        // A revert: the candidate no longer differs from the base there.
        let reverted = edited(&["src/a.rs"]);
        assert_eq!(
            settled("docs/x.md", &narrow, &[], Some(&reverted)),
            Some(Settled::Reverted)
        );
        // A split: another unit owns the work, on its own branch.
        let claims = [Claim {
            owner: "assignment slice-docs".to_owned(),
            writes: vec!["docs".to_owned()],
        }];
        assert_eq!(
            settled("docs/x.md", &narrow, &claims, Some(&changed)),
            Some(Settled::Split("assignment slice-docs".to_owned()))
        );
        let also = edited(&["docs/x.md", "src/a.rs", "ci/y.yml"]);
        assert_eq!(settled("ci/y.yml", &narrow, &claims, Some(&also)), None);
        let unresolved_paths = unresolved(
            &edited(&["docs/x.md", "ci/y.yml", "src/a.rs"]),
            &narrow,
            &[],
            Some(&edited(&["docs/x.md", "src/a.rs"])),
        );
        assert_eq!(unresolved_paths, ["docs/x.md"]);
    }
}
