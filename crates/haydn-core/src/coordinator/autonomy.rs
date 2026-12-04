//! Unattended work at the edges (ADR 0089): what the rules in
//! [`crate::autonomy`] read from the store and the run, the user's words a
//! ruling quotes, the safe pause, and the side fixes that hold delivery.
//!
//! The user's last turn comes through [`quote_last_user_turn`] and
//! [`keep_user_turn`], the only two places that touch it. They bridge what
//! ADR 0079's `rulings` module does where it has landed: when it has, they
//! are replaced by its `capture` and `quoted`, and nothing else here changes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::chat_approval::ChatState;
use super::observe::{Observer, place};
use super::ports::{ArtifactStore, Clock, RunnerOptions, SessionRecord};
use super::status::{Actor, NextAction, next_action};
use super::*;
use crate::artifacts::{LIMIT, digest};
use crate::autonomy::{Autonomy, Claim, Round, Waiting, WaitingKind};
use crate::detect::{Event, KeptFile, Observation};
use crate::transfer::Ownership;

/// The longest turn kept, in characters. A longer one is not kept at all,
/// because a quote must be the whole of what the user said.
const TURN_LIMIT: usize = 4000;
/// The fewest and most paths a refusal names.
const NAMED: usize = 12;

/// The user's words and when they were said.
pub(super) struct Turn {
    pub text: String,
    pub at_ms: u64,
}

/// Keep the user's last turn in the context of `cwd`, replacing the one
/// before it. Nothing is kept when no run is bound there, and a
/// conversation is never stored.
pub(super) fn keep_user_turn(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    cwd: &Path,
    text: &str,
) -> Result<()> {
    if !store.exists() {
        return Ok(());
    }
    let tx = store.begin()?;
    let Some(place) = place(tx.as_ref(), repositories, cwd)? else {
        return Ok(());
    };
    let Some(run) = place.run else {
        return Ok(());
    };
    let kept = if text.chars().count() <= TURN_LIMIT {
        text.to_owned()
    } else {
        String::new()
    };
    tx.replace_session_event(&SessionRecord {
        key: "user-turn".to_owned(),
        session: String::new(),
        run_id: Some(run.id.clone()),
        event: Event {
            observation: Observation::UserTurn { text: kept },
            repo: place.repo,
            tree: None,
            at_ms: clock.now_ms(),
        },
    })?;
    tx.commit()
}

/// The user's last turn in the run, as the hook recorded it. The agent
/// supplies no part of it.
pub(super) fn quote_last_user_turn(records: &dyn Records, run: &str) -> Result<Turn> {
    let record = records
        .session_events(None, Some(run), None)?
        .into_iter()
        .rev()
        .find(|record| {
            record.run_id.as_deref() == Some(run)
                && matches!(record.event.observation, Observation::UserTurn { .. })
        })
        .ok_or("no user turn is recorded for this run; the host's prompt hook records it")?;
    let at_ms = record.event.at_ms;
    let Observation::UserTurn { text } = record.event.observation else {
        unreachable!("filtered above")
    };
    if text.is_empty() {
        return Err("the user's last turn is too long to quote".into());
    }
    Ok(Turn { text, at_ms })
}

/// One line for a next step: what it is, then the command that takes it.
pub(super) fn describe(next: &NextAction) -> String {
    let name = serde_json::to_value(next)
        .ok()
        .and_then(|value| value["action"].as_str().map(str::to_owned))
        .unwrap_or_default();
    let commands: Vec<String> = next
        .commands()
        .into_iter()
        .map(|invocation| {
            let who = match invocation.actor {
                Actor::Agent => "",
                Actor::Operator => " (operator)",
            };
            format!("`haydn {}`{who}", invocation.argv.join(" "))
        })
        .collect();
    if commands.is_empty() {
        name
    } else {
        format!("{name}: {}", commands.join(" or "))
    }
}

