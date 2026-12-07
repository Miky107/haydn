//! `continue --run`: take the coordinator's own next steps, launch and
//! reconcile, up to a bound, and hand control back at the first action that
//! needs the agent's judgment or the operator (ADR 0011). A step that brings
//! the run back to a state it has already passed through with the same
//! action stops the continuation rather than being retried (ADR 0034).
//! Nothing here waits: an observation still outstanding comes back as that
//! repeat, with the pending response that explains it.
//!
//! Each transition is recorded as it completes, and the report when the
//! continuation stops, under its request id: the same id replays the
//! report, or resumes an interrupted continuation within its original
//! bound.

use std::path::Path;

use sha2::{Digest, Sha256};

use super::delivery::record_delivery;
use super::ports::RunnerOptions;
use super::status::next_action;
use super::*;
use crate::transfer::Ownership;

const VERSION: u32 = 1;

/// What `continue` reports.
#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ContinueReport {
    schema_version: u32,
    run_id: String,
    request_id: String,
    max_transitions: u32,
    /// The steps taken, in order.
    transitions: Vec<Transition>,
    stop: Stop,
    /// The run's revision where the continuation stopped.
    revision: String,
    /// What the run's record calls for and the run was not told yet; told
    /// once for the run and never part of the recorded report (`triggers`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    guidance: Vec<String>,
    next_action: NextAction,
}

/// One coordinator step, the request it sent and the response recorded.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct Transition {
    action: Step,
    attempt_id: String,
    request_id: String,
    from_revision: String,
    response: Response,
}

/// The only actions `continue` takes itself.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Step {
    Launch,
    ReconcileAttempt,
    /// Record delivery without a confirmation, where the run allows it.
    Deliver,
}

