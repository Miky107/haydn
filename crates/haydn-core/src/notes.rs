//! Project notes: durable statements an agent or operator keeps in the
//! project's home (`notes.toml`, ADR 0071), each anchored to the files it is
//! about and the tree it was observed on. Haydn says whether those files changed since, so a
//! note is read as a dated observation, never as current fact.
//!
//! A note carries no status, priority, owner or closure, on purpose. Notes
//! say what was learned about code and whether that code has changed
//! since; who does what next is an issue tracker's job. State on a note
//! would need a migration of every notes file, would make `Freshness`
//! meaningless (a closed note is not stale), and would duplicate the
//! tracker. A backlog view, if one is wanted, renders these notes and
//! stores nothing new.

use std::collections::BTreeMap;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::repository::{RepositoryView, TreeEntry, validate_path};

/// What the project's notes file is called in messages.
pub const NOTES: &str = "notes.toml";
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
    /// File globs the note applies to when it crosses to other projects as a
    /// lesson; without any it applies everywhere.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    applies_when: Vec<String>,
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
    /// A way of working that held, tied to no file. A lesson crosses to other
    /// projects once two of them have learned it.
    Lesson,
}

/// A note to append.
pub struct NewNote {
    pub id: String,
    pub kind: Kind,
    pub text: String,
    pub paths: Vec<String>,
    pub applies_when: Vec<String>,
}

/// The notes file `label` with `note` appended, anchored to `tree`, and the
/// earlier corrections in it that share one of the note's paths.
pub fn add(
    existing: &str,
    label: &str,
    note: NewNote,
    tree: String,
) -> Result<(String, Vec<String>)> {
    let file = parse(existing, label)?;
    if note.id.trim().is_empty() || note.text.trim().is_empty() {
        return Err("a note needs an id and a text".into());
    }
    if file.note.iter().any(|own| own.id == note.id) {
        return Err(format!("a note named {} exists; correct it in {label}", note.id).into());
    }
    if note.kind == Kind::Lesson && !note.paths.is_empty() {
        return Err("a lesson is tied to no file; write it without --path, or as a decision, trap or correction".into());
    }
    for path in &note.paths {
        validate_path(path)?;
    }
    let related = related(&file, &note.paths);
    let entry = toml::to_string(&BTreeMap::from([(
        "note",
        vec![Note {
            id: note.id,
            kind: Some(note.kind),
            text: note.text,
            paths: note.paths,
            tree: Some(tree),
            applies_when: note.applies_when,
        }],
    )]))?;
    let mut written = existing.trim_end().to_owned();
    if !written.is_empty() {
        written.push_str("\n\n");
    }
    written.push_str(&entry);
    if written.len() > LIMIT {
        return Err(
            format!("{label} would exceed 256 KiB; remove notes that no longer hold").into(),
        );
    }
    Ok((written, related))
}

/// The notes of `incoming`, labelled `label`, appended to `existing` when it
/// holds no note of the same id and text. A different note under a taken id
/// keeps both, the incoming one under `ID-imported`. Returns the file and
/// how many notes were appended.
pub fn merge(existing: &str, incoming: &str, label: &str) -> Result<(String, usize)> {
    let file = parse(existing, NOTES)?;
    let mut taken: Vec<(String, String)> = file
        .note
        .iter()
        .map(|note| (note.id.clone(), note.text.clone()))
        .collect();
    let mut added = Vec::new();
    for mut note in parse(incoming, label)?.note {
        let again = |id: &str| {
            id.strip_prefix(note.id.as_str())
                .is_some_and(|rest| rest.replace("-imported", "").is_empty())
        };
        if taken
            .iter()
            .any(|(id, text)| again(id) && *text == note.text)
        {
            continue;
        }
        while taken.iter().any(|(id, _)| *id == note.id) {
            note.id.push_str("-imported");
        }
        taken.push((note.id.clone(), note.text.clone()));
        added.push(note);
    }
    if added.is_empty() {
        return Ok((existing.to_owned(), 0));
    }
    let count = added.len();
    let entry = toml::to_string(&BTreeMap::from([("note", added)]))?;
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
    Ok((written, count))
}

/// The method lessons a notes file holds: corrections and lessons tied to
/// no file, with where each applies. These are what may cross projects.
pub fn lessons(text: &str) -> Result<Vec<(String, Vec<String>)>> {
    Ok(parse(text, NOTES)?
        .note
        .into_iter()
        .filter(|note| {
            matches!(note.kind, Some(Kind::Correction | Kind::Lesson)) && note.paths.is_empty()
        })
        .map(|note| (note.text, note.applies_when))
        .collect())
}

