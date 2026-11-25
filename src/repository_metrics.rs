use std::collections::{BTreeMap, BTreeSet};

use crate::{
    analysis::delta, complexity_protocol::Scores, source::SourceLines, syntax_protocol::Span,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ObservedUnit {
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
    pub files: BTreeMap<String, Value>,
    pub selection: Value,
}

pub fn compare(
    repository: &dyn RepositoryView,
    trees: (&str, &str),
    changes: &[Change],
    binding: &Verifier,
    before: &Observation<'_>,
    after: &Observation<'_>,
) -> Result<BTreeMap<String, Value>> {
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
        let units: Vec<_> = symbols.into_iter().filter_map(|symbol| {
            let before = old.get(symbol).copied();
            let after = new.get(symbol).copied();
            let delta = before.zip(after).map(|(old, new)| delta(old.scores, new.scores));
            if before.zip(after).is_some_and(|(old, new)| {
                old.scores.cyclomatic == new.scores.cyclomatic
                    && old.scores.cognitive == new.scores.cognitive
                    && old_text.and_then(|text| text.get(old.span.start_byte..old.span.end_byte))
                        == new_text.and_then(|text| text.get(new.span.start_byte..new.span.end_byte))
            }) {
                return None;
            }
            let change = match (before, after, change.status.as_str()) {
                (Some(_), Some(_), _) => "paired",
                (None, Some(_), "A") => "added",
                (Some(_), None, "D") => "removed",
                _ => "unpaired",
            };
            Some(json!({"symbol": symbol, "change": change, "before": before, "after": after, "delta": delta}))
        }).collect();
        result.insert(path.clone(), json!({
            "path": path, "source": "repository_receipts", "status": "inspected",
            "metric_provider": {"provider": provider.name, "provider_version": provider.version,
                                "method": provider.method, "configuration": provider.configuration},
            "verifier": binding.id, "before_attempt_id": before.attempt, "after_attempt_id": after.attempt,
            "units": units,
        }));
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
