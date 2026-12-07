use crate::artifacts::{ArtifactReference, LIMIT, Role, digest};
use crate::limits::{Governs, Start};
use crate::{Result, checkpoint, output::Output};

use super::{
    Attempt, AttemptDecision, AttemptState, Disposition, Execution, Response, clear_unused_steps,
    limits::{Assessment, Boundary},
    load_run, obligations,
    ports::{Clock, Executor, LaunchError, Observation, RunContext, RunStore, Transaction},
    receipt::{Coverage, Evidence, Exit, Logs, Outcome, Receipt},
    record_request, record_run, refuse, replay, repository_for_run,
    scope::attempt_eligible,
    validate_id,
};

pub(super) fn launch(
    context: RunContext<'_>,
    request_id: &str,
    payload: &str,
    run_id: &str,
    attempt_id: &str,
    executor: Option<Executor<'_>>,
) -> Result<Response> {
    validate_id(request_id)?;
    let store = context.store;
    let tx = store.begin()?;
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
    let Some(executor) =
        executor.filter(|executor| attempt.runner.as_deref() == Some(&executor.identity()))
    else {
        let result = refuse(
            Disposition::Pending,
            "the approved local runner is unavailable",
        );
        record_request(tx.as_ref(), request_id, payload, &result)?;
        tx.commit()?;
        return Ok(result);
    };
    if attempt.disposition != AttemptState::Approved {
        let result = Response::from(Disposition::AttemptAlreadyDisposed {
            attempt_id: attempt_id.to_owned(),
            state: attempt.disposition,
        });
        record_request(tx.as_ref(), request_id, payload, &result)?;
        tx.commit()?;
        return Ok(result);
    }
    let task_revision = attempt.task_revision;
    if let Some(held) = run
        .limits
        .metered_held(Some(&attempt.binding.id))
        .into_iter()
        .next()
        .filter(|_| run.gates.enforced(crate::gates::GateClass::Budgets))
    {
        let result = Response::from(Disposition::BudgetExhausted {
            run_id: run_id.to_owned(),
            attempt_id: Some(attempt_id.to_owned()),
            budget_id: held.budget_id,
            limit: held.limit,
            settled: held.settled,
            outstanding: held.outstanding,
        });
        record_request(tx.as_ref(), request_id, payload, &result)?;
        tx.commit()?;
        return Ok(result);
    }
    if task_revision < super::task::current(&run) {
        let result = Response::from(Disposition::RevisionHeld {
            run_id: run_id.to_owned(),
            attempt_id: attempt_id.to_owned(),
            task_revision,
            decision_id: super::task::pending_for(&run, attempt_id)
                .map(|decision| decision.id().to_owned()),
            decided_revision: run.revision.to_string(),
        });
        record_request(tx.as_ref(), request_id, payload, &result)?;
        tx.commit()?;
        return Ok(result);
    }
    let assessment = run
        .limits
        .assess(context.clock, Boundary::Launch, Governs::NewLaunches, None);
    if let Some(result) =
        deadline_refusal(tx.as_ref(), context.clock, &mut run, attempt_id, assessment)?
    {
        record_request(tx.as_ref(), request_id, payload, &result)?;
        tx.commit()?;
        return Ok(result);
    }
    let attempt = run
        .attempts
        .iter_mut()
        .find(|attempt| attempt.id == attempt_id)
        .ok_or("attempt disappeared during launch")?;
    let boundary = checkpoint::before_launch(&mut run.checkpoints, &attempt.binding.id, attempt_id);
    if !boundary.blocking_ids.is_empty() {
        let observed = run.limits.governs(Governs::CheckpointHolds);
        for hold in &boundary.blocking_ids {
            if boundary.newly_held {
                run.limits
                    .mark_start(context.clock, Start::CheckpointHeld, hold);
            }
            // Haydn cannot lift a hold itself, so an overdue hold is only observed.
            run.limits.assess(
                context.clock,
                Boundary::CheckpointHeld,
                Governs::CheckpointHolds,
                Some(hold),
            );
        }
        if boundary.newly_held || observed {
            record_run(tx.as_ref(), context.clock, &mut run, "checkpoint_reached")?;
        }
        let result = Response::from(Disposition::CheckpointHeld {
            run_id: run_id.to_owned(),
            attempt_id: attempt_id.to_owned(),
            checkpoint_ids: boundary.blocking_ids,
            decided_revision: run.revision.to_string(),
        });
        record_request(tx.as_ref(), request_id, payload, &result)?;
        tx.commit()?;
        return Ok(result);
    }
    let repository = run.repository.clone();
    let subject = attempt.subject.clone();
    let argv = attempt.binding.argv.clone();
    let limits = attempt.declared_resources().unwrap_or_default().limits();
    let input = attempt.input.clone();
    attempt.disposition = AttemptState::Running;
    run.limits
        .mark_start(context.clock, Start::AttemptLaunched, attempt_id);
    obligations::record(
        tx.as_ref(),
        context.clock,
        run_id,
        attempt_id,
        &executor.identity(),
    )?;
    if let Some(input) = &input {
        reference_input(tx.as_ref(), run_id, attempt_id, input)?;
    }
    record_run(tx.as_ref(), context.clock, &mut run, "launch_claimed")?;
    let result = Response::from(Disposition::LaunchClaimed(AttemptDecision {
        run_id: run_id.to_owned(),
        attempt_id: attempt_id.to_owned(),
        decided_revision: run.revision.to_string(),
    }));
    record_request(tx.as_ref(), request_id, payload, &result)?;
    tx.commit()?;

    let handoff = context.ids.new_id();
    let prepare = || -> Result<Execution> {
        let mut snapshot = executor.stager.allocate()?;
        let tx = store.begin()?;
        obligations::learn(tx.as_ref(), run_id, attempt_id, None, Some(snapshot.path()))?;
        tx.commit()?;
        let repository = context.repositories.open(&repository)?;
        // A runtime that takes an archive gets the tree exactly as Git stores
        // it; otherwise the tree is placed on the host file system.
        let tar = if executor.backend.takes_tar() {
            Some(crate::tree_archive::tar(repository.as_ref(), &subject)?)
        } else {
            repository.materialize(&subject, snapshot.path())?;
            None
        };
        let staged = match &input {
            Some(input) => Some(snapshot.stage_input(&kept_bytes(executor, input)?)?),
            None => None,
        };
        let execution_id = match &tar {
            Some(tar) => executor.backend.create_from_tar(
                attempt_id,
                tar,
                staged.as_deref(),
                &argv,
                &limits,
            )?,
            None => executor.backend.create(
                attempt_id,
                snapshot.path(),
                staged.as_deref(),
                &argv,
                &limits,
            )?,
        };
        let execution = Execution {
            execution_id,
            snapshot: Some(snapshot.path().to_owned()),
            deadline_exceeded: false,
            hung: false,
            supervisor_pid: None,
        };
        if let Err(error) = record_execution(
            store,
            context.clock,
            run_id,
            attempt_id,
            &execution,
            Some(handoff.clone()),
            "execution_created",
        ) {
            obligations::discharge(
                store,
                context.clock,
                executor,
                run_id,
                attempt_id,
                &execution.execution_id,
                execution.snapshot.as_deref(),
            );
            return Err(error);
        }
        snapshot.retain();
        Ok(execution)
    };
    let error = match prepare() {
        Ok(execution) => {
            let error = executor
                .supervisor
                .spawn(run_id, attempt_id, &handoff)
                .err();
            if matches!(&error, Some(LaunchError::Preparation(_))) {
                obligations::discharge(
                    store,
                    context.clock,
                    executor,
                    run_id,
                    attempt_id,
                    &execution.execution_id,
                    execution.snapshot.as_deref(),
                );
            }
            error
        }
        Err(error) => Some(LaunchError::Preparation(error.to_string())),
    };
    if error.is_some() {
        observe_execution(
            store,
            context.clock,
            run_id,
            attempt_id,
            Some(executor),
            None,
            error,
        )?;
    }
    Ok(result)
}

