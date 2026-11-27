//! Repository notes: durable statements a team or agent keeps in
//! `.haydn/notes.toml`, each anchored to the files it is about and the tree
//! it was observed on. Haydn says whether those files changed since, so a
//! note is read as a dated observation, never as current fact.

use std::collections::BTreeMap;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::repository::{RepositoryView, TreeEntry, validate_path};

pub const NOTES: &str = ".haydn/notes.toml";
const LIMIT: usize = 256 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    note: Vec<Note>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Note {
    id: String,
    text: String,
    /// The files or directories the note is about.
    #[serde(default)]
    paths: Vec<String>,
    /// The tree the note was observed on.
    #[serde(default)]
    tree: Option<String>,
}

/// Whether a note's anchored files are as they were when it was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Freshness {
    /// Every anchored file is unchanged since the note's tree.
    Unchanged,
    /// An anchored file changed or disappeared; check the note again.
    Changed,
    /// The note names no files or no readable tree.
    Unanchored,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Entry {
    pub id: String,
    pub text: String,
    pub paths: Vec<String>,
    pub freshness: Freshness,
    /// The anchored files that differ.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
}

/// What `notes` reports.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Notes {
    pub schema_version: u32,
    pub tree: String,
    pub notes: Vec<Entry>,
    /// Notes the query or path left out.
    pub omitted: usize,
}

/// The notes on `reference`, keeping those that mention every word of
/// `query` and concern `path`, when given.
pub fn notes(
    repository: &dyn RepositoryView,
    reference: &str,
    query: Option<&str>,
    path: Option<&str>,
) -> Result<Notes> {
    let tree = repository.tree(reference)?;
    let now = files(repository, &tree)?;
    let Some(object) = now.get(NOTES) else {
        return Ok(Notes {
            schema_version: 1,
            tree,
            notes: Vec::new(),
            omitted: 0,
        });
    };
    let text = String::from_utf8(repository.blob(object, LIMIT)?)?;
    let file: File = toml::from_str(&text).map_err(|error| format!("{NOTES}: {error}"))?;
    let words: Vec<String> = query
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    let total = file.note.len();
    let mut entries = Vec::new();
    let mut earlier: BTreeMap<String, Option<BTreeMap<String, String>>> = BTreeMap::new();
    for note in file.note {
        let searched = format!("{} {} {}", note.id, note.text, note.paths.join(" ")).to_lowercase();
        let concerns = path.is_none_or(|path| {
            note.paths
                .iter()
                .any(|own| Path::new(path).starts_with(own) || Path::new(own).starts_with(path))
        });
        if !concerns || !words.iter().all(|word| searched.contains(word)) {
            continue;
        }
        for own in &note.paths {
            validate_path(own)?;
        }
        let then = match &note.tree {
            Some(reference) => earlier
                .entry(reference.clone())
                .or_insert_with(|| files(repository, reference).ok())
                .as_ref(),
            None => None,
        };
        let (freshness, changed) = match then {
            Some(then) if !note.paths.is_empty() => {
                let under = |files: &BTreeMap<String, String>, own: &str| {
                    files
                        .iter()
                        .filter(|(file, _)| Path::new(file).starts_with(own))
                        .map(|(file, object)| (file.clone(), object.clone()))
                        .collect::<Vec<_>>()
                };
                let changed: Vec<String> = note
                    .paths
                    .iter()
                    .filter(|own| {
                        let before = under(then, own);
                        before.is_empty() || before != under(&now, own)
                    })
                    .cloned()
                    .collect();
                if changed.is_empty() {
                    (Freshness::Unchanged, changed)
                } else {
                    (Freshness::Changed, changed)
                }
            }
            _ => (Freshness::Unanchored, Vec::new()),
        };
        entries.push(Entry {
            id: note.id,
            text: note.text,
            paths: note.paths,
            freshness,
            changed,
        });
    }
    Ok(Notes {
        schema_version: 1,
        tree,
        omitted: total - entries.len(),
        notes: entries,
    })
}

fn files(repository: &dyn RepositoryView, reference: &str) -> Result<BTreeMap<String, String>> {
    let tree = repository.tree(reference)?;
    Ok(repository
        .entries(&tree)?
        .into_iter()
        .filter(TreeEntry::is_regular)
        .map(|entry| (entry.path, entry.object))
        .collect())
}
