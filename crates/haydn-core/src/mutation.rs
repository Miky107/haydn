//! Mutants of a change (ADR 0003): small, deliberate breaks of the lines a
//! candidate adds, to see whether its checks notice. The operators are
//! textual and language-neutral, so a mutant may not build; a check that
//! fails on it still caught it, and a survivor names logic no check covers.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::Serialize;

use crate::Result;
use crate::repository::RepositoryView;

const FILE_LIMIT: usize = 1024 * 1024;

/// One deliberate break.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Mutant {
    /// The survivor key's id: the path, the text around the break and the
    /// operator (ADR 0099).
    pub id: String,
    pub path: String,
    pub line: usize,
    pub operator: String,
    #[serde(skip)]
    pub anchor: String,
    #[serde(skip)]
    pub anchor_lines: usize,
    #[serde(skip)]
    pub occurrence: usize,
    pub before: String,
    pub after: String,
    /// The whole file with the break, not reported.
    #[serde(skip)]
    pub bytes: Vec<u8>,
}

/// Replacements, tried in order; the first that applies to a line wins.
/// Spaces around an operator keep generics, arrows and shifts out.
const OPERATORS: [(&str, &str); 16] = [
    (" === ", " !== "),
    (" !== ", " === "),
    (" == ", " != "),
    (" != ", " == "),
    (" <= ", " > "),
    (" >= ", " < "),
    (" < ", " >= "),
    (" > ", " <= "),
    (" && ", " || "),
    (" || ", " && "),
    (" and ", " or "),
    (" or ", " and "),
    ("true", "false"),
    ("false", "true"),
    ("True", "False"),
    (" + ", " - "),
];

/// Lines that are comments in most languages.
fn is_comment(line: &str) -> bool {
    let line = line.trim_start();
    ["//", "#", "*", "/*", "--", ";", "<!--"]
        .iter()
        .any(|start| line.starts_with(start))
}

/// The word `word` at a boundary in `line`, by its byte position.
fn word_at(line: &str, word: &str) -> Option<usize> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    line.match_indices(word).map(|(at, _)| at).find(|&at| {
        let before = line[..at].chars().next_back();
        let after = line[at + word.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    })
}

fn mutate(line: &str) -> Option<(String, String)> {
    OPERATORS.iter().find_map(|(from, to)| {
        let at = if from.starts_with(' ') {
            line.find(from)
        } else {
            word_at(line, from)
        }?;
        let mutated = format!("{}{to}{}", &line[..at], &line[at + from.len()..]);
        Some((mutated, format!("{} → {}", from.trim(), to.trim())))
    })
}

