//! Secret redaction for text haydn keeps: command output in receipts,
//! handoff views, outward-write drafts and every record the store writes
//! (ADR 0101). Well-known credential shapes, the values of environment
//! variables named like secrets and a project's own patterns are replaced
//! by `[redacted:<kind>]` and counted; the text around them is kept.
//! Redacting already redacted text changes nothing.
//!
//! The built-in shapes are the floor. A project's patterns and the
//! environment values only add to what is found: no rule removes or
//! softens a built-in finding.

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
    /// The password of a URL's user information, unless the host is one
    /// reserved for documentation or testing.
    UrlPassword,
    /// The literal value of an environment variable named like a secret.
    EnvValue,
    /// A shape a project declared in `[redact] patterns`.
    Project,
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
            Self::UrlPassword => "url_password",
            Self::EnvValue => "env_value",
            Self::Project => "project",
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

/// A project pattern: a prefix and how long the whole token is.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Pattern {
    /// Names the kind in a finding.
    pub name: String,
    /// The ASCII prefix that starts a token.
    pub prefix: String,
    /// The fewest characters the token has, prefix included; 16 by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_length: Option<usize>,
}

impl Pattern {
    pub fn check(&self) -> Result<(), String> {
        let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
        if self.name.is_empty() || !self.name.chars().all(word) {
            return Err("a redact pattern names its kind with letters, digits, `_` and `-`".into());
        }
        if self.prefix.len() < 3 || !self.prefix.chars().all(|c| c.is_ascii_graphic()) {
            return Err(format!(
                "redact pattern {}: the prefix has at least 3 printable ASCII characters",
                self.name
            ));
        }
        Ok(())
    }

    fn min(&self) -> usize {
        self.min_length.unwrap_or(16).max(self.prefix.len() + 1)
    }
}

/// The project's `[redact]` table (root policy or operator config). Patterns
/// add kinds; there is no way to name one that removes or softens a
/// built-in one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RedactPolicy {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub patterns: Vec<Pattern>,
}

/// What is looked for beyond the built-in shapes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    /// Literal values, longest first.
    pub env_values: Vec<String>,
    pub patterns: Vec<Pattern>,
}

/// Whether an environment variable's name looks secret: it holds `TOKEN`,
/// `KEY`, `SECRET`, `PASSWORD`, `PASSWD` or `CREDENTIAL`, in any case.
pub fn secret_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    ["TOKEN", "KEY", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"]
        .iter()
        .any(|word| upper.contains(word))
}

static AMBIENT: std::sync::OnceLock<Rules> = std::sync::OnceLock::new();
static PROVIDER: std::sync::OnceLock<fn() -> Rules> = std::sync::OnceLock::new();

/// Make the rules `provider` builds the ones [`redact`] applies, built once,
/// the first time something redacts. A process that never redacts (`--help`,
/// a hook event that writes nothing) never pays for reading them.
pub fn install_lazy(provider: fn() -> Rules) {
    let _ = PROVIDER.set(provider);
}

/// Make `rules` the ones [`redact`] applies, once for the process: the
/// binary reads its own environment and installs it at start (the core
/// reaches no environment itself).
pub fn install(rules: Rules) {
    let _ = AMBIENT.set(rules);
}

/// The shortest environment value that counts as a secret.
const MIN_ENV_VALUE: usize = 8;

impl Rules {
    /// The values of the variables among `vars` whose names look secret.
    pub fn from_environment(vars: impl IntoIterator<Item = (String, String)>) -> Self {
        let mut values: Vec<String> = vars
            .into_iter()
            .filter(|(name, value)| secret_name(name) && value.len() >= MIN_ENV_VALUE)
            .map(|(_, value)| value)
            .collect();
        values.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        values.dedup();
        Self {
            env_values: values,
            patterns: Vec::new(),
        }
    }

