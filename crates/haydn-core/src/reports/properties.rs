//! What a report says about declared properties (ADR 0087). A formal lever
//! names the properties it checks; it prints its result in any report
//! format Haydn reads, and this maps each format to one status per
//! property:
//!
//! | format  | held                                  | broken                       | unchecked                                   |
//! | ------- | ------------------------------------- | ---------------------------- | ------------------------------------------- |
//! | JUnit   | a testcase named for it passed        | it failed or errored         | it was skipped, or no testcase names it     |
//! | SARIF   | its rule is listed and has no result  | a result carries its ruleId  | a result of another kind, an unfinished run, or no rule |
//! | metrics | a unit named for it scores 0          | a unit named for it scores 1 | any other score, or no unit                 |
//!
//! A property the report does not mention is unchecked, never held: a
//! lever that silently stops checking something must not look green.
//! Nothing here knows a language or a tool, and the report parsers are not
//! changed: the format is read again here for what they set aside.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Format, metrics, xml};
use crate::Result;

/// What a report says about one property.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// The report says it held.
    Held,
    /// The report names it as skipped or bounded, or leaves it out. It is
    /// unverified and never counts as green.
    Unchecked,
    /// The report says it broke.
    Broken,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Held => "held",
            Self::Unchecked => "unchecked",
            Self::Broken => "broken",
        }
    }
}

/// The status of each declared property in `text`. A report that cannot be
/// read is an error: the caller records every property as unchecked.
pub fn statuses(
    format: Format,
    text: &str,
    declared: &[String],
) -> Result<BTreeMap<String, Status>> {
    let mut found = match format {
        Format::Junit => junit(text)?,
        Format::Sarif => sarif(text)?,
        Format::Metrics => metrics_of(text)?,
        Format::Lcov => return Err("an LCOV report names no property".into()),
        Format::Duplicates => {
            return Err("a duplicates report carries no properties".into());
        }
    };
    Ok(declared
        .iter()
        .map(|name| {
            (
                name.clone(),
                found.remove(name).unwrap_or(Status::Unchecked),
            )
        })
        .collect())
}

/// Every property unchecked: what is recorded when nothing was reported.
pub fn all_unchecked(declared: &[String]) -> BTreeMap<String, Status> {
    declared
        .iter()
        .map(|name| (name.clone(), Status::Unchecked))
        .collect()
}

/// Keep the worse of two statuses for one name: broken, then unchecked.
fn merge(into: &mut BTreeMap<String, Status>, name: &str, status: Status) {
    into.entry(name.to_owned())
        .and_modify(|seen| *seen = (*seen).max(status))
        .or_insert(status);
}

fn junit(text: &str) -> Result<BTreeMap<String, Status>> {
    let root = xml::parse(text)?;
    if !matches!(root.name.as_str(), "testsuites" | "testsuite") {
        return Err(format!(
            "a JUnit report has a testsuites or testsuite root, not {}",
            root.name
        )
        .into());
    }
    let mut found = BTreeMap::new();
    let mut pending = vec![&root];
    while let Some(element) = pending.pop() {
        if element.name != "testcase" {
            pending.extend(&element.children);
            continue;
        }
        let Some(name) = element.attribute("name") else {
            continue;
        };
        let mut status = Status::Held;
        for child in &element.children {
            match child.name.as_str() {
                "failure" | "error" => status = Status::Broken,
                "skipped" if status != Status::Broken => status = Status::Unchecked,
                _ => {}
            }
        }
        merge(&mut found, name, status);
    }
    Ok(found)
}