/// The corrections in the notes file `label` that share one of `paths`, so
/// that a correction kept in one location still counts when the next is
/// written to the other.
pub fn corrections(text: &str, label: &str, paths: &[String]) -> Result<Vec<String>> {
    Ok(related(&parse(text, label)?, paths))
}

/// The corrections in the notes file `label` that say what `text` says
/// (compared as [`crate::operator::normalize`] does) about the same paths:
/// the earlier occurrences of one mistake. A note about no path matches
/// another about none.
pub fn repeats(existing: &str, label: &str, text: &str, paths: &[String]) -> Result<Vec<String>> {
    let wanted = crate::operator::normalize(text);
    Ok(parse(existing, label)?
        .note
        .iter()
        .filter(|own| {
            own.kind == Some(Kind::Correction)
                && crate::operator::normalize(&own.text) == wanted
                && (own.paths.is_empty() && paths.is_empty()
                    || own.paths.iter().any(|own| overlaps(own, paths)))
        })
        .map(|own| own.id.clone())
        .collect())
}

/// A correction as a notes file holds it: what reflection reads (ADR 0088).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Correction {
    pub id: String,
    pub text: String,
    pub paths: Vec<String>,
}

/// The corrections of the notes file `label`, in file order.
pub fn correction_texts(text: &str, label: &str) -> Result<Vec<Correction>> {
    Ok(parse(text, label)?
        .note
        .into_iter()
        .filter(|note| note.kind == Some(Kind::Correction))
        .map(|note| Correction {
            id: note.id,
            text: note.text,
            paths: note.paths,
        })
        .collect())
}

fn related(file: &File, paths: &[String]) -> Vec<String> {
    file.note
        .iter()
        .filter(|own| {
            own.kind == Some(Kind::Correction) && own.paths.iter().any(|own| overlaps(own, paths))
        })
        .map(|own| own.id.clone())
        .collect()
}

fn parse(text: &str, label: &str) -> Result<File> {
    if text.len() > LIMIT {
        return Err(format!("{label} exceeds 256 KiB").into());
    }
    Ok(toml::from_str(text).map_err(|error| format!("{label}: {error}"))?)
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

/// What `notes` reports.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Notes {
    pub schema_version: u32,
    pub tree: String,
    pub notes: Vec<Entry>,
    /// Notes the query or path left out.
    pub omitted: usize,
}

/// The reference that names the checkout itself rather than a recorded tree.
pub const CHECKOUT: &str = "HEAD";

/// What the project's notes file was called before the home (ADR 0066), in
/// messages about importing it.
pub const PRIVATE: &str = "private notes";

/// The directory, under Haydn's own state directory, that kept the private
/// notes of the repository whose common Git directory is `common_dir` before
/// the project's home did (ADR 0066). Only the import of those notes reads it.
///
/// Every linked worktree of a repository shares its common directory, so
/// they share one private file, while a checkout's path would give each
/// worktree its own. The name starts with the repository's directory so a
/// person can find it, and ends with a digest of the whole path so two
/// repositories with one name stay apart. A clone at another path is
/// another repository here.
pub fn private_directory(common_dir: &Path) -> String {
    use sha2::{Digest, Sha256};
    let named = match common_dir.file_name().and_then(|name| name.to_str()) {
        Some(".git") | None => common_dir.parent().and_then(Path::file_name),
        Some(_) => common_dir.file_name(),
    };
    let name: String = named
        .and_then(|name| name.to_str())
        .unwrap_or("repository")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let digest = Sha256::digest(common_dir.as_os_str().as_encoded_bytes());
    let digest: String = digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{}-{digest}", name.trim_start_matches('.'))
}

