//! Declared-unit facts of a change: the exported surface it adds, removes or
//! changes (`surface`), and existing functions whose normalized shape is
//! close to a new or changed one (`similar`).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Serialize;

use super::Comparison;
use super::ownership::{self, Registry};
use crate::{Result, repository::RepositoryView};
use haydn_analysis::{
    ports::{SnapshotReader, UnitProvider},
    source::{Change, SourceLines},
    syntax_protocol::{Coverage, Dialect, Provider, Source, Span, VERSION},
    unit_protocol::{self as units, FileUnits, Unit, UnitKind},
};

/// Files per provider request: four files at the 64 KiB file limit fill the 256 KiB text budget.
const BATCH: usize = 4;
pub const DEFAULT_THRESHOLD: f64 = 0.8;
pub const DEFAULT_MIN_SIZE: usize = 40;
pub const DEFAULT_MAX_FILES: usize = 1000;
pub const MAX_MATCHES: usize = 10;
const SCORE: &str = "jaccard: shared shingles divided by the union of both units' shingles";

pub(crate) type Extracted = BTreeMap<String, FileUnits>;

/// The `surface` report: exported declarations the change adds, removes or alters.
#[derive(Serialize, JsonSchema)]
pub struct SurfaceReport {
    pub schema_version: u32,
    pub repository: PathBuf,
    pub baseline: String,
    pub candidate: String,
    pub provider: Provider,
    pub git_changes: Vec<Change>,
    /// Coverage of each changed path; changes are listed only where both sides are comparable.
    pub files: Vec<FileCoverage>,
    pub changes: Vec<SurfaceChange>,
    /// The policy's owner registry, resolved on the candidate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registry: Option<Registry>,
    pub diagnostic: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct FileCoverage {
    pub path: String,
    pub dialect: Option<Dialect>,
    pub before: Coverage,
    pub after: Coverage,
}

#[derive(Serialize, JsonSchema)]
pub struct SurfaceChange {
    pub path: String,
    pub symbol: Vec<String>,
    pub kind: UnitKind,
    pub change: SurfaceChangeKind,
    pub before: Option<Declaration>,
    pub after: Option<Declaration>,
    /// Contracts the registry declares this unit owns.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub owners: Vec<String>,
}

#[derive(Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceChangeKind {
    Added,
    Removed,
    SignatureChanged,
    /// A declaration present on both sides became exported.
    Exported,
    /// A declaration present on both sides stopped being exported.
    Unexported,
}

#[derive(Serialize, JsonSchema)]
pub struct Declaration {
    pub signature: String,
    pub exported: bool,
    pub span: Span,
}

pub fn surface(
    provider: &dyn UnitProvider,
    snapshots: &dyn SnapshotReader,
    subject: Comparison<'_>,
) -> SurfaceReport {
    let mut report = SurfaceReport {
        schema_version: VERSION,
        repository: subject.repository.to_owned(),
        baseline: subject.baseline.to_owned(),
        candidate: subject.candidate.to_owned(),
        provider: provider.identity(),
        git_changes: subject.changes.to_vec(),
        files: Vec::new(),
        changes: Vec::new(),
        registry: None,
        diagnostic: None,
    };
    let (before, after) = match sides(provider, snapshots, &subject) {
        Ok(sides) => sides,
        Err(error) => {
            report.diagnostic = Some(error.to_string());
            return report;
        }
    };
    for change in subject.changes {
        let (old, old_units) = side(&before, &change.path);
        let (new, new_units) = side(&after, &change.path);
        report.files.push(FileCoverage {
            path: change.path.clone(),
            dialect: provider.dialect(&change.path),
            before: old,
            after: new,
        });
        if old.comparable() && new.comparable() {
            diff_surface(&change.path, old_units, new_units, &mut report.changes);
        }
    }
    report
}

/// `surface` between two references of one repository.
pub fn surface_references(
    provider: &dyn UnitProvider,
    repository: &dyn RepositoryView,
    baseline: &str,
    candidate: &str,
) -> Result<SurfaceReport> {
    let baseline = repository.tree(baseline)?;
    let candidate = repository.tree(candidate)?;
    let changes = repository.changes(&baseline, &candidate)?;
    let tracked = repository.tracked_files(&candidate)?;
    let mut report = surface(
        provider,
        repository,
        Comparison {
            repository: repository.root(),
            baseline: &baseline,
            candidate: &candidate,
            changes: &changes,
        },
    );
    let registry = ownership::registry(provider, repository, &baseline, &candidate, &tracked);
    for change in &mut report.changes {
        change.owners = registry.owned_by(&change.path, &change.symbol);
    }
    report.registry = Some(registry);
    Ok(report)
}

