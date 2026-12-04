//! Secrets stop at the edge, and every send leaves a receipt (ADR 0101).
//!
//! This module holds what is pure: the policy tables, what a send carries,
//! the scan that finds secrets in it, the scanners' SARIF and their
//! qualification, and the ledger. The hook's decisions (which command is a
//! send, what the operator confirmed) are in the coordinator; reading Git,
//! running a scanner and writing the ledger are the [`Edge`] port's.

pub mod ledger;
pub mod scan;

use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::redact::{Pattern, RedactPolicy};
pub use scan::{Content, FileAdds, Finding, Location, Unit};

/// An external scanner: a command whose findings arrive as SARIF. Haydn
/// never installs or wraps it; the declaration is the command and where
/// its report goes.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scanner {
    pub name: String,
    /// The command. `{root}` is the pushed commit's tree, `{sarif}` the
    /// report path, `{config}` the scanner's configuration as the pushed
    /// commit holds it.
    pub command: Vec<String>,
    /// The report: `-` for the command's output, otherwise a file name the
    /// command writes at `{sarif}`.
    pub sarif: String,
    /// The scanner's configuration in the repository. It is read from the
    /// pushed commit, never from the work tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<String>,
}

impl Scanner {
    pub fn check(&self) -> std::result::Result<(), String> {
        if self.name.is_empty() || self.command.is_empty() || self.sarif.is_empty() {
            return Err("a scanner has a name, a command and a sarif output".into());
        }
        if self.config.is_some() && !self.command.iter().any(|word| word.contains("{config}")) {
            return Err(format!(
                "scanner {} declares a config its command never uses; put {{config}} in the command",
                self.name
            ));
        }
        Ok(())
    }
}

/// The `[egress]` table of the root policy or the operator's config.
/// Everything in it adds: the built-in scan, the default model tools and
/// the built-in allow markers always apply.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EgressPolicy {
    /// Command-line tools of other model providers, besides the ones the
    /// edge already knows, whose prompt is scanned before the tool runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_clis: Vec<String>,
    /// External scanners whose findings add to the built-in ones at a push.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scanners: Vec<Scanner>,
    /// Line markers, besides the built-in ones, that ask a scanner to skip
    /// a line. A newly added one needs the operator's approval.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_markers: Vec<String>,
}

/// What `[egress]` and `[redact]` add, from every source at once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rules {
    pub model_clis: Vec<String>,
    pub scanners: Vec<Scanner>,
    pub allow_markers: Vec<String>,
    pub patterns: Vec<Pattern>,
}

impl Rules {
    /// The defaults and what each source adds. A scanner named twice is the
    /// first one declared, so the operator's, passed first, wins.
    pub fn merged<'a>(
        defaults: &[String],
        sources: impl IntoIterator<Item = (&'a EgressPolicy, &'a RedactPolicy)>,
    ) -> Self {
        let mut rules = Self {
            model_clis: defaults.to_vec(),
            ..Self::default()
        };
        for (egress, redact) in sources {
            for name in &egress.model_clis {
                if !rules.model_clis.contains(name) {
                    rules.model_clis.push(name.clone());
                }
            }
            for scanner in &egress.scanners {
                if scanner.check().is_ok()
                    && !rules
                        .scanners
                        .iter()
                        .any(|known| known.name == scanner.name)
                {
                    rules.scanners.push(scanner.clone());
                }
            }
            for marker in &egress.allow_markers {
                if !marker.trim().is_empty() && !rules.allow_markers.contains(marker) {
                    rules.allow_markers.push(marker.clone());
                }
            }
            for pattern in &redact.patterns {
                if pattern.check().is_ok() && !rules.patterns.contains(pattern) {
                    rules.patterns.push(pattern.clone());
                }
            }
        }
        rules
    }
}

/// The tables a policy file may carry; every other key is somebody else's.
#[derive(Deserialize)]
struct Tables {
    #[serde(default)]
    egress: EgressPolicy,
    #[serde(default)]
    redact: RedactPolicy,
}

/// The `[egress]` and `[redact]` tables of a policy file's text. A file
/// that does not parse adds nothing, so a broken policy cannot loosen the
/// scan.
pub fn tables(text: &str) -> (EgressPolicy, RedactPolicy) {
    toml::from_str::<Tables>(text)
        .map(|tables| (tables.egress, tables.redact))
        .unwrap_or_default()
}

/// What a `git push` would send.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PushSpec {
    /// The directories of `-C`, in order.
    pub directories: Vec<String>,
    pub remote: Option<String>,
    /// Refspecs as given, `+` and all.
    pub refspecs: Vec<String>,
    pub all: bool,
    pub tags: bool,
}

/// How the content of a push was bounded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Basis {
    /// The commits after the remote-tracking ref.
    Range { base: String },
    /// The whole tracked snapshot, for the reason given.
    Snapshot { reason: String },
}

