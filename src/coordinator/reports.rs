use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::{
    Result,
    analysis::{self, Comparison},
    cases::CaseState,
    dependencies, provider_report,
    repository::{Binding, Change, RepositoryView, verifiers_outside_scope},
    repository_metrics as metrics, repository_syntax as syntax,
};
use haydn_analysis::{
    ports::{Providers, UnitProvider},
    reconcile::{Inventory, Observer, ObserverSource, reconcile},
};

use super::{
    Attempt, AttemptState, CASES_PASSED, Run, approved_attempt, in_scope, load_run,
    ports::{RunContext, RunStore},
    receipt::{Outcome, Receipt},
    verifier_input_status,
};

struct ReportPair<'a> {
    binding: &'a Binding,
    before: Option<&'a Attempt>,
    after: Option<&'a Attempt>,
    proposal_source: Option<&'a str>,
}

fn report_proposals<'a>(
    run: &'a Run,
    baseline: &str,
    candidate: &str,
    applicable: fn(&Binding) -> bool,
) -> Vec<ReportPair<'a>> {
    let declared: BTreeSet<_> = run
        .bindings
        .iter()
        .map(|binding| binding.id.as_str())
        .collect();
    let mut selected = BTreeMap::<&str, (Option<&Attempt>, Option<&Attempt>)>::new();
    for attempt in run.attempts.iter().rev().filter(|attempt| {
        attempt.disposition != AttemptState::Retired
            && attempt.input.is_none()
            && !declared.contains(attempt.binding.id.as_str())
            && (attempt.subject == baseline || attempt.subject == candidate)
    }) {
        let (before, after) = selected.entry(&attempt.binding.id).or_default();
        if attempt.subject == baseline {
            before.get_or_insert(attempt);
        }
        if attempt.subject == candidate {
            after.get_or_insert(attempt);
        }
    }
    selected
        .into_values()
        .filter_map(|(before, after)| {
            let producer = after
                .filter(|attempt| applicable(&attempt.binding))
                .or_else(|| before.filter(|attempt| applicable(&attempt.binding)))?;
            Some(ReportPair {
                binding: &producer.binding,
                before,
                after,
                proposal_source: Some(&producer.source),
            })
        })
        .collect()
}

impl<'a> ReportPair<'a> {
    fn receipts(&self, kind: &str) -> Result<(&'a Attempt, &'a Attempt)> {
        let before = self
            .before
            .ok_or_else(|| format!("baseline {kind} receipt missing"))?;
        let after = self
            .after
            .ok_or_else(|| format!("candidate {kind} receipt missing"))?;
        if self.proposal_source.is_some()
            && (before.binding != after.binding || before.source != after.source)
        {
            return Err(format!("{kind} proposal differs between snapshots").into());
        }
        if before.runner.is_none() || before.runner != after.runner {
            return Err(
                format!("{kind} receipts use different or unavailable runner identities").into(),
            );
        }
        Ok((before, after))
    }
}