/// Why the continuation handed control back.
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "reason", rename_all = "snake_case")]
enum Stop {
    /// The next action needs the agent's judgment, including a scope or
    /// finding hold, which the agent may settle or hand to the operator.
    NeedsAgent,
    /// The next action is a hold or an attestation the agent runs by hand.
    NeedsOperator,
    /// The latest candidate passed and there is no delivery to record.
    Verified,
    /// The latest candidate is delivered; no step remains.
    Delivered,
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

/// A recorded continuation, as `history` and `status` show it.
#[derive(Serialize, JsonSchema)]
pub(super) struct ContinuationSummary {
    request_id: String,
    max_transitions: u32,
    /// The steps taken, in order.
    steps: Vec<Step>,
    stop: Stop,
    /// The revision the continuation started from.
    from_revision: String,
    /// The revision it stopped at.
    revision: String,
}

impl ContinueReport {
    /// The last step left an observation outstanding, so asking again later
    /// can move the run. A delivery that stayed refused is not one.
    pub fn waiting(&self) -> bool {
        matches!(self.stop, Stop::Repeated { .. })
            && matches!(self.next_action, NextAction::ReconcileAttempt { .. })
    }
}

pub fn continue_run(
    context: RunContext<'_>,
    runner: &dyn RunnerOptions,
    executor: Option<Executor<'_>>,
    store: Option<&Path>,
    run_id: &str,
    request_id: &str,
    max_transitions: u32,
) -> Result<ContinueReport> {
    validate_id(run_id)?;
    validate_id(request_id)?;
    let missing = || format!("run {run_id} is not recorded in this store");
    if !context.store.exists() {
        return Err(missing().into());
    }
    let record = |ordinal| {
        serde_json::to_string(&Request::Continue {
            schema_version: 1,
            run_id: run_id.to_owned(),
            request_id: request_id.to_owned(),
            max_transitions,
            ordinal,
        })
    };
    let payload = record(None)?;
    let mut transitions = {
        let records = context.store.read()?;
        if let Some(report) = recorded(records.as_ref(), request_id, &payload)? {
            return Ok(report);
        }
        let mut transitions = Vec::new();
        loop {
            let ordinal = u32::try_from(transitions.len())?;
            let Some((previous, result)) = records.request(&step_id(request_id, ordinal))? else {
                break;
            };
            if previous != record(Some(ordinal))? {
                return Err(conflict(request_id).into());
            }
            let response: Response = serde_json::from_str(&result)?;
            let Disposition::ContinuationStepped { transition, .. } = response.disposition else {
                return Err(conflict(request_id).into());
            };
            transitions.push(*transition);
        }
        transitions
    };
    let mut seen: Vec<String> = Vec::new();
    loop {
        let (mut run, action) = {
            let records = context.store.read()?;
            let run = load_run(records.as_ref(), run_id)?.ok_or_else(missing)?;
            let ownership = Ownership::from_records(&records.transfers(run_id)?);
            let action = next_action(records.as_ref(), &run, &ownership, runner, store)?;
            (run, action)
        };
        let revision = run.revision.to_string();
        let stop = |stop, transitions, next_action| {
            let report = ContinueReport {
                schema_version: VERSION,
                run_id: run_id.to_owned(),
                request_id: request_id.to_owned(),
                max_transitions,
                transitions,
                stop,
                revision: revision.clone(),
                guidance: Vec::new(),
                next_action,
            };
            let mut report = finish(context, &payload, report)?;
            report.guidance = super::guidance::tell_run(context.store, context.clock, run_id);
            Ok(report)
        };
        let (step, attempt_id) = match &action {
            NextAction::Launch { attempt_id, .. } => (Step::Launch, attempt_id.clone()),
            NextAction::ReconcileAttempt { attempt_id, .. } => {
                (Step::ReconcileAttempt, attempt_id.clone())
            }
            NextAction::Deliver { .. } if super::automatic::delivers(&run) => {
                let latest = super::current_attempt(&run).ok_or("a delivery follows an attempt")?;
                (Step::Deliver, latest.id.clone())
            }
            NextAction::SelectVerifier { .. }
            | NextAction::InterpretReceipt { .. }
            | NextAction::ApproveAutomatically { .. }
            | NextAction::AwaitApproval { .. }
            | NextAction::DefineEnvironment { .. }
            | NextAction::Deliver { .. }
            | NextAction::ResolveScope { .. }
            | NextAction::DisposeFindings { .. }
            | NextAction::QualifyReviewer { .. }
            | NextAction::AssignmentHeld { .. } => {
                return stop(Stop::NeedsAgent, transitions, action);
            }
            NextAction::CheckpointHeld { .. }
            | NextAction::Paused { .. }
            | NextAction::RevisionHeld { .. }
            | NextAction::IntegrationHeld { .. }
            | NextAction::BudgetHeld { .. }
            | NextAction::AttestCriteria { .. } => {
                return stop(Stop::NeedsOperator, transitions, action);
            }
            NextAction::Verified { .. } => {
                return stop(Stop::Verified, transitions, action);
            }
            NextAction::Delivered { .. } => {
                return stop(Stop::Delivered, transitions, action);
            }
            NextAction::Archived { .. } => {
                return stop(Stop::Archived, transitions, action);
            }
            NextAction::Transferred { .. } => {
                return stop(Stop::Transferred, transitions, action);
            }
        };
        let fingerprint = fingerprint(&mut run, step, &attempt_id)?;
        if let Some(index) = seen.iter().position(|seen| *seen == fingerprint) {
            let repeated = Stop::Repeated {
                fingerprint,
                first_seen_after: u32::try_from(index)?,
            };
            return stop(repeated, transitions, action);
        }
        if transitions.len() >= max_transitions as usize {
            return stop(Stop::TransitionLimit, transitions, action);
        }
        seen.push(fingerprint);
        let (step_request, response) = match action {
            NextAction::Deliver { subject, .. } => {
                let ordinal = u32::try_from(transitions.len())?;
                let id = step_id(&format!("{request_id}-deliver"), ordinal);
                let response = record_delivery(context, true, run_id, &subject, &id)?;
                (id, response)
            }
            NextAction::Launch { command, .. } | NextAction::ReconcileAttempt { command, .. } => {
                let request = command
                    .stdin
                    .ok_or("a coordinator step carries its request")?;
                let (Request::Launch { request_id: id, .. }
                | Request::Reconcile { request_id: id, .. }) = &request
                else {
                    return Err("a coordinator step is a launch or a reconcile".into());
                };
                let id = id.clone();
                (id, dispatch(context, request, executor, false)?)
            }
            _ => unreachable!("only launch, reconcile and delivery reach here"),
        };
        let ordinal = u32::try_from(transitions.len())?;
        let stepped = Response::from(Disposition::ContinuationStepped {
            run_id: run_id.to_owned(),
            continuation_id: request_id.to_owned(),
            ordinal,
            transition: Box::new(Transition {
                action: step,
                attempt_id,
                request_id: step_request,
                from_revision: revision,
                response,
            }),
        });
        let tx = context.store.begin()?;
        let id = step_id(request_id, ordinal);
        record_request(tx.as_ref(), &id, &record(Some(ordinal))?, &stepped)?;
        tx.commit()?;
        let Disposition::ContinuationStepped { transition, .. } = stepped.disposition else {
            unreachable!("recorded as a step");
        };
        transitions.push(*transition);
    }
}

/// The report recorded under `request_id`, if any.
fn recorded(
    records: &dyn Records,
    request_id: &str,
    payload: &str,
) -> Result<Option<ContinueReport>> {
    let Some((previous, result)) = records.request(request_id)? else {
        return Ok(None);
    };
    if previous != payload {
        return Err(conflict(request_id).into());
    }
    let response: Response = serde_json::from_str(&result)?;
    match response.disposition {
        Disposition::ContinuationRecorded { report, .. } => Ok(Some(*report)),
        _ => Err(conflict(request_id).into()),
    }
}

/// Record where the continuation stopped. A run that moved to another
/// store or was archived takes no record here; its report is the same
/// whenever it is asked for.
fn finish(
    context: RunContext<'_>,
    payload: &str,
    report: ContinueReport,
) -> Result<ContinueReport> {
    if matches!(report.stop, Stop::Transferred | Stop::Archived) {
        return Ok(report);
    }
    let request_id = report.request_id.clone();
    let response = Response::from(Disposition::ContinuationRecorded {
        run_id: report.run_id.clone(),
        report: Box::new(report),
    });
    let tx = context.store.begin()?;
    if let Err(error) =
        record_request(tx.as_ref(), &request_id, payload, &response).and_then(|()| tx.commit())
    {
        let records = context.store.read()?;
        return recorded(records.as_ref(), &request_id, payload)?.ok_or(error);
    }
    let Disposition::ContinuationRecorded { report, .. } = response.disposition else {
        unreachable!("recorded as a continuation");
    };
    Ok(*report)
}

fn conflict(request_id: &str) -> String {
    format!("request {request_id} was recorded with different inputs")
}

/// The id a continuation's transition is recorded under.
fn step_id(request_id: &str, ordinal: u32) -> String {
    let digest = Sha256::digest(format!("continue\0{request_id}\0{ordinal}"));
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes)
        .into_uuid()
        .to_string()
}

