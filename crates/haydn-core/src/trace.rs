//! Why a path is the way it is, as far as records say (ADR 0053): the
//! commits that changed it with the change requests their messages name, the
//! notes about it and the tracked documents that mention it. Reading them for
//! reasons is the caller's.

use std::collections::BTreeSet;
use std::path::Path;

use schemars::JsonSchema;
use serde::Serialize;

use crate::Result;
use crate::notes::{self, Entry};
use crate::repository::{RepositoryView, TreeEntry, validate_path};

const COMMITS: usize = 30;
const MESSAGE: usize = 1_500;
const DOCUMENTS: usize = 400;
const DOCUMENT_BYTES: usize = 512 * 1024;
const CITING: usize = 30;

#[derive(Serialize, JsonSchema)]
pub struct TracedCommit {
    pub commit: String,
    pub date: String,
    pub message: String,
    /// Change-request numbers the message names.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<u64>,
}

/// A line of a tracked document that mentions the path.
#[derive(Serialize, JsonSchema)]
pub struct Citation {
    pub path: String,
    pub line: usize,
    pub text: String,
}

/// What `trace` reports.
#[derive(Serialize, JsonSchema)]
pub struct Trace {
    pub schema_version: u32,
    pub tree: String,
    pub path: String,
    pub commits: Vec<TracedCommit>,
    /// Older commits may exist beyond those listed.
    pub truncated: bool,
    pub notes: Vec<Entry>,
    pub citations: Vec<Citation>,
    /// Documents too many or too large to search.
    pub unsearched: usize,
}

pub fn trace(
    repository: &dyn RepositoryView,
    reference: &str,
    path: &str,
    lines: Option<(u32, u32)>,
) -> Result<Trace> {
    validate_path(path)?;
    if lines.is_some_and(|(first, last)| first == 0 || last < first) {
        return Err("lines are FIRST,LAST counted from 1".into());
    }
    let tree = repository.tree(reference)?;
    let found = repository.history(reference, path, lines, COMMITS + 1)?;
    let truncated = found.len() > COMMITS;
    let commits = found
        .into_iter()
        .take(COMMITS)
        .map(|commit| TracedCommit {
            changes: change_numbers(&commit.message),
            message: commit.message.chars().take(MESSAGE).collect(),
            commit: commit.id,
            date: commit.date,
        })
        .collect();
    let notes = notes::notes(repository, &tree, None, Some(path))?.notes;
    let (citations, unsearched) = citations(repository, &tree, path)?;
    Ok(Trace {
        schema_version: 1,
        tree,
        path: path.to_owned(),
        commits,
        truncated,
        notes,
        citations,
        unsearched,
    })
}

/// Numbers written as `#N`, in the order a message first names them.
fn change_numbers(message: &str) -> Vec<u64> {
    let mut seen = BTreeSet::new();
    message
        .split('#')
        .skip(1)
        .filter_map(|rest| {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u64>().ok()
        })
        .filter(|number| seen.insert(*number))
        .collect()
}

fn is_document(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| matches!(extension, "md" | "mdx" | "rst" | "txt" | "adoc"))
}

/// Lines of tracked documents that name the path or, for a file, its name.
fn citations(
    repository: &dyn RepositoryView,
    tree: &str,
    path: &str,
) -> Result<(Vec<Citation>, usize)> {
    let name = Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| name.contains('.'))
        .unwrap_or(path);
    let documents: Vec<TreeEntry> = repository
        .entries(tree)?
        .into_iter()
        .filter(|entry| entry.is_regular() && entry.path != path && is_document(&entry.path))
        .collect();
    let mut unsearched = documents.len().saturating_sub(DOCUMENTS);
    let mut citations = Vec::new();
    for entry in documents.into_iter().take(DOCUMENTS) {
        let Ok(bytes) = repository.blob(&entry.object, DOCUMENT_BYTES) else {
            unsearched += 1;
            continue;
        };
        for (index, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
            if citations.len() < CITING && line.contains(name) {
                citations.push(Citation {
                    path: entry.path.clone(),
                    line: index + 1,
                    text: line.trim().chars().take(200).collect(),
                });
            }
        }
    }
    Ok((citations, unsearched))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn change_numbers_are_read_once_each() {
        assert_eq!(
            change_numbers("fix: retry (#12)\n\nFollows #7 and #12. Not # or #x."),
            [12, 7]
        );
    }
}