pub fn supervise(
    context: RunContext<'_>,
    run_id: &str,
    attempt_id: &str,
    handoff: &str,
    supervisor_pid: u32,
    executor: Executor<'_>,
) -> Result<()> {
    let store = context.store;
    let tx = store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("unknown supervision run")?;
    if run.supervision_handoff.as_deref() != Some(handoff) {
        return Err("supervision handoff is unavailable".into());
    }
    let Some(attempt) = run.attempts.last_mut().filter(|attempt| {
        attempt.id == attempt_id
            && attempt.disposition == AttemptState::Running
            && attempt.runner.as_deref() == Some(&executor.identity())
    }) else {
        return Err("supervision requires the approved current attempt and runner".into());
    };
    let mut execution = attempt
        .execution
        .clone()
        .ok_or("supervision requires a recorded execution")?;
    execution.supervisor_pid = Some(supervisor_pid);
    attempt.execution = Some(execution.clone());
    run.supervision_handoff = None;
    record_run(tx.as_ref(), context.clock, &mut run, "supervision_claimed")?;
    tx.commit()?;

    // The durable supervisor claim precedes the backend start so a lost outcome stays attributable.
    // Serialize the actual start with scope revisions, keeping the longer wait outside the lock.
    let tx = store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("unknown supervision run")?;
    let attempt = run
        .attempts
        .last()
        .filter(|attempt| attempt.id == attempt_id && attempt.disposition == AttemptState::Running)
        .ok_or("supervision attempt changed before start")?;
    let repo = repository_for_run(context.repositories, &run)?;
    let scope_changed = attempt.scope_start_revoked
        || !attempt_eligible(repo.as_ref(), &run, attempt, &run.bindings, &run.scope)?;
    let withdrawal = if attempt.cancellation.is_some() {
        Some((Outcome::CancelledBeforeStart, "start_withdrawn_for_cancel"))
    } else if attempt.task_revision < super::task::current(&run) {
        Some((
            Outcome::TaskRevisedBeforeStart,
            "start_withdrawn_for_task_revision",
        ))
    } else if scope_changed {
        Some((
            Outcome::ScopeChangedBeforeStart,
            "start_withdrawn_for_scope",
        ))
    } else {
        start_withdrawal(&mut run, context.clock, attempt_id)
    };
    if let Some((outcome, event)) = withdrawal {
        let attempt = run
            .attempts
            .last_mut()
            .ok_or("supervision attempt disappeared")?;
        attempt.disposition = AttemptState::Retired;
        attempt.receipt = Some(Receipt {
            attempt_id: attempt_id.to_owned(),
            subject: attempt.subject.clone(),
            outcome,
            isolation: attempt.isolation(),
            evidence: Evidence::Withdrawn {
                provider_execution_id: execution.execution_id.clone(),
            },
        });
        clear_unused_steps(&mut run.checkpoints, attempt_id);
        record_run(tx.as_ref(), context.clock, &mut run, event)?;
        tx.commit()?;
        obligations::discharge(
            store,
            context.clock,
            executor,
            run_id,
            attempt_id,
            &execution.execution_id,
            execution.snapshot.as_deref(),
        );
        return Ok(());
    }
    let started = executor.backend.start(&execution.execution_id);
    tx.commit()?;

    let execute = || -> Result<()> {
        started?;
        if executor
            .backend
            .wait_for_deadline(&execution.execution_id)?
        {
            execution.deadline_exceeded = true;
            execution.hung = executor
                .backend
                .hung(&execution.execution_id)
                .unwrap_or(false);
            let recorded = record_execution(
                store,
                context.clock,
                run_id,
                attempt_id,
                &execution,
                None,
                "execution_deadline_exceeded",
            );
            let stopped = executor.backend.stop_after_timeout(&execution.execution_id);
            recorded?;
            stopped?;
        }
        Ok(())
    };
    let error = execute().err().map(|error| {
        let error = error.to_string();
        // A start the runtime refuses for a reason that is certain (no such
        // executable, no image, no space) never ran the command (ADR 0092).
        let certain = crate::honest::classify(&crate::honest::Facts {
            exit_code: Some(1),
            output: &error,
            ..Default::default()
        })
        .is_some_and(|cause| cause.is_environment());
        if certain {
            LaunchError::Preparation(error)
        } else {
            LaunchError::Uncertain(error)
        }
    });
    observe_execution(
        store,
        context.clock,
        run_id,
        attempt_id,
        Some(executor),
        None,
        error,
    )?;
    Ok(())
}