/// The run's recorded continuations, oldest first.
pub(super) fn continuations(
    records: &dyn Records,
    run_id: &str,
) -> Result<Vec<ContinuationSummary>> {
    let mut found = Vec::new();
    for (_, payload, result) in records.requests()? {
        if !payload.starts_with(r#"{"operation":"continue""#) {
            continue;
        }
        let request: Request = serde_json::from_str(&payload)?;
        let ours = matches!(
            &request,
            Request::Continue { run_id: id, ordinal: None, .. } if id == run_id
        );
        if !ours {
            continue;
        }
        let response: Response = serde_json::from_str(&result)?;
        if let Disposition::ContinuationRecorded { report, .. } = response.disposition {
            found.push(summary(*report));
        }
    }
    let revision = |summary: &ContinuationSummary| summary.revision.parse::<i64>().unwrap_or(0);
    found.sort_by(|a, b| (revision(a), &a.request_id).cmp(&(revision(b), &b.request_id)));
    Ok(found)
}

/// The run's latest `continue` stopped as a repeat and nothing has changed
/// since: its next step waits on something outside the session.
pub(super) fn repeated_now(records: &dyn Records, run: &Run) -> Result<bool> {
    Ok(continuations(records, &run.id)?.last().is_some_and(|last| {
        matches!(last.stop, Stop::Repeated { .. }) && last.revision == run.revision.to_string()
    }))
}

fn summary(report: ContinueReport) -> ContinuationSummary {
    ContinuationSummary {
        from_revision: report.transitions.first().map_or_else(
            || report.revision.clone(),
            |first| first.from_revision.clone(),
        ),
        steps: report.transitions.iter().map(|step| step.action).collect(),
        request_id: report.request_id,
        max_transitions: report.max_transitions,
        stop: report.stop,
        revision: report.revision,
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

/// The runner an attempt was approved with, so a command about the attempt
/// needs no runner flags.
pub fn attempt_runner(
    context: RunContext<'_>,
    run_id: &str,
    attempt_id: &str,
) -> Result<Option<String>> {
    if !context.store.exists() {
        return Ok(None);
    }
    let records = context.store.read()?;
    Ok(load_run(records.as_ref(), run_id)?.and_then(|run| {
        run.attempts
            .into_iter()
            .find(|attempt| attempt.id == attempt_id)
            .and_then(|attempt| attempt.runner)
    }))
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
