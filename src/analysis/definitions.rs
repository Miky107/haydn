use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Result;

use super::ports::{DefinitionProvider, SnapshotReader};

pub const MAX_CONTEXT_FILES: usize = 16;

#[derive(Clone, Copy, Serialize)]
pub struct Occurrence<'a> {
    pub tree: &'a str,
    pub path: &'a str,
    pub byte: usize,
}

pub struct DefinitionInput<'a> {
    pub occurrence: Occurrence<'a>,
    pub sources: &'a BTreeMap<String, String>,
}

pub struct DefinitionSide<'a> {
    pub occurrence: Occurrence<'a>,
    pub provider: &'a dyn DefinitionProvider,
}

#[derive(PartialEq, Eq, Serialize)]
pub struct DefinitionIdentity {
    pub method: &'static str,
    pub server: String,
    pub version: String,
    pub artifact: String,
    pub configuration: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configuration_source: Option<String>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
pub enum Encoding {
    #[serde(rename = "utf-8")]
    Utf8,
    #[serde(rename = "utf-16")]
    Utf16,
    #[serde(rename = "utf-32")]
    Utf32,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct Position {
    pub line: usize,
    pub character: usize,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

pub struct DefinitionLocation {
    pub path: String,
    pub range: Range,
}

pub struct DefinitionObservation {
    pub provider: DefinitionIdentity,
    pub encoding: Encoding,
    pub locations: Vec<DefinitionLocation>,
    pub coverage_gaps: BTreeSet<&'static str>,
}

pub fn compare(
    snapshots: &dyn SnapshotReader,
    repository: &Path,
    baseline: DefinitionSide<'_>,
    candidate: DefinitionSide<'_>,
    context: &[String],
) -> Result<Value> {
    if context.len() > MAX_CONTEXT_FILES {
        return Err("definition comparison accepts up to 16 context files".into());
    }
    let before = observe(baseline.provider, snapshots, baseline.occurrence, context);
    let after = observe(candidate.provider, snapshots, candidate.occurrence, context);
    let configuration_changed = before
        .get("provider")
        .zip(after.get("provider"))
        .map(|(before, after)| before["configuration"] != after["configuration"]);
    let comparison = if before["status"] != "resolved" || after["status"] != "resolved" {
        "coverage_incomplete"
    } else if ["method", "server", "version", "artifact"]
        .iter()
        .any(|field| before["provider"][*field] != after["provider"][*field])
    {
        "providers_not_comparable"
    } else if before["locations"] == after["locations"] {
        "same_locations"
    } else {
        "changed_locations"
    };
    Ok(json!({
        "schema_version": 1, "repository": repository, "baseline": before, "candidate": after,
        "comparison": comparison, "context": context,
        "configuration_changed": configuration_changed,
    }))
}

fn observe(
    provider: &dyn DefinitionProvider,
    snapshots: &dyn SnapshotReader,
    occurrence: Occurrence<'_>,
    context: &[String],
) -> Value {
    observe_snapshot(provider, snapshots, occurrence, context).unwrap_or_else(|error| {
        json!({"occurrence": occurrence, "status": "unavailable", "diagnostic": error.to_string()})
    })
}

fn observe_snapshot(
    provider: &dyn DefinitionProvider,
    snapshots: &dyn SnapshotReader,
    occurrence: Occurrence<'_>,
    context: &[String],
) -> Result<Value> {
    let requested: BTreeSet<_> = context
        .iter()
        .map(String::as_str)
        .chain([occurrence.path])
        .collect();
    let mut sources = BTreeMap::new();
    for (path, text) in snapshots.text_sources(
        occurrence.tree,
        &requested.iter().copied().collect::<Vec<_>>(),
    )? {
        if !requested.contains(path.as_str()) || sources.contains_key(&path) {
            return Err("snapshot reader returned unexpected definition sources".into());
        }
        let text =
            text.ok_or_else(|| format!("source {path:?} is unavailable on the selected tree"))?;
        if text
            .match_indices('\r')
            .any(|(index, _)| !text[index + 1..].starts_with('\n'))
        {
            return Err(format!("source {path:?} has an unsupported line ending").into());
        }
        sources.insert(path, text);
    }
    if sources.len() != requested.len() {
        return Err("definition sources are incomplete on the selected tree".into());
    }
    if position_at(&sources[occurrence.path], occurrence.byte, Encoding::Utf8).is_none() {
        return Err("query byte is outside a valid source position".into());
    }
    let mut observed = provider.resolve(&DefinitionInput {
        occurrence,
        sources: &sources,
    })?;
    let provider_position = position_at(
        &sources[occurrence.path],
        occurrence.byte,
        observed.encoding,
    );
    let mut locations = BTreeSet::new();
    for entry in observed.locations {
        let Some(text) = sources.get(&entry.path) else {
            observed
                .coverage_gaps
                .insert("definition_target_outside_snapshot");
            continue;
        };
        let start = offset_at(text, entry.range.start, observed.encoding);
        let end = offset_at(text, entry.range.end, observed.encoding);
        match (start, end) {
            (Some(start), Some(end)) if start < end => {
                locations.insert((entry.path, start, end));
            }
            _ => {
                observed.coverage_gaps.insert("invalid_definition_range");
            }
        }
    }
    let status = if !observed.coverage_gaps.is_empty() {
        "partial"
    } else if locations.is_empty() {
        "unresolved"
    } else {
        "resolved"
    };
    Ok(json!({
        "occurrence": occurrence, "status": status, "provider": observed.provider,
        "encoding": observed.encoding, "provider_position": provider_position, "coverage_gaps": observed.coverage_gaps,
        "locations": locations.into_iter().map(|(path, start_byte, end_byte)| json!({"path": path, "start_byte": start_byte, "end_byte": end_byte})).collect::<Vec<_>>(),
    }))
}

pub fn position_at(text: &str, offset: usize, encoding: Encoding) -> Option<Position> {
    let before = text.get(..offset)?;
    if before.ends_with('\r') && text[offset..].starts_with('\n') {
        return None;
    }
    let line = before.bytes().filter(|byte| *byte == b'\n').count();
    let column = before.rsplit('\n').next()?;
    let character = match encoding {
        Encoding::Utf8 => column.len(),
        Encoding::Utf16 => column.encode_utf16().count(),
        Encoding::Utf32 => column.chars().count(),
    };
    Some(Position { line, character })
}

fn offset_at(text: &str, position: Position, encoding: Encoding) -> Option<usize> {
    let mut lines = text.split_inclusive('\n');
    let mut start = 0;
    for _ in 0..position.line {
        let earlier = lines.next()?;
        if !earlier.ends_with('\n') {
            return None;
        }
        start += earlier.len();
    }
    let line = lines.next().unwrap_or("");
    let line = line
        .strip_suffix('\n')
        .map_or(line, |line| line.strip_suffix('\r').unwrap_or(line));
    let mut character = 0;
    for (byte, value) in line.char_indices() {
        if character == position.character {
            return Some(start + byte);
        }
        character += match encoding {
            Encoding::Utf8 => value.len_utf8(),
            Encoding::Utf16 => value.len_utf16(),
            Encoding::Utf32 => 1,
        };
    }
    (character == position.character).then_some(start + line.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_only_exact_positions_across_unicode_and_crlf() {
        let text = "🧪x\r\nlast\n";
        for encoding in [Encoding::Utf8, Encoding::Utf16, Encoding::Utf32] {
            for byte in text
                .char_indices()
                .map(|(index, _)| index)
                .chain([text.len()])
            {
                if byte == 6 {
                    assert!(position_at(text, byte, encoding).is_none());
                } else {
                    assert_eq!(
                        offset_at(text, position_at(text, byte, encoding).unwrap(), encoding),
                        Some(byte)
                    );
                }
            }
        }
        assert!(
            offset_at(
                text,
                Position {
                    line: 0,
                    character: 1
                },
                Encoding::Utf16
            )
            .is_none()
        );
        assert!(
            offset_at(
                text,
                Position {
                    line: 0,
                    character: 5
                },
                Encoding::Utf16
            )
            .is_none()
        );
    }

    #[test]
    fn keeps_grounded_locations_when_a_provider_returns_outside_or_invalid_targets() -> Result<()> {
        struct Snapshot;
        impl SnapshotReader for Snapshot {
            fn text_sources(
                &self,
                _: &str,
                paths: &[&str],
            ) -> Result<Vec<(String, Option<String>)>> {
                Ok(paths
                    .iter()
                    .map(|path| (path.to_string(), Some("🧪name".into())))
                    .collect())
            }
        }
        struct Provider;
        impl DefinitionProvider for Provider {
            fn resolve(&self, _: &DefinitionInput<'_>) -> Result<DefinitionObservation> {
                let target = |path: &str, start| DefinitionLocation {
                    path: path.into(),
                    range: Range {
                        start: Position {
                            line: 0,
                            character: start,
                        },
                        end: Position {
                            line: 0,
                            character: 6,
                        },
                    },
                };
                Ok(DefinitionObservation {
                    provider: DefinitionIdentity {
                        method: "test-definition",
                        server: "test".into(),
                        version: "1".into(),
                        artifact: "fixture".into(),
                        configuration: json!({}),
                        configuration_source: None,
                    },
                    encoding: Encoding::Utf16,
                    coverage_gaps: BTreeSet::new(),
                    locations: vec![
                        target("selected", 2),
                        target("selected", 1),
                        target("unselected", 2),
                    ],
                })
            }
        }
        let occurrence = Occurrence {
            tree: "pinned",
            path: "selected",
            byte: 4,
        };
        let side = || DefinitionSide {
            occurrence,
            provider: &Provider,
        };
        let report = compare(&Snapshot, Path::new("/repo"), side(), side(), &[])?;
        assert_eq!(report["comparison"], "coverage_incomplete");
        assert_eq!(
            report["baseline"]["locations"],
            json!([{"path": "selected", "start_byte": 4, "end_byte": 8}])
        );
        assert_eq!(
            report["baseline"]["coverage_gaps"],
            json!([
                "definition_target_outside_snapshot",
                "invalid_definition_range"
            ])
        );
        Ok(())
    }
}
