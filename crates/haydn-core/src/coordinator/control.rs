//! Run pauses and attempt cancellation (ADR 0042). Anyone with the run may pause it or cancel
//! an attempt; only the local operator continues a pause, through the checkpoint control.

use crate::checkpoint::{self, Checkpoint, Transition};
use crate::limits::Start;

use super::response::HeldBoundary;
use super::*;

/// A cancellation request bound to its attempt and, once launched, its execution identity.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct Cancellation {
    pub request_id: String,
    pub stop: Stop,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum Stop {
    /// The unlaunched reservation was retired; it can no longer start.
    Retired,
    /// The launch was claimed without an execution; the supervisor withdraws it before start.
    BeforeStart,
    /// A stop was requested and its result is not yet recorded.
    Requested { execution_id: String },
    /// The provider accepted the stop. The outcome stays pending until reconciled.
    Acknowledged { execution_id: String },
    /// The stop could not be requested; the execution may still run.
    Unavailable {
        execution_id: String,
        reason: String,
    },
}

pub(super) fn pause(
    context: RunContext<'_>,
    request_id: &str,
    payload: &str,
    run_id: &str,
    reason: Option<String>,
) -> Result<Response> {
    validate_id(request_id)?;
    if reason
        .as_ref()
        .is_some_and(|reason| reason.trim().is_empty() || reason.chars().count() > 500)
    {
        return Err("pause reason must contain 1 to 500 characters".into());
    }
    let tx = context.store.begin()?;
    if let Some(result) = replay(tx.as_ref(), request_id, payload)? {
        return Ok(result);
    }
    let Some(mut run) = load_run(tx.as_ref(), run_id)? else {
        return Ok(refuse(Disposition::Pending, "run does not exist"));
    };
    let hold = Checkpoint::pause(context.ids.new_id(), reason);
    let hold_id = hold.id.clone();
    run.limits
        .mark_start(context.clock, Start::CheckpointHeld, &hold_id);
    run.checkpoints.push(hold);
    let ids = |states: &[AttemptState]| {
        run.attempts
            .iter()
            .filter(|attempt| states.contains(&attempt.disposition))
            .map(|attempt| attempt.id.clone())
            .collect::<Vec<_>>()
    };
    let held_attempt_ids = ids(&[AttemptState::Reserved, AttemptState::Approved]);
    let active_attempt_ids = ids(&[AttemptState::Running, AttemptState::OutcomeUnknown]);
    record_run(tx.as_ref(), context.clock, &mut run, "paused")?;
    let result = Response::from(Disposition::Paused {
        run_id: run.id.clone(),
        hold_id,
        decided_revision: run.revision.to_string(),
        held_attempt_ids,
        active_attempt_ids,
    });
    record_request(tx.as_ref(), request_id, payload, &result)?;
    tx.commit()?;
    Ok(result)
}

/// Refuse admitting new work while a run pause is held.
pub(super) fn admission_hold(run: &Run) -> Option<Response> {
    let held = checkpoint::pauses(&run.checkpoints);
    (!held.is_empty()).then(|| transition_held(run, HeldBoundary::Admission, None, held))
}

/// Reach the holds on a delivery or integration of `subject`; `None` lets it cross.
pub(super) fn transition_hold(
    tx: &dyn Transaction,
    clock: &dyn ports::Clock,
    run: &mut Run,
    transition: Transition,
    subject: &str,
) -> Result<Option<Response>> {
    let boundary = checkpoint::before_transition(&mut run.checkpoints, transition, subject);
    if boundary.blocking_ids.is_empty() {
        return Ok(None);
    }
    if boundary.newly_held {
        for hold in &boundary.blocking_ids {
            run.limits.mark_start(clock, Start::CheckpointHeld, hold);
        }
        record_run(tx, clock, run, "checkpoint_reached")?;
    }
    let held = match transition {
        Transition::Integration => HeldBoundary::Integration,
        _ => HeldBoundary::Delivery,
    };
    Ok(Some(transition_held(
        run,
        held,
        Some(subject.to_owned()),
        boundary.blocking_ids,
    )))
}

fn transition_held(
    run: &Run,
    boundary: HeldBoundary,
    subject: Option<String>,
    checkpoint_ids: Vec<String>,
) -> Response {
    Disposition::TransitionHeld {
        run_id: run.id.clone(),
        boundary,
        subject,
        checkpoint_ids,
        decided_revision: run.revision.to_string(),
    }
    .into()
}