/// `similar` between two references of one repository, searching the candidate tree.
pub fn similar_references(
    provider: &dyn UnitProvider,
    repository: &dyn RepositoryView,
    baseline: &str,
    candidate: &str,
    settings: &Settings,
) -> Result<SimilarReport> {
    if !(0.0..=1.0).contains(&settings.threshold) || settings.min_size == 0 {
        return Err("threshold must be within 0..=1 and min-size above zero".into());
    }
    let baseline = repository.tree(baseline)?;
    let candidate = repository.tree(candidate)?;
    let changes = repository.changes(&baseline, &candidate)?;
    let tracked = repository.tracked_files(&candidate)?;
    let mut report = similar(
        provider,
        repository,
        Comparison {
            repository: repository.root(),
            baseline: &baseline,
            candidate: &candidate,
            changes: &changes,
        },
        &tracked,
        settings,
    );
    let registry = ownership::registry(provider, repository, &baseline, &candidate, &tracked);
    for subject in &mut report.subjects {
        subject.owners = registry.governing(&subject.unit.path, &subject.unit.symbol);
    }
    report.registry = Some(registry);
    Ok(report)
}

fn sides(
    provider: &dyn UnitProvider,
    snapshots: &dyn SnapshotReader,
    subject: &Comparison<'_>,
) -> Result<(Extracted, Extracted)> {
    let present = |absent: &str| {
        subject
            .changes
            .iter()
            .filter(|change| change.status != absent)
            .map(|change| change.path.as_str())
            .collect::<Vec<_>>()
    };
    Ok((
        extract(provider, snapshots, subject.baseline, &present("A"))?,
        extract(provider, snapshots, subject.candidate, &present("D"))?,
    ))
}

fn side<'a>(files: &'a Extracted, path: &str) -> (Coverage, &'a [Unit]) {
    files.get(path).map_or((Coverage::Absent, &[]), |file| {
        (file.coverage, file.units.as_slice())
    })
}

fn declaration(unit: &Unit) -> Declaration {
    Declaration {
        signature: unit.signature.clone(),
        exported: unit.exported,
        span: unit.span,
    }
}

fn by_symbol(units: &[Unit]) -> BTreeMap<(&[String], UnitKind), Vec<&Unit>> {
    let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for unit in units {
        groups
            .entry((unit.symbol.as_slice(), unit.kind))
            .or_default()
            .push(unit);
    }
    groups
}

fn diff_surface(path: &str, before: &[Unit], after: &[Unit], changes: &mut Vec<SurfaceChange>) {
    let (before, after) = (by_symbol(before), by_symbol(after));
    let keys: BTreeSet<_> = before.keys().chain(after.keys()).copied().collect();
    for key @ (symbol, kind) in keys {
        let old = before.get(&key).map_or(&[][..], Vec::as_slice);
        let new = after.get(&key).map_or(&[][..], Vec::as_slice);
        let mut push = |change, old: Option<&Unit>, new: Option<&Unit>| {
            changes.push(SurfaceChange {
                path: path.to_owned(),
                symbol: symbol.to_vec(),
                kind,
                change,
                before: old.map(declaration),
                after: new.map(declaration),
                owners: Vec::new(),
            });
        };
        if let ([old], [new]) = (old, new) {
            let change = match (old.exported, new.exported) {
                (false, false) => None,
                (true, false) => Some(SurfaceChangeKind::Unexported),
                (false, true) => Some(SurfaceChangeKind::Exported),
                (true, true) => {
                    (old.signature != new.signature).then_some(SurfaceChangeKind::SignatureChanged)
                }
            };
            if let Some(change) = change {
                push(change, Some(old), Some(new));
            }
            continue;
        }
        let mut added: Vec<&Unit> = new.iter().copied().filter(|unit| unit.exported).collect();
        for old in old.iter().filter(|unit| unit.exported) {
            match added.iter().position(|new| new.signature == old.signature) {
                Some(index) => {
                    added.remove(index);
                }
                None => push(SurfaceChangeKind::Removed, Some(old), None),
            }
        }
        for new in added {
            push(SurfaceChangeKind::Added, None, Some(new));
        }
    }
}