pub fn repository_metrics(
    store: &dyn RunStore,
    run_id: &str,
    repository: &dyn RepositoryView,
    baseline: &str,
    candidate: &str,
    changes: &[Change],
) -> Result<metrics::Evidence> {
    let run = comparison_run(store, run_id, repository, baseline, changes)?;
    let mut diagnostics = Vec::new();
    let mut proposals = Vec::new();
    let mut supplemental = Vec::new();
    let mut candidates = BTreeMap::<String, Vec<metrics::FileEvidence>>::new();
    let declared: Vec<_> = run
        .bindings
        .iter()
        .filter(|binding| binding.metric_report.is_some())
        .collect();
    let mut pairs: Vec<_> = declared
        .iter()
        .map(|binding| ReportPair {
            binding,
            before: approved_attempt(&run, baseline, binding),
            after: approved_attempt(&run, candidate, binding),
            proposal_source: None,
        })
        .collect();
    pairs.extend(report_proposals(&run, baseline, candidate, |binding| {
        binding.metric_report.is_some()
    }));
    if !pairs.is_empty() {
        let policy_files = repository.tracked_files(&run.policy_tree)?;
        let old_changes = repository.changes(&run.policy_tree, baseline)?;
        let new_changes = repository.changes(&run.policy_tree, candidate)?;
        for pair in pairs {
            let binding = pair.binding;
            if !changes
                .iter()
                .any(|change| binding.covers_path(&change.path))
            {
                continue;
            }
            let result = (|| {
                let profile = binding
                    .metric_report
                    .as_deref()
                    .ok_or("missing metric report")?;
                for changes in [&old_changes, &new_changes] {
                    let (state, _) =
                        verifier_input_status(&profile.verifier_inputs, changes, &policy_files);
                    if state != CASES_PASSED {
                        return Err(state.into());
                    }
                }
                let (old, new) = pair.receipts("metric")?;
                let old = metric_observation(old, profile)?;
                let new = metric_observation(new, profile)?;
                metrics::compare(
                    repository,
                    (baseline, candidate),
                    changes,
                    binding,
                    &old,
                    &new,
                )
            })();
            let status = match result {
                Ok(files) if !files.is_empty() => {
                    let status = metrics::BindingStatus::Observed {
                        paths: files.keys().cloned().collect(),
                    };
                    for (path, mut report) in files {
                        if let Some(source) = pair.proposal_source {
                            report.source = metrics::ReceiptSource::ProposalReceipts;
                            report.proposal_source = Some(source.to_owned());
                            if declared.iter().any(|binding| binding.covers_path(&path)) {
                                supplemental.push(report);
                                continue;
                            }
                        }
                        candidates.entry(path).or_default().push(report);
                    }
                    status
                }
                Ok(_) => metrics::BindingStatus::CoverageUnavailable,
                Err(error) => metrics::BindingStatus::ReceiptUnavailable {
                    reason: error.to_string(),
                },
            };
            let diagnostic = metrics::BindingDiagnostic {
                verifier: binding.id.clone(),
                status,
            };
            if let Some(source) = pair.proposal_source {
                proposals.push(metrics::ProposalDiagnostic {
                    binding: diagnostic,
                    source: source.to_owned(),
                    before_attempt_id: pair.before.map(|attempt| attempt.id.clone()),
                    after_attempt_id: pair.after.map(|attempt| attempt.id.clone()),
                });
            } else {
                diagnostics.push(diagnostic);
            }
        }
    }
    let mut files = BTreeMap::new();
    let mut conflicts = Vec::new();
    for (path, mut observations) in candidates {
        if observations.len() == 1 {
            files.insert(path, observations.remove(0));
        } else {
            conflicts.push(metrics::Conflict { path, observations });
        }
    }
    Ok(metrics::Evidence {
        files,
        selection: metrics::Selection {
            run_id: run.id,
            revision: run.revision.to_string(),
            policy_tree: run.policy_tree,
            bindings: diagnostics,
            proposals,
            supplemental_proposals: supplemental,
            competing_bindings: conflicts,
        },
    })
}

