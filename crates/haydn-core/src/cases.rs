use std::collections::{BTreeMap, BTreeSet, HashMap};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Result, output::Output};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Format {
    Tap13,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    format: Format,
    required_cases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verifier_inputs: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub case_inputs: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub case_configurations: BTreeMap<String, Vec<String>>,
}

/// What a verifier's stdout reported about its required cases, as kept in a receipt.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Report {
    format: Format,
    pub disposition: ReportState,
    pub cases: Vec<Case>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_points: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReportState {
    Unavailable,
    RequiredCasesReportedPass,
    RequiredCasesOutstanding,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Case {
    pub name: String,
    pub disposition: CaseState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaseState {
    Passed,
    Failed,
    Skipped,
    Todo,
    Missing,
    Ambiguous,
}

impl CaseState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
            Self::Todo => "todo",
            Self::Missing => "missing",
            Self::Ambiguous => "ambiguous",
        }
    }
}

impl Report {
    /// The reported state of one required case, if the report names it.
    pub fn case(&self, name: &str) -> Option<CaseState> {
        self.cases
            .iter()
            .find(|case| case.name == name)
            .map(|case| case.disposition)
    }
}

struct Suite<'a> {
    points: HashMap<&'a str, CaseState>,
    failed_points: usize,
}

impl Binding {
    pub fn required_cases(&self) -> &[String] {
        &self.required_cases
    }

    pub fn validate(&self) -> Result<()> {
        if self.required_cases.is_empty() {
            return Err("a case report requires at least one named case".into());
        }
        let mut seen = BTreeSet::new();
        for name in &self.required_cases {
            if name.is_empty()
                || name.trim() != name
                || name
                    .chars()
                    .any(|character| character.is_control() || character == '#')
                || !seen.insert(name)
            {
                return Err("invalid or duplicate required case name".into());
            }
        }
        if self
            .case_inputs
            .iter()
            .any(|(name, paths)| !seen.contains(name) || paths.is_empty())
        {
            return Err("case inputs must name a required case and at least one path".into());
        }
        for (name, configurations) in &self.case_configurations {
            if !self.case_inputs.contains_key(name)
                || configurations.is_empty()
                || configurations.iter().any(|id| !valid_tag(id))
                || configurations.iter().collect::<BTreeSet<_>>().len() != configurations.len()
            {
                return Err(
                    "case configurations require a case with inputs and distinct profile IDs"
                        .into(),
                );
            }
        }
        Ok(())
    }

    pub fn observe(&self, stdout: Option<&Output>, deadline_exceeded: bool) -> Report {
        let mut report = Report {
            format: self.format.clone(),
            disposition: ReportState::Unavailable,
            cases: Vec::new(),
            failed_points: None,
            detail: None,
        };
        let parsed = match (deadline_exceeded, stdout) {
            (true, _) => Err("the verifier reached its deadline"),
            (_, None) => Err("the verifier output is unavailable"),
            (_, Some(output)) if output.truncated => {
                Err("the verifier output exceeded the capture limit")
            }
            (_, Some(output)) => std::str::from_utf8(&output.bytes)
                .map_err(|_| "the verifier output is not UTF-8")
                .and_then(parse_tap),
        };
        match parsed {
            Ok(suite) => {
                report.failed_points = Some(suite.failed_points);
                report.cases = self
                    .required_cases
                    .iter()
                    .map(|name| Case {
                        name: name.clone(),
                        disposition: suite
                            .points
                            .get(name.as_str())
                            .copied()
                            .unwrap_or(CaseState::Missing),
                    })
                    .collect();
                report.disposition = if report
                    .cases
                    .iter()
                    .all(|case| case.disposition == CaseState::Passed)
                {
                    ReportState::RequiredCasesReportedPass
                } else {
                    ReportState::RequiredCasesOutstanding
                };
            }
            Err(detail) => report.detail = Some(detail.to_owned()),
        }
        report
    }
}

