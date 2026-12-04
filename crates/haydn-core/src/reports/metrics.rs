//! Haydn's `metric_report` v1: scores per unit, keyed by path and symbol.
//!
//! ```json
//! {"schema_version": 1,
//!  "provider": {"name": "...", "version": "...", "method": "...", "configuration": "..."},
//!  "files": [{"path": "src/a", "units": [
//!    {"symbol": ["Outer", "inner"], "span": {...}, "scores": {"cyclomatic": 3}}]}]}
//! ```
//!
//! A report may also carry case-level results (ADR 0092): `"cases": [{"name":
//! "...", "outcome": "pass|fail|skip|error"}]` and `"run_count": N`. They map
//! into the case model that JUnit maps into, so any tool's output reaches
//! Haydn through a small wrapper with no dependence on JUnit. `files` may be
//! left out of a report that only carries cases.
//!
//! A score is any finite number the meter names; a lower one is better.
//! Haydn knows no language. It knows two score kinds by name, `cyclomatic`
//! and `crap`, only to give them a default bar. A unit's `span` says which
//! lines it covers; without one, a unit counts as touched whenever its file
//! changed.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::cases::{self, Case, Outcome, Results};
use super::{
    Context, Debt, Delta as AnyDelta, Improvements, Listing, Parts, Regression, Totals, WorstScore,
    lines,
};
use crate::Result;
use crate::repository::validate_path;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub name: String,
    pub version: String,
    pub method: String,
    pub configuration: String,
}