/// Refuse a launch a new-launch deadline no longer admits. The reservation is retained.
/// Hold the kept input for as long as the launching run is live. A payload retention already
/// reclaimed stays expired; reading it fails the launch.
fn reference_input(
    tx: &dyn Transaction,
    run_id: &str,
    attempt_id: &str,
    input: &str,
) -> Result<()> {
    let Some(record) = tx.artifact(input)? else {
        return Ok(());
    };
    if tx.expiration(input)?.is_some() {
        return Ok(());
    }
    tx.save_artifact(
        &record,
        &ArtifactReference {
            run_id: run_id.to_owned(),
            role: Role::LaunchInput,
            attempt_id: Some(attempt_id.to_owned()),
            preview_id: None,
            digest: input.to_owned(),
        },
    )
}

/// The kept input's bytes, checked against the digest the replay was approved with.
fn kept_bytes(executor: Executor<'_>, input: &str) -> Result<Vec<u8>> {
    let bytes = executor
        .inputs
        .get(input, LIMIT)?
        .ok_or("the kept input is missing from the artifact store")?;
    if bytes.len() > LIMIT || digest(&bytes) != input {
        return Err("the stored input does not match its kept digest".into());
    }
    Ok(bytes)
}

fn deadline_refusal(
    tx: &dyn super::ports::Transaction,
    clock: &dyn Clock,
    run: &mut super::Run,
    attempt_id: &str,
    assessment: Assessment,
) -> Result<Option<Response>> {
    Ok(match assessment {
        Assessment::Open => None,
        Assessment::Expired {
            deadline_ids,
            at_ms,
        } => {
            record_run(tx, clock, run, "deadline_expired")?;
            Some(
                Disposition::DeadlineExpired {
                    run_id: run.id.clone(),
                    attempt_id: Some(attempt_id.to_owned()),
                    deadline_ids,
                    observed_at_ms: at_ms,
                    decided_revision: run.revision.to_string(),
                }
                .into(),
            )
        }
        Assessment::Unresolved => {
            record_run(tx, clock, run, "clock_unresolved")?;
            Some(refuse(
                Disposition::Pending,
                "the clock reading is behind a recorded reading; deadline eligibility is unresolved",
            ))
        }
    })
}

