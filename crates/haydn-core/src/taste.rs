//! Taste is a standard, signals and a calibrated judge (ADR 0082).
//!
//! A seeded standard says what good design is, as a rubric question for a
//! judge and, where one exists, a deterministic proxy. A project's corpus
//! of decided pairs adapts it: inside an entry's applicability the entry
//! outranks the standard. A judge's verdicts are checked against the
//! corpus (calibration) before they count alone.
//!
//! Everything here is a pure function over values. Haydn never runs a
//! model: it prepares what a judge reads and scores what comes back.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::levers;

/// The standard Haydn ships, as the plugin's `references/taste.toml`.
const SEEDED: &str = include_str!("../../../plugin/references/taste.toml");

// -------------------------------------------------------------- standard

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Principle {
    pub id: String,
    pub name: String,
    pub source: String,
    pub url: String,
    /// The deterministic proxy, where one exists.
    pub proxy: String,
    /// What the judge answers.
    pub question: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Standard {
    pub version: u32,
    #[serde(rename = "principle")]
    pub principles: Vec<Principle>,
}

impl Standard {
    /// The standard this release ships.
    pub fn seeded() -> Result<Self> {
        let standard: Self = toml::from_str(SEEDED)?;
        let ids: BTreeSet<&str> = standard
            .principles
            .iter()
            .map(|principle| principle.id.as_str())
            .collect();
        if ids.len() != standard.principles.len() || standard.principles.is_empty() {
            return Err("the seeded taste standard names each principle once".into());
        }
        Ok(standard)
    }

    pub fn principle(&self, id: &str) -> Option<&Principle> {
        self.principles.iter().find(|principle| principle.id == id)
    }

    /// The principle ids, for a refusal that names the choices.
    pub fn ids(&self) -> String {
        self.principles
            .iter()
            .map(|principle| principle.id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

// ---------------------------------------------------------------- corpus

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// The `after` formulation was accepted over the `before`.
    Accepted,
    /// The `after` formulation was rejected; the `before` stays.
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// An arena arm weighed against the implementation it would replace.
    JudoOutcome,
    /// A review ruling the user made, in their words.
    Ruling,
    /// A correction the operator made.
    OperatorCorrection,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::JudoOutcome => "judo_outcome",
            Self::Ruling => "ruling",
            Self::OperatorCorrection => "operator_correction",
        }
    }
}

/// Where one side of a pair lives: a commit and a line, never a copy of
/// the code beyond a short excerpt.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub commit: String,
    pub path: String,
    pub line: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

/// Where an entry holds: changed paths that match one of `globs`, in work
/// of one of `kinds`. Either list empty means everywhere on that axis.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Applicability {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub globs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub id: String,
    pub principle: String,
    pub before: Reference,
    pub after: Reference,
    pub verdict: Verdict,
    pub reason: String,
    #[serde(default)]
    pub applies: Applicability,
    pub source: Source,
    /// A locator for the user's own words, stored verbatim elsewhere; the
    /// entry links to them and never paraphrases them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<String>,
    /// The standard version the entry was decided under.
    pub standard_version: u32,
}

const REASON: usize = 500;
const EXCERPT_LINES: usize = 8;
const EXCERPT_CHARS: usize = 600;
const GLOBS: usize = 16;

fn printable(text: &str, limit: usize) -> bool {
    let text = text.trim();
    !text.is_empty()
        && text.chars().count() <= limit
        && !text.chars().any(|c| c.is_control() && c != '\n')
}

impl Reference {
    fn validate(&self, side: &str) -> Result<()> {
        if self.commit.len() < 7
            || self.commit.len() > 64
            || !self.commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(format!("{side}: a commit is a hexadecimal object name").into());
        }
        crate::repository::validate_path(&self.path).map_err(|error| format!("{side}: {error}"))?;
        if self.line == 0 {
            return Err(format!("{side}: lines count from 1").into());
        }
        if let Some(excerpt) = &self.excerpt
            && (excerpt.lines().count() > EXCERPT_LINES || excerpt.chars().count() > EXCERPT_CHARS)
        {
            return Err(format!(
                "{side}: an excerpt is at most {EXCERPT_LINES} lines and {EXCERPT_CHARS} characters; point to the code with commit, path and line instead of copying it"
            )
            .into());
        }
        Ok(())
    }

    pub fn label(&self) -> String {
        format!(
            "{}:{}:{}",
            &self.commit[..self.commit.len().min(12)],
            self.path,
            self.line
        )
    }
}

