//! `revise-policy`: the operator moves a run to another policy tree, and
//! the workflow order that advises which declared check the agent runs next.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::scope::attempt_eligible;
use super::{
    AttemptState, Disposition, Input, Outcome, Request, Response, Run, clear_unused_steps,
    dispatch, load_run, record_run, refuse, replay, repository_for_run, validate_id,
};
use crate::{
    Result,
    coordinator::ports::{Clock, Operator, RunContext, Transaction},
    gates::{GateClass, GateMode},
    repository::{RepositoryPolicy, RepositoryProvider, policy_on_tree},
    weakening,
};

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct PolicyRevision {
    request_id: String,
    predecessor: String,
    source: String,
    reason: String,
    previous_policy_tree: String,
    policy_tree: String,
    added_verifiers: Vec<String>,
    removed_verifiers: Vec<String>,
    /// Verifiers whose binding changed; their earlier receipts no longer count.
    changed_verifiers: Vec<String>,
    retired_attempts: Vec<String>,
    reconciling_attempts: Vec<String>,
}

/// The next check of the run's workflow, in declared order, that has no
/// successful receipt and whose gate is not off. The agent still
/// reserves it explicitly.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct WorkflowStep {
    pub stage: String,
    pub verifier: String,
    /// The policy file that declares the workflow.
    pub source: String,
}

impl PolicyRevision {
    /// The request that moved the run to this policy tree, if it did.
    pub(super) fn adopted(&self, policy_tree: &str) -> Option<&str> {
        (self.policy_tree == policy_tree).then_some(self.request_id.as_str())
    }
}

struct PolicyChange {
    discovery: RepositoryPolicy,
    added_verifiers: Vec<String>,
    removed_verifiers: Vec<String>,
    changed_verifiers: Vec<String>,
    retired_attempts: Vec<String>,
    reconciling_attempts: Vec<String>,
}

pub fn revise_policy(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: String,
    revision: String,
    request_id: String,
    policy_ref: String,
    reason: String,
) -> Result<Response> {
    validate_id(&request_id)?;
    if reason.trim().is_empty()
        || reason.chars().count() > 500
        || reason.chars().any(char::is_control)
    {
        return Err("policy revision reason must contain 1 to 500 printable characters".into());
    }
    let conn = context.store.read()?;
    let run = load_run(conn.as_ref(), &run_id)?.ok_or("unknown run")?;
    let policy_tree = repository_for_run(context.repositories, &run)?.tree(&policy_ref)?;
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id),
        request_id: request_id.clone(),
        expected_revision: Some(revision.clone()),
        input: Input::RevisePolicy {
            policy_tree: policy_tree.clone(),
            reason: reason.clone(),
        },
    };
    if let Some(result) = replay(
        conn.as_ref(),
        &request_id,
        &serde_json::to_string(&request)?,
    )? {
        return Ok(result);
    }
    if revision != run.revision.to_string() {
        return Ok(refuse(
            Disposition::Stale,
            "policy revision requires the current run revision",
        ));
    }
    if policy_tree == run.policy_tree {
        return Ok(refuse(
            Disposition::Unchanged,
            "the requested policy tree is the current policy tree",
        ));
    }
    let change = plan_policy_change(context.repositories, &run, &policy_tree)?;
    // A property a formal lever no longer declares is a rule nobody checks
    // any more: say why it went before the operator is asked (ADR 0087).
    let removed_properties =
        super::properties::removed(&run.bindings, &change.discovery.verifications);
    let missing = super::properties::undecided(
        &removed_properties,
        &super::properties::decisions(&conn.run_events(&run.id)?),
    );
    if !missing.is_empty() {
        let names: Vec<String> = missing
            .iter()
            .map(|(verifier, property)| format!("{verifier}/{property}"))
            .collect();
        return Ok(super::reject(format!(
            "the revision removes or renames {}, which no logged decision names; run `haydn log --kind decision \"PROPERTY no longer holds because ...\" --because \"why the rule is gone\"` for each, then run `haydn revise-policy` again, which the user confirms in the chat",
            names.join(", ")
        )));
    }
    operator.require_available()?;
    let conflicts: Vec<_> = change
        .discovery
        .conflicts
        .iter()
        .map(|conflict| &conflict.verifier)
        .collect();
    let files = adopted_files(
        repository_for_run(context.repositories, &run)?.as_ref(),
        &run.policy_tree,
        &policy_tree,
    )?;
    let presentation = format!(
        "Confirm policy revision for the selected run.\nRepository: {:?}\nRun: {}\nRevision: {}\nScope: {:?}\nCurrent policy tree: {}\nRequested policy tree: {} ({:?})\nReason: {:?}\nPolicy and environment files adopted: {}\nAdded verifiers: {:?}\nRemoved verifiers: {:?}\nRemoved properties: {:?}\nChanged verifiers: {:?}\nVerifiers pending a policy conflict: {:?}\nRetiring attempts: {:?}\nAttempts to reconcile: {:?}",
        run.repository,
        run.id,
        revision,
        run.scope,
        run.policy_tree,
        policy_tree,
        policy_ref,
        reason,
        files,
        change.added_verifiers,
        change.removed_verifiers,
        removed_properties,
        change.changed_verifiers,
        conflicts,
        change.retired_attempts,
        change.reconciling_attempts,
    );
    if !operator.confirm(&presentation, "revise")? {
        return Ok(refuse(Disposition::Declined, "policy revision declined"));
    }
    drop(conn);
    dispatch(context, request, None, true)
}