/// Whether a deadline withdraws the attempt at its backend start.
fn start_withdrawal(
    run: &mut super::Run,
    clock: &dyn Clock,
    attempt_id: &str,
) -> Option<(Outcome, &'static str)> {
    let launches = run
        .limits
        .assess(clock, Boundary::Start, Governs::NewLaunches, None);
    let running = run.limits.assess(
        clock,
        Boundary::Start,
        Governs::RunningWork,
        Some(attempt_id),
    );
    match (launches, running) {
        (Assessment::Expired { .. }, _) | (_, Assessment::Expired { .. }) => Some((
            Outcome::DeadlineExpiredBeforeStart,
            "start_withdrawn_for_deadline",
        )),
        (Assessment::Unresolved, _) | (_, Assessment::Unresolved) => Some((
            Outcome::ClockUnresolvedBeforeStart,
            "start_withdrawn_for_clock",
        )),
        (Assessment::Open, Assessment::Open) => None,
    }
}

fn record_execution(
    store: &dyn RunStore,
    clock: &dyn Clock,
    run_id: &str,
    attempt_id: &str,
    execution: &Execution,
    handoff: Option<String>,
    event: &str,
) -> Result<()> {
    let tx = store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("run disappeared during launch")?;
    let attempt = run
        .attempts
        .iter_mut()
        .find(|attempt| attempt.id == attempt_id)
        .ok_or("attempt disappeared during launch")?;
    if attempt.disposition != AttemptState::Running {
        return Err("attempt changed while running".into());
    }
    attempt.execution = Some(execution.clone());
    run.supervision_handoff = handoff;
    obligations::learn(
        tx.as_ref(),
        run_id,
        attempt_id,
        Some(&execution.execution_id),
        execution.snapshot.as_deref(),
    )?;
    record_run(tx.as_ref(), clock, &mut run, event)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn observe_execution(
    store: &dyn RunStore,
    clock: &dyn Clock,
    run_id: &str,
    attempt_id: &str,
    executor: Option<Executor<'_>>,
    request: Option<(&str, &str)>,
    launch_error: Option<LaunchError>,
) -> Result<Response> {
    let (before, gone) = if store.exists() {
        let records = store.read()?;
        if let Some((id, payload)) = request
            && let Some(result) = replay(records.as_ref(), id, payload)?
        {
            return Ok(result);
        }
        match load_run(records.as_ref(), run_id)? {
            Some(run) => {
                let gone = launch_gone(&run, attempt_id, clock);
                let attempt = run
                    .attempts
                    .into_iter()
                    .find(|attempt| attempt.id == attempt_id);
                (attempt, gone)
            }
            None => (None, None),
        }
    } else {
        (None, None)
    };
    let observation = match before.as_ref() {
        Some(attempt) => probe_attempt(attempt, executor, gone),
        None => Observation::Pending("attempt does not exist".to_owned()),
    };
    let tx = store.begin()?;
    if let Some((id, payload)) = request
        && let Some(result) = replay(tx.as_ref(), id, payload)?
    {
        return Ok(result);
    }

    let mut cleanup = None;
    let mut unrecorded = false;
    let mut stop = None;
    let result = if let Some(mut run) = load_run(tx.as_ref(), run_id)?
        && let Some(attempt) = run
            .attempts
            .iter_mut()
            .find(|attempt| attempt.id == attempt_id)
    {
        let same_execution = before.as_ref().is_some_and(|before| {
            before
                .execution
                .as_ref()
                .map(|execution| &execution.execution_id)
                == attempt
                    .execution
                    .as_ref()
                    .map(|execution| &execution.execution_id)
        });
        // The runtime holds a container the launch never recorded: the attempt takes it as its
        // own, and what observing it said goes on as for any recorded execution.
        let mut adopted = false;
        let observation = match observation {
            Observation::Adopted { execution_id, then } => {
                if attempt.execution.is_none() && !attempt.disposition.settled() {
                    attempt.execution = Some(Execution {
                        execution_id: execution_id.clone(),
                        snapshot: obligations::snapshot_of(tx.as_ref(), run_id, attempt_id)?,
                        deadline_exceeded: false,
                        hung: false,
                        supervisor_pid: None,
                    });
                    obligations::learn(tx.as_ref(), run_id, attempt_id, Some(&execution_id), None)?;
                    adopted = true;
                    *then
                } else {
                    Observation::Pending("attempt changed during observation".to_owned())
                }
            }
            other => other,
        };
        let changed = if attempt.disposition.settled() {
            false
        } else if let (
            Observation::Exited {
                source,
                exit_code,
                logs,
                enforcement,
            },
            Some(execution),
        ) = (&observation, &attempt.execution)
            && same_execution
        {
            attempt.disposition = AttemptState::Finished;
            attempt.receipt = Some(exit_receipt(
                attempt,
                execution,
                source,
                *exit_code,
                logs.as_ref(),
                enforcement.clone(),
            ));
            cleanup = attempt.execution.clone();
            true
        } else if let Some(error) = launch_error.or_else(|| match &observation {
            // The runtime's own word that the command never ran settles the
            // attempt as a failed launch, so nothing waits on it forever.
            Observation::NeverStarted(reason) | Observation::Mismatched(reason)
                if same_execution =>
            {
                Some(LaunchError::Preparation(reason.clone()))
            }
            // Created and never started, and its launch is gone: nothing will start it.
            Observation::Unstarted(reason) if same_execution && gone.is_some() => {
                Some(LaunchError::Preparation(format!(
                    "{reason}; the launch ended before starting the container ({})",
                    gone.unwrap_or_default()
                )))
            }
            _ => None,
        }) {
            let (state, outcome, error) = match error {
                LaunchError::Preparation(error) => {
                    (AttemptState::Finished, Outcome::LaunchUnavailable, error)
                }
                LaunchError::Uncertain(error) => {
                    (AttemptState::OutcomeUnknown, Outcome::Unknown, error)
                }
            };
            // A container that is not this attempt's is not Haydn's to remove.
            cleanup = attempt.execution.clone().filter(|_| {
                state == AttemptState::Finished
                    && !matches!(observation, Observation::Mismatched(_))
            });
            // The runtime was asked and holds no container for the attempt: nothing but its
            // volume and snapshot remain to remove. A failed preparation may have left a
            // container the launch never learned, which archive finds by its label.
            unrecorded = attempt.execution.is_none()
                && state == AttemptState::Finished
                && matches!(observation, Observation::NeverStarted(_));
            attempt.disposition = state;
            run.supervision_handoff = None;
            attempt.receipt = Some(Receipt {
                attempt_id: attempt_id.to_owned(),
                subject: attempt.subject.clone(),
                outcome,
                isolation: attempt.isolation(),
                evidence: Evidence::Launch {
                    argv: attempt.binding.argv.clone(),
                    cause: crate::honest::classify(&crate::honest::Facts {
                        launch_failure: Some(&error),
                        ..Default::default()
                    })
                    .filter(|_| outcome == Outcome::LaunchUnavailable),
                    detail: error.to_string(),
                },
            });
            true
        } else if let Observation::Pending(_) = &observation
            && attempt.disposition == AttemptState::Running
            && let Some(execution) = attempt.execution.as_mut()
            && !execution.deadline_exceeded
            && let Assessment::Expired { .. } = run.limits.assess(
                clock,
                Boundary::Reconcile,
                Governs::RunningWork,
                Some(attempt_id),
            )
        {
            // Without the approved runner the expiry is only observed; the stop waits for it.
            if executor
                .is_some_and(|executor| attempt.runner.as_deref() == Some(&executor.identity()))
            {
                execution.deadline_exceeded = true;
                stop = Some(execution.execution_id.clone());
            }
            true
        } else {
            false
        };
        let changed = changed || adopted;
        let finished = attempt.disposition == AttemptState::Finished;
        let receipt = attempt.receipt.clone();
        if changed {
            record_run(tx.as_ref(), clock, &mut run, "observation_recorded")?;
            if finished && let Some(attempt) = run.attempts.iter().find(|a| a.id == attempt_id) {
                super::trail::file_check(tx.as_ref(), clock, &run.id, attempt)?;
            }
        }
        if finished {
            Disposition::Observed {
                run_id: run_id.to_owned(),
                attempt_id: attempt_id.to_owned(),
                observed_revision: run.revision.to_string(),
                receipt,
            }
            .into()
        } else {
            let reason = match observation {
                Observation::Pending(reason)
                | Observation::NeverStarted(reason)
                | Observation::Mismatched(reason) => reason,
                Observation::Unstarted(reason) => format!(
                    "{reason}; its launch may still start it, and is settled once the run's \
                     lease expires or the attempt is cancelled"
                ),
                Observation::Exited { .. } | Observation::Adopted { .. } => {
                    "attempt changed during observation".to_owned()
                }
            };
            refuse(Disposition::Pending, &reason)
        }
    } else {
        refuse(Disposition::Pending, "attempt does not exist")
    };
    if let Some((id, payload)) = request {
        record_request(tx.as_ref(), id, payload, &result)?;
    }
    tx.commit()?;
    if let (Some(execution_id), Some(executor)) = (stop, executor) {
        executor.backend.stop_after_timeout(&execution_id)?;
    }
    if let (Some(execution), Some(executor)) = (cleanup, executor) {
        obligations::discharge(
            store,
            clock,
            executor,
            run_id,
            attempt_id,
            &execution.execution_id,
            execution.snapshot.as_deref(),
        );
    }
    if unrecorded && let Some(executor) = executor {
        obligations::discharge_unrecorded(store, clock, executor, run_id, attempt_id);
    }
    Ok(result)
}

/// Why nothing can still launch the attempt, when that is so: it was cancelled, or its run
/// recorded no change for a whole lease, which a launch still under way would have renewed
/// by recording its container.
fn launch_gone(run: &super::Run, attempt_id: &str, clock: &dyn Clock) -> Option<&'static str> {
    let attempt = run
        .attempts
        .iter()
        .find(|attempt| attempt.id == attempt_id)?;
    if attempt.cancellation.is_some() {
        Some("the attempt was cancelled")
    } else if run.lease.is_some_and(|lease| lease.expired(clock)) {
        Some("the run's lease expired with no change recorded")
    } else {
        None
    }
}

