//! Hypotheses close on receipts (ADR 0079). The agent registers what a unit
//! of work should improve before doing it, with `haydn log --kind
//! hypothesis`. Haydn closes each one from the receipts that follow, never
//! from the agent's account of them:
//!
//! - **kept**: the named criterion's check, or the run's checks when none
//!   is named, moved toward green, or a declared report improved;
//! - **must resolve**: no check moved, or one regressed.
//!
//! A hypothesis that must resolve is settled by a revert, a candidate that
//! no longer holds the paths the work changed at the content it gave them,
//! or by a decision that names it and gives a reason to keep it. Delivery
//! waits for every hypothesis that is not kept, decided or reverted.

use std::collections::BTreeMap;

use super::*;
use crate::cases::CaseState;
use crate::detect::{EntryKind, Observation};

pub(super) const UNRESOLVED: &str = "hypothesis_unresolved";

/// A hypothesis as the journal recorded it.
pub(super) struct Hypothesis {
    pub id: String,
    pub text: String,
    pub criterion: Option<String>,
    /// How many attempts the run held when it was registered.
    pub attempts: usize,
    /// How many it held when the next hypothesis was registered: its unit of
    /// work ends there, and the receipts after belong to the next one.
    pub until: Option<usize>,
    /// The working tree when it was registered.
    pub tree: Option<String>,
}

/// What a decision says about a hypothesis it keeps.
pub(super) type Kept = BTreeMap<String, String>;

/// The hypotheses of a run, oldest first, and the reasons decisions gave for
/// keeping them.
pub(super) fn recorded(records: &dyn Records, run: &str) -> Result<(Vec<Hypothesis>, Kept)> {
    let mut hypotheses = Vec::new();
    let mut kept = Kept::new();
    for record in records.session_events(None, Some(run), None)? {
        if record.run_id.as_deref() != Some(run) {
            continue;
        }
        match record.event.observation {
            Observation::Hypothesis {
                id,
                text,
                criterion,
                attempts,
            } => hypotheses.push(Hypothesis {
                id,
                text,
                criterion,
                attempts: attempts.map_or(0, |count| count as usize),
                until: None,
                tree: record.event.tree,
            }),
            Observation::Journal {
                entry: EntryKind::Decision,
                text,
                because,
                hypothesis: Some(id),
                ..
            } => {
                let reason = because.unwrap_or_default();
                kept.insert(id, format!("{text} — because {reason}"));
            }
            _ => {}
        }
    }
    for index in 1..hypotheses.len() {
        let next = hypotheses[index].attempts;
        hypotheses[index - 1].until = Some(next);
    }
    Ok((hypotheses, kept))
}

/// What the receipts after a hypothesis say about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    /// No receipt of a check it concerns exists since.
    Open,
    Kept,
    NoProgress,
    Regression,
}

/// How a finished attempt left a check.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reading {
    Green,
    /// Failed, with how many cases failed when the report says.
    Red(Option<usize>),
}

fn counts(run: &Run, attempt: &Attempt) -> bool {
    !attempt.probe
        && attempt.input.is_none()
        && (attempt.source == ".haydn.toml" || run.bindings.is_empty())
}

fn reading(attempt: &Attempt, verifier: &str, case: Option<&str>) -> Option<Reading> {
    Some(match super::criteria::observed(attempt, verifier, case)? {
        true => Reading::Green,
        false => Reading::Red(
            attempt
                .receipt
                .as_ref()
                .and_then(|receipt| receipt.exit())
                .and_then(|exit| exit.case_report.as_ref())
                .map(|report| {
                    report
                        .cases
                        .iter()
                        .filter(|case| case.disposition == CaseState::Failed)
                        .count()
                }),
        ),
    })
}