/// What the run waits on the user for, from its records.
fn waiting(
    records: &dyn Records,
    run: &Run,
    next: &NextAction,
    now: u64,
    conflicts: &[String],
) -> Result<Vec<Waiting>> {
    let mut found = Vec::new();
    let mut add = |kind, what: String| found.push(Waiting { kind, what });
    for request in records.chat_approvals()? {
        if request.state == ChatState::Pending
            && request.live(now)
            && request.run_id.as_deref().is_none_or(|id| id == run.id)
        {
            let kind = if request.word == "waive" {
                WaitingKind::Waiver
            } else {
                WaitingKind::Approval
            };
            add(kind, format!("{}: {}", request.id, request.headline()));
        }
    }
    for draft in &run.external_drafts {
        if draft.state() == super::external::DraftState::Drafted {
            add(
                WaitingKind::Draft,
                format!("{} for {}", draft.draft_id, draft.target_ref),
            );
        }
    }
    match next {
        NextAction::AwaitApproval { attempt_id, .. } => {
            add(WaitingKind::Approval, format!("attempt {attempt_id}"));
        }
        NextAction::AttestCriteria { criterion_ids, .. } => {
            add(
                WaitingKind::Approval,
                format!("attest {}", criterion_ids.join(", ")),
            );
        }
        NextAction::CheckpointHeld { hold_ids, .. }
        | NextAction::Paused { hold_ids, .. }
        | NextAction::IntegrationHeld { hold_ids, .. } => {
            add(WaitingKind::Hold, hold_ids.join(", "));
        }
        NextAction::BudgetHeld { budget_ids, .. } => {
            add(
                WaitingKind::Hold,
                format!("budget {}", budget_ids.join(", ")),
            );
        }
        NextAction::RevisionHeld { decision_id, .. } => {
            add(
                WaitingKind::Hold,
                format!(
                    "task decision {}",
                    decision_id.as_deref().unwrap_or("pending")
                ),
            );
        }
        _ => {}
    }
    for unmet in super::unmet::unmet(run)
        .into_iter()
        .filter(|unmet| !unmet.agent)
    {
        if unmet.requirement == "external_approvals" {
            add(WaitingKind::Merge, unmet.requirement);
        } else if unmet.requirement.starts_with("finding:") {
            add(WaitingKind::Waiver, unmet.requirement);
        }
    }
    if !conflicts.is_empty() {
        add(
            WaitingKind::Conflict,
            conflicts
                .iter()
                .take(NAMED)
                .cloned()
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    Ok(found)
}

/// The step the run takes next: the ready nodes of its graph when it has
/// some, else what `continue` says.
fn next_step(next: &NextAction, ready: &[String]) -> String {
    if ready.is_empty() {
        return describe(next);
    }
    format!(
        "run `haydn graph next` for the {} node{} ready now ({}), launch each with its `haydn graph packet NODE` brief, and finish one only with `haydn graph done NODE`",
        ready.len(),
        if ready.len() == 1 { "" } else { "s" },
        ready.join(", "),
    )
}

/// The paths other units own: assignments and graph nodes on their own
/// branches, and other open runs in the repository on theirs.
fn claims(records: &dyn Records, run: &Run) -> Result<Vec<Claim>> {
    let mut found = Vec::new();
    for assignment in &run.assignments {
        if assignment.work_branch.is_some()
            && !matches!(
                assignment.state,
                super::assignments::AssignmentState::Retired { .. }
            )
        {
            found.push(Claim {
                owner: format!("assignment {}", assignment.id),
                writes: assignment.writes.clone(),
            });
        }
    }
    for node in &run.graph {
        if !node.writes.is_empty()
            && !matches!(node.progress, crate::graph::Progress::Retired { .. })
        {
            found.push(Claim {
                owner: format!("graph node {}", node.id),
                writes: node.writes.clone(),
            });
        }
    }
    let branch = |run: &Run| run.checkout.as_ref().and_then(|bound| bound.branch.clone());
    for other in super::hook::eligible_runs(records)? {
        if other.id != run.id
            && other.repository == run.repository
            && !other.scope.is_empty()
            && !super::unmet::delivered(&other)
            && branch(&other).is_some()
            && branch(&other) != branch(run)
        {
            found.push(Claim {
                owner: format!("run {}", other.id),
                writes: other.scope.clone(),
            });
        }
    }
    Ok(found)
}

/// How much a declared report got better in a gate, as a count.
fn gain(run: &Run, attempt: &str) -> usize {
    run.report_gates
        .iter()
        .find(|gate| gate.candidate_attempt == attempt)
        .map_or(0, |gate| match &gate.result {
            super::report_gate::GateResult::Compared { evaluation } => {
                let better = &evaluation.improved;
                better.units_improved
                    + better.results_fixed
                    + better.cases_fixed
                    + better.worst_touched.len()
            }
            super::report_gate::GateResult::Incomparable { .. } => 0,
        })
}

/// What one finished check said about a criterion.
struct Reading {
    green: bool,
    failing: Option<usize>,
    gain: usize,
}

/// The finished checks of the run's open criteria, oldest first, each with
/// whether it moved toward green: red to green, red with fewer failing
/// cases, or a declared report that improved more than before. A first
/// reading is a baseline, never a move; a probe or a replay of a kept input
/// says nothing about the change.
pub(super) fn rounds(run: &Run) -> Vec<Round> {
    use crate::cases::CaseState;
    let open: Vec<(&str, &str, Option<&str>)> = run
        .criteria
        .iter()
        .filter(|criterion| criterion.dropped.is_none())
        .filter_map(|criterion| match &criterion.proof {
            super::criteria::Proof::Check { verifier, case, .. } => {
                Some((criterion.id.as_str(), verifier.as_str(), case.as_deref()))
            }
            _ => None,
        })
        .collect();
    let mut before: BTreeMap<&str, Reading> = BTreeMap::new();
    let mut found = Vec::new();
    for attempt in &run.attempts {
        if attempt.disposition != AttemptState::Finished || attempt.input.is_some() || attempt.probe
        {
            continue;
        }
        let Some(receipt) = attempt.receipt.as_ref() else {
            continue;
        };
        let report = receipt.exit().and_then(|exit| exit.case_report.as_ref());
        for (id, _, case) in open
            .iter()
            .filter(|(_, verifier, _)| *verifier == attempt.binding.id)
        {
            let green = match case {
                None => receipt.outcome == Outcome::CommandSucceeded,
                Some(name) => {
                    report.and_then(|report| report.case(name)) == Some(CaseState::Passed)
                }
            };
            let now = Reading {
                green,
                failing: report.map(|report| {
                    report
                        .cases
                        .iter()
                        .filter(|found| found.disposition == CaseState::Failed)
                        .count()
                }),
                gain: gain(run, &attempt.id),
            };
            let moved = before.get(id).is_some_and(|prev| {
                (!prev.green && now.green)
                    || (!prev.green
                        && !now.green
                        && matches!((now.failing, prev.failing), (Some(now), Some(prev)) if now < prev))
                    || now.gain > prev.gain
            });
            found.push(Round {
                attempt: attempt.id.clone(),
                criterion: (*id).to_owned(),
                moved,
            });
            before.insert(id, now);
        }
    }
    found
}

/// The facts the unattended rules read, for the run bound to a hook. The
/// next step and what waits on the user are read only for a stop in
/// unattended work, where they are used.
pub(super) fn facts(
    records: &dyn Records,
    run: &Run,
    observer: &Observer<'_>,
    ready: &[String],
    stopping: bool,
    cwd: &Path,
) -> Result<Autonomy> {
    let mut found = Autonomy {
        rounds: rounds(run),
        plateau_rounds: run.hooks.plateau_rounds(),
        scope: run.scope.clone(),
        claims: claims(records, run)?,
        ..Autonomy::default()
    };
    if stopping {
        let ownership = Ownership::from_records(&records.transfers(&run.id)?);
        let next = next_action(
            records,
            run,
            &ownership,
            observer.runner,
            observer.store_path,
        )?;
        let conflicts = (observer.conflicts)(cwd);
        found.waiting = waiting(records, run, &next, observer.clock.now_ms(), &conflicts)?;
        found.next = Some(next_step(&next, ready));
    }
    Ok(found)
}

/// Why a path outside the scope holds delivery, one blocker for each.
pub(super) struct SideFix {
    pub path: String,
    pub reason: String,
}

/// The paths the run's sessions edited that no scope revision, split or
/// revert has settled on `subject`. Empty when the run declares no scope.
pub(super) fn side_fixes(
    records: &dyn Records,
    repository: &dyn RepositoryView,
    run: &Run,
    subject: &str,
) -> Result<Vec<SideFix>> {
    if run.scope.is_empty() {
        return Ok(Vec::new());
    }
    let edited: BTreeSet<String> = records
        .session_events(None, Some(&run.id), None)?
        .into_iter()
        .filter(|record| record.run_id.as_deref() == Some(run.id.as_str()))
        .filter_map(|record| match record.event.observation {
            Observation::Edit { paths, .. } => Some(paths),
            _ => None,
        })
        .flatten()
        .collect();
    let candidate: BTreeSet<String> = repository
        .changes(&run.baseline, subject)?
        .into_iter()
        .map(|change| change.path)
        .collect();
    Ok(crate::autonomy::unresolved(
        &edited,
        &run.scope,
        &claims(records, run)?,
        Some(&candidate),
    )
    .into_iter()
    .map(|path| SideFix {
        reason: crate::autonomy::refusal(&run.id, &path, &run.scope),
        path,
    })
    .collect())
}

// The safe pause.

/// What `savepoint` was asked to do.
pub struct SavepointRequest<'a> {
    /// The run; the one bound to the checkout when omitted.
    pub run: Option<String>,
    /// Files to keep with the pause, by the digest of their bytes.
    pub keep: &'a [(String, Vec<u8>)],
    /// The working tree and the commit it was made on; a tree that is not
    /// the commit's holds uncommitted changes.
    pub tree: &'a str,
    pub head_tree: &'a str,
    pub commit: &'a str,
    /// Quote the user's last turn as the words that asked for the pause.
    pub quote_last_user_turn: bool,
}

/// What a savepoint recorded.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Savepoint {
    pub at: String,
    pub commit: String,
    pub kept: Vec<SavedFile>,
    pub next: String,
    /// The user's words that asked for the pause, when the run was
    /// unattended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SavedFile {
    pub name: String,
    pub digest: String,
    pub size: u64,
}

