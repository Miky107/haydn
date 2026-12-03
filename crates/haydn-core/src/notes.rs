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
/// The largest notes file, in bytes.
pub const LIMIT: usize = 256 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    note: Vec<Note>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Note {
    id: String,
    /// Why it was written down.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<Kind>,
    text: String,
    /// The files or directories the note is about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    paths: Vec<String>,
    /// The tree the note was observed on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tree: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A choice and its reason.
    Decision,
    /// Something that cost time and the code does not show.
    Trap,
    /// A mistake the user corrected; a second one on the same paths calls
    /// for a check.
    Correction,
}

/// A note to append.
pub struct NewNote {
    pub id: String,
    pub kind: Kind,
    pub text: String,
    pub paths: Vec<String>,
}

/// The notes file with `note` appended, anchored to `tree`, and the earlier
/// corrections that share one of its paths.
pub fn add(existing: &str, note: NewNote, tree: String) -> Result<(String, Vec<String>)> {
    let file: File = toml::from_str(existing).map_err(|error| format!("{NOTES}: {error}"))?;
    if note.id.trim().is_empty() || note.text.trim().is_empty() {
        return Err("a note needs an id and a text".into());
    }
    if file.note.iter().any(|own| own.id == note.id) {
        return Err(format!("a note named {} exists; correct it in {NOTES}", note.id).into());
    }
    for path in &note.paths {
        validate_path(path)?;
    }
    let related = file
        .note
        .iter()
        .filter(|own| {
            own.kind == Some(Kind::Correction)
                && own.paths.iter().any(|own| overlaps(own, &note.paths))
        })
        .map(|own| own.id.clone())
        .collect();
    let entry = toml::to_string(&BTreeMap::from([(
        "note",
        vec![Note {
            id: note.id,
            kind: Some(note.kind),
            text: note.text,
            paths: note.paths,
            tree: Some(tree),
        }],
    )]))?;
    let mut written = existing.trim_end().to_owned();
    if !written.is_empty() {
        written.push_str("\n\n");
    }
    written.push_str(&entry);
    if written.len() > LIMIT {
        return Err(
            format!("{NOTES} would exceed 256 KiB; remove notes that no longer hold").into(),
        );
    }
    Ok((written, related))
}

fn overlaps(own: &str, paths: &[String]) -> bool {
    paths
        .iter()
        .any(|path| Path::new(path).starts_with(own) || Path::new(own).starts_with(path))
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
    pub text: String,
    pub paths: Vec<String>,
    pub freshness: Freshness,
    /// The anchored files that differ.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
}

/// Where the notes file was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SharedFrom {
    /// The checkout's own file, which `notes add` writes and may not be
    /// committed yet.
    WorkingDirectory,
    /// The file as the reference's tree records it.
    Tree,
    /// Neither holds the file.
    None,
}

/// What `notes` reports.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Notes {
    pub schema_version: u32,
    pub tree: String,
    /// Where the notes file was read; anchors and freshness always come from
    /// trees.
    pub shared_from: SharedFrom,
    pub notes: Vec<Entry>,
    /// Notes the query or path left out.
    pub omitted: usize,
}

/// The reference that names the checkout itself rather than a recorded tree.
pub const CHECKOUT: &str = "HEAD";

/// The notes on `reference`, keeping those that mention every word of
/// `query` and concern `path`, when given.
///
/// `working` is the checkout's own notes file, read by the caller when it
/// exists. `notes add` writes there, so a note must be readable before it is
/// committed. It is used only when `reference` is [`CHECKOUT`]: another
/// reference names a tree, and that tree's file is what it says. Only this
/// one file is read from the working directory; anchors and freshness still
/// come from trees, as for every other command. Reading the file here
/// rather than widening `RepositoryView` keeps the trait tree-only: its
/// `working` view identifies files but cannot return their contents.
pub fn notes(
    repository: &dyn RepositoryView,
    reference: &str,
    query: Option<&str>,
    path: Option<&str>,
    working: Option<&str>,
) -> Result<Notes> {
    let tree = repository.tree(reference)?;
    let now = files(repository, &tree)?;
    let (text, shared_from) = match (working.filter(|_| reference == CHECKOUT), now.get(NOTES)) {
        (Some(text), _) => (text.to_owned(), SharedFrom::WorkingDirectory),
        (None, Some(object)) => (
            String::from_utf8(repository.blob(object, LIMIT)?)?,
            SharedFrom::Tree,
        ),
        (None, None) => {
            return Ok(Notes {
                schema_version: 1,
                tree,
                shared_from: SharedFrom::None,
                notes: Vec::new(),
                omitted: 0,
            });
        }
    };
    if text.len() > LIMIT {
        return Err(format!("{NOTES} exceeds 256 KiB").into());
    }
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
            kind: note.kind,
            text: note.text,
            paths: note.paths,
            freshness,
            changed,
        });
    }
    Ok(Notes {
        schema_version: 1,
        tree,
        shared_from,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn correction(id: &str, path: &str) -> NewNote {
        NewNote {
            id: id.into(),
            kind: Kind::Correction,
            text: "Say \"why\" here.".into(),
            paths: vec![path.into()],
        }
    }

    /// A file as 0.4.0 wrote it: notes with and without a kind, paths or
    /// tree, and a note without paths placed before one with them.
    const RELEASED: &str = r#"[[note]]
id = "personal-port"
kind = "correction"
text = "Keep the port personal."
tree = "25a90917b17acade0bed893a5369532d5b5c9868"

[[note]]
id = "slice-device-stale"
kind = "trap"
text = "The test still expects 'ptr noalias %0'."
paths = ["tests/codegen-llvm/gpu_offload/slice_device.rs"]
tree = "25a90917b17acade0bed893a5369532d5b5c9868"

[[note]]
id = "style"
text = "Prefer plain functions."
"#;

    #[test]
    fn a_file_written_by_0_4_0_reads_and_appends_unchanged() {
        let file: File = toml::from_str(RELEASED).unwrap();
        assert_eq!(file.note.len(), 3);
        assert_eq!(file.note[2].kind, None);
        let (written, related) = add(RELEASED, correction("next", "src"), "tree".into()).unwrap();
        assert!(related.is_empty());
        assert!(written.starts_with(RELEASED.trim_end()));
        let file: File = toml::from_str(&written).unwrap();
        assert_eq!(file.note.len(), 4);
    }

    #[test]
    fn a_note_appends_as_written_and_names_earlier_corrections() {
        let (first, related) = add("", correction("one", "src/queue"), "tree".into()).unwrap();
        assert!(related.is_empty());
        let (second, related) = add(
            &first,
            correction("two", "src/queue/retry.rs"),
            "tree".into(),
        )
        .unwrap();
        assert_eq!(related, ["one"]);
        let file: File = toml::from_str(&second).unwrap();
        assert_eq!(file.note.len(), 2);
        assert_eq!(file.note[0].text, "Say \"why\" here.");
        assert!(add(&second, correction("one", "src"), "tree".into()).is_err());
        assert!(add("", correction("three", "../outside"), "tree".into()).is_err());
    }
}
