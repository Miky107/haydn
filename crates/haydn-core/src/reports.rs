//! Report protocols (ADR 0069): the formats a verifier's output can carry
//! and the delta between the reports of two trees. Haydn knows these
//! formats, not the languages or tools that produce them.
//!
//! Everything here is a pure function of report text: nothing reads a file
//! or runs a process.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Result;

pub mod cases;
pub mod junit;
pub mod lcov;
pub mod lines;
pub mod metrics;
pub mod pairs;
pub mod properties;
pub mod sarif;
mod xml;

/// How many entries of a delta list a result shows; the count is always exact.
const LISTED: usize = 50;

/// The format a verifier's stdout carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// Haydn's `metric_report` v1: scores per unit.
    Metrics,
    /// SARIF 2.1.0: analyzer results.
    Sarif,
    /// JUnit XML: test cases.
    Junit,
    /// LCOV tracefile: line coverage, held to a patch-coverage bar.
    Lcov,
    /// Duplicate pairs (ADR 0099): regions of code a tool found alike.
    Duplicates,
}

impl Format {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Metrics => "metrics",
            Self::Sarif => "sarif",
            Self::Junit => "junit",
            Self::Lcov => "lcov",
            Self::Duplicates => "duplicates",
        }
    }
}

/// `report = { format = "..." }` on a verifier. The binding is part of the
/// verifier a receipt records, so a receipt made under another format or
/// command is never compared with this one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub format: Format,
    /// Files the instrument is made of, such as its script. A qualification
    /// (`check --fault`) goes stale when one of them changes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<String>,
    /// How to select cases with the verifier's own flag: the words appended
    /// to its argv once per case, `{case}` replaced by the name. Without it
    /// a rerun of failing cases reruns the whole verifier (ADR 0092).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub select: Vec<String>,
}

/// A parsed report.
#[derive(Debug)]
pub enum Report {
    Metrics(metrics::Report),
    Sarif(sarif::Report),
    Junit(junit::Report),
    Lcov(lcov::Report),
    Duplicates(pairs::Report),
}

pub fn parse(format: Format, text: &str) -> Result<Report> {
    Ok(match format {
        Format::Metrics => Report::Metrics(metrics::parse(text)?),
        Format::Sarif => Report::Sarif(sarif::parse(text)?),
        Format::Junit => Report::Junit(junit::parse(text)?),
        Format::Lcov => Report::Lcov(lcov::parse(text)?),
        Format::Duplicates => Report::Duplicates(pairs::parse(text)?),
    })
}

impl Report {
    /// The failing parts of this report, one line each: SARIF results, JUnit
    /// cases that failed, metric units past their bar.
    pub fn failures(&self, bars: &Bars) -> Vec<String> {
        match self {
            Self::Metrics(report) => report.failures(bars),
            Self::Sarif(report) => report.failures(),
            Self::Junit(report) => report.failures(),
            Self::Lcov(_) => Vec::new(),
            // Pairs gate only against a base, never alone.
            Self::Duplicates(_) => Vec::new(),
        }
    }
}

/// What a verifier's stdout reports as failing under its declared `format`,
/// one line each. Text that does not parse as the format says so in one
/// line, so the caller never mistakes it for a clean report.
pub fn failure_lines(format: Format, text: &str, bars: &Bars) -> Vec<String> {
    match parse(format, text) {
        Ok(report) => report.failures(bars),
        Err(error) => vec![format!(
            "the output does not parse as {}: {error}",
            format.as_str()
        )],
    }
}

/// The case-level result a report text carries, when its format has cases
/// and the text holds them. SARIF, LCOV and duplicate pairs carry none.
pub fn case_results(format: Format, text: &str) -> Option<cases::Results> {
    match parse(format, text).ok()? {
        Report::Metrics(report) => report.results().cloned(),
        Report::Junit(report) => Some(report.results().clone()),
        Report::Sarif(_) | Report::Lcov(_) | Report::Duplicates(_) => None,
    }
}

/// The bars a repository may set in `[report.bars]`. A name is a metric
/// score, or `sarif_results` or `junit_skipped`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct Bars(BTreeMap<String, f64>);

/// The default bar of a metric kind. Haydn names no language: the bar
/// follows the kind of measurement, and a score without one has no bar.
const SCORE_BARS: [(&str, f64); 3] = [
    ("cyclomatic", 10.0),
    ("crap", 10.0),
    // Mutation sites no case reaches (ADR 0092): none new on touched units.
    (UNCOVERED, 0.0),
];

/// The score a mutation report gives for the sites no case reaches. The
/// mutation score never hides them: they have a bar of their own.
pub const UNCOVERED: &str = "uncovered_sites";

