//! Design signals: facts about the shape of a change that history and the
//! reports a repository already gates can state, and an agent cannot
//! reproduce reliably by reading. They are findings. A signal blocks
//! nothing by itself; only a size crossing refuses delivery, and only
//! until a decision names the path.
//!
//! Haydn knows no language here: lines are newlines, a module is a
//! directory prefix, a decision count is a metric report's score.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::coupling::{CoChangeMissed, NewCoupling, Scatter, Thresholds};
use crate::reports::metrics;

/// The `[design]` table of the policy: every threshold the signals and the
/// taste judge use. Each has a default; a repository changes the ones it
/// wants.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// Commits of history read for coupling.
    #[serde(default = "Policy::window")]
    pub window: usize,
    /// A commit touching more files than this is a bulk change.
    #[serde(default = "Policy::bulk_commit_files")]
    pub bulk_commit_files: usize,
    /// Commits a pair shares before it is a partner.
    #[serde(default = "Policy::min_support")]
    pub min_support: u32,
    /// Share of a file's commits that also touch the partner.
    #[serde(default = "Policy::min_confidence")]
    pub min_confidence: f64,
    /// Directory components that name a module.
    #[serde(default = "Policy::module_depth")]
    pub module_depth: usize,
    /// A file longer than this many lines needs a recorded decision.
    #[serde(default = "Policy::size_threshold")]
    pub size_threshold: u32,
    /// The share, in percent, by which a file already past the threshold
    /// may grow before it is flagged again.
    #[serde(default = "Policy::size_growth_percent")]
    pub size_growth_percent: u32,
    /// Units whose decision count one change raises before it is a special
    /// case spread across them.
    #[serde(default = "Policy::scattered_units")]
    pub scattered_units: usize,
    /// The metric report score that counts decisions.
    #[serde(default = "Policy::decision_score")]
    pub decision_score: String,
    /// The agreement with the recorded verdicts a judge needs to be
    /// calibrated, from 0 to 1.
    #[serde(default = "Policy::calibration_agreement")]
    pub calibration_agreement: f64,
    /// The fewest corpus entries a calibration needs.
    #[serde(default = "Policy::calibration_min_entries")]
    pub calibration_min_entries: usize,
}

impl Policy {
    fn window() -> usize {
        500
    }
    fn bulk_commit_files() -> usize {
        30
    }
    fn min_support() -> u32 {
        5
    }
    fn min_confidence() -> f64 {
        0.6
    }
    fn module_depth() -> usize {
        1
    }
    fn size_threshold() -> u32 {
        1000
    }
    fn size_growth_percent() -> u32 {
        10
    }
    fn scattered_units() -> usize {
        3
    }
    fn decision_score() -> String {
        "cyclomatic".to_owned()
    }
    fn calibration_agreement() -> f64 {
        0.8
    }
    fn calibration_min_entries() -> usize {
        6
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Values a policy may hold: positive counts and shares in range.
    pub fn validate(&self) -> Result<(), String> {
        if self.window == 0 || self.window > 100_000 {
            return Err("[design] window is 1 to 100000 commits".to_owned());
        }
        if self.bulk_commit_files == 0 {
            return Err("[design] bulk_commit_files is at least 1".to_owned());
        }
        if self.min_support == 0 {
            return Err("[design] min_support is at least 1".to_owned());
        }
        if !(0.0..=1.0).contains(&self.min_confidence) {
            return Err("[design] min_confidence is from 0 to 1".to_owned());
        }
        if self.size_threshold == 0 {
            return Err("[design] size_threshold is at least 1 line".to_owned());
        }
        if self.scattered_units < 2 {
            return Err("[design] scattered_units is at least 2".to_owned());
        }
        if !(0.0..=1.0).contains(&self.calibration_agreement) {
            return Err("[design] calibration_agreement is from 0 to 1".to_owned());
        }
        if self.calibration_min_entries == 0 {
            return Err("[design] calibration_min_entries is at least 1".to_owned());
        }
        if self.decision_score.trim().is_empty() {
            return Err("[design] decision_score names a metric report score".to_owned());
        }
        Ok(())
    }

    pub fn thresholds(&self) -> Thresholds {
        Thresholds {
            window: self.window,
            bulk_files: self.bulk_commit_files,
            min_support: self.min_support,
            // Rounded, so 0.6 stays 600 thousandths.
            min_confidence_milli: (self.min_confidence * 1000.0).round() as u32,
            module_depth: self.module_depth,
        }
    }
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            window: Self::window(),
            bulk_commit_files: Self::bulk_commit_files(),
            min_support: Self::min_support(),
            min_confidence: Self::min_confidence(),
            module_depth: Self::module_depth(),
            size_threshold: Self::size_threshold(),
            size_growth_percent: Self::size_growth_percent(),
            scattered_units: Self::scattered_units(),
            decision_score: Self::decision_score(),
            calibration_agreement: Self::calibration_agreement(),
            calibration_min_entries: Self::calibration_min_entries(),
        }
    }
}