/// The run's admitted repository syntax receipts for the changed paths,
/// reconciled per side with the bundled declared-unit extraction.
pub fn repository_syntax(
    store: &dyn RunStore,
    run_id: &str,
    repository: &dyn RepositoryView,
    units: &dyn UnitProvider,
    baseline: &str,
    candidate: &str,
    changes: &[Change],
) -> Result<syntax::Evidence> {
    let run = comparison_run(store, run_id, repository, baseline, changes)?;
    let mut pairs: Vec<_> = run
        .bindings
        .iter()
        .filter(|binding| binding.syntax_report.is_some())
        .map(|binding| ReportPair {
            binding,
            before: approved_attempt(&run, baseline, binding),
            after: approved_attempt(&run, candidate, binding),
            proposal_source: None,
        })
        .collect();
    pairs.extend(report_proposals(&run, baseline, candidate, |binding| {
        binding.syntax_report.is_some()
    }));
    let mut diagnostics = Vec::new();
    let mut proposals = Vec::new();
    let mut files = Vec::new();
    let mut observations = Vec::new();
    if !pairs.is_empty() {
        let policy_files = repository.tracked_files(&run.policy_tree)?;
        let old_changes = repository.changes(&run.policy_tree, baseline)?;
        let new_changes = repository.changes(&run.policy_tree, candidate)?;
        for pair in pairs {
            let binding = pair.binding;
            if !changes
                .iter()
                .any(|change| binding.covers_path(&change.path))
            {
                continue;
            }
            let source = if pair.proposal_source.is_some() {
                ObserverSource::ProposalReceipt
            } else {
                ObserverSource::RepositoryReceipt
            };
            let result = (|| {
                let profile = binding
                    .syntax_report
                    .as_deref()
                    .ok_or("missing syntax report")?;
                for changes in [&old_changes, &new_changes] {
                    let (state, _) =
                        verifier_input_status(&profile.verifier_inputs, changes, &policy_files);
                    if state != CASES_PASSED {
                        return Err(state.into());
                    }
                }
                let (old, new) = pair.receipts("syntax")?;
                let old = syntax_observation(old, profile)?;
                let new = syntax_observation(new, profile)?;
                let found = syntax::compare(
                    repository,
                    (baseline, candidate),
                    changes,
                    binding,
                    source,
                    &old,
                    &new,
                )?;
                Ok::<_, Box<dyn std::error::Error>>((found, old, new))
            })();
            let status = match result {
                Ok((found, _, _)) if found.is_empty() => {
                    metrics::BindingStatus::CoverageUnavailable
                }
                Ok((mut found, old, new)) => {
                    let status = metrics::BindingStatus::Observed {
                        paths: found.iter().map(|file| file.path.clone()).collect(),
                    };
                    for file in &mut found {
                        file.proposal_source = pair.proposal_source.map(str::to_owned);
                    }
                    files.extend(found);
                    observations.push((binding, source, old, new));
                    status
                }
                Err(error) => metrics::BindingStatus::ReceiptUnavailable {
                    reason: error.to_string(),
                },
            };
            let diagnostic = metrics::BindingDiagnostic {
                verifier: binding.id.clone(),
                status,
            };
            if let Some(source) = pair.proposal_source {
                proposals.push(metrics::ProposalDiagnostic {
                    binding: diagnostic,
                    source: source.to_owned(),
                    before_attempt_id: pair.before.map(|attempt| attempt.id.clone()),
                    after_attempt_id: pair.after.map(|attempt| attempt.id.clone()),
                });
            } else {
                diagnostics.push(diagnostic);
            }
        }
    }
    let admitted: BTreeSet<&str> = files.iter().map(|file| file.path.as_str()).collect();
    let present = |path: &str, absence: &str| {
        !changes
            .iter()
            .any(|change| change.path == path && change.status == absence)
    };
    let bundled = (|| {
        let side = |tree, absence| {
            let paths: Vec<&str> = admitted
                .iter()
                .copied()
                .filter(|path| present(path, absence))
                .collect();
            analysis::units::extract(units, repository, tree, &paths)
        };
        Ok::<_, Box<dyn std::error::Error>>((side(baseline, "A")?, side(candidate, "D")?))
    })();
    let (bundled, bundled_units_diagnostic) = match bundled {
        Ok(found) => (Some(found), None),
        Err(error) => (None, Some(error.to_string())),
    };
    let identity = units.identity();
    let reconciliation = admitted
        .iter()
        .map(|path| {
            let side = |before: bool| {
                if !present(path, if before { "A" } else { "D" }) {
                    return None;
                }
                let mut inventories: Vec<Inventory> = observations
                    .iter()
                    .map(|(binding, source, old, new)| {
                        if before { old } else { new }.inventory(binding, *source, path)
                    })
                    .collect();
                if let Some(bundled) = &bundled {
                    let file = if before { &bundled.0 } else { &bundled.1 }.get(*path);
                    inventories.push(Inventory {
                        observer: Observer {
                            source: ObserverSource::BundledUnits,
                            name: identity.id.clone(),
                            version: identity.version.clone(),
                            method: identity.method.clone(),
                            verifier: None,
                        },
                        coverage: file.map(|file| file.coverage),
                        units: file
                            .into_iter()
                            .flat_map(|file| &file.units)
                            .map(|unit| (unit.symbol.clone(), unit.span))
                            .collect(),
                    });
                }
                Some(reconcile(inventories))
            };
            syntax::FileReconciliation {
                path: (*path).to_owned(),
                before: side(true),
                after: side(false),
            }
        })
        .collect();
    Ok(syntax::Evidence {
        selection: syntax::Selection {
            run_id: run.id,
            revision: run.revision.to_string(),
            policy_tree: run.policy_tree,
            bindings: diagnostics,
            proposals,
        },
        files,
        reconciliation,
        bundled_units_diagnostic,
    })
}

fn syntax_observation<'a>(
    attempt: &'a Attempt,
    binding: &provider_report::Binding,
) -> Result<syntax::Observation<'a>> {
    Ok(syntax::Observation {
        attempt: &attempt.id,
        report: syntax::Report::read(binding, report_stdout(attempt, "syntax")?)?,
    })
}