impl Bars {
    pub fn new(overrides: BTreeMap<String, f64>) -> Result<Self> {
        for (name, bar) in &overrides {
            let over = name == "patch_coverage" && *bar > 100.0;
            if name.is_empty() || !bar.is_finite() || *bar < 0.0 || over {
                return Err(format!(
                    "[report.bars] {name:?} takes a number of at least 0; fix it in {}",
                    crate::repository::POLICY
                )
                .into());
            }
        }
        Ok(Self(overrides))
    }

    pub fn is_default(&self) -> bool {
        self.0.is_empty()
    }

    /// The most a touched unit's score may be and still need no improvement.
    pub fn score(&self, name: &str) -> Option<f64> {
        self.0.get(name).copied().or_else(|| {
            SCORE_BARS
                .iter()
                .find(|(kind, _)| *kind == name)
                .map(|(_, bar)| *bar)
        })
    }

    /// How many results on changed lines SARIF allows.
    pub fn results(&self) -> usize {
        self.count("sarif_results")
    }

    /// The share of added or changed lines an LCOV report must cover, in
    /// percent: 80 unless the project sets `patch_coverage`.
    pub fn patch_coverage(&self) -> f64 {
        self.0.get("patch_coverage").copied().unwrap_or(80.0)
    }

    /// How many open mutation survivors in the change are allowed, when the
    /// policy sets a bar for them: they are listed, and block only then.
    pub fn survivors(&self) -> Option<usize> {
        self.0.get("mutation_survivors").map(|bar| *bar as usize)
    }

    /// How many newly skipped cases JUnit allows.
    pub fn skipped(&self) -> usize {
        self.count("junit_skipped")
    }

    fn count(&self, name: &str) -> usize {
        self.0.get(name).map_or(0, |bar| *bar as usize)
    }
}

/// What a comparison needs besides the two reports.
pub struct Context<'a> {
    /// The candidate lines the change touched, by path.
    pub changed: &'a lines::Changed,
    pub bars: &'a Bars,
    /// The adapter shell: exempt from the coverage and mutation bars (ADR 0099).
    pub quality: &'a crate::quality::Policy,
}

/// Something a touched unit still owes: above the bar and not better than
/// base. Waive one by `id` with `criterion waive`, which the user confirms in the chat.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct Debt {
    pub id: String,
    /// The unit, result or case.
    pub unit: String,
    pub detail: String,
    /// What it measures now, as a waiver pins it.
    pub value: String,
}

/// What got better, for `haydn report`.
#[derive(Debug, Default, Deserialize, Serialize, JsonSchema)]
pub struct Improvements {
    /// The worst score among the touched units, by score name, that fell.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worst_touched: Vec<WorstScore>,
    #[serde(default)]
    pub units_improved: usize,
    #[serde(default)]
    pub results_fixed: usize,
    #[serde(default)]
    pub cases_added: usize,
    #[serde(default)]
    pub cases_fixed: usize,
}

impl Improvements {
    pub fn any(&self) -> bool {
        !self.worst_touched.is_empty()
            || self.units_improved + self.results_fixed + self.cases_added + self.cases_fixed > 0
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct WorstScore {
    pub score: String,
    pub before: f64,
    pub after: f64,
}

/// What a candidate's report totals, for the repository ratchet: no total
/// may get worse than the last delivered value.
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
pub struct Totals {
    /// Measures where a smaller number is better.
    pub lower: BTreeMap<String, f64>,
    /// Measures where a larger number is better.
    pub higher: BTreeMap<String, f64>,
}

impl Totals {
    /// The measures that are worse than in `last`, by name.
    pub fn worse_than(&self, last: &Totals) -> Vec<String> {
        let mut worse = Vec::new();
        for (name, was) in &last.lower {
            if self.lower.get(name).is_some_and(|now| now > was) {
                worse.push(format!("{name}: {was} -> {}", self.lower[name]));
            }
        }
        for (name, was) in &last.higher {
            if self.higher.get(name).is_some_and(|now| now < was) {
                worse.push(format!("{name}: {was} -> {}", self.higher[name]));
            }
        }
        worse
    }
}

/// The parts one format contributes to an evaluation.
pub(crate) struct Parts {
    pub delta: Delta,
    pub regressions: Vec<Regression>,
    pub debts: Vec<Debt>,
    pub improvements: Improvements,
    pub totals: Totals,
}

/// What the candidate's report shows against the base's.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Evaluation {
    pub delta: Delta,
    /// Whether the candidate is worse than the base by the format's rule.
    pub regression: bool,
    /// What made it worse; empty when `regression` is false.
    pub regressions: Listing<Regression>,
    /// What touched units still owe against the bars.
    pub debts: Listing<Debt>,
    pub improved: Improvements,
    pub totals: Totals,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "format", rename_all = "snake_case")]
pub enum Delta {
    Metrics(metrics::Delta),
    Sarif(sarif::Delta),
    Junit(junit::Delta),
    Lcov(lcov::Delta),
    Duplicates(pairs::Delta),
}

