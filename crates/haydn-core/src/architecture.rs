//! The dependency rule as data (ADR 0100). Policy declares levels, a design
//! proposes its edges, and a tool may emit the edges the code has. Haydn
//! flags every edge that runs from a higher level to a lower one. It never
//! extracts a dependency itself: that depends on the language.
//!
//! A higher number is a more inner, more stable level. A source may depend
//! on its own level or on an inner one, so an edge from a higher level to a
//! lower level is the violation.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::graph::literal_prefix;

/// `[architecture]`: the levels of the code, as path globs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Architecture {
    /// Glob to level number. The most specific glob that holds a path
    /// decides its level.
    #[serde(default)]
    pub levels: BTreeMap<String, i64>,
}

impl Architecture {
    pub fn is_default(&self) -> bool {
        self.levels.is_empty()
    }

    pub fn check(&self) -> std::result::Result<(), String> {
        for glob in self.levels.keys() {
            crate::graph::check_glob(glob)
                .map_err(|reason| format!("[architecture] levels {glob:?}: {reason}"))?;
        }
        Ok(())
    }

    /// The level of a path or a glob: that of the most specific level glob
    /// that holds the whole of it. `None` when no level glob does.
    pub fn level_of(&self, endpoint: &str) -> Option<i64> {
        let inside = literal_prefix(endpoint);
        let inside: Vec<&str> = inside.split('/').collect();
        self.levels
            .iter()
            .filter_map(|(glob, level)| {
                let outer = literal_prefix(glob);
                let outer: Vec<&str> = outer.split('/').collect();
                (inside.len() >= outer.len() && inside[..outer.len()] == outer[..])
                    .then_some((outer.len(), *level))
            })
            .max_by_key(|(depth, _)| *depth)
            .map(|(_, level)| level)
    }
}

/// One dependency: `from` depends on `to`. Each end is a glob, a path, or
/// the name of a proposed component.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    pub from: String,
    pub to: String,
}

/// A component a design proposes. It has a glob, to take that glob's level,
/// or a level of its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glob: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<i64>,
}

/// The edges a design proposes, as the design record carries them.
///
/// ```json
/// {"components": [{"name": "importer", "level": 2}],
///  "edges": [{"from": "importer", "to": "src/core/**"}]}
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Proposed {
    #[serde(default)]
    pub components: Vec<Component>,
    #[serde(default)]
    pub edges: Vec<Edge>,
}