/// The checks a hypothesis concerns: the criterion's, else every check the
/// run's criteria and delivery policy name.
fn concerned<'a>(run: &'a Run, hypothesis: &Hypothesis) -> Vec<(&'a str, Option<&'a str>)> {
    if let Some(id) = &hypothesis.criterion {
        return super::criteria::check_of(run, id).into_iter().collect();
    }
    let mut checks = super::criteria::checks(run);
    for required in run
        .delivery_policy
        .iter()
        .flat_map(|policy| &policy.required_verifiers)
    {
        if !checks.iter().any(|(verifier, _)| verifier == required) {
            checks.push((required.as_str(), None));
        }
    }
    checks
}

/// The latest attempt of the check among `attempts` that left a reading.
fn latest<'a>(
    run: &Run,
    attempts: impl DoubleEndedIterator<Item = &'a Attempt>,
    verifier: &str,
    case: Option<&str>,
) -> Option<(&'a Attempt, Reading)> {
    attempts
        .rev()
        .filter(|attempt| counts(run, attempt))
        .find_map(|attempt| Some((attempt, reading(attempt, verifier, case)?)))
}

pub(super) fn verdict(run: &Run, hypothesis: &Hypothesis) -> Verdict {
    let start = hypothesis.attempts.min(run.attempts.len());
    let end = hypothesis.until.map_or(run.attempts.len(), |until| {
        until.clamp(start, run.attempts.len())
    });
    let (earlier, rest) = run.attempts.split_at(start);
    let later = &rest[..end - start];
    let (mut progress, mut regress, mut seen) = (false, false, false);
    for (verifier, case) in concerned(run, hypothesis) {
        let Some((after, now)) = latest(run, later.iter(), verifier, case) else {
            continue;
        };
        seen = true;
        let before = latest(run, earlier.iter(), verifier, case);
        match (before.map(|(_, reading)| reading), now) {
            (None, Reading::Green) | (Some(Reading::Red(_)), Reading::Green) => progress = true,
            (None, Reading::Red(_)) => {}
            (Some(Reading::Green), Reading::Red(_)) => regress = true,
            (Some(Reading::Red(was)), Reading::Red(is)) => match (was, is) {
                (Some(was), Some(is)) if is < was => progress = true,
                (Some(was), Some(is)) if is > was => regress = true,
                _ => {}
            },
            (Some(Reading::Green), Reading::Green) => {
                let here = super::report_gate::movement(run, verifier, &after.subject);
                let there = before
                    .and_then(|(attempt, _)| {
                        super::report_gate::movement(run, verifier, &attempt.subject)
                    })
                    .unwrap_or((0, false));
                if let Some((better, worse)) = here {
                    if better > there.0 {
                        progress = true;
                    }
                    if worse && !there.1 {
                        regress = true;
                    }
                }
            }
        }
    }
    match (seen, regress, progress) {
        (false, ..) => Verdict::Open,
        (true, true, _) => Verdict::Regression,
        (true, false, true) => Verdict::Kept,
        (true, false, false) => Verdict::NoProgress,
    }
}

/// The tree after the first work a hypothesis saw checked: where its changes
/// are read from.
fn first_checked<'a>(run: &'a Run, hypothesis: &Hypothesis) -> Option<&'a str> {
    let end = hypothesis.until.unwrap_or(run.attempts.len());
    run.attempts
        .iter()
        .take(end)
        .skip(hypothesis.attempts)
        .find(|attempt| {
            counts(run, attempt)
                && attempt.disposition == AttemptState::Finished
                && attempt.receipt.is_some()
        })
        .map(|attempt| attempt.subject.as_str())
}

/// Whether `candidate` no longer holds any path the hypothesis' work changed
/// at the content that work gave it. A hypothesis that changed nothing has
/// nothing to revert.
pub(super) fn reverted(
    repository: &dyn RepositoryView,
    run: &Run,
    hypothesis: &Hypothesis,
    candidate: &str,
) -> Result<bool> {
    let (Some(before), Some(after)) = (&hypothesis.tree, first_checked(run, hypothesis)) else {
        return Ok(false);
    };
    let objects = |tree: &str| -> Result<BTreeMap<String, String>> {
        Ok(repository
            .entries(tree)?
            .into_iter()
            .map(|entry| (entry.path, format!("{:?}:{}", entry.kind, entry.object)))
            .collect())
    };
    let (before, after, now) = (objects(before)?, objects(after)?, objects(candidate)?);
    let mut changed = before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .peekable();
    if changed.peek().is_none() {
        return Ok(false);
    }
    Ok(changed.all(|path| now.get(path) != after.get(path)))
}