fn probe_attempt(
    attempt: &Attempt,
    executor: Option<Executor<'_>>,
    gone: Option<&str>,
) -> Observation {
    if !matches!(
        attempt.disposition,
        AttemptState::Running | AttemptState::OutcomeUnknown
    ) {
        return Observation::Pending("attempt has no unresolved launch".to_owned());
    }
    let Some(executor) =
        executor.filter(|executor| attempt.runner.as_deref() == Some(&executor.identity()))
    else {
        return Observation::Pending("the approved local runner is unavailable".to_owned());
    };
    let Some(execution) = &attempt.execution else {
        return unlaunched(attempt, executor, gone);
    };
    executor
        .backend
        .observe(&execution.execution_id, &attempt.id)
        .unwrap_or_else(|error| Observation::Pending(error.to_string()))
}

/// An attempt that recorded no execution identity: its launch may still be creating one, or
/// it ended first. Once nothing can launch it, a container the runtime holds for it is the
/// attempt's, and without one it never started.
fn unlaunched(attempt: &Attempt, executor: Executor<'_>, gone: Option<&str>) -> Observation {
    let Some(gone) = gone else {
        return Observation::Pending(
            "no provider execution identity was recorded; its launch may still be creating one, \
             and is settled once the run's lease expires or the attempt is cancelled"
                .to_owned(),
        );
    };
    match executor.backend.held_for(&attempt.id) {
        Err(error) => Observation::Pending(error.to_string()),
        Ok(None) => Observation::NeverStarted(format!(
            "the launch ended before it recorded a container ({gone}) and the runtime holds none for the attempt"
        )),
        Ok(Some(held)) => {
            let then = if held.started {
                executor
                    .backend
                    .observe(&held.execution_id, &attempt.id)
                    .unwrap_or_else(|error| Observation::Pending(error.to_string()))
            } else {
                Observation::NeverStarted(format!(
                    "the launch ended after creating the container and before starting it ({gone})"
                ))
            };
            Observation::Adopted {
                execution_id: held.execution_id,
                then: Box::new(then),
            }
        }
    }
}