// ------------------------------------------------------------ size

/// A file's line count on the base and on the candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLines {
    pub path: String,
    /// `None` when the file is new.
    pub base: Option<u32>,
    pub candidate: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Crossing {
    /// At or under the threshold on the base, over it on the candidate.
    Crossed,
    /// Over the threshold on the base and grown by more than the policy share.
    Grew,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct SizeCrossing {
    pub path: String,
    pub how: Crossing,
    pub base: Option<u32>,
    pub candidate: u32,
}

impl SizeCrossing {
    /// What delivery says, naming the path and the way out.
    pub fn refusal(&self, policy: &Policy) -> String {
        let was = self
            .base
            .map_or_else(|| "a new file".to_owned(), |lines| format!("{lines} lines"));
        let what = match self.how {
            Crossing::Crossed => format!(
                "{} crosses {} lines ({was} on the base, {} on the candidate)",
                self.path, policy.size_threshold, self.candidate
            ),
            Crossing::Grew => format!(
                "{} grew by more than {}% past {} lines ({was} on the base, {} on the candidate)",
                self.path, policy.size_growth_percent, policy.size_threshold, self.candidate
            ),
        };
        format!(
            "{what}. Split it, or record why it stays whole with `haydn log --kind decision \"{} stays one file\" --because \"REASON\"`",
            self.path
        )
    }
}

/// The files that cross the size threshold, or grow past it by more than
/// the policy share.
pub fn size_crossings(files: &[FileLines], policy: &Policy) -> Vec<SizeCrossing> {
    let threshold = u64::from(policy.size_threshold);
    files
        .iter()
        .filter_map(|file| {
            let candidate = u64::from(file.candidate);
            let how = match file.base {
                Some(base) if u64::from(base) > threshold => {
                    let allowed = u64::from(base) * (100 + u64::from(policy.size_growth_percent));
                    (candidate * 100 > allowed).then_some(Crossing::Grew)
                }
                _ => (candidate > threshold).then_some(Crossing::Crossed),
            }?;
            Some(SizeCrossing {
                path: file.path.clone(),
                how,
                base: file.base,
                candidate: file.candidate,
            })
        })
        .collect()
}

/// Whether `text` names `path`: the path stands whole, not inside a longer
/// one (`a/b.rs` does not name `xa/b.rs` or `a/b.rs.bak`).
pub fn names_path(text: &str, path: &str) -> bool {
    let is_path_char = |c: char| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-');
    text.match_indices(path).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + path.len()..].chars().next();
        let boundary_before = before.is_none_or(|c| !is_path_char(c));
        // A final full stop or comma ends a sentence, not the path.
        let boundary_after = match after {
            None => true,
            Some(c) if !is_path_char(c) => true,
            Some('.') => text[start + path.len() + 1..]
                .chars()
                .next()
                .is_none_or(|next| !is_path_char(next)),
            Some(_) => false,
        };
        boundary_before && boundary_after
    })
}

/// A decision of the run journal, as `haydn log --kind decision` wrote it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub text: String,
    pub because: String,
    pub instead: Option<String>,
}

