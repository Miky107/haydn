//! Temporary debug output carries a tag, so delivery can find what is left
//! (ADR 0102). The tag is text: the policy's `[delivery] debug_tag`
//! followed by an id and `]`. Nothing here knows a language.

use crate::Result;
use crate::reports::lines;
use crate::repository::RepositoryView;

/// What the tag is when the policy names none.
pub const DEFAULT_TAG: &str = concat!("[DEBUG", "-");

const FILE_LIMIT: usize = 1024 * 1024;

/// A tagged line a change adds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Left {
    pub path: String,
    pub line: u32,
}

/// Whether `line` holds the tag, an id of letters, digits, `_` or `-`, and `]`.
pub fn tagged(line: &str, tag: &str) -> bool {
    if tag.is_empty() {
        return false;
    }
    line.match_indices(tag).any(|(at, _)| {
        let rest = &line[at + tag.len()..];
        let id = rest
            .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-'))
            .unwrap_or(rest.len());
        id > 0 && rest[id..].starts_with(']')
    })
}

/// The 1-based lines of `text` inside `ranges` that hold the tag.
pub fn scan(text: &str, ranges: &[(u32, u32)], tag: &str) -> Vec<u32> {
    text.lines()
        .zip(1u32..)
        .filter(|(line, number)| {
            tagged(line, tag)
                && ranges
                    .iter()
                    .any(|(start, end)| (*start..=*end).contains(number))
        })
        .map(|(_, number)| number)
        .collect()
}

/// Every tagged line `candidate` adds or changes against `base`, by path and line.
pub fn left(
    repository: &dyn RepositoryView,
    base: &str,
    candidate: &str,
    tag: &str,
) -> Result<Vec<Left>> {
    let changed = lines::between(repository, base, candidate)?;
    let entries = repository.entries(candidate)?;
    let mut found = Vec::new();
    for (path, ranges) in changed {
        let Some(entry) = entries.iter().find(|entry| entry.path == path) else {
            continue;
        };
        let Some(text) = repository
            .blob(&entry.object, FILE_LIMIT)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
        else {
            continue;
        };
        found.extend(scan(&text, &ranges, tag).into_iter().map(|line| Left {
            path: path.clone(),
            line,
        }));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(id: &str) -> String {
        format!("{DEFAULT_TAG}{id}]")
    }

    #[test]
    fn a_tag_needs_an_id_and_a_closing_bracket() {
        let line = |id: &str| format!("print('{} here')", tag(id));
        assert!(tagged(&line("x1"), DEFAULT_TAG));
        assert!(!tagged(&line(""), DEFAULT_TAG));
        assert!(!tagged(&format!("log {DEFAULT_TAG}x1"), DEFAULT_TAG));
        assert!(!tagged("plain print", DEFAULT_TAG));
        assert!(!tagged(&line("x1"), ""));
    }

    #[test]
    fn a_policy_tag_replaces_the_default() {
        assert!(tagged("echo <TMP-7]", "<TMP-"));
        assert!(!tagged(&format!("echo {}", tag("7")), "<TMP-"));
    }

    #[test]
    fn only_the_lines_a_change_touches_are_scanned() {
        let text = format!("a\n{}\nb\n{}\n", tag("old"), tag("new"));
        assert_eq!(scan(&text, &[(4, 4)], DEFAULT_TAG), [4]);
        assert_eq!(scan(&text, &[(1, u32::MAX)], DEFAULT_TAG), [2, 4]);
        assert!(scan(&text, &[(1, 1)], DEFAULT_TAG).is_empty());
    }
}
