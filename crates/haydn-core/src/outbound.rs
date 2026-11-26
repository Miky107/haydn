//! Lint text meant for third parties, such as a pull request body or a
//! review comment, for what should stay inside: the repository's
//! internal terms, haydn run and attempt ids, runs of raw commit shas,
//! and prose in a language other than the one the policy expects.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The root policy's `[outbound]` table.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutboundPolicy {
    /// Words that name internal systems, matched whole and case-blind.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub internal_terms: Vec<String>,
    /// The language outbound prose is written in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<Language>,
    /// How many raw 40-hex commit shas a text may carry; 1 by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_shas: Option<usize>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    En,
    Es,
}

impl Language {
    const ALL: [Language; 2] = [Language::En, Language::Es];

    fn stopwords(self) -> &'static [&'static str] {
        match self {
            Language::En => &[
                "the", "and", "is", "are", "was", "this", "that", "with", "for", "of", "to", "it",
                "not", "be", "have", "has", "we", "you", "which", "when", "from", "but", "or",
                "an", "will", "would", "should", "can", "there", "these", "they", "on",
            ],
            Language::Es => &[
                "el", "la", "los", "las", "de", "del", "que", "y", "es", "en", "un", "una", "por",
                "para", "con", "no", "se", "lo", "al", "como", "pero", "más", "este", "esta",
                "son", "está", "también", "cuando", "sin", "sobre", "hay", "ya",
            ],
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Language::En => "en",
            Language::Es => "es",
        }
    }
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
    /// A paragraph that reads as another language than the policy's.
    Language,
}

/// One thing that should not leave the repository as written.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub struct Finding {
    pub kind: FindingKind,
    /// 1-based line of the match.
    pub line: usize,
    /// 1-based column, in characters.
    pub column: usize,
    /// The matched text; for a language finding, the paragraph's first words.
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

/// The fewest stopwords a paragraph needs before its language is judged.
const LANGUAGE_EVIDENCE: usize = 4;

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
    if let Some(expected) = policy.language {
        findings.extend(language(text, expected));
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

/// Paragraphs outside fenced code whose stopwords favour another language.
fn language(text: &str, expected: Language) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut fenced = false;
    let mut paragraph: Vec<(usize, &str)> = Vec::new();
    let mut flush = |paragraph: &mut Vec<(usize, &str)>| {
        if let Some(finding) = judge(paragraph, expected) {
            findings.push(finding);
        }
        paragraph.clear();
    };
    for (index, line) in text.lines().enumerate() {
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            fenced = !fenced;
            flush(&mut paragraph);
        } else if fenced {
            continue;
        } else if line.trim().is_empty() {
            flush(&mut paragraph);
        } else {
            paragraph.push((index + 1, line));
        }
    }
    flush(&mut paragraph);
    findings
}

fn judge(paragraph: &[(usize, &str)], expected: Language) -> Option<Finding> {
    let (line, _) = *paragraph.first()?;
    let words: Vec<String> = paragraph
        .iter()
        .flat_map(|(_, text)| prose(text))
        .map(|word| word.to_lowercase())
        .collect();
    let score = |language: Language| {
        words
            .iter()
            .filter(|word| language.stopwords().contains(&word.as_str()))
            .count()
    };
    let own = score(expected);
    let (other, hits) = Language::ALL
        .into_iter()
        .filter(|language| *language != expected)
        .map(|language| (language, score(language)))
        .max_by_key(|(_, hits)| *hits)?;
    if hits < LANGUAGE_EVIDENCE || hits <= own * 2 {
        return None;
    }
    Some(Finding {
        kind: FindingKind::Language,
        line,
        column: 1,
        text: words.iter().take(6).cloned().collect::<Vec<_>>().join(" "),
        detail: format!(
            "reads as {} ({hits} stopwords against {own}); the policy expects {}",
            other.as_str(),
            expected.as_str()
        ),
    })
}

/// The words of a line outside inline code spans.
fn prose(line: &str) -> Vec<&str> {
    line.split('`')
        .step_by(2)
        .flat_map(|part| {
            part.split(|c: char| !c.is_alphabetic())
                .filter(|word| !word.is_empty())
        })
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

    #[test]
    fn a_paragraph_in_another_language_is_flagged_outside_code() {
        let policy = OutboundPolicy {
            language: Some(Language::Es),
            ..OutboundPolicy::default()
        };
        let spanish = "Este cambio corrige el error de la carga y no toca los datos.";
        let english = "This change fixes the bug in the loader and it is not breaking.";
        assert!(check(spanish, &policy).clean);
        let text = format!("{spanish}\n\n{english}\n\n```\nthe and is are was this\n```\n");
        assert_eq!(kinds(&text, &policy), [(FindingKind::Language, 3, 1)]);
        assert!(check("Fix `the and is are was` en el código.", &policy).clean);
        assert!(check("ok, see PR.", &policy).clean);
    }
}