impl Decision {
    pub fn names(&self, path: &str) -> bool {
        names_path(&self.text, path)
            || names_path(&self.because, path)
            || self
                .instead
                .as_deref()
                .is_some_and(|instead| names_path(instead, path))
    }
}

/// The crossings no recorded decision accounts for.
pub fn unexplained(crossings: &[SizeCrossing], decisions: &[Decision]) -> Vec<SizeCrossing> {
    crossings
        .iter()
        .filter(|crossing| {
            !decisions.iter().any(|decision| {
                !decision.because.trim().is_empty() && decision.names(&crossing.path)
            })
        })
        .cloned()
        .collect()
}

// ------------------------------------------------- scattered conditionals

/// A special case spread across several units: one change raised the
/// decision count of each of them.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct Scattered {
    pub verifier: String,
    pub score: String,
    pub units: Vec<RaisedUnit>,
}

#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct RaisedUnit {
    pub unit: String,
    pub before: f64,
    pub after: f64,
}

impl Scattered {
    pub fn finding(&self) -> String {
        let names: Vec<&str> = self
            .units
            .iter()
            .map(|raised| raised.unit.as_str())
            .collect();
        format!(
            "a special case spread across {} units ({} rose in {}): {}",
            self.units.len(),
            self.score,
            self.verifier,
            names.join(", ")
        )
    }
}

/// The units present in both reports whose `score` rose.
pub fn raised(base: &metrics::Report, candidate: &metrics::Report, score: &str) -> Vec<RaisedUnit> {
    let before = base.scores_named(score);
    candidate
        .scores_named(score)
        .into_iter()
        .filter_map(|(unit, after)| {
            let was = *before.get(&unit)?;
            (after > was).then_some(RaisedUnit {
                unit,
                before: was,
                after,
            })
        })
        .collect()
}

/// The scattered-conditionals signal over one verifier's two reports, when
/// the change raised the decision count in at least `policy.scattered_units`.
pub fn scattered(
    verifier: &str,
    base: &metrics::Report,
    candidate: &metrics::Report,
    policy: &Policy,
) -> Option<Scattered> {
    let units = raised(base, candidate, &policy.decision_score);
    (units.len() >= policy.scattered_units).then(|| Scattered {
        verifier: verifier.to_owned(),
        score: policy.decision_score.clone(),
        units,
    })
}

// ------------------------------------------------------ simplicity delta

/// What one implementation measures, from the reports its tree produced.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Simplicity {
    /// Lines the change rewrites against the base.
    pub lines_changed: u32,
    /// Units the candidate's report measures.
    pub units: u32,
    /// The sum of the decision counts over every unit.
    pub decisions: f64,
    /// The branches the change adds over the base: each unit's rise in
    /// decision count, summed. A smaller number is a plainer change.
    pub special_cases: f64,
}

/// What the report-free arms can still say: lines only.
pub fn simplicity(
    lines_changed: u32,
    base: &metrics::Report,
    candidate: &metrics::Report,
    score: &str,
) -> Simplicity {
    let before = base.scores_named(score);
    let after = candidate.scores_named(score);
    let special_cases = after
        .iter()
        .map(|(unit, now)| (now - before.get(unit).copied().unwrap_or(0.0)).max(0.0))
        .sum();
    Simplicity {
        lines_changed,
        units: u32::try_from(candidate.unit_count()).unwrap_or(u32::MAX),
        decisions: after.values().sum(),
        special_cases,
    }
}

/// The simplicity of an alternative beside the implementation it would
/// replace. Reported, never a verdict by itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SimplicityDelta {
    pub current: Simplicity,
    pub alternative: Simplicity,
    /// Branches the alternative removes against the current implementation;
    /// negative when it adds some.
    pub special_cases_removed: f64,
    pub lines: i64,
    pub units: i64,
    pub decisions: f64,
}

pub fn delta(current: Simplicity, alternative: Simplicity) -> SimplicityDelta {
    SimplicityDelta {
        current,
        alternative,
        special_cases_removed: current.special_cases - alternative.special_cases,
        lines: i64::from(alternative.lines_changed) - i64::from(current.lines_changed),
        units: i64::from(alternative.units) - i64::from(current.units),
        decisions: alternative.decisions - current.decisions,
    }
}