fn parse_tap(text: &str) -> std::result::Result<Suite<'_>, &'static str> {
    let mut lines = text.lines();
    if !text.ends_with('\n') || lines.next() != Some("TAP version 13") {
        return Err("expected a complete TAP version 13 stream");
    }
    let mut suite = Suite {
        points: HashMap::new(),
        failed_points: 0,
    };
    let mut saw_point = false;
    let mut diagnostics = false;
    let mut count = 0;
    let mut plan = None;
    let mut terminal_plan = false;
    for line in lines {
        if diagnostics {
            if !line.starts_with([' ', '\t']) {
                return Err("unterminated TAP diagnostic");
            }
            diagnostics = line.trim() != "...";
            continue;
        }
        if saw_point && line.starts_with([' ', '\t']) && line.trim() == "---" {
            diagnostics = true;
            saw_point = false;
            continue;
        }
        saw_point = false;
        if line.starts_with("# Subtest:") {
            return Err("nested TAP is unsupported");
        }
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("1..") {
            if plan.is_some() {
                return Err("duplicate TAP plan");
            }
            let (number, directive) = rest
                .split_once('#')
                .map_or((rest, None), |(number, directive)| {
                    (number, Some(directive))
                });
            let expected = number
                .trim_end()
                .parse::<usize>()
                .map_err(|_| "invalid TAP plan count")?;
            if directive.is_some_and(|directive| {
                expected != 0 || !directive_word(directive).eq_ignore_ascii_case("skip")
            }) {
                return Err("unsupported TAP plan");
            }
            terminal_plan = count > 0;
            plan = Some(expected);
            continue;
        }
        if terminal_plan {
            return Err("unexpected TAP point after terminal plan");
        }
        count += 1;
        let (name, state) = parse_point(line, count)?;
        suite.failed_points += usize::from(state == CaseState::Failed);
        if !name.is_empty() {
            suite
                .points
                .entry(name)
                .and_modify(|previous| *previous = CaseState::Ambiguous)
                .or_insert(state);
        }
        saw_point = true;
    }
    if diagnostics || plan != Some(count) {
        return Err("TAP plan does not match the complete stream");
    }
    Ok(suite)
}

fn parse_point(
    line: &str,
    expected: usize,
) -> std::result::Result<(&str, CaseState), &'static str> {
    let (point, outcome) = if let Some(point) = line.strip_prefix("ok ") {
        (point, CaseState::Passed)
    } else if let Some(point) = line.strip_prefix("not ok ") {
        (point, CaseState::Failed)
    } else {
        return Err("unsupported TAP line");
    };
    let (text, directive) = point
        .split_once('#')
        .map_or((point, None), |(text, directive)| (text, Some(directive)));
    let text = text.trim();
    let number_end = text.find(char::is_whitespace).unwrap_or(text.len());
    let (number, name) = text.split_at(number_end);
    if number.parse::<usize>().ok() != Some(expected) {
        return Err("TAP points must have sequential explicit numbers");
    }
    let name = name.trim();
    let name = name.strip_prefix("- ").unwrap_or(name);
    let state = match directive.map(directive_word) {
        None => outcome,
        Some(word) if word.eq_ignore_ascii_case("skip") => CaseState::Skipped,
        Some(word) if word.eq_ignore_ascii_case("todo") => CaseState::Todo,
        Some(_) => return Err("unsupported TAP directive"),
    };
    Ok((name, state))
}

fn directive_word(directive: &str) -> &str {
    directive.split_ascii_whitespace().next().unwrap_or("")
}

/// A name a report gives a case or configuration: non-empty, without
/// surrounding space or control characters, at most 256 bytes.
pub fn valid_tag(tag: &str) -> bool {
    !tag.is_empty() && tag.trim() == tag && tag.len() <= 256 && !tag.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_exact_cases_and_treats_duplicate_names_as_ambiguous() {
        let suite = parse_tap(concat!(
            "TAP version 13\n",
            "not ok 1 - baseline\n",
            "  ---\n",
            "  message: wrong header\n",
            "  ...\n",
            "ok 2 - optional # sKiP no fixture\n",
            "not ok 3 - future # TODO implement it\n",
            "ok 4 - duplicate\n",
            "ok 5 - duplicate\n",
            "1..5\n",
        ))
        .unwrap();
        assert_eq!(suite.failed_points, 1);
        let points = suite.points;
        assert!(points["baseline"] == CaseState::Failed);
        assert!(points["optional"] == CaseState::Skipped);
        assert!(points["future"] == CaseState::Todo);
        assert!(points["duplicate"] == CaseState::Ambiguous);
    }

    #[test]
    fn rejects_incomplete_or_unsupported_reports() {
        for body in [
            "1..2\nok 1 - only one\n",
            "1..1\nok 2 - wrong number\n",
            "ok 1 - incomplete line\n1..1",
            "1..1\nok 1 - one\nBail out! disconnected\n",
            "1..1\n# Subtest: nested\nok 1 - nested\n",
            "1..1\nok 1 - one\n  ---\n  message: truncated\n",
        ] {
            assert!(
                parse_tap(&format!("TAP version 13\n{body}")).is_err(),
                "{body}"
            );
        }
    }
}
