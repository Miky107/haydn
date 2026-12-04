//! What a send carries, the scan that finds secrets in it, and the seeds
//! that qualify a scanner (ADR 0101). A finding names where a secret is and
//! what kind it is; no function here returns, formats or stores its value.

use sha2::{Digest, Sha256};

use super::{Basis, Outcome, PushPlan, Raw};
use crate::redact::{self, Hit};

/// The lines a commit added to one file, with their numbers there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileAdds {
    /// The commit that added them; `None` for a snapshot.
    pub commit: Option<String>,
    pub path: String,
    pub lines: Vec<(usize, String)>,
}

/// A part of what is sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unit {
    /// Added lines of a file, or a commit message under the name `(message)`.
    File(FileAdds),
    /// A prompt or a body, with its name.
    Text { label: String, text: String },
}

/// Everything one send carries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Content {
    pub units: Vec<Unit>,
}

impl Content {
    pub fn text(label: &str, text: impl Into<String>) -> Self {
        Self {
            units: vec![Unit::Text {
                label: label.to_owned(),
                text: text.into(),
            }],
        }
    }

    /// The sha256 of the content and its size in bytes. Each field is
    /// length-prefixed, so no two contents share a hash by moving text
    /// between fields.
    pub fn digest(&self) -> (String, u64) {
        let mut hasher = Sha256::new();
        let mut bytes = 0u64;
        let field = |hasher: &mut Sha256, text: &str| {
            hasher.update((text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        };
        for unit in &self.units {
            match unit {
                Unit::File(file) => {
                    field(&mut hasher, "file");
                    field(&mut hasher, file.commit.as_deref().unwrap_or(""));
                    field(&mut hasher, &file.path);
                    for (number, text) in &file.lines {
                        field(&mut hasher, &number.to_string());
                        field(&mut hasher, text);
                        bytes += text.len() as u64;
                    }
                }
                Unit::Text { label, text } => {
                    field(&mut hasher, "text");
                    field(&mut hasher, label);
                    field(&mut hasher, text);
                    bytes += text.len() as u64;
                }
            }
        }
        (hex(&hasher.finalize()), bytes)
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Where a finding stands.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Location {
    Line {
        path: String,
        line: usize,
        commit: Option<String>,
    },
    /// A character offset in a prompt or a body.
    Offset { label: String, offset: usize },
}

impl std::fmt::Display for Location {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Line { path, line, commit } => {
                write!(out, "{path}:{line}")?;
                if let Some(commit) = commit {
                    write!(out, " (commit {})", &commit[..commit.len().min(8)])?;
                }
                Ok(())
            }
            Self::Offset { label, offset } => write!(out, "{label}, offset {offset}"),
        }
    }
}

/// A secret, or an allow marker, found in what is sent.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub location: Location,
    /// `github_token`, `project:acme`, `allow_marker`, `scanner:gitleaks:rule`.
    pub kind: String,
}

impl std::fmt::Display for Finding {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "{} at {}", self.kind, self.location)
    }
}

/// Line markers that ask a scanner to skip the line.
pub const ALLOW_MARKERS: [&str; 5] = [
    "gitleaks:allow",
    "betterleaks:allow",
    "trufflehog:ignore",
    "pragma: allowlist secret",
    "nosecret",
];

