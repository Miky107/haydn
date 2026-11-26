use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    Attempt, AttemptState, Disposition, Input, Request, Response, Run, clear_unused_steps,
    dispatch, load_run, record_run, refuse, replay, repository_for_run, validate_id,
};
use crate::{
    Result,
    coordinator::ports::{Clock, Operator, RunContext, Transaction},
    repository::{
        Binding, RepositoryPolicy, RepositoryProvider, RepositoryView, policy_on_tree,
        validate_path,
    },
};

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct ScopeRevision {
    request_id: String,
    predecessor: String,
    source: String,
    reason: String,
    previous_scope: Vec<String>,
    scope: Vec<String>,
    retired_attempts: Vec<String>,
    reconciling_attempts: Vec<String>,
}

struct ScopeChange {
    discovery: RepositoryPolicy,
    retired_attempts: Vec<String>,
    reconciling_attempts: Vec<String>,
}

pub fn revise_scope(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: String,
    revision: String,
    request_id: String,
    scope: Vec<String>,
    reason: String,
) -> Result<Response> {
    validate_id(&request_id)?;
    if reason.trim().is_empty()
        || reason.chars().count() > 500
        || reason.chars().any(char::is_control)
    {
        return Err("scope revision reason must contain 1 to 500 printable characters".into());
    }
    let scope = normalized_scope(scope)?;
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id.clone()),
        request_id: request_id.clone(),
        expected_revision: Some(revision.clone()),
        input: Input::ReviseScope {
            scope: scope.clone(),
            reason: reason.clone(),
        },
    };
    let conn = context.store.read()?;
    if let Some(result) = replay(
        conn.as_ref(),
        &request_id,
        &serde_json::to_string(&request)?,
    )? {
        return Ok(result);
    }
    let run = load_run(conn.as_ref(), &run_id)?.ok_or("unknown run")?;
    if revision != run.revision.to_string() {
        return Ok(refuse(
            Disposition::Stale,
            "scope revision requires the current run revision",
        ));
    }
    if scope == normalized_scope(run.scope.clone())? {
        return Ok(refuse(
            Disposition::Unchanged,
            "the requested paths match the current scope",
        ));
    }
    operator.require_available()?;
    let change = plan_scope_change(context.repositories, &run, &scope)?;
    let verifiers: Vec<_> = change
        .discovery
        .verifications
        .iter()
        .map(|binding| &binding.id)
        .collect();
    let presentation = format!(
        "Confirm scope revision for the selected run. Empty scope means the entire repository.\nRepository: {:?}\nRun: {}\nRevision: {}\nPolicy tree: {}\nCurrent paths: {:?}\nRequested paths: {:?}\nReason: {:?}\nEligible verifiers: {:?}\nRetiring attempts: {:?}\nAttempts to reconcile: {:?}",
        run.repository,
        run.id,
        revision,
        run.policy_tree,
        run.scope,
        scope,
        reason,
        verifiers,
        change.retired_attempts,
        change.reconciling_attempts,
    );
    if !operator.confirm(&presentation, "revise")? {
        return Ok(refuse(Disposition::Cancelled, "scope revision declined"));
    }
    drop(conn);
    dispatch(context, request, None, true)
}

fn normalized_scope(mut paths: Vec<String>) -> Result<Vec<String>> {
    for path in &paths {
        validate_path(path)?;
    }
    paths.sort_unstable();
    let mut normalized: Vec<String> = Vec::new();
    for path in paths {
        if !normalized
            .iter()
            .any(|prefix| Path::new(&path).starts_with(prefix))
        {
            normalized.push(path);
        }
    }
    Ok(normalized)
}

pub(super) fn in_scope(path: &str, scope: &[String]) -> bool {
    scope.is_empty()
        || scope
            .iter()
            .any(|prefix| Path::new(path).starts_with(prefix))
}

pub(super) fn scope_exclusions(
    repo: &dyn RepositoryView,
    baseline: &str,
    subject: &str,
    scope: &[String],
) -> Result<Vec<String>> {
    if scope.is_empty() || baseline == subject {
        return Ok(Vec::new());
    }
    Ok(repo
        .changes(baseline, subject)?
        .into_iter()
        .filter(|change| !in_scope(&change.path, scope))
        .map(|change| change.path)
        .collect())
}

pub(super) fn attempt_eligible(
    repo: &dyn RepositoryView,
    baseline: &str,
    attempt: &Attempt,
    bindings: &[Binding],
    scope: &[String],
) -> Result<bool> {
    let bound = if attempt.source == ".haydn.toml" {
        bindings.contains(&attempt.binding)
    } else {
        attempt.binding.applies_to(scope)
    };
    Ok(bound && scope_exclusions(repo, baseline, &attempt.subject, scope)?.is_empty())
}

fn plan_scope_change(
    repositories: &dyn RepositoryProvider,
    run: &Run,
    scope: &[String],
) -> Result<ScopeChange> {
    let repo = repository_for_run(repositories, run)?;
    let discovery = policy_on_tree(
        repo.as_ref(),
        &run.policy_tree,
        scope,
        &run.instruction_files,
    )?;
    let mut change = ScopeChange {
        discovery,
        retired_attempts: Vec::new(),
        reconciling_attempts: Vec::new(),
    };
    for attempt in run
        .attempts
        .iter()
        .filter(|attempt| !attempt.disposition.settled())
    {
        if attempt_eligible(
            repo.as_ref(),
            &run.baseline,
            attempt,
            &change.discovery.verifications,
            scope,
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

pub(super) fn apply_scope_change(
    repositories: &dyn RepositoryProvider,
    tx: &dyn Transaction,
    clock: &dyn Clock,
    run: &mut Run,
    request_id: &str,
    scope: Vec<String>,
    reason: String,
) -> Result<Response> {
    let change = plan_scope_change(repositories, run, &scope)?;
    for evaluation in &mut run.evaluations {
        evaluation.retire_pending("scope changed before review admission");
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
    let previous_scope = std::mem::replace(&mut run.scope, scope);
    run.bindings = change.discovery.verifications;
    run.dependency_rules = change.discovery.dependency_rules;
    run.policy_sources = change.discovery.policy_sources;
    run.command_sources = change.discovery.command_sources;
    run.diagnostics = change.discovery.diagnostics;
    run.scope_revisions.push(ScopeRevision {
        request_id: request_id.to_owned(),
        predecessor: run.revision.to_string(),
        source: "local_operator".to_owned(),
        reason,
        previous_scope,
        scope: run.scope.clone(),
        retired_attempts: change.retired_attempts,
        reconciling_attempts: change.reconciling_attempts,
    });
    record_run(tx, clock, run, "scope_revised")?;
    Ok(Disposition::ScopeRevised {
        run_id: run.id.clone(),
        decided_revision: run.revision.to_string(),
        scope_revision: run.scope_revisions.last().cloned(),
    }
    .into())
}