    /// These rules and `patterns` as well.
    pub fn with_patterns(mut self, patterns: impl IntoIterator<Item = Pattern>) -> Self {
        for pattern in patterns {
            if pattern.check().is_ok() && !self.patterns.contains(&pattern) {
                self.patterns.push(pattern);
            }
        }
        self
    }

    /// The rules installed for this process, or none before [`install`].
    pub fn ambient() -> &'static Rules {
        static NONE: Rules = Rules {
            env_values: Vec::new(),
            patterns: Vec::new(),
        };
        AMBIENT.get_or_init(|| {
            PROVIDER
                .get()
                .map_or_else(|| NONE.clone(), |provider| provider())
        })
    }
}

/// A secret found in text: its kind, the pattern's name for a project
/// kind, and where it stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub kind: SecretKind,
    pub name: Option<String>,
    pub start: usize,
    pub end: usize,
}

impl Hit {
    /// The kind as a finding names it: `github_token`, `project:acme`.
    pub fn label(&self) -> String {
        match &self.name {
            Some(name) => format!("{}:{name}", self.kind.as_str()),
            None => self.kind.as_str().to_owned(),
        }
    }
}

/// The kinds of secret `text` contains, without changing it.
pub fn secrets(text: &str) -> Vec<Redaction> {
    redact(text).1
}

/// `text` with every recognised secret replaced by `[redacted:<kind>]`,
/// and how many of each kind were replaced. Haydn's environment applies.
pub fn redact(text: &str) -> (String, Vec<Redaction>) {
    redact_with(text, Rules::ambient())
}

/// Replace every recognised secret in every string of `value`.
pub fn scrub_value(value: &mut serde_json::Value) -> Vec<Redaction> {
    let mut counts = Vec::new();
    scrub_into(value, &mut counts);
    counts
}

fn scrub_into(value: &mut serde_json::Value, counts: &mut Vec<Redaction>) {
    match value {
        serde_json::Value::String(text) => {
            let (clean, found) = redact(text);
            if !found.is_empty() {
                *text = clean;
                merge(counts, found);
            }
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(|v| scrub_into(v, counts)),
        serde_json::Value::Object(map) => map.values_mut().for_each(|v| scrub_into(v, counts)),
        _ => {}
    }
}

/// `text` with every secret `rules` and the built-in shapes find replaced.
pub fn redact_with(text: &str, rules: &Rules) -> (String, Vec<Redaction>) {
    let mut out = String::with_capacity(text.len());
    let mut counts: BTreeMap<SecretKind, u32> = BTreeMap::new();
    let mut copied = 0;
    for hit in locate(text, rules) {
        // Hits start and end on ASCII bytes or on a literal's own edges, so
        // the slices are on character boundaries.
        out.push_str(&text[copied..hit.start]);
        out.push_str("[redacted:");
        out.push_str(hit.kind.as_str());
        out.push(']');
        *counts.entry(hit.kind).or_default() += 1;
        copied = hit.end;
    }
    out.push_str(&text[copied..]);
    let counts = counts
        .into_iter()
        .map(|(kind, count)| Redaction { kind, count })
        .collect();
    (out, counts)
}

/// Every secret in `text`, in order and without overlap. The built-in
/// shapes are found first and never depend on `rules`; a literal or project
/// hit that overlaps one is dropped, so rules only add.
pub fn locate(text: &str, rules: &Rules) -> Vec<Hit> {
    let bytes = text.as_bytes();
    let mut hits = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let after_word = i > 0 && word(bytes[i - 1]);
        let after_key = i > 0 && key_char(bytes[i - 1]);
        let found = if let Some(found) = url_password(bytes, i) {
            Some(found)
        } else if after_word {
            None
        } else {
            specific(bytes, i).or_else(|| (!after_key).then(|| generic(bytes, i)).flatten())
        };
        match found {
            Some(Found { kind, start, end }) => {
                hits.push(Hit {
                    kind,
                    name: None,
                    start,
                    end,
                });
                i = end.max(i + 1);
            }
            None => i += 1,
        }
    }
    let mut more = Vec::new();
    for value in &rules.env_values {
        more.extend(text.match_indices(value.as_str()).map(|(start, _)| Hit {
            kind: SecretKind::EnvValue,
            name: None,
            start,
            end: start + value.len(),
        }));
    }
    for pattern in &rules.patterns {
        let prefix = pattern.prefix.as_bytes();
        for (start, _) in text.match_indices(pattern.prefix.as_str()) {
            if start > 0 && word(bytes[start - 1]) {
                continue;
            }
            let end = run(bytes, start + prefix.len(), |byte| {
                word(byte) || byte == b'-'
            });
            if end - start >= pattern.min() {
                more.push(Hit {
                    kind: SecretKind::Project,
                    name: Some(pattern.name.clone()),
                    start,
                    end,
                });
            }
        }
    }
    more.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)));
    for hit in more {
        let clear = hits
            .iter()
            .all(|other| hit.end <= other.start || other.end <= hit.start);
        if clear {
            hits.push(hit);
        }
    }
    hits.sort_by_key(|hit| (hit.start, hit.end));
    hits
}

