use std::collections::{BTreeMap, BTreeSet};

use crate::analysis::{Delta, Inspected, delta};
use haydn_analysis::{complexity_protocol::Scores, source::SourceLines, syntax_protocol::Span};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    Result,
    provider_report::{Binding, Provider},
    repository::{Binding as Verifier, Change, RepositoryView, validate_path},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    schema_version: u32,
    provider: Provider,
    files: Vec<ObservedFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ObservedFile {
    path: String,
    units: Vec<ObservedUnit>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ObservedUnit {
    symbol: Vec<String>,
    span: Span,
    scores: Scores,
}

pub struct Observation<'a> {
    pub attempt: &'a str,
    pub report: Report,
}

impl Report {
    pub fn read(binding: &Binding, stdout: &str) -> Result<Self> {
        let report: Self = serde_json::from_str(stdout)?;
        if report.schema_version != binding.schema_version || report.provider != binding.provider {
            return Err(
                "metric method, version or configuration differs from the recorded specification"
                    .into(),
            );
        }
        let mut paths = BTreeSet::new();
        for file in &report.files {
            validate_path(&file.path)?;
            if !paths.insert(&file.path) {
                return Err("duplicate metric file".into());
            }
        }
        Ok(report)
    }
}

pub struct Evidence {
    pub files: BTreeMap<String, FileEvidence>,
    pub selection: Selection,
}

/// One changed file measured by a repository's own metric verifier.
#[derive(Clone, Serialize, JsonSchema)]
pub struct FileEvidence {
    pub path: String,
    pub source: ReceiptSource,
    pub status: Inspected,
    pub metric_provider: MetricProvider,
    pub verifier: String,
    pub before_attempt_id: String,
    pub after_attempt_id: String,
    pub units: Vec<RepositoryUnit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal_source: Option<String>,
}

#[derive(Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptSource {
    RepositoryReceipts,
    ProposalReceipts,
}

#[derive(Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct MetricProvider {
    pub provider: String,
    pub provider_version: String,
    pub method: String,
    pub configuration: String,
}

#[derive(Clone, Serialize, JsonSchema)]
pub struct RepositoryUnit {
    pub symbol: Vec<String>,
    pub change: UnitChange,
    pub before: Option<ObservedUnit>,
    pub after: Option<ObservedUnit>,
    pub delta: Option<Delta>,
}

#[derive(Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnitChange {
    Paired,
    Added,
    Removed,
    Unpaired,
}

/// How the run's metric receipts were chosen, and why some were not.
#[derive(Serialize, JsonSchema)]
pub struct Selection {
    pub run_id: String,
    pub revision: String,
    pub policy_tree: String,
    pub bindings: Vec<BindingDiagnostic>,
    pub proposals: Vec<ProposalDiagnostic>,
    pub supplemental_proposals: Vec<FileEvidence>,
    pub competing_bindings: Vec<Conflict>,
}

#[derive(Serialize, JsonSchema)]
pub struct BindingDiagnostic {
    pub verifier: String,
    #[serde(flatten)]
    pub status: BindingStatus,
}

#[derive(Serialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BindingStatus {
    Observed { paths: Vec<String> },
    CoverageUnavailable,
    ReceiptUnavailable { reason: String },
}

#[derive(Serialize, JsonSchema)]
pub struct ProposalDiagnostic {
    #[serde(flatten)]
    pub binding: BindingDiagnostic,
    pub source: String,
    pub before_attempt_id: Option<String>,
    pub after_attempt_id: Option<String>,
}

/// A path more than one declared verifier measured.
#[derive(Serialize, JsonSchema)]
pub struct Conflict {
    pub path: String,
    pub observations: Vec<FileEvidence>,
}

