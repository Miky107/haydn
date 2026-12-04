//! Haydn's `metric_report` v1: scores per unit, keyed by path and symbol.
//!
//! ```json
//! {"schema_version": 1,
//!  "provider": {"name": "...", "version": "...", "method": "...", "configuration": "..."},
//!  "files": [{"path": "src/a", "units": [
//!    {"symbol": ["Outer", "inner"], "span": {...}, "scores": {"cyclomatic": 3}}]}]}
//! ```
//!
//! A score is any finite number the meter names; a lower one is better.
//! Haydn knows no score by name and no language.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Listing, Regression};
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
    files: Vec<WireFile>,
}

#[derive(Deserialize)]
struct WireFile {
    path: String,
    units: Vec<WireUnit>,
}

#[derive(Deserialize)]
struct WireUnit {
    symbol: Vec<String>,
    scores: BTreeMap<String, f64>,
}

type Scores = BTreeMap<String, f64>;

#[derive(Debug)]
pub struct Report {
    provider: Provider,
    units: BTreeMap<Unit, Scores>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
pub struct Unit {
    pub path: String,
    pub symbol: Vec<String>,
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
    let mut paths = BTreeSet::new();
    let mut units = BTreeMap::new();
    for file in wire.files {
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
            if units.insert(key.clone(), unit.scores).is_some() {
                return Err(format!("duplicate unit {}", label(&key)).into());
            }
        }
    }
    Ok(Report {
        provider: wire.provider,
        units,
    })
}

fn label(unit: &Unit) -> String {
    format!("{}::{}", unit.path, unit.symbol.join("::"))
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Delta {
    /// Units on both sides whose scores differ.
    pub changed: Listing<Changed>,
    pub added: Listing<Present>,
    pub removed: Listing<Present>,
    pub unchanged: usize,
    /// The largest score the base report holds, by score name: what a new
    /// unit is measured against.
    pub base_largest: BTreeMap<String, f64>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Changed {
    #[serde(flatten)]
    pub unit: Unit,
    pub scores: BTreeMap<String, Change>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Change {
    pub base: Option<f64>,
    pub candidate: Option<f64>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Present {
    #[serde(flatten)]
    pub unit: Unit,
    pub scores: Scores,
}

/// `Err` when the reports come from different meters.
pub(super) fn compare(
    base: &Report,
    candidate: &Report,
) -> std::result::Result<(Delta, Vec<Regression>), String> {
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
    for scores in base.units.values() {
        for (name, score) in scores {
            let largest = base_largest.entry(name.clone()).or_insert(*score);
            *largest = largest.max(*score);
        }
    }
    let (mut changed, mut added, mut removed, mut unchanged) =
        (Vec::new(), Vec::new(), Vec::new(), 0);
    let mut regressions = Vec::new();
    for (unit, before) in &base.units {
        let Some(after) = candidate.units.get(unit) else {
            removed.push(Present {
                unit: unit.clone(),
                scores: before.clone(),
            });
            continue;
        };
        let mut differences = BTreeMap::new();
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
            changed.push(Changed {
                unit: unit.clone(),
                scores: differences,
            });
        }
    }
    for (unit, scores) in &candidate.units {
        if base.units.contains_key(unit) {
            continue;
        }
        for (name, score) in scores {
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
            scores: scores.clone(),
        });
    }
    Ok((
        Delta {
            changed: Listing::new(changed),
            added: Listing::new(added),
            removed: Listing::new(removed),
            unchanged,
            base_largest,
        },
        regressions,
    ))
}

#[cfg(test)]
mod tests {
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

    fn regressed(base: &Report, candidate: &Report) -> Vec<String> {
        compare(base, candidate)
            .unwrap()
            .1
            .into_iter()
            .map(|regression| regression.reason)
            .collect()
    }

    #[test]
    fn a_higher_score_on_a_unit_both_sides_have_is_a_regression() {
        let base = report(json!([unit("f", 3), unit("g", 5)]));
        assert_eq!(
            regressed(&base, &report(json!([unit("f", 4), unit("g", 2)]))),
            ["score_increased"]
        );
        let (delta, _) = compare(&base, &report(json!([unit("f", 3), unit("g", 2)]))).unwrap();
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
        let (delta, regressions) = compare(&base, &report(json!([unit("f", 3)]))).unwrap();
        assert!((delta.removed.count, regressions.len()) == (1, 0));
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
        assert!(compare(&base, &report_from("other", json!([unit("f", 3)]))).is_err());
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
}