/// A secret at `start..end`; text before `start` is kept.
struct Found {
    kind: SecretKind,
    start: usize,
    end: usize,
}

/// The password of `scheme://user:password@host`, unless `host` is one
/// reserved for documentation or testing, or the value is a placeholder.
fn url_password(bytes: &[u8], i: usize) -> Option<Found> {
    if i == 0 || !bytes[i - 1].is_ascii_alphanumeric() || !starts(bytes, i, b"://") {
        return None;
    }
    let stop = |byte: u8| {
        byte.is_ascii_whitespace() || matches!(byte, b'/' | b'?' | b'#' | b'"' | b'\'' | b'`')
    };
    let from = i + 3;
    let at = run(bytes, from, |byte| !stop(byte) && byte != b'@');
    if bytes.get(at) != Some(&b'@') {
        return None;
    }
    let colon = bytes[from..at].iter().position(|&byte| byte == b':')?;
    let start = from + colon + 1;
    let password = &bytes[start..at];
    if password.len() < 3 || b"$%{[<*(".contains(&password[0]) {
        return None;
    }
    let host_end = run(bytes, at + 1, |byte| !stop(byte) && byte != b'@');
    let host = String::from_utf8_lossy(&bytes[at + 1..host_end]);
    (!documentation_host(&host)).then_some(Found {
        kind: SecretKind::UrlPassword,
        start,
        end: at,
    })
}

