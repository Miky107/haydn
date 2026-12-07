//! Task revisions and operator decisions (ADR 0028): a confirmed change of
//! the requested outcome and criteria, the hold it places on work bound to
//! an earlier revision, and the digest that binds an operator's answer to
//! the decision presentation it saw.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    Attempt, AttemptState, Disposition, Input, Request, Response, Run, clear_unused_steps,
    dispatch, load_run, record_run, refuse, replay, validate_id,
};
use crate::{
    Result,
    coordinator::ports::{Clock, Ids, Operator, RunContext, Transaction},
    generated::sha256_hex,
    weakening,
};

const MAX_CRITERIA: usize = 50;

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct TaskRevision {
    /// Counts from 1; work reserved before any revision belongs to revision 0.
    number: u32,
    request_id: String,
    /// The run revision the operator revised.
    predecessor: String,
    source: String,
    reason: String,
    previous_outcome: Option<String>,
    outcome: String,
    previous_criteria: Vec<String>,
    criteria: Vec<String>,
    /// Reserved or approved attempts of an earlier revision, held for a decision.
    held_attempts: Vec<String>,
    /// Launched attempts; their effects stay recorded against their own revision.
    reconciling_attempts: Vec<String>,
    /// Delivery obligations the policy governs; the revision leaves them in force.
    retained_obligations: Vec<String>,
    decision_id: Option<String>,
}

impl TaskRevision {
    pub(super) fn outcome_text(&self) -> &str {
        &self.outcome
    }

    /// What was asked before the first revision changed it.
    pub(super) fn initial_outcome(&self) -> Option<&str> {
        self.previous_outcome.as_deref()
    }