/// Whether a path of a policy tree is a policy or an environment file: what
/// adopting the tree puts in force.
fn is_adopted_file(path: &str) -> bool {
    path != crate::home::MARKER
        && (path == ".haydn.toml"
            || path.ends_with("/.haydn.toml")
            || crate::environment::owns(std::path::Path::new(path)))
}

/// Every policy and environment file that differs between two policy trees,
/// as `added|changed|removed PATH (sha256:DIGEST)`, so the one who approves
/// the revision sees what it puts in force. Nothing differing is "none".
fn adopted_files(
    repository: &dyn crate::repository::RepositoryView,
    from: &str,
    to: &str,
) -> Result<String> {
    use sha2::{Digest, Sha256};
    let read = |tree: &str| -> Result<std::collections::BTreeMap<String, (String, String)>> {
        let mut found = std::collections::BTreeMap::new();
        for entry in repository.entries(tree)? {
            if entry.is_regular() && is_adopted_file(&entry.path) {
                // A file too large to read is named by its object identity.
                let digest = match repository.blob(&entry.object, 1024 * 1024) {
                    Ok(bytes) => format!("sha256:{:x}", Sha256::digest(&bytes)),
                    Err(_) => format!("git:{}", entry.object),
                };
                found.insert(entry.path, (entry.object, digest));
            }
        }
        Ok(found)
    };
    let (old, new) = (read(from)?, read(to)?);
    let mut lines = Vec::new();
    for (path, (_, digest)) in &new {
        match old.get(path) {
            None => lines.push(format!("added {path} ({digest})")),
            Some((_, was)) if was != digest => {
                lines.push(format!("changed {path} ({digest}, was {was})"));
            }
            Some(_) => {}
        }
    }
    for (path, (_, digest)) in &old {
        if !new.contains_key(path) {
            lines.push(format!("removed {path} (was {digest})"));
        }
    }
    Ok(if lines.is_empty() {
        "none".to_owned()
    } else {
        lines.join("; ")
    })
}

fn plan_policy_change(
    repositories: &dyn RepositoryProvider,
    run: &Run,
    policy_tree: &str,
) -> Result<PolicyChange> {
    let repo = repository_for_run(repositories, run)?;
    let discovery = policy_on_tree(
        repo.as_ref(),
        policy_tree,
        &run.scope,
        &run.instruction_files,
    )?;
    let mut change = PolicyChange {
        added_verifiers: discovery
            .verifications
            .iter()
            .filter(|binding| run.bindings.iter().all(|old| old.id != binding.id))
            .map(|binding| binding.id.clone())
            .collect(),
        removed_verifiers: Vec::new(),
        changed_verifiers: Vec::new(),
        retired_attempts: Vec::new(),
        reconciling_attempts: Vec::new(),
        discovery,
    };
    for old in &run.bindings {
        let declared = change
            .discovery
            .verifications
            .iter()
            .find(|b| b.id == old.id);
        match declared {
            None => change.removed_verifiers.push(old.id.clone()),
            Some(new) if new != old => change.changed_verifiers.push(old.id.clone()),
            Some(_) => {}
        }
    }
    for attempt in run
        .attempts
        .iter()
        .filter(|attempt| !attempt.disposition.settled() && attempt.source == ".haydn.toml")
    {
        if attempt_eligible(
            repo.as_ref(),
            run,
            attempt,
            &change.discovery.verifications,
            &run.scope,
        )? {
            continue;
        }
        match attempt.disposition {
            AttemptState::Reserved | AttemptState::Approved => {
                change.retired_attempts.push(attempt.id.clone())
            }
            AttemptState::Running | AttemptState::OutcomeUnknown => {
                change.reconciling_attempts.push(attempt.id.clone())
            }
            AttemptState::Finished | AttemptState::Retired => unreachable!(),
        }
    }
    Ok(change)
}