/// The edges a tool found in the code, with the tool's name. Haydn reads
/// them and extracts nothing.
///
/// ```json
/// {"tool": "depgraph 2.1", "edges": [{"from": "src/a/x", "to": "src/b/y"}]}
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Emitted {
    pub tool: String,
    pub edges: Vec<Edge>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Violation {
    pub from: String,
    pub to: String,
    pub from_level: i64,
    pub to_level: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Report {
    /// The edges whose two ends have a level.
    pub checked: usize,
    pub violations: Vec<Violation>,
    /// Edges with an end that has no level: nothing was checked for them.
    pub unleveled: Vec<Edge>,
    /// Where the edges came from: a design, or the tool that emitted them.
    pub source: String,
}

fn judge(edges: &[Edge], level: &dyn Fn(&str) -> Option<i64>, source: String) -> Report {
    let mut report = Report {
        source,
        ..Report::default()
    };
    for edge in edges {
        match (level(&edge.from), level(&edge.to)) {
            (Some(from_level), Some(to_level)) => {
                report.checked += 1;
                if from_level > to_level {
                    report.violations.push(Violation {
                        from: edge.from.clone(),
                        to: edge.to.clone(),
                        from_level,
                        to_level,
                    });
                }
            }
            _ => report.unleveled.push(edge.clone()),
        }
    }
    report
}

/// A design's edges against the levels. A named component takes its own
/// level, or its glob's; any other end is a glob.
pub fn check_proposed(
    architecture: &Architecture,
    proposed: &Proposed,
) -> std::result::Result<Report, String> {
    let mut named: BTreeMap<&str, Option<i64>> = BTreeMap::new();
    for component in &proposed.components {
        let level = match (&component.level, &component.glob) {
            (Some(_), Some(_)) => {
                return Err(format!(
                    "component {} has a level and a glob: give one",
                    component.name
                ));
            }
            (Some(level), None) => Some(*level),
            (None, Some(glob)) => architecture.level_of(glob),
            (None, None) => None,
        };
        if named.insert(component.name.as_str(), level).is_some() {
            return Err(format!("component {} is declared twice", component.name));
        }
    }
    let level = |end: &str| match named.get(end) {
        Some(level) => *level,
        None => architecture.level_of(end),
    };
    Ok(judge(&proposed.edges, &level, "design".to_owned()))
}

/// The edges a tool emitted against the levels. A report without the tool's
/// name is refused: Haydn only checks what an instrument says.
pub fn check_emitted(
    architecture: &Architecture,
    emitted: &Emitted,
) -> std::result::Result<Report, String> {
    if emitted.tool.trim().is_empty() {
        return Err("emitted edges name the tool that found them".to_owned());
    }
    let level = |end: &str| architecture.level_of(end);
    Ok(judge(
        &emitted.edges,
        &level,
        format!("tool {}", emitted.tool),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn architecture() -> Architecture {
        Architecture {
            levels: [
                ("src/domain/**".to_owned(), 3),
                ("src/app/**".to_owned(), 2),
                ("src/web/**".to_owned(), 1),
                ("src/domain/legacy/**".to_owned(), 0),
            ]
            .into(),
        }
    }

    fn edge(from: &str, to: &str) -> Edge {
        Edge {
            from: from.to_owned(),
            to: to.to_owned(),
        }
    }

    #[test]
    fn the_most_specific_glob_decides_a_level() {
        let architecture = architecture();
        assert_eq!(architecture.level_of("src/domain/model.rs"), Some(3));
        assert_eq!(architecture.level_of("src/domain/legacy/x.rs"), Some(0));
        assert_eq!(architecture.level_of("src/web/**"), Some(1));
        assert_eq!(architecture.level_of("src/**"), None);
        assert_eq!(architecture.level_of("docs/a.md"), None);
    }

    #[test]
    fn an_upward_proposed_edge_passes_and_a_downward_one_is_flagged() {
        let proposed = Proposed {
            components: vec![Component {
                name: "importer".to_owned(),
                glob: None,
                level: Some(2),
            }],
            edges: vec![
                // outer to inner: allowed
                edge("src/web/**", "src/domain/**"),
                edge("importer", "src/domain/**"),
                // same level: allowed
                edge("src/app/a", "src/app/b"),
                // inner to outer: the violation
                edge("src/domain/**", "importer"),
                edge("src/domain/model.rs", "src/web/page.rs"),
            ],
        };
        let report = check_proposed(&architecture(), &proposed).unwrap();
        assert_eq!(report.checked, 5);
        assert_eq!(
            report
                .violations
                .iter()
                .map(|violation| (violation.from.as_str(), violation.to.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("src/domain/**", "importer"),
                ("src/domain/model.rs", "src/web/page.rs")
            ]
        );
        assert_eq!(report.violations[0].from_level, 3);
        assert_eq!(report.violations[0].to_level, 2);
    }

    #[test]
    fn a_component_takes_its_glob_level_and_unleveled_ends_are_not_judged() {
        let proposed = Proposed {
            components: vec![Component {
                name: "store".to_owned(),
                glob: Some("src/web/store/**".to_owned()),
                level: None,
            }],
            edges: vec![edge("src/domain/**", "store"), edge("mystery", "src/app/a")],
        };
        let report = check_proposed(&architecture(), &proposed).unwrap();
        assert_eq!(report.violations.len(), 1);
        assert_eq!(report.unleveled, vec![edge("mystery", "src/app/a")]);
        assert_eq!(report.checked, 1);
    }

    #[test]
    fn a_component_has_one_level_source_and_one_declaration() {
        let both = Proposed {
            components: vec![Component {
                name: "c".to_owned(),
                glob: Some("src/app/**".to_owned()),
                level: Some(1),
            }],
            edges: Vec::new(),
        };
        assert!(check_proposed(&architecture(), &both).is_err());
        let twice = Proposed {
            components: vec![
                Component {
                    name: "c".to_owned(),
                    glob: None,
                    level: Some(1),
                },
                Component {
                    name: "c".to_owned(),
                    glob: None,
                    level: Some(2),
                },
            ],
            edges: Vec::new(),
        };
        assert!(check_proposed(&architecture(), &twice).is_err());
    }

    #[test]
    fn emitted_edges_are_judged_by_the_tool_that_found_them() {
        let emitted = Emitted {
            tool: "depgraph".to_owned(),
            edges: vec![
                edge("src/web/page.rs", "src/domain/model.rs"),
                edge("src/domain/model.rs", "src/app/service.rs"),
            ],
        };
        let report = check_emitted(&architecture(), &emitted).unwrap();
        assert_eq!(report.source, "tool depgraph");
        assert_eq!(report.violations.len(), 1);
        assert_eq!(report.violations[0].to, "src/app/service.rs");
        let anonymous = Emitted {
            tool: " ".to_owned(),
            edges: Vec::new(),
        };
        assert!(check_emitted(&architecture(), &anonymous).is_err());
    }

    #[test]
    fn without_levels_nothing_is_judged() {
        let emitted = Emitted {
            tool: "t".to_owned(),
            edges: vec![edge("a", "b")],
        };
        let report = check_emitted(&Architecture::default(), &emitted).unwrap();
        assert_eq!((report.checked, report.violations.len()), (0, 0));
        assert_eq!(report.unleveled.len(), 1);
    }
}
