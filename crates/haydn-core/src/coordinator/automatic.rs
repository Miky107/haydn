//! Decisions recorded without a confirmation (ADR 0057). Both stay
//! within what the run's policy and the operator allow: an approval only
//! for a container runner, a delivery only with every requirement met.

use super::ports::RunnerOptions;
use super::*;
use crate::automation::Mode;
use crate::isolation::Isolation;

/// Whether a reserved attempt may be approved without asking.
pub(super) fn approves(run: &Run, runner: &dyn RunnerOptions) -> bool {
    runner.automation(&run.repository).approval == Mode::Automatic
        && run.verification.unwrap_or_default().approval == Mode::Automatic
        && checkpoint::pauses(&run.checkpoints).is_empty()
}

/// A check that reaches the network is the operator's to approve.
pub(super) fn needs_network(attempt: &Attempt) -> bool {
    attempt
        .binding
        .resources
        .as_ref()
        .is_some_and(|resources| resources.network == Some(true))
}

/// The environment an attempt runs in, when the repository defines it.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct AttemptEnvironment {
    /// A digest of the definition the image was built from.
    pub definition: String,
    /// The approved policy tree holds the same definition.
    pub approved: bool,
    /// The limits the definition declares; they replace the verifier's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<crate::isolation::Resources>,
}

/// An attempt an automatic approval would cover.
pub struct PendingApproval {
    pub repository: PathBuf,
    pub policy_tree: String,
    pub subject: String,
}

/// Whether a candidate that meets its delivery policy may be recorded
/// without asking. A run without a delivery policy has nothing to meet.
pub(super) fn delivers(run: &Run, runner: &dyn RunnerOptions) -> bool {
    // A candidate that wrote its own environment waits for the operator.
    let own_environment = run.attempts.last().is_some_and(|latest| {
        run.attempts.iter().any(|attempt| {
            attempt.subject == latest.subject
                && attempt
                    .environment
                    .as_ref()
                    .is_some_and(|environment| !environment.approved)
        })
    });
    // Slices still being worked are not delivered piece by piece.
    let slices_open = run
        .assignments
        .iter()
        .any(|assignment| assignment.state == super::assignments::AssignmentState::Active);
    !own_environment
        && !slices_open
        && runner.automation(&run.repository).delivery == Mode::Automatic
        && run
            .delivery_policy
            .as_ref()
            .is_some_and(|policy| policy.confirmation != Some(Mode::Manual))
}

/// The attempt an automatic approval would cover.
pub fn awaiting_approval(
    context: RunContext<'_>,
    runner: &dyn RunnerOptions,
    run_id: &str,
) -> Result<Option<PendingApproval>> {
    if !context.store.exists() {
        return Ok(None);
    }
    let records = context.store.read()?;
    let Some(run) = load_run(records.as_ref(), run_id)? else {
        return Ok(None);
    };
    Ok(run
        .attempts
        .last()
        .filter(|attempt| {
            attempt.disposition == AttemptState::Reserved
                && !task::held(&run, attempt)
                && approves(&run, runner)
                && !needs_network(attempt)
        })
        .map(|attempt| PendingApproval {
            repository: run.repository.clone(),
            policy_tree: run.policy_tree.clone(),
            subject: attempt.subject.clone(),
        }))
}

/// Approve the reserved attempt for a container runner. Returns whether
/// it did; anything the policy or operator keeps manual is left alone.
pub fn approve_automatically(
    context: RunContext<'_>,
    runner: &dyn RunnerOptions,
    run_id: &str,
    backend: &dyn ExecutionBackend,
    environment: Option<AttemptEnvironment>,
) -> Result<bool> {
    if backend.isolation() < Isolation::Container {
        return Ok(false);
    }
    let tx = context.store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    if !approves(&run, runner) {
        return Ok(false);
    }
    let held = run
        .attempts
        .last()
        .is_some_and(|attempt| task::held(&run, attempt));
    let Some(attempt) = run
        .attempts
        .last_mut()
        .filter(|attempt| attempt.disposition == AttemptState::Reserved && !held)
    else {
        return Ok(false);
    };
    attempt.runner = Some(backend.identity());
    attempt.isolation = Some(Isolation::Container);
    attempt.disposition = AttemptState::Approved;
    attempt.automatic = true;
    attempt.environment = environment;
    record_run(
        tx.as_ref(),
        context.clock,
        &mut run,
        "approved_automatically",
    )?;
    tx.commit()?;
    Ok(true)
}
