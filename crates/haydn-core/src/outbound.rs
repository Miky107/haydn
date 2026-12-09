//! Lint text meant for third parties, such as a pull request body or a
//! review comment, for what should stay inside: the repository's
//! internal terms, haydn run and attempt ids, and runs of raw commit shas.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The root policy's `[outbound]` table.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutboundPolicy {
    /// Words that name internal systems, matched whole and case-blind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub internal_terms: Vec<String>,
    /// How many raw 40-hex commit shas a text may carry; 1 by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_shas: Option<usize>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    /// A configured internal term.
    InternalTerm,
    /// A UUID v4, the shape of a haydn run or attempt id.
    HaydnId,
    /// A raw 40-hex commit sha past the policy's limit.
    Sha,
}

/// One thing that should not leave the repository as written.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub struct Finding {
    pub kind: FindingKind,
    /// 1-based line of the match.
    pub line: usize,
    /// 1-based column, in characters.
    pub column: usize,
    /// The matched text.
    pub text: String,
    pub detail: String,
}

/// What `text check` reports.
#[derive(Debug, Serialize, JsonSchema)]
pub struct TextReport {
    pub schema_version: u32,
    /// Whether the text has no findings.
    pub clean: bool,
    pub findings: Vec<Finding>,
}

pub fn check(text: &str, policy: &OutboundPolicy) -> TextReport {
    let mut findings = Vec::new();
    let mut shas = 0;
    let max_shas = policy.max_shas.unwrap_or(1);
    for (index, line) in text.lines().enumerate() {
        for (column, word) in tokens(line) {
            let at = |kind, detail: String| Finding {
                kind,
                line: index + 1,
                column,
                text: word.to_owned(),
                detail,
            };
            if is_uuid_v4(word) {
                findings.push(at(
                    FindingKind::HaydnId,
                    "has the shape of a haydn run or attempt id; describe the change instead"
                        .into(),
                ));
            } else if word.len() == 40 && word.bytes().all(|b| b.is_ascii_hexdigit()) {
                shas += 1;
                if shas > max_shas {
                    findings.push(at(
                        FindingKind::Sha,
                        format!("more than {max_shas} raw commit sha; name the change or link it"),
                    ));
                }
            }
        }
        let lower = line.to_lowercase();
        for term in &policy.internal_terms {
            for column in whole_matches(&lower, &term.to_lowercase()) {
                findings.push(Finding {
                    kind: FindingKind::InternalTerm,
                    line: index + 1,
                    column,
                    text: line
                        .chars()
                        .skip(column - 1)
                        .take(term.chars().count())
                        .collect(),
                    detail: format!("`{term}` is an internal term"),
                });
            }
        }
    }
    findings.sort_by_key(|finding| (finding.line, finding.column));
    TextReport {
        schema_version: 1,
        clean: findings.is_empty(),
        findings,
    }
}

/// Words of a line with their 1-based character column: runs of
/// letters, digits, `-` and `_`.
fn tokens(line: &str) -> impl Iterator<Item = (usize, &str)> {
    let word = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    let mut chars = line.char_indices().enumerate().peekable();
    std::iter::from_fn(move || {
        while let Some((column, (start, c))) = chars.next() {
            if !word(c) {
                continue;
            }
            let mut end = start + c.len_utf8();
            while let Some((_, (at, next))) = chars.peek().copied() {
                if !word(next) {
                    break;
                }
                end = at + next.len_utf8();
                chars.next();
            }
            return Some((column + 1, &line[start..end]));
        }
        None
    })
}

fn is_uuid_v4(word: &str) -> bool {
    let bytes = word.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
        && bytes[14] == b'4'
        && matches!(bytes[19].to_ascii_lowercase(), b'8' | b'9' | b'a' | b'b')
}

/// 1-based character columns where `term` stands as a whole word.
fn whole_matches(line: &str, term: &str) -> Vec<usize> {
    if term.is_empty() {
        return Vec::new();
    }
    let boundary = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '_');
    line.match_indices(term)
        .filter(|(at, _)| {
            boundary(line[..*at].chars().next_back())
                && boundary(line[at + term.len()..].chars().next())
        })
        .map(|(at, _)| line[..at].chars().count() + 1)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str, policy: &OutboundPolicy) -> Vec<(FindingKind, usize, usize)> {
        check(text, policy)
            .findings
            .into_iter()
            .map(|finding| (finding.kind, finding.line, finding.column))
            .collect()
    }

    #[test]
    fn terms_ids_and_shas_are_found_where_they_stand() {
        let policy = OutboundPolicy {
            internal_terms: vec!["Haydn Store".into(), "zeta".into()],
            ..OutboundPolicy::default()
        };
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let text = format!(
            "The haydn store moved.\nzetas are fine, zeta is not.\n\
             run 6f1c2a0e-3b4d-4e5f-8a6b-7c8d9e0f1a2b\n{sha} then {sha}\n"
        );
        assert_eq!(
            kinds(&text, &policy),
            [
                (FindingKind::InternalTerm, 1, 5),
                (FindingKind::InternalTerm, 2, 17),
                (FindingKind::HaydnId, 3, 5),
                (FindingKind::Sha, 4, 47),
            ]
        );
        let report = check(&text, &policy);
        assert_eq!(report.findings[0].text, "haydn store");
        assert!(!report.clean);
        assert!(check("6f1c2a0e-3b4d-1e5f-8a6b-7c8d9e0f1a2b", &policy).clean);
    }
}