/// One ref a push updates, and what its commit holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushedRef {
    pub tip: String,
    /// `.haydn.toml` as this commit holds it.
    pub policy: Option<String>,
}

/// What one push would send, as the edge read it. A push can update several
/// refs; the content and the scanners cover every one of them.
#[derive(Clone, Debug)]
pub struct PushPlan {
    /// The checkout the push is made from.
    pub root: std::path::PathBuf,
    /// The remotes' branches it updates, `origin/main, origin/topic`.
    pub destination: String,
    /// Every ref with commits to send, in the order pushed.
    pub refs: Vec<PushedRef>,
    /// How the first ref's content was bounded.
    pub basis: Basis,
    pub content: Content,
    /// The paths the commits touch; a scanner's findings elsewhere are not
    /// this push's.
    pub changed: Vec<String>,
}

/// A finding a scanner reported, redacted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Raw {
    pub rule: String,
    pub path: Option<String>,
    pub line: Option<u64>,
}

/// What running a scanner on a push gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// The scanner caught both seeded secrets, so its findings count.
    pub qualified: bool,
    pub findings: Vec<Raw>,
    /// Why it is unqualified or failed, in a sentence.
    pub note: String,
}

/// Everything the hook's egress decision cannot do itself.
pub trait Edge {
    /// The model tools whose prompts are always scanned; policy adds to them.
    fn model_clis(&self) -> Vec<String>;
    /// Haydn's own environment.
    fn environment(&self) -> Vec<(String, String)>;
    /// The operator's `[egress]` and `[redact]`, which no repository sets.
    fn operator(&self) -> (EgressPolicy, RedactPolicy);
    /// The root policy of the checkout at `cwd`, as HEAD holds it.
    fn project(&self, cwd: &Path) -> Option<String>;
    /// What the push would send, or `None` when it sends nothing or `cwd`
    /// holds no repository.
    fn plan_push(&self, cwd: &Path, spec: &PushSpec) -> Result<Option<PushPlan>>;
    /// Run a scanner on the commit `tip` of the push, qualifying it by the
    /// seeds first.
    fn scan(
        &self,
        scanner: &Scanner,
        plan: &PushPlan,
        tip: &str,
        seeds: &scan::Seeds,
    ) -> Result<Outcome>;
    /// The text of files named by a command, relative to `cwd`, that exist.
    fn read_files(&self, cwd: &Path, paths: &[String]) -> Vec<(String, String)>;
    /// A string no other call returns, to make seeded secrets that a
    /// scanner cannot have learned.
    fn entropy(&self) -> String;
    fn ledger(&self) -> &dyn ledger::LedgerStore;
}

/// What `egress list` prints.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Listing {
    pub schema_version: u32,
    pub entries: Vec<ledger::Entry>,
}

/// What `egress verify` prints; the command exits 3 when `ok` is false.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Verification {
    pub schema_version: u32,
    pub ok: bool,
    pub segments: usize,
    pub entries: u64,
    /// What the chain does not hold to, when it does not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// Verify the ledger in `store`.
pub fn verify(store: &dyn ledger::LedgerStore) -> Result<Verification> {
    let segments = store.segments()?;
    let anchor = store.anchor()?;
    Ok(match ledger::verify(&segments, anchor.as_ref()) {
        Ok(verified) => Verification {
            schema_version: 1,
            ok: true,
            segments: verified.segments,
            entries: verified.entries,
            problem: None,
        },
        Err(tamper) => Verification {
            schema_version: 1,
            ok: false,
            segments: segments.len(),
            entries: segments
                .iter()
                .map(|segment| segment.lines.len() as u64)
                .sum(),
            problem: Some(tamper.to_string()),
        },
    })
}

/// The entries of the ledger in `store`.
pub fn listing(
    store: &dyn ledger::LedgerStore,
    run: Option<&str>,
    since_ms: Option<u64>,
) -> Result<Listing> {
    Ok(Listing {
        schema_version: 1,
        entries: ledger::list(&store.segments()?, run, since_ms),
    })
}

/// A `--since` value: an RFC 3339 UTC time, or a span such as `90m`, `12h`
/// or `7d` before `now_ms`.
pub fn since(text: &str, now_ms: u64) -> Result<u64> {
    if let Some(at) = ledger::parse_rfc3339(text) {
        return Ok(at);
    }
    let (digits, unit) = text.split_at(text.len().saturating_sub(1));
    let span: u64 = digits.parse().map_err(|_| {
        format!(
            "--since takes a UTC time like 2026-12-01T00:00:00Z or a span like 7d, not `{text}`"
        )
    })?;
    let unit =
        match unit {
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            "d" => 86_400_000,
            _ => return Err(format!(
                "--since takes a UTC time like 2026-12-01T00:00:00Z or a span like 7d, not `{text}`"
            )
            .into()),
        };
    Ok(now_ms.saturating_sub(span.saturating_mul(unit)))
}