/// One reason a candidate is worse than its base.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Regression {
    /// The unit, finding or case.
    pub key: String,
    pub reason: String,
    pub detail: String,
}

impl Regression {
    pub(crate) fn new(
        key: impl Into<String>,
        reason: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            key: key.into(),
            reason: reason.into(),
            detail: detail.into(),
        }
    }
}

/// A list a result shows in part: `count` is exact, `items` the first few.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Listing<T> {
    pub count: usize,
    pub items: Vec<T>,
}

impl<T> Listing<T> {
    pub(crate) fn new(mut items: Vec<T>) -> Self {
        let count = items.len();
        items.truncate(LISTED);
        Self { count, items }
    }
}

/// What a criterion may require of a report's evaluation. A target such as
/// "half the base" is a later variant; nothing else reads the evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Condition {
    /// Nothing got worse than on base.
    NoRegression,
    /// Nothing got worse, and every touched unit is at the bar or better
    /// than on base, unless the operator waived it.
    BoyScout,
}

impl Condition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoRegression => "no_regression",
            Self::BoyScout => "boy_scout",
        }
    }
}

/// Why an evaluation does not meet a condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortfall {
    Regressed,
    /// Touched units still owe this many improvements.
    Debt(usize),
}

impl Evaluation {
    /// Whether the evaluation meets `condition`, counting a debt covered by
    /// `waived` as met.
    pub fn shortfall(
        &self,
        condition: Condition,
        waived: impl Fn(&Debt) -> bool,
    ) -> Option<Shortfall> {
        if self.regression {
            return Some(Shortfall::Regressed);
        }
        match condition {
            Condition::NoRegression => None,
            Condition::BoyScout => match self.unwaived(waived) {
                0 => None,
                owed => Some(Shortfall::Debt(owed)),
            },
        }
    }

    /// Debts no waiver covers. A list cut short counts the cut entries as
    /// owed, so a waiver never hides what the result does not show.
    pub fn unwaived(&self, waived: impl Fn(&Debt) -> bool) -> usize {
        let covered = self.debts.items.iter().filter(|debt| waived(debt)).count();
        self.debts.count - covered
    }
}

/// Compare the candidate's report with the base's. `Err` says why they
/// cannot be compared; it is never a quiet "no regression".
pub fn compare(
    base: &Report,
    candidate: &Report,
    context: &Context<'_>,
) -> std::result::Result<Evaluation, String> {
    let parts = match (base, candidate) {
        (Report::Metrics(base), Report::Metrics(candidate)) => {
            metrics::compare(base, candidate, context)?
        }
        (Report::Sarif(base), Report::Sarif(candidate)) => {
            sarif::compare(base, candidate, context)?
        }
        (Report::Junit(base), Report::Junit(candidate)) => junit::compare(base, candidate, context),
        (Report::Lcov(_), Report::Lcov(candidate)) => lcov::compare(candidate, context),
        (Report::Duplicates(base), Report::Duplicates(candidate)) => {
            pairs::compare(base, candidate, context)?
        }
        _ => return Err("the two reports are in different formats".to_owned()),
    };
    Ok(Evaluation {
        delta: parts.delta,
        regression: !parts.regressions.is_empty(),
        regressions: Listing::new(parts.regressions),
        debts: Listing::new(parts.debts),
        improved: parts.improvements,
        totals: parts.totals,
    })
}

/// Parse both sides' stdout as `format` and compare them. The reason names
/// the side that failed, so the verifier or its command can be fixed.
pub fn compare_text(
    format: Format,
    base: &str,
    candidate: &str,
    context: &Context<'_>,
) -> std::result::Result<Evaluation, String> {
    let base = parse(format, base).map_err(|error| {
        format!(
            "the base receipt does not parse as {}: {error}",
            format.as_str()
        )
    })?;
    let candidate = parse(format, candidate).map_err(|error| {
        format!(
            "the candidate receipt does not parse as {}: {error}",
            format.as_str()
        )
    })?;
    compare(&base, &candidate, context)
}

#[cfg(test)]
mod failure_tests {
    use super::*;