/// The `similar` report: for each new or changed function, the functions of
/// the candidate tree whose normalized shape scores at or above the threshold.
#[derive(Serialize, JsonSchema)]
pub struct SimilarReport {
    pub schema_version: u32,
    pub repository: PathBuf,
    pub baseline: String,
    pub candidate: String,
    pub provider: Provider,
    pub method: SimilarityMethod,
    pub scope: SearchScope,
    pub subjects: Vec<SimilarSubject>,
    /// The policy's owner registry, resolved on the candidate. It locates
    /// owners whether or not the capped search reached them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registry: Option<Registry>,
    pub diagnostic: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct SimilarityMethod {
    pub normalization: &'static str,
    pub shingle: usize,
    pub score: &'static str,
    pub threshold: f64,
    /// Functions with fewer normalized nodes are neither searched nor matched.
    pub min_size: usize,
    pub max_matches: usize,
}

/// What was searched. An empty match list holds only for this scope.
#[derive(Default, Serialize, JsonSchema)]
pub struct SearchScope {
    /// The tree whose files were searched.
    pub tree: String,
    /// Cap on unchanged files searched; changed files are always searched.
    pub max_files: usize,
    /// Tracked files in a supported dialect.
    pub eligible_files: usize,
    /// Eligible unchanged files beyond `max_files`, never read.
    pub omitted_files: usize,
    /// Searched files the provider parsed.
    pub parsed_files: usize,
    /// Searched files without unit evidence, with the reason.
    pub incomplete: Vec<FileGap>,
    /// Functions at or above `min_size` compared against each subject.
    pub compared_units: usize,
    /// New or changed functions below `min_size`.
    pub small_subjects: Vec<UnitRef>,
}

#[derive(Serialize, JsonSchema)]
pub struct FileGap {
    pub path: String,
    pub coverage: Coverage,
}

#[derive(Clone, Serialize, JsonSchema)]
pub struct UnitRef {
    pub path: String,
    pub symbol: Vec<String>,
    pub span: Span,
    pub size: usize,
}

#[derive(Serialize, JsonSchema)]
pub struct SimilarSubject {
    #[serde(flatten)]
    pub unit: UnitRef,
    pub change: SubjectChange,
    pub matches: Vec<SimilarMatch>,
    /// Matches above the threshold beyond `max_matches`.
    pub omitted_matches: usize,
    /// Registered owner contracts whose governed paths cover this unit.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub owners: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SubjectChange {
    Added,
    Changed,
    /// The baseline side of the file has no unit evidence.
    Unknown,
}

#[derive(Serialize, JsonSchema)]
pub struct SimilarMatch {
    #[serde(flatten)]
    pub unit: UnitRef,
    pub shared: usize,
    pub union: usize,
    pub score: f64,
    pub placement: Placement,
    /// The matched function's state against the baseline.
    pub baseline: BaselineState,
}

#[derive(Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Placement {
    SameFile,
    SameDirectory,
    Elsewhere,
}

#[derive(Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BaselineState {
    /// The baseline holds the same syntax at the same path and symbol.
    Unchanged,
    Changed,
    Added,
    /// The baseline side of the file has no unit evidence.
    Unknown,
}

pub struct Settings {
    pub threshold: f64,
    pub min_size: usize,
    pub max_files: usize,
}

pub fn similar(
    provider: &dyn UnitProvider,
    snapshots: &dyn SnapshotReader,
    subject: Comparison<'_>,
    tracked: &[String],
    settings: &Settings,
) -> SimilarReport {
    let mut report = SimilarReport {
        schema_version: VERSION,
        repository: subject.repository.to_owned(),
        baseline: subject.baseline.to_owned(),
        candidate: subject.candidate.to_owned(),
        provider: provider.identity(),
        method: SimilarityMethod {
            normalization: units::NORMALIZATION,
            shingle: units::SHINGLE,
            score: SCORE,
            threshold: settings.threshold,
            min_size: settings.min_size,
            max_matches: MAX_MATCHES,
        },
        scope: SearchScope {
            tree: subject.candidate.to_owned(),
            max_files: settings.max_files,
            ..SearchScope::default()
        },
        subjects: Vec::new(),
        registry: None,
        diagnostic: None,
    };
    if let Err(error) = search(
        provider,
        snapshots,
        &subject,
        tracked,
        settings,
        &mut report,
    ) {
        report.scope = SearchScope {
            tree: subject.candidate.to_owned(),
            max_files: settings.max_files,
            ..SearchScope::default()
        };
        report.subjects.clear();
        report.diagnostic = Some(error.to_string());
    }
    report
}

