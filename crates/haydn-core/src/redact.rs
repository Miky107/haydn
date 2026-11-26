//! Secret redaction for text haydn keeps: command output in receipts,
//! handoff views and outward-write drafts. Well-known credential shapes are
//! replaced by `[redacted:<kind>]` and counted; the text around them is
//! kept. Redacting already redacted text changes nothing.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The shape of a credential the redactor recognises.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum SecretKind {
    /// A GitHub token: `ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_` or `github_pat_`.
    GithubToken,
    /// A Slack token: `xoxa-`, `xoxb-`, `xoxp-`, `xoxo-`, `xoxs-` or `xoxr-`.
    SlackToken,
    /// An AWS access key id: `AKIA` or `ASIA` and 16 more characters.
    AwsAccessKey,
    /// The credential of a `Bearer` authorization header.
    BearerToken,
    /// A PEM private key block, from its BEGIN line to its END line.
    PrivateKey,
    /// A high-entropy value assigned to a key named like a secret, token,
    /// password or API key.
    GenericSecret,
}

impl SecretKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GithubToken => "github_token",
            Self::SlackToken => "slack_token",
            Self::AwsAccessKey => "aws_access_key",
            Self::BearerToken => "bearer_token",
            Self::PrivateKey => "private_key",
            Self::GenericSecret => "generic_secret",
        }
    }
}

/// How many secrets of one kind were replaced.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Redaction {
    pub kind: SecretKind,
    pub count: u32,
}

/// Merge `more` into `counts`, one entry per kind, ordered by kind.
pub fn merge(counts: &mut Vec<Redaction>, more: Vec<Redaction>) {
    let mut by_kind: BTreeMap<SecretKind, u32> = BTreeMap::new();
    for redaction in counts.drain(..).chain(more) {
        let count = by_kind.entry(redaction.kind).or_default();
        *count = count.saturating_add(redaction.count);
    }
    counts.extend(
        by_kind
            .into_iter()
            .map(|(kind, count)| Redaction { kind, count }),
    );
}

/// The kinds of secret `text` contains, without changing it.
pub fn secrets(text: &str) -> Vec<Redaction> {
    redact(text).1
}

/// `text` with every recognised secret replaced by `[redacted:<kind>]`,
/// and how many of each kind were replaced.
pub fn redact(text: &str) -> (String, Vec<Redaction>) {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut counts: BTreeMap<SecretKind, u32> = BTreeMap::new();
    let mut copied = 0;
    let mut i = 0;
    while i < bytes.len() {
        let after_word = i > 0 && word(bytes[i - 1]);
        let after_key = i > 0 && key_char(bytes[i - 1]);
        let found = if after_word {
            None
        } else {
            specific(bytes, i).or_else(|| (!after_key).then(|| generic(bytes, i)).flatten())
        };
        match found {
            Some(Found { kind, start, end }) => {
                // Matches start and end on ASCII bytes, so the slices are
                // on character boundaries.
                out.push_str(&text[copied..start]);
                out.push_str("[redacted:");
                out.push_str(kind.as_str());
                out.push(']');
                *counts.entry(kind).or_default() += 1;
                copied = end;
                i = end;
            }
            None => i += 1,
        }
    }
    out.push_str(&text[copied..]);
    let counts = counts
        .into_iter()
        .map(|(kind, count)| Redaction { kind, count })
        .collect();
    (out, counts)
}

/// A secret at `start..end`; text before `start` is kept.
struct Found {
    kind: SecretKind,
    start: usize,
    end: usize,
}

fn word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn key_char(byte: u8) -> bool {
    word(byte) || matches!(byte, b'-' | b'.')
}

fn run(bytes: &[u8], from: usize, accept: impl Fn(u8) -> bool) -> usize {
    bytes[from..]
        .iter()
        .position(|&byte| !accept(byte))
        .map_or(bytes.len(), |offset| from + offset)
}

fn starts(bytes: &[u8], at: usize, prefix: &[u8]) -> bool {
    bytes[at..].starts_with(prefix)
}

