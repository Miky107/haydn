//! `status --run`: where a run stands and the one command that moves it
//! on. The next action derives only from the stored run and its ownership,
//! so the same records always yield the same action; only the lease reads
//! the clock.

use std::path::Path;

use super::lease::LeaseStatus;
use super::ports::RunnerOptions;
use super::*;
use crate::transfer::Ownership;

const VERSION: u32 = 1;

/// Stands for a fresh UUID the caller generates for each new request.
pub const FRESH_REQUEST_ID: &str = "REQUEST_UUID";

/// What `status` reports.
#[derive(Serialize, JsonSchema)]
pub struct StatusReport {
    schema_version: u32,
    run_id: String,
    store_id: Option<String>,
    revision: String,
    ownership: Ownership,
    status: RunStatus,
    /// Armed and held checkpoints, in the order they were armed.
    holds: Vec<Hold>,
    current_attempt: Option<CurrentAttempt>,
    lease: LeaseStatus,
    next_action: NextAction,
}

#[derive(Serialize, JsonSchema)]
struct Hold {
    checkpoint_id: String,
    transition: crate::checkpoint::Transition,
    verifier: Option<String>,
    reason: Option<String>,
    state: State,
    reached_at_attempt: Option<String>,
    reached_at_subject: Option<String>,
    /// The hold stops the current attempt's launch.
    blocks_current_attempt: bool,
}

#[derive(Serialize, JsonSchema)]
struct CurrentAttempt {
    attempt_id: String,
    verifier: String,
    subject: String,
    disposition: AttemptState,
    runner: Option<String>,
    outcome: Option<Outcome>,
}

/// Who runs a command. Operator commands confirm at an interactive
/// terminal; the agent shows them and waits.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Actor {
    Agent,
    Operator,
}

/// One command line, and the request to write to its standard input.
#[derive(Serialize, JsonSchema)]
pub struct Invocation {
    actor: Actor,
    argv: Vec<String>,
    stdin: Option<Request>,
}

/// The step the run's records call for, with the command that takes it.
#[derive(Serialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum NextAction {
    /// Reserve a verifier for a subject tree: one of `verifiers`, or a
    /// proposed binding.
    SelectVerifier {
        verifiers: Vec<String>,
        command: Invocation,
    },
    AwaitApproval {
        attempt_id: String,
        command: Invocation,
    },
    /// The operator steps this attempt through or continues each hold.
    CheckpointHeld {
        attempt_id: String,
        hold_ids: Vec<String>,
        commands: Vec<Invocation>,
    },
    Launch {
        attempt_id: String,
        command: Invocation,
    },
    ReconcileAttempt {
        attempt_id: String,
        command: Invocation,
    },
    InterpretReceipt {
        attempt_id: String,
        command: Invocation,
    },
    /// A run pause holds new work; only the operator continues each hold.
    Paused {
        hold_ids: Vec<String>,
        commands: Vec<Invocation>,
    },
    /// Another store owns the run; this store takes no further step.
    Transferred { store_id: String, revision: String },
}

pub fn status(
    context: RunContext<'_>,
    runner: &dyn RunnerOptions,
    store: Option<&Path>,
    run_id: &str,
) -> Result<StatusReport> {
    validate_id(run_id)?;
    let missing = || format!("run {run_id} is not recorded in this store");
    if !context.store.exists() {
        return Err(missing().into());
    }
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or_else(missing)?;
    let ownership = Ownership::from_records(&records.transfers(run_id)?);
    let attempt = run.attempts.last();
    let holds = run
        .checkpoints
        .iter()
        .filter(|hold| matches!(hold.state, State::Armed | State::Held))
        .map(|hold| Hold {
            checkpoint_id: hold.id.clone(),
            transition: hold.transition,
            verifier: hold.verifier.clone(),
            reason: hold.reason.clone(),
            state: hold.state,
            reached_at_attempt: hold.reached_at_attempt.clone(),
            reached_at_subject: hold.reached_at_subject.clone(),
            blocks_current_attempt: attempt
                .is_some_and(|attempt| hold.blocks(&attempt.binding.id, &attempt.id)),
        })
        .collect();
    Ok(StatusReport {
        schema_version: VERSION,
        run_id: run.id.clone(),
        store_id: records.store_id()?,
        revision: run.revision.to_string(),
        status: RunStatus::of(&run, &ownership),
        holds,
        current_attempt: attempt.map(|attempt| CurrentAttempt {
            attempt_id: attempt.id.clone(),
            verifier: attempt.binding.id.clone(),
            subject: attempt.subject.clone(),
            disposition: attempt.disposition,
            runner: attempt.runner.clone(),
            outcome: attempt.receipt.as_ref().map(|receipt| receipt.outcome),
        }),
        lease: LeaseStatus::observe(run.lease, &ownership, context.clock),
        next_action: next_action(&run, &ownership, runner, store),
        ownership,
    })
}