struct Indexed<'a> {
    path: &'a str,
    grammar: &'a str,
    unit: &'a Unit,
}

fn search(
    provider: &dyn UnitProvider,
    snapshots: &dyn SnapshotReader,
    subject: &Comparison<'_>,
    tracked: &[String],
    settings: &Settings,
    report: &mut SimilarReport,
) -> Result<()> {
    let (before, mut after) = sides(provider, snapshots, subject)?;
    let changed: BTreeSet<&str> = subject
        .changes
        .iter()
        .map(|change| change.path.as_str())
        .collect();
    let unchanged: Vec<&str> = tracked
        .iter()
        .map(String::as_str)
        .filter(|path| !changed.contains(path) && provider.dialect(path).is_some())
        .collect();
    let searched = &unchanged[..unchanged.len().min(settings.max_files)];
    after.extend(extract(provider, snapshots, subject.candidate, searched)?);
    let scope = &mut report.scope;
    scope.eligible_files = unchanged.len()
        + subject
            .changes
            .iter()
            .filter(|change| change.status != "D" && provider.dialect(&change.path).is_some())
            .count();
    scope.omitted_files = unchanged.len() - searched.len();
    let mut index = Vec::new();
    for file in after.values().filter(|file| file.dialect.is_some()) {
        match (file.coverage, &file.grammar) {
            (Coverage::Parsed, Some(grammar)) => {
                scope.parsed_files += 1;
                index.extend(
                    file.units
                        .iter()
                        .filter(|unit| {
                            unit.kind == UnitKind::Function && unit.size >= settings.min_size
                        })
                        .map(|unit| Indexed {
                            path: &file.path,
                            grammar: &grammar.package,
                            unit,
                        }),
                );
            }
            (coverage, _) => scope.incomplete.push(FileGap {
                path: file.path.clone(),
                coverage,
            }),
        }
    }
    scope.compared_units = index.len();
    for change in subject.changes.iter().filter(|change| change.status != "D") {
        let Some(file) = after.get(&change.path) else {
            continue;
        };
        let Some(grammar) = file
            .grammar
            .as_ref()
            .filter(|_| file.coverage == Coverage::Parsed)
        else {
            continue;
        };
        for unit in file
            .units
            .iter()
            .filter(|unit| unit.kind == UnitKind::Function)
        {
            let state = baseline_state(&before, &change.path, unit);
            let change = match state {
                BaselineState::Unchanged => continue,
                BaselineState::Changed => SubjectChange::Changed,
                BaselineState::Added => SubjectChange::Added,
                BaselineState::Unknown => SubjectChange::Unknown,
            };
            let reference = unit_ref(&file.path, unit);
            if unit.size < settings.min_size {
                report.scope.small_subjects.push(reference);
                continue;
            }
            let mut matches: Vec<SimilarMatch> = index
                .iter()
                .filter(|other| {
                    other.grammar == grammar.package
                        && !(other.path == file.path
                            && other.unit.span.start_byte == unit.span.start_byte)
                })
                .filter_map(|other| {
                    let (shared, union) = overlap(&unit.shape, &other.unit.shape);
                    let score = shared as f64 / union.max(1) as f64;
                    (score >= settings.threshold).then(|| SimilarMatch {
                        unit: unit_ref(other.path, other.unit),
                        shared,
                        union,
                        score,
                        placement: placement(&file.path, other.path),
                        baseline: if changed.contains(other.path) {
                            baseline_state(&before, other.path, other.unit)
                        } else {
                            BaselineState::Unchanged
                        },
                    })
                })
                .collect();
            matches.sort_by(|left, right| {
                (right.shared * left.union)
                    .cmp(&(left.shared * right.union))
                    .then_with(|| left.unit.path.cmp(&right.unit.path))
                    .then_with(|| left.unit.span.start_byte.cmp(&right.unit.span.start_byte))
            });
            let omitted_matches = matches.len().saturating_sub(MAX_MATCHES);
            matches.truncate(MAX_MATCHES);
            report.subjects.push(SimilarSubject {
                unit: reference,
                change,
                matches,
                omitted_matches,
                owners: Vec::new(),
            });
        }
    }
    Ok(())
}

