//! Declared-unit inventories a repository's own syntax provider reports
//! through an approved verifier, compared between the run's two trees.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    Result,
    provider_report::{Binding, Provider},
    repository::{Binding as Verifier, Change, RepositoryView, text_sources, validate_path},
    repository_metrics::{BindingDiagnostic, ProposalDiagnostic},
};
use haydn_analysis::{
    reconcile::{self, Inventory, Observer, ObserverSource},
    source::SourceLines,
    syntax_protocol::{Coverage, Span, VERSION},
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
    coverage: Coverage,
    units: Vec<ObservedUnit>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ObservedUnit {
    symbol: Vec<String>,
    span: Span,
}

pub struct Observation<'a> {
    pub attempt: &'a str,
    pub report: Report,
}

impl Report {
    pub fn read(binding: &Binding, stdout: &str) -> Result<Self> {
        let report: Self = serde_json::from_str(stdout)?;
        if report.schema_version != VERSION
            || report.schema_version != binding.schema_version
            || report.provider != binding.provider
        {
            return Err(
                "syntax protocol, provider identity or configuration differs from the recorded specification"
                    .into(),
            );
        }
        let mut paths = BTreeSet::new();
        for file in &report.files {
            validate_path(&file.path)?;
            if !paths.insert(&file.path) {
                return Err("duplicate syntax report file".into());
            }
            if file.coverage == Coverage::Absent
                || (file.coverage != Coverage::Parsed && !file.units.is_empty())
            {
                return Err("syntax report lists units outside parsed coverage".into());
            }
            if file.units.iter().any(|unit| {
                unit.symbol.is_empty()
                    || unit
                        .symbol
                        .iter()
                        .any(|name| name.is_empty() || name.chars().any(char::is_control))
            }) {
                return Err("invalid syntax report unit symbol".into());
            }
        }
        Ok(report)
    }

    fn file(&self, path: &str) -> Option<&ObservedFile> {
        self.files.iter().find(|file| file.path == path)
    }
}