pub(super) fn cancel(
    context: RunContext<'_>,
    request_id: &str,
    payload: &str,
    run_id: &str,
    attempt_id: &str,
    executor: Option<Executor<'_>>,
) -> Result<Response> {
    validate_id(request_id)?;
    validate_id(attempt_id)?;
    let tx = context.store.begin()?;
    if let Some(result) = replay(tx.as_ref(), request_id, payload)? {
        return Ok(result);
    }
    let Some(mut run) = load_run(tx.as_ref(), run_id)? else {
        return Ok(refuse(Disposition::Pending, "run does not exist"));
    };
    let Some(attempt) = run
        .attempts
        .iter_mut()
        .find(|attempt| attempt.id == attempt_id)
    else {
        return Ok(refuse(Disposition::Pending, "attempt does not exist"));
    };
    if attempt.disposition.settled() {
        let result = Response::from(Disposition::AttemptAlreadyDisposed {
            attempt_id: attempt_id.to_owned(),
            state: attempt.disposition,
        });
        record_request(tx.as_ref(), request_id, payload, &result)?;
        tx.commit()?;
        return Ok(result);
    }
    let (stop, event) = match (&attempt.disposition, &attempt.execution) {
        (AttemptState::Reserved | AttemptState::Approved, _) => {
            attempt.disposition = AttemptState::Retired;
            (Stop::Retired, "attempt_cancelled")
        }
        (_, None) => (Stop::BeforeStart, "cancel_requested"),
        (_, Some(execution)) => (
            Stop::Requested {
                execution_id: execution.execution_id.clone(),
            },
            "cancel_requested",
        ),
    };
    let runner = attempt.runner.clone();
    attempt.cancellation = Some(Cancellation {
        request_id: request_id.to_owned(),
        stop: stop.clone(),
    });
    clear_unused_steps(&mut run.checkpoints, attempt_id);
    record_run(tx.as_ref(), context.clock, &mut run, event)?;
    let Stop::Requested { execution_id } = stop else {
        if matches!(stop, Stop::BeforeStart) {
            // The launch recorded no container, and with the cancellation recorded nothing
            // can start one: settle the attempt now, so the run moves on.
            tx.commit()?;
            execution::observe_execution(
                context.store,
                context.clock,
                run_id,
                attempt_id,
                executor,
                None,
                None,
            )?;
            let tx = context.store.begin()?;
            if let Some(result) = replay(tx.as_ref(), request_id, payload)? {
                return Ok(result);
            }
            let run =
                load_run(tx.as_ref(), run_id)?.ok_or("run disappeared during cancellation")?;
            let result = cancellation_recorded(&run, attempt_id, stop)?;
            record_request(tx.as_ref(), request_id, payload, &result)?;
            tx.commit()?;
            return Ok(result);
        }
        let result = cancellation_recorded(&run, attempt_id, stop)?;
        record_request(tx.as_ref(), request_id, payload, &result)?;
        tx.commit()?;
        return Ok(result);
    };
    // The request is durable before the provider call, which stays outside the writer lock.
    tx.commit()?;
    let stop = match executor.filter(|executor| runner.as_deref() == Some(&executor.identity())) {
        None => Stop::Unavailable {
            execution_id,
            reason: "the approved local runner is unavailable".to_owned(),
        },
        Some(executor) => match executor.backend.request_stop(&execution_id) {
            Ok(()) => Stop::Acknowledged { execution_id },
            Err(error) => Stop::Unavailable {
                execution_id,
                reason: error.to_string(),
            },
        },
    };
    let tx = context.store.begin()?;
    if let Some(result) = replay(tx.as_ref(), request_id, payload)? {
        return Ok(result);
    }
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("run disappeared during cancellation")?;
    let attempt = run
        .attempts
        .iter_mut()
        .find(|attempt| attempt.id == attempt_id)
        .ok_or("attempt disappeared during cancellation")?;
    if let Some(cancellation) = attempt
        .cancellation
        .as_mut()
        .filter(|cancellation| cancellation.request_id == request_id)
    {
        let event = match stop {
            Stop::Acknowledged { .. } => "cancel_acknowledged",
            _ => "cancel_unavailable",
        };
        cancellation.stop = stop.clone();
        record_run(tx.as_ref(), context.clock, &mut run, event)?;
    }
    let result = cancellation_recorded(&run, attempt_id, stop)?;
    record_request(tx.as_ref(), request_id, payload, &result)?;
    tx.commit()?;
    Ok(result)
}

fn cancellation_recorded(run: &Run, attempt_id: &str, stop: Stop) -> Result<Response> {
    let attempt = run
        .attempts
        .iter()
        .find(|attempt| attempt.id == attempt_id)
        .ok_or("attempt disappeared during cancellation")?;
    Ok(Disposition::CancellationRecorded {
        run_id: run.id.clone(),
        attempt_id: attempt_id.to_owned(),
        decided_revision: run.revision.to_string(),
        state: attempt.disposition,
        stop,
    }
    .into())
}