fn unit_ref(path: &str, unit: &Unit) -> UnitRef {
    UnitRef {
        path: path.to_owned(),
        symbol: unit.symbol.clone(),
        span: unit.span,
        size: unit.size,
    }
}

fn baseline_state(before: &Extracted, path: &str, unit: &Unit) -> BaselineState {
    let (coverage, units) = side(before, path);
    if !coverage.comparable() {
        return BaselineState::Unknown;
    }
    let mut same_symbol = units
        .iter()
        .filter(|old| old.kind == unit.kind && old.symbol == unit.symbol)
        .peekable();
    if same_symbol.peek().is_none() {
        BaselineState::Added
    } else if same_symbol.any(|old| old.digest == unit.digest) {
        BaselineState::Unchanged
    } else {
        BaselineState::Changed
    }
}

/// Shared and total distinct shingles of two sorted shapes.
fn overlap(left: &[u32], right: &[u32]) -> (usize, usize) {
    let (mut i, mut j, mut shared) = (0, 0, 0);
    while i < left.len() && j < right.len() {
        match left[i].cmp(&right[j]) {
            Ordering::Less => i += 1,
            Ordering::Greater => j += 1,
            Ordering::Equal => {
                shared += 1;
                i += 1;
                j += 1;
            }
        }
    }
    (shared, left.len() + right.len() - shared)
}

fn placement(subject: &str, other: &str) -> Placement {
    if subject == other {
        Placement::SameFile
    } else if Path::new(subject).parent() == Path::new(other).parent() {
        Placement::SameDirectory
    } else {
        Placement::Elsewhere
    }
}

pub(crate) fn extract(
    provider: &dyn UnitProvider,
    snapshots: &dyn SnapshotReader,
    tree: &str,
    paths: &[&str],
) -> Result<Extracted> {
    let mut files = Extracted::new();
    let (supported, unsupported): (Vec<&str>, Vec<&str>) = paths
        .iter()
        .partition(|path| provider.dialect(path).is_some());
    for path in unsupported {
        files.insert(
            path.to_owned(),
            FileUnits {
                path: path.to_owned(),
                dialect: None,
                grammar: None,
                coverage: Coverage::GrammarUnavailable,
                units: Vec::new(),
            },
        );
    }
    for batch in supported.chunks(BATCH) {
        let request = units::Request {
            schema_version: VERSION,
            operation: units::Operation::ExtractUnits,
            tree: tree.to_owned(),
            files: snapshots
                .text_sources(tree, batch)?
                .into_iter()
                .map(|(path, text)| units::File {
                    path,
                    source: text.map_or(Source::Unavailable, |text| Source::Text { text }),
                })
                .collect(),
        };
        let response = provider.extract(&request)?;
        validate(provider, &request, &response)?;
        files.extend(
            response
                .files
                .into_iter()
                .map(|file| (file.path.clone(), file)),
        );
    }
    Ok(files)
}

fn validate(
    provider: &dyn UnitProvider,
    request: &units::Request,
    response: &units::Response,
) -> Result<()> {
    let identity = provider.identity();
    if response.schema_version != VERSION
        || response.provider.id != identity.id
        || response.provider.version != identity.version
        || response.provider.method != identity.method
        || response.provider.parser != identity.parser
        || response.tree != request.tree
        || response.files.len() != request.files.len()
    {
        return Err("unit response does not match the request".into());
    }
    for (file, report) in request.files.iter().zip(&response.files) {
        let dialect = provider.dialect(&file.path);
        let coverage = match &file.source {
            Source::Unavailable => report.coverage == Coverage::SourceUnavailable,
            Source::Text { .. } => matches!(
                report.coverage,
                Coverage::Parsed
                    | Coverage::SyntaxError
                    | Coverage::ParseLimit
                    | Coverage::AnalysisLimit
            ),
            Source::Absent => false,
        };
        let lines = SourceLines::new(&file.source);
        let units = report.units.iter().all(|unit| {
            lines.slice(unit.span).is_some() && unit.shape.windows(2).all(|pair| pair[0] < pair[1])
        });
        if report.path != file.path
            || report.dialect != dialect
            || report
                .grammar
                .as_ref()
                .map(|grammar| (grammar.package.as_str(), grammar.version.as_str()))
                != dialect.map(|dialect| provider.grammar(dialect))
            || !coverage
            || (report.coverage != Coverage::Parsed && !report.units.is_empty())
            || !units
        {
            return Err("unit response has an inconsistent file result".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