    #[test]
    fn each_format_names_what_fails() {
        let sarif = r#"{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"t"}},"results":[
            {"ruleId":"r1","message":{"text":"bad thing"},"locations":[{"physicalLocation":{"artifactLocation":{"uri":"a.txt"},"region":{"startLine":3}}}]}]}]}"#;
        assert_eq!(
            failure_lines(Format::Sarif, sarif, &Bars::default()),
            ["r1 a.txt:3 bad thing"]
        );
        let junit = r#"<testsuites><testsuite><testcase classname="s" name="ok"/>
            <testcase classname="s" name="bad"><failure message="no"/></testcase>
            <testcase name="err"><error/></testcase><testcase name="skip"><skipped/></testcase>
            </testsuite></testsuites>"#;
        assert_eq!(
            failure_lines(Format::Junit, junit, &Bars::default()),
            ["err", "s::bad"]
        );
        let metrics = r#"{"schema_version":1,"provider":{"name":"p","version":"1","method":"m","configuration":"c"},
            "files":[{"path":"a.txt","units":[
              {"symbol":["f"],"scores":{"cyclomatic":3}},
              {"symbol":["g"],"scores":{"cyclomatic":12}}]}]}"#;
        assert_eq!(
            failure_lines(Format::Metrics, metrics, &Bars::default()),
            ["a.txt::g cyclomatic 12 > 10"]
        );
    }

    #[test]
    fn text_that_does_not_parse_says_so_instead_of_passing() {
        let lines = failure_lines(Format::Junit, "not xml", &Bars::default());
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("the output does not parse as junit"));
    }
}

#[cfg(test)]
mod case_model_tests {
    use super::*;

    fn metrics(cases: &str, run_count: &str) -> String {
        format!(
            r#"{{"schema_version":1,"provider":{{"name":"w","version":"1","method":"m","configuration":"c"}},"cases":{cases}{run_count}}}"#
        )
    }

    fn junit(cases: &str) -> String {
        format!("<testsuite>{cases}</testsuite>")
    }

    fn results(format: Format, text: &str) -> cases::Results {
        match parse(format, text).unwrap() {
            Report::Metrics(report) => report.results().unwrap().clone(),
            Report::Junit(report) => report.results().clone(),
            _ => panic!("no case model"),
        }
    }

    #[test]
    fn metrics_and_junit_map_the_same_cases_to_the_same_model() {
        let from_metrics = results(
            Format::Metrics,
            &metrics(
                r#"[{"name":"a","outcome":"pass"},{"name":"b","outcome":"fail"},{"name":"c","outcome":"skip"},{"name":"d","outcome":"error"}]"#,
                "",
            ),
        );
        let from_junit = results(
            Format::Junit,
            &junit(
                r#"<testcase name="a"/><testcase name="b"><failure/></testcase>
                   <testcase name="c"><skipped/></testcase><testcase name="d"><error/></testcase>"#,
            ),
        );
        for name in ["a", "b", "c", "d"] {
            assert_eq!(
                from_metrics.outcome(name),
                from_junit.outcome(name),
                "{name}"
            );
        }
        assert_eq!(from_metrics.run_count(), from_junit.run_count());
        assert_eq!(from_metrics.failing(), from_junit.failing());
    }

    fn verdict(format: Format, base: &str, candidate: &str) -> (bool, Vec<String>) {
        let evaluation = compare_text(
            format,
            base,
            candidate,
            &Context {
                changed: &Default::default(),
                bars: &Bars::default(),
                quality: &Default::default(),
            },
        )
        .unwrap();
        (
            evaluation.regression,
            evaluation
                .regressions
                .items
                .into_iter()
                .map(|regression| format!("{}:{}", regression.key, regression.reason))
                .collect(),
        )
    }

    #[test]
    fn the_same_cases_in_either_format_give_the_same_verdict() {
        let (base_m, base_j) = (
            metrics(
                r#"[{"name":"a","outcome":"pass"},{"name":"b","outcome":"pass"}]"#,
                "",
            ),
            junit(r#"<testcase name="a"/><testcase name="b"/>"#),
        );
        let (cand_m, cand_j) = (
            metrics(r#"[{"name":"a","outcome":"fail"}]"#, ""),
            junit(r#"<testcase name="a"><failure/></testcase>"#),
        );
        let by_metrics = verdict(Format::Metrics, &base_m, &cand_m);
        let by_junit = verdict(Format::Junit, &base_j, &cand_j);
        assert!(by_metrics.0);
        assert_eq!(by_metrics, by_junit);
        let clean = verdict(Format::Metrics, &base_m, &base_m);
        assert_eq!(clean, verdict(Format::Junit, &base_j, &base_j));
        assert!(!clean.0);
    }

    #[test]
    fn a_metrics_report_may_state_only_a_run_count() {
        let found = results(Format::Metrics, &metrics("[]", r#","run_count":0"#));
        assert_eq!(found.run_count(), 0);
        let counted = results(Format::Metrics, &metrics("[]", r#","run_count":120"#));
        assert_eq!(counted.run_count(), 120);
        assert!(
            parse(
                Format::Metrics,
                &metrics(r#"[{"name":"a","outcome":"flaky"}]"#, "")
            )
            .is_err()
        );
        assert!(parse(
            Format::Metrics,
            r#"{"schema_version":1,"provider":{"name":"w","version":"1","method":"m","configuration":"c"}}"#
        )
        .is_err());
    }
}
