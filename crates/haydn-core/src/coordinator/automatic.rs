//! Decisions the coordinator takes on its own (ADR 0106): approving a
//! reserved attempt and recording the delivery of a candidate that meets
//! every requirement. Nothing asks the user; the paused or held run is the
//! only reason either waits.

use super::*;
use crate::isolation::Isolation;

/// Whether a reserved attempt is approved now: unless a pause holds new work.
pub(super) fn approves(run: &Run) -> bool {
    checkpoint::pauses(&run.checkpoints).is_empty()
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
    /// The weakest isolation the root policy accepts for this run.
    pub isolation: Isolation,
}

/// Whether `continue` records the delivery of a candidate that meets its
/// delivery policy. A run without a delivery policy has nothing to meet.
pub(super) fn delivers(run: &Run) -> bool {
    // Slices still being worked are not delivered piece by piece.
    let slices_open = run
        .assignments
        .iter()
        .any(|assignment| assignment.state == super::assignments::AssignmentState::Active);
    !slices_open && run.delivery_policy.is_some()
}

/// The attempt an automatic approval would cover.
pub fn awaiting_approval(context: RunContext<'_>, run_id: &str) -> Result<Option<PendingApproval>> {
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
                && approves(&run)
        })
        .map(|attempt| PendingApproval {
            repository: run.repository.clone(),
            policy_tree: run.policy_tree.clone(),
            subject: attempt.subject.clone(),
            isolation: run.verification.unwrap_or_default().isolation,
        }))
}

/// Approve the reserved attempt for the runner that will run it, a host
/// process or a container. Returns whether
/// it did; anything the policy or operator keeps manual is left alone.
pub fn approve_automatically(
    context: RunContext<'_>,
    run_id: &str,
    backend: &dyn ExecutionBackend,
    environment: Option<AttemptEnvironment>,
) -> Result<bool> {
    let tx = context.store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    if !approves(&run) || backend.isolation() < run.verification.unwrap_or_default().isolation {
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
    attempt.isolation = Some(backend.isolation());
    attempt.disposition = AttemptState::Approved;
    attempt.automatic = true;
    // An environment the candidate wrote is not the approved policy's: what the
    // check runs in is not what was reviewed, so the run names it.
    let unreviewed = environment
        .as_ref()
        .filter(|defined| !defined.approved)
        .map(|_| crate::weakening::Change::ChangedVerifier(attempt.binding.id.clone()));
    attempt.environment = environment;
    if let Some(change) = unreviewed {
        run.weakenings.extend(crate::weakening::weakenings(
            &[change],
            "it ran in an environment its candidate wrote, which the approved policy does not hold",
        ));
    }
    record_run(
        tx.as_ref(),
        context.clock,
        &mut run,
        "approved_automatically",
    )?;
    tx.commit()?;
    Ok(true)
}