fn starts_ignoring_case(bytes: &[u8], at: usize, prefix: &[u8]) -> bool {
    bytes.len() - at >= prefix.len() && bytes[at..at + prefix.len()].eq_ignore_ascii_case(prefix)
}

fn specific(bytes: &[u8], i: usize) -> Option<Found> {
    let whole = |kind, end| {
        Some(Found {
            kind,
            start: i,
            end,
        })
    };
    for prefix in [
        &b"github_pat_"[..],
        b"ghp_",
        b"gho_",
        b"ghu_",
        b"ghs_",
        b"ghr_",
    ] {
        if starts(bytes, i, prefix) {
            let end = run(bytes, i + prefix.len(), word);
            if end - (i + prefix.len()) >= 20 {
                return whole(SecretKind::GithubToken, end);
            }
        }
    }
    if starts(bytes, i, b"xox")
        && bytes
            .get(i + 3)
            .is_some_and(|byte| b"abposr".contains(byte))
        && bytes.get(i + 4) == Some(&b'-')
    {
        let end = run(bytes, i + 5, |byte| {
            byte.is_ascii_alphanumeric() || byte == b'-'
        });
        if end - (i + 5) >= 10 {
            return whole(SecretKind::SlackToken, end);
        }
    }
    if starts(bytes, i, b"AKIA") || starts(bytes, i, b"ASIA") {
        let end = run(bytes, i + 4, |byte| {
            byte.is_ascii_uppercase() || byte.is_ascii_digit()
        });
        if end - (i + 4) == 16 && !bytes.get(end).copied().is_some_and(word) {
            return whole(SecretKind::AwsAccessKey, end);
        }
    }
    if starts_ignoring_case(bytes, i, b"bearer") {
        let token = run(bytes, i + 6, |byte| byte == b' ');
        if token > i + 6 {
            let end = run(bytes, token, |byte| {
                byte.is_ascii_alphanumeric() || b"-._~+/".contains(&byte)
            });
            let end = run(bytes, end, |byte| byte == b'=');
            if end - token >= 12 {
                return Some(Found {
                    kind: SecretKind::BearerToken,
                    start: token,
                    end,
                });
            }
        }
    }
    if starts(bytes, i, b"-----BEGIN ") {
        let line = run(bytes, i, |byte| byte != b'\n');
        if bytes[i..line].ends_with(b"PRIVATE KEY-----") {
            let end = find(bytes, line, b"-----END ")
                .map(|at| run(bytes, at, |byte| byte != b'\n'))
                .unwrap_or(bytes.len());
            return whole(SecretKind::PrivateKey, end);
        }
    }
    None
}

