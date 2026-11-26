use std::collections::BTreeMap;

use crate::repository_metrics::{FileEvidence, MetricProvider as RepositoryProvider};
use haydn_analysis::{
    complexity_protocol::{
        Contribution, FileInput, FileOutput, Observation, Request, Response, Scores, Unit, VERSION,
    },
    syntax_protocol::{
        Coverage, Dialect, Fact, FileReport, Function, Request as SyntaxRequest,
        Response as SyntaxResponse, Source, Span,
    },
};
use schemars::JsonSchema;
use serde::Serialize;

use crate::Result;
use haydn_analysis::ports::{MetricIdentity, MetricLocation, MetricProvider};
use haydn_analysis::source::{Change, SourceLines};

/// The complexity section of a `complexity` report.
#[derive(Serialize, JsonSchema)]
pub struct Report {
    pub schema_version: u32,
    pub baseline: String,
    pub candidate: String,
    /// The provider identity when exactly one provider reported, else null.
    pub provider: Option<String>,
    pub provider_version: Option<String>,
    pub method: Option<String>,
    pub parser: Option<String>,
    pub providers: Vec<ProviderIdentity>,
    pub files: Vec<FileMetrics>,
}

#[derive(Clone, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(untagged)]
pub enum ProviderIdentity {
    Bundled(MetricIdentity),
    Repository(RepositoryProvider),
}

/// One changed file's metric evidence, in the order of the syntax report.
#[derive(Serialize, JsonSchema)]
#[serde(untagged)]
pub enum FileMetrics {
    Inspected(InspectedFile),
    Repository(FileEvidence),
    Failed(FailedFile),
    Skipped(SkippedFile),
    Uncovered(UncoveredFile),
}

/// Always empty: no unit was measured.
type NoUnits = [(); 0];

/// A file a bundled provider measured.
#[derive(Serialize, JsonSchema)]
pub struct InspectedFile {
    pub path: String,
    pub dialect: Dialect,
    pub grammar: String,
    pub metric_provider: MetricIdentity,
    pub status: Inspected,
    pub before_metric: MetricCoverage,
    pub after_metric: MetricCoverage,
    pub units: Vec<UnitComparison>,
}

#[derive(Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Inspected {
    Inspected,
}

/// A file whose provider failed; other providers' files remain.
#[derive(Serialize, JsonSchema)]
pub struct FailedFile {
    pub path: String,
    pub dialect: Dialect,
    pub status: ProviderFailed,
    pub metric_provider: MetricIdentity,
    pub diagnostic: String,
    pub units: NoUnits,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProviderFailed {
    MetricProviderFailed,
}

/// A file no provider was asked to measure.
#[derive(Serialize, JsonSchema)]
pub struct SkippedFile {
    pub path: String,
    pub dialect: Option<Dialect>,
    pub status: SkipReason,
    pub before_syntax: Coverage,
    pub after_syntax: Coverage,
    pub units: NoUnits,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    UnsupportedDialect,
    StructuralCoverageGap,
    NoChangedFunctions,
    MetricProviderUnavailable,
}

/// A changed file with neither syntax evidence nor repository metrics.
#[derive(Serialize, JsonSchema)]
pub struct UncoveredFile {
    pub path: String,
    pub status: CoverageGap,
    pub units: NoUnits,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CoverageGap {
    StructuralCoverageGap,
}

#[derive(Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MetricCoverage {
    Absent,
    MetricSyntaxError,
    Parsed,
}

/// One changed function and its measurement on each side; `null` marks a
/// side or delta that does not exist.
#[derive(Serialize, JsonSchema)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum UnitComparison {
    Added {
        symbol: Vec<String>,
        before: (),
        after: MeasurementView,
        delta: (),
    },
    Removed {
        symbol: Vec<String>,
        before: MeasurementView,
        after: (),
        delta: (),
    },
    SyntaxChanged {
        symbol: Vec<String>,
        before: MeasurementView,
        after: MeasurementView,
        delta: Option<Delta>,
    },
    UnresolvedCorrespondence {
        symbol: Vec<String>,
        before_spans: Vec<Span>,
        after_spans: Vec<Span>,
        delta: (),
    },
}