impl Entry {
    /// An entry with its deterministic identifier, validated against the
    /// standard.
    pub fn new(standard: &Standard, mut entry: Entry) -> Result<Self> {
        if standard.principle(&entry.principle).is_none() {
            return Err(format!(
                "`{}` is no principle of the standard; the principles are {}",
                entry.principle,
                standard.ids()
            )
            .into());
        }
        entry.before.validate("before")?;
        entry.after.validate("after")?;
        if !printable(&entry.reason, REASON) {
            return Err(format!("a reason takes 1 to {REASON} printable characters").into());
        }
        entry.reason = entry.reason.trim().to_owned();
        if entry.applies.globs.len() > GLOBS {
            return Err(format!("an entry applies to at most {GLOBS} globs").into());
        }
        for glob in &entry.applies.globs {
            if glob.is_empty()
                || glob.starts_with('/')
                || glob.chars().any(char::is_control)
                || glob.split('/').any(|part| part == "..")
            {
                return Err(format!(
                    "`{glob}` is not a repository-relative path or glob; write it without a leading `/` or `..`"
                )
                .into());
            }
        }
        for kind in &entry.applies.kinds {
            if !crate::kinds::WorkKind::ALL
                .iter()
                .any(|known| known.as_str() == kind)
            {
                return Err(format!(
                    "`{kind}` is no work kind; the kinds are bugfix, feature, refactor, perf, oneliner"
                )
                .into());
            }
        }
        match (entry.source, &entry.words) {
            (Source::Ruling | Source::OperatorCorrection, None) => {
                return Err(format!(
                    "a {} links to the user's words: pass `--words AT`, the instant of the ruling that `continue` shows",
                    entry.source.as_str()
                )
                .into());
            }
            (_, Some(words)) if !printable(words, 200) => {
                return Err("`words` takes 1 to 200 printable characters".into());
            }
            _ => {}
        }
        entry.standard_version = standard.version;
        entry.id = entry.digest();
        Ok(entry)
    }

    /// `t-` and the first ten hexadecimal digits of the entry's content.
    fn digest(&self) -> String {
        let mut hasher = Sha256::new();
        for part in [
            self.principle.as_str(),
            &self.before.label(),
            &self.after.label(),
            if self.verdict == Verdict::Accepted {
                "accepted"
            } else {
                "rejected"
            },
            &self.reason,
        ] {
            hasher.update(part.as_bytes());
            hasher.update([0]);
        }
        let hex: String = hasher
            .finalize()
            .iter()
            .take(5)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("t-{hex}")
    }