/// `structural` between two references, plus the run's repository syntax
/// evidence when a run is selected.
pub fn structural_references(
    providers: Providers<'_>,
    units: &dyn UnitProvider,
    repository: &dyn RepositoryView,
    baseline: &str,
    candidate: &str,
    run: Option<(&dyn RunStore, &str)>,
) -> Result<analysis::Report> {
    let mut result = compare_references(providers, repository, baseline, candidate, Metrics::None)?;
    if let (Some((store, run)), analysis::Report::Structural(report)) = (run, &mut result) {
        let changes = report.git_changes.clone();
        report.repository_syntax = Some(repository_syntax(
            store,
            run,
            repository,
            units,
            &report.baseline,
            &report.candidate,
            &changes,
        )?);
    }
    Ok(result)
}

fn metric_observation<'a>(
    attempt: &'a Attempt,
    binding: &provider_report::Binding,
) -> Result<metrics::Observation<'a>> {
    Ok(metrics::Observation {
        attempt: &attempt.id,
        report: metrics::Report::read(binding, report_stdout(attempt, "metric")?)?,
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

/// Where the complexity comparison takes its metrics from.
pub enum Metrics<'a> {
    /// Structure only; no metric provider runs.
    None,
    /// The bundled metric providers.
    Bundled,
    /// The bundled providers plus the repository metrics a run's settled attempts reported.
    Run {
        store: &'a dyn RunStore,
        run: &'a str,
    },
}

/// Compare two references of one repository through the syntax and metric ports.
pub fn compare_references(
    providers: Providers<'_>,
    repository: &dyn RepositoryView,
    baseline: &str,
    candidate: &str,
    metrics: Metrics<'_>,
) -> Result<analysis::Report> {
    let baseline = repository.tree(baseline)?;
    let candidate = repository.tree(candidate)?;
    let changes = repository.changes(&baseline, &candidate)?;
    let evidence = match metrics {
        Metrics::Run { store, run } => Some(repository_metrics(
            store, run, repository, &baseline, &candidate, &changes,
        )?),
        _ => None,
    };
    let subject = Comparison {
        repository: repository.root(),
        baseline: &baseline,
        candidate: &candidate,
        changes: &changes,
    };
    let mut result = analysis::compare(
        providers,
        repository,
        subject,
        !matches!(metrics, Metrics::None),
        evidence.as_ref().map(|evidence| &evidence.files),
    )?;
    if let (Some(evidence), analysis::Report::Complexity(report)) = (evidence, &mut result) {
        report.repository_metric_selection = Some(evidence.selection);
    }
    Ok(result)
}

pub fn dependency_evidence(
    context: RunContext<'_>,
    run_id: &str,
    path: &Path,
    baseline: &str,
    candidate: &str,
    full: bool,
) -> Result<dependencies::Evidence> {
    let repository = context.repositories.open(path)?;
    let baseline = repository.tree(baseline)?;
    let candidate = repository.tree(candidate)?;
    let changes = repository.changes(&baseline, &candidate)?;
    let run = comparison_run(
        context.store,
        run_id,
        repository.as_ref(),
        &baseline,
        &changes,
    )?;
    let mut pairs: Vec<_> = run
        .bindings
        .iter()
        .filter(|binding| binding.dependency_report.is_some())
        .map(|binding| ReportPair {
            binding,
            before: approved_attempt(&run, &baseline, binding),
            after: approved_attempt(&run, &candidate, binding),
            proposal_source: None,
        })
        .collect();
    pairs.extend(report_proposals(&run, &baseline, &candidate, |binding| {
        binding.dependency_report.is_some()
    }));
    let mut reports = Vec::new();
    if !pairs.is_empty() {
        let policy_files = repository.tracked_files(&run.policy_tree)?;
        let before_changes = repository.changes(&run.policy_tree, &baseline)?;
        let after_changes = repository.changes(&run.policy_tree, &candidate)?;
        let outside_scope =
            verifiers_outside_scope(repository.as_ref(), &run.policy_tree, &run.scope)?;
        let cases = dependency_verification_cases(
            &run,
            &outside_scope,
            &baseline,
            &candidate,
            &before_changes,
            &after_changes,
            &policy_files,
        );
        for pair in pairs {
            let binding = pair.binding;
            let profile = binding
                .dependency_report
                .as_deref()
                .ok_or("missing dependency report")?;
            let rules: Vec<_> = run
                .dependency_rules
                .iter()
                .filter(|rule| rule.verifier == binding.id)
                .collect();
            let scoped_changes: Vec<_> = changes
                .iter()
                .filter(|change| binding.covers_path(&change.path))
                .map(|change| Change {
                    path: change.path.clone(),
                    status: change.status.clone(),
                })
                .collect();
            let comparison = (|| -> Result<dependencies::Comparison> {
                for changes in [&before_changes, &after_changes] {
                    let (state, _) =
                        verifier_input_status(&profile.verifier_inputs, changes, &policy_files);
                    if state != CASES_PASSED {
                        return Err(state.into());
                    }
                }
                let (before, after) = pair.receipts("dependency")?;
                let before = dependencies::Report::read(
                    profile,
                    report_stdout(before, "dependency")?,
                    repository.as_ref(),
                    &baseline,
                )?;
                let after = dependencies::Report::read(
                    profile,
                    report_stdout(after, "dependency")?,
                    repository.as_ref(),
                    &candidate,
                )?;
                Ok(dependencies::compare(
                    &before,
                    &after,
                    &scoped_changes,
                    &rules,
                    &cases,
                    full,
                ))
            })();
            reports.push(dependencies::VerifierReport {
                verifier: binding.id.clone(),
                provider: profile.provider.clone(),
                proposal_source: pair.proposal_source.map(str::to_owned),
                before_attempt_id: pair.before.map(|attempt| attempt.id.clone()),
                after_attempt_id: pair.after.map(|attempt| attempt.id.clone()),
                outcome: match comparison {
                    Ok(comparison) => dependencies::ReportOutcome::Compared { comparison },
                    Err(error) => dependencies::ReportOutcome::ReceiptUnavailable {
                        reason: error.to_string(),
                        pending_rules: rules.into_iter().cloned().collect(),
                    },
                },
            });
        }
    }
    let observed = reports
        .iter()
        .any(|report| matches!(report.outcome, dependencies::ReportOutcome::Compared { .. }));
    Ok(dependencies::Evidence {
        schema_version: 1,
        revision: run.revision.to_string(),
        repository: repository.root().to_path_buf(),
        baseline,
        candidate,
        disposition: if observed {
            dependencies::EvidenceDisposition::DependencyEvidenceObserved
        } else {
            dependencies::EvidenceDisposition::DependencyEvidencePending
        },
        reports,
        run_id: run.id,
        policy_tree: run.policy_tree,
    })
}

fn dependency_verification_cases<'a>(
    run: &'a Run,
    outside_scope: &'a [Binding],
    baseline: &str,
    candidate: &str,
    before_changes: &[Change],
    after_changes: &[Change],
    policy_files: &[String],
) -> Vec<dependencies::VerificationCase<'a>> {
    let mut cases = Vec::new();
    let verifiers = run
        .bindings
        .iter()
        .map(|binding| (binding, true))
        .chain(outside_scope.iter().map(|binding| (binding, false)))
        .filter(|(binding, _)| binding.stage == "verify");
    for (verifier, bound_to_run) in verifiers {
        let Some(report) = &verifier.case_report else {
            continue;
        };
        let observation = |subject: &str, changes: &[Change]| {
            if bound_to_run {
                (
                    approved_attempt(run, subject, verifier),
                    verifier_input_status(&report.verifier_inputs, changes, policy_files).0,
                )
            } else {
                (None, "scope_review_required")
            }
        };
        let (before, before_status) = observation(baseline, before_changes);
        let (after, after_status) = observation(candidate, after_changes);
        for (name, inputs) in &report.case_inputs {
            cases.push(dependencies::VerificationCase {
                verifier,
                bound_to_run,
                name,
                inputs,
                configurations: report.case_configurations.get(name).map(Vec::as_slice),
                before: case_execution(before, name, before_status),
                after: case_execution(after, name, after_status),
            });
        }
    }
    cases
}

fn case_execution<'a>(
    attempt: Option<&'a Attempt>,
    name: &str,
    verifier_status: &'static str,
) -> dependencies::CaseExecution<'a> {
    let observation = attempt
        .and_then(exact_receipt)
        .and_then(Receipt::agreeing_case_report)
        .and_then(|report| report.case(name))
        .map(CaseState::as_str);
    dependencies::CaseExecution {
        attempt_id: attempt.map(|attempt| attempt.id.as_str()),
        status: match (verifier_status, attempt, observation) {
            (status, _, _) if status != CASES_PASSED => status,
            (_, None, _) => "current_receipt_required",
            (_, Some(attempt), _) if attempt.disposition != AttemptState::Finished => {
                "attempt_pending"
            }
            (_, _, Some(status)) => status,
            _ => "case_evidence_unavailable",
        },
    }
}
