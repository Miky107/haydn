//! JUnit XML: test cases keyed by class name and name. A report maps into
//! the case model, which holds every rule about cases.

use super::cases::{self, Case, Outcome, Results};
use super::xml::{self, Element};
use super::{Context, Parts};
use crate::Result;

pub use super::cases::{Added, Delta, Status, Worsened};

#[derive(Debug)]
pub struct Report {
    /// Every case by `classname` and `name`.
    pub(super) cases: Results,
}

impl Report {
    pub fn results(&self) -> &Results {
        &self.cases
    }
}

fn label(class: &str, name: &str) -> String {
    if class.is_empty() {
        name.to_owned()
    } else {
        format!("{class}::{name}")
    }
}

impl Report {
    /// The label of each case that failed or errored.
    pub fn failures(&self) -> Vec<String> {
        self.cases.failing()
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
    let mut cases = Vec::new();
    let mut pending: Vec<&Element> = vec![&root];
    while let Some(element) = pending.pop() {
        if element.name == "testcase" {
            let name = element
                .attribute("name")
                .ok_or("a testcase has no name attribute")?;
            cases.push(Case {
                name: label(element.attribute("classname").unwrap_or_default(), name),
                outcome: outcome_of(element),
            });
        } else {
            pending.extend(&element.children);
        }
    }
    Ok(Report {
        cases: Results::new(cases, None)?,
    })
}

fn outcome_of(case: &Element) -> Outcome {
    let mut outcome = Outcome::Pass;
    for child in &case.children {
        match child.name.as_str() {
            "failure" => return Outcome::Fail,
            "error" => return Outcome::Error,
            "skipped" => outcome = Outcome::Skip,
            _ => {}
        }
    }
    outcome
}

pub(super) fn compare(base: &Report, candidate: &Report, context: &Context<'_>) -> Parts {
    cases::compare(&base.cases, &candidate.cases, context).into_parts()
}

#[cfg(test)]
mod tests {
    use super::super::Delta as AnyDelta;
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
                quality: &Default::default(),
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
            quality: &Default::default(),
        };
        let parts = compare(&base, &candidate, &context);
        assert_eq!(parts.debts.len(), 1);
        assert_eq!(parts.debts[0].id, "junit:new");
        let lenient = Bars::new(std::collections::BTreeMap::from([(
            "junit_skipped".to_owned(),
            1.0,
        )]))
        .unwrap();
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
                quality: &Default::default(),
            },
        );
        assert_eq!(parts.totals.lower["failed"], 1.0);
        assert_eq!(parts.totals.higher["cases"], 2.0);
    }
}