pub fn compare(
    repository: &dyn RepositoryView,
    trees: (&str, &str),
    changes: &[Change],
    binding: &Verifier,
    before: &Observation<'_>,
    after: &Observation<'_>,
) -> Result<BTreeMap<String, FileEvidence>> {
    let index = |report: &Report| {
        report
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| (file.path.clone(), index))
            .collect::<BTreeMap<_, _>>()
    };
    let previous = index(&before.report);
    let current = index(&after.report);
    let paths: Vec<_> = changes
        .iter()
        .filter(|change| {
            binding.covers_path(&change.path)
                && (change.status == "A" || previous.contains_key(&change.path))
                && (change.status == "D" || current.contains_key(&change.path))
        })
        .collect();
    let sources = |side, absence| {
        let paths = paths
            .iter()
            .filter(|change| change.status != absence)
            .map(|change| change.path.as_str())
            .collect::<Vec<_>>();
        Ok::<_, Box<dyn std::error::Error>>(
            repository
                .text_sources(side, &paths)?
                .into_iter()
                .collect::<BTreeMap<_, _>>(),
        )
    };
    if paths.is_empty() {
        return Ok(BTreeMap::new());
    }
    let before_sources = sources(trees.0, "A")?;
    let after_sources = sources(trees.1, "D")?;
    let provider = &before.report.provider;
    let mut result = BTreeMap::new();
    for change in paths {
        let path = &change.path;
        let old = previous.get(path).map(|idx| &before.report.files[*idx]);
        let new = current.get(path).map(|idx| &after.report.files[*idx]);
        let old_text = before_sources.get(path).and_then(Option::as_deref);
        let new_text = after_sources.get(path).and_then(Option::as_deref);
        let old = valid_index(old, old_text, change.status == "A")?;
        let new = valid_index(new, new_text, change.status == "D")?;
        let (Some(old), Some(new)) = (old, new) else {
            continue;
        };
        if old.is_empty() && new.is_empty() {
            continue;
        }
        let symbols: BTreeSet<_> = old.keys().chain(new.keys()).collect();
        let units: Vec<_> = symbols
            .into_iter()
            .filter_map(|symbol| {
                let before = old.get(symbol).copied();
                let after = new.get(symbol).copied();
                let delta = before
                    .zip(after)
                    .map(|(old, new)| delta(old.scores, new.scores));
                if before.zip(after).is_some_and(|(old, new)| {
                    old.scores.cyclomatic == new.scores.cyclomatic
                        && old.scores.cognitive == new.scores.cognitive
                        && old_text
                            .and_then(|text| text.get(old.span.start_byte..old.span.end_byte))
                            == new_text
                                .and_then(|text| text.get(new.span.start_byte..new.span.end_byte))
                }) {
                    return None;
                }
                let change = match (before, after, change.status.as_str()) {
                    (Some(_), Some(_), _) => UnitChange::Paired,
                    (None, Some(_), "A") => UnitChange::Added,
                    (Some(_), None, "D") => UnitChange::Removed,
                    _ => UnitChange::Unpaired,
                };
                Some(RepositoryUnit {
                    symbol: symbol.to_vec(),
                    change,
                    before: before.cloned(),
                    after: after.cloned(),
                    delta,
                })
            })
            .collect();
        result.insert(
            path.clone(),
            FileEvidence {
                path: path.clone(),
                source: ReceiptSource::RepositoryReceipts,
                status: Inspected::Inspected,
                metric_provider: MetricProvider {
                    provider: provider.name.clone(),
                    provider_version: provider.version.clone(),
                    method: provider.method.clone(),
                    configuration: provider.configuration.clone(),
                },
                verifier: binding.id.clone(),
                before_attempt_id: before.attempt.to_owned(),
                after_attempt_id: after.attempt.to_owned(),
                units,
                proposal_source: None,
            },
        );
    }
    Ok(result)
}

fn valid_index<'a>(
    file: Option<&'a ObservedFile>,
    text: Option<&str>,
    absent: bool,
) -> Result<Option<BTreeMap<&'a [String], &'a ObservedUnit>>> {
    if absent {
        if file.is_some() {
            return Err("metric report includes a file absent from its recorded Git tree".into());
        }
        return Ok(Some(BTreeMap::new()));
    }
    let (Some(file), Some(text)) = (file, text) else {
        return Ok(None);
    };
    let source = SourceLines::from_text(Some(text));
    let mut units = BTreeMap::new();
    for unit in &file.units {
        if unit.symbol.is_empty()
            || unit
                .symbol
                .iter()
                .any(|name| name.is_empty() || name.chars().any(char::is_control))
            || unit.scores.cyclomatic == 0
            || source.slice(unit.span).is_none()
            || units.insert(unit.symbol.as_slice(), unit).is_some()
        {
            return Err("invalid or ambiguous function measurement for the recorded source".into());
        }
    }
    Ok(Some(units))
}
