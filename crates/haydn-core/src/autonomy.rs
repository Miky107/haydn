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

use crate::detect::{Decision, Detector, Event, Observation, RulingSource, Situation, Verdict};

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

impl Waiting {
    /// What it is in the person's words: the conflicting paths are theirs to
    /// read; a hold's ids and an approval's requirement name are not.
    fn told(&self) -> String {
        match self.kind {
            WaitingKind::Merge => "a review or merge".to_owned(),
            WaitingKind::Conflict => format!("a conflict that needs a rebase ({})", self.what),
            WaitingKind::Hold => "a pause you asked for".to_owned(),
        }
    }
}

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

impl Autonomy {
    fn plateau_rounds(&self) -> usize {
        match self.plateau_rounds {
            0 => DEFAULT_PLATEAU_ROUNDS as usize,
            rounds => rounds as usize,
        }
    }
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

fn unmet(situation: &Situation) -> Vec<&str> {
    situation.run().map_or_else(Vec::new, |run| {
        run.criteria
            .iter()
            .filter(|criterion| !criterion.met)
            .map(|criterion| criterion.id.as_str())
            .collect()
    })
}

/// A stop in unattended work. It holds the stop, once for each user turn,
/// while a criterion is unmet and the next step is the agent's, and says
/// what that step is. It lets the stop through, naming the action, when the
/// next step is the user's.
pub fn unattended_stop(situation: &Situation, events: &[Event]) -> Verdict {
    const SELF: Detector = Detector::UnattendedStop;
    let (Some(run), Some(mode)) = (situation.run(), unattended(events)) else {
        return Verdict::allow(SELF);
    };
    let open = unmet(situation);
    if open.is_empty() {
        return Verdict::allow(SELF);
    }
    let turn = turn(events).unwrap_or(mode.ruled_ms);
    if let Some(waiting) = run.autonomy.waiting.first() {
        let scope = format!("release:{turn}:{}", waiting.what);
        if events.iter().any(|event| event.decided(SELF, &scope)) {
            return Verdict::allow(SELF);
        }
        return Verdict {
            detector: SELF,
            scope,
            // The host shows a passing stop to the person: in their words.
            decision: Decision::Release(format!(
                "Haydn: the work is not finished ({} still to pass), and it is waiting on you: {}.",
                match open.len() {
                    1 => "1 check".to_owned(),
                    n => format!("{n} checks"),
                },
                waiting.told(),
            )),
        };
    }
    // A problem the agent reported since the user's last turn lets the stop
    // through once; the run's report carries what the agent wrote.
    let blocked = events.iter().any(|event| {
        event.at_ms >= turn
            && matches!(&event.observation,
                Observation::Journal { tag: Some(tag), .. } if tag == BLOCKER)
    });
    if blocked {
        let scope = format!("release:{turn}:{BLOCKER}");
        if events.iter().any(|event| event.decided(SELF, &scope)) {
            return Verdict::allow(SELF);
        }
        return Verdict {
            detector: SELF,
            scope,
            // The host shows a passing stop to the person: in their words.
            decision: Decision::Release(format!(
                "Haydn: the work is not finished ({} still to pass). The agent reported a problem it could not work past; the report says what it is.",
                match open.len() {
                    1 => "1 check".to_owned(),
                    n => format!("{n} checks"),
                },
            )),
        };
    }
    let scope = format!("turn:{turn}");
    if events.iter().any(|event| event.decided(SELF, &scope)) {
        return Verdict::allow(SELF);
    }
    let next = run.autonomy.next.as_deref().map_or_else(
        || "run `haydn continue` and take the step it names".to_owned(),
        str::to_owned,
    );
    let flat = plateau_text(situation).map_or_else(String::new, |text| format!(" {text}"));
    Verdict {
        detector: SELF,
        scope,
        decision: Decision::BlockOnce(format!(
            "Haydn run {}: the user said this work runs unattended, and criteria {} are not met, and nothing waits on the user. Do not stop: {next}. Ordinary obstacles (a failing command, a timeout, an empty result, a busy tool) are yours to diagnose and work through. Never relax a criterion to finish. Waiting for CI or a node is not stopping: use the host's loop or scheduled wakeup on `haydn change watch` or `haydn graph next`. Something deliberately withheld (a credential, access, a guard's denial) is not an obstacle to get past: record it with `haydn log --tag blocker \"WHAT IS BLOCKED AND WHY\"` (never a secret or file contents) and stop; nobody answers during the run. Pause only if the user asks, with `haydn savepoint`.{flat}",
            run.id,
            open.join(", "),
        )),
    }
}

/// The last rounds of checks, when the last `n` of them moved nothing toward
/// green while a criterion is still unmet.
fn flat_rounds(situation: &Situation) -> Option<&[Round]> {
    let run = situation.run()?;
    let wanted = run.autonomy.plateau_rounds();
    let rounds = &run.autonomy.rounds;
    if wanted == 0 || rounds.len() < wanted || unmet(situation).is_empty() {
        return None;
    }
    let last = &rounds[rounds.len() - wanted..];
    last.iter().all(|round| !round.moved).then_some(last)
}

/// How many rounds moved something so far: a plateau is the same one until
/// this grows.
fn progress(situation: &Situation) -> usize {
    situation.run().map_or(0, |run| {
        run.autonomy
            .rounds
            .iter()
            .filter(|round| round.moved)
            .count()
    })
}

fn plateau_text(situation: &Situation) -> Option<String> {
    let run = situation.run()?;
    let flat = flat_rounds(situation)?;
    let attempts: Vec<&str> = flat.iter().map(|round| round.attempt.as_str()).collect();
    Some(format!(
        "plateau: attack the premise and try another hypothesis; never relax a criterion. The last {} rounds of checks ({}) moved no criterion toward green ({}) and no declared report improved.",
        flat.len(),
        attempts.join(", "),
        unmet(situation).join(", "),
    ))
    .map(|text| format!("Haydn run {}: {text}", run.id))
}

/// Rounds of checks that moved nothing. It speaks once for each plateau: it
/// speaks again only after a round moved and a new plateau followed.
pub fn plateau(situation: &Situation, events: &[Event]) -> Verdict {
    const SELF: Detector = Detector::Plateau;
    let Some(text) = plateau_text(situation) else {
        return Verdict::allow(SELF);
    };
    let scope = format!("plateau:{}", progress(situation));
    if events.iter().any(|event| event.decided(SELF, &scope)) {
        return Verdict::allow(SELF);
    }
    Verdict {
        detector: SELF,
        scope,
        decision: Decision::Inject(text),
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

/// What the agent is told right after an edit outside the scope.
pub fn side_fix(situation: &Situation, events: &[Event]) -> Verdict {
    const SELF: Detector = Detector::SideFix;
    let Some(run) = situation.run() else {
        return Verdict::allow(SELF);
    };
    let edited: BTreeSet<String> = events
        .iter()
        .filter_map(|event| match &event.observation {
            Observation::Edit { paths, .. } => Some(paths.iter().cloned()),
            _ => None,
        })
        .flatten()
        .collect();
    let paths = unresolved(&edited, &run.autonomy.scope, &run.autonomy.claims, None);
    if paths.is_empty() {
        return Verdict::allow(SELF);
    }
    let scope = paths.join(",");
    if events.iter().any(|event| event.decided(SELF, &scope)) {
        return Verdict::allow(SELF);
    }
    Verdict {
        detector: SELF,
        scope,
        decision: Decision::Inject(format!(
            "Haydn run {}: {} outside the run's scope ({}). The edit stands, but delivery is refused until each path is settled: {WAYS_OUT}. Keep a side fix in its own pull request.",
            run.id,
            paths.join(", "),
            run.autonomy.scope.join(", "),
        )),
    }
}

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
    use crate::detect::{Binding, CriterionFacts, RunFacts};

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

    fn decided(detector: Detector, scope: &str) -> Event {
        event(
            Observation::Decision {
                detector,
                scope: scope.to_owned(),
            },
            0,
        )
    }

    fn situation(autonomy: Autonomy, met: &[(&str, bool)]) -> Situation {
        Situation {
            repo: Some("/r".to_owned()),
            tree: Some("t".repeat(40)),
            binding: Binding::Bound(RunFacts {
                kind: None,
                id: "run-1".to_owned(),
                baseline: "b".repeat(40),
                criteria: met
                    .iter()
                    .map(|(id, met)| CriterionFacts {
                        id: (*id).to_owned(),
                        met: *met,
                        failed: Vec::new(),
                    })
                    .collect(),
                evaluated: false,
                ready: Vec::new(),
                autonomy: Box::new(autonomy),
            }),
        }
    }

    fn round(attempt: &str, moved: bool) -> Round {
        Round {
            attempt: attempt.to_owned(),
            criterion: "C1".to_owned(),
            moved,
        }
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

    #[test]
    fn an_unattended_stop_is_held_once_for_each_turn_with_the_next_step() {
        let autonomy = Autonomy {
            next: Some("graph next: launch node N2".to_owned()),
            ..Autonomy::default()
        };
        let here = situation(autonomy, &[("C1", true), ("C2", false)]);
        let events = away();
        let verdict = unattended_stop(&here, &events);
        assert_eq!(verdict.scope, "turn:20");
        let Decision::BlockOnce(reason) = &verdict.decision else {
            panic!("expected a hold, got {:?}", verdict.decision);
        };
        assert!(reason.contains("graph next: launch node N2"), "{reason}");
        assert!(reason.contains("C2") && !reason.contains("C1,"), "{reason}");
        assert!(reason.contains("haydn savepoint"), "{reason}");
        // Once recorded, the same turn is not held again.
        let mut spoken = events.clone();
        spoken.push(decided(Detector::UnattendedStop, "turn:20"));
        assert!(unattended_stop(&here, &spoken).allows());
        // A later turn is held again.
        spoken.push(user_turn(30));
        assert!(!unattended_stop(&here, &spoken).allows());
    }

    #[test]
    fn an_attended_run_or_a_finished_one_is_never_held() {
        let open = situation(Autonomy::default(), &[("C1", false)]);
        assert!(unattended_stop(&open, &[user_turn(1)]).allows());
        let done = situation(Autonomy::default(), &[("C1", true)]);
        assert!(unattended_stop(&done, &away()).allows());
        let none = situation(Autonomy::default(), &[]);
        assert!(unattended_stop(&none, &away()).allows());
        let mut back = away();
        back.push(ruling(ATTENDED, RulingSource::Marked, 30));
        assert!(unattended_stop(&open, &back).allows());
        let unbound = Situation {
            binding: Binding::None,
            ..open
        };
        assert!(unattended_stop(&unbound, &away()).allows());
    }

    #[test]
    fn each_pending_user_action_lets_the_stop_through_and_names_it_plainly() {
        for (kind, what, said, shown) in [
            (
                WaitingKind::Merge,
                "external_approvals",
                "a review or merge",
                false,
            ),
            (WaitingKind::Conflict, "src/a, src/b", "a conflict", true),
            (WaitingKind::Hold, "pause hold-1", "a pause", false),
        ] {
            let autonomy = Autonomy {
                next: Some("run something".to_owned()),
                waiting: vec![Waiting {
                    kind,
                    what: what.to_owned(),
                }],
                ..Autonomy::default()
            };
            let here = situation(autonomy, &[("C1", false)]);
            let events = away();
            let verdict = unattended_stop(&here, &events);
            let Decision::Release(text) = &verdict.decision else {
                panic!(
                    "{kind:?} should let the stop through: {:?}",
                    verdict.decision
                );
            };
            assert!(text.contains(said), "{text}");
            // Paths are the user's to read; ids and requirement names are not.
            assert_eq!(text.contains(what), shown, "{text}");
            assert!(
                !text.contains("run something") && !text.contains("C1"),
                "{text}"
            );
            crate::detect::assert_plain(text);
            let mut spoken = events.clone();
            spoken.push(decided(Detector::UnattendedStop, &verdict.scope));
            assert!(unattended_stop(&here, &spoken).allows());
        }
    }

    #[test]
    fn a_pending_action_passes_even_after_the_turn_was_held() {
        let autonomy = Autonomy {
            waiting: vec![Waiting {
                kind: WaitingKind::Hold,
                what: "pause hold-1".to_owned(),
            }],
            ..Autonomy::default()
        };
        let here = situation(autonomy, &[("C1", false)]);
        let mut events = away();
        events.push(decided(Detector::UnattendedStop, "turn:20"));
        assert!(matches!(
            unattended_stop(&here, &events).decision,
            Decision::Release(_)
        ));
    }

    fn blocker(at_ms: u64) -> Event {
        event(
            Observation::Journal {
                entry: crate::detect::EntryKind::Note,
                text: "the deploy token is withheld".to_owned(),
                because: None,
                instead: None,
                attached: crate::detect::Attached::default(),
                tag: Some(BLOCKER.to_owned()),
                hypothesis: None,
                source: None,
            },
            at_ms,
        )
    }

    #[test]
    fn a_reported_blocker_lets_the_stop_through_once_until_the_next_turn() {
        let here = situation(Autonomy::default(), &[("C1", false)]);
        let mut events = away();
        // A blocker from before the turn is not this turn's.
        events.insert(0, blocker(5));
        assert!(matches!(
            unattended_stop(&here, &events).decision,
            Decision::BlockOnce(_)
        ));
        events.push(blocker(25));
        let verdict = unattended_stop(&here, &events);
        let Decision::Release(text) = &verdict.decision else {
            panic!(
                "a blocker should let the stop through: {:?}",
                verdict.decision
            );
        };
        // The agent's words reach the person through the report, not here.
        assert!(!text.contains("deploy token"), "{text}");
        assert!(text.contains("report"), "{text}");
        crate::detect::assert_plain(text);
        let mut spoken = events.clone();
        spoken.push(decided(Detector::UnattendedStop, &verdict.scope));
        assert!(unattended_stop(&here, &spoken).allows());
        // The user's next turn asks again.
        spoken.push(user_turn(30));
        assert!(matches!(
            unattended_stop(&here, &spoken).decision,
            Decision::BlockOnce(_)
        ));
    }

    #[test]
    fn a_blocker_is_not_a_reason_to_stop_a_finished_or_attended_run() {
        let done = situation(Autonomy::default(), &[("C1", true)]);
        let mut events = away();
        events.push(blocker(25));
        assert!(unattended_stop(&done, &events).allows());
        let open = situation(Autonomy::default(), &[("C1", false)]);
        events.push(ruling(ATTENDED, RulingSource::Marked, 30));
        assert!(unattended_stop(&open, &events).allows());
    }

    #[test]
    fn the_hold_separates_ordinary_obstacles_from_what_was_withheld() {
        let here = situation(Autonomy::default(), &[("C1", false)]);
        let Decision::BlockOnce(reason) = unattended_stop(&here, &away()).decision else {
            panic!("expected a hold");
        };
        assert!(reason.contains("Ordinary obstacles"), "{reason}");
        assert!(reason.contains("deliberately withheld"), "{reason}");
        assert!(reason.contains("--tag blocker"), "{reason}");
        assert!(reason.contains("Do not stop"), "{reason}");
    }

    fn plateaued(rounds: Vec<Round>, wanted: u32) -> Situation {
        situation(
            Autonomy {
                rounds,
                plateau_rounds: wanted,
                ..Autonomy::default()
            },
            &[("C1", false)],
        )
    }

    #[test]
    fn three_flat_rounds_are_a_plateau_and_progress_is_not() {
        let flat = plateaued(vec![round("a1", false), round("a2", false)], 0);
        assert!(plateau(&flat, &[]).allows(), "two rounds are not three");
        let flat = plateaued(
            vec![round("a1", false), round("a2", false), round("a3", false)],
            0,
        );
        let verdict = plateau(&flat, &[]);
        let Decision::Inject(text) = &verdict.decision else {
            panic!("expected a plateau");
        };
        assert!(text.contains("plateau: attack the premise"), "{text}");
        assert!(
            !text.contains("list what"),
            "one sentence of advice: {text}"
        );
        assert!(text.contains("never relax a criterion"), "{text}");
        assert!(text.contains("a1, a2, a3") && text.contains("C1"), "{text}");
        let moved = plateaued(
            vec![round("a1", false), round("a2", true), round("a3", false)],
            0,
        );
        assert!(plateau(&moved, &[]).allows());
        let policy = plateaued(vec![round("a1", false), round("a2", false)], 2);
        assert!(!plateau(&policy, &[]).allows());
        let met = situation(
            Autonomy {
                rounds: vec![round("a1", false); 3],
                ..Autonomy::default()
            },
            &[("C1", true)],
        );
        assert!(plateau(&met, &[]).allows(), "nothing unmet, nothing flat");
    }

    #[test]
    fn a_plateau_speaks_once_and_again_only_after_progress() {
        let flat = plateaued(vec![round("a1", false); 3], 0);
        let verdict = plateau(&flat, &[]);
        assert_eq!(verdict.scope, "plateau:0");
        let spoken = [decided(Detector::Plateau, &verdict.scope)];
        assert!(plateau(&flat, &spoken).allows());
        let longer = plateaued(vec![round("a1", false); 5], 0);
        assert!(plateau(&longer, &spoken).allows(), "same plateau, longer");
        let mut later = vec![round("a1", false); 3];
        later.push(round("a4", true));
        later.extend(vec![round("a5", false); 3]);
        let again = plateaued(later, 0);
        let verdict = plateau(&again, &spoken);
        assert_eq!(verdict.scope, "plateau:1");
        assert!(!verdict.allows());
    }

    #[test]
    fn a_held_stop_carries_the_plateau() {
        let here = plateaued(vec![round("a1", false); 3], 0);
        let Decision::BlockOnce(reason) = unattended_stop(&here, &away()).decision else {
            panic!("expected a hold");
        };
        assert!(reason.contains("plateau: attack the premise"), "{reason}");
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

    #[test]
    fn an_edit_outside_the_scope_is_told_once() {
        let autonomy = Autonomy {
            scope: scope(&["src"]),
            ..Autonomy::default()
        };
        let here = situation(autonomy, &[("C1", false)]);
        let edit = event(
            Observation::Edit {
                paths: vec!["src/a.rs".to_owned(), "docs/x.md".to_owned()],
                attempts: Some(0),
                agent: None,
            },
            1,
        );
        let verdict = side_fix(&here, std::slice::from_ref(&edit));
        let Decision::Inject(text) = &verdict.decision else {
            panic!("expected an inject");
        };
        assert!(
            text.contains("docs/x.md") && !text.contains("src/a.rs,"),
            "{text}"
        );
        assert!(
            text.contains("scope revision") && text.contains("revert"),
            "{text}"
        );
        let spoken = [edit, decided(Detector::SideFix, &verdict.scope)];
        assert!(side_fix(&here, &spoken).allows());
    }
}