/// What `structural --run` adds: the run's admitted repository syntax
/// receipts and their reconciliation with the bundled unit extraction.
#[derive(Serialize, JsonSchema)]
pub struct Evidence {
    pub selection: Selection,
    pub files: Vec<FileEvidence>,
    pub reconciliation: Vec<FileReconciliation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundled_units_diagnostic: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Selection {
    pub run_id: String,
    pub revision: String,
    pub policy_tree: String,
    pub bindings: Vec<BindingDiagnostic>,
    pub proposals: Vec<ProposalDiagnostic>,
}

/// One changed file as one admitted syntax verifier reported it.
#[derive(Serialize, JsonSchema)]
pub struct FileEvidence {
    pub path: String,
    pub verifier: String,
    pub source: ObserverSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal_source: Option<String>,
    pub provider: Provider,
    pub before_attempt_id: String,
    pub after_attempt_id: String,
    /// `None` when the receipt does not report a file present on that tree.
    pub before_coverage: Option<Coverage>,
    pub after_coverage: Option<Coverage>,
    pub comparable: bool,
    pub units: Vec<UnitDifference>,
}

#[derive(Serialize, JsonSchema)]
pub struct UnitDifference {
    pub symbol: Vec<String>,
    pub change: UnitChange,
    pub before: Vec<Span>,
    pub after: Vec<Span>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnitChange {
    Added,
    Removed,
    Changed,
    Ambiguous,
}

#[derive(Serialize, JsonSchema)]
pub struct FileReconciliation {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<reconcile::SideReconciliation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<reconcile::SideReconciliation>,
}

pub fn compare(
    repository: &dyn RepositoryView,
    trees: (&str, &str),
    changes: &[Change],
    binding: &Verifier,
    source: ObserverSource,
    before: &Observation<'_>,
    after: &Observation<'_>,
) -> Result<Vec<FileEvidence>> {
    let paths: Vec<_> = changes
        .iter()
        .filter(|change| binding.covers_path(&change.path))
        .collect();
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let sources = |tree, absence| {
        let paths: Vec<_> = paths
            .iter()
            .filter(|change| change.status != absence)
            .map(|change| change.path.as_str())
            .collect();
        Ok::<_, Box<dyn std::error::Error>>(
            text_sources(repository, tree, &paths)?
                .into_iter()
                .collect::<BTreeMap<_, _>>(),
        )
    };
    let before_sources = sources(trees.0, "A")?;
    let after_sources = sources(trees.1, "D")?;
    let mut result = Vec::new();
    for change in paths {
        let path = change.path.as_str();
        let old = side(
            &before.report,
            path,
            change.status == "A",
            before_sources.get(path).and_then(Option::as_deref),
        )?;
        let new = side(
            &after.report,
            path,
            change.status == "D",
            after_sources.get(path).and_then(Option::as_deref),
        )?;
        if old.0.is_none() && new.0.is_none() {
            continue;
        }
        let comparable = [old.0, new.0]
            .into_iter()
            .all(|coverage| coverage.is_some_and(Coverage::comparable));
        let units = if comparable {
            differences(
                old.1,
                new.1,
                before_sources.get(path).and_then(Option::as_deref),
                after_sources.get(path).and_then(Option::as_deref),
            )
        } else {
            Vec::new()
        };
        result.push(FileEvidence {
            path: path.to_owned(),
            verifier: binding.id.clone(),
            source,
            proposal_source: None,
            provider: before.report.provider.clone(),
            before_attempt_id: before.attempt.to_owned(),
            after_attempt_id: after.attempt.to_owned(),
            before_coverage: old.0,
            after_coverage: new.0,
            comparable,
            units,
        });
    }
    Ok(result)
}

fn side<'a>(
    report: &'a Report,
    path: &str,
    absent: bool,
    text: Option<&str>,
) -> Result<(Option<Coverage>, &'a [ObservedUnit])> {
    let file = report.file(path);
    if absent {
        if file.is_some() {
            return Err("syntax report includes a file absent from its recorded Git tree".into());
        }
        return Ok((Some(Coverage::Absent), &[]));
    }
    let Some(file) = file else {
        return Ok((None, &[]));
    };
    let source = SourceLines::from_text(text);
    if file
        .units
        .iter()
        .any(|unit| source.slice(unit.span).is_none())
    {
        return Err("syntax report span is outside the recorded source".into());
    }
    Ok((Some(file.coverage), &file.units))
}

fn differences(
    old: &[ObservedUnit],
    new: &[ObservedUnit],
    old_text: Option<&str>,
    new_text: Option<&str>,
) -> Vec<UnitDifference> {
    let group = |units: &[ObservedUnit]| {
        let mut grouped = BTreeMap::<Vec<String>, Vec<Span>>::new();
        for unit in units {
            grouped
                .entry(unit.symbol.clone())
                .or_default()
                .push(unit.span);
        }
        grouped
    };
    let old = group(old);
    let new = group(new);
    fn slice<'a>(text: Option<&'a str>, span: &Span) -> Option<&'a str> {
        text.and_then(|text| text.get(span.start_byte..span.end_byte))
    }
    let symbols: BTreeSet<_> = old.keys().chain(new.keys()).collect();
    symbols
        .into_iter()
        .filter_map(|symbol| {
            let before = old.get(symbol).cloned().unwrap_or_default();
            let after = new.get(symbol).cloned().unwrap_or_default();
            let change = match (before.as_slice(), after.as_slice()) {
                ([], [_]) => UnitChange::Added,
                ([_], []) => UnitChange::Removed,
                ([left], [right]) if slice(old_text, left) == slice(new_text, right) => {
                    return None;
                }
                ([_], [_]) => UnitChange::Changed,
                _ => UnitChange::Ambiguous,
            };
            Some(UnitDifference {
                symbol: symbol.clone(),
                change,
                before,
                after,
            })
        })
        .collect()
}