fn find(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

const SECRET_KEYS: [&str; 8] = [
    "secret",
    "token",
    "password",
    "passwd",
    "api_key",
    "apikey",
    "api-key",
    "access_key",
];

/// `key = value` or `key: value`, quoted or not, where the key names a
/// secret and the value is long, mixes letters and digits and has high
/// entropy. Only the value is replaced.
fn generic(bytes: &[u8], i: usize) -> Option<Found> {
    let key_end = run(bytes, i, key_char);
    if key_end == i {
        return None;
    }
    let key = String::from_utf8_lossy(&bytes[i..key_end]).to_ascii_lowercase();
    if !SECRET_KEYS.iter().any(|name| key.contains(name)) {
        return None;
    }
    let quote = |byte: u8| matches!(byte, b'"' | b'\'');
    let blank = |byte: u8| matches!(byte, b' ' | b'\t');
    let mut at = key_end;
    if bytes.get(at).copied().is_some_and(quote) {
        at += 1;
    }
    at = run(bytes, at, blank);
    if !matches!(bytes.get(at), Some(b'=' | b':')) {
        return None;
    }
    at = run(bytes, at + 1, blank);
    if bytes.get(at).copied().is_some_and(quote) {
        at += 1;
    }
    let end = run(bytes, at, |byte| {
        byte.is_ascii_graphic() && !b"\"'`,;&<>()[]{}".contains(&byte)
    });
    let value = &bytes[at..end];
    let mixed = value.iter().any(u8::is_ascii_digit) && value.iter().any(u8::is_ascii_alphabetic);
    (value.len() >= 16 && mixed && entropy(value) >= 3.0).then_some(Found {
        kind: SecretKind::GenericSecret,
        start: at,
        end,
    })
}

/// Shannon entropy in bits per byte.
fn entropy(value: &[u8]) -> f64 {
    let mut counts = [0u32; 256];
    for &byte in value {
        counts[usize::from(byte)] += 1;
    }
    let total = value.len() as f64;
    counts
        .iter()
        .filter(|&&count| count > 0)
        .map(|&count| {
            let share = f64::from(count) / total;
            -share * share.log2()
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(text: &str) -> Vec<(SecretKind, u32)> {
        secrets(text)
            .into_iter()
            .map(|redaction| (redaction.kind, redaction.count))
            .collect()
    }

    #[test]
    fn each_shape_is_replaced_and_counted() {
        let cases = [
            (
                "push with ghp_0123456789abcdefABCDEF0123456789abcd now",
                "push with [redacted:github_token] now",
                SecretKind::GithubToken,
            ),
            (
                "pat=github_pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyz",
                "pat=[redacted:github_token]",
                SecretKind::GithubToken,
            ),
            (
                "SLACK xoxb-1234567890-abcdefghij end",
                "SLACK [redacted:slack_token] end",
                SecretKind::SlackToken,
            ),
            (
                "key AKIAIOSFODNN7EXAMPLE.",
                "key [redacted:aws_access_key].",
                SecretKind::AwsAccessKey,
            ),
            (
                "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.e30.abc==\n",
                "Authorization: Bearer [redacted:bearer_token]\n",
                SecretKind::BearerToken,
            ),
            (
                "a\n-----BEGIN RSA PRIVATE KEY-----\nMIIB\n-----END RSA PRIVATE KEY-----\nb",
                "a\n[redacted:private_key]\nb",
                SecretKind::PrivateKey,
            ),
            (
                "export API_KEY=\"q8Zr2LmX0pT4vN7wK1sB\"",
                "export API_KEY=\"[redacted:generic_secret]\"",
                SecretKind::GenericSecret,
            ),
            (
                "{\"client_secret\": \"a1b2c3d4e5f6g7h8i9j0\"}",
                "{\"client_secret\": \"[redacted:generic_secret]\"}",
                SecretKind::GenericSecret,
            ),
        ];
        for (text, expected, kind) in cases {
            let (redacted, counts) = redact(text);
            assert_eq!(redacted, expected, "{text}");
            assert_eq!(counts, [Redaction { kind, count: 1 }], "{text}");
            assert_eq!(redact(&redacted), (redacted.clone(), Vec::new()));
        }
    }

    #[test]
    fn ordinary_text_is_kept() {
        for text in [
            "token_count: 12345678901234567890",
            "password_file: /etc/haydn/secret.txt",
            "the token is required",
            "secret = 0000000000000000000000",
            "AKIAIOSFODNN7EXAMPLE1 is too long",
            "myghp_0123456789abcdefABCDEF0123456789abcd",
            "Bearer short",
            "-----BEGIN PUBLIC KEY-----\nMIIB\n-----END PUBLIC KEY-----",
            "tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904",
            "ñandú ghp_",
        ] {
            assert_eq!(redact(text), (text.to_owned(), Vec::new()), "{text}");
        }
    }

    #[test]
    fn counts_are_per_kind_and_merge() {
        let text = "ghp_0123456789abcdefABCDEF0123456789abcd \
                    ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 \
                    é AKIAIOSFODNN7EXAMPLE";
        assert_eq!(
            kinds(text),
            [(SecretKind::GithubToken, 2), (SecretKind::AwsAccessKey, 1)]
        );
        let mut counts = secrets(text);
        merge(
            &mut counts,
            secrets("ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"),
        );
        assert_eq!(
            counts[0],
            Redaction {
                kind: SecretKind::GithubToken,
                count: 3
            }
        );
        let unterminated = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1r";
        assert_eq!(redact(unterminated).0, "[redacted:private_key]");
    }
}
