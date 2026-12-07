//! `status --run`: where a run stands and the one command that moves it
//! on. The next action derives only from the stored records, so the same
//! records always yield the same action; only the lease and the end of a
//! waiver read the clock.

use std::path::Path;

use sha2::{Digest, Sha256};

use super::lease::LeaseStatus;
use super::ports::RunnerOptions;
use super::*;
use crate::gates::GateMode;
use crate::transfer::Ownership;

const VERSION: u32 = 1;

/// What `status` reports.
#[derive(Serialize, JsonSchema)]
pub struct StatusReport {
    schema_version: u32,
    run_id: String,
    store_id: Option<String>,
    revision: String,
    /// The kind of work declared at `start`, which selects delivery gates.
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<crate::kinds::WorkKind>,
    /// What a oneliner changes.
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    ownership: Ownership,
    status: RunStatus,
    /// Armed and held checkpoints, in the order they were armed.
    holds: Vec<Hold>,
    current_attempt: Option<CurrentAttempt>,
    lease: LeaseStatus,
    /// Review findings without a disposition, or left unresolved; each
    /// holds delivery.
    open_findings: Vec<OpenFinding>,
    /// Previewed manifests and patches, oldest first, readable with `artifact show`.
    previews: Vec<PreviewArtifact>,
    /// Outward writes not yet recorded as published, in draft order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pending_external_writes: Vec<PendingWrite>,
    /// Cleanups taken on at launch that neither recovery nor archive has discharged.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    undischarged_cleanups: Vec<crate::artifacts::CleanupObligation>,
    /// Unmet requirements whose gate runs in `warning` mode; none holds.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    gate_warnings: Vec<crate::gates::GateWarning>,
    /// How the work has drifted from the checkout and branch the run
    /// opened in, while the latest candidate is undelivered.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    worktree: Vec<crate::worktree::WorktreeIssue>,
    /// The `warning` requirements the latest delivery was recorded without.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    delivery_waivers: Vec<crate::gates::GateWarning>,
    /// A limit of the root `[handoff]` table the run has reached: hand
    /// it to a fresh session.
    #[serde(skip_serializing_if = "Option::is_none")]
    handoff: Option<crate::relay::HandoffAdvice>,
    /// Acceptance criteria and whether the latest candidate meets each.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    criteria: Vec<super::criteria::CriterionState>,
    /// Confirmations that still approve later attempts (ADR 0056).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    standing_approvals: Vec<super::standing::StandingSummary>,
    /// Changes that applied and weaken how the work is judged, each with its
    /// reason (ADR 0106). A run with any is never plainly verified.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    weakened: Vec<crate::weakening::Weakening>,
    /// Why the run was cancelled, when it was; it takes no more work.
    #[serde(skip_serializing_if = "Option::is_none")]
    cancelled: Option<super::hygiene::Cancelled>,
    /// The environment the checks ran in changed between two attempts: what
    /// ran before it was not run in this one, so its results do not compare.
    #[serde(skip_serializing_if = "Option::is_none")]
    environment_changed: Option<EnvironmentChange>,
    /// The latest recorded `continue` and why it stopped.
    last_continuation: Option<super::continuation::ContinuationSummary>,
    /// Each verifier's latency tier and whether it was measured or pinned.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    verifiers: Vec<crate::latency::Classified>,
    /// Present when the host's hooks are not holding this run early
    /// (ADR 0105): what is not held, and what still is.
    #[serde(skip_serializing_if = "Option::is_none")]
    enforcement: Option<crate::enforcement::Enforcement>,
    /// Haydn's git `pre-push` hook, when it is not in place (ADR 0105).
    #[serde(skip_serializing_if = "Option::is_none")]
    git_pre_push: Option<crate::enforcement::GitHook>,
    next_action: NextAction,
}

impl StatusReport {
    /// The report with what the commands saw of the host's hooks.
    pub fn with_enforcement(
        mut self,
        enforcement: Option<crate::enforcement::Enforcement>,
        git: Option<crate::enforcement::GitHook>,
    ) -> Self {
        self.enforcement = enforcement;
        self.git_pre_push = git.filter(|hook| *hook != crate::enforcement::GitHook::Installed);
        self
    }
}

/// One environment identity replaced by another between attempts.
#[derive(Serialize, JsonSchema)]
struct EnvironmentChange {
    /// The digest of the definition the earlier attempts ran in.
    from: String,
    /// The digest of the definition from `attempt_id` on.
    to: String,
    /// The first attempt that ran in the new environment.
    attempt_id: String,
}

