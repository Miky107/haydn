//! Standing approvals (ADR 0056): one terminal confirmation that also
//! approves later attempts of the same verifier in the same run, for a
//! bounded number of uses. Only a container runner qualifies, because the
//! candidate's code runs under it and its bounds are enforced.

use super::*;
use crate::isolation::Isolation;

/// The most further attempts one confirmation may cover.
pub const MAX_USES: u32 = 100;

/// What the operator confirmed. A use applies only while every field
/// still matches the run.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct StandingApproval {
    pub(super) id: String,
    binding: Binding,
    policy_tree: String,
    scope: Vec<String>,
    task_revision: u32,
    runner: String,
    uses: u32,
    used: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    revoked: bool,
}

/// A standing approval as `status` reports it.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct StandingSummary {
    approval_id: String,
    verifier: String,
    remaining: u32,
}

impl StandingApproval {
    /// Uses are left and nothing the operator confirmed has changed.
    fn current(&self, run: &Run) -> bool {
        !self.revoked
            && self.used < self.uses
            && self.policy_tree == run.policy_tree
            && self.scope == run.scope
            && self.task_revision == task::current(run)
            && run.bindings.contains(&self.binding)
    }
}

/// Why a confirmation cannot also cover later attempts.
pub(super) fn refusal(
    run: &Run,
    attempt: &Attempt,
    isolation: Isolation,
    uses: u32,
) -> Option<String> {
    if uses == 0 || uses > MAX_USES {
        return Some(format!(
            "a standing approval covers 1 to {MAX_USES} further attempts"
        ));
    }
    if isolation < Isolation::Container {
        return Some(
            "a standing approval needs a container runner; approve each host process attempt"
                .into(),
        );
    }
    if attempt.input.is_some() || !run.bindings.contains(&attempt.binding) {
        return Some("a standing approval covers only a verifier the run's policy declares".into());
    }
    None
}

/// Record the confirmation, replacing any earlier one for the verifier.
pub(super) fn grant(
    run: &mut Run,
    id: String,
    attempt_id: &str,
    runner: &str,
    uses: u32,
) -> Result<()> {
    let binding = run
        .attempts
        .iter()
        .find(|attempt| attempt.id == attempt_id)
        .map(|attempt| attempt.binding.clone())
        .ok_or("unknown attempt")?;
    for earlier in &mut run.standing_approvals {
        if earlier.binding.id == binding.id {
            earlier.revoked = true;
        }
    }
    let approval = StandingApproval {
        id,
        binding,
        policy_tree: run.policy_tree.clone(),
        scope: run.scope.clone(),
        task_revision: task::current(run),
        runner: runner.to_owned(),
        uses,
        used: 0,
        revoked: false,
    };
    run.standing_approvals.push(approval);
    Ok(())
}

/// Approve the newly reserved attempt under a standing approval, when one
/// still matches. A paused run uses none, and a replay of a kept input is
/// always confirmed on its own.
pub(super) fn consume(run: &mut Run) -> Option<String> {
    if !checkpoint::pauses(&run.checkpoints).is_empty() {
        return None;
    }
    let attempt = run.attempts.last()?;
    if attempt.disposition != AttemptState::Reserved || attempt.input.is_some() {
        return None;
    }
    let index = run
        .standing_approvals
        .iter()
        .position(|approval| approval.binding == attempt.binding && approval.current(run))?;
    let approval = &mut run.standing_approvals[index];
    approval.used += 1;
    let (id, runner) = (approval.id.clone(), approval.runner.clone());
    let attempt = run.attempts.last_mut()?;
    attempt.runner = Some(runner);
    attempt.isolation = Some(Isolation::Container);
    attempt.disposition = AttemptState::Approved;
    attempt.standing_approval = Some(id.clone());
    Some(id)
}

pub(super) fn summaries(run: &Run) -> Vec<StandingSummary> {
    run.standing_approvals
        .iter()
        .filter(|approval| approval.current(run))
        .map(|approval| StandingSummary {
            approval_id: approval.id.clone(),
            verifier: approval.binding.id.clone(),
            remaining: approval.uses - approval.used,
        })
        .collect()
}

/// Withdraw every standing approval of a run. It only narrows authority,
/// so it needs no confirmation. Attempts already approved keep theirs.
pub fn revoke_standing(context: RunContext<'_>, run_id: &str) -> Result<Revocation> {
    let tx = context.store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    let revoked: Vec<String> = summaries(&run)
        .into_iter()
        .map(|summary| summary.approval_id)
        .collect();
    if !revoked.is_empty() {
        for approval in &mut run.standing_approvals {
            approval.revoked = true;
        }
        record_run(
            tx.as_ref(),
            context.clock,
            &mut run,
            "standing_approval_revoked",
        )?;
        tx.commit()?;
    }
    Ok(Revocation {
        schema_version: 1,
        run_id: run.id.clone(),
        revoked,
        revision: run.revision.to_string(),
    })
}

/// What `revoke-standing` reports.
#[derive(Serialize, JsonSchema)]
pub struct Revocation {
    schema_version: u32,
    run_id: String,
    /// The approvals this call withdrew.
    revoked: Vec<String>,
    revision: String,
}