impl SimplicityDelta {
    /// The alternative is no worse on any measure and better on one: the
    /// deterministic support an uncalibrated judge's preference needs.
    pub fn corroborates(&self) -> bool {
        let moves = [
            self.lines as f64,
            self.units as f64,
            self.decisions,
            -self.special_cases_removed,
        ];
        moves.iter().all(|change| *change <= 0.0) && moves.iter().any(|change| *change < 0.0)
    }
}

// ------------------------------------------------------------ the report

/// Everything `haydn quality signals` reports for one change.
#[derive(Clone, Debug, Default, Serialize, JsonSchema)]
pub struct Signals {
    pub schema_version: u32,
    pub base: String,
    pub candidate: String,
    pub co_change_missed: Vec<CoChangeMissed>,
    pub new_cross_module: Vec<NewCoupling>,
    pub scatter: Vec<Scatter>,
    /// The history's median scatter for changes of this kind, when known.
    pub history_median: Option<crate::coupling::Median>,
    pub work_kind: Option<String>,
    pub size: Vec<SizeCrossing>,
    /// Crossings a recorded decision already explains.
    pub size_decided: Vec<String>,
    pub scattered_conditionals: Vec<Scattered>,
    /// Why a signal is missing, for example a metric report that was not run.
    pub unavailable: BTreeMap<String, String>,
}

impl Signals {
    pub fn any(&self) -> bool {
        !self.co_change_missed.is_empty()
            || !self.new_cross_module.is_empty()
            || !self.size.is_empty()
            || !self.scattered_conditionals.is_empty()
    }

    /// The lines of the "Design signals" section of `haydn report`.
    pub fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        for missed in &self.co_change_missed {
            out.push(format!("co-change missed: {}", missed.finding()));
        }
        for coupling in &self.new_cross_module {
            out.push(format!("new cross-module coupling: {}", coupling.finding()));
        }
        for scattered in &self.scattered_conditionals {
            out.push(format!("scattered conditionals: {}", scattered.finding()));
        }
        for crossing in &self.size {
            let note = if self.size_decided.contains(&crossing.path) {
                "decided"
            } else {
                "needs a decision"
            };
            out.push(format!(
                "size crossing ({note}): {} is {} lines on the candidate (threshold crossed)",
                crossing.path, crossing.candidate
            ));
        }
        for scatter in &self.scatter {
            let whole = scatter
                .criterion
                .as_deref()
                .map_or_else(|| "the change".to_owned(), |id| format!("criterion {id}"));
            let median = self.history_median.map_or_else(String::new, |median| {
                format!(
                    "; history median {} files in {} modules over {} commits{}",
                    median.files,
                    median.modules,
                    median.commits,
                    self.work_kind
                        .as_deref()
                        .map_or_else(String::new, |kind| format!(" (kind {kind})"))
                )
            });
            out.push(format!(
                "scatter: {whole} touches {} files in {} modules{median}",
                scatter.files, scatter.modules
            ));
        }
        out
    }
}

// ------------------------------------------------------------ computation

/// Lines in a file's text: newlines, counting a last line without one.
pub fn count_lines(bytes: &[u8]) -> Option<u32> {
    if bytes.contains(&0) {
        return None;
    }
    let newlines = bytes.iter().filter(|byte| **byte == b'\n').count();
    let last = usize::from(bytes.last().is_some_and(|byte| *byte != b'\n'));
    u32::try_from(newlines + last).ok()
}

/// The largest file read to count its lines.
const FILE_LIMIT: usize = 16 * 1024 * 1024;

