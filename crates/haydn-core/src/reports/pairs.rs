//! Duplicate pairs (ADR 0099): two regions of code a tool found alike. Any
//! tool can print the format; Haydn detects no duplication itself.
//!
//! ```json
//! {"schema_version": 1, "tool": {"name": "dup", "version": "1"},
//!  "pairs": [{"a": {"path": "src/x", "start_line": 3, "end_line": 20},
//!             "b": {"path": "src/y", "start_line": 8, "end_line": 25},
//!             "size": {"unit": "lines", "value": 18}}]}
//! ```
//!
//! A pair is the same pair on both trees by its optional `id`, otherwise by
//! the tool, the two paths and the size, never by line numbers, so code that
//! moves does not become a new pair. The gate fails only for a new pair with
//! a region on lines the change touched; an old pair is reported and never
//! blocks.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Context, Delta as AnyDelta, Improvements, Listing, Parts, Regression, lines};
use crate::Result;

#[derive(Debug)]
pub struct Report {
    tool: String,
    /// Pairs by identity; equal identities are counted, not merged.
    pairs: BTreeMap<String, Vec<Pair>>,
}

/// One region of a pair.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Region {
    pub path: String,
    pub start_line: u32,
    pub end_line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Size {
    /// `lines` or `tokens`.
    pub unit: String,
    pub value: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Pair {
    /// The tool's own identity for the pair, which survives edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub a: Region,
    pub b: Region,
    pub size: Size,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema_version: u32,
    tool: Tool,
    pairs: Vec<Pair>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tool {
    name: String,
    #[serde(default)]
    #[allow(dead_code)]
    version: Option<String>,
}

pub fn parse(text: &str) -> Result<Report> {
    let document: Document = serde_json::from_str(text)
        .map_err(|error| format!("a duplicate pairs report is not valid: {error}"))?;
    if document.schema_version != 1 {
        return Err("a duplicate pairs report declares schema_version 1".into());
    }
    if document.tool.name.trim().is_empty() {
        return Err("a duplicate pairs report names its tool in tool.name".into());
    }
    let mut pairs: BTreeMap<String, Vec<Pair>> = BTreeMap::new();
    for pair in document.pairs {
        for region in [&pair.a, &pair.b] {
            if region.path.is_empty()
                || region.start_line == 0
                || region.end_line < region.start_line
            {
                return Err(format!(
                    "a duplicate pair region needs a path and 1 <= start_line <= end_line: {}:{}-{}",
                    region.path, region.start_line, region.end_line
                )
                .into());
            }
        }
        if !matches!(pair.size.unit.as_str(), "lines" | "tokens") {
            return Err("a duplicate pair size unit is lines or tokens".into());
        }
        pairs
            .entry(identity(&document.tool.name, &pair))
            .or_default()
            .push(pair);
    }
    Ok(Report {
        tool: document.tool.name,
        pairs,
    })
}

fn identity(tool: &str, pair: &Pair) -> String {
    if let Some(id) = &pair.id {
        return format!("{tool}\u{1f}id={id}");
    }
    let mut paths = [pair.a.path.as_str(), pair.b.path.as_str()];
    paths.sort_unstable();
    format!(
        "{tool}\u{1f}{}\u{1f}{}\u{1f}{} {}",
        paths[0], paths[1], pair.size.value, pair.size.unit
    )
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct Delta {
    /// Pairs only the candidate reports.
    pub new: Listing<Pair>,
    /// Pairs only the base reports.
    pub fixed: Listing<Pair>,
    /// Pairs both trees report: shown, never a block.
    pub old: Listing<Pair>,
}

fn path_of(path: &str) -> &str {
    path.trim_start_matches("./")
}

/// Whether a region meets lines the change touched in its file.
fn touches(region: &Region, changed: &lines::Changed) -> bool {
    changed
        .get(path_of(&region.path))
        .is_some_and(|ranges| lines::intersects(ranges, region.start_line, region.end_line))
}

/// Whether either region of the pair sits on touched lines.
pub fn touched(pair: &Pair, changed: &lines::Changed) -> bool {
    touches(&pair.a, changed) || touches(&pair.b, changed)
}

/// `Err` when the two reports come from different tools.
pub(super) fn compare(
    base: &Report,
    candidate: &Report,
    context: &Context<'_>,
) -> std::result::Result<Parts, String> {
    if base.tool != candidate.tool {
        return Err(format!(
            "the base report comes from {:?} and the candidate report from {:?}",
            base.tool, candidate.tool
        ));
    }
    let (mut new, mut fixed, mut old) = (Vec::new(), Vec::new(), Vec::new());
    for key in base
        .pairs
        .keys()
        .chain(candidate.pairs.keys())
        .collect::<BTreeSet<_>>()
    {
        let before = base.pairs.get(key).map_or(&[][..], Vec::as_slice);
        let after = candidate.pairs.get(key).map_or(&[][..], Vec::as_slice);
        old.extend(after.iter().take(before.len()).cloned());
        new.extend(after.iter().skip(before.len()).cloned());
        fixed.extend(before.iter().skip(after.len()).cloned());
    }
    let regressions = new
        .iter()
        .filter(|pair| touched(pair, context.changed))
        .map(|pair| {
            Regression::new(
                format!(
                    "{}:{}-{} ~ {}:{}-{}",
                    pair.a.path,
                    pair.a.start_line,
                    pair.a.end_line,
                    pair.b.path,
                    pair.b.start_line,
                    pair.b.end_line
                ),
                "new_duplicate",
                format!(
                    "{} {} duplicated on lines the change touches",
                    pair.size.value, pair.size.unit
                ),
            )
        })
        .collect();
    let improvements = Improvements {
        results_fixed: fixed.len(),
        ..Improvements::default()
    };
    Ok(Parts {
        delta: AnyDelta::Duplicates(Delta {
            new: Listing::new(new),
            fixed: Listing::new(fixed),
            old: Listing::new(old),
        }),
        regressions,
        debts: Vec::new(),
        improvements,
        totals: Default::default(),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn pair(a: (&str, u32, u32), b: (&str, u32, u32), size: u64) -> serde_json::Value {
        json!({"a": {"path": a.0, "start_line": a.1, "end_line": a.2},
               "b": {"path": b.0, "start_line": b.1, "end_line": b.2},
               "size": {"unit": "lines", "value": size}})
    }

    fn report(tool: &str, pairs: serde_json::Value) -> Report {
        parse(&json!({"schema_version": 1, "tool": {"name": tool}, "pairs": pairs}).to_string())
            .unwrap()
    }

    fn run(
        base: &Report,
        candidate: &Report,
        changed: &lines::Changed,
    ) -> (Delta, Vec<Regression>) {
        let parts = compare(
            base,
            candidate,
            &Context {
                changed,
                bars: &Default::default(),
                quality: &Default::default(),
            },
        )
        .unwrap();
        let AnyDelta::Duplicates(delta) = parts.delta else {
            panic!()
        };
        (delta, parts.regressions)
    }

    #[test]
    fn an_old_pair_is_reported_and_never_blocks_even_on_touched_lines() {
        let old = json!([pair(("a.x", 1, 10), ("b.x", 1, 10), 10)]);
        let changed = lines::Changed::from([("a.x".to_owned(), vec![(1, 99)])]);
        let (delta, regressions) = run(&report("d", old.clone()), &report("d", old), &changed);
        assert!(regressions.is_empty());
        assert_eq!((delta.old.count, delta.new.count), (1, 0));
    }

    #[test]
    fn a_moved_old_pair_is_still_old() {
        let base = report("d", json!([pair(("a.x", 1, 10), ("b.x", 1, 10), 10)]));
        let moved = report("d", json!([pair(("a.x", 41, 50), ("b.x", 5, 14), 10)]));
        let (delta, regressions) = run(&base, &moved, &Default::default());
        assert!(regressions.is_empty());
        assert_eq!(
            (delta.old.count, delta.new.count, delta.fixed.count),
            (1, 0, 0)
        );
    }

    #[test]
    fn a_new_pair_blocks_only_when_a_region_touches_added_lines() {
        let base = report("d", json!([]));
        let candidate = report("d", json!([pair(("a.x", 5, 20), ("b.x", 30, 45), 16)]));
        let on_a = lines::Changed::from([("a.x".to_owned(), vec![(18, 22)])]);
        let (delta, regressions) = run(&base, &candidate, &on_a);
        assert_eq!((delta.new.count, regressions.len()), (1, 1));
        assert_eq!(regressions[0].reason, "new_duplicate");
        let on_b = lines::Changed::from([("b.x".to_owned(), vec![(45, 46)])]);
        assert_eq!(run(&base, &candidate, &on_b).1.len(), 1);
        let elsewhere = lines::Changed::from([("a.x".to_owned(), vec![(30, 40)])]);
        let (delta, regressions) = run(&base, &candidate, &elsewhere);
        assert_eq!((delta.new.count, regressions.len()), (1, 0));
    }

    #[test]
    fn a_fixed_pair_is_improvement_and_a_second_instance_is_new() {
        let one = pair(("a.x", 1, 5), ("b.x", 1, 5), 5);
        let (delta, _) = run(
            &report("d", json!([one.clone()])),
            &report("d", json!([])),
            &Default::default(),
        );
        assert_eq!(delta.fixed.count, 1);
        let (delta, _) = run(
            &report("d", json!([one.clone()])),
            &report("d", json!([one.clone(), one])),
            &Default::default(),
        );
        assert_eq!((delta.new.count, delta.old.count), (1, 1));
    }

    #[test]
    fn different_tools_and_malformed_reports_do_not_compare() {
        let context = Context {
            changed: &Default::default(),
            bars: &Default::default(),
            quality: &Default::default(),
        };
        assert!(compare(&report("d", json!([])), &report("e", json!([])), &context).is_err());
        assert!(parse("{\"schema_version\":2,\"tool\":{\"name\":\"d\"},\"pairs\":[]}").is_err());
        let bad = json!([pair(("a.x", 9, 3), ("b.x", 1, 2), 3)]);
        assert!(
            parse(&json!({"schema_version": 1, "tool": {"name": "d"}, "pairs": bad}).to_string())
                .is_err()
        );
    }
}