    /// Whether the entry holds for work on `paths` of kind `kind`.
    pub fn applies_to(&self, paths: &[String], kind: Option<&str>) -> bool {
        let kind_holds = self.applies.kinds.is_empty()
            || kind.is_some_and(|kind| self.applies.kinds.iter().any(|own| own == kind));
        let paths_hold = self.applies.globs.is_empty()
            || paths.iter().any(|path| {
                self.applies
                    .globs
                    .iter()
                    .any(|glob| levers::matches(glob, path))
            });
        kind_holds && paths_hold
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Corpus {
    #[serde(default, rename = "entry")]
    pub entries: Vec<Entry>,
}

/// The largest corpus file, in bytes.
pub const CORPUS_LIMIT: usize = 512 * 1024;

impl Corpus {
    pub fn parse(text: &str) -> Result<Self> {
        if text.len() > CORPUS_LIMIT {
            return Err("the taste corpus exceeds 512 KiB".into());
        }
        Ok(toml::from_str(text)?)
    }

    pub fn render(&self) -> Result<String> {
        let text = toml::to_string(self)?;
        if text.len() > CORPUS_LIMIT {
            return Err(
                "the taste corpus would exceed 512 KiB; remove entries that no longer hold".into(),
            );
        }
        Ok(text)
    }

    /// Add an entry; `false` when this exact decision is already recorded.
    pub fn add(&mut self, entry: Entry) -> bool {
        if self.entries.iter().any(|own| own.id == entry.id) {
            return false;
        }
        self.entries.push(entry);
        true
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// The entries that hold for the changed paths and work kind, oldest first.
    pub fn matching(&self, paths: &[String], kind: Option<&str>) -> Vec<&Entry> {
        self.entries
            .iter()
            .filter(|entry| entry.applies_to(paths, kind))
            .collect()
    }
}

// ------------------------------------------------------------ precedence

/// One principle as it holds for a change: the standard's question and
/// the entries that outrank it here.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Effective {
    pub id: String,
    pub name: String,
    pub question: String,
    pub proxy: String,
    /// `standard` when no entry applies; else the entry that decides, the
    /// latest of those that apply.
    pub holds: String,
    /// The entries that apply, oldest first; the last one decides.
    pub entries: Vec<Applied>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Applied {
    pub id: String,
    pub verdict: Verdict,
    pub reason: String,
    pub before: String,
    pub after: String,
    pub source: Source,
}

/// The standard as it holds for work on `paths` of kind `kind`: each
/// principle with the project's entries that override it.
pub fn effective(
    standard: &Standard,
    corpus: &Corpus,
    paths: &[String],
    kind: Option<&str>,
) -> Vec<Effective> {
    let matching = corpus.matching(paths, kind);
    standard
        .principles
        .iter()
        .map(|principle| {
            let entries: Vec<Applied> = matching
                .iter()
                .filter(|entry| entry.principle == principle.id)
                .map(|entry| Applied {
                    id: entry.id.clone(),
                    verdict: entry.verdict,
                    reason: entry.reason.clone(),
                    before: entry.before.label(),
                    after: entry.after.label(),
                    source: entry.source,
                })
                .collect();
            Effective {
                id: principle.id.clone(),
                name: principle.name.clone(),
                question: principle.question.clone(),
                proxy: principle.proxy.clone(),
                holds: entries
                    .last()
                    .map_or_else(|| "standard".to_owned(), |entry| entry.id.clone()),
                entries,
            }
        })
        .collect()
}

// ------------------------------------------------------------ both orders

/// The order a judge saw a pair in.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
pub enum Order {
    /// The current implementation (or the `before`) first.
    #[serde(rename = "AB")]
    Ab,
    /// The alternative (or the `after`) first.
    #[serde(rename = "BA")]
    Ba,
}

/// What a judge preferred in one order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Preferred {
    First,
    Second,
    Tie,
}

/// The side a preference names, once the order is undone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// The current implementation, or the `before` of a pair.
    Current,
    /// The alternative, or the `after` of a pair.
    Alternative,
    Tie,
}

/// The side a verdict prefers, in the order it was given.
pub fn side(order: Order, preferred: Preferred) -> Side {
    match (order, preferred) {
        (_, Preferred::Tie) => Side::Tie,
        (Order::Ab, Preferred::First) | (Order::Ba, Preferred::Second) => Side::Current,
        (Order::Ab, Preferred::Second) | (Order::Ba, Preferred::First) => Side::Alternative,
    }
}

/// The result of both orders. A judge that prefers the same side in the A/B
/// and the B/A order has a preference; one that changes its mind with the
/// position has none: the result is a tie (Zheng et al. 2023).
pub fn combine(ab: Preferred, ba: Preferred) -> Side {
    match (side(Order::Ab, ab), side(Order::Ba, ba)) {
        (left, right) if left == right => left,
        _ => Side::Tie,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Adoption {
    /// The alternative may become the base.
    Adopt,
    /// The judge prefers the alternative but is uncalibrated here and
    /// nothing deterministic supports it: advisory, it cannot adopt alone.
    AdvisoryOnly,
    /// The current implementation stays: the judge preferred it, or the
    /// orders disagreed.
    Keep,
}

/// What a combined preference allows. A calibrated judge's preference for
/// the alternative adopts it. An uncalibrated judge's is advisory: it
/// adopts only when the deterministic simplicity delta corroborates it.
pub fn adoption(preference: Side, calibrated: bool, corroborated: bool) -> Adoption {
    match preference {
        Side::Alternative if calibrated || corroborated => Adoption::Adopt,
        Side::Alternative => Adoption::AdvisoryOnly,
        Side::Current | Side::Tie => Adoption::Keep,
    }
}

// ------------------------------------------------------------ calibration

/// One returned verdict for one order of one corpus pair.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PairVerdict {
    pub entry: String,
    pub order: Order,
    pub preferred: Preferred,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Scored {
    pub entries: usize,
    pub agreed: usize,
    pub agreement: f64,
    /// Entries whose two orders did not both come back.
    pub missing: Vec<String>,
    /// Entries where the judge disagreed with the recorded verdict, with a
    /// tie (the orders disagreed, or the judge saw none) counted as one.
    pub disagreed: Vec<String>,
}

/// Agreement with the corpus: for each entry, both orders, combined, against
/// the recorded verdict. An `accepted` entry expects the `after` to win and
/// a `rejected` one expects the `before`.
pub fn score(entries: &[&Entry], verdicts: &[PairVerdict]) -> Scored {
    let mut agreed = 0;
    let (mut missing, mut disagreed) = (Vec::new(), Vec::new());
    for entry in entries {
        let given = |order: Order| {
            verdicts
                .iter()
                .find(|verdict| verdict.entry == entry.id && verdict.order == order)
                .map(|verdict| verdict.preferred)
        };
        let (Some(ab), Some(ba)) = (given(Order::Ab), given(Order::Ba)) else {
            missing.push(entry.id.clone());
            continue;
        };
        let expected = match entry.verdict {
            Verdict::Accepted => Side::Alternative,
            Verdict::Rejected => Side::Current,
        };
        if combine(ab, ba) == expected {
            agreed += 1;
        } else {
            disagreed.push(entry.id.clone());
        }
    }
    let total = entries.len();
    Scored {
        entries: total,
        agreed,
        agreement: if total == 0 {
            0.0
        } else {
            agreed as f64 / total as f64
        },
        missing,
        disagreed,
    }
}

/// A judge's recorded calibration against a project's corpus.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Calibration {
    pub judge: String,
    pub entries: usize,
    pub agreed: usize,
    pub agreement: f64,
    pub standard_version: u32,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Calibrations {
    #[serde(default, rename = "judge")]
    pub judges: Vec<Calibration>,
}

impl Calibrations {
    pub fn parse(text: &str) -> Result<Self> {
        Ok(toml::from_str(text)?)
    }

    pub fn render(&self) -> Result<String> {
        Ok(toml::to_string(self)?)
    }

    /// Replace `judge`'s record: the latest calibration is the standing one.
    pub fn record(&mut self, calibration: Calibration) {
        self.judges.retain(|own| own.judge != calibration.judge);
        self.judges.push(calibration);
    }

    pub fn get(&self, judge: &str) -> Option<&Calibration> {
        self.judges.iter().find(|own| own.judge == judge)
    }
}

/// Whether a judge may stand alone for a project, and why not.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Standing {
    pub judge: String,
    pub calibrated: bool,
    pub reason: String,
}

/// The standing of `judge`: calibrated when its recorded agreement with the
/// corpus reaches `agreement`, over at least `minimum` entries.
pub fn standing(
    judge: &str,
    record: Option<&Calibration>,
    agreement: f64,
    minimum: usize,
) -> Standing {
    let (calibrated, reason) = match record {
        None => (
            false,
            format!(
                "{judge} was never calibrated for this project; run `haydn taste calibrate --judge {judge}`"
            ),
        ),
        Some(record) if record.entries < minimum => (
            false,
            format!(
                "{judge} was calibrated over {} entries and the policy asks for {minimum}; record more decided pairs",
                record.entries
            ),
        ),
        Some(record) if record.agreement < agreement => (
            false,
            format!(
                "{judge} agreed with {:.0}% of the recorded verdicts and the policy asks for {:.0}%",
                record.agreement * 100.0,
                agreement * 100.0
            ),
        ),
        Some(record) => (
            true,
            format!(
                "{judge} agreed with {:.0}% of {} recorded verdicts",
                record.agreement * 100.0,
                record.entries
            ),
        ),
    };
    Standing {
        judge: judge.to_owned(),
        calibrated,
        reason,
    }
}

// -------------------------------------------------------- what commands print

/// One side of a pair as a judge reads it: where it lives and a window of
/// the code there.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Shown {
    pub reference: String,
    /// A few lines around the reference; `None` when the commit or the path
    /// is not in this repository.
    pub text: Option<String>,
}

/// One corpus pair in one order, for `haydn taste calibrate`. The recorded
/// verdict and reason are never in it.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct PairPacket {
    pub entry: String,
    pub order: Order,
    pub principle: String,
    pub question: String,
    pub first: Shown,
    pub second: Shown,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct CalibrationPackets {
    pub schema_version: u32,
    pub judge: String,
    pub standard_version: u32,
    pub entries: usize,
    /// The fewest entries the project's policy asks for.
    pub minimum_entries: usize,
    pub instructions: String,
    pub packets: Vec<PairPacket>,
    /// Entries whose code this repository cannot show, and are left out.
    pub unavailable: Vec<String>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct CalibrationResult {
    pub schema_version: u32,
    pub scored: Scored,
    pub standing: Standing,
}

/// What `haydn taste calibrate` prints: the packets to judge, then, given
/// the verdicts, the score.
#[derive(Clone, Debug, Serialize, JsonSchema)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum Calibrate {
    Packets(CalibrationPackets),
    Scored(CalibrationResult),
}

/// Globs that say where a change happened: one directory glob for each
/// directory a path is in, the path itself for a file at the top. More than
/// sixteen collapse to the top-level directories.
pub fn globs_for(paths: &[String]) -> Vec<String> {
    let glob = |path: &str, depth: usize| -> String {
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() <= 1 {
            return path.to_owned();
        }
        let keep = depth.min(parts.len() - 1);
        format!("{}/**", parts[..keep].join("/"))
    };
    let all = |depth: usize| -> Vec<String> {
        paths
            .iter()
            .map(|path| {
                let parts: Vec<&str> = path.split('/').collect();
                if depth == usize::MAX && parts.len() > 1 {
                    format!("{}/**", parts[..parts.len() - 1].join("/"))
                } else {
                    glob(path, depth)
                }
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    let exact = all(usize::MAX);
    if exact.len() <= GLOBS { exact } else { all(1) }
}

// -------------------------------------------------------------- promotion

/// The words of an entry's reason with paths, identifiers, numbers and
/// quoted code removed, lowercase, spaces collapsed, no final full stop:
/// what two projects can share without sharing their code.
pub fn normalized_reason(reason: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    let mut quoted = false;
    for raw in reason.split_whitespace() {
        let ticks = raw.matches('`').count();
        let inside = quoted;
        if ticks % 2 == 1 {
            quoted = !quoted;
        }
        if inside || ticks > 0 {
            continue;
        }
        let word = raw.trim_matches(|c: char| !c.is_alphanumeric());
        if word.is_empty() || identifier(raw) {
            continue;
        }
        kept.push(word);
    }
    crate::operator::normalize(&kept.join(" "))
}

/// A token that names something in one project: a path, a call, a
/// snake_case or camelCase identifier, a number, a hash, a URL.
fn identifier(token: &str) -> bool {
    let core =
        token.trim_matches(|c: char| matches!(c, '.' | ',' | ';' | ':' | '"' | '\'' | '(' | ')'));
    if core.is_empty() {
        return true;
    }
    if core.contains([
        '/', '\\', '_', '(', ')', '{', '}', '[', ']', '<', '>', '=', '#', '@',
    ]) || core.contains("::")
        || core.contains("://")
    {
        return true;
    }
    if core.contains('.') && !core.ends_with('.') {
        return true;
    }
    if core.chars().any(|c| c.is_ascii_digit()) {
        return true;
    }
    // camelCase or PascalCase with an inner capital.
    core.chars().skip(1).any(char::is_uppercase)
}

/// What recurs: a principle, a verdict and a normalized reason.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct Shape {
    pub principle: String,
    pub verdict: Verdict,
    pub reason: String,
}

pub fn shape(entry: &Entry) -> Option<Shape> {
    let reason = normalized_reason(&entry.reason);
    // Too little survives stripping to say anything general.
    (reason.split(' ').count() >= 3).then(|| Shape {
        principle: entry.principle.clone(),
        verdict: entry.verdict,
        reason,
    })
}

/// A shape that two or more projects decided the same way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Promoted {
    #[serde(flatten)]
    pub shape: Shape,
    /// How many distinct projects recorded it.
    pub projects: usize,
}

/// The operator's memory file for promoted shapes.
pub fn render_promoted(promoted: &[Promoted]) -> Result<String> {
    #[derive(Serialize)]
    struct File<'a> {
        shape: &'a [Promoted],
    }
    Ok(toml::to_string(&File { shape: promoted })?)
}

/// The shapes recorded in at least `minimum` distinct projects. `projects`
/// pairs a project key with its corpus; a key counts once however many
/// entries share the shape.
pub fn promotions(projects: &[(String, Vec<Entry>)], minimum: usize) -> Vec<Promoted> {
    let mut seen: BTreeMap<Shape, BTreeSet<&str>> = BTreeMap::new();
    for (key, entries) in projects {
        for entry in entries {
            if let Some(shape) = shape(entry) {
                seen.entry(shape).or_default().insert(key);
            }
        }
    }
    seen.into_iter()
        .filter(|(_, keys)| keys.len() >= minimum)
        .map(|(shape, keys)| Promoted {
            shape,
            projects: keys.len(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference(commit: &str, path: &str, line: u32) -> Reference {
        Reference {
            commit: commit.into(),
            path: path.into(),
            line,
            excerpt: None,
        }
    }

    fn entry(principle: &str, verdict: Verdict, reason: &str, globs: &[&str]) -> Entry {
        Entry::new(
            &Standard::seeded().unwrap(),
            Entry {
                id: String::new(),
                principle: principle.into(),
                before: reference("aaaaaaaaaaaa", "src/a.x", 10),
                after: reference("bbbbbbbbbbbb", "src/a.x", 12),
                verdict,
                reason: reason.into(),
                applies: Applicability {
                    globs: globs.iter().map(|glob| (*glob).to_owned()).collect(),
                    kinds: Vec::new(),
                },
                source: Source::JudoOutcome,
                words: None,
                standard_version: 0,
            },
        )
        .unwrap()
    }

    #[test]
    fn the_seeded_standard_has_the_seven_principles_and_a_version() {
        let standard = Standard::seeded().unwrap();
        assert_eq!(standard.version, 1);
        let ids: Vec<&str> = standard.principles.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "special-cases",
                "deep-modules",
                "simple-design",
                "not-complected",
                "fits-codebase",
                "no-trash",
                "right-place"
            ]
        );
        assert!(
            standard
                .principles
                .iter()
                .all(|p| p.url.starts_with("https://")
                    && !p.question.is_empty()
                    && !p.proxy.is_empty())
        );
    }

    #[test]
    fn an_entry_overrides_the_standard_inside_its_applicability_only() {
        let standard = Standard::seeded().unwrap();
        let mut corpus = Corpus::default();
        let ruled = entry(
            "special-cases",
            Verdict::Rejected,
            "a table of cases reads plainer here than the single rule",
            &["legacy/**"],
        );
        corpus.add(ruled.clone());
        let inside = effective(&standard, &corpus, &["legacy/rules/a.x".into()], None);
        let special = inside.iter().find(|p| p.id == "special-cases").unwrap();
        assert_eq!(special.holds, ruled.id);
        assert_eq!(special.entries.len(), 1);
        // Other principles are untouched inside it.
        assert_eq!(
            inside.iter().find(|p| p.id == "no-trash").unwrap().holds,
            "standard"
        );
        // Outside the globs the standard holds.
        let outside = effective(&standard, &corpus, &["core/a.x".into()], None);
        assert_eq!(
            outside
                .iter()
                .find(|p| p.id == "special-cases")
                .unwrap()
                .holds,
            "standard"
        );
    }

    #[test]
    fn the_latest_matching_entry_decides_and_kinds_narrow_where_it_holds() {
        let standard = Standard::seeded().unwrap();
        let mut corpus = Corpus::default();
        corpus.add(entry(
            "fits-codebase",
            Verdict::Accepted,
            "first reason for this one",
            &[],
        ));
        let mut later = entry(
            "fits-codebase",
            Verdict::Rejected,
            "second reason for this one",
            &[],
        );
        later.applies.kinds = vec!["refactor".into()];
        corpus.add(later.clone());
        let none = effective(&standard, &corpus, &[], Some("bugfix"));
        let held = none.iter().find(|p| p.id == "fits-codebase").unwrap();
        assert_eq!(held.entries.len(), 1);
        let refactor = effective(&standard, &corpus, &[], Some("refactor"));
        let held = refactor.iter().find(|p| p.id == "fits-codebase").unwrap();
        assert_eq!(held.entries.len(), 2);
        assert_eq!(held.holds, later.id);
    }

    #[test]
    fn an_entry_is_validated_and_never_carries_much_code() {
        let standard = Standard::seeded().unwrap();
        let base = entry("special-cases", Verdict::Accepted, "plainer", &[]);
        let mut bad = base.clone();
        bad.principle = "taste".into();
        assert!(
            Entry::new(&standard, bad)
                .unwrap_err()
                .to_string()
                .contains("no principle")
        );
        let mut bad = base.clone();
        bad.before.excerpt = Some("line\n".repeat(20));
        assert!(
            Entry::new(&standard, bad)
                .unwrap_err()
                .to_string()
                .contains("excerpt")
        );
        let mut bad = base.clone();
        bad.source = Source::Ruling;
        assert!(
            Entry::new(&standard, bad)
                .unwrap_err()
                .to_string()
                .contains("--words")
        );
        let mut ruling = base.clone();
        ruling.source = Source::Ruling;
        ruling.words = Some("RUN@2026-01-01T00:00:00Z".into());
        assert!(Entry::new(&standard, ruling).is_ok());
        let mut bad = base.clone();
        bad.applies.globs = vec!["/abs".into()];
        assert!(Entry::new(&standard, bad).is_err());
        let mut bad = base;
        bad.applies.kinds = vec!["chore".into()];
        assert!(Entry::new(&standard, bad).is_err());
    }

    #[test]
    fn globs_say_where_a_change_happened() {
        assert_eq!(
            globs_for(&[
                "core/a/x.rs".into(),
                "core/a/y.rs".into(),
                "README.md".into()
            ]),
            vec!["README.md".to_owned(), "core/a/**".to_owned()]
        );
        let many: Vec<String> = (0..20).map(|n| format!("top/d{n}/f")).collect();
        assert_eq!(globs_for(&many), vec!["top/**".to_owned()]);
    }

    #[test]
    fn the_corpus_round_trips_and_the_same_decision_records_once() {
        let mut corpus = Corpus::default();
        let one = entry(
            "no-trash",
            Verdict::Accepted,
            "removed a dead branch",
            &["src/**"],
        );
        assert!(corpus.add(one.clone()));
        assert!(!corpus.add(one.clone()));
        let text = corpus.render().unwrap();
        let again = Corpus::parse(&text).unwrap();
        assert_eq!(again.entries, vec![one]);
    }

    #[test]
    fn two_orders_that_disagree_are_a_tie() {
        // The same side in both orders is a preference.
        assert_eq!(
            combine(Preferred::Second, Preferred::First),
            Side::Alternative
        );
        assert_eq!(combine(Preferred::First, Preferred::Second), Side::Current);
        // Preferring whatever is first (or second) is position bias.
        assert_eq!(combine(Preferred::First, Preferred::First), Side::Tie);
        assert_eq!(combine(Preferred::Second, Preferred::Second), Side::Tie);
        assert_eq!(combine(Preferred::Tie, Preferred::Tie), Side::Tie);
        // A decisive order against a tie is no agreement either.
        assert_eq!(combine(Preferred::Second, Preferred::Tie), Side::Tie);
    }

    #[test]
    fn an_uncalibrated_judge_cannot_adopt_without_deterministic_support() {
        assert_eq!(adoption(Side::Alternative, true, false), Adoption::Adopt);
        assert_eq!(
            adoption(Side::Alternative, false, false),
            Adoption::AdvisoryOnly
        );
        assert_eq!(adoption(Side::Alternative, false, true), Adoption::Adopt);
        assert_eq!(adoption(Side::Tie, true, true), Adoption::Keep);
        assert_eq!(adoption(Side::Current, true, true), Adoption::Keep);
    }

    #[test]
    fn calibration_scores_both_orders_against_the_recorded_verdicts() {
        let accepted = entry(
            "special-cases",
            Verdict::Accepted,
            "the branch disappears",
            &[],
        );
        let rejected = entry(
            "fits-codebase",
            Verdict::Rejected,
            "more general than needed",
            &[],
        );
        let tied = entry(
            "no-trash",
            Verdict::Accepted,
            "removed the dead branch",
            &[],
        );
        let missing = entry(
            "deep-modules",
            Verdict::Accepted,
            "one decision in one module",
            &[],
        );
        let verdict = |entry: &Entry, order, preferred| PairVerdict {
            entry: entry.id.clone(),
            order,
            preferred,
        };
        let verdicts = vec![
            // Accepted: the after (second in AB, first in BA) wins both ways.
            verdict(&accepted, Order::Ab, Preferred::Second),
            verdict(&accepted, Order::Ba, Preferred::First),
            // Rejected: the before wins both ways.
            verdict(&rejected, Order::Ab, Preferred::First),
            verdict(&rejected, Order::Ba, Preferred::Second),
            // Position bias on an accepted pair: a tie is a disagreement.
            verdict(&tied, Order::Ab, Preferred::First),
            verdict(&tied, Order::Ba, Preferred::First),
            // `missing` has one order only.
            verdict(&missing, Order::Ab, Preferred::Second),
        ];
        let scored = score(&[&accepted, &rejected, &tied, &missing], &verdicts);
        assert_eq!((scored.entries, scored.agreed), (4, 2));
        assert!((scored.agreement - 0.5).abs() < 1e-9);
        assert_eq!(scored.disagreed, vec![tied.id.clone()]);
        assert_eq!(scored.missing, vec![missing.id.clone()]);
        assert_eq!(score(&[], &[]).agreement, 0.0);
    }

    #[test]
    fn a_judge_stands_alone_only_above_the_agreement_over_enough_entries() {
        let record = |entries, agreed| Calibration {
            judge: "judge-one".into(),
            entries,
            agreed,
            agreement: agreed as f64 / entries as f64,
            standard_version: 1,
        };
        assert!(!standing("judge-one", None, 0.8, 6).calibrated);
        let few = standing("judge-one", Some(&record(5, 5)), 0.8, 6);
        assert!(!few.calibrated && few.reason.contains("over 5 entries"));
        let poor = standing("judge-one", Some(&record(10, 7)), 0.8, 6);
        assert!(!poor.calibrated && poor.reason.contains("70%"));
        assert!(standing("judge-one", Some(&record(10, 8)), 0.8, 6).calibrated);
        let mut stored = Calibrations::default();
        stored.record(record(10, 7));
        stored.record(record(10, 9));
        assert_eq!(stored.judges.len(), 1);
        assert_eq!(
            Calibrations::parse(&stored.render().unwrap())
                .unwrap()
                .judges,
            stored.judges
        );
    }

    #[test]
    fn normalizing_strips_paths_identifiers_and_numbers() {
        assert_eq!(
            normalized_reason("The `parse_all` call in src/lib/a.rs collapses 3 special cases."),
            "the call in collapses special cases"
        );
        assert_eq!(
            normalized_reason("Same reason, with   spaces and ParserFactory."),
            "same reason with spaces and"
        );
        assert_eq!(normalized_reason("see https://x.test/y"), "see");
    }

    #[test]
    fn a_shape_recurring_in_two_projects_is_promoted_and_one_project_counts_once() {
        let first = entry(
            "special-cases",
            Verdict::Accepted,
            "Collapses the `legacy_flag` branch into the common case in src/x/a.rs.",
            &[],
        );
        let second = entry(
            "special-cases",
            Verdict::Accepted,
            "collapses the branch into the common case in lib/other.c",
            &[],
        );
        let projects = vec![
            ("key-a".to_owned(), vec![first.clone(), first.clone()]),
            ("key-b".to_owned(), vec![second]),
            (
                "key-c".to_owned(),
                vec![entry("no-trash", Verdict::Accepted, "removed it", &[])],
            ),
        ];
        let promoted = promotions(&projects, 2);
        assert_eq!(promoted.len(), 1);
        assert_eq!(promoted[0].projects, 2);
        assert_eq!(
            promoted[0].shape.reason,
            "collapses the branch into the common case in"
        );
        // The same project twice is one sighting.
        assert!(promotions(&projects[..1], 2).is_empty());
        // The promoted shape carries no path and no identifier.
        let text = serde_json::to_string(&promoted).unwrap();
        assert!(!text.contains("legacy_flag") && !text.contains("src/"));
    }
}