    pub(super) fn criteria_text(&self) -> &[String] {
        &self.criteria
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Choice {
    /// Bind the held attempts to the current task revision.
    Keep,
    /// Retire the held attempts unlaunched.
    Retire,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct DecisionOption {
    number: u32,
    choice: Choice,
    label: String,
    consequence: String,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct Decision {
    id: String,
    /// The task revision whose acceptance raised the question.
    task_revision: u32,
    question: String,
    options: Vec<DecisionOption>,
    attempt_ids: Vec<String>,
    /// SHA-256 of the presentation and the material inputs it depends on.
    digest: String,
    #[serde(flatten)]
    state: DecisionState,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum DecisionState {
    Pending,
    Settled {
        option: u32,
        request_id: String,
        decided_revision: String,
    },
    /// The premise changed; a later presentation, if any, asks again.
    Superseded {
        reason: String,
        replacement_id: Option<String>,
        /// The response that arrived for this presentation after its premise changed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        response: Option<SupersededResponse>,
    },
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct SupersededResponse {
    option: u32,
    request_id: String,
}

/// What a decision digest covers, in a fixed field order.
#[derive(Serialize)]
struct Basis<'a> {
    run_id: &'a str,
    decision_id: &'a str,
    question: &'a str,
    options: &'a [DecisionOption],
    task_revision: u32,
    outcome: Option<&'a str>,
    criteria: &'a [String],
    scope: &'a [String],
    attempts: Vec<BasisAttempt<'a>>,
}

#[derive(Serialize)]
struct BasisAttempt<'a> {
    attempt_id: &'a str,
    subject: Option<&'a str>,
    verifier: Option<&'a str>,
    held: bool,
}

pub(super) fn outcome(run: &Run) -> Option<&str> {
    run.task_revisions
        .last()
        .map(|revision| revision.outcome.as_str())
}

pub(super) fn current(run: &Run) -> u32 {
    run.task_revisions
        .last()
        .map_or(0, |revision| revision.number)
}

/// An unlaunched attempt bound to an earlier task revision cannot launch.
pub(super) fn held(run: &Run, attempt: &Attempt) -> bool {
    matches!(
        attempt.disposition,
        AttemptState::Reserved | AttemptState::Approved
    ) && attempt.task_revision < current(run)
}

/// The pending decision that covers an attempt.
pub(super) fn pending_for<'a>(run: &'a Run, attempt_id: &str) -> Option<&'a Decision> {
    run.decisions.iter().find(|decision| {
        matches!(decision.state, DecisionState::Pending)
            && decision.attempt_ids.iter().any(|id| id == attempt_id)
    })
}

pub(super) fn pending(run: &Run) -> bool {
    run.decisions
        .iter()
        .any(|decision| matches!(decision.state, DecisionState::Pending))
}

impl Decision {
    pub(super) fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn digest(&self) -> &str {
        &self.digest
    }

    pub(super) fn option_numbers(&self) -> impl Iterator<Item = u32> + '_ {
        self.options.iter().map(|option| option.number)
    }
}

fn digest(run: &Run, decision: &Decision) -> Result<String> {
    let task = run.task_revisions.last();
    let attempts = decision
        .attempt_ids
        .iter()
        .map(|id| {
            let attempt = run.attempts.iter().find(|attempt| attempt.id == *id);
            BasisAttempt {
                attempt_id: id,
                subject: attempt.map(|attempt| attempt.subject.as_str()),
                verifier: attempt.map(|attempt| attempt.binding.id.as_str()),
                held: attempt.is_some_and(|attempt| held(run, attempt)),
            }
        })
        .collect();
    let basis = Basis {
        run_id: &run.id,
        decision_id: &decision.id,
        question: &decision.question,
        options: &decision.options,
        task_revision: current(run),
        outcome: task.map(|task| task.outcome.as_str()),
        criteria: task.map_or(&[], |task| &task.criteria),
        scope: &run.scope,
        attempts,
    };
    Ok(sha256_hex(serde_json::to_string(&basis)?.as_bytes()))
}

fn stale_work_decision(ids: &dyn Ids, run: &Run, attempt_ids: Vec<String>) -> Result<Decision> {
    let option = |number, choice, label: &str, consequence: &str| DecisionOption {
        number,
        choice,
        label: label.to_owned(),
        consequence: consequence.to_owned(),
    };
    let mut decision = Decision {
        id: ids.new_id(),
        task_revision: current(run),
        question:
            "Attempts reserved under an earlier task revision are held. Should they still run?"
                .to_owned(),
        options: vec![
            option(
                1,
                Choice::Keep,
                "Keep",
                "The attempts join the current revision and may launch once approved.",
            ),
            option(
                2,
                Choice::Retire,
                "Retire",
                "The attempts are retired unlaunched; reserve new work for the revised task.",
            ),
        ],
        attempt_ids,
        digest: String::new(),
        state: DecisionState::Pending,
    };
    decision.digest = digest(run, &decision)?;
    Ok(decision)
}

fn validate_text(text: &str, limit: usize, what: &str) -> Result<()> {
    if text.trim().is_empty() || text.chars().count() > limit || text.chars().any(char::is_control)
    {
        return Err(format!("{what} must contain 1 to {limit} printable characters").into());
    }
    Ok(())
}

fn validate_task(outcome: &str, criteria: &[String], reason: &str) -> Result<()> {
    validate_text(outcome, 2000, "task outcome")?;
    validate_text(reason, 500, "task revision reason")?;
    if criteria.len() > MAX_CRITERIA {
        return Err(format!("a task takes at most {MAX_CRITERIA} criteria").into());
    }
    for criterion in criteria {
        validate_text(criterion, 500, "each criterion")?;
    }
    Ok(())
}

fn unchanged(run: &Run, outcome: &str, criteria: &[String]) -> bool {
    run.task_revisions
        .last()
        .is_some_and(|task| task.outcome == outcome && task.criteria == criteria)
}

#[allow(clippy::too_many_arguments)]
pub fn revise_task(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: String,
    revision: String,
    request_id: String,
    outcome: String,
    criteria: Vec<String>,
    reason: String,
) -> Result<Response> {
    validate_id(&request_id)?;
    validate_task(&outcome, &criteria, &reason)?;
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id.clone()),
        request_id: request_id.clone(),
        expected_revision: Some(revision.clone()),
        input: Input::ReviseTask {
            outcome: outcome.clone(),
            criteria: criteria.clone(),
            reason: reason.clone(),
        },
    };
    let conn = context.store.read()?;
    if let Some(result) = replay(
        conn.as_ref(),
        &request_id,
        &serde_json::to_string(&request)?,
    )? {
        return Ok(result);
    }
    let run = load_run(conn.as_ref(), &run_id)?.ok_or("unknown run")?;
    if revision != run.revision.to_string() {
        return Ok(refuse(
            Disposition::Stale,
            "task revision requires the current run revision",
        ));
    }
    if unchanged(&run, &outcome, &criteria) {
        return Ok(refuse(
            Disposition::Unchanged,
            "the requested outcome and criteria match the current task",
        ));
    }
    operator.require_available()?;
    let (held, reconciling) = affected(&run);
    let task = run.task_revisions.last();
    let presentation = format!(
        "Confirm the task revision for the selected run.\nRepository: {:?}\nRun: {}\nRevision: {}\nTask revision: {} -> {}\nCurrent outcome: {:?}\nRequested outcome: {:?}\nCurrent criteria: {:?}\nRequested criteria: {:?}\nReason: {:?}\nAttempts held for a decision: {:?}\nAttempts to reconcile: {:?}\nObligations kept in force: {:?}",
        run.repository,
        run.id,
        revision,
        current(&run),
        current(&run) + 1,
        task.map(|task| &task.outcome),
        outcome,
        task.map_or(&[][..], |task| &task.criteria),
        criteria,
        reason,
        held,
        reconciling,
        obligations(&run),
    );
    if !operator.confirm(&presentation, "revise")? {
        return Ok(refuse(Disposition::Declined, "task revision declined"));
    }
    drop(conn);
    dispatch(context, request, None, true)
}