#[derive(Deserialize)]
struct Wire {
    schema_version: u32,
    provider: Provider,
    #[serde(default)]
    files: Option<Vec<WireFile>>,
    #[serde(default)]
    cases: Option<Vec<WireCase>>,
    #[serde(default)]
    run_count: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireCase {
    name: String,
    outcome: String,
}

#[derive(Deserialize)]
struct WireFile {
    path: String,
    units: Vec<WireUnit>,
}

#[derive(Deserialize)]
struct WireUnit {
    symbol: Vec<String>,
    #[serde(default)]
    span: Option<WireSpan>,
    scores: BTreeMap<String, f64>,
}

#[derive(Deserialize)]
struct WireSpan {
    start_line: u32,
    end_line: u32,
}

type Scores = BTreeMap<String, f64>;

#[derive(Debug)]
struct Measured {
    scores: Scores,
    span: Option<(u32, u32)>,
}

#[derive(Debug)]
pub struct Report {
    provider: Provider,
    units: BTreeMap<Unit, Measured>,
    /// The case-level results, when the report carries any.
    cases: Option<Results>,
}

impl Report {
    pub fn results(&self) -> Option<&Results> {
        self.cases.as_ref()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
pub struct Unit {
    pub path: String,
    pub symbol: Vec<String>,
}

impl Report {
    /// One line per unit with a score past its bar: the unit, the score
    /// and the bar.
    pub fn failures(&self, bars: &super::Bars) -> Vec<String> {
        let mut lines = Vec::new();
        for (unit, measured) in &self.units {
            for (name, score) in &measured.scores {
                if let Some(bar) = bars.score(name)
                    && *score > bar
                {
                    lines.push(format!("{} {name} {score} > {bar}", label(unit)));
                }
            }
        }
        lines
    }
}

pub fn parse(text: &str) -> Result<Report> {
    let wire: Wire = serde_json::from_str(text)?;
    if wire.schema_version != 1 {
        return Err("a metric report declares schema_version 1".into());
    }
    for tag in [
        &wire.provider.name,
        &wire.provider.version,
        &wire.provider.method,
        &wire.provider.configuration,
    ] {
        if !crate::cases::valid_tag(tag) {
            return Err(
                "a metric report names its provider, version, method and configuration".into(),
            );
        }
    }
    if wire.files.is_none() && wire.cases.is_none() && wire.run_count.is_none() {
        return Err("a metric report carries files, cases or a run count".into());
    }
    let cases = if wire.cases.is_some() || wire.run_count.is_some() {
        let listed = wire.cases.unwrap_or_default().into_iter().map(|case| {
            if case.name.is_empty() || case.name.chars().any(char::is_control) {
                return Err(format!("a case has the invalid name {:?}", case.name));
            }
            let outcome = Outcome::parse(&case.outcome).ok_or_else(|| {
                format!(
                    "case {} has the outcome {:?}; use pass, fail, skip or error",
                    case.name, case.outcome
                )
            })?;
            Ok(Case {
                name: case.name,
                outcome,
            })
        });
        Some(Results::new(
            listed.collect::<std::result::Result<Vec<_>, String>>()?,
            wire.run_count,
        )?)
    } else {
        None
    };
    let mut paths = BTreeSet::new();
    let mut units = BTreeMap::new();
    for file in wire.files.unwrap_or_default() {
        validate_path(&file.path)?;
        if !paths.insert(file.path.clone()) {
            return Err(format!("duplicate metric file {}", file.path).into());
        }
        for unit in file.units {
            if unit.symbol.is_empty() || unit.symbol.iter().any(String::is_empty) {
                return Err(format!("a unit of {} has an empty symbol", file.path).into());
            }
            if unit.scores.is_empty() || unit.scores.keys().any(String::is_empty) {
                return Err(format!("a unit of {} has no named scores", file.path).into());
            }
            if unit.scores.values().any(|score| !score.is_finite()) {
                return Err(
                    format!("a unit of {} has a score that is not finite", file.path).into(),
                );
            }
            let key = Unit {
                path: file.path.clone(),
                symbol: unit.symbol,
            };
            let span = match unit.span {
                Some(span) if span.start_line > span.end_line || span.start_line == 0 => {
                    return Err(format!("unit {} has an invalid span", label(&key)).into());
                }
                span => span.map(|span| (span.start_line, span.end_line)),
            };
            let measured = Measured {
                scores: unit.scores,
                span,
            };
            if units.insert(key.clone(), measured).is_some() {
                return Err(format!("duplicate unit {}", label(&key)).into());
            }
        }
    }
    Ok(Report {
        provider: wire.provider,
        units,
        cases,
    })
}

impl Report {
    /// Every unit's score named `name`, by the unit's label
    /// (`path::symbol::path`); a unit without that score is left out.
    pub fn scores_named(&self, name: &str) -> BTreeMap<String, f64> {
        self.units
            .iter()
            .filter_map(|(unit, measured)| {
                measured.scores.get(name).map(|score| (label(unit), *score))
            })
            .collect()
    }

    /// How many units the report measures.
    pub fn unit_count(&self) -> usize {
        self.units.len()
    }
}

/// Scores that measure how well tests cover code, which the adapter shell is
/// exempt from.
fn coverage_derived(name: &str) -> bool {
    name == "crap"
        || ["coverage", "mutation", "uncovered"]
            .iter()
            .any(|kind| name.starts_with(kind))
}

fn label(unit: &Unit) -> String {
    format!("{}::{}", unit.path, unit.symbol.join("::"))
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Delta {
    /// Units on both sides whose scores differ.
    pub changed: Listing<Changed>,
    pub added: Listing<Present>,
    pub removed: Listing<Present>,
    pub unchanged: usize,
    /// The largest score the base report holds, by score name: what a new
    /// unit is measured against.
    pub base_largest: BTreeMap<String, f64>,
    /// The cases' delta, when both reports carry cases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cases: Option<cases::Delta>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Changed {
    #[serde(flatten)]
    pub unit: Unit,
    pub scores: BTreeMap<String, Change>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Change {
    pub base: Option<f64>,
    pub candidate: Option<f64>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Present {
    #[serde(flatten)]
    pub unit: Unit,
    pub scores: Scores,
}

/// Whether the change touched the unit: its file changed and, when it has a
/// span, the span meets a changed line.
fn touched(unit: &Unit, measured: &Measured, changed: &lines::Changed) -> bool {
    changed.get(&unit.path).is_some_and(|ranges| {
        measured
            .span
            .is_none_or(|(start, end)| lines::intersects(ranges, start, end))
    })
}

/// `Err` when the reports come from different meters.
pub(super) fn compare(
    base: &Report,
    candidate: &Report,
    context: &Context<'_>,
) -> std::result::Result<Parts, String> {
    if base.provider != candidate.provider {
        return Err(format!(
            "the base report comes from {} {} ({}, {}) and the candidate report from {} {} ({}, {})",
            base.provider.name,
            base.provider.version,
            base.provider.method,
            base.provider.configuration,
            candidate.provider.name,
            candidate.provider.version,
            candidate.provider.method,
            candidate.provider.configuration,
        ));
    }
    let mut base_largest: BTreeMap<String, f64> = BTreeMap::new();
    for measured in base.units.values() {
        for (name, score) in &measured.scores {
            let largest = base_largest.entry(name.clone()).or_insert(*score);
            *largest = largest.max(*score);
        }
    }
    let (mut changed, mut added, mut removed, mut unchanged) =
        (Vec::new(), Vec::new(), Vec::new(), 0);
    let mut regressions = Vec::new();
    let mut units_improved = 0;
    for (unit, before) in &base.units {
        let Some(after) = candidate.units.get(unit) else {
            removed.push(Present {
                unit: unit.clone(),
                scores: before.scores.clone(),
            });
            continue;
        };
        let (before, after) = (&before.scores, &after.scores);
        let mut differences = BTreeMap::new();
        let mut better = false;
        for name in before.keys().chain(after.keys()).collect::<BTreeSet<_>>() {
            let (was, now) = (before.get(name), after.get(name));
            if was == now {
                continue;
            }
            match (was, now) {
                (Some(was), Some(now)) if now > was => regressions.push(Regression::new(
                    label(unit),
                    "score_increased",
                    format!("{name} went from {was} to {now}"),
                )),
                (Some(was), Some(now)) if now < was => better = true,
                (Some(was), None) => regressions.push(Regression::new(
                    label(unit),
                    "score_missing",
                    format!("the candidate report no longer gives {name}, which was {was}"),
                )),
                _ => {}
            }
            differences.insert(
                name.clone(),
                Change {
                    base: was.copied(),
                    candidate: now.copied(),
                },
            );
        }
        if differences.is_empty() {
            unchanged += 1;
        } else {
            units_improved += usize::from(better);
            changed.push(Changed {
                unit: unit.clone(),
                scores: differences,
            });
        }
    }
    for (unit, measured) in &candidate.units {
        if base.units.contains_key(unit) {
            continue;
        }
        for (name, score) in &measured.scores {
            if base_largest
                .get(name)
                .is_some_and(|largest| score > largest)
            {
                regressions.push(Regression::new(
                    label(unit),
                    "new_unit_above_base_largest",
                    format!(
                        "{name} is {score}, above the largest base score {}",
                        base_largest[name]
                    ),
                ));
            }
        }
        added.push(Present {
            unit: unit.clone(),
            scores: measured.scores.clone(),
        });
    }
    // The bar: a touched unit is at or under it, or better than on base.
    // A score with no bar owes nothing here; the regression rule holds it.
    let mut debts = Vec::new();
    let mut worst: BTreeMap<&str, (Option<f64>, f64)> = BTreeMap::new();
    for (unit, measured) in &candidate.units {
        if !touched(unit, measured, context.changed) {
            continue;
        }
        let earlier = base.units.get(unit).map(|before| &before.scores);
        for (name, now) in &measured.scores {
            let was = earlier.and_then(|scores| scores.get(name)).copied();
            let slot = worst.entry(name).or_insert((None, f64::MIN));
            slot.1 = slot.1.max(*now);
            if let Some(was) = was {
                slot.0 = Some(slot.0.map_or(was, |seen| seen.max(was)));
            }
            let Some(bar) = context.bars.score(name) else {
                continue;
            };
            // Adapter code is judged by running the real artifact, not by
            // coverage or mutation bars (ADR 0099).
            if coverage_derived(name) && context.quality.exempt(&unit.path) {
                continue;
            }
            // Uncovered sites owe no improvement, only no new ones.
            let held = name == super::UNCOVERED && was.is_some_and(|was| *now <= was);
            if *now <= bar || held || was.is_some_and(|was| *now < was) {
                continue;
            }
            debts.push(Debt {
                id: format!("metrics:{}::{name}", label(unit)),
                unit: label(unit),
                detail: match was {
                    Some(was) => {
                        format!("{name} is {now}, above the bar {bar} and not below {was} on base")
                    }
                    None => format!("{name} is {now} in a new unit, above the bar {bar}"),
                },
                value: now.to_string(),
            });
        }
    }
    let worst_touched = worst
        .into_iter()
        .filter_map(|(name, (before, after))| {
            before
                .filter(|before| after < *before)
                .map(|before| WorstScore {
                    score: name.to_owned(),
                    before,
                    after,
                })
        })
        .collect();
    let mut totals = Totals::default();
    for measured in candidate.units.values() {
        for (name, score) in &measured.scores {
            let slot = totals
                .lower
                .entry(format!("worst {name}"))
                .or_insert(*score);
            *slot = slot.max(*score);
        }
    }
    let mut parts = Parts {
        delta: AnyDelta::Metrics(Delta {
            changed: Listing::new(changed),
            added: Listing::new(added),
            removed: Listing::new(removed),
            unchanged,
            base_largest,
            cases: None,
        }),
        regressions,
        debts,
        improvements: Improvements {
            worst_touched,
            units_improved,
            ..Improvements::default()
        },
        totals,
    };
    if let (Some(base), Some(candidate)) = (&base.cases, &candidate.cases) {
        let found = cases::compare(base, candidate, context);
        if let AnyDelta::Metrics(delta) = &mut parts.delta {
            delta.cases = Some(found.delta);
        }
        parts.regressions.extend(found.regressions);
        parts.debts.extend(found.debts);
        parts.improvements.cases_added = found.improvements.cases_added;
        parts.improvements.cases_fixed = found.improvements.cases_fixed;
        parts.totals.lower.extend(found.totals.lower);
        parts.totals.higher.extend(found.totals.higher);
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use crate::reports::Bars;
    use serde_json::json;

    use super::*;

    fn report(units: serde_json::Value) -> Report {
        report_from("meter", units)
    }

    fn report_from(name: &str, units: serde_json::Value) -> Report {
        parse(
            &json!({"schema_version": 1,
                "provider": {"name": name, "version": "1", "method": "m", "configuration": "c"},
                "files": [{"path": "src/a", "units": units}]})
            .to_string(),
        )
        .unwrap()
    }

    fn unit(symbol: &str, cyclomatic: u32) -> serde_json::Value {
        json!({"symbol": [symbol], "scores": {"cyclomatic": cyclomatic}})
    }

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

    fn regressed(base: &Report, candidate: &Report) -> Vec<String> {
        run(base, candidate, &Default::default())
            .regressions
            .into_iter()
            .map(|regression| regression.reason)
            .collect()
    }

    #[test]
    fn new_uncovered_mutation_sites_on_a_touched_unit_are_debt_and_old_ones_are_not() {
        let unit = |symbol: &str, uncovered: u32| {
            json!({"symbol": [symbol], "span": {"start_line": 1, "end_line": 9},
                   "scores": {"uncovered_sites": uncovered}})
        };
        let touched: lines::Changed = [("src/a".to_owned(), vec![(1, 9)])].into();
        let base = report(json!([unit("held", 2), unit("grows", 0)]));
        let same = run(
            &base,
            &report(json!([unit("held", 2), unit("grows", 0)])),
            &touched,
        );
        assert!(same.debts.is_empty(), "{:?}", same.debts);
        let worse = run(
            &base,
            &report(json!([unit("held", 2), unit("grows", 1)])),
            &touched,
        );
        assert_eq!(worse.debts.len(), 1);
        assert!(worse.debts[0].unit.ends_with("grows"));
        let new = run(
            &base,
            &report(json!([unit("held", 2), unit("grows", 0), unit("fresh", 1)])),
            &touched,
        );
        assert_eq!(new.debts.len(), 1);
    }

    #[test]
    fn a_higher_score_on_a_unit_both_sides_have_is_a_regression() {
        let base = report(json!([unit("f", 3), unit("g", 5)]));
        assert_eq!(
            regressed(&base, &report(json!([unit("f", 4), unit("g", 2)]))),
            ["score_increased"]
        );
        let AnyDelta::Metrics(delta) = run(
            &base,
            &report(json!([unit("f", 3), unit("g", 2)])),
            &Default::default(),
        )
        .delta
        else {
            panic!()
        };
        assert_eq!((delta.changed.count, delta.unchanged), (1, 1));
    }

    #[test]
    fn a_new_unit_is_judged_against_the_largest_base_score() {
        let base = report(json!([unit("f", 3), unit("g", 5)]));
        assert!(
            regressed(
                &base,
                &report(json!([unit("f", 3), unit("g", 5), unit("h", 5)]))
            )
            .is_empty()
        );
        assert_eq!(
            regressed(
                &base,
                &report(json!([unit("f", 3), unit("g", 5), unit("h", 6)]))
            ),
            ["new_unit_above_base_largest"]
        );
    }

    #[test]
    fn a_removed_unit_is_no_regression_and_a_dropped_score_is() {
        let base = report(json!([unit("f", 3), unit("g", 5)]));
        let parts = run(&base, &report(json!([unit("f", 3)])), &Default::default());
        let AnyDelta::Metrics(delta) = parts.delta else {
            panic!()
        };
        assert!((delta.removed.count, parts.regressions.len()) == (1, 0));
        let bare = report(json!([{"symbol": ["f"], "scores": {"other": 1}}, unit("g", 5)]));
        assert_eq!(regressed(&base, &bare), ["score_missing"]);
    }

    #[test]
    fn units_are_keyed_by_path_and_symbol() {
        let base = parse(
            &json!({"schema_version": 1,
                "provider": {"name": "m", "version": "1", "method": "m", "configuration": "c"},
                "files": [{"path": "a", "units": [unit("f", 1)]}, {"path": "b", "units": [unit("f", 9)]}]})
            .to_string(),
        )
        .unwrap();
        assert_eq!(base.units.len(), 2);
    }

    #[test]
    fn another_meter_is_not_comparable() {
        let base = report(json!([unit("f", 3)]));
        assert!(
            compare(
                &base,
                &report_from("other", json!([unit("f", 3)])),
                &Context {
                    changed: &Default::default(),
                    bars: &Default::default(),
                    quality: &Default::default(),
                }
            )
            .is_err()
        );
    }

    #[test]
    fn malformed_reports_are_refused() {
        for bad in [
            json!({"schema_version": 2}),
            json!({"schema_version": 1, "provider": {"name": "", "version": "1", "method": "m", "configuration": "c"}, "files": []}),
        ] {
            assert!(parse(&bad.to_string()).is_err());
        }
        let duplicate = json!([unit("f", 1), unit("f", 2)]);
        let wire = json!({"schema_version": 1,
            "provider": {"name": "m", "version": "1", "method": "m", "configuration": "c"},
            "files": [{"path": "a", "units": duplicate}]});
        assert!(parse(&wire.to_string()).is_err());
    }

    fn spanned(symbol: &str, start: u32, end: u32, cyclomatic: u32) -> serde_json::Value {
        json!({"symbol": [symbol], "span": {"start_line": start, "end_line": end},
               "scores": {"cyclomatic": cyclomatic, "other": 99}})
    }

    #[test]
    fn a_touched_unit_over_the_bar_owes_improvement_unless_it_got_better() {
        let base = report(json!([spanned("f", 1, 9, 14), spanned("g", 10, 19, 14)]));
        // f is edited and unchanged at 14: debt. g is untouched: no debt.
        let changed = lines::Changed::from([("src/a".to_owned(), vec![(3, 3)])]);
        let parts = run(&base, &base, &changed);
        assert_eq!(parts.debts.len(), 1);
        assert_eq!(parts.debts[0].id, "metrics:src/a::f::cyclomatic");
        // Better than base, though still over the bar: met.
        let better = report(json!([spanned("f", 1, 9, 12), spanned("g", 10, 19, 14)]));
        let parts = run(&base, &better, &changed);
        assert!(parts.debts.is_empty());
        assert_eq!(parts.improvements.worst_touched[0].before, 14.0);
        assert_eq!(parts.improvements.worst_touched[0].after, 12.0);
        // At the bar: met.
        let low = report(json!([spanned("f", 1, 9, 10), spanned("g", 10, 19, 14)]));
        assert!(run(&base, &low, &changed).debts.is_empty());
    }

    #[test]
    fn an_adapter_path_is_exempt_from_the_coverage_bar_but_not_the_complexity_bar() {
        let measured = |score: &str| {
            json!([{"symbol": ["f"], "span": {"start_line": 1, "end_line": 9},
                    "scores": {score: 14}}])
        };
        let changed = lines::Changed::from([("src/a".to_owned(), vec![(3, 3)])]);
        let policy = crate::quality::Policy::new(
            None,
            Some(&crate::quality::QualityTable {
                adapters: vec!["src/**".into()],
            }),
        )
        .unwrap();
        let debts = |score: &str, quality: &crate::quality::Policy| {
            let base = report(measured(score));
            compare(
                &base,
                &base,
                &Context {
                    changed: &changed,
                    bars: &Default::default(),
                    quality,
                },
            )
            .unwrap()
            .debts
            .len()
        };
        assert_eq!(debts("crap", &Default::default()), 1);
        assert_eq!(debts("crap", &policy), 0);
        assert_eq!(debts("cyclomatic", &policy), 1);
    }

    #[test]
    fn a_score_without_a_bar_owes_nothing_beyond_the_regression_rule() {
        let base = report(json!([spanned("f", 1, 9, 5)]));
        let changed = lines::Changed::from([("src/a".to_owned(), vec![(1, 9)])]);
        // `other` is 99 on both sides: no bar, so no debt, and no regression.
        let parts = run(&base, &base, &changed);
        assert!(parts.debts.is_empty() && parts.regressions.is_empty());
    }

    #[test]
    fn a_new_unit_must_be_under_the_bar() {
        let base = report(json!([spanned("f", 1, 9, 30)]));
        let candidate = report(json!([spanned("f", 1, 9, 30), spanned("n", 10, 19, 12)]));
        let changed = lines::Changed::from([("src/a".to_owned(), vec![(10, 19)])]);
        let parts = run(&base, &candidate, &changed);
        assert_eq!(parts.debts.len(), 1);
        assert!(parts.debts[0].detail.contains("new unit"));
    }

    #[test]
    fn a_repository_bar_overrides_the_default() {
        let candidate = report(json!([spanned("f", 1, 9, 14)]));
        let changed = lines::Changed::from([("src/a".to_owned(), vec![(1, 9)])]);
        let lenient = Bars::new(BTreeMap::from([("cyclomatic".to_owned(), 15.0)])).unwrap();
        let context = Context {
            changed: &changed,
            bars: &lenient,
            quality: &Default::default(),
        };
        assert!(
            compare(&candidate, &candidate, &context)
                .unwrap()
                .debts
                .is_empty()
        );
        assert!(Bars::new(BTreeMap::from([("x".to_owned(), -1.0)])).is_err());
    }
}
