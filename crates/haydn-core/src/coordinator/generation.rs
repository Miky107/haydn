//! Regeneration evidence (ADR 0044): the receipt of an approved generator run
//! on the exact candidate tree, compared with the candidate's owned outputs.

use std::collections::BTreeMap;
use std::path::Path;

use crate::Result;
use crate::generated::{self, Check, OUTPUT_FILE_LIMIT, Status};
use crate::repository::{Binding, Change, RepositoryProvider, RepositoryView, policy_on_tree};

use super::ports::RunStore;
use super::receipt::Outcome;
use super::receipt::Receipt;
use super::{Attempt, AttemptState, Run, approved_attempt, in_scope, load_run};

/// The regeneration check of a synthesized verifier; `None` for any other
/// verifier.
pub(super) fn regeneration_check(
    repository: &dyn RepositoryView,
    binding: &Binding,
    attempt: Option<&Attempt>,
    subject: &str,
) -> Result<Option<Check>> {
    let Some(regeneration) = binding.regeneration.as_deref() else {
        return Ok(None);
    };
    let mut check = Check {
        verifier: binding.id.clone(),
        subject: subject.to_owned(),
        status: Status::ReceiptMissing,
        attempt_id: attempt.map(|attempt| attempt.id.clone()),
        outputs: Vec::new(),
    };
    let Some(attempt) = attempt else {
        return Ok(Some(check));
    };
    let Some(receipt) = attempt
        .receipt
        .as_ref()
        .filter(|_| attempt.disposition == AttemptState::Finished)
    else {
        check.status = Status::AttemptPending;
        return Ok(Some(check));
    };
    if receipt.outcome != Outcome::CommandSucceeded {
        check.status = Status::CommandUnsuccessful;
        return Ok(Some(check));
    }
    let Some(manifest) = report_stdout(attempt, "regeneration")
        .ok()
        .and_then(|stdout| generated::parse_manifest(stdout).ok())
    else {
        check.status = Status::RegenerationReportUnavailable;
        return Ok(Some(check));
    };
    let mut candidate = BTreeMap::new();
    for entry in repository.entries(subject)? {
        if entry.is_regular()
            && regeneration
                .outputs
                .iter()
                .any(|output| Path::new(&entry.path).starts_with(output))
        {
            let bytes = repository.blob(&entry.object, OUTPUT_FILE_LIMIT).ok();
            if let Some(markers) = &regeneration.regions {
                candidate.extend(match &bytes {
                    Some(bytes) => markers.digests(&entry.path, bytes),
                    None => BTreeMap::new(),
                });
            }
            candidate.insert(entry.path, bytes.map(|bytes| generated::sha256_hex(&bytes)));
        }
    }
    (check.status, check.outputs) = generated::compare(regeneration, &manifest, &candidate);
    Ok(Some(check))
}

/// What `generated` reports: the base policy's declarations, how the change
/// touches them and, with a run, each declaration's regeneration check.
pub fn generated_evidence(
    repositories: &dyn RepositoryProvider,
    run: Option<(&dyn RunStore, &str)>,
    path: &Path,
    base: &str,
    candidate: &str,
) -> Result<generated::Report> {
    let repository = repositories.open(path)?;
    let base = repository.tree(base)?;
    let candidate = repository.tree(candidate)?;
    let changes = repository.changes(&base, &candidate)?;
    let run: Option<Run> = run
        .map(|(store, id)| comparison_run(store, id, repository.as_ref(), &base, &changes))
        .transpose()?;
    let policy_tree = run.as_ref().map_or(&base, |run| &run.policy_tree).clone();
    let policy = policy_on_tree(repository.as_ref(), &policy_tree, &[], &[])?;
    let mut regenerations = Vec::new();
    let mut diagnostics = policy.diagnostics;
    if let Some(run) = &run {
        for declaration in &policy.generated {
            let Some(binding) = run
                .bindings
                .iter()
                .find(|binding| binding.id == declaration.verifier_id())
            else {
                diagnostics.push(format!(
                    "{} is outside the selected run scope",
                    declaration.verifier_id()
                ));
                continue;
            };
            let attempt = approved_attempt(run, &candidate, binding);
            regenerations.extend(regeneration_check(
                repository.as_ref(),
                binding,
                attempt,
                &candidate,
            )?);
        }
    }
    let classification = generated::classify_trees(
        repository.as_ref(),
        &policy.generated,
        &base,
        &candidate,
        &changes,
    )?;
    Ok(generated::Report {
        schema_version: 1,
        repository: repository.root().to_path_buf(),
        classification,
        base,
        candidate,
        policy_tree,
        run_id: run.map(|run| run.id),
        declarations: policy.generated,
        regenerations,
        diagnostics,
    })
}

pub(super) fn report_stdout<'a>(attempt: &'a Attempt, kind: &str) -> Result<&'a str> {
    let exit = exact_receipt(attempt)
        .filter(|receipt| receipt.outcome == Outcome::CommandSucceeded)
        .and_then(Receipt::exit)
        .filter(|exit| exit.exit_code == 0)
        .ok_or_else(|| format!("{kind} attempt has no successful exact receipt"))?;
    Ok(exit
        .stdout
        .as_ref()
        .filter(|stdout| !stdout.truncated)
        .map(|stdout| stdout.text.as_str())
        .ok_or_else(|| format!("{kind} receipt stdout is unavailable or truncated"))?)
}

fn exact_receipt(attempt: &Attempt) -> Option<&Receipt> {
    attempt.receipt.as_ref().filter(|receipt| {
        attempt.disposition == AttemptState::Finished
            && receipt.attempt_id == attempt.id
            && receipt.subject == attempt.subject
            && receipt.exit().is_some_and(|exit| {
                exit.argv == attempt.binding.argv && exit.runner == attempt.runner
            })
    })
}

pub(super) fn comparison_run(
    store: &dyn RunStore,
    run_id: &str,
    repository: &dyn RepositoryView,
    baseline: &str,
    changes: &[Change],
) -> Result<Run> {
    let connection = store.read()?;
    let run = load_run(connection.as_ref(), run_id)?.ok_or("selected run does not exist")?;
    if run.repository != repository.root() || run.baseline != baseline {
        return Err("selected run does not match the repository and baseline tree".into());
    }
    if changes
        .iter()
        .any(|change| !in_scope(&change.path, &run.scope))
    {
        return Err("comparison changes paths outside the selected run scope".into());
    }
    Ok(run)
}