/// The next action for a run, from its records alone.
fn next_action(
    run: &Run,
    ownership: &Ownership,
    runner: &dyn RunnerOptions,
    store: Option<&Path>,
) -> NextAction {
    if let Ownership::Transferred { store_id, revision } = ownership {
        return NextAction::Transferred {
            store_id: store_id.clone(),
            revision: revision.clone(),
        };
    }
    let line = Line { store, run };
    let pauses = crate::checkpoint::pauses(&run.checkpoints);
    if !pauses.is_empty() {
        return line.paused(pauses);
    }
    let Some(attempt) = run.attempts.last() else {
        return line.select_verifier();
    };
    let attempt_id = attempt.id.clone();
    match next_step(run) {
        Next::SelectVerifier => line.select_verifier(),
        Next::AwaitApproval => NextAction::AwaitApproval {
            command: line.operator(
                "approve",
                &[
                    "--attempt",
                    &attempt.id,
                    "--docker-bin",
                    "DOCKER_BIN",
                    "--docker-socket",
                    "DOCKER_SOCKET",
                    "--runner-image",
                    "RUNNER_IMAGE",
                ],
            ),
            attempt_id,
        },
        Next::CheckpointHeld => {
            let hold_ids: Vec<String> = run
                .checkpoints
                .iter()
                .filter(|hold| hold.blocks(&attempt.binding.id, &attempt.id))
                .map(|hold| hold.id.clone())
                .collect();
            let revision = run.revision.to_string();
            let commands = hold_ids
                .iter()
                .flat_map(|hold| {
                    let control = [
                        "--hold",
                        hold,
                        "--revision",
                        &revision,
                        "--request-id",
                        FRESH_REQUEST_ID,
                    ];
                    [
                        line.operator(
                            "checkpoint",
                            &[&control[..], &["step", "--attempt", &attempt.id]].concat(),
                        ),
                        line.operator("checkpoint", &[&control[..], &["continue"]].concat()),
                    ]
                })
                .collect();
            NextAction::CheckpointHeld {
                attempt_id,
                hold_ids,
                commands,
            }
        }
        Next::Paused => line.paused(crate::checkpoint::pauses(&run.checkpoints)),
        Next::Launch => NextAction::Launch {
            command: line.coordinator(
                runner_flags(runner, attempt),
                Request::Launch {
                    schema_version: 1,
                    run_id: run.id.clone(),
                    request_id: FRESH_REQUEST_ID.to_owned(),
                    attempt_id: attempt.id.clone(),
                },
            ),
            attempt_id,
        },
        Next::ReconcileAttempt => NextAction::ReconcileAttempt {
            command: line.coordinator(
                runner_flags(runner, attempt),
                Request::Reconcile {
                    schema_version: 1,
                    run_id: run.id.clone(),
                    request_id: FRESH_REQUEST_ID.to_owned(),
                    attempt_id: attempt.id.clone(),
                },
            ),
            attempt_id,
        },
        Next::InterpretReceipt => NextAction::InterpretReceipt {
            command: line.coordinator(
                Vec::new(),
                Request::Inspect {
                    schema_version: 1,
                    run_id: run.id.clone(),
                    request_id: None,
                    verification_subject: None,
                    delivery_subject: None,
                },
            ),
            attempt_id,
        },
    }
}

/// The approved runner's options, or placeholders when its identity does
/// not name them.
fn runner_flags(runner: &dyn RunnerOptions, attempt: &Attempt) -> Vec<String> {
    attempt
        .runner
        .as_deref()
        .and_then(|identity| runner.arguments(identity))
        .unwrap_or_else(|| {
            [
                "--docker-bin",
                "DOCKER_BIN",
                "--docker-socket",
                "DOCKER_SOCKET",
                "--runner-image",
                "RUNNER_IMAGE",
            ]
            .map(str::to_owned)
            .to_vec()
        })
}

struct Line<'a> {
    store: Option<&'a Path>,
    run: &'a Run,
}

impl Line<'_> {
    fn base(&self, command: &str) -> Vec<String> {
        let mut argv = vec!["haydn".to_owned(), command.to_owned()];
        if let Some(store) = self.store {
            argv.extend(["--store".to_owned(), store.display().to_string()]);
        }
        argv
    }

    fn operator(&self, command: &str, arguments: &[&str]) -> Invocation {
        let mut argv = self.base(command);
        argv.extend(["--run".to_owned(), self.run.id.clone()]);
        argv.extend(arguments.iter().map(|argument| (*argument).to_owned()));
        Invocation {
            actor: Actor::Operator,
            argv,
            stdin: None,
        }
    }

    fn coordinator(&self, runner: Vec<String>, request: Request) -> Invocation {
        let mut argv = self.base("coordinator");
        argv.extend(runner);
        Invocation {
            actor: Actor::Agent,
            argv,
            stdin: Some(request),
        }
    }

    fn paused(&self, hold_ids: Vec<String>) -> NextAction {
        let revision = self.run.revision.to_string();
        let commands = hold_ids
            .iter()
            .map(|hold| {
                self.operator(
                    "checkpoint",
                    &[
                        "--hold",
                        hold,
                        "--revision",
                        &revision,
                        "--request-id",
                        FRESH_REQUEST_ID,
                        "continue",
                    ],
                )
            })
            .collect();
        NextAction::Paused { hold_ids, commands }
    }

    fn select_verifier(&self) -> NextAction {
        NextAction::SelectVerifier {
            verifiers: self
                .run
                .bindings
                .iter()
                .map(|binding| binding.id.clone())
                .collect(),
            command: self.coordinator(
                Vec::new(),
                Request::Submit {
                    schema_version: 1,
                    run_id: Some(self.run.id.clone()),
                    request_id: FRESH_REQUEST_ID.to_owned(),
                    expected_revision: Some(self.run.revision.to_string()),
                    input: Input::Reserve {
                        verifier: "VERIFIER_ID".to_owned(),
                        subject: "SUBJECT_TREE".to_owned(),
                    },
                },
            ),
        }
    }
}
