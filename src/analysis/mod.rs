mod complexity;
pub mod definitions;
pub mod ownership;
pub mod ports;
pub mod reconcile;
pub mod symbols;
pub mod units;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Serialize;

use crate::repository_metrics::{FileEvidence, Selection};
use crate::{
    Result,
    source::{Change, SourceLines},
    syntax_protocol::{
        Call, Coverage, Fact, FilePair, Operation, Request, Response, Source, Span, VERSION,
    },
};
pub use complexity::{Delta, Inspected, delta};
use ports::{Providers, SnapshotReader, SyntaxProvider};

pub struct Comparison<'a> {
    pub repository: &'a Path,
    pub baseline: &'a str,
    pub candidate: &'a str,
    pub changes: &'a [Change],
}

/// The `structural` report: Git changes and the syntax provider's facts.
#[derive(Serialize, JsonSchema)]
pub struct StructuralReport {
    pub schema_version: u32,
    pub repository: PathBuf,
    pub baseline: String,
    pub candidate: String,
    pub git_changes: Vec<Change>,
    pub structural: Option<Response>,
    pub diagnostic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_syntax: Option<crate::repository_syntax::Evidence>,
}

/// The `complexity` report: the structural report plus metric evidence.
#[derive(Serialize, JsonSchema)]
pub struct ComplexityReport {
    #[serde(flatten)]
    pub structural: StructuralReport,
    pub complexity: Option<complexity::Report>,
    pub complexity_diagnostic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_metric_selection: Option<Selection>,
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum Report {
    Structural(Box<StructuralReport>),
    Complexity(Box<ComplexityReport>),
}

pub fn compare(
    providers: Providers<'_>,
    snapshots: &dyn SnapshotReader,
    subject: Comparison<'_>,
    measure_complexity: bool,
    repository_metrics: Option<&BTreeMap<String, FileEvidence>>,
) -> Result<Report> {
    let Comparison {
        repository,
        baseline,
        candidate,
        changes,
    } = subject;
    let result = (|| {
        let request = source_request(providers.syntax, snapshots, baseline, candidate, changes)?;
        let report = providers.syntax.compare(&request)?;
        validate(providers.syntax, &request, &report)?;
        let scores = measure_complexity
            .then(|| complexity::measure(providers.metrics, request, &report, repository_metrics));
        Ok::<_, Box<dyn std::error::Error>>((report, scores))
    })();
    let (report, scores, diagnostic) = match result {
        Ok((report, scores)) => (Some(report), scores, None),
        Err(error) => (None, None, Some(error.to_string())),
    };
    let structural = StructuralReport {
        schema_version: VERSION,
        repository: repository.to_owned(),
        baseline: baseline.to_owned(),
        candidate: candidate.to_owned(),
        git_changes: changes.to_vec(),
        structural: report,
        diagnostic,
        repository_syntax: None,
    };
    if !measure_complexity {
        return Ok(Report::Structural(Box::new(structural)));
    }
    let (scores, diagnostic) = match scores {
        Some(Ok(scores)) => (Some(scores), None),
        Some(Err(error)) => (None, Some(error.to_string())),
        None if repository_metrics.is_some_and(|files| !files.is_empty()) => (
            Some(complexity::repository_only(
                baseline,
                candidate,
                changes,
                repository_metrics.ok_or("missing repository metric evidence")?,
            )),
            None,
        ),
        None => (
            None,
            Some("syntax evidence for metric attribution is unavailable".to_owned()),
        ),
    };
    Ok(Report::Complexity(Box::new(ComplexityReport {
        structural,
        complexity: scores,
        complexity_diagnostic: diagnostic,
        repository_metric_selection: None,
    })))
}

fn source_request(
    syntax: &dyn SyntaxProvider,
    repo: &dyn SnapshotReader,
    baseline: &str,
    candidate: &str,
    changes: &[Change],
) -> Result<Request> {
    let paths = |excluded_status| {
        changes
            .iter()
            .filter(|change| {
                change.status != excluded_status && syntax.dialect(&change.path).is_some()
            })
            .map(|change| change.path.as_str())
            .collect::<Vec<_>>()
    };
    let mut before: BTreeMap<_, _> = repo
        .text_sources(baseline, &paths("A"))?
        .into_iter()
        .collect();
    let mut after: BTreeMap<_, _> = repo
        .text_sources(candidate, &paths("D"))?
        .into_iter()
        .collect();
    let source = |change: &Change, state, side: &mut BTreeMap<String, Option<String>>| {
        if change.status == state {
            Source::Absent
        } else {
            side.remove(&change.path)
                .flatten()
                .map_or(Source::Unavailable, |text| Source::Text { text })
        }
    };
    Ok(Request {
        schema_version: VERSION,
        operation: Operation::CompareSyntax,
        baseline: baseline.to_owned(),
        candidate: candidate.to_owned(),
        files: changes
            .iter()
            .map(|change| FilePair {
                path: change.path.clone(),
                before: source(change, "A", &mut before),
                after: source(change, "D", &mut after),
            })
            .collect(),
    })
}

fn validate(syntax: &dyn SyntaxProvider, request: &Request, response: &Response) -> Result<()> {
    let identity = syntax.identity();
    if response.schema_version != VERSION
        || response.provider.id != identity.id
        || response.provider.version != identity.version
        || response.provider.method != identity.method
        || response.provider.parser != identity.parser
        || response.baseline != request.baseline
        || response.candidate != request.candidate
        || response.files.len() != request.files.len()
    {
        return Err("structural response does not match the request".into());
    }
    for (source, report) in request.files.iter().zip(&response.files) {
        let dialect = syntax.dialect(&source.path);
        if report.path != source.path
            || report.dialect != dialect
            || report
                .grammar
                .as_ref()
                .map(|grammar| (grammar.package.as_str(), grammar.version.as_str()))
                != dialect.map(|dialect| syntax.grammar(dialect))
            || !coverage_matches(&source.before, report.before, dialect.is_some())
            || !coverage_matches(&source.after, report.after, dialect.is_some())
            || ((!report.before.comparable() || !report.after.comparable())
                && !report.facts.is_empty())
        {
            return Err("structural response has an inconsistent file result".into());
        }
        let before = SourceLines::new(&source.before);
        let after = SourceLines::new(&source.after);
        for fact in &report.facts {
            if !fact_locations_match(fact, &before, &after) {
                return Err("structural response refers to a location outside its source".into());
            }
        }
    }
    Ok(())
}

fn coverage_matches(source: &Source, coverage: Coverage, known_dialect: bool) -> bool {
    match source {
        Source::Absent => coverage == Coverage::Absent,
        _ if !known_dialect => coverage == Coverage::GrammarUnavailable,
        Source::Unavailable => coverage == Coverage::SourceUnavailable,
        Source::Text { .. } => matches!(
            coverage,
            Coverage::Parsed
                | Coverage::SyntaxError
                | Coverage::ParseLimit
                | Coverage::AnalysisLimit
        ),
    }
}

fn fact_locations_match(fact: &Fact, before: &SourceLines<'_>, after: &SourceLines<'_>) -> bool {
    match fact {
        Fact::FunctionAdded { function } => valid_span(after, function.span),
        Fact::FunctionRemoved { function } => valid_span(before, function.span),
        Fact::FunctionSyntaxChanged {
            before: old,
            after: new,
        } => valid_span(before, old.span) && valid_span(after, new.span),
        Fact::FunctionCorrespondenceUnresolved {
            before: old,
            after: new,
            ..
        } => {
            old.iter().all(|span| valid_span(before, *span))
                && new.iter().all(|span| valid_span(after, *span))
        }
        Fact::CallAdded { call, .. } => valid_call(after, call),
        Fact::CallRemoved { call, .. } => valid_call(before, call),
        Fact::CallContextChanged {
            before: old,
            after: new,
            ..
        } => valid_call(before, old) && valid_call(after, new),
        Fact::CallCorrespondenceUnresolved {
            before: old,
            after: new,
            ..
        } => {
            old.iter().all(|call| valid_call(before, call))
                && new.iter().all(|call| valid_call(after, call))
        }
    }
}

fn valid_span(source: &SourceLines<'_>, span: Span) -> bool {
    source.slice(span).is_some()
}

fn valid_call(source: &SourceLines<'_>, call: &Call) -> bool {
    source.slice(call.span) == Some(&call.expression)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syntax_protocol::{Dialect, FileReport, Grammar, Provider};

    struct InMemory;

    impl SnapshotReader for InMemory {
        fn text_sources(
            &self,
            tree: &str,
            paths: &[&str],
        ) -> Result<Vec<(String, Option<String>)>> {
            Ok(paths
                .iter()
                .map(|path| ((*path).to_owned(), Some(tree.to_owned())))
                .collect())
        }
    }

    impl SyntaxProvider for InMemory {
        fn identity(&self) -> Provider {
            Provider {
                id: "fixture".into(),
                version: "1".into(),
                method: "fixture".into(),
                parser: "fixture".into(),
            }
        }

        fn dialect(&self, path: &str) -> Option<Dialect> {
            (path == "input.custom").then_some(Dialect::Rust)
        }

        fn grammar(&self, _: Dialect) -> (&'static str, &'static str) {
            ("test-grammar", "1")
        }

        fn compare(&self, request: &Request) -> Result<Response> {
            let [file] = request.files.as_slice() else {
                panic!("expected a single file")
            };
            assert!(matches!(&file.before, Source::Text { text } if text == "old"));
            assert!(matches!(&file.after, Source::Text { text } if text == "new"));
            Ok(Response {
                schema_version: VERSION,
                provider: self.identity(),
                baseline: request.baseline.clone(),
                candidate: request.candidate.clone(),
                files: vec![FileReport {
                    path: file.path.clone(),
                    dialect: self.dialect(&file.path),
                    grammar: Some(Grammar {
                        package: "test-grammar".into(),
                        version: "1".into(),
                        abi_version: 1,
                    }),
                    before: Coverage::Parsed,
                    after: Coverage::Parsed,
                    facts: Vec::new(),
                }],
            })
        }
    }

    #[test]
    fn injected_provider_and_source_run_without_git_or_subprocesses() -> Result<()> {
        let subject = Comparison {
            repository: Path::new("memory"),
            baseline: "old",
            candidate: "new",
            changes: &[Change {
                status: "M".into(),
                path: "input.custom".into(),
            }],
        };
        let report = compare(
            Providers {
                syntax: &InMemory,
                metrics: &[],
            },
            &InMemory,
            subject,
            false,
            None,
        )?;
        let Report::Structural(report) = report else {
            panic!("complexity was not requested");
        };
        let structural = report.structural.expect("the provider responded");
        assert_eq!(structural.provider.id, "fixture");
        assert!(structural.files[0].after == Coverage::Parsed);
        Ok(())
    }
}