/// Whether `host` is reserved for documentation or testing: `example.com`,
/// `example.org` and `example.net` (RFC 2606), the `.test`, `.example`,
/// `.invalid` and `.localhost` names, `localhost` (RFC 6761), and what
/// stands under them.
pub fn documentation_host(host: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    let host = host.rsplit('@').next().unwrap_or_default();
    let host = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    let host = host.trim_end_matches('.');
    let under = |name: &str| host == name || host.ends_with(&format!(".{name}"));
    ["example.com", "example.org", "example.net"]
        .into_iter()
        .chain(["test", "example", "invalid", "localhost"])
        .any(under)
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
        let header = &bytes[i..line];
        // Text after the header on its line does not hide the key.
        if find(header, 0, b"PRIVATE KEY-----").is_some()
            || find(header, 0, b"PRIVATE KEY BLOCK-----").is_some()
        {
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

    fn synthetic_token() -> String {
        // Assembled at run time: no source line holds a token.
        format!("{}{}", "ghp_", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6")
    }

    #[test]
    fn a_url_password_is_a_secret_unless_the_host_is_for_documentation() {
        let secret = |url: &str| redact_with(url, &Rules::default()).1;
        let found = secret("postgres://admin:hunter2hunter2@db.internal.corp:5432/app");
        assert_eq!(found[0].kind, SecretKind::UrlPassword);
        assert_eq!(
            redact_with("see https://u:pw-pw-pw@db.corp/x", &Rules::default()).0,
            "see https://u:[redacted:url_password]@db.corp/x"
        );
        for host in [
            "api.example.com",
            "example.org",
            "a.b.example.net:8080",
            "svc.test",
            "box.example",
            "x.invalid",
            "localhost:5432",
            "db.localhost",
        ] {
            let url = format!("https://admin:hunter2hunter2@{host}/path");
            assert!(secret(&url).is_empty(), "{url}");
        }
        for host in ["example.com.evil.io", "notexample.com", "testing.dev"] {
            let url = format!("https://admin:hunter2hunter2@{host}/path");
            assert!(!secret(&url).is_empty(), "{url}");
        }
        for text in [
            "git@github.com:org/repo.git",
            "ssh://git@github.com/org/repo",
            "https://user:${PASSWORD}@host.corp/",
            "https://user:@host.corp/",
            "https://user:[redacted:url_password]@host.corp/",
        ] {
            assert!(secret(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn environment_values_of_secret_names_are_found_literally() {
        let vars = [
            ("MY_API_TOKEN", "zq81-literal-value"),
            ("db_password", "pw-with-spaces ok"),
            ("Service_Credential", "cred-123456"),
            ("SHORT_SECRET", "short"),
            ("EDITOR", "vim-the-long-editor"),
            ("PASSWD_FILE", "/etc/pw/file"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned()));
        let rules = Rules::from_environment(vars);
        assert!(secret_name("x_KeY_y") && !secret_name("EDITOR"));
        let (text, found) = redact_with(
            "a zq81-literal-value b pw-with-spaces ok c cred-123456 d short e vim-the-long-editor",
            &rules,
        );
        assert_eq!(
            text,
            "a [redacted:env_value] b [redacted:env_value] c [redacted:env_value] d short e vim-the-long-editor"
        );
        assert_eq!(found[0].count, 3);
        assert_eq!(redact_with(&text, &rules).0, text);
        assert_eq!(rules.env_values.iter().filter(|v| v.len() < 8).count(), 0);
    }

    #[test]
    fn project_patterns_add_kinds_and_never_remove_a_built_in_one() {
        let sample = format!(
            "{} AKIAIOSFODNN7EXAMPLE Bearer abcdefghijklmnop0123 acme_tok-0123456789abcdef",
            synthetic_token()
        );
        let bare = locate(&sample, &Rules::default());
        let pattern = |name: &str, prefix: &str, min: Option<usize>| Pattern {
            name: name.into(),
            prefix: prefix.into(),
            min_length: min,
        };
        let rules = Rules::default().with_patterns([
            pattern("acme", "acme_tok-", None),
            // Patterns that try to cover or shadow built-in shapes.
            pattern("github_token", "ghp_", Some(10_000)),
            pattern("shadow", "ghp_", Some(5)),
            pattern("wide", "AKIA", Some(5)),
            pattern("bad", "ab", None),
        ]);
        let with = locate(&sample, &rules);
        for hit in &bare {
            assert!(with.contains(hit), "built-in {hit:?} lost");
        }
        assert!(
            with.iter()
                .any(|hit| hit.kind == SecretKind::Project && hit.label() == "project:acme")
        );
        assert_eq!(with.len(), bare.len() + 1, "{with:?}");
        assert!(
            redact_with("acme_tok-0123456789abcdef", &Rules::default())
                .1
                .is_empty()
        );
        // A policy cannot even spell a removal.
        assert!(toml::from_str::<RedactPolicy>("allow = [\"ghp_\"]").is_err());
        assert!(
            toml::from_str::<RedactPolicy>(
                "[[patterns]]\nname=\"a\"\nprefix=\"abc_\"\nignore=true"
            )
            .is_err()
        );
    }

    #[test]
    fn a_json_value_is_scrubbed_in_every_string() {
        let token = synthetic_token();
        let mut value = serde_json::json!({"a": [format!("x {token}")], "b": {"c": token}, "n": 1});
        let counts = scrub_value(&mut value);
        assert!(!value.to_string().contains(&token));
        assert_eq!(counts[0].count, 2);
    }
}