/// Candidate scores minus baseline scores.
#[derive(Clone, Copy, Serialize, JsonSchema)]
pub struct Delta {
    pub cyclomatic: i64,
    pub cognitive: i64,
}

pub fn measure(
    meters: &[&dyn MetricProvider],
    source: SyntaxRequest,
    syntax: &SyntaxResponse,
    repository: Option<&BTreeMap<String, FileEvidence>>,
) -> Result<Report> {
    let mut requests: BTreeMap<usize, Vec<FileInput>> = BTreeMap::new();
    let mut files = BTreeMap::new();
    for (pair, report) in source.files.into_iter().zip(&syntax.files) {
        if let Some(observed) = repository.and_then(|files| files.get(&pair.path)) {
            files.insert(pair.path, FileMetrics::Repository(observed.clone()));
            continue;
        }
        let selected = eligible_dialect(report).and_then(|dialect| {
            meters
                .iter()
                .position(|meter| meter.grammar(dialect).is_some())
                .map(|index| (index, dialect))
                .ok_or(SkipReason::MetricProviderUnavailable)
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
                    FileMetrics::Skipped(SkippedFile {
                        path: report.path.clone(),
                        dialect: report.dialect,
                        status: reason,
                        before_syntax: report.before,
                        after_syntax: report.after,
                        units: [],
                    }),
                );
            }
        }
    }
    let mut providers = repository_providers(repository);
    providers.extend(
        requests
            .keys()
            .map(|index| ProviderIdentity::Bundled(meters[*index].identity())),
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
                    files.insert(file.path, FileMetrics::Inspected(view));
                }
            }
            Err(error) => {
                let diagnostic = error.to_string();
                for file in request.files {
                    files.insert(
                        file.path.clone(),
                        FileMetrics::Failed(FailedFile {
                            path: file.path,
                            dialect: file.dialect,
                            status: ProviderFailed::MetricProviderFailed,
                            metric_provider: meter.identity(),
                            diagnostic: diagnostic.clone(),
                            units: [],
                        }),
                    );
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

fn repository_providers(
    repository: Option<&BTreeMap<String, FileEvidence>>,
) -> Vec<ProviderIdentity> {
    let mut providers = Vec::new();
    for file in repository.into_iter().flat_map(BTreeMap::values) {
        let provider = ProviderIdentity::Repository(file.metric_provider.clone());
        if !providers.contains(&provider) {
            providers.push(provider);
        }
    }
    providers
}

pub fn repository_only(
    baseline: &str,
    candidate: &str,
    changes: &[Change],
    repository: &BTreeMap<String, FileEvidence>,
) -> Report {
    let files = changes
        .iter()
        .map(|change| match repository.get(&change.path) {
            Some(observed) => FileMetrics::Repository(observed.clone()),
            None => FileMetrics::Uncovered(UncoveredFile {
                path: change.path.clone(),
                status: CoverageGap::StructuralCoverageGap,
                units: [],
            }),
        })
        .collect();
    report(
        baseline,
        candidate,
        repository_providers(Some(repository)),
        files,
    )
}

fn report(
    baseline: &str,
    candidate: &str,
    providers: Vec<ProviderIdentity>,
    files: Vec<FileMetrics>,
) -> Report {
    let (provider, provider_version, method, parser) = match providers.as_slice() {
        [ProviderIdentity::Bundled(identity)] => (
            Some(identity.provider),
            Some(identity.provider_version),
            Some(identity.method),
            Some(identity.parser),
        ),
        [ProviderIdentity::Repository(identity)] => (
            Some(identity.provider.as_str()),
            Some(identity.provider_version.as_str()),
            Some(identity.method.as_str()),
            None,
        ),
        _ => (None, None, None, None),
    };
    Report {
        schema_version: VERSION,
        baseline: baseline.to_owned(),
        candidate: candidate.to_owned(),
        provider: provider.map(str::to_owned),
        provider_version: provider_version.map(str::to_owned),
        method: method.map(str::to_owned),
        parser: parser.map(str::to_owned),
        providers,
        files,
    }
}

pub fn delta(previous: Scores, current: Scores) -> Delta {
    Delta {
        cyclomatic: i64::from(current.cyclomatic) - i64::from(previous.cyclomatic),
        cognitive: i64::from(current.cognitive) - i64::from(previous.cognitive),
    }
}

fn eligible_dialect(report: &FileReport) -> std::result::Result<Dialect, SkipReason> {
    let dialect = report.dialect.ok_or(SkipReason::UnsupportedDialect)?;
    if !report.before.comparable() || !report.after.comparable() {
        return Err(SkipReason::StructuralCoverageGap);
    }
    if report.facts.is_empty() {
        return Err(SkipReason::NoChangedFunctions);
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

    fn status(&self) -> MetricCoverage {
        match self {
            Self::Absent => MetricCoverage::Absent,
            Self::SyntaxError => MetricCoverage::MetricSyntaxError,
            Self::Indexed(_) => MetricCoverage::Parsed,
        }
    }

    fn score(&self, location: MetricLocation, function: &Function) -> MeasurementView {
        let measurement = match self {
            Self::Indexed(index) => {
                let name = function.symbol.last().map_or("", String::as_str);
                let (start, end) = match location {
                    MetricLocation::Bytes => (function.span.start_byte, function.span.end_byte),
                    MetricLocation::Lines => (function.span.start_line, function.span.end_line),
                };
                match index.get(&(name, start, end)) {
                    Some(Some(unit)) => Ok(*unit),
                    Some(None) => Err(MeasurementStatus::AmbiguousMetricUnit),
                    None => Err(MeasurementStatus::UnmatchedMetricUnit),
                }
            }
            Self::Absent => Err(MeasurementStatus::Absent),
            Self::SyntaxError => Err(MeasurementStatus::MetricSyntaxError),
        };
        MeasurementView {
            span: function.span,
            status: measurement.err().unwrap_or(MeasurementStatus::Measured),
            scores: measurement.ok().map(|unit| unit.scores),
            contributions: measurement
                .map_or_else(|_| Vec::new(), |unit| unit.contributions.clone()),
        }
    }
}

/// One side's measurement of a changed function.
#[derive(Serialize, JsonSchema)]
pub struct MeasurementView {
    pub span: Span,
    pub status: MeasurementStatus,
    pub scores: Option<Scores>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub contributions: Vec<Contribution>,
}

#[derive(Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MeasurementStatus {
    Measured,
    Absent,
    MetricSyntaxError,
    AmbiguousMetricUnit,
    UnmatchedMetricUnit,
}

fn compare_units(
    meter: &dyn MetricProvider,
    report: &FileReport,
    file: &FileOutput,
) -> InspectedFile {
    let location = meter.location();
    let before = Measurement::new(file.before.as_ref());
    let after = Measurement::new(file.after.as_ref());
    let units = report
        .facts
        .iter()
        .filter_map(|fact| match fact {
            Fact::FunctionAdded { function } => Some(UnitComparison::Added {
                symbol: function.symbol.clone(),
                before: (),
                after: after.score(location, function),
                delta: (),
            }),
            Fact::FunctionRemoved { function } => Some(UnitComparison::Removed {
                symbol: function.symbol.clone(),
                before: before.score(location, function),
                after: (),
                delta: (),
            }),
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
                Some(UnitComparison::SyntaxChanged {
                    symbol: new.symbol.clone(),
                    before: previous,
                    after: current,
                    delta,
                })
            }
            Fact::FunctionCorrespondenceUnresolved {
                symbol,
                before,
                after,
            } => Some(UnitComparison::UnresolvedCorrespondence {
                symbol: symbol.clone(),
                before_spans: before.clone(),
                after_spans: after.clone(),
                delta: (),
            }),
            _ => None,
        })
        .collect();
    InspectedFile {
        path: file.path.clone(),
        dialect: file.dialect,
        grammar: file.grammar.clone(),
        metric_provider: meter.identity(),
        status: Inspected::Inspected,
        before_metric: before.status(),
        after_metric: after.status(),
        units,
    }
}