fn affected(run: &Run) -> (Vec<String>, Vec<String>) {
    let ids = |states: &[AttemptState]| {
        run.attempts
            .iter()
            .filter(|attempt| states.contains(&attempt.disposition))
            .map(|attempt| attempt.id.clone())
            .collect()
    };
    (
        ids(&[AttemptState::Reserved, AttemptState::Approved]),
        ids(&[AttemptState::Running, AttemptState::OutcomeUnknown]),
    )
}

fn obligations(run: &Run) -> Vec<String> {
    let Some(policy) = &run.delivery_policy else {
        return Vec::new();
    };
    let mut kept = policy.required_verifiers.clone();
    if policy.independent_review {
        kept.push("independent_review".to_owned());
    }
    if policy.external_approvals.is_some() {
        kept.push("external_approvals".to_owned());
    }
    if policy.external_checks.is_some() {
        kept.push("external_checks".to_owned());
    }
    kept
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_task_revision(
    ids: &dyn Ids,
    tx: &dyn Transaction,
    clock: &dyn Clock,
    run: &mut Run,
    request_id: &str,
    outcome: String,
    criteria: Vec<String>,
    reason: String,
) -> Result<Response> {
    if let Err(error) = validate_task(&outcome, &criteria, &reason) {
        return Ok(super::reject(error.to_string()));
    }
    if unchanged(run, &outcome, &criteria) {
        return Ok(refuse(
            Disposition::Unchanged,
            "the requested outcome and criteria match the current task",
        ));
    }
    for evaluation in &mut run.evaluations {
        evaluation.retire_pending("task revised before review admission");
    }
    let (held, reconciling) = affected(run);
    let previous = run.task_revisions.last();
    // A criterion the revised task no longer states is no longer judged.
    let mut changes: Vec<weakening::Change> = previous
        .map(|task| task.criteria.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|earlier| !criteria.contains(earlier))
        .map(|earlier| weakening::Change::RemovedCriterion(earlier.clone()))
        .collect();
    changes.extend(
        criteria
            .iter()
            .filter(|now| !previous.is_some_and(|task| task.criteria.contains(now)))
            .map(|now| weakening::Change::AddedCriterion(now.clone())),
    );
    let weakened = weakening::weakenings(&changes, &reason);
    let revision = TaskRevision {
        number: current(run) + 1,
        request_id: request_id.to_owned(),
        predecessor: run.revision.to_string(),
        source: "local_operator".to_owned(),
        reason,
        previous_outcome: previous.map(|task| task.outcome.clone()),
        outcome,
        previous_criteria: previous
            .map(|task| task.criteria.clone())
            .unwrap_or_default(),
        criteria,
        held_attempts: held.clone(),
        reconciling_attempts: reconciling,
        retained_obligations: obligations(run),
        decision_id: None,
    };
    run.task_revisions.push(revision);
    run.weakenings.extend(weakened);
    let decision = if held.is_empty() {
        None
    } else {
        Some(stale_work_decision(ids, run, held)?)
    };
    for earlier in &mut run.decisions {
        if matches!(earlier.state, DecisionState::Pending) {
            earlier.state = DecisionState::Superseded {
                reason: "a later task revision replaced its premise".to_owned(),
                replacement_id: decision.as_ref().map(|decision| decision.id.clone()),
                response: None,
            };
        }
    }
    if let Some(decision) = &decision {
        if let Some(task) = run.task_revisions.last_mut() {
            task.decision_id = Some(decision.id.clone());
        }
        run.decisions.push(decision.clone());
    }
    record_run(tx, clock, run, "task_revised")?;
    Ok(Disposition::TaskRevised {
        run_id: run.id.clone(),
        decided_revision: run.revision.to_string(),
        task_revision: Box::new(
            run.task_revisions
                .last()
                .cloned()
                .ok_or("revision missing")?,
        ),
        decision: decision.map(Box::new),
    }
    .into())
}

pub fn decide(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: String,
    decision_id: String,
    digest: String,
    option: u32,
    request_id: String,
) -> Result<Response> {
    validate_id(&request_id)?;
    validate_id(&decision_id)?;
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id.clone()),
        request_id: request_id.clone(),
        expected_revision: None,
        input: Input::Decide {
            decision_id: decision_id.clone(),
            digest: digest.clone(),
            option,
        },
    };
    let conn = context.store.read()?;
    if let Some(result) = replay(
        conn.as_ref(),
        &request_id,
        &serde_json::to_string(&request)?,
    )? {
        return Ok(result);
    }
    let run = load_run(conn.as_ref(), &run_id)?.ok_or("unknown run")?;
    let decision = run
        .decisions
        .iter()
        .find(|decision| decision.id == decision_id)
        .ok_or("unknown decision")?;
    // A settled or superseded decision only reports; nothing new needs the operator.
    if matches!(decision.state, DecisionState::Pending) {
        if decision.digest != digest {
            return Ok(refuse(
                Disposition::Stale,
                "the digest does not name this decision's presentation",
            ));
        }
        let chosen = decision
            .options
            .iter()
            .find(|choice| choice.number == option)
            .ok_or("the decision has no such option")?;
        operator.require_available()?;
        let options: String = decision
            .options
            .iter()
            .map(|choice| {
                format!(
                    "\n  {}. {}: {}",
                    choice.number, choice.label, choice.consequence
                )
            })
            .collect();
        let task = run.task_revisions.last();
        let presentation = format!(
            "Confirm the answer to this decision for the selected run.\nRepository: {:?}\nRun: {}\nDecision: {}\nDigest: {}\nTask revision: {}\nOutcome: {:?}\nCriteria: {:?}\nAttempts: {:?}\nQuestion: {}\nOptions:{}\nChosen: {}. {}",
            run.repository,
            run.id,
            decision.id,
            decision.digest,
            current(&run),
            task.map(|task| &task.outcome),
            task.map_or(&[][..], |task| &task.criteria),
            decision.attempt_ids,
            decision.question,
            options,
            chosen.number,
            chosen.label,
        );
        if !operator.confirm(&presentation, "decide")? {
            return Ok(refuse(Disposition::Declined, "decision declined"));
        }
    }
    drop(conn);
    dispatch(context, request, None, true)
}