fn sarif(text: &str) -> Result<BTreeMap<String, Status>> {
    let document: Value = serde_json::from_str(text)?;
    if document.get("version").and_then(Value::as_str) != Some("2.1.0") {
        return Err("a SARIF report declares version 2.1.0".into());
    }
    let runs = document
        .get("runs")
        .and_then(Value::as_array)
        .ok_or("a SARIF report has a runs array")?;
    let mut found = BTreeMap::new();
    for run in runs {
        let driver = &run["tool"]["driver"];
        let finished = !run
            .get("invocations")
            .and_then(Value::as_array)
            .is_some_and(|invocations| {
                invocations.iter().any(|invocation| {
                    invocation.get("executionSuccessful") == Some(&Value::Bool(false))
                })
            });
        let rules = driver.get("rules").and_then(Value::as_array);
        for rule in rules.map(Vec::as_slice).unwrap_or_default() {
            let Some(id) = rule.get("id").and_then(Value::as_str) else {
                continue;
            };
            let enabled = rule["defaultConfiguration"]["enabled"] != Value::Bool(false);
            merge(
                &mut found,
                id,
                if finished && enabled {
                    Status::Held
                } else {
                    Status::Unchecked
                },
            );
        }
        for result in run
            .get("results")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let id = result
                .get("ruleId")
                .and_then(Value::as_str)
                .or_else(|| result["rule"]["id"].as_str())
                .or_else(|| {
                    let index = result.get("ruleIndex")?.as_u64()?;
                    rules?.get(usize::try_from(index).ok()?)?["id"].as_str()
                });
            let Some(id) = id else { continue };
            let status = match result.get("kind").and_then(Value::as_str).unwrap_or("fail") {
                "fail" => Status::Broken,
                "pass" => Status::Held,
                // open, review, informational and notApplicable say it was
                // not decided.
                _ => Status::Unchecked,
            };
            merge(&mut found, id, status);
        }
    }
    Ok(found)
}