/// The line counts of the files a change adds or modifies, on both trees.
pub fn changed_sizes(
    repository: &dyn crate::repository::RepositoryView,
    base: &str,
    candidate: &str,
) -> crate::Result<Vec<FileLines>> {
    let objects = |tree: &str| -> crate::Result<BTreeMap<String, String>> {
        Ok(repository
            .entries(tree)?
            .into_iter()
            .filter(|entry| entry.is_regular())
            .map(|entry| (entry.path, entry.object))
            .collect())
    };
    let (before, after) = (objects(base)?, objects(candidate)?);
    let lines = |object: &String| {
        repository
            .blob(object, FILE_LIMIT)
            .ok()
            .and_then(|bytes| count_lines(&bytes))
    };
    let mut sizes = Vec::new();
    for (path, object) in &after {
        if before.get(path) == Some(object) {
            continue;
        }
        let Some(now) = lines(object) else { continue };
        sizes.push(FileLines {
            path: path.clone(),
            base: before.get(path).and_then(lines),
            candidate: now,
        });
    }
    Ok(sizes)
}

/// What `compute` reads: the trees, the references history is read from,
/// and what the run recorded.
pub struct Inputs<'a> {
    pub repository: &'a dyn crate::repository::RepositoryView,
    pub base_tree: &'a str,
    pub candidate_tree: &'a str,
    /// A commit-ish naming the base, for history; without one no history
    /// signal is computed.
    pub base_ref: Option<&'a str>,
    /// A commit-ish naming the candidate, for the commits that make the change.
    pub candidate_ref: Option<&'a str>,
    pub policy: &'a Policy,
    pub work_kind: Option<&'a str>,
    /// Each metrics verifier's report on the base and on the candidate.
    pub metrics: Vec<(String, String, String)>,
    pub decisions: Vec<Decision>,
}