/// What `savepoint` reports: the point, and what reading `continue` from the
/// store alone gave back.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct SavepointReport {
    pub run_id: String,
    pub savepoint: Savepoint,
    /// What `continue` reads from the store alone: the same point.
    pub verified: bool,
    pub pushed: bool,
}

/// The latest savepoint of a run, as `continue` reads it from the store
/// alone: it names the artifacts each by digest, and the next step then.
pub fn savepoint_of(records: &dyn Records, run: &str) -> Result<Option<Savepoint>> {
    Ok(records
        .session_events(None, Some(run), None)?
        .into_iter()
        .rev()
        .filter(|record| record.run_id.as_deref() == Some(run))
        .find_map(|record| match record.event.observation {
            Observation::Savepoint {
                commit,
                kept,
                next,
                words,
            } => Some(Savepoint {
                at: super::trail::timestamp(record.event.at_ms),
                commit,
                kept: kept
                    .into_iter()
                    .map(|file| SavedFile {
                        name: file.name,
                        digest: file.digest,
                        size: file.size,
                    })
                    .collect(),
                next,
                words,
            }),
            _ => None,
        }))
}

/// Pause safely: refuse over uncommitted changes, keep the artifacts the user
/// asked to keep, record where the run goes next, then read that back the way
/// `continue` does and fail if anything is missing. It never pushes and never
/// opens a pull request.
pub fn savepoint(
    context: RunContext<'_>,
    artifacts: &dyn ArtifactStore,
    runner: &dyn RunnerOptions,
    store_path: Option<&Path>,
    directory: &Path,
    request: &SavepointRequest<'_>,
) -> Result<SavepointReport> {
    if request.tree != request.head_tree {
        return Err("the working tree has uncommitted changes: make the `wip:` commit with git first, so the pause holds nothing only this checkout knows".into());
    }
    if !context.store.exists() {
        return Err("there is no run store, so there is nothing to pause".into());
    }
    let run_id = match &request.run {
        Some(run) => run.clone(),
        None => super::porcelain::current_run(context, directory, None)?,
    };
    let (run, next, unattended, spoke, turn) = {
        let records = context.store.read()?;
        let run = load_run(records.as_ref(), &run_id)?.ok_or("unknown run")?;
        let ownership = Ownership::from_records(&records.transfers(&run.id)?);
        let next = describe(&next_action(
            records.as_ref(),
            &run,
            &ownership,
            runner,
            store_path,
        )?);
        let events: Vec<Event> = records
            .session_events(None, Some(&run.id), None)?
            .into_iter()
            .filter(|record| record.run_id.as_deref() == Some(run.id.as_str()))
            .map(|record| record.event)
            .collect();
        let turn = quote_last_user_turn(records.as_ref(), &run.id).ok();
        (
            run,
            next,
            crate::autonomy::unattended(&events).is_some(),
            crate::autonomy::spoke_since_ruling(&events),
            turn,
        )
    };
    let words = if unattended {
        if !request.quote_last_user_turn {
            return Err("this run is unattended, so a pause is the user's to ask for: only after the user says so in a turn of their own, run `haydn savepoint --quote-last-user-turn`; Haydn copies their words, never yours".into());
        }
        if !spoke {
            return Err("the user's last turn is the one that set unattended work, or none came after it: a pause needs words they said later".into());
        }
        Some(turn.ok_or("no user turn is recorded to quote")?.text)
    } else if request.quote_last_user_turn {
        turn.map(|turn| turn.text)
    } else {
        None
    };
    let mut kept = Vec::new();
    for (name, bytes) in request.keep {
        if bytes.is_empty() || bytes.len() > LIMIT {
            return Err(format!("{name}: a kept file holds 1 to {LIMIT} bytes").into());
        }
        let found = digest(bytes);
        artifacts.put(&found, bytes)?;
        kept.push(KeptFile {
            name: name.clone(),
            digest: found,
            size: bytes.len() as u64,
        });
    }
    let now = context.clock.now_ms();
    let tx = context.store.begin()?;
    tx.save_session_event(&SessionRecord {
        key: format!("savepoint:{now}"),
        session: String::new(),
        run_id: Some(run.id.clone()),
        event: Event {
            observation: Observation::Savepoint {
                commit: request.commit.to_owned(),
                kept: kept.clone(),
                next: next.clone(),
                words: words.clone(),
            },
            repo: Some(run.repository.to_string_lossy().into_owned()),
            tree: Some(request.tree.to_owned()),
            at_ms: now,
        },
    })?;
    if words.is_some() && unattended {
        // The user asked to stop: the mode ends with the pause.
        if let Some(turn) = &words {
            tx.save_session_event(&SessionRecord {
                key: format!("ruling:savepoint:{now}"),
                session: String::new(),
                run_id: Some(run.id.clone()),
                event: Event {
                    observation: Observation::Ruling {
                        text: turn.clone(),
                        source: crate::detect::RulingSource::Marked,
                        asked: None,
                        tag: Some(crate::autonomy::ATTENDED.to_owned()),
                    },
                    repo: Some(run.repository.to_string_lossy().into_owned()),
                    tree: None,
                    at_ms: now,
                },
            })?;
        }
    }
    tx.commit()?;
    // Read it back as `continue` does: from the store alone.
    let records = context.store.read()?;
    let point = savepoint_of(records.as_ref(), &run.id)?
        .ok_or("the savepoint was not found in the store")?;
    let ownership = Ownership::from_records(&records.transfers(&run.id)?);
    let current = load_run(records.as_ref(), &run.id)?.ok_or("unknown run")?;
    let again = describe(&next_action(
        records.as_ref(),
        &current,
        &ownership,
        runner,
        store_path,
    )?);
    if point.next.is_empty() || point.next != again {
        return Err(format!(
            "the resume point does not read back: the next step was recorded as {:?} and `continue` now says {again:?}",
            point.next
        )
        .into());
    }
    for file in &point.kept {
        let stored = artifacts.get(&file.digest, LIMIT)?;
        if stored.as_deref().map(digest).as_deref() != Some(file.digest.as_str()) {
            return Err(format!(
                "kept file {} ({}) is missing or changed in Haydn's home",
                file.name, file.digest
            )
            .into());
        }
    }
    Ok(SavepointReport {
        run_id: run.id,
        savepoint: point,
        verified: true,
        pushed: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_next_step_names_its_command_and_who_runs_it() {
        let next = NextAction::Verified {
            subject: "t".to_owned(),
        };
        assert_eq!(describe(&next), "verified");
    }
}
