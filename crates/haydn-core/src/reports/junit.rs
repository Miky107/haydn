//! JUnit XML: test cases keyed by class name and name.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::xml::{self, Element};
use super::{Context, Debt, Delta as AnyDelta, Improvements, Listing, Parts, Regression, Totals};
use crate::Result;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Passed,
    Skipped,
    Failed,
}

#[derive(Debug)]
pub struct Report {
    /// Every case by `classname` and `name`, with the worst status among
    /// its instances and how many instances the report holds.
    cases: BTreeMap<Key, Observed>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    class: String,
    name: String,
}

impl Key {
    fn label(&self) -> String {
        if self.class.is_empty() {
            self.name.clone()
        } else {
            format!("{}::{}", self.class, self.name)
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Observed {
    status: Status,
    instances: usize,
}

impl Report {
    /// The label of each case that failed or errored.
    pub fn failures(&self) -> Vec<String> {
        self.cases
            .iter()
            .filter(|(_, observed)| observed.status == Status::Failed)
            .map(|(key, _)| key.label())
            .collect()
    }
}

pub fn parse(text: &str) -> Result<Report> {
    let root = xml::parse(text)?;
    if !matches!(root.name.as_str(), "testsuites" | "testsuite") {
        return Err(format!(
            "a JUnit report has a testsuites or testsuite root, not {}",
            root.name
        )
        .into());
    }
    let mut cases: BTreeMap<Key, Observed> = BTreeMap::new();
    let mut pending: Vec<&Element> = vec![&root];
    while let Some(element) = pending.pop() {
        if element.name == "testcase" {
            let name = element
                .attribute("name")
                .ok_or("a testcase has no name attribute")?;
            let key = Key {
                class: element
                    .attribute("classname")
                    .unwrap_or_default()
                    .to_owned(),
                name: name.to_owned(),
            };
            let status = status_of(element);
            let seen = cases.entry(key).or_insert(Observed {
                status,
                instances: 0,
            });
            seen.status = seen.status.max(status);
            seen.instances += 1;
        } else {
            pending.extend(&element.children);
        }
    }
    Ok(Report { cases })
}

fn status_of(case: &Element) -> Status {
    let mut status = Status::Passed;
    for child in &case.children {
        match child.name.as_str() {
            "failure" | "error" => return Status::Failed,
            "skipped" => status = Status::Skipped,
            _ => {}
        }
    }
    status
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Delta {
    /// Cases the base report has and the candidate does not.
    pub disappeared: Listing<String>,
    /// Cases whose status changed to one other than passed.
    pub worsened: Listing<Worsened>,
    /// Cases only the candidate has.
    pub added: Listing<Added>,
    /// Cases that stopped failing or skipping.
    pub improved: Listing<String>,
    pub unchanged: usize,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Worsened {
    pub case: String,
    pub base: Status,
    pub candidate: Status,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Added {
    pub case: String,
    pub status: Status,
}

pub(super) fn compare(base: &Report, candidate: &Report, context: &Context<'_>) -> Parts {
    let (mut disappeared, mut worsened, mut added, mut improved) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut regressions = Vec::new();
    let mut unchanged = 0;
    for (key, before) in &base.cases {
        let Some(after) = candidate.cases.get(key) else {
            regressions.push(Regression::new(
                key.label(),
                "case_disappeared",
                "the base report has this case and the candidate report does not",
            ));
            disappeared.push(key.label());
            continue;
        };
        if after.instances < before.instances {
            regressions.push(Regression::new(
                key.label(),
                "instances_disappeared",
                format!(
                    "{} instances of this case in the base report, {} in the candidate",
                    before.instances, after.instances
                ),
            ));
        }
        if after.status == before.status {
            unchanged += 1;
        } else if after.status == Status::Passed {
            improved.push(key.label());
        } else {
            regressions.push(Regression::new(
                key.label(),
                "case_worsened",
                format!(
                    "{} in the base report, {} in the candidate",
                    word(before.status),
                    word(after.status)
                ),
            ));
            worsened.push(Worsened {
                case: key.label(),
                base: before.status,
                candidate: after.status,
            });
        }
    }
    for (key, after) in &candidate.cases {
        if !base.cases.contains_key(key) {
            added.push(Added {
                case: key.label(),
                status: after.status,
            });
        }
    }
    // The bar: no case skipped that the base did not skip.
    let newly_skipped: Vec<Debt> = candidate
        .cases
        .iter()
        .filter(|(key, after)| {
            after.status == Status::Skipped
                && base
                    .cases
                    .get(key)
                    .is_none_or(|before| before.status != Status::Skipped)
        })
        .map(|(key, _)| Debt {
            id: format!("junit:{}", key.label()),
            unit: key.label(),
            detail: "a case the candidate skips and the base did not".to_owned(),
            value: "skipped".to_owned(),
        })
        .collect();
    let debts = newly_skipped
        .into_iter()
        .skip(context.bars.skipped())
        .collect();
    let count = |status: Status| {
        candidate
            .cases
            .values()
            .filter(|observed| observed.status == status)
            .count() as f64
    };
    let totals = Totals {
        lower: BTreeMap::from([
            ("failed".to_owned(), count(Status::Failed)),
            ("skipped".to_owned(), count(Status::Skipped)),
        ]),
        higher: BTreeMap::from([("cases".to_owned(), candidate.cases.len() as f64)]),
    };
    let improvements = Improvements {
        cases_added: added.len(),
        cases_fixed: improved.len(),
        ..Improvements::default()
    };
    let delta = AnyDelta::Junit(Delta {
        disappeared: Listing::new(disappeared),
        worsened: Listing::new(worsened),
        added: Listing::new(added),
        improved: Listing::new(improved),
        unchanged,
    });
    Parts {
        delta,
        regressions,
        debts,
        improvements,
        totals,
    }
}

fn word(status: Status) -> &'static str {
    match status {
        Status::Passed => "passed",
        Status::Skipped => "skipped",
        Status::Failed => "failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suite(cases: &str) -> Report {
        parse(&format!(
            "<testsuites><testsuite>{cases}</testsuite></testsuites>"
        ))
        .unwrap()
    }

    fn run(base: &Report, candidate: &Report) -> Parts {
        compare(
            base,
            candidate,
            &Context {
                changed: &Default::default(),
                bars: &Default::default(),
            },
        )
    }

    fn reasons(base: &Report, candidate: &Report) -> Vec<(String, String)> {
        run(base, candidate)
            .regressions
            .into_iter()
            .map(|regression| (regression.key, regression.reason))
            .collect()
    }

    #[test]
    fn a_case_that_disappeared_is_a_regression() {
        let base = suite(r#"<testcase classname="a" name="x"/><testcase classname="a" name="y"/>"#);
        let candidate = suite(r#"<testcase classname="a" name="x"/>"#);
        assert_eq!(
            reasons(&base, &candidate),
            vec![("a::y".to_owned(), "case_disappeared".to_owned())]
        );
    }

    #[test]
    fn a_pass_that_failed_or_skipped_is_a_regression() {
        let base = suite(r#"<testcase classname="a" name="x"/><testcase classname="a" name="y"/>"#);
        let candidate = suite(
            r#"<testcase classname="a" name="x"><failure/></testcase>
               <testcase classname="a" name="y"><skipped/></testcase>"#,
        );
        let parts = run(&base, &candidate);
        assert_eq!(parts.regressions.len(), 2);
        let AnyDelta::Junit(delta) = parts.delta else {
            panic!()
        };
        assert_eq!(delta.worsened.count, 2);
    }

    #[test]
    fn silencing_a_failing_case_is_a_regression_and_fixing_it_is_not() {
        let failing = suite(r#"<testcase name="x"><error/></testcase>"#);
        let skipped = suite(r#"<testcase name="x"><skipped/></testcase>"#);
        let passing = suite(r#"<testcase name="x"/>"#);
        assert_eq!(reasons(&failing, &skipped).len(), 1);
        assert!(reasons(&failing, &passing).is_empty());
        assert_eq!(run(&failing, &passing).improvements.cases_fixed, 1);
    }

    #[test]
    fn added_and_unchanged_cases_are_no_regression() {
        let base = suite(r#"<testcase name="x"/>"#);
        let candidate = suite(r#"<testcase name="x"/><testcase name="new"><failure/></testcase>"#);
        let parts = run(&base, &candidate);
        assert!(parts.regressions.is_empty());
        let AnyDelta::Junit(delta) = parts.delta else {
            panic!()
        };
        assert_eq!((delta.added.count, delta.unchanged), (1, 1));
    }

    #[test]
    fn a_repeated_case_keeps_its_worst_status_and_its_count() {
        let base = suite(r#"<testcase name="p"/><testcase name="p"/>"#);
        let fewer = suite(r#"<testcase name="p"/>"#);
        assert_eq!(reasons(&base, &fewer)[0].1, "instances_disappeared");
        let worse = suite(r#"<testcase name="p"/><testcase name="p"><failure/></testcase>"#);
        assert_eq!(reasons(&base, &worse)[0].1, "case_worsened");
    }

    #[test]
    fn nested_suites_are_read_and_other_roots_refused() {
        let nested = parse(
            "<testsuites><testsuite><testsuite><testcase name='n'/></testsuite></testsuite></testsuites>",
        )
        .unwrap();
        assert_eq!(nested.cases.len(), 1);
        assert!(parse("<html/>").is_err());
        assert!(parse("<testsuite><testcase/></testsuite>").is_err());
    }
}

#[cfg(test)]
mod bar_tests {
    use super::*;
    use crate::reports::Bars;

    fn suite(cases: &str) -> Report {
        parse(&format!("<testsuite>{cases}</testsuite>")).unwrap()
    }

    #[test]
    fn a_newly_skipped_case_is_debt_and_a_waived_bar_allows_it() {
        let base = suite(r#"<testcase name="a"/><testcase name="s"><skipped/></testcase>"#);
        let candidate = suite(
            r#"<testcase name="a"/><testcase name="s"><skipped/></testcase>
               <testcase name="new"><skipped/></testcase>"#,
        );
        let mut context = Context {
            changed: &Default::default(),
            bars: &Bars::default(),
        };
        let parts = compare(&base, &candidate, &context);
        assert_eq!(parts.debts.len(), 1);
        assert_eq!(parts.debts[0].id, "junit:new");
        let lenient = Bars::new(BTreeMap::from([("junit_skipped".to_owned(), 1.0)])).unwrap();
        context.bars = &lenient;
        assert!(compare(&base, &candidate, &context).debts.is_empty());
    }

    #[test]
    fn totals_count_the_candidate() {
        let candidate = suite(r#"<testcase name="a"><failure/></testcase><testcase name="b"/>"#);
        let parts = compare(
            &candidate,
            &candidate,
            &Context {
                changed: &Default::default(),
                bars: &Bars::default(),
            },
        );
        assert_eq!(parts.totals.lower["failed"], 1.0);
        assert_eq!(parts.totals.higher["cases"], 2.0);
    }
}
