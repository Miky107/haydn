//! SARIF 2.1.0: analyzer results keyed by what identifies a finding, never
//! by its line number alone.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    Context, Debt, Delta as AnyDelta, Improvements, Listing, Parts, Regression, Totals, lines,
};
use crate::Result;

const VERSION: &str = "2.1.0";

#[derive(Debug)]
pub struct Report {
    tools: BTreeSet<String>,
    /// Failing results by identity; equal identities are counted, not merged.
    results: BTreeMap<String, Vec<Finding>>,
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Finding {
    pub tool: String,
    pub rule_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Where the tool reported it; shown, never part of the identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The identity digest, with an ordinal when several results share it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
}

impl Report {
    /// One line per failing result: rule, place and message.
    pub fn failures(&self) -> Vec<String> {
        self.results
            .values()
            .flatten()
            .map(|finding| {
                let place = match (&finding.path, finding.line) {
                    (Some(path), Some(line)) => format!(" {path}:{line}"),
                    (Some(path), None) => format!(" {path}"),
                    _ => String::new(),
                };
                let message = finding
                    .message
                    .as_deref()
                    .map(|message| format!(" {}", message.lines().next().unwrap_or_default()))
                    .unwrap_or_default();
                format!("{}{place}{message}", finding.rule_id)
            })
            .collect()
    }

    /// Every failing result, in a stable order.
    pub fn findings(&self) -> impl Iterator<Item = &Finding> {
        self.results.values().flatten()
    }
}

pub fn parse(text: &str) -> Result<Report> {
    let document: Value = serde_json::from_str(text)?;
    if document.get("version").and_then(Value::as_str) != Some(VERSION) {
        return Err(format!("a SARIF report declares version {VERSION}").into());
    }
    let runs = document
        .get("runs")
        .and_then(Value::as_array)
        .ok_or("a SARIF report has a runs array")?;
    let mut tools = BTreeSet::new();
    let mut results: BTreeMap<String, Vec<Finding>> = BTreeMap::new();
    for run in runs {
        let driver = &run["tool"]["driver"];
        let tool = driver
            .get("name")
            .and_then(Value::as_str)
            .ok_or("a SARIF run names its tool in tool.driver.name")?
            .to_owned();
        // A tool that did not finish reports no findings it never looked for.
        let unfinished = run
            .get("invocations")
            .and_then(Value::as_array)
            .is_some_and(|invocations| {
                invocations.iter().any(|invocation| {
                    invocation.get("executionSuccessful") == Some(&Value::Bool(false))
                })
            });
        if unfinished {
            return Err(format!("SARIF run of {tool} reports executionSuccessful false").into());
        }
        tools.insert(tool.clone());
        for result in run
            .get("results")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            // Only a result of kind `fail`, the default, is a finding.
            if result.get("kind").and_then(Value::as_str).unwrap_or("fail") != "fail" {
                continue;
            }
            let mut finding = finding(&tool, driver, result);
            let key = identity(&finding, result);
            let found = results.entry(key.clone()).or_default();
            let digest = Sha256::digest(key.as_bytes());
            finding.id = format!(
                "sarif:{}-{}",
                digest[..6]
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>(),
                found.len()
            );
            found.push(finding);
        }
    }
    Ok(Report { tools, results })
}

fn finding(tool: &str, driver: &Value, result: &Value) -> Finding {
    let rule_id = result
        .get("ruleId")
        .and_then(Value::as_str)
        .or_else(|| result["rule"]["id"].as_str())
        .or_else(|| {
            let index = result.get("ruleIndex")?.as_u64()?;
            driver["rules"].get(usize::try_from(index).ok()?)?["id"].as_str()
        })
        .unwrap_or("(none)")
        .to_owned();
    let location = &result["locations"][0]["physicalLocation"];
    Finding {
        tool: tool.to_owned(),
        rule_id,
        path: location["artifactLocation"]["uri"]
            .as_str()
            .map(|uri| uri.trim_start_matches("./").to_owned()),
        line: location["region"]["startLine"].as_u64(),
        end_line: location["region"]["endLine"].as_u64(),
        message: result["message"]["text"].as_str().map(clip),
        id: String::new(),
    }
}