impl Observation<'_> {
    /// The receipt's inventory of `path` for reconciliation.
    pub fn inventory(&self, verifier: &Verifier, source: ObserverSource, path: &str) -> Inventory {
        let file = self.report.file(path);
        Inventory {
            observer: Observer {
                source,
                name: self.report.provider.name.clone(),
                version: self.report.provider.version.clone(),
                method: self.report.provider.method.clone(),
                verifier: Some(verifier.id.clone()),
            },
            coverage: file.map(|file| file.coverage),
            units: file
                .into_iter()
                .flat_map(|file| &file.units)
                .map(|unit| (unit.symbol.clone(), unit.span))
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding() -> Binding {
        Binding {
            schema_version: VERSION,
            provider: Provider {
                name: "repo-units".to_owned(),
                version: "1".to_owned(),
                method: "declared".to_owned(),
                configuration: "default".to_owned(),
            },
            verifier_inputs: vec!["tools/units.py".to_owned()],
        }
    }

    fn report(files: &str) -> String {
        format!(
            r#"{{"schema_version":1,"provider":{{"name":"repo-units","version":"1","method":"declared","configuration":"default"}},"files":{files}}}"#
        )
    }

    fn unit(symbol: &str, start: usize, end: usize) -> ObservedUnit {
        ObservedUnit {
            symbol: vec![symbol.to_owned()],
            span: Span {
                start_byte: start,
                end_byte: end,
                start_line: 1,
                end_line: 1,
            },
        }
    }

    #[test]
    fn admission_requires_the_pinned_identity_and_parsed_units() {
        let span = r#"{"start_byte":0,"end_byte":3,"start_line":1,"end_line":1}"#;
        let parsed = format!(
            r#"[{{"path":"a.py","coverage":"parsed","units":[{{"symbol":["f"],"span":{span}}}]}}]"#
        );
        assert!(Report::read(&binding(), &report(&parsed)).is_ok());
        let mut other = binding();
        other.provider.configuration = "strict".to_owned();
        assert!(Report::read(&other, &report(&parsed)).is_err());
        for invalid in [
            format!(
                r#"[{{"path":"a.py","coverage":"syntax_error","units":[{{"symbol":["f"],"span":{span}}}]}}]"#
            ),
            r#"[{"path":"a.py","coverage":"absent","units":[]}]"#.to_owned(),
            r#"[{"path":"../a.py","coverage":"parsed","units":[]}]"#.to_owned(),
            format!(
                r#"[{{"path":"a.py","coverage":"parsed","units":[{{"symbol":[],"span":{span}}}]}}]"#
            ),
            r#"[{"path":"a.py","coverage":"parsed","units":[]},{"path":"a.py","coverage":"parsed","units":[]}]"#
                .to_owned(),
        ] {
            assert!(
                Report::read(&binding(), &report(&invalid)).is_err(),
                "{invalid}"
            );
        }
        let newer = report("[]").replacen(r#""schema_version":1"#, r#""schema_version":2"#, 1);
        assert!(Report::read(&binding(), &newer).is_err());
    }

    #[test]
    fn unit_differences_compare_span_text() {
        let old = "def f(): 1\ndef g(): 2\n";
        let new = "def g(): 3\ndef f(): 1\ndef h(): 4\n";
        let found = differences(
            &[
                unit("f", 0, 10),
                unit("g", 11, 21),
                unit("k", 0, 3),
                unit("k", 4, 6),
            ],
            &[unit("g", 0, 10), unit("f", 11, 21), unit("h", 22, 32)],
            Some(old),
            Some(new),
        );
        let changes: Vec<_> = found
            .iter()
            .map(|item| {
                (
                    item.symbol[0].as_str(),
                    serde_json::to_string(&item.change).unwrap(),
                )
            })
            .collect();
        assert_eq!(
            changes,
            [
                ("g", r#""changed""#.to_owned()),
                ("h", r#""added""#.to_owned()),
                ("k", r#""ambiguous""#.to_owned()),
            ]
        );
    }
}