fn exit_receipt(
    attempt: &Attempt,
    execution: &Execution,
    source: &str,
    exit_code: i32,
    logs: Option<&(Output, Output)>,
    enforcement: Option<crate::isolation::Enforcement>,
) -> Receipt {
    let outcome = if execution.hung {
        Outcome::Hung
    } else if execution.deadline_exceeded {
        Outcome::DeadlineExceeded
    } else if exit_code == 0 {
        Outcome::CommandSucceeded
    } else if attempt.cancellation.is_some() {
        Outcome::Cancelled
    } else {
        Outcome::CommandFailed
    };
    let case_report =
        attempt.binding.case_report.as_ref().map(|report| {
            report.observe(logs.map(|(stdout, _)| stdout), execution.deadline_exceeded)
        });
    let cause = (outcome == Outcome::CommandFailed).then(|| {
        let text = logs
            .map(|(stdout, stderr)| format!("{}\n{}", stdout.text(), stderr.text()))
            .unwrap_or_default();
        let produced_cases =
            attempt
                .binding
                .report
                .as_ref()
                .zip(logs)
                .is_some_and(|(report, (stdout, _))| {
                    crate::reports::case_results(report.format, &stdout.text()).is_some()
                });
        crate::honest::classify(&crate::honest::Facts {
            exit_code: Some(exit_code),
            case_results: produced_cases,
            output: &text,
            ..Default::default()
        })
    });
    Receipt {
        attempt_id: attempt.id.clone(),
        subject: attempt.subject.clone(),
        outcome,
        isolation: attempt.isolation(),
        evidence: Evidence::Exit(Box::new(Exit {
            argv: attempt.binding.argv.clone(),
            runner: attempt.runner.clone(),
            provider_execution_id: execution.execution_id.clone(),
            exit_code,
            source: source.to_owned(),
            stdout: logs.map(|(stdout, _)| stdout.receipt()),
            stderr: logs.map(|(_, stderr)| stderr.receipt()),
            logs: if logs.is_some() {
                Logs::BoundedRetainedOutput
            } else {
                Logs::Unavailable
            },
            coverage: Coverage::CommandExecution,
            case_report,
            limits: attempt
                .declared_resources()
                .filter(|_| attempt.isolation() == Some(crate::isolation::Isolation::Container))
                .map(|resources| resources.limits()),
            enforcement,
            cause: cause.flatten(),
        })),
    }
}