pub(super) fn apply_policy_change(
    repositories: &dyn RepositoryProvider,
    tx: &dyn Transaction,
    clock: &dyn Clock,
    run: &mut Run,
    request_id: &str,
    policy_tree: String,
    reason: String,
) -> Result<Response> {
    let change = plan_policy_change(repositories, run, &policy_tree)?;
    for evaluation in &mut run.evaluations {
        evaluation.retire_pending("policy changed before review admission");
    }
    for attempt in &mut run.attempts {
        if change.retired_attempts.contains(&attempt.id) {
            attempt.disposition = AttemptState::Retired;
            clear_unused_steps(&mut run.checkpoints, &attempt.id);
        }
        if change.reconciling_attempts.contains(&attempt.id) {
            attempt.scope_start_revoked = true;
        }
    }
    let mut changes: Vec<weakening::Change> = Vec::new();
    changes.extend(
        change
            .added_verifiers
            .iter()
            .cloned()
            .map(weakening::Change::AddedVerifier),
    );
    changes.extend(
        change
            .removed_verifiers
            .iter()
            .cloned()
            .map(weakening::Change::RemovedVerifier),
    );
    changes.extend(
        change
            .changed_verifiers
            .iter()
            .cloned()
            .map(weakening::Change::ChangedVerifier),
    );
    for (verifier, property) in
        super::properties::removed(&run.bindings, &change.discovery.verifications)
    {
        changes.push(weakening::Change::RemovedProperty { verifier, property });
    }
    changes.extend(weakening::gate_changes(&run.gates, &change.discovery.gates));
    run.weakenings
        .extend(weakening::weakenings(&changes, &reason));
    let discovery = change.discovery;
    let previous_policy_tree = std::mem::replace(&mut run.policy_tree, policy_tree);
    run.bindings = discovery.verifications;
    run.policy_sources = discovery.policy_sources;
    run.command_sources = discovery.command_sources;
    run.diagnostics = discovery.diagnostics;
    run.delivery_policy = discovery.delivery;
    run.workflow = discovery.workflow;
    run.policy_conflicts = discovery.conflicts;
    run.gates = discovery.gates;
    run.report_bars = discovery.report_bars;
    run.quality = discovery.quality;
    run.work_kind_limits = discovery.work_kind_limits;
    run.rules = discovery.rules;
    run.design = discovery.design;
    run.hooks = discovery.hooks;
    run.latency = discovery.latency;
    run.reduce = discovery.reduce;
    let policy_revision = PolicyRevision {
        request_id: request_id.to_owned(),
        predecessor: run.revision.to_string(),
        source: "local_operator".to_owned(),
        reason,
        previous_policy_tree,
        policy_tree: run.policy_tree.clone(),
        added_verifiers: change.added_verifiers,
        removed_verifiers: change.removed_verifiers,
        changed_verifiers: change.changed_verifiers,
        retired_attempts: change.retired_attempts,
        reconciling_attempts: change.reconciling_attempts,
    };
    run.policy_revisions.push(policy_revision.clone());
    record_run(tx, clock, run, "policy_revised")?;
    Ok(Disposition::PolicyRevised {
        run_id: run.id.clone(),
        decided_revision: run.revision.to_string(),
        policy_revision: Box::new(policy_revision),
    }
    .into())
}

pub(super) fn workflow_step(run: &Run) -> Option<WorkflowStep> {
    let workflow = run.workflow.as_ref()?;
    workflow.checks().find_map(|(stage, check)| {
        if run.gates.requirement(GateClass::Verification, check) == GateMode::Off {
            return None;
        }
        let binding = run.bindings.iter().find(|binding| binding.id == check)?;
        let passed = run.attempts.iter().any(|attempt| {
            attempt.binding == *binding
                && attempt.input.is_none()
                && attempt.disposition == AttemptState::Finished
                && attempt
                    .receipt
                    .as_ref()
                    .is_some_and(|receipt| receipt.outcome == Outcome::CommandSucceeded)
        });
        (!passed).then(|| WorkflowStep {
            stage: stage.to_owned(),
            verifier: check.to_owned(),
            source: workflow.source.clone(),
        })
    })
}