/// Where a hypothesis stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// No receipt since it was registered.
    Open,
    Kept,
    /// The receipts since show no progress or a regression.
    MustResolve,
    /// A decision keeps it.
    Decided,
    /// The candidate no longer holds its changes.
    Reverted,
}

impl State {
    /// Delivery waits for it.
    pub(super) fn unresolved(self) -> bool {
        matches!(self, Self::Open | Self::MustResolve)
    }
}

/// A hypothesis and where it stands, for `report` and `continue`.
#[derive(Clone, Serialize, JsonSchema)]
pub struct HypothesisView {
    pub id: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub criterion: Option<String>,
    pub state: State,
    /// Why it must resolve, or the decision that keeps it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Every hypothesis of the run with its state. A revert is read against
/// `candidate` on `repository` when both are given.
pub(super) fn views(
    records: &dyn Records,
    run: &Run,
    repository: Option<&dyn RepositoryView>,
    candidate: Option<&str>,
) -> Result<Vec<HypothesisView>> {
    let (hypotheses, kept) = recorded(records, &run.id)?;
    let mut views = Vec::new();
    for hypothesis in hypotheses {
        let (state, detail) = if let Some(reason) = kept.get(&hypothesis.id) {
            (State::Decided, Some(reason.clone()))
        } else {
            match verdict(run, &hypothesis) {
                Verdict::Kept => (State::Kept, None),
                Verdict::Open => (State::Open, None),
                held => {
                    let why = if held == Verdict::Regression {
                        "a check it concerns regressed"
                    } else {
                        "no check it concerns moved toward green"
                    };
                    match repository.zip(candidate) {
                        Some((repository, candidate))
                            if reverted(repository, run, &hypothesis, candidate)? =>
                        {
                            (State::Reverted, None)
                        }
                        _ => (State::MustResolve, Some(why.to_owned())),
                    }
                }
            }
        };
        views.push(HypothesisView {
            id: hypothesis.id,
            text: hypothesis.text,
            criterion: hypothesis.criterion,
            state,
            detail,
        });
    }
    Ok(views)
}

/// What an unresolved hypothesis tells the agent to do.
fn hint(view: &HypothesisView) -> String {
    let id = &view.id;
    let how = format!(
        "revert its changes, or `haydn log --kind decision \"why\" --because \"reason\" --hypothesis {id}`"
    );
    match view.state {
        State::Open => format!(
            "{id} \"{}\" has no receipt after it yet; check, then it is kept or must resolve ({how})",
            view.text
        ),
        _ => format!(
            "{id} \"{}\": {}; {how}",
            view.text,
            view.detail.as_deref().unwrap_or("it must resolve")
        ),
    }
}

/// The delivery requirements a candidate leaves unmet through hypotheses:
/// requirement, reason and a hint that names the hypothesis.
pub(super) fn unmet(
    records: &dyn Records,
    repository: &dyn RepositoryView,
    run: &Run,
    candidate: &str,
) -> Result<Vec<(String, &'static str, String)>> {
    Ok(views(records, run, Some(repository), Some(candidate))?
        .into_iter()
        .filter(|view| view.state.unresolved())
        .map(|view| (format!("hypothesis:{}", view.id), UNRESOLVED, hint(&view)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_open_and_must_resolve_hold_delivery() {
        for (state, holds) in [
            (State::Open, true),
            (State::MustResolve, true),
            (State::Kept, false),
            (State::Decided, false),
            (State::Reverted, false),
        ] {
            assert_eq!(state.unresolved(), holds, "{state:?}");
        }
    }
}
