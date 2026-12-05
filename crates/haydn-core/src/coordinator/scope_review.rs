//! Out-of-scope review packets (ADR 0017): a candidate's changes outside
//! the run's scope, grouped through a port, with what each group asks of
//! the agent or the operator. Building one records nothing.

use std::collections::BTreeSet;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::scope::{ChangeOwner, attribute, in_scope, normalized_scope};
use super::status::Invocation;
use super::{load_run, repository_for_run, task, validate_id};
use crate::Result;
use crate::coordinator::ports::{ChangeGrouper, RunContext};

/// What a grouper reads: the requested outcome, the approved scope, and the
/// changed paths outside it.
pub struct GroupingRequest<'a> {
    pub outcome: Option<&'a str>,
    pub scope: &'a [String],
    pub paths: &'a [String],
}

/// One group of changed paths a grouper returns.
pub struct ChangeGroup {
    pub paths: Vec<String>,
    /// How the group relates to the requested outcome, when the grouper
    /// can tell.
    pub explanation: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ScopeReviewPacket {
    pub run_id: String,
    pub revision: String,
    pub subject: String,
    pub scope: Vec<String>,
    pub outcome: Option<String>,
    /// The grouping method.
    pub basis: String,
    /// Changes outside the scope that hold delivery, grouped for review.
    pub groups: Vec<ReviewGroup>,
    /// Existing work outside the scope; it stays and needs no decision.
    pub preserved: Vec<String>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct ReviewGroup {
    pub id: String,
    pub paths: Vec<String>,
    pub owners: Vec<ChangeOwner>,
    pub explanation: Option<String>,
    pub resolutions: Vec<Resolution>,
}

/// One way to settle a group.
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Resolution {
    /// The agent removes the run's change and reconciles the candidate again.
    RemoveChange,
    /// The operator settles who owns the paths from the baseline and the
    /// observed edits; existing work is never removed.
    ResolveOwnership,
    /// The user approves the scope expanded to the group, in the chat.
    ExpandScope {
        scope: Vec<String>,
        command: Box<Invocation>,
    },
}

/// Build the review packet for `subject`, or for the candidate of the
/// run's latest scope reconciliation.
pub fn scope_review(
    context: RunContext<'_>,
    grouper: &dyn ChangeGrouper,
    store: Option<&Path>,
    run_id: &str,
    subject: Option<&str>,
) -> Result<ScopeReviewPacket> {
    validate_id(run_id)?;
    if !context.store.exists() {
        return Err("run store does not exist".into());
    }
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?;
    let repo = repository_for_run(context.repositories, &run)?;
    let (subject, changes) = match subject {
        Some(subject) => {
            let subject = repo.tree(subject)?;
            let changes = attribute(repo.as_ref(), &run, &subject, &run.scope)?;
            (subject, changes)
        }
        None => {
            let latest = run
                .scope_reconciliations
                .last()
                .ok_or("name a subject: the run has reconciled no candidate's scope")?;
            (latest.subject.clone(), latest.changes.clone())
        }
    };
    let (preserved, held): (Vec<_>, Vec<_>) = changes
        .into_iter()
        .filter(|change| !in_scope(&change.path, &run.scope))
        .partition(|change| change.owner == ChangeOwner::ExistingWork);
    let paths: Vec<String> = held.iter().map(|change| change.path.clone()).collect();
    let outcome = task::outcome(&run);
    let grouped = if paths.is_empty() {
        Vec::new()
    } else {
        grouper.group(&GroupingRequest {
            outcome,
            scope: &run.scope,
            paths: &paths,
        })?
    };
    let mut covered: Vec<&String> = grouped.iter().flat_map(|group| &group.paths).collect();
    covered.sort_unstable();
    if covered.len() != paths.len() || covered.into_iter().ne(paths.iter()) {
        return Err("the grouper did not cover each changed path exactly once".into());
    }
    let revision = run.revision.to_string();
    let mut groups = Vec::new();
    for (index, group) in grouped.into_iter().enumerate() {
        let owners: BTreeSet<ChangeOwner> = held
            .iter()
            .filter(|change| group.paths.contains(&change.path))
            .map(|change| change.owner)
            .collect();
        let mut resolutions = Vec::new();
        if owners.contains(&ChangeOwner::Ambiguous) {
            resolutions.push(Resolution::ResolveOwnership);
        } else {
            resolutions.push(Resolution::RemoveChange);
        }
        let scope = normalized_scope(run.scope.iter().chain(&group.paths).cloned().collect())?;
        let mut argv = vec!["haydn".to_owned(), "revise-scope".to_owned()];
        if let Some(store) = store {
            argv.extend(["--store".to_owned(), store.display().to_string()]);
        }
        argv.extend(
            [
                "--run",
                &run.id,
                "--revision",
                &revision,
                "--request-id",
                "REQUEST_UUID",
            ]
            .map(str::to_owned),
        );
        for path in &scope {
            argv.extend(["--scope".to_owned(), path.clone()]);
        }
        argv.extend(["--reason".to_owned(), "REASON".to_owned()]);
        resolutions.push(Resolution::ExpandScope {
            scope,
            command: Box::new(Invocation::operator(argv)),
        });
        groups.push(ReviewGroup {
            id: format!("group-{}", index + 1),
            paths: group.paths,
            owners: owners.into_iter().collect(),
            explanation: group.explanation,
            resolutions,
        });
    }
    Ok(ScopeReviewPacket {
        run_id: run.id.clone(),
        revision,
        subject,
        scope: run.scope.clone(),
        outcome: outcome.map(str::to_owned),
        basis: grouper.basis(),
        groups,
        preserved: preserved.into_iter().map(|change| change.path).collect(),
    })
}