/// Settle the decision once for its presentation, or re-present it when its premise changed.
#[allow(clippy::too_many_arguments)]
pub(super) fn settle(
    ids: &dyn Ids,
    tx: &dyn Transaction,
    clock: &dyn Clock,
    run: &mut Run,
    request_id: &str,
    decision_id: &str,
    presented: &str,
    option: u32,
) -> Result<Response> {
    let Some(index) = run.decisions.iter().position(|d| d.id == decision_id) else {
        return Ok(refuse(Disposition::Pending, "decision does not exist"));
    };
    let decision = run.decisions[index].clone();
    match &decision.state {
        DecisionState::Settled {
            option: settled,
            decided_revision,
            ..
        } if *settled == option => {
            return settled_response(run, &decision, option, decided_revision.clone());
        }
        DecisionState::Settled { option, .. } => {
            return Ok(refuse(
                Disposition::Conflict,
                format!(
                    "decision is settled with option {option}; revise the task to change intent"
                ),
            ));
        }
        DecisionState::Superseded { replacement_id, .. } => {
            return Ok(refuse(
                Disposition::Stale,
                match replacement_id {
                    Some(id) => format!("decision was superseded by decision {id}"),
                    None => "decision was superseded and no longer applies".to_owned(),
                },
            ));
        }
        DecisionState::Pending => {}
    }
    if decision.digest != presented {
        return Ok(refuse(
            Disposition::Stale,
            "the digest does not name this decision's presentation",
        ));
    }
    let Some(choice) = decision
        .options
        .iter()
        .find(|choice| choice.number == option)
        .map(|choice| choice.choice)
    else {
        return Ok(super::reject("the decision has no such option"));
    };
    if digest(run, &decision)? != decision.digest {
        let still_held: Vec<String> = decision
            .attempt_ids
            .iter()
            .filter(|id| {
                run.attempts
                    .iter()
                    .any(|attempt| attempt.id == **id && held(run, attempt))
            })
            .cloned()
            .collect();
        let replacement = if still_held.is_empty() {
            None
        } else {
            Some(stale_work_decision(ids, run, still_held)?)
        };
        run.decisions[index].state = DecisionState::Superseded {
            reason: "its material basis changed before the response arrived".to_owned(),
            replacement_id: replacement.as_ref().map(|decision| decision.id.clone()),
            response: Some(SupersededResponse {
                option,
                request_id: request_id.to_owned(),
            }),
        };
        if let Some(replacement) = &replacement {
            run.decisions.push(replacement.clone());
        }
        record_run(tx, clock, run, "decision_represented")?;
        return Ok(Disposition::DecisionRepresented {
            run_id: run.id.clone(),
            superseded_id: decision.id,
            replacement: replacement.map(Box::new),
            decided_revision: run.revision.to_string(),
        }
        .into());
    }
    let number = current(run);
    for attempt in &mut run.attempts {
        if !decision.attempt_ids.contains(&attempt.id) {
            continue;
        }
        match choice {
            Choice::Keep => attempt.task_revision = number,
            Choice::Retire => {
                attempt.disposition = AttemptState::Retired;
                clear_unused_steps(&mut run.checkpoints, &attempt.id);
            }
        }
    }
    let decided_revision = (run.revision + 1).to_string();
    run.decisions[index].state = DecisionState::Settled {
        option,
        request_id: request_id.to_owned(),
        decided_revision: decided_revision.clone(),
    };
    record_run(tx, clock, run, "decision_settled")?;
    settled_response(run, &decision, option, decided_revision)
}

fn settled_response(
    run: &Run,
    decision: &Decision,
    option: u32,
    decided_revision: String,
) -> Result<Response> {
    let choice = decision
        .options
        .iter()
        .find(|choice| choice.number == option)
        .ok_or("settled option is missing")?;
    Ok(Disposition::DecisionSettled {
        run_id: run.id.clone(),
        decision_id: decision.id.clone(),
        option,
        choice: choice.choice,
        attempt_ids: decision.attempt_ids.clone(),
        decided_revision,
    }
    .into())
}