/// The built-in scan of `content`: the redactor's shapes, the environment's
/// values and the project's patterns, and every allow marker on an added
/// line. A marker suppresses nothing here: it is a finding of its own, and
/// the secret on its line is still found.
pub fn floor(content: &Content, rules: &redact::Rules, markers: &[String]) -> Vec<Finding> {
    let mut found = Vec::new();
    for unit in &content.units {
        match unit {
            Unit::Text { label, text } => {
                for hit in redact::locate(text, rules) {
                    found.push(Finding {
                        location: Location::Offset {
                            label: label.clone(),
                            offset: text[..hit.start].chars().count(),
                        },
                        kind: hit.label(),
                    });
                }
            }
            Unit::File(file) => {
                let mut offsets = Vec::with_capacity(file.lines.len());
                let mut joined = String::new();
                for (_, text) in &file.lines {
                    offsets.push(joined.len());
                    joined.push_str(text);
                    joined.push('\n');
                }
                let at = |hit: &Hit| {
                    let index = offsets.partition_point(|&start| start <= hit.start) - 1;
                    Location::Line {
                        path: file.path.clone(),
                        line: file.lines[index].0,
                        commit: file.commit.clone(),
                    }
                };
                if !joined.is_empty() {
                    for hit in redact::locate(&joined, rules) {
                        found.push(Finding {
                            location: at(&hit),
                            kind: hit.label(),
                        });
                    }
                }
                for (number, text) in &file.lines {
                    let lower = text.to_ascii_lowercase();
                    let marked = ALLOW_MARKERS
                        .iter()
                        .map(|marker| (*marker).to_owned())
                        .chain(markers.iter().map(|marker| marker.to_ascii_lowercase()))
                        .any(|marker| lower.contains(&marker));
                    if marked {
                        found.push(Finding {
                            location: Location::Line {
                                path: file.path.clone(),
                                line: *number,
                                commit: file.commit.clone(),
                            },
                            kind: "allow_marker".to_owned(),
                        });
                    }
                }
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// A scanner's findings as this push's: its qualified report, within the
/// paths the push changed, its rule ids redacted.
pub fn scanner_findings(name: &str, outcome: &Outcome, plan: &PushPlan) -> Vec<Finding> {
    if !outcome.qualified {
        return Vec::new();
    }
    let everywhere = matches!(plan.basis, Basis::Snapshot { .. });
    outcome
        .findings
        .iter()
        .filter(|raw| {
            raw.path
                .as_ref()
                .is_some_and(|path| everywhere || plan.changed.contains(path))
        })
        .map(|raw| Finding {
            location: Location::Line {
                path: raw.path.clone().unwrap_or_default(),
                line: usize::try_from(raw.line.unwrap_or(0)).unwrap_or(0),
                commit: None,
            },
            kind: format!("scanner:{name}:{}", redact::redact(&raw.rule).0),
        })
        .collect()
}

/// Secrets a scanner must catch before its findings count. They are made
/// at run time from a string no scanner has seen, so no file holds one; the
/// key is a block of the shape a key has, never a key that opens anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seeds {
    pub token: String,
    pub key: String,
}

pub const TOKEN_PATH: &str = "seed/token.env";
pub const KEY_PATH: &str = "seed/key.pem";

impl Seeds {
    pub fn from_entropy(entropy: &str) -> Self {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        let stream = |label: &str, length: usize, alphabet: &[u8]| -> String {
            let mut out = String::new();
            let mut round = 0u32;
            while out.len() < length {
                let block = Sha256::digest(format!("{entropy}\u{1f}{label}\u{1f}{round}"));
                out.extend(
                    block
                        .iter()
                        .map(|byte| char::from(alphabet[usize::from(*byte) % alphabet.len()])),
                );
                round += 1;
            }
            out.truncate(length);
            out
        };
        let token = format!("{}{}", "ghp_", stream("token", 36, ALPHABET));
        let body: Vec<String> = (0..8)
            .map(|line| {
                stream(
                    &format!("key{line}"),
                    64,
                    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/",
                )
            })
            .collect();
        let key = format!(
            "{}{}\n{}\n{}{}\n",
            "-----BEGIN ",
            "PRIVATE KEY-----",
            body.join("\n"),
            "-----END ",
            "PRIVATE KEY-----"
        );
        Self { token, key }
    }

    /// The files a scanner is run on to qualify it.
    pub fn files(&self) -> [(&'static str, String); 2] {
        [
            (TOKEN_PATH, format!("GITHUB_TOKEN={}\n", self.token)),
            (KEY_PATH, self.key.clone()),
        ]
    }

    /// Whether `findings` caught both seeds.
    pub fn caught(&self, findings: &[Raw]) -> bool {
        [TOKEN_PATH, KEY_PATH].iter().all(|seed| {
            findings
                .iter()
                .any(|raw| raw.path.as_deref().map(|p| p.trim_start_matches("./")) == Some(*seed))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> redact::Rules {
        redact::Rules::default()
    }

    fn token() -> String {
        format!("{}{}", "ghp_", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6")
    }

    fn file(path: &str, lines: &[(usize, &str)]) -> Unit {
        Unit::File(FileAdds {
            commit: Some("0123456789abcdef".into()),
            path: path.into(),
            lines: lines.iter().map(|(n, t)| (*n, (*t).to_owned())).collect(),
        })
    }

    #[test]
    fn a_finding_names_the_file_and_line_and_never_the_value() {
        let secret = token();
        let content = Content {
            units: vec![file(
                "src/a.rs",
                &[
                    (3, "let a = 1;"),
                    (40, &format!("let t = \"{secret}\";")),
                    (41, "ok"),
                ],
            )],
        };
        let found = floor(&content, &rules(), &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].to_string(),
            "github_token at src/a.rs:40 (commit 01234567)"
        );
        assert!(!format!("{found:?}").contains(&secret));
        let prompt = Content::text("prompt", format!("use {secret} please"));
        let found = floor(&prompt, &rules(), &[]);
        assert_eq!(found[0].to_string(), "github_token at prompt, offset 4");
    }

    #[test]
    fn a_multi_line_key_is_found_at_its_first_line() {
        let key = Seeds::from_entropy("t").key;
        let lines: Vec<(usize, &str)> = key.lines().enumerate().map(|(n, l)| (n + 7, l)).collect();
        let found = floor(
            &Content {
                units: vec![file("k.pem", &lines)],
            },
            &rules(),
            &[],
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind, "private_key");
        assert!(found[0].to_string().starts_with("private_key at k.pem:7"));
    }

    #[test]
    fn an_allow_marker_is_a_finding_and_hides_nothing() {
        let secret = token();
        let content = Content {
            units: vec![file(
                "a.txt",
                &[
                    (1, &format!("t = {secret} # gitleaks:allow")),
                    (2, "x = 1 # acme:fine"),
                    (3, "y = 2 # GitLeaks:Allow"),
                ],
            )],
        };
        let kinds: Vec<String> = floor(&content, &rules(), &["acme:fine".to_owned()])
            .iter()
            .map(|f| {
                format!(
                    "{}@{}",
                    f.kind,
                    match &f.location {
                        Location::Line { line, .. } => *line,
                        Location::Offset { .. } => 0,
                    }
                )
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "allow_marker@1",
                "github_token@1",
                "allow_marker@2",
                "allow_marker@3"
            ]
        );
    }

    #[test]
    fn the_digest_follows_the_content_exactly() {
        let a = Content::text("prompt", "hello");
        let (hash, bytes) = a.digest();
        assert_eq!(bytes, 5);
        assert_eq!(hash.len(), 64);
        assert_eq!(a.digest().0, Content::text("prompt", "hello").digest().0);
        assert_ne!(hash, Content::text("prompt", "hello!").digest().0);
        assert_ne!(hash, Content::text("body", "hello").digest().0);
        let moved_a = Content {
            units: vec![file("a", &[(1, "bc")])],
        };
        let moved_b = Content {
            units: vec![file("ab", &[(1, "c")])],
        };
        assert_ne!(moved_a.digest().0, moved_b.digest().0);
    }

    #[test]
    fn seeds_are_made_at_run_time_and_a_scanner_must_catch_both() {
        let one = Seeds::from_entropy("one");
        let two = Seeds::from_entropy("two");
        assert_ne!(one, two);
        assert_eq!(one, Seeds::from_entropy("one"));
        assert!(
            redact::secrets(&one.token)
                .iter()
                .any(|r| r.kind == redact::SecretKind::GithubToken)
        );
        assert!(
            redact::secrets(&one.key)
                .iter()
                .any(|r| r.kind == redact::SecretKind::PrivateKey)
        );
        let raw = |path: &str| Raw {
            rule: "r".into(),
            path: Some(path.into()),
            line: Some(1),
        };
        assert!(one.caught(&[raw("seed/token.env"), raw("./seed/key.pem")]));
        assert!(!one.caught(&[raw("seed/token.env")]));
        assert!(!one.caught(&[]));
    }

    #[test]
    fn a_scanner_counts_only_when_qualified_and_within_the_changed_paths() {
        let plan = |basis| PushPlan {
            root: "/r".into(),
            destination: "origin/main".into(),
            refs: vec![crate::egress::PushedRef {
                tip: "t".into(),
                policy: None,
            }],
            basis,
            content: Content::default(),
            changed: vec!["a.rs".into()],
        };
        let outcome = |qualified| Outcome {
            qualified,
            findings: vec![
                Raw {
                    rule: "r1".into(),
                    path: Some("a.rs".into()),
                    line: Some(2),
                },
                Raw {
                    rule: "r2".into(),
                    path: Some("old.rs".into()),
                    line: Some(9),
                },
            ],
            note: String::new(),
        };
        let range = plan(Basis::Range { base: "b".into() });
        assert!(scanner_findings("g", &outcome(false), &range).is_empty());
        let found = scanner_findings("g", &outcome(true), &range);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind, "scanner:g:r1");
        let snapshot = plan(Basis::Snapshot {
            reason: "no remote ref".into(),
        });
        assert_eq!(scanner_findings("g", &outcome(true), &snapshot).len(), 2);
    }
}
