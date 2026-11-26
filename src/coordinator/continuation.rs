//! `continue --run`: take the coordinator's own next steps, launch and
//! reconcile, up to a bound, and hand control back at the first action that
//! needs the agent's judgment or the operator (ADR 0011). A step that brings
//! the run back to a state it has already passed through with the same
//! action stops the continuation rather than being retried (ADR 0034).
//! Nothing here waits: an observation still outstanding comes back as that
//! repeat, with the pending response that explains it.

use std::path::Path;

use sha2::{Digest, Sha256};

use super::ports::RunnerOptions;
use super::status::next_action;
use super::*;
use crate::transfer::Ownership;

const VERSION: u32 = 1;

/// What `continue` reports.
#[derive(Serialize, JsonSchema)]
pub struct ContinueReport {
    schema_version: u32,
    run_id: String,
    max_transitions: u32,
    /// The steps taken, in order.
    transitions: Vec<Transition>,
    stop: Stop,
    /// The run's revision where the continuation stopped.
    revision: String,
    next_action: NextAction,
}

/// One coordinator step, the request it sent and the response recorded.
#[derive(Serialize, JsonSchema)]
struct Transition {
    action: Step,
    attempt_id: String,
    request_id: String,
    from_revision: String,
    response: Response,
}

/// The only actions `continue` takes itself.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Step {
    Launch,
    ReconcileAttempt,
}

/// Why the continuation handed control back.
#[derive(Serialize, JsonSchema)]
#[serde(tag = "reason", rename_all = "snake_case")]
enum Stop {
    /// The next action needs the agent's judgment, including a scope or
    /// finding hold, which the agent may settle or hand to the operator.
    NeedsAgent,
    /// The next action is the operator's, at an interactive terminal.
    NeedsOperator,
    /// Another store owns the run.
    Transferred,
    /// The run was archived and is read-only.
    Archived,
    /// `max_transitions` steps were taken.
    TransitionLimit,
    /// The run and its next action are the same as after
    /// `first_seen_after` transitions; the last response says why.
    Repeated {
        fingerprint: String,
        first_seen_after: u32,
    },
}

pub fn continue_run(
    context: RunContext<'_>,
    runner: &dyn RunnerOptions,
    executor: Option<Executor<'_>>,
    store: Option<&Path>,
    run_id: &str,
    max_transitions: u32,
) -> Result<ContinueReport> {
    validate_id(run_id)?;
    let missing = || format!("run {run_id} is not recorded in this store");
    if !context.store.exists() {
        return Err(missing().into());
    }
    let mut seen: Vec<String> = Vec::new();
    let mut transitions = Vec::new();
    loop {
        let (mut run, action) = {
            let records = context.store.read()?;
            let run = load_run(records.as_ref(), run_id)?.ok_or_else(missing)?;
            let ownership = Ownership::from_records(&records.transfers(run_id)?);
            let action = next_action(records.as_ref(), &run, &ownership, runner, store)?;
            (run, action)
        };
        let revision = run.revision.to_string();
        let stop = |stop, transitions, next_action| ContinueReport {
            schema_version: VERSION,
            run_id: run_id.to_owned(),
            max_transitions,
            transitions,
            stop,
            revision: revision.clone(),
            next_action,
        };
        let (step, attempt_id) = match &action {
            NextAction::Launch { attempt_id, .. } => (Step::Launch, attempt_id.clone()),
            NextAction::ReconcileAttempt { attempt_id, .. } => {
                (Step::ReconcileAttempt, attempt_id.clone())
            }
            NextAction::SelectVerifier { .. }
            | NextAction::InterpretReceipt { .. }
            | NextAction::ResolveScope { .. }
            | NextAction::DisposeFindings { .. }
            | NextAction::AssignmentHeld { .. } => {
                return Ok(stop(Stop::NeedsAgent, transitions, action));
            }
            NextAction::AwaitApproval { .. }
            | NextAction::CheckpointHeld { .. }
            | NextAction::Paused { .. }
            | NextAction::RevisionHeld { .. }
            | NextAction::IntegrationHeld { .. } => {
                return Ok(stop(Stop::NeedsOperator, transitions, action));
            }
            NextAction::Archived { .. } => {
                return Ok(stop(Stop::Archived, transitions, action));
            }
            NextAction::Transferred { .. } => {
                return Ok(stop(Stop::Transferred, transitions, action));
            }
        };
        let fingerprint = fingerprint(&mut run, step, &attempt_id)?;
        if let Some(index) = seen.iter().position(|seen| *seen == fingerprint) {
            let repeated = Stop::Repeated {
                fingerprint,
                first_seen_after: u32::try_from(index)?,
            };
            return Ok(stop(repeated, transitions, action));
        }
        if transitions.len() >= max_transitions as usize {
            return Ok(stop(Stop::TransitionLimit, transitions, action));
        }
        seen.push(fingerprint);
        let (NextAction::Launch { command, .. } | NextAction::ReconcileAttempt { command, .. }) =
            action
        else {
            unreachable!("only launch and reconcile reach here");
        };
        let request = command
            .stdin
            .ok_or("a coordinator step carries its request")?;
        let (Request::Launch { request_id, .. } | Request::Reconcile { request_id, .. }) = &request
        else {
            return Err("a coordinator step is a launch or a reconcile".into());
        };
        let request_id = request_id.clone();
        let response = dispatch(context, request, executor, false)?;
        transitions.push(Transition {
            action: step,
            attempt_id,
            request_id,
            from_revision: revision,
            response,
        });
    }
}

/// The runner identity approved for the run's current attempt, when its
/// next step is one `continue` takes.
pub fn approved_runner(context: RunContext<'_>, run_id: &str) -> Result<Option<String>> {
    if !context.store.exists() {
        return Ok(None);
    }
    let records = context.store.read()?;
    let Some(run) = load_run(records.as_ref(), run_id)? else {
        return Ok(None);
    };
    Ok(match next_step(&run) {
        Next::Launch | Next::ReconcileAttempt => run
            .attempts
            .last()
            .and_then(|attempt| attempt.runner.clone()),
        _ => None,
    })
}

/// The run's state apart from its revision and lease, with the step it
/// calls for: the same fingerprint twice means no step changed anything.
fn fingerprint(run: &mut Run, step: Step, attempt_id: &str) -> Result<String> {
    run.revision = 0;
    run.lease = None;
    let state = serde_json::to_string(&*run)?;
    let digest = Sha256::digest(format!("{state}\0{step:?}\0{attempt_id}"));
    Ok(digest.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    }))
}