/// The key two results share when they are the same finding: the tool, the
/// rule and the partial fingerprints when the tool gives them; otherwise the
/// file and the normalized snippet or message.
fn identity(finding: &Finding, result: &Value) -> String {
    let mut key = format!("{}\u{1f}{}", finding.tool, finding.rule_id);
    let fingerprints: BTreeMap<&str, &str> = result["partialFingerprints"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| Some((name.as_str(), value.as_str()?)))
        .collect();
    if fingerprints.is_empty() {
        let text = result["locations"][0]["physicalLocation"]["region"]["snippet"]["text"]
            .as_str()
            .or_else(|| result["message"]["text"].as_str())
            .map(normalize)
            .unwrap_or_default();
        key.push_str(&format!(
            "\u{1f}path={}\u{1f}text={text}",
            finding.path.as_deref().unwrap_or("")
        ));
    } else {
        for (name, value) in fingerprints {
            key.push_str(&format!("\u{1f}{name}={value}"));
        }
    }
    key
}

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip(text: &str) -> String {
    let text = normalize(text);
    match text.char_indices().nth(200) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Delta {
    /// Findings only the candidate reports.
    pub new: Listing<Finding>,
    /// Findings only the base reports.
    pub fixed: Listing<Finding>,
    pub unchanged: usize,
}

/// Whether a result sits on lines the change touched. A result with no
/// region belongs to its file; the uri is matched to a changed path by its
/// trailing components.
fn touched(finding: &Finding, changed: &lines::Changed) -> bool {
    let Some(uri) = finding.path.as_deref() else {
        return false;
    };
    let uri = uri
        .trim_start_matches("file://")
        .trim_start_matches("%SRCROOT%/");
    let Some(ranges) = changed.iter().find_map(|(path, ranges)| {
        (uri == path || uri.ends_with(&format!("/{path}"))).then_some(ranges)
    }) else {
        return false;
    };
    match finding.line {
        None => true,
        Some(line) => {
            let start = u32::try_from(line).unwrap_or(u32::MAX);
            let end = finding
                .end_line
                .map_or(start, |end| u32::try_from(end).unwrap_or(u32::MAX));
            lines::intersects(ranges, start, end)
        }
    }
}

/// `Err` when the two reports come from different tools.
pub(super) fn compare(
    base: &Report,
    candidate: &Report,
    context: &Context<'_>,
) -> std::result::Result<Parts, String> {
    if base.tools != candidate.tools {
        return Err(format!(
            "the base report comes from {:?} and the candidate report from {:?}",
            base.tools, candidate.tools
        ));
    }
    let (mut new, mut fixed, mut unchanged) = (Vec::new(), Vec::new(), 0);
    for key in base
        .results
        .keys()
        .chain(candidate.results.keys())
        .collect::<BTreeSet<_>>()
    {
        let before = base.results.get(key).map_or(&[][..], Vec::as_slice);
        let after = candidate.results.get(key).map_or(&[][..], Vec::as_slice);
        unchanged += before.len().min(after.len());
        new.extend(after.iter().skip(before.len()).cloned());
        fixed.extend(before.iter().skip(after.len()).cloned());
    }
    let regressions = new
        .iter()
        .map(|finding| {
            Regression::new(
                format!(
                    "{} {}",
                    finding.rule_id,
                    finding.path.as_deref().unwrap_or("(no file)")
                ),
                "new_result",
                finding.message.clone().unwrap_or_default(),
            )
        })
        .collect();
    // The bar: results on changed lines, new or not.
    let debts = candidate
        .results
        .values()
        .flatten()
        .filter(|finding| touched(finding, context.changed))
        .skip(context.bars.results())
        .map(|finding| Debt {
            id: finding.id.clone(),
            unit: format!(
                "{} {}:{}",
                finding.rule_id,
                finding.path.as_deref().unwrap_or("(no file)"),
                finding.line.map_or(String::new(), |line| line.to_string())
            ),
            detail: finding.message.clone().unwrap_or_default(),
            value: "present".to_owned(),
        })
        .collect();
    let total = candidate.results.values().map(Vec::len).sum::<usize>();
    let improvements = Improvements {
        results_fixed: fixed.len(),
        ..Improvements::default()
    };
    Ok(Parts {
        delta: AnyDelta::Sarif(Delta {
            new: Listing::new(new),
            fixed: Listing::new(fixed),
            unchanged,
        }),
        regressions,
        debts,
        improvements,
        totals: Totals {
            lower: std::collections::BTreeMap::from([("results".to_owned(), total as f64)]),
            higher: Default::default(),
        },
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn run(base: &Report, candidate: &Report, changed: &lines::Changed) -> Parts {
        compare(
            base,
            candidate,
            &Context {
                changed,
                bars: &Default::default(),
                quality: &Default::default(),
            },
        )
        .unwrap()
    }

    fn delta(parts: Parts) -> (Delta, Vec<Regression>, Vec<Debt>) {
        let AnyDelta::Sarif(delta) = parts.delta else {
            panic!()
        };
        (delta, parts.regressions, parts.debts)
    }

    fn report(results: Value) -> Report {
        parse(
            &json!({"version": "2.1.0", "runs": [{"tool": {"driver": {"name": "meter"}},
                "results": results}]})
            .to_string(),
        )
        .unwrap()
    }

    fn result(rule: &str, path: &str, line: u64, text: &str) -> Value {
        json!({"ruleId": rule, "message": {"text": text}, "locations": [{"physicalLocation": {
            "artifactLocation": {"uri": path}, "region": {"startLine": line}}}]})
    }

    #[test]
    fn a_moved_result_is_the_same_finding() {
        let base = report(json!([result("R1", "a.x", 10, "unused  value")]));
        let moved = report(json!([result("R1", "a.x", 42, "unused value")]));
        let (delta, regressions, _) = delta(run(&base, &moved, &Default::default()));
        assert!(regressions.is_empty());
        assert_eq!(
            (delta.new.count, delta.fixed.count, delta.unchanged),
            (0, 0, 1)
        );
    }

    #[test]
    fn a_new_result_regresses_and_a_fixed_one_does_not() {
        let base = report(json!([result("R1", "a.x", 1, "one")]));
        let candidate = report(json!([result("R2", "a.x", 1, "two")]));
        let (delta, regressions, _) = delta(run(&base, &candidate, &Default::default()));
        assert_eq!((delta.new.count, delta.fixed.count), (1, 1));
        assert_eq!(regressions.len(), 1);
        assert!(
            run(&candidate, &report(json!([])), &Default::default())
                .regressions
                .is_empty()
        );
    }

    #[test]
    fn partial_fingerprints_identify_a_finding_whatever_its_text() {
        let mut first = result("R1", "a.x", 1, "before");
        first["partialFingerprints"] = json!({"primaryLocationLineHash": "abc"});
        let mut second = result("R1", "b.x", 9, "after the move");
        second["partialFingerprints"] = json!({"primaryLocationLineHash": "abc"});
        let (delta, _, _) = delta(run(
            &report(json!([first])),
            &report(json!([second])),
            &Default::default(),
        ));
        assert_eq!((delta.new.count, delta.unchanged), (0, 1));
    }

    #[test]
    fn a_second_instance_of_a_finding_is_new() {
        let one = result("R1", "a.x", 1, "same");
        let base = report(json!([one.clone()]));
        let candidate = report(json!([one.clone(), one]));
        assert_eq!(
            delta(run(&base, &candidate, &Default::default()))
                .0
                .new
                .count,
            1
        );
    }

    #[test]
    fn only_failing_results_count() {
        let mut pass = result("R1", "a.x", 1, "ok");
        pass["kind"] = json!("pass");
        assert!(report(json!([pass])).results.is_empty());
    }

    #[test]
    fn different_tools_and_unfinished_runs_do_not_compare() {
        let other = parse(
            &json!({"version": "2.1.0", "runs": [{"tool": {"driver": {"name": "other"}}}]})
                .to_string(),
        )
        .unwrap();
        assert!(
            compare(
                &report(json!([])),
                &other,
                &Context {
                    changed: &Default::default(),
                    bars: &Default::default(),
                    quality: &Default::default(),
                }
            )
            .is_err()
        );
        let unfinished = json!({"version": "2.1.0", "runs": [{"tool": {"driver": {"name": "m"}},
            "invocations": [{"executionSuccessful": false}]}]});
        assert!(parse(&unfinished.to_string()).is_err());
        assert!(parse("{\"version\":\"2.0.0\",\"runs\":[]}").is_err());
    }

    #[test]
    fn a_result_on_a_changed_line_is_debt_even_when_the_base_had_it() {
        let old = result("R1", "src/a.x", 10, "stale");
        let base = report(json!([old.clone()]));
        let candidate = report(json!([old]));
        let changed = lines::Changed::from([("src/a.x".to_owned(), vec![(9, 11)])]);
        let (_, regressions, debts) = delta(run(&base, &candidate, &changed));
        assert!(regressions.is_empty());
        assert_eq!(debts.len(), 1);
        assert!(debts[0].id.starts_with("sarif:"));
        let elsewhere = lines::Changed::from([("src/a.x".to_owned(), vec![(1, 2)])]);
        assert!(delta(run(&base, &candidate, &elsewhere)).2.is_empty());
        let other_file = lines::Changed::from([("src/b.x".to_owned(), vec![(1, 99)])]);
        assert!(delta(run(&base, &candidate, &other_file)).2.is_empty());
    }

    #[test]
    fn a_uri_with_a_prefix_still_names_the_changed_file() {
        let candidate = report(json!([result("R1", "file:///repo/src/a.x", 3, "m")]));
        let changed = lines::Changed::from([("src/a.x".to_owned(), vec![(3, 3)])]);
        assert_eq!(
            delta(run(&report(json!([])), &candidate, &changed)).2.len(),
            1
        );
    }
}
