use std::collections::BTreeMap;

use crate::{
    complexity_protocol::{
        Contribution, FileInput, FileOutput, Observation, Request, Response, Scores, Unit, VERSION,
    },
    syntax_protocol::{
        Dialect, Fact, FileReport, Function, Request as SyntaxRequest, Response as SyntaxResponse,
        Source, Span,
    },
};
use serde::Serialize;
use serde_json::{Value, json};

use super::ports::{MetricLocation, MetricProvider};
use crate::{
    Result,
    source::{Change, SourceLines},
};

pub fn measure(
    meters: &[&dyn MetricProvider],
    source: SyntaxRequest,
    syntax: &SyntaxResponse,
    repository: Option<&BTreeMap<String, Value>>,
) -> Result<Value> {
    let mut requests: BTreeMap<usize, Vec<FileInput>> = BTreeMap::new();
    let mut files = BTreeMap::new();
    for (pair, report) in source.files.into_iter().zip(&syntax.files) {
        if let Some(observed) = repository.and_then(|files| files.get(&pair.path)) {
            files.insert(pair.path, observed.clone());
            continue;
        }
        let selected = eligible_dialect(report).and_then(|dialect| {
            meters
                .iter()
                .position(|meter| meter.grammar(dialect).is_some())
                .map(|index| (index, dialect))
                .ok_or("metric_provider_unavailable")
        });
        match selected {
            Ok((index, dialect)) => {
                requests.entry(index).or_default().push(FileInput {
                    path: pair.path,
                    dialect,
                    before: text(pair.before),
                    after: text(pair.after),
                });
            }
            Err(reason) => {
                files.insert(
                    pair.path,
                    json!({
                        "path": report.path, "dialect": report.dialect, "status": reason,
                        "before_syntax": report.before, "after_syntax": report.after, "units": [],
                    }),
                );
            }
        }
    }
    let mut providers = repository_providers(repository);
    providers.extend(
        requests
            .keys()
            .map(|index| json!(meters[*index].identity())),
    );
    let indexed_reports: BTreeMap<_, _> = syntax
        .files
        .iter()
        .map(|report| (report.path.as_str(), report))
        .collect();
    let mut succeeded = 0;
    let mut failure = None;
    for (index, inputs) in requests {
        let meter = meters[index];
        let request = Request {
            schema_version: VERSION,
            baseline: source.baseline.clone(),
            candidate: source.candidate.clone(),
            files: inputs,
        };
        match dispatch(meter, &request) {
            Ok(response) => {
                succeeded += 1;
                for file in response.files {
                    let report = indexed_reports[file.path.as_str()];
                    let view = compare_units(meter, report, &file);
                    files.insert(file.path, view);
                }
            }
            Err(error) => {
                let diagnostic = error.to_string();
                for file in request.files {
                    files.insert(file.path.clone(), json!({
                        "path": file.path, "dialect": file.dialect, "status": "metric_provider_failed",
                        "metric_provider": meter.identity(), "diagnostic": diagnostic, "units": [],
                    }));
                }
                failure = Some(error);
            }
        }
    }
    if succeeded == 0
        && repository.is_none_or(BTreeMap::is_empty)
        && let Some(error) = failure
    {
        return Err(error);
    }
    let files = syntax
        .files
        .iter()
        .map(|report| {
            files
                .remove(&report.path)
                .ok_or("missing metric file result")
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(report(
        &source.baseline,
        &source.candidate,
        providers,
        files,
    ))
}

fn repository_providers(repository: Option<&BTreeMap<String, Value>>) -> Vec<Value> {
    let mut providers = Vec::new();
    for file in repository.into_iter().flat_map(BTreeMap::values) {
        let provider = &file["metric_provider"];
        if !providers.contains(provider) {
            providers.push(provider.clone());
        }
    }
    providers
}

pub fn repository_only(
    baseline: &str,
    candidate: &str,
    changes: &[Change],
    repository: &BTreeMap<String, Value>,
) -> Value {
    let files = changes
        .iter()
        .map(|change| {
            repository.get(&change.path).cloned().unwrap_or_else(|| {
                json!({
                    "path": change.path, "status": "structural_coverage_gap", "units": [],
                })
            })
        })
        .collect();
    report(
        baseline,
        candidate,
        repository_providers(Some(repository)),
        files,
    )
}

fn report(baseline: &str, candidate: &str, providers: Vec<Value>, files: Vec<Value>) -> Value {
    let single = (providers.len() == 1).then(|| &providers[0]);
    json!({
        "schema_version": VERSION,
        "baseline": baseline, "candidate": candidate,
        "provider": single.map(|identity| &identity["provider"]),
        "provider_version": single.map(|identity| &identity["provider_version"]),
        "method": single.map(|identity| &identity["method"]),
        "parser": single.map(|identity| &identity["parser"]),
        "providers": providers, "files": files,
    })
}

pub fn delta(previous: Scores, current: Scores) -> Value {
    json!({
        "cyclomatic": i64::from(current.cyclomatic) - i64::from(previous.cyclomatic),
        "cognitive": i64::from(current.cognitive) - i64::from(previous.cognitive),
    })
}

fn eligible_dialect(report: &FileReport) -> std::result::Result<Dialect, &'static str> {
    let dialect = report.dialect.ok_or("unsupported_dialect")?;
    if !report.before.comparable() || !report.after.comparable() {
        return Err("structural_coverage_gap");
    }
    if report.facts.is_empty() {
        return Err("no_changed_functions");
    }
    Ok(dialect)
}

fn text(source: Source) -> Option<String> {
    match source {
        Source::Text { text } => Some(text),
        _ => None,
    }
}

fn dispatch(meter: &dyn MetricProvider, request: &Request) -> Result<Response> {
    let response = meter.measure(request)?;
    let identity = meter.identity();
    if response.schema_version != VERSION
        || response.baseline != request.baseline
        || response.candidate != request.candidate
        || response.provider != identity.provider
        || response.provider_version != identity.provider_version
        || response.method != identity.method
        || response.parser != identity.parser
        || response.files.len() != request.files.len()
    {
        return Err("complexity response does not match the request and provider identity".into());
    }
    for (input, output) in request.files.iter().zip(&response.files) {
        if output.path != input.path
            || output.dialect != input.dialect
            || meter.grammar(output.dialect) != Some(&output.grammar)
            || !valid_observation(
                meter.location(),
                input.before.as_deref(),
                output.before.as_ref(),
            )
            || !valid_observation(
                meter.location(),
                input.after.as_deref(),
                output.after.as_ref(),
            )
        {
            return Err("complexity response has an inconsistent file observation".into());
        }
    }
    Ok(response)
}

fn valid_observation(
    location: MetricLocation,
    text: Option<&str>,
    observation: Option<&Observation>,
) -> bool {
    match (text, observation) {
        (None, None) | (Some(_), Some(Observation::SyntaxError)) => true,
        (Some(text), Some(Observation::Measured { units })) => {
            let source = SourceLines::from_text(Some(text));
            let last_line = source.line_at(text.len()).unwrap_or(0);
            units.iter().all(|unit| {
                !unit.name.is_empty()
                    && unit.start_line > 0
                    && unit.start_line <= unit.end_line
                    && unit.end_line <= last_line
                    && unit.scores.cyclomatic > 0
                    && valid_evidence(location, unit, &source)
            })
        }
        _ => false,
    }
}

fn valid_evidence(location: MetricLocation, unit: &Unit, source: &SourceLines<'_>) -> bool {
    if location == MetricLocation::Lines {
        return unit.span.is_none() && unit.contributions.is_empty();
    }
    let Some(span) = unit.span else {
        return false;
    };
    span.start_line == unit.start_line
        && span.end_line == unit.end_line
        && source.slice(span).is_some()
        && unit.contributions.iter().all(|item| {
            !item.construct.is_empty()
                && item.increment > 0
                && (span.start_byte..span.end_byte).contains(&item.byte)
                && source.line_at(item.byte) == Some(item.line)
        })
        && unit
            .contributions
            .iter()
            .map(|item| u64::from(item.increment))
            .sum::<u64>()
            == u64::from(unit.scores.cognitive)
}

enum Measurement<'a> {
    Absent,
    SyntaxError,
    Indexed(BTreeMap<(&'a str, usize, usize), Option<&'a Unit>>),
}

impl<'a> Measurement<'a> {
    fn new(observation: Option<&'a Observation>) -> Self {
        match observation {
            None => Self::Absent,
            Some(Observation::SyntaxError) => Self::SyntaxError,
            Some(Observation::Measured { units }) => {
                let mut indexed = BTreeMap::new();
                for unit in units {
                    let (start, end) = unit.span.map_or((unit.start_line, unit.end_line), |span| {
                        (span.start_byte, span.end_byte)
                    });
                    indexed
                        .entry((unit.name.as_str(), start, end))
                        .and_modify(|score| *score = None)
                        .or_insert(Some(unit));
                }
                Self::Indexed(indexed)
            }
        }
    }

    fn status(&self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::SyntaxError => "metric_syntax_error",
            Self::Indexed(_) => "parsed",
        }
    }

    fn score(&self, location: MetricLocation, function: &Function) -> MeasurementView<'a> {
        let measurement = match self {
            Self::Indexed(index) => {
                let name = function.symbol.last().map_or("", String::as_str);
                let (start, end) = match location {
                    MetricLocation::Bytes => (function.span.start_byte, function.span.end_byte),
                    MetricLocation::Lines => (function.span.start_line, function.span.end_line),
                };
                match index.get(&(name, start, end)) {
                    Some(Some(unit)) => Ok(*unit),
                    Some(None) => Err("ambiguous_metric_unit"),
                    None => Err("unmatched_metric_unit"),
                }
            }
            _ => Err(self.status()),
        };
        MeasurementView {
            span: function.span,
            status: measurement.as_ref().err().copied().unwrap_or("measured"),
            scores: measurement.ok().map(|unit| unit.scores),
            contributions: measurement.map_or(&[], |unit| &unit.contributions),
        }
    }
}

