//! Preview a candidate (ADR 0008): evaluate a commit, the staged index, the working tree
//! or a patch against a run's recorded evidence and policy, without running a verifier
//! and without touching the checkout, the index or the object store.

use std::collections::BTreeMap;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::archive::refuse_closed;
use super::ports::{ArtifactStore, RunContext};
use super::response::{CaseDisposition, CaseHandoff};
use super::{
    Attempt, AttemptState, Binding, Change, RepositoryView, Run, in_scope, load_run,
    regeneration_check, repository_for_run, reuse_scoped_cases, validate_id,
    verification_disposition,
};
use crate::Result;
use crate::artifacts::{ArtifactRecord, ArtifactReference, LIMIT, Role, digest};
use crate::repository::Unresolved;
use crate::subject::{Selection, Subject, View};

const VERSION: u32 = 1;

/// What `preview` reports.
#[derive(Serialize, Deserialize, JsonSchema)]
pub struct PreviewReport {
    pub schema_version: u32,
    pub run_id: String,
    /// Derived from the run and the request; repeating the request keeps it.
    pub preview_id: String,
    pub revision: String,
    pub policy_tree: String,
    pub subject: PreviewSubject,
    /// Changed paths the run's scope does not cover.
    pub outside_scope: Vec<String>,
    pub checks: Vec<PreviewCheck>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct PreviewSubject {
    #[serde(flatten)]
    pub view: View,
    /// The tree for a commit, otherwise the manifest identity.
    pub identity: String,
    pub unresolved: Vec<Unresolved>,
    /// The manifest and patch, readable with `artifact show` when stored.
    pub artifacts: Vec<SubjectArtifact>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct SubjectArtifact {
    pub role: Role,
    pub digest: String,
    pub size: u64,
    /// False when the payload exceeds the publication limit or the run is closed.
    pub stored: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PreviewDecision {
    /// A recorded receipt was observed on content identical to the candidate.
    ReceiptApplicable,
    /// No recorded receipt covers the candidate; the verifier must run.
    RunRequired,
    /// Policy requires a new execution; the historical receipt is shown beside it.
    FreshExecutionRequired,
    /// The recorded evidence cannot decide, for example while an attempt is pending or
    /// the candidate differs from a receipt only at unresolved paths.
    Indeterminate,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct PreviewCheck {
    pub verifier: String,
    pub criterion: String,
    pub decision: PreviewDecision,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_subject: Option<String>,
    /// Declared verifier inputs that differ between the policy tree and the candidate.
    pub verifier_inputs: Vec<InputDelta>,
    pub case_handoff: Vec<CaseHandoff>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InputRole {
    VerifierInput,
    CaseInput,
    CaseConfiguration,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct InputDelta {
    pub path: String,
    pub status: String,
    pub role: InputRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case: Option<String>,
    /// The object at the path in the policy tree, when present there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_object: Option<String>,
    /// The object at the path in the candidate, when present there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject_object: Option<String>,
}

/// Evaluate a candidate against a run's evidence and policy; record nothing about the run.
pub fn preview(
    context: RunContext<'_>,
    artifacts: &dyn ArtifactStore,
    run_id: &str,
    request_id: &str,
    selection: Selection,
) -> Result<PreviewReport> {
    validate_id(request_id)?;
    if !context.store.exists() {
        return Err("run store does not exist".into());
    }
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?;
    let closed = refuse_closed(records.as_ref(), run_id).is_err();
    drop(records);
    let repository = repository_for_run(context.repositories, &run)?;
    let patch = match &selection {
        Selection::Patch { bytes, .. } => Some(bytes.clone()),
        _ => None,
    };
    let subject = Subject::resolve(repository.as_ref(), selection)?;
    let repository = repository.as_ref();

    let since = run.existing_work.as_deref().unwrap_or(&run.baseline);
    let outside_scope = if run.scope.is_empty() {
        Vec::new()
    } else {
        subject
            .changes_from(repository, since)?
            .into_iter()
            .map(|change| change.path)
            .filter(|path| !in_scope(path, &run.scope))
            .collect()
    };
    let policy_files = repository.tracked_files(&run.policy_tree)?;
    let changes = subject.changes_from(repository, &run.policy_tree)?;
    let mut differences: BTreeMap<&str, Option<Vec<Change>>> = BTreeMap::new();
    for attempt in run.attempts.iter().filter(|a| a.source == ".haydn.toml") {
        if !differences.contains_key(attempt.subject.as_str()) {
            let difference = subject.changes_from(repository, &attempt.subject).ok();
            differences.insert(&attempt.subject, difference);
        }
    }
    let difference = |attempt: &Attempt| -> Result<Vec<Change>> {
        differences
            .get(attempt.subject.as_str())
            .cloned()
            .flatten()
            .ok_or_else(|| "subject differences unavailable".into())
    };
    let objects = Objects::new(repository, &run.policy_tree, &subject)?;
    let checks = run
        .bindings
        .iter()
        .filter(|binding| binding.stage == "verify")
        .map(|binding| {
            let mut check = decide(
                repository,
                &run,
                binding,
                &difference,
                &changes,
                &policy_files,
            )?;
            check.verifier_inputs = input_deltas(binding, &changes, &objects);
            Ok(check)
        })
        .collect::<Result<_>>()?;

    let mut payloads = Vec::new();
    if let Some(manifest) = &subject.manifest {
        payloads.push((Role::SubjectManifest, serde_json::to_vec_pretty(manifest)?));
    }
    if let Some(bytes) = patch {
        payloads.push((Role::Patch, bytes));
    }
    let preview_id = preview_id(run_id, request_id);
    let subject_artifacts = publish(context, artifacts, run_id, &preview_id, closed, payloads)?;
    Ok(PreviewReport {
        schema_version: VERSION,
        run_id: run.id.clone(),
        preview_id,
        revision: run.revision.to_string(),
        policy_tree: run.policy_tree.clone(),
        subject: PreviewSubject {
            identity: subject.identity().to_owned(),
            unresolved: subject.unresolved().to_vec(),
            view: subject.view,
            artifacts: subject_artifacts,
        },
        outside_scope,
        checks,
    })
}

fn decide(
    repository: &dyn RepositoryView,
    run: &Run,
    binding: &Binding,
    difference: &dyn Fn(&Attempt) -> Result<Vec<Change>>,
    changes: &[Change],
    policy_files: &[String],
) -> Result<PreviewCheck> {
    let candidates: Vec<&Attempt> = run
        .attempts
        .iter()
        .rev()
        .filter(|attempt| {
            attempt.binding == *binding
                && attempt.source == ".haydn.toml"
                && attempt.disposition != AttemptState::Retired
        })
        .collect();
    let check = |decision, status: &str, attempt: Option<&Attempt>, cases| PreviewCheck {
        verifier: binding.id.clone(),
        criterion: binding.criterion.clone(),
        decision,
        status: status.to_owned(),
        attempt_id: attempt.map(|attempt| attempt.id.clone()),
        source_subject: attempt.map(|attempt| attempt.subject.clone()),
        verifier_inputs: Vec::new(),
        case_handoff: cases,
    };
    let exact = candidates
        .iter()
        .find(|attempt| difference(attempt).is_ok_and(|changes| changes.is_empty()));
    if let Some(&attempt) = exact {
        let status = match regeneration_check(repository, binding, Some(attempt), &attempt.subject)?
        {
            Some(check) => check.status.as_str().to_owned(),
            None => verification_disposition(binding, Some(attempt), changes, policy_files)
                .0
                .to_owned(),
        };
        let decision = if attempt.disposition != AttemptState::Finished {
            PreviewDecision::Indeterminate
        } else if binding.fresh_execution {
            PreviewDecision::FreshExecutionRequired
        } else {
            PreviewDecision::ReceiptApplicable
        };
        return Ok(check(decision, &status, Some(attempt), Vec::new()));
    }
    let unresolved_only = candidates.iter().find(|attempt| {
        attempt.disposition == AttemptState::Finished
            && difference(attempt)
                .is_ok_and(|changes| changes.iter().all(|change| change.status == "U"))
    });
    if let Some(&attempt) = unresolved_only {
        return Ok(check(
            PreviewDecision::Indeterminate,
            "subject_unresolved",
            Some(attempt),
            Vec::new(),
        ));
    }
    if binding.fresh_execution {
        return Ok(check(
            PreviewDecision::FreshExecutionRequired,
            "receipt_missing",
            None,
            Vec::new(),
        ));
    }
    let cases = reuse_scoped_cases(run, binding, difference, changes, policy_files);
    let reused = cases
        .iter()
        .any(|case| matches!(case.disposition, CaseDisposition::Reused { .. }));
    let status = if reused {
        "cases_partially_reusable"
    } else {
        "receipt_missing"
    };
    Ok(check(PreviewDecision::RunRequired, status, None, cases))
}

struct Objects {
    policy: BTreeMap<String, String>,
    subject: BTreeMap<String, String>,
}

impl Objects {
    fn new(repository: &dyn RepositoryView, policy_tree: &str, subject: &Subject) -> Result<Self> {
        let tree = |tree: &str| -> Result<BTreeMap<String, String>> {
            Ok(repository
                .entries(tree)?
                .into_iter()
                .map(|entry| (entry.path, entry.object))
                .collect())
        };
        let candidate = match (&subject.tree, &subject.manifest) {
            (Some(subject), _) => tree(subject)?,
            (None, Some(manifest)) => manifest
                .entries
                .iter()
                .map(|entry| (entry.path.clone(), entry.object.clone()))
                .collect(),
            (None, None) => BTreeMap::new(),
        };
        Ok(Self {
            policy: tree(policy_tree)?,
            subject: candidate,
        })
    }
}

fn input_deltas(binding: &Binding, changes: &[Change], objects: &Objects) -> Vec<InputDelta> {
    let mut declared: Vec<(InputRole, Option<&str>, &[String])> = Vec::new();
    if let Some(report) = &binding.case_report {
        declared.push((InputRole::VerifierInput, None, &report.verifier_inputs));
        for (case, paths) in &report.case_inputs {
            declared.push((InputRole::CaseInput, Some(case), paths));
        }
        for (case, paths) in &report.case_configurations {
            declared.push((InputRole::CaseConfiguration, Some(case), paths));
        }
    }
    for report in [
        &binding.metric_report,
        &binding.dependency_report,
        &binding.syntax_report,
    ]
    .into_iter()
    .flatten()
    {
        declared.push((InputRole::VerifierInput, None, &report.verifier_inputs));
    }
    let mut deltas = Vec::new();
    for (role, case, inputs) in declared {
        for change in changes.iter().filter(|change| {
            inputs
                .iter()
                .any(|input| Path::new(&change.path).starts_with(input))
        }) {
            deltas.push(InputDelta {
                path: change.path.clone(),
                status: change.status.clone(),
                role,
                case: case.map(str::to_owned),
                policy_object: objects.policy.get(&change.path).cloned(),
                subject_object: objects.subject.get(&change.path).cloned(),
            });
        }
    }
    deltas
}

fn preview_id(run_id: &str, request_id: &str) -> String {
    let digest = Sha256::digest(format!("{run_id}\0preview\0{request_id}"));
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_custom_bytes(bytes)
        .into_uuid()
        .to_string()
}

fn publish(
    context: RunContext<'_>,
    artifacts: &dyn ArtifactStore,
    run_id: &str,
    preview_id: &str,
    closed: bool,
    payloads: Vec<(Role, Vec<u8>)>,
) -> Result<Vec<SubjectArtifact>> {
    let mut published = Vec::new();
    let storable = !closed && payloads.iter().any(|(_, bytes)| bytes.len() <= LIMIT);
    let tx = if storable {
        let tx = context.store.begin()?;
        refuse_closed(tx.as_ref(), run_id).ok().map(|()| tx)
    } else {
        None
    };
    let published_ms = context.clock.now_ms();
    for (role, bytes) in payloads {
        let digest = digest(&bytes);
        let size = u64::try_from(bytes.len())?;
        let stored = match &tx {
            Some(tx) if bytes.len() <= LIMIT => {
                artifacts.put(&digest, &bytes)?;
                tx.save_artifact(
                    &ArtifactRecord {
                        digest: digest.clone(),
                        size,
                        media_type: media_type(role).to_owned(),
                        producer: "haydn".into(),
                        published_ms,
                    },
                    &ArtifactReference {
                        run_id: run_id.to_owned(),
                        role,
                        attempt_id: None,
                        preview_id: Some(preview_id.to_owned()),
                        digest: digest.clone(),
                    },
                )?;
                true
            }
            _ => false,
        };
        published.push(SubjectArtifact {
            role,
            digest,
            size,
            stored,
        });
    }
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(published)
}

fn media_type(role: Role) -> &'static str {
    match role {
        Role::Patch => "text/x-diff",
        _ => "application/json",
    }
}