fn metrics_of(text: &str) -> Result<BTreeMap<String, Status>> {
    // The parser validates the document; the units are read again for
    // their symbols and scores.
    metrics::parse(text)?;
    let document: Value = serde_json::from_str(text)?;
    let mut found = BTreeMap::new();
    for file in document["files"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
    {
        for unit in file["units"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let Some(name) = unit["symbol"]
                .as_array()
                .and_then(|symbol| symbol.last())
                .and_then(Value::as_str)
            else {
                continue;
            };
            let scores: Vec<f64> = unit["scores"]
                .as_object()
                .into_iter()
                .flat_map(|scores| scores.values().filter_map(Value::as_f64))
                .collect();
            let status = if scores.contains(&1.0) {
                Status::Broken
            } else if !scores.is_empty() && scores.iter().all(|score| *score == 0.0) {
                Status::Held
            } else {
                Status::Unchecked
            };
            merge(&mut found, name, status);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    }

    const DECLARED: [&str; 4] = ["no-lost-update", "retry-terminates", "bounded", "omitted"];

    fn expected() -> Vec<(&'static str, Status)> {
        vec![
            ("bounded", Status::Unchecked),
            ("no-lost-update", Status::Held),
            ("omitted", Status::Unchecked),
            ("retry-terminates", Status::Broken),
        ]
    }

    fn read(format: Format, text: &str) -> Vec<(String, Status)> {
        statuses(format, text, &names(&DECLARED))
            .unwrap()
            .into_iter()
            .collect()
    }

    fn as_expected(got: Vec<(String, Status)>) -> bool {
        got.iter()
            .map(|(name, status)| (name.as_str(), *status))
            .collect::<Vec<_>>()
            == expected()
    }

    #[test]
    fn junit_maps_a_testcase_name_to_its_status() {
        let text = r#"<testsuite>
            <testcase classname="m" name="no-lost-update"/>
            <testcase classname="m" name="retry-terminates"><failure message="loop"/></testcase>
            <testcase classname="m" name="bounded"><skipped/></testcase>
        </testsuite>"#;
        assert!(as_expected(read(Format::Junit, text)));
    }

    #[test]
    fn junit_errors_break_and_the_worst_instance_wins() {
        let text = r#"<testsuites><testsuite>
            <testcase name="a"/><testcase name="a"><error/></testcase>
            <testcase name="b"><skipped/></testcase><testcase name="b"/>
        </testsuite></testsuites>"#;
        let got = statuses(Format::Junit, text, &names(&["a", "b"])).unwrap();
        assert_eq!(got["a"], Status::Broken);
        assert_eq!(got["b"], Status::Unchecked);
    }

    #[test]
    fn sarif_a_result_is_broken_and_a_listed_rule_without_one_is_held() {
        let text = r#"{"version":"2.1.0","runs":[{
            "tool":{"driver":{"name":"model","rules":[
                {"id":"no-lost-update"},{"id":"retry-terminates"},
                {"id":"bounded","defaultConfiguration":{"enabled":false}}]}},
            "results":[{"ruleId":"retry-terminates","message":{"text":"loop"}}]}]}"#;
        assert!(as_expected(read(Format::Sarif, text)));
    }

    #[test]
    fn sarif_results_of_other_kinds_are_unchecked_and_pass_is_held() {
        let text = r#"{"version":"2.1.0","runs":[{
            "tool":{"driver":{"name":"model"}},
            "results":[
              {"ruleId":"a","kind":"pass"},
              {"ruleId":"b","kind":"open"},
              {"ruleId":"c","kind":"notApplicable"},
              {"ruleId":"d","kind":"fail"}]}]}"#;
        let got = statuses(Format::Sarif, text, &names(&["a", "b", "c", "d"])).unwrap();
        assert_eq!(got["a"], Status::Held);
        assert_eq!(got["b"], Status::Unchecked);
        assert_eq!(got["c"], Status::Unchecked);
        assert_eq!(got["d"], Status::Broken);
    }

    #[test]
    fn sarif_an_unfinished_run_holds_nothing_but_keeps_what_it_broke() {
        let text = r#"{"version":"2.1.0","runs":[{
            "tool":{"driver":{"name":"model","rules":[{"id":"a"},{"id":"b"}]}},
            "invocations":[{"executionSuccessful":false}],
            "results":[{"ruleId":"b"}]}]}"#;
        let got = statuses(Format::Sarif, text, &names(&["a", "b"])).unwrap();
        assert_eq!(got["a"], Status::Unchecked);
        assert_eq!(got["b"], Status::Broken);
    }

    #[test]
    fn metrics_a_unit_named_for_the_property_scores_zero_or_one() {
        let text = r#"{"schema_version":1,
            "provider":{"name":"model","version":"1","method":"mc","configuration":"d"},
            "files":[{"path":"spec/m","units":[
              {"symbol":["no-lost-update"],"scores":{"violations":0}},
              {"symbol":["retry-terminates"],"scores":{"violations":1}},
              {"symbol":["bounded"],"scores":{"violations":2}}]}]}"#;
        assert!(as_expected(read(Format::Metrics, text)));
    }

    #[test]
    fn an_omitted_property_is_unchecked_in_every_format() {
        for (format, text) in [
            (
                Format::Junit,
                "<testsuite><testcase name=\"x\"/></testsuite>",
            ),
            (
                Format::Sarif,
                r#"{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"m"}}}]}"#,
            ),
            (
                Format::Metrics,
                r#"{"schema_version":1,"provider":{"name":"m","version":"1","method":"m","configuration":"c"},"files":[]}"#,
            ),
        ] {
            let got = statuses(format, text, &names(&["no-lost-update"])).unwrap();
            assert_eq!(got["no-lost-update"], Status::Unchecked, "{format:?}");
        }
    }

    #[test]
    fn an_unreadable_report_is_an_error_and_unchecked_is_the_fallback() {
        for format in [Format::Junit, Format::Sarif, Format::Metrics] {
            assert!(statuses(format, "not a report", &names(&["a"])).is_err());
        }
        assert_eq!(all_unchecked(&names(&["a"]))["a"], Status::Unchecked);
    }

    #[test]
    fn unchecked_sits_between_held_and_broken() {
        assert!(Status::Held < Status::Unchecked && Status::Unchecked < Status::Broken);
    }
}