pub fn compute(inputs: &Inputs<'_>) -> Signals {
    use crate::coupling::{self, Coupling};
    let policy = inputs.policy;
    let thresholds = policy.thresholds();
    let mut signals = Signals {
        schema_version: 1,
        base: inputs.base_tree.to_owned(),
        candidate: inputs.candidate_tree.to_owned(),
        work_kind: inputs.work_kind.map(str::to_owned),
        ..Signals::default()
    };
    let changes = match inputs
        .repository
        .changes(inputs.base_tree, inputs.candidate_tree)
    {
        Ok(changes) => changes,
        Err(error) => {
            signals
                .unavailable
                .insert("changes".to_owned(), error.to_string());
            return signals;
        }
    };
    let touched: Vec<String> = changes.iter().map(|change| change.path.clone()).collect();
    let present: std::collections::BTreeSet<String> = inputs
        .repository
        .tracked_files(inputs.candidate_tree)
        .unwrap_or_default()
        .into_iter()
        .collect();

    // Coupling, from history.
    let history = inputs
        .base_ref
        .map(|base| inputs.repository.commit_files(base, None, policy.window));
    match history {
        Some(Ok(history)) => {
            let coupling = Coupling::from_history(&history, &thresholds);
            signals.co_change_missed = coupling::co_change_missed(
                &coupling,
                &touched,
                &|path| present.contains(path),
                &thresholds,
            );
            signals.new_cross_module = coupling::new_cross_module(&coupling, &touched, &thresholds);
            signals.history_median =
                Some(coupling::median(&history, inputs.work_kind, &thresholds));
        }
        Some(Err(error)) => {
            signals
                .unavailable
                .insert("coupling".to_owned(), error.to_string());
        }
        None => {
            signals.unavailable.insert(
                "coupling".to_owned(),
                "no base reference to read history from; name one with --base".to_owned(),
            );
        }
    }

    // Scatter, per criterion when the commits name one.
    let commits = match (inputs.candidate_ref, inputs.base_ref) {
        (Some(candidate), Some(base)) => inputs
            .repository
            .commit_files(candidate, Some(base), policy.window)
            .ok(),
        _ => None,
    };
    signals.scatter = match commits.filter(|commits| !commits.is_empty()) {
        Some(commits) => coupling::scatter_of_change(&commits, thresholds.module_depth),
        None => vec![coupling::scatter(None, &touched, thresholds.module_depth)],
    };

    // Size.
    match changed_sizes(inputs.repository, inputs.base_tree, inputs.candidate_tree) {
        Ok(sizes) => {
            signals.size = size_crossings(&sizes, policy);
            signals.size_decided = signals
                .size
                .iter()
                .filter(|crossing| {
                    inputs.decisions.iter().any(|decision| {
                        !decision.because.trim().is_empty() && decision.names(&crossing.path)
                    })
                })
                .map(|crossing| crossing.path.clone())
                .collect();
        }
        Err(error) => {
            signals
                .unavailable
                .insert("size".to_owned(), error.to_string());
        }
    }

    // Scattered conditionals, from the reports already gated.
    for (verifier, base, candidate) in &inputs.metrics {
        match (metrics::parse(base), metrics::parse(candidate)) {
            (Ok(base), Ok(candidate)) => {
                signals
                    .scattered_conditionals
                    .extend(scattered(verifier, &base, &candidate, policy));
            }
            (Err(error), _) | (_, Err(error)) => {
                signals.unavailable.insert(
                    format!("scattered_conditionals:{verifier}"),
                    error.to_string(),
                );
            }
        }
    }
    if inputs.metrics.is_empty() {
        signals.unavailable.insert(
            "scattered_conditionals".to_owned(),
            "no verifier with a metrics report has a receipt on both the base and the candidate"
                .to_owned(),
        );
    }
    signals
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(units: &[(&str, f64)]) -> metrics::Report {
        let files: Vec<String> = units
            .iter()
            .map(|(name, score)| {
                format!(
                    "{{\"path\":\"src/{name}\",\"units\":[{{\"symbol\":[\"{name}\"],\"scores\":{{\"cyclomatic\":{score}}}}}]}}"
                )
            })
            .collect();
        metrics::parse(&format!(
            "{{\"schema_version\":1,\"provider\":{{\"name\":\"m\",\"version\":\"1\",\"method\":\"x\",\"configuration\":\"c\"}},\"files\":[{}]}}",
            files.join(",")
        ))
        .unwrap()
    }

    fn lines(path: &str, base: Option<u32>, candidate: u32) -> FileLines {
        FileLines {
            path: path.into(),
            base,
            candidate,
        }
    }

    #[test]
    fn a_file_crossing_the_threshold_is_flagged_and_one_under_it_is_not() {
        let policy = Policy::default();
        let found = size_crossings(
            &[
                lines("a", Some(900), 1001),
                lines("b", Some(900), 1000),
                lines("c", None, 1500),
                lines("d", Some(10), 20),
            ],
            &policy,
        );
        let paths: Vec<&str> = found
            .iter()
            .map(|crossing| crossing.path.as_str())
            .collect();
        assert_eq!(paths, ["a", "c"]);
        assert!(
            found
                .iter()
                .all(|crossing| crossing.how == Crossing::Crossed)
        );
    }

    #[test]
    fn a_file_already_over_is_flagged_again_only_when_it_grows_past_the_share() {
        let policy = Policy::default();
        let found = size_crossings(
            &[
                lines("same", Some(2000), 2000),
                lines("small", Some(2000), 2200),
                lines("big", Some(2000), 2201),
                lines("shrunk", Some(2000), 1500),
            ],
            &policy,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, "big");
        assert_eq!(found[0].how, Crossing::Grew);
        assert!(found[0].refusal(&policy).contains("big"));
    }

    #[test]
    fn a_decision_must_name_the_whole_path_and_give_a_reason() {
        assert!(names_path("src/a.rs stays whole", "src/a.rs"));
        assert!(names_path("keep src/a.rs.", "src/a.rs"));
        assert!(names_path("(src/a.rs)", "src/a.rs"));
        assert!(!names_path("keep xsrc/a.rs", "src/a.rs"));
        assert!(!names_path("keep src/a.rs.bak", "src/a.rs"));
        assert!(!names_path("keep src/a.rsx", "src/a.rs"));
        let crossing = size_crossings(&[lines("src/a.rs", Some(10), 1200)], &Policy::default());
        let decided = Decision {
            text: "src/a.rs stays one file".into(),
            because: "it is a generated table".into(),
            instead: None,
        };
        assert!(unexplained(&crossing, &[decided]).is_empty());
        let other = Decision {
            text: "src/b.rs stays one file".into(),
            because: "x".into(),
            instead: None,
        };
        assert_eq!(unexplained(&crossing, &[other]).len(), 1);
        assert_eq!(unexplained(&crossing, &[]).len(), 1);
    }

    #[test]
    fn a_special_case_spread_across_three_units_is_reported_and_two_are_not() {
        let base = report(&[("a", 2.0), ("b", 3.0), ("c", 1.0), ("d", 4.0)]);
        let three = report(&[("a", 3.0), ("b", 4.0), ("c", 2.0), ("d", 4.0)]);
        let policy = Policy::default();
        let found = scattered("meter", &base, &three, &policy).expect("three units");
        assert_eq!(found.units.len(), 3);
        assert!(
            found
                .finding()
                .starts_with("a special case spread across 3 units")
        );
        assert!(found.finding().contains("src/a::a"));
        let two = report(&[("a", 3.0), ("b", 4.0), ("c", 1.0), ("d", 4.0)]);
        assert!(scattered("meter", &base, &two, &policy).is_none());
        // A new unit is no rise, and a drop is not one either.
        let moved = report(&[("a", 1.0), ("b", 1.0), ("c", 1.0), ("d", 4.0), ("e", 9.0)]);
        assert!(scattered("meter", &base, &moved, &policy).is_none());
        // The threshold is policy.
        let strict = Policy {
            scattered_units: 2,
            ..Policy::default()
        };
        assert!(scattered("meter", &base, &two, &strict).is_some());
    }

    #[test]
    fn the_simplicity_delta_counts_the_branches_an_alternative_removes() {
        let base = report(&[("a", 1.0), ("b", 1.0), ("c", 1.0)]);
        let current = report(&[("a", 3.0), ("b", 3.0), ("c", 3.0)]);
        let alternative = report(&[("a", 2.0), ("b", 1.0), ("c", 1.0), ("d", 1.0)]);
        let score = "cyclomatic";
        let delta = delta(
            simplicity(30, &base, &current, score),
            simplicity(12, &base, &alternative, score),
        );
        assert_eq!(delta.current.special_cases, 6.0);
        assert_eq!(delta.alternative.special_cases, 2.0);
        assert_eq!(delta.special_cases_removed, 4.0);
        assert_eq!(delta.lines, -18);
        assert_eq!(delta.units, 1);
        // A unit more, even with fewer branches, is not support by itself.
        assert!(!delta.corroborates());
    }

    #[test]
    fn corroboration_needs_no_measure_worse_and_one_better() {
        let one = |lines, units, decisions, special_cases| Simplicity {
            lines_changed: lines,
            units,
            decisions,
            special_cases,
        };
        assert!(delta(one(30, 5, 9.0, 4.0), one(20, 5, 7.0, 2.0)).corroborates());
        assert!(!delta(one(30, 5, 9.0, 4.0), one(30, 5, 9.0, 4.0)).corroborates());
        assert!(!delta(one(30, 5, 9.0, 4.0), one(20, 6, 7.0, 2.0)).corroborates());
    }

    #[test]
    fn the_policy_defaults_are_the_documented_ones_and_bad_values_are_refused() {
        let policy = Policy::default();
        assert_eq!(policy.window, 500);
        assert_eq!(policy.bulk_commit_files, 30);
        assert_eq!(policy.min_support, 5);
        assert_eq!(policy.size_threshold, 1000);
        assert_eq!(policy.size_growth_percent, 10);
        assert_eq!(policy.scattered_units, 3);
        assert_eq!(policy.calibration_min_entries, 6);
        assert!((policy.calibration_agreement - 0.8).abs() < 1e-9);
        assert_eq!(policy.thresholds().min_confidence_milli, 600);
        assert!(policy.validate().is_ok());
        assert!(
            Policy {
                window: 0,
                ..Policy::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            Policy {
                min_confidence: 1.5,
                ..Policy::default()
            }
            .validate()
            .is_err()
        );
        let parsed: Policy = toml::from_str("size_threshold = 300").unwrap();
        assert_eq!(parsed.size_threshold, 300);
        assert_eq!(parsed.window, 500);
        assert!(toml::from_str::<Policy>("size_treshold = 1").is_err());
    }
}