/// The latest change of environment identity among the run's attempts.
fn environment_change(run: &Run) -> Option<EnvironmentChange> {
    let mut changed = None;
    let mut before: Option<&str> = None;
    for attempt in &run.attempts {
        let Some(environment) = &attempt.environment else {
            continue;
        };
        if let Some(from) = before.filter(|from| *from != environment.definition) {
            changed = Some(EnvironmentChange {
                from: from.to_owned(),
                to: environment.definition.clone(),
                attempt_id: attempt.id.clone(),
            });
        }
        before = Some(&environment.definition);
    }
    changed
}

#[derive(Serialize, JsonSchema)]
struct PreviewArtifact {
    /// Absent for the one preview a store kept before format 10.
    #[serde(skip_serializing_if = "Option::is_none")]
    preview_id: Option<String>,
    role: crate::artifacts::Role,
    digest: String,
}

#[derive(Serialize, JsonSchema)]
struct PendingWrite {
    draft_id: String,
    target: super::external::TargetKind,
    target_ref: String,
    body_digest: String,
    state: super::external::DraftState,
    /// The user approves a draft in the chat; the agent records where it
    /// published an approved one.
    command: Invocation,
}

#[derive(Serialize, JsonSchema)]
struct OpenFinding {
    finding_id: String,
    /// The reviewed candidate tree.
    subject: String,
    title: String,
    path: String,
    /// The finding has an `unresolved` disposition rather than none.
    unresolved: bool,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    isolation: Option<crate::isolation::Isolation>,
    /// The standing approval that approved it without a new confirmation.
    #[serde(skip_serializing_if = "Option::is_none")]
    standing_approval: Option<String>,
    outcome: Option<Outcome>,
}

/// Who answers for a command. The agent runs every one; `operator` marks
/// a command that asks the user to confirm in the chat.
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Actor {
    Agent,
    Operator,
}

/// One command line, and the request to write to its standard input.
#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Invocation {
    pub(super) actor: Actor,
    pub(super) argv: Vec<String>,
    pub(super) stdin: Option<Request>,
}

impl NextAction {
    /// The commands that take this step, in the order offered.
    pub(super) fn commands(&self) -> Vec<&Invocation> {
        match self {
            Self::SelectVerifier { command, .. }
            | Self::AwaitApproval { command, .. }
            | Self::Launch { command, .. }
            | Self::ApproveAutomatically { command, .. }
            | Self::DefineEnvironment { command, .. }
            | Self::ReconcileAttempt { command, .. }
            | Self::InterpretReceipt { command, .. } => vec![command],
            Self::CheckpointHeld { commands, .. }
            | Self::RevisionHeld { commands, .. }
            | Self::Paused { commands, .. }
            | Self::ResolveScope { commands, .. }
            | Self::DisposeFindings { commands, .. }
            | Self::QualifyReviewer { commands, .. }
            | Self::IntegrationHeld { commands, .. }
            | Self::AssignmentHeld { commands, .. }
            | Self::BudgetHeld { commands, .. }
            | Self::Deliver { commands, .. }
            | Self::AttestCriteria { commands, .. } => commands.iter().collect(),
            Self::Verified { .. }
            | Self::Delivered { .. }
            | Self::Transferred { .. }
            | Self::Archived { .. } => Vec::new(),
        }
    }
}

impl Invocation {
    pub(super) fn operator(argv: Vec<String>) -> Self {
        Self {
            actor: Actor::Operator,
            argv,
            stdin: None,
        }
    }
}