/// The notes on `reference`, keeping those that mention every word of
/// `query` and concern `path`, when given. `text` is the project's notes
/// file, read by the caller from its home when it exists. Anchors and
/// freshness come from trees.
pub fn notes(
    repository: &dyn RepositoryView,
    reference: &str,
    query: Option<&str>,
    path: Option<&str>,
    text: Option<&str>,
) -> Result<Notes> {
    let tree = repository.tree(reference)?;
    let now = files(repository, &tree)?;
    let kept = match text {
        Some(text) => parse(text, NOTES)?.note,
        None => Vec::new(),
    };
    let words: Vec<String> = query
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    let total = kept.len();
    let mut entries = Vec::new();
    let mut earlier: BTreeMap<String, Option<BTreeMap<String, String>>> = BTreeMap::new();
    for note in kept {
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
            applies_when: Vec::new(),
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
        let (written, related) =
            add(RELEASED, NOTES, correction("next", "src"), "tree".into()).unwrap();
        assert!(related.is_empty());
        assert!(written.starts_with(RELEASED.trim_end()));
        let file: File = toml::from_str(&written).unwrap();
        assert_eq!(file.note.len(), 4);
    }

    #[test]
    fn a_file_written_by_0_4_0_reads_as_the_private_file_too() {
        let slice = ["tests/codegen-llvm/gpu_offload".to_owned()];
        assert!(corrections(RELEASED, PRIVATE, &slice).unwrap().is_empty());
        let (written, _) = add(RELEASED, PRIVATE, correction("next", "src"), "t".into()).unwrap();
        assert_eq!(
            corrections(&written, PRIVATE, &["src".into()]).unwrap(),
            ["next"]
        );
        let error = corrections("[[note]]\nid = 1\n", PRIVATE, &[]).unwrap_err();
        assert!(error.to_string().starts_with(PRIVATE), "{error}");
    }

    #[test]
    fn merging_keeps_every_distinct_note_once() {
        let shared =
            "[[note]]\nid = \"a\"\ntext = \"one\"\n\n[[note]]\nid = \"b\"\ntext = \"two\"\n";
        let private =
            "[[note]]\nid = \"a\"\ntext = \"one\"\n\n[[note]]\nid = \"b\"\ntext = \"other\"\n";
        let (merged, added) = merge(shared, private, PRIVATE).unwrap();
        assert_eq!(added, 1);
        let file: File = toml::from_str(&merged).unwrap();
        let ids: Vec<_> = file.note.iter().map(|note| note.id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "b-imported"]);
        assert_eq!(merge(&merged, private, PRIVATE).unwrap().1, 0);
        assert_eq!(merge("", shared, NOTES).unwrap().1, 2);
    }

    #[test]
    fn a_lesson_is_tied_to_no_file() {
        let lesson = |paths: Vec<String>| NewNote {
            id: "l".into(),
            kind: Kind::Lesson,
            text: "Write the failing check first.".into(),
            paths,
            applies_when: vec!["*.rs".into()],
        };
        let (file, _) = add("", NOTES, lesson(vec![]), "t".into()).unwrap();
        assert_eq!(
            lessons(&file).unwrap(),
            [(
                "Write the failing check first.".to_owned(),
                vec!["*.rs".to_owned()]
            )]
        );
        let (file, _) = add(&file, NOTES, correction("c", "src"), "t".into()).unwrap();
        assert_eq!(
            lessons(&file).unwrap().len(),
            1,
            "a note about a path stays"
        );
        assert!(add("", NOTES, lesson(vec!["src".into()]), "t".into()).is_err());
    }

    #[test]
    fn private_notes_are_kept_per_repository_not_per_checkout() {
        let main = private_directory(Path::new("/work/rust/.git"));
        assert!(main.starts_with("rust-"), "{main}");
        assert_eq!(main, private_directory(Path::new("/work/rust/.git")));
        let bare = private_directory(Path::new("/srv/rust.git"));
        assert!(bare.starts_with("rust.git-"), "{bare}");
        let other = private_directory(Path::new("/elsewhere/rust/.git"));
        assert!(other.starts_with("rust-"));
        assert_ne!(main, other);
        let odd = private_directory(Path::new("/w/my repo/.git"));
        assert!(odd.starts_with("my-repo-"), "{odd}");
        assert!(!odd.contains('/'));
    }

    #[test]
    fn a_repeat_says_the_same_about_the_same_paths() {
        let (written, _) = add(
            "",
            NOTES,
            NewNote {
                text: "Never build the path by hand.".into(),
                ..correction("one", "src/queue")
            },
            "tree".into(),
        )
        .unwrap();
        let said =
            |text: &str, path: &str| repeats(&written, NOTES, text, &[path.to_owned()]).unwrap();
        assert_eq!(
            said("never  BUILD the path by hand", "src/queue/retry.rs"),
            ["one"]
        );
        assert!(said("Never build the path by hand.", "docs").is_empty());
        assert!(said("Always close the file.", "src/queue").is_empty());
        assert!(repeats(&written, NOTES, "x", &[]).unwrap().is_empty());
    }

    #[test]
    fn a_note_appends_as_written_and_names_earlier_corrections() {
        let (first, related) =
            add("", NOTES, correction("one", "src/queue"), "tree".into()).unwrap();
        assert!(related.is_empty());
        let (second, related) = add(
            &first,
            NOTES,
            correction("two", "src/queue/retry.rs"),
            "tree".into(),
        )
        .unwrap();
        assert_eq!(related, ["one"]);
        let file: File = toml::from_str(&second).unwrap();
        assert_eq!(file.note.len(), 2);
        assert_eq!(file.note[0].text, "Say \"why\" here.");
        assert!(add(&second, NOTES, correction("one", "src"), "tree".into()).is_err());
        assert!(add("", NOTES, correction("three", "../outside"), "tree".into()).is_err());
    }
}