#[derive(Serialize)]
struct MeasurementView<'a> {
    span: Span,
    status: &'static str,
    scores: Option<Scores>,
    #[serde(skip_serializing_if = "<[Contribution]>::is_empty")]
    contributions: &'a [Contribution],
}

fn compare_units(meter: &dyn MetricProvider, report: &FileReport, file: &FileOutput) -> Value {
    let location = meter.location();
    let before = Measurement::new(file.before.as_ref());
    let after = Measurement::new(file.after.as_ref());
    let units = report
        .facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::FunctionAdded { function } => Some(json!({
                "symbol": function.symbol, "change": "added",
                "before": null, "after": after.score(location, function), "delta": null,
            })),
            Fact::FunctionRemoved { function } => Some(json!({
                "symbol": function.symbol, "change": "removed",
                "before": before.score(location, function), "after": null, "delta": null,
            })),
            Fact::FunctionSyntaxChanged {
                before: old,
                after: new,
            } => {
                let previous = before.score(location, old);
                let current = after.score(location, new);
                let delta = previous
                    .scores
                    .zip(current.scores)
                    .map(|(previous, current)| delta(previous, current));
                Some(json!({
                    "symbol": new.symbol, "change": "syntax_changed",
                    "before": previous, "after": current, "delta": delta,
                }))
            }
            Fact::FunctionCorrespondenceUnresolved {
                symbol,
                before,
                after,
            } => Some(json!({
                "symbol": symbol, "change": "unresolved_correspondence",
                "before_spans": before, "after_spans": after, "delta": null,
            })),
            _ => None,
        })
        .collect::<Vec<_>>();
    json!({
        "path": file.path, "dialect": file.dialect, "grammar": file.grammar,
        "metric_provider": meter.identity(),
        "status": "inspected", "before_metric": before.status(), "after_metric": after.status(),
        "units": units,
    })
}