/// The step the run's records call for, with the command that takes it.
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum NextAction {
    /// Reserve a verifier for a subject tree: one of `verifiers`, or a
    /// proposed binding.
    SelectVerifier {
        verifiers: Vec<String>,
        /// The fast verifiers, which red-green steps and automatic checks
        /// use; delivery still requires every verifier the criteria name.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        quick: Vec<String>,
        /// The policy workflow's next unpassed check; advisory only.
        #[serde(skip_serializing_if = "Option::is_none")]
        workflow_step: Option<WorkflowStep>,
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
    /// The attempt belongs to an earlier task revision; the operator
    /// answers the decision with one numbered option.
    RevisionHeld {
        attempt_id: String,
        task_revision: u32,
        decision_id: Option<String>,
        digest: Option<String>,
        commands: Vec<Invocation>,
    },
    /// A container runner needs no confirmation: `continue` prepares it,
    /// approves the attempt and runs it.
    ApproveAutomatically {
        attempt_id: String,
        command: Invocation,
    },
    /// The candidate defines no environment, so nothing can run it: write it
    /// in `home`, then run `command` again. Never `continue` or an approval.
    DefineEnvironment {
        attempt_id: String,
        /// The project's Haydn home, where the environment lives.
        home: String,
        reason: String,
        command: Invocation,
    },
    Launch {
        attempt_id: String,
        command: Invocation,
    },
    ReconcileAttempt {
        attempt_id: String,
        command: Invocation,
    },
    /// The latest attempt did not pass: read its receipt and logs, fix
    /// the candidate and reserve the verifier again.
    InterpretReceipt {
        attempt_id: String,
        command: Invocation,
    },
    /// Every required check passed for `subject`. The agent compares the
    /// evidence with `handoff`; the operator records the delivery.
    Deliver {
        subject: String,
        commands: Vec<Invocation>,
    },
    /// Only a person can settle these criteria on `subject`; the operator
    /// attests each, or drops it.
    AttestCriteria {
        subject: String,
        criterion_ids: Vec<String>,
        commands: Vec<Invocation>,
    },
    /// The latest check passed on `subject` and the run's policy declares
    /// no delivery, so there is nothing to record; report what passed.
    Verified {
        subject: String,
        /// Each weakened check, with its reason: the run is verified with
        /// them, not plainly (ADR 0106).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        weakened: Vec<String>,
    },
    /// A local delivery is recorded for the latest candidate; no step remains.
    Delivered {
        subject: String,
        delivery_id: String,
        /// Each weakened check, with its reason (ADR 0106).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        weakened: Vec<String>,
    },
    /// A run pause holds new work; `checkpoint continue` releases each hold,
    /// with the user's confirmation in the chat.
    Paused {
        hold_ids: Vec<String>,
        commands: Vec<Invocation>,
    },
    /// The latest reconciled candidate changes paths outside the scope.
    /// Revert the run's edits there and reconcile the corrected
    /// candidate, or run `revise-scope`, which the user confirms in the chat.
    ResolveScope {
        subject: String,
        /// Paths the run changed outside the scope.
        paths: Vec<String>,
        /// Paths both the run and the existing work changed.
        ownership_unresolved: Vec<String>,
        commands: Vec<Invocation>,
    },
    /// Review findings have no disposition. The agent records a
    /// correction or leaves a finding unresolved; the operator refutes
    /// or defers it.
    DisposeFindings {
        finding_ids: Vec<String>,
        commands: Vec<Invocation>,
    },
    /// The review of the candidate came from a reviewer never qualified
    /// on a seeded defect, so its empty review is not approval: qualify
    /// it, then record the review again.
    QualifyReviewer {
        role: String,
        model: String,
        commands: Vec<Invocation>,
    },
    /// An integration checkpoint holds an integration; `checkpoint continue`
    /// releases each hold, with the user's confirmation in the chat.
    IntegrationHeld {
        hold_ids: Vec<String>,
        commands: Vec<Invocation>,
    },
    /// An active assignment cannot integrate: it belongs to an earlier
    /// task revision or conflicts with active assignments. Retire it and
    /// replan the work in order.
    AssignmentHeld {
        assignment_id: String,
        task_revision: u32,
        conflicts: Vec<String>,
        commands: Vec<Invocation>,
    },
    /// Reported metered usage reached a ceiling, so new work holds (ADR
    /// 0030). Settled work and its evidence stay as they are; an
    /// extension follows the applicable authorization.
    BudgetHeld {
        #[serde(skip_serializing_if = "Option::is_none")]
        attempt_id: Option<String>,
        budget_ids: Vec<String>,
        commands: Vec<Invocation>,
    },
    /// Another store owns the run; this store takes no further step.
    Transferred { store_id: String, revision: String },
    /// The run was archived at `revision` and is read-only; no step remains.
    Archived { revision: String, archived_ms: u64 },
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
    // A waiver that ends is judged now, as delivery and the report judge it.
    run.as_of_ms.set(Some(context.clock.now_ms()));
    let ownership = Ownership::from_records(&records.transfers(run_id)?);
    let attempt = super::current_attempt(&run);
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
    let worktree = worktree_issues(context.repositories, &run);
    let mut gate_warnings = unmet::warnings(&run);
    if run.gates.mode(GateClass::Worktree) == GateMode::Warning {
        gate_warnings.extend(worktree.iter().map(|issue| {
            crate::gates::GateWarning::new(
                GateClass::Worktree,
                "worktree".to_owned(),
                issue.reason.as_str().to_owned(),
            )
        }));
    }
    Ok(StatusReport {
        schema_version: VERSION,
        run_id: run.id.clone(),
        store_id: records.store_id()?,
        revision: run.revision.to_string(),
        kind: run.kind,
        description: run.description.clone(),
        status: RunStatus::of(&run, &ownership, records.archive(run_id)?.is_some()),
        holds,
        current_attempt: attempt.map(|attempt| CurrentAttempt {
            attempt_id: attempt.id.clone(),
            verifier: attempt.binding.id.clone(),
            subject: attempt.subject.clone(),
            disposition: attempt.disposition,
            runner: attempt.runner.clone(),
            isolation: attempt.isolation(),
            standing_approval: attempt.standing_approval.clone(),
            outcome: attempt.receipt.as_ref().map(|receipt| receipt.outcome),
        }),
        lease: LeaseStatus::observe(run.lease, &ownership, context.clock),
        undischarged_cleanups: obligations::undischarged(records.as_ref(), run_id)?,
        open_findings: findings::open_findings(&run)
            .into_iter()
            .map(|(found, unresolved)| OpenFinding {
                finding_id: found.id,
                subject: found.subject.to_owned(),
                title: found.finding.title().to_owned(),
                path: found.finding.path().to_owned(),
                unresolved,
            })
            .collect(),
        previews: records
            .previews(run_id)?
            .into_iter()
            .map(|reference| PreviewArtifact {
                preview_id: reference.preview_id,
                role: reference.role,
                digest: reference.digest,
            })
            .collect(),
        pending_external_writes: pending_writes(records.as_ref(), &run, store)?,
        gate_warnings,
        worktree,
        delivery_waivers: run
            .deliveries
            .last()
            .map(|delivery| delivery.waivers().to_vec())
            .unwrap_or_default(),
        handoff: handoff_advice(records.as_ref(), &run, store)?,
        criteria: super::criteria::states(&run),
        standing_approvals: super::standing::summaries(&run),
        weakened: run.weakenings.clone(),
        cancelled: run.cancelled.clone(),
        environment_changed: environment_change(&run),
        last_continuation: super::continuation::continuations(records.as_ref(), run_id)?.pop(),
        verifiers: super::latency::tiers(records.as_ref(), &run)?,
        enforcement: None,
        git_pre_push: None,
        next_action: next_action(records.as_ref(), &run, &ownership, runner, store)?,
        ownership,
    })
}

fn pending_writes(
    records: &dyn Records,
    run: &Run,
    store: Option<&Path>,
) -> Result<Vec<PendingWrite>> {
    use super::external::DraftState;
    let mut pending = Vec::new();
    for draft in &run.external_drafts {
        let state = draft.state();
        let (action, actor) = match state {
            DraftState::Drafted => ("approve", Actor::Operator),
            DraftState::Approved => ("record-published", Actor::Agent),
            DraftState::Rejected | DraftState::Published => continue,
        };
        let mut argv = vec!["haydn".to_owned(), "external".to_owned(), action.to_owned()];
        if let Some(store) = store {
            argv.extend(["--store".to_owned(), store.display().to_string()]);
        }
        let step = format!("external {action} {}", draft.draft_id);
        argv.extend(
            [
                "--run",
                &run.id,
                "--draft",
                &draft.draft_id,
                "--request-id",
                &request_id(records, run, &step)?,
            ]
            .map(str::to_owned),
        );
        argv.extend(match state {
            DraftState::Drafted => ["--digest", &draft.body_digest].map(str::to_owned),
            _ => ["--body-file", "BODY_FILE"].map(str::to_owned),
        });
        if state == DraftState::Approved {
            argv.extend(["--url", "URL"].map(str::to_owned));
        }
        pending.push(PendingWrite {
            draft_id: draft.draft_id.clone(),
            target: draft.target,
            target_ref: draft.target_ref.clone(),
            body_digest: draft.body_digest.clone(),
            state,
            command: Invocation {
                actor,
                argv,
                stdin: None,
            },
        });
    }
    Ok(pending)
}

fn worktree_issues(
    repositories: &dyn RepositoryProvider,
    run: &Run,
) -> Vec<crate::worktree::WorktreeIssue> {
    let Some(bound) = &run.checkout else {
        return Vec::new();
    };
    if unmet::delivered(run) || run.gates.mode(GateClass::Worktree) == GateMode::Off {
        return Vec::new();
    }
    let now = repositories
        .open(&run.repository)
        .and_then(|repository| repository.checkout())
        .ok()
        .flatten();
    crate::worktree::assess(bound, now.as_ref())
}

/// The next action for a run, from its records alone.
pub(super) fn next_action(
    records: &dyn Records,
    run: &Run,
    ownership: &Ownership,
    runner: &dyn RunnerOptions,
    store: Option<&Path>,
) -> Result<NextAction> {
    if let Ownership::Transferred { store_id, revision } = ownership {
        return Ok(NextAction::Transferred {
            store_id: store_id.clone(),
            revision: revision.clone(),
        });
    }
    if let Some(archive) = records.archive(&run.id)? {
        return Ok(NextAction::Archived {
            revision: archive.revision.to_string(),
            archived_ms: archive.archived_ms,
        });
    }
    let line = Line { store, run };
    let pauses = crate::checkpoint::pauses(&run.checkpoints);
    if !pauses.is_empty() {
        return line.paused(records, pauses);
    }
    let step = next_step(run);
    if matches!(
        step,
        Next::SelectVerifier | Next::InterpretReceipt | Next::Deliver | Next::Verified
    ) {
        if run.gates.enforced(GateClass::Scope)
            && let Some(action) = line.resolve_scope(records)?
        {
            return Ok(action);
        }
        if run.gates.enforced(GateClass::Findings)
            && let Some(action) = line.dispose_findings(records)?
        {
            return Ok(action);
        }
        if let Some(action) = line.assignments(records)? {
            return Ok(action);
        }
        if run.gates.enforced(GateClass::Review)
            && let Some(action) = line.qualify_reviewer(records)?
        {
            return Ok(action);
        }
    }
    let launching = super::current_attempt(run).filter(|_| matches!(step, Next::Launch));
    if launching.is_some() || matches!(step, Next::SelectVerifier) || run.attempts.is_empty() {
        let verifier = launching.map(|attempt| attempt.binding.id.as_str());
        let held = run.limits.metered_held(verifier);
        if !held.is_empty() && run.gates.enforced(GateClass::Budgets) {
            return Ok(NextAction::BudgetHeld {
                attempt_id: launching.map(|attempt| attempt.id.clone()),
                budget_ids: held.into_iter().map(|held| held.budget_id).collect(),
                commands: vec![line.operator("budget", &[])],
            });
        }
    }
    let Some(attempt) = super::current_attempt(run) else {
        return line.select_verifier(records);
    };
    let attempt_id = attempt.id.clone();
    Ok(match step {
        Next::SelectVerifier => line.select_verifier(records)?,
        Next::AwaitApproval
            if super::automatic::approves(run, runner)
                && !super::automatic::needs_network(attempt)
                && let Some(missing) = runner.missing_environment(
                    &run.repository,
                    &run.policy_tree,
                    &attempt.subject,
                ) =>
        {
            let mut argv = line.base("check");
            argv.push(attempt.binding.id.clone());
            NextAction::DefineEnvironment {
                attempt_id,
                home: missing.home,
                reason: missing.reason,
                command: Invocation {
                    actor: Actor::Agent,
                    argv,
                    stdin: None,
                },
            }
        }
        Next::AwaitApproval
            if super::automatic::approves(run, runner)
                && !super::automatic::needs_network(attempt) =>
        {
            NextAction::ApproveAutomatically {
                command: line.continuation(records)?,
                attempt_id,
            }
        }
        Next::AwaitApproval => {
            let flags = runner.unapproved(&run.repository);
            let mut arguments = vec!["--attempt", &attempt.id];
            arguments.extend(flags.iter().map(String::as_str));
            NextAction::AwaitApproval {
                command: line.operator("approve", &arguments),
                attempt_id,
            }
        }
        Next::CheckpointHeld => {
            let hold_ids: Vec<String> = run
                .checkpoints
                .iter()
                .filter(|hold| hold.blocks(&attempt.binding.id, &attempt.id))
                .map(|hold| hold.id.clone())
                .collect();
            let revision = run.revision.to_string();
            let mut commands = Vec::new();
            for hold in &hold_ids {
                for control in [vec!["step", "--attempt", &attempt.id], vec!["continue"]] {
                    let step = format!("checkpoint {hold} {}", control[0]);
                    let id = request_id(records, run, &step)?;
                    let flags = ["--hold", hold, "--revision", &revision, "--request-id", &id];
                    commands.push(line.operator("checkpoint", &[&flags[..], &control].concat()));
                }
            }
            NextAction::CheckpointHeld {
                attempt_id,
                hold_ids,
                commands,
            }
        }
        Next::RevisionHeld => {
            let decision = task::pending_for(run, &attempt.id);
            let mut commands = Vec::new();
            if let Some(decision) = decision {
                for option in decision.option_numbers() {
                    let option = option.to_string();
                    let step = format!("decide {} {option}", decision.id());
                    let id = request_id(records, run, &step)?;
                    commands.push(line.operator(
                        "decide",
                        &[
                            "--decision",
                            decision.id(),
                            "--digest",
                            decision.digest(),
                            "--option",
                            &option,
                            "--request-id",
                            &id,
                        ],
                    ));
                }
            }
            NextAction::RevisionHeld {
                attempt_id,
                task_revision: attempt.task_revision,
                decision_id: decision.map(|decision| decision.id().to_owned()),
                digest: decision.map(|decision| decision.digest().to_owned()),
                commands,
            }
        }
        Next::Paused => line.paused(records, crate::checkpoint::pauses(&run.checkpoints))?,
        Next::Launch => NextAction::Launch {
            command: line.coordinator(
                runner_flags(runner, &run.repository, attempt),
                Request::Launch {
                    schema_version: 1,
                    run_id: run.id.clone(),
                    request_id: request_id(records, run, &format!("launch {attempt_id}"))?,
                    attempt_id: attempt.id.clone(),
                },
            ),
            attempt_id,
        },
        Next::ReconcileAttempt => NextAction::ReconcileAttempt {
            command: line.coordinator(
                runner_flags(runner, &run.repository, attempt),
                Request::Reconcile {
                    schema_version: 1,
                    run_id: run.id.clone(),
                    request_id: request_id(records, run, &format!("reconcile {attempt_id}"))?,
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
            // An earlier failure on this tree is the one to read.
            attempt_id: super::failing_check(run).map_or(attempt_id, |failed| failed.id.clone()),
        },
        Next::Deliver | Next::Verified
            if !super::criteria::awaiting_attestation(run).is_empty() =>
        {
            line.attest(records, &attempt.subject)?
        }
        Next::Verified => NextAction::Verified {
            subject: attempt.subject.clone(),
            weakened: weakened_lines(run),
        },
        Next::Deliver => line.deliver(
            records,
            &attempt.subject,
            super::automatic::delivers(run, runner),
        )?,
        Next::Delivered => NextAction::Delivered {
            subject: attempt.subject.clone(),
            delivery_id: run
                .deliveries
                .iter()
                .rev()
                .find(|delivery| delivery.subject() == attempt.subject)
                .map(|delivery| delivery.id.clone())
                .unwrap_or_default(),
            weakened: weakened_lines(run),
        },
    })
}

/// Each distinct weakening of the run as one line with its reason.
fn weakened_lines(run: &Run) -> Vec<String> {
    crate::weakening::distinct(&run.weakenings)
        .into_iter()
        .map(crate::weakening::Weakening::describe)
        .collect()
}

/// A request id derived from the run, its revision and the step, so a
/// command runs exactly as written and running it again replays. The first
/// id the store has not recorded is the one offered: a step recorded
/// without changing the run, such as a pending reconcile, gets a new one.
fn request_id(records: &dyn Records, run: &Run, step: &str) -> Result<String> {
    let mut ordinal = 0u64;
    loop {
        let digest = Sha256::digest(format!("{}\0{}\0{step}\0{ordinal}", run.id, run.revision));
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&digest[..16]);
        let id = uuid::Builder::from_custom_bytes(bytes)
            .into_uuid()
            .to_string();
        if records.request(&id)?.is_none() && records.retired(&id)?.is_none() {
            return Ok(id);
        }
        ordinal += 1;
    }
}

/// The approved runner's options, or the unapproved offer when its
/// identity does not name them.
fn runner_flags(runner: &dyn RunnerOptions, repository: &Path, attempt: &Attempt) -> Vec<String> {
    attempt
        .runner
        .as_deref()
        .and_then(|identity| runner.arguments(identity))
        .unwrap_or_else(|| runner.unapproved(repository))
}

/// The `[handoff]` limit the run has reached, with the command that
/// writes its handoff for the latest candidate.
pub(super) fn handoff_advice(
    records: &dyn Records,
    run: &Run,
    store: Option<&Path>,
) -> Result<Option<crate::relay::HandoffAdvice>> {
    if run.handoff.is_default() {
        return Ok(None);
    }
    let attempts = u32::try_from(run.attempts.len()).unwrap_or(u32::MAX);
    let Some((reason, count, limit)) = run.handoff.reached(records.compactions(&run.id)?, attempts)
    else {
        return Ok(None);
    };
    let argv = run.attempts.last().map(|attempt| {
        let mut argv = Line { store, run }.base("handoff");
        argv.extend(["--run", &run.id, "--subject", &attempt.subject].map(str::to_owned));
        argv
    });
    Ok(Some(crate::relay::HandoffAdvice {
        reason,
        count,
        limit,
        argv,
    }))
}

fn argv_extend(argv: &mut Vec<String>, arguments: &[&str]) {
    argv.extend(arguments.iter().map(|argument| (*argument).to_owned()));
}

struct Line<'a> {
    store: Option<&'a Path>,
    run: &'a Run,
}

impl Line<'_> {
    /// The `continue` the agent runs to take the coordinator's own steps.
    fn continuation(&self, records: &dyn Records) -> Result<Invocation> {
        let mut argv = self.base("continue");
        let id = request_id(records, self.run, "continue")?;
        argv_extend(
            &mut argv,
            &[
                "--run",
                &self.run.id,
                "--request-id",
                &id,
                "--max-transitions",
                "10",
            ],
        );
        Ok(Invocation {
            actor: Actor::Agent,
            argv,
            stdin: None,
        })
    }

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

    fn agent(&self, command: &str) -> Invocation {
        let mut argv = self.base(command);
        argv.extend(["--run".to_owned(), self.run.id.clone()]);
        Invocation {
            actor: Actor::Agent,
            argv,
            stdin: None,
        }
    }

    fn submit(&self, records: &dyn Records, step: &str, input: Input) -> Result<Invocation> {
        Ok(self.coordinator(
            Vec::new(),
            Request::Submit {
                schema_version: 1,
                run_id: Some(self.run.id.clone()),
                request_id: request_id(records, self.run, step)?,
                expected_revision: Some(self.run.revision.to_string()),
                input,
            },
        ))
    }

    /// Holds the run while its latest reconciled candidate changes paths
    /// the scope does not cover.
    fn resolve_scope(&self, records: &dyn Records) -> Result<Option<NextAction>> {
        let Some(latest) = self.run.scope_reconciliations.last() else {
            return Ok(None);
        };
        let blocking = latest.blocking(&self.run.scope);
        if blocking.is_empty() {
            return Ok(None);
        }
        let paths_owned_by = |owner| {
            blocking
                .iter()
                .filter(|change| change.owner == owner)
                .map(|change| change.path.clone())
                .collect()
        };
        let revision = self.run.revision.to_string();
        let revise_id = request_id(records, self.run, "revise-scope")?;
        Ok(Some(NextAction::ResolveScope {
            subject: latest.subject.clone(),
            paths: paths_owned_by(scope::ChangeOwner::Run),
            ownership_unresolved: paths_owned_by(scope::ChangeOwner::Ambiguous),
            commands: vec![
                self.submit(
                    records,
                    "reconcile-scope",
                    Input::ReconcileScope {
                        subject: "SUBJECT_TREE".to_owned(),
                    },
                )?,
                self.operator(
                    "revise-scope",
                    &[
                        "--revision",
                        &revision,
                        "--request-id",
                        &revise_id,
                        "--scope",
                        "SCOPE_PATH",
                        "--reason",
                        "REASON",
                    ],
                ),
            ],
        }))
    }

    /// Holds the run while a review finding has no disposition.
    fn qualify_reviewer(&self, records: &dyn Records) -> Result<Option<NextAction>> {
        let Some(key) = super::evaluation::unqualified_reviewer(records, self.run)? else {
            return Ok(None);
        };
        let role = format!("haydn:{}", key.role);
        let id = request_id(records, self.run, "qualify-reviewer")?;
        let mut prepare = self.base("evaluate");
        prepare.extend(["qualify-prepare", "--fixture", "removed-check"].map(str::to_owned));
        let mut record = self.base("evaluate");
        record.extend(
            [
                "qualify-record",
                "--run",
                &self.run.id,
                "--request-id",
                &id,
                "--role",
                &role,
                "--model",
                &key.model,
                "--fixture",
                "removed-check",
                "--draft",
                "REVIEW_FILE",
            ]
            .map(str::to_owned),
        );
        let command = |argv| Invocation {
            actor: Actor::Agent,
            argv,
            stdin: None,
        };
        Ok(Some(NextAction::QualifyReviewer {
            role: key.role,
            model: key.model,
            commands: vec![command(prepare), command(record)],
        }))
    }

    fn dispose_findings(&self, records: &dyn Records) -> Result<Option<NextAction>> {
        let undisposed: Vec<_> = findings::open_findings(self.run)
            .into_iter()
            .filter(|(_, unresolved)| !unresolved)
            .map(|(found, _)| found)
            .collect();
        let Some(first) = undisposed.first() else {
            return Ok(None);
        };
        let criterion = first.criteria.first().copied().unwrap_or("CRITERION");
        let revision = self.run.revision.to_string();
        let step = |action: &str| format!("dispose-finding {} {action}", first.id);
        let refute_id = request_id(records, self.run, &step("refute"))?;
        let defer_id = request_id(records, self.run, &step("defer"))?;
        let control = |id| {
            [
                "--finding",
                first.id.as_str(),
                "--criterion",
                criterion,
                "--revision",
                revision.as_str(),
                "--request-id",
                id,
            ]
        };
        Ok(Some(NextAction::DisposeFindings {
            finding_ids: undisposed.iter().map(|found| found.id.clone()).collect(),
            commands: vec![
                self.agent("findings"),
                self.submit(
                    records,
                    &step("correct"),
                    Input::DisposeFinding {
                        finding_id: first.id.clone(),
                        criterion: criterion.to_owned(),
                        disposition: FindingDisposition::Corrected {
                            subject: "SUBJECT_TREE".to_owned(),
                            verified_by: Evidence::Evaluation {
                                evaluation_id: "EVALUATION_ID".to_owned(),
                            },
                        },
                    },
                )?,
                self.operator(
                    "dispose-finding",
                    &[
                        &control(&refute_id)[..],
                        &[
                            "refute",
                            "--reason",
                            "REASON",
                            "--evaluation",
                            "EVALUATION_ID",
                        ],
                    ]
                    .concat(),
                ),
                self.operator(
                    "dispose-finding",
                    &[
                        &control(&defer_id)[..],
                        &[
                            "defer",
                            "--reason",
                            "REASON",
                            "--scope",
                            "SCOPE",
                            "--revisit",
                            "REVISIT",
                        ],
                    ]
                    .concat(),
                ),
            ],
        }))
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

    fn paused(&self, records: &dyn Records, hold_ids: Vec<String>) -> Result<NextAction> {
        let commands = self.continue_holds(records, &hold_ids)?;
        Ok(NextAction::Paused { hold_ids, commands })
    }

    /// The operator's `checkpoint continue` for each hold.
    fn continue_holds(
        &self,
        records: &dyn Records,
        hold_ids: &[String],
    ) -> Result<Vec<Invocation>> {
        let revision = self.run.revision.to_string();
        let mut commands = Vec::new();
        for hold in hold_ids {
            let id = request_id(records, self.run, &format!("checkpoint {hold} continue"))?;
            let flags = ["--hold", hold, "--revision", &revision, "--request-id", &id];
            commands.push(self.operator("checkpoint", &[&flags[..], &["continue"]].concat()));
        }
        Ok(commands)
    }

    /// Holds the run on a held integration or an assignment that cannot
    /// integrate.
    fn assignments(&self, records: &dyn Records) -> Result<Option<NextAction>> {
        let hold_ids = assignments::held_integrations(self.run);
        if !hold_ids.is_empty() {
            let commands = self.continue_holds(records, &hold_ids)?;
            return Ok(Some(NextAction::IntegrationHeld { hold_ids, commands }));
        }
        let Some((assignment, conflicts)) = assignments::stuck(self.run) else {
            return Ok(None);
        };
        let retire = Input::RetireAssignment {
            assignment_id: assignment.id.clone(),
            reason: "REASON".to_owned(),
        };
        let step = format!("retire-assignment {}", assignment.id);
        Ok(Some(NextAction::AssignmentHeld {
            assignment_id: assignment.id.clone(),
            task_revision: assignment.task_revision,
            conflicts,
            commands: vec![self.submit(records, &step, retire)?],
        }))
    }

    fn attest(&self, records: &dyn Records, subject: &str) -> Result<NextAction> {
        let criterion_ids = super::criteria::awaiting_attestation(self.run);
        let revision = self.run.revision.to_string();
        let mut commands = Vec::new();
        for id in &criterion_ids {
            let request = request_id(records, self.run, &format!("attest {id} {subject}"))?;
            let mut argv = vec![
                "haydn".to_owned(),
                "criterion".to_owned(),
                "attest".to_owned(),
            ];
            if let Some(store) = self.store {
                argv.extend(["--store".to_owned(), store.display().to_string()]);
            }
            argv_extend(
                &mut argv,
                &[
                    "--run",
                    &self.run.id,
                    "--criterion",
                    id,
                    "--subject",
                    subject,
                    "--revision",
                    &revision,
                    "--request-id",
                    &request,
                ],
            );
            commands.push(Invocation::operator(argv));
        }
        Ok(NextAction::AttestCriteria {
            subject: subject.to_owned(),
            criterion_ids,
            commands,
        })
    }

    fn deliver(&self, records: &dyn Records, subject: &str, automatic: bool) -> Result<NextAction> {
        let mut handoff = self.base("handoff");
        let repository = self.run.repository.display().to_string();
        argv_extend(
            &mut handoff,
            &["--repo", &repository, "--run", &self.run.id],
        );
        argv_extend(&mut handoff, &["--subject", subject]);
        let id = request_id(records, self.run, &format!("deliver {subject}"))?;
        let record = if automatic {
            self.continuation(records)?
        } else {
            self.operator("deliver", &["--subject", subject, "--request-id", &id])
        };
        Ok(NextAction::Deliver {
            subject: subject.to_owned(),
            commands: vec![
                Invocation {
                    actor: Actor::Agent,
                    argv: handoff,
                    stdin: None,
                },
                record,
            ],
        })
    }

    fn select_verifier(&self, records: &dyn Records) -> Result<NextAction> {
        let tiers = super::latency::tiers(records, self.run)?;
        let mut verifiers: Vec<String> = self
            .run
            .bindings
            .iter()
            .map(|binding| binding.id.clone())
            .collect();
        // Fast first; the sort is stable, so ties keep declaration order.
        verifiers.sort_by_key(|id| {
            tiers
                .iter()
                .find(|found| found.verifier == *id)
                .map(|found| found.tier)
        });
        Ok(NextAction::SelectVerifier {
            quick: crate::latency::quick(&tiers)
                .into_iter()
                .map(str::to_owned)
                .collect(),
            verifiers,
            workflow_step: workflow_step(self.run),
            command: self.submit(
                records,
                "reserve",
                Input::Reserve {
                    verifier: "VERIFIER_ID".to_owned(),
                    subject: "SUBJECT_TREE".to_owned(),
                    input: None,
                    probe: false,
                    selection: Vec::new(),
                },
            )?,
        })
    }
}