/// At most `limit` mutants of the lines `candidate` adds to the files under
/// `paths`, spread over the files in path order. The caller names the paths
/// that hold the logic to break: Haydn knows no language, so it cannot tell
/// code from tests, prose or data.
pub fn mutants(
    repository: &dyn RepositoryView,
    base: &str,
    candidate: &str,
    limit: usize,
    paths: &[String],
    quality: &crate::quality::Policy,
) -> Result<Vec<Mutant>> {
    let base = repository.tree(base)?;
    let tree = repository.tree(candidate)?;
    let entries: BTreeMap<String, String> = repository
        .entries(&tree)?
        .into_iter()
        .filter(|entry| entry.is_regular())
        .map(|entry| (entry.path, entry.object))
        .collect();
    let earlier: BTreeMap<String, String> = repository
        .entries(&base)?
        .into_iter()
        .filter(|entry| entry.is_regular())
        .map(|entry| (entry.path, entry.object))
        .collect();
    let mut per_file: Vec<Vec<Mutant>> = Vec::new();
    for change in repository.changes(&base, &tree)? {
        let path = change.path;
        let Some(object) = entries.get(&path) else {
            continue;
        };
        if path.starts_with(".haydn/") || !under(&path, paths) || quality.exempt(&path) {
            continue;
        }
        let Ok(bytes) = repository.blob(object, FILE_LIMIT) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        // A line counts as added when the base file lacks that text.
        let old: Vec<String> = earlier
            .get(&path)
            .and_then(|object| repository.blob(object, FILE_LIMIT).ok())
            .map(|bytes| {
                String::from_utf8_lossy(&bytes)
                    .lines()
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let mut remaining: BTreeMap<&str, usize> = BTreeMap::new();
        for line in &old {
            *remaining.entry(line.as_str()).or_default() += 1;
        }
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let trimmed: Vec<&str> = lines
            .iter()
            .map(|raw| raw.trim_end_matches(['\n', '\r']))
            .collect();
        let added: Vec<bool> = trimmed
            .iter()
            .map(
                |line| match remaining.get_mut(line).filter(|count| **count > 0) {
                    Some(count) => {
                        *count -= 1;
                        false
                    }
                    None => true,
                },
            )
            .collect();
        let mut found = Vec::new();
        let mut seen: BTreeMap<(String, String), usize> = BTreeMap::new();
        for (index, raw) in lines.iter().enumerate() {
            let line = trimmed[index];
            if !added[index] || line.trim().is_empty() || is_comment(line) {
                continue;
            }
            let Some((mutated, operator)) = mutate(line) else {
                continue;
            };
            let (anchor, anchor_lines) = crate::quality::anchor_at(&trimmed, &added, index);
            let count = seen.entry((anchor.clone(), operator.clone())).or_default();
            let occurrence = *count;
            *count += 1;
            let ending = &raw[line.len()..];
            let mut bytes = String::with_capacity(text.len() + 4);
            for (other, raw) in lines.iter().enumerate() {
                if other == index {
                    bytes.push_str(&mutated);
                    bytes.push_str(ending);
                } else {
                    bytes.push_str(raw);
                }
            }
            found.push(Mutant {
                id: crate::quality::survivor_id(&path, &anchor, &operator, occurrence),
                path: path.clone(),
                line: index + 1,
                operator,
                anchor,
                anchor_lines,
                occurrence,
                before: line.trim().to_owned(),
                after: mutated.trim().to_owned(),
                bytes: bytes.into_bytes(),
            });
        }
        if !found.is_empty() {
            per_file.push(found);
        }
    }
    // Take one from each file in turn, so one long file does not use them all.
    let mut chosen = Vec::new();
    let mut round = 0;
    while chosen.len() < limit && per_file.iter().any(|found| found.len() > round) {
        for found in &per_file {
            if chosen.len() < limit
                && let Some(mutant) = found.get(round)
            {
                chosen.push(mutant.clone());
            }
        }
        round += 1;
    }
    Ok(chosen)
}

/// Whether `path` is one of `paths` or lies in a directory among them.
fn under(path: &str, paths: &[String]) -> bool {
    paths.iter().any(|prefix| {
        let prefix = prefix.trim_end_matches('/');
        path == prefix
            || path
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_operator_that_applies_is_used() {
        assert_eq!(mutate("    if a == b:").unwrap().0, "    if a != b:");
        assert_eq!(
            mutate("  return x >= 3 && ok").unwrap().0,
            "  return x < 3 && ok"
        );
        assert_eq!(
            mutate("let v: Vec<u8> = true;").unwrap().0,
            "let v: Vec<u8> = false;"
        );
        assert!(mutate("let trueish = 1;").is_none());
        assert!(mutate("x => y").is_none());
        assert!(is_comment("   // a == b"));
    }

    #[test]
    fn only_the_named_files_and_directories_are_mutated() {
        let paths = ["src/cart.py".to_owned(), "lib/".to_owned()];
        assert!(under("src/cart.py", &paths));
        assert!(under("lib/total.rs", &paths));
        assert!(!under("src/cart.pyc", &paths));
        assert!(!under("library/x.rs", &paths));
        assert!(!under("tests/cart.py", &paths));
    }
}
