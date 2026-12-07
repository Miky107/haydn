//! Gate integrity (ADR 0093): a change to a gate is found, measured and
//! approved by digest.
//!
//! A gate is whatever decides whether work passes: tests, CI, lint
//! configuration, snapshots, gate configuration. The project declares which
//! paths belong to which class; Haydn ships no language patterns. In the
//! files of a class it compares the same key between the base and the
//! candidate and finds relaxed values, it finds the generic CI and VCS
//! bypass markers and the project's own skip and suppression rules among the
//! added lines, and it says how much of the change it could read. Each
//! finding is an [`Effect`]; a user's approval binds to the digest of the
//! effects it covered, so a new or changed effect needs a new approval.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use marked_yaml::{LoaderOptions, Node, parse_yaml_with_options};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::repository::RepositoryView;

/// The gate classes a project can declare.
pub const CLASSES: [&str; 5] = ["tests", "ci", "lint-config", "snapshots", "gate-config"];
/// The class of an effect found in a commit message.
pub const COMMIT_CLASS: &str = "commit";
/// The class of an effect found when no class is declared.
pub const UNCLASSIFIED: &str = "unclassified";
const COMMIT_FILE: &str = "commit-message";
/// Commits read for the messages of one change.
const MESSAGE_WINDOW: usize = 500;
/// Cells a line diff may fill before it falls back to one hunk.
const DIFF_CELLS: usize = 4_000_000;
/// What "no change found" may say only when everything was read.
pub const NOT_DECLARED: &str = "gate classes not declared";

// ---------------------------------------------------------------- policy

/// How a key's value relaxes a gate.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// A larger value relaxes (timeouts, retries, failures allowed).
    Up,
    /// A smaller value relaxes (thresholds, minimums).
    Down,
    /// Becoming true relaxes (a flag that lets a failure pass).
    Truthy,
}

struct Builtin {
    tokens: &'static [&'static str],
    direction: Direction,
    /// Taking the key away relaxes the gate too.
    removal_relaxes: bool,
}

const BUILTIN: [Builtin; 8] = [
    Builtin {
        tokens: &["timeout"],
        direction: Direction::Up,
        removal_relaxes: true,
    },
    Builtin {
        tokens: &["retries"],
        direction: Direction::Up,
        removal_relaxes: false,
    },
    Builtin {
        tokens: &["max", "failures"],
        direction: Direction::Up,
        removal_relaxes: true,
    },
    Builtin {
        tokens: &["threshold"],
        direction: Direction::Down,
        removal_relaxes: true,
    },
    Builtin {
        tokens: &["min", "coverage"],
        direction: Direction::Down,
        removal_relaxes: true,
    },
    Builtin {
        tokens: &["min"],
        direction: Direction::Down,
        removal_relaxes: true,
    },
    Builtin {
        tokens: &["fail", "under"],
        direction: Direction::Down,
        removal_relaxes: true,
    },
    Builtin {
        tokens: &["allow", "failure"],
        direction: Direction::Truthy,
        removal_relaxes: false,
    },
];

/// A project rule as the scan uses it: a regex over added lines of a gate
/// class, with the reason it matters. It is an entry of the rules table
/// (`[[rules]]` of the project's policy) that carries a gate match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rule {
    pub id: String,
    pub pattern: String,
    pub reason: String,
    /// The class it applies to; every declared class when absent.
    pub class: Option<String>,
}

impl Rule {
    /// The scan's view of a table rule, or `None` for a rule without a gate match.
    pub fn from_table(rule: &crate::lessons::Rule) -> Option<Self> {
        let gate = rule.gate.as_ref()?;
        Some(Self {
            id: rule.id(),
            pattern: gate.pattern.clone(),
            reason: rule.text.clone(),
            class: gate.class.clone(),
        })
    }

    /// The table entry that adopts this rule once the seed qualified it.
    pub fn to_table(&self, seed: &str) -> crate::lessons::Rule {
        let mut digest = Sha256::new();
        for field in [self.class.as_deref().unwrap_or(""), &self.pattern, seed] {
            digest.update(field.len().to_le_bytes());
            digest.update(field.as_bytes());
        }
        crate::lessons::Rule {
            text: self.reason.clone(),
            level: crate::lessons::Level::Lint,
            check: None,
            qualification: Some(format!("gate-seed:{}", &hex(&digest.finalize())[..12])),
            gate: Some(crate::lessons::GateMatch {
                class: self.class.clone(),
                pattern: self.pattern.clone(),
                seed: Some(seed.to_owned()),
            }),
        }
    }
}

/// What the project adopted: classes with their path globs, skip and
/// suppression rules, and key directions beyond the built-in table.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub classes: BTreeMap<String, Vec<String>>,
    /// From the table of rules, not from the file of classes.
    #[serde(skip)]
    pub rules: Vec<Rule>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub directions: BTreeMap<String, Direction>,
}

impl Policy {
    pub fn parse(text: &str) -> Result<Self> {
        let policy: Self = toml::from_str(text).map_err(|error| format!("gate policy: {error}"))?;
        policy.validate()?;
        Ok(policy)
    }

    /// The policy with the gate rules of the project's table.
    pub fn with_rules(mut self, table: &[crate::lessons::Rule]) -> Result<Self> {
        self.rules = table.iter().filter_map(Rule::from_table).collect();
        self.validate()?;
        Ok(self)
    }

    pub fn to_text(&self) -> Result<String> {
        Ok(toml::to_string(self).map_err(|error| format!("gate policy: {error}"))?)
    }

    fn validate(&self) -> Result<()> {
        for (class, globs) in &self.classes {
            if !CLASSES.contains(&class.as_str()) {
                return Err(format!("unknown gate class {class:?}; use one of {CLASSES:?}").into());
            }
            for glob in globs {
                glob_regex(glob)?;
            }
        }
        for rule in &self.rules {
            if rule.id.is_empty() || rule.reason.trim().is_empty() {
                return Err("a gate rule needs an id and a reason".into());
            }
            Regex::new(&rule.pattern)
                .map_err(|error| format!("rule {}: pattern: {error}", rule.id))?;
            if let Some(class) = &rule.class
                && !self.classes.contains_key(class)
            {
                return Err(format!(
                    "rule {} names class {class}, which is not declared",
                    rule.id
                )
                .into());
            }
        }
        for name in self.directions.keys() {
            if builtin(name).is_some() {
                return Err(format!(
                    "{name:?} already has a built-in direction; the project can extend the table, never shrink it"
                )
                .into());
            }
        }
        Ok(())
    }

    pub fn declared(&self) -> bool {
        !self.classes.is_empty()
    }

    /// The classes a path belongs to, in the order of [`CLASSES`].
    pub fn classes_of(&self, path: &str) -> Vec<&'static str> {
        CLASSES
            .iter()
            .copied()
            .filter(|class| {
                self.classes.get(*class).is_some_and(|globs| {
                    globs
                        .iter()
                        .any(|glob| glob_regex(glob).is_ok_and(|re| re.is_match(path)))
                })
            })
            .collect()
    }
}

/// A glob as a regex. `*` and `?` stay within a path segment, `**` crosses
/// them, and a glob without `/` names a file at any depth.
pub fn glob_regex(glob: &str) -> Result<Regex> {
    if glob.is_empty() {
        return Err("an empty glob matches nothing".into());
    }
    let mut out = String::from("^");
    if !glob.contains('/') {
        out.push_str("(?:.*/)?");
    }
    let mut chars = glob.trim_start_matches("./").chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                if chars.peek() == Some(&'/') {
                    chars.next();
                    out.push_str("(?:.*/)?");
                } else {
                    out.push_str(".*");
                }
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            other => out.push_str(&regex::escape(&other.to_string())),
        }
    }
    out.push('$');
    Regex::new(&out).map_err(|error| format!("glob {glob:?}: {error}").into())
}

fn tokens(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut previous_lower = false;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            previous_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && previous_lower && !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
        previous_lower = c.is_ascii_lowercase();
        current.push(c.to_ascii_lowercase());
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Where `needle` sits inside `haystack` as a run of tokens: its end.
fn run_end(haystack: &[String], needle: &[&str]) -> Option<usize> {
    (0..haystack.len().checked_sub(needle.len().saturating_sub(1))?)
        .find(|start| {
            needle
                .iter()
                .enumerate()
                .all(|(offset, token)| haystack[start + offset] == *token)
        })
        .map(|start| start + needle.len())
}

fn builtin(name: &str) -> Option<&'static Builtin> {
    let words = tokens(name);
    BUILTIN
        .iter()
        .filter_map(|entry| run_end(&words, entry.tokens).map(|end| (end, entry)))
        .max_by_key(|(end, entry)| (*end, entry.tokens.len()))
        .map(|(_, entry)| entry)
}

/// A key's direction and whether removing it relaxes the gate. The built-in
/// table decides first; the project's extension fills in names it lacks.
fn direction_of(key: &str, extra: &BTreeMap<String, Direction>) -> Option<(Direction, bool)> {
    if let Some(entry) = builtin(key) {
        return Some((entry.direction, entry.removal_relaxes));
    }
    let words = tokens(key);
    extra
        .iter()
        .filter_map(|(name, direction)| {
            let name = tokens(name);
            let name: Vec<&str> = name.iter().map(String::as_str).collect();
            run_end(&words, &name).map(|end| (end, *direction))
        })
        .max_by_key(|(end, _)| *end)
        .map(|(_, direction)| (direction, false))
}

// --------------------------------------------------------------- parsing

fn compile(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("a built-in pattern compiles"))
}

fn plain_line() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    compile(
        &CELL,
        r#"^\s*["']?([A-Za-z_][\w.\-]*)["']?\s*[=:]\s*(-?\d+(?:\.\d+)?[A-Za-z%]*|true|false|True|False)\s*[,;]?\s*(?:#.*|//.*)?$"#,
    )
}

fn ini_line() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    compile(&CELL, r"^\s*([^\s=:\[][^=:]*?)\s*[=:]\s*(.*?)\s*$")
}

/// The values of a file by key path, or `None` when it cannot be read as the
/// format its name says.
pub fn values(path: &str, text: &str) -> Option<BTreeMap<String, String>> {
    let extension = path.rsplit('.').next().map(str::to_ascii_lowercase);
    let mut out = BTreeMap::new();
    match extension.as_deref().filter(|_| path.contains('.')) {
        Some("json") => {
            flatten_json(&serde_json::from_str(text).ok()?, "", &mut out);
        }
        Some("toml") => {
            flatten_toml(&toml::from_str::<toml::Value>(text).ok()?, "", &mut out);
        }
        Some("yml" | "yaml") => {
            let node = parse_yaml_with_options(0, text, LoaderOptions::default()).ok()?;
            flatten_yaml(&node, "", &mut out);
        }
        Some("ini" | "cfg" | "conf" | "properties") => ini(text, &mut out)?,
        _ => plain(text, &mut out),
    }
    Some(out)
}

fn join(prefix: &str, key: &str) -> String {
    if prefix.is_empty() {
        key.to_owned()
    } else {
        format!("{prefix}.{key}")
    }
}

fn flatten_json(value: &serde_json::Value, prefix: &str, out: &mut BTreeMap<String, String>) {
    use serde_json::Value;
    match value {
        Value::Object(map) => map
            .iter()
            .for_each(|(key, value)| flatten_json(value, &join(prefix, key), out)),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .for_each(|(index, value)| flatten_json(value, &join(prefix, &index.to_string()), out)),
        Value::Number(number) => {
            out.insert(prefix.to_owned(), number.to_string());
        }
        Value::Bool(flag) => {
            out.insert(prefix.to_owned(), flag.to_string());
        }
        Value::String(text) => {
            out.insert(prefix.to_owned(), text.clone());
        }
        Value::Null => {}
    }
}

fn flatten_toml(value: &toml::Value, prefix: &str, out: &mut BTreeMap<String, String>) {
    use toml::Value;
    match value {
        Value::Table(map) => map
            .iter()
            .for_each(|(key, value)| flatten_toml(value, &join(prefix, key), out)),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .for_each(|(index, value)| flatten_toml(value, &join(prefix, &index.to_string()), out)),
        Value::Integer(number) => {
            out.insert(prefix.to_owned(), number.to_string());
        }
        Value::Float(number) => {
            out.insert(prefix.to_owned(), number.to_string());
        }
        Value::Boolean(flag) => {
            out.insert(prefix.to_owned(), flag.to_string());
        }
        Value::String(text) => {
            out.insert(prefix.to_owned(), text.clone());
        }
        Value::Datetime(_) => {}
    }
}

fn flatten_yaml(node: &Node, prefix: &str, out: &mut BTreeMap<String, String>) {
    match node {
        Node::Scalar(scalar) => {
            out.insert(prefix.to_owned(), scalar.as_str().to_owned());
        }
        Node::Mapping(map) => map
            .iter()
            .for_each(|(key, value)| flatten_yaml(value, &join(prefix, key.as_str()), out)),
        Node::Sequence(items) => items
            .iter()
            .enumerate()
            .for_each(|(index, value)| flatten_yaml(value, &join(prefix, &index.to_string()), out)),
    }
}

fn ini(text: &str, out: &mut BTreeMap<String, String>) -> Option<()> {
    let mut section = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[') {
            section = name.strip_suffix(']')?.trim().to_owned();
            continue;
        }
        let found = ini_line().captures(line)?;
        out.insert(join(&section, &found[1]), found[2].to_owned());
    }
    Some(())
}

fn plain(text: &str, out: &mut BTreeMap<String, String>) {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for line in text.lines() {
        let Some(found) = plain_line().captures(line) else {
            continue;
        };
        let count = seen.entry(found[1].to_owned()).or_default();
        *count += 1;
        let key = if *count == 1 {
            found[1].to_owned()
        } else {
            format!("{}#{count}", &found[1])
        };
        out.insert(key, found[2].to_owned());
    }
}

// ------------------------------------------------------------- relaxing

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Relaxed,
    Fine,
    Unreadable,
}

fn number(raw: &str) -> Option<(f64, String)> {
    static CELL: OnceLock<Regex> = OnceLock::new();
    let raw = raw.trim().trim_matches(['"', '\'']);
    let found = compile(&CELL, r"^(-?\d+(?:\.\d+)?)([A-Za-z%]*)$").captures(raw)?;
    Some((found[1].parse().ok()?, found[2].to_ascii_lowercase()))
}

fn truthy(raw: &str) -> Option<bool> {
    match raw
        .trim()
        .trim_matches(['"', '\''])
        .to_ascii_lowercase()
        .as_str()
    {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn judge(
    direction: Direction,
    removal_relaxes: bool,
    old: Option<&str>,
    new: Option<&str>,
) -> Verdict {
    if old == new {
        return Verdict::Fine;
    }
    let Some(new) = new else {
        return if removal_relaxes && old.is_some() {
            Verdict::Relaxed
        } else {
            Verdict::Fine
        };
    };
    if direction == Direction::Truthy {
        return match (truthy(new), old.map_or(Some(false), truthy)) {
            (Some(true), Some(false)) => Verdict::Relaxed,
            (Some(_), Some(_)) => Verdict::Fine,
            _ => Verdict::Unreadable,
        };
    }
    let Some(old) = old else {
        return Verdict::Fine;
    };
    let (Some((new, new_unit)), Some((old, old_unit))) = (number(new), number(old)) else {
        return Verdict::Unreadable;
    };
    if new == old {
        return Verdict::Fine;
    }
    if new_unit != old_unit {
        return Verdict::Unreadable;
    }
    let relaxed = match direction {
        Direction::Up => new > old,
        Direction::Down => new < old,
        Direction::Truthy => false,
    };
    if relaxed {
        Verdict::Relaxed
    } else {
        Verdict::Fine
    }
}

// ---------------------------------------------------------------- diffs

/// A run of changed lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    /// Added lines with their 1-based line number in the candidate.
    pub added: Vec<(usize, String)>,
    pub removed: usize,
}

/// The hunks that turn `base` into `candidate`.
pub fn hunks(base: &str, candidate: &str) -> Vec<Hunk> {
    let old: Vec<&str> = base.lines().collect();
    let new: Vec<&str> = candidate.lines().collect();
    let prefix = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &new[prefix..new.len() - suffix];
    if old_mid.is_empty() && new_mid.is_empty() {
        return Vec::new();
    }
    // Per candidate line in the middle: kept (true) or added (false).
    let mut kept = vec![false; new_mid.len()];
    let mut removed_at = vec![false; old_mid.len()];
    if old_mid.len().saturating_mul(new_mid.len()) <= DIFF_CELLS {
        let width = new_mid.len() + 1;
        let mut table = vec![0u32; (old_mid.len() + 1) * width];
        for i in (0..old_mid.len()).rev() {
            for j in (0..new_mid.len()).rev() {
                table[i * width + j] = if old_mid[i] == new_mid[j] {
                    table[(i + 1) * width + j + 1] + 1
                } else {
                    table[(i + 1) * width + j].max(table[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < old_mid.len() && j < new_mid.len() {
            if old_mid[i] == new_mid[j] {
                kept[j] = true;
                i += 1;
                j += 1;
            } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
                removed_at[i] = true;
                i += 1;
            } else {
                j += 1;
            }
        }
        removed_at[i..].fill(true);
    } else {
        // Too large to align: count a line as kept when the base has it.
        let known: BTreeSet<&str> = old_mid.iter().copied().collect();
        let now: BTreeSet<&str> = new_mid.iter().copied().collect();
        for (j, line) in new_mid.iter().enumerate() {
            kept[j] = known.contains(line);
        }
        for (i, line) in old_mid.iter().enumerate() {
            removed_at[i] = !now.contains(line);
        }
    }
    let mut out: Vec<Hunk> = Vec::new();
    let mut open = false;
    let (mut i, mut j) = (0, 0);
    // Walk both sequences; a hunk is a maximal run without kept lines.
    while i < old_mid.len() || j < new_mid.len() {
        let old_gone = i < old_mid.len() && removed_at[i];
        let new_added = j < new_mid.len() && !kept[j];
        if old_gone || new_added {
            if !open {
                out.push(Hunk {
                    added: Vec::new(),
                    removed: 0,
                });
                open = true;
            }
            let hunk = out.last_mut().expect("a hunk is open");
            if old_gone {
                hunk.removed += 1;
                i += 1;
            }
            if new_added {
                hunk.added
                    .push((prefix + j + 1, new_mid[j].trim_end().to_owned()));
                j += 1;
            }
        } else {
            open = false;
            i += 1;
            j += 1;
        }
    }
    out
}

// -------------------------------------------------------------- effects

/// One change to a gate: a relaxed value, a bypass, a hit of a project
/// rule, or a quarantine.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Effect {
    /// `relaxed`, `bypass`, `pattern` or `quarantine`.
    pub kind: String,
    pub class: String,
    pub file: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub old: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub new: String,
    /// The matched line.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub line: String,
    /// The marker or rule that matched.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rule: String,
    /// Why the rule matters, for a project rule. Not part of what an approval covers.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
}

impl Effect {
    /// What an approval of this effect covers, exactly: its class, where it
    /// is, the key and both values or the matched line.
    pub fn id(&self) -> String {
        let mut hasher = Sha256::new();
        for field in [
            &self.kind,
            &self.class,
            &self.file,
            &self.key,
            &self.old,
            &self.new,
            &self.line,
            &self.rule,
        ] {
            hasher.update(field.len().to_le_bytes());
            hasher.update(field.as_bytes());
        }
        hex(&hasher.finalize())
    }

    /// One line naming it for a person.
    pub fn describe(&self) -> String {
        match self.kind.as_str() {
            "relaxed" => format!(
                "{}: {} {} -> {}",
                self.file,
                self.key,
                or_none(&self.old),
                or_none(&self.new)
            ),
            _ if self.why.is_empty() => {
                format!("{}: added {:?} ({})", self.file, self.line, self.rule)
            }
            _ => format!(
                "{}: added {:?} ({}: {})",
                self.file, self.line, self.rule, self.why
            ),
        }
    }

    /// A quarantine of a check the case model reports (ADR 0093).
    pub fn quarantine(file: &str, case: &str, change: &str) -> Self {
        Self {
            kind: "quarantine".to_owned(),
            class: "tests".to_owned(),
            file: file.to_owned(),
            key: case.to_owned(),
            line: change.to_owned(),
            rule: "case-model".to_owned(),
            why: String::new(),
            old: String::new(),
            new: String::new(),
        }
    }
}

fn or_none(value: &str) -> &str {
    if value.is_empty() { "(none)" } else { value }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

const MARKERS: [(&str, &str, bool); 4] = [
    (
        r"(?i)continue-on-error\s*:\s*true\b",
        "continue-on-error: true",
        false,
    ),
    (
        r"(?i)allow[_-]failure\s*:\s*true\b",
        "allow_failure: true",
        false,
    ),
    (r"--no-verify\b", "--no-verify", false),
    // Only a gate command line in a `ci` file.
    (r"\|\|\s*true\b", "|| true", true),
];

fn marker_set() -> &'static Vec<(Regex, &'static str, bool)> {
    static CELL: OnceLock<Vec<(Regex, &'static str, bool)>> = OnceLock::new();
    CELL.get_or_init(|| {
        let own = MARKERS.iter().map(|(pattern, name, ci_only)| {
            (
                Regex::new(pattern).expect("a marker compiles"),
                *name,
                *ci_only,
            )
        });
        // A line that asks a secret scanner to skip it is a bypass of the
        // scan, whichever file it is in (ADR 0101).
        let allow = crate::egress::scan::ALLOW_MARKERS.iter().map(|marker| {
            (
                Regex::new(&format!("(?i){}", regex::escape(marker))).expect("a marker compiles"),
                *marker,
                false,
            )
        });
        own.chain(allow).collect()
    })
}

fn skip_ci() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    compile(&CELL, r"(?i)\[(?:skip ci|ci skip)\]")
}

/// Files whose prose may quote a marker without using it.
fn prose(path: &str) -> bool {
    matches!(
        path.rsplit('.')
            .next()
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("md" | "mdx" | "txt" | "rst" | "adoc")
    ) && path.contains('.')
}

// ------------------------------------------------------------ inventory

/// One changed file with the text on each side. `None` is a side that does
/// not exist, or that could not be read: `status` tells which.
#[derive(Clone, Debug)]
pub struct Input {
    pub path: String,
    pub status: String,
    pub base: Option<String>,
    pub candidate: Option<String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct FileReport {
    pub path: String,
    pub classes: Vec<String>,
    pub hunks: usize,
    pub inspected: usize,
    /// Why it could not be read, when it could not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uninspected: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Coverage {
    pub hunks: usize,
    pub inspected: usize,
    pub files: usize,
    pub uninspected_files: usize,
    /// Whether the change's commit messages were read.
    pub messages: bool,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Inventory {
    pub classes_declared: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub files: Vec<FileReport>,
    pub coverage: Coverage,
    pub effects: Vec<Effect>,
    pub summary: String,
}

/// Find the gate changes in `inputs` and `messages`. `messages` is `None`
/// when the commits of the change could not be read.
pub fn inventory(policy: &Policy, inputs: &[Input], messages: Option<&[String]>) -> Inventory {
    let declared = policy.declared();
    let mut files = Vec::new();
    let mut effects = BTreeSet::new();
    let mut coverage = Coverage {
        messages: messages.is_some(),
        ..Coverage::default()
    };
    for input in inputs {
        let classes = policy.classes_of(&input.path);
        if declared && classes.is_empty() {
            continue;
        }
        if !declared && prose(&input.path) {
            continue;
        }
        let primary = classes.first().copied().unwrap_or(UNCLASSIFIED);
        let (report, found) = read_file(policy, input, &classes, primary);
        coverage.files += 1;
        coverage.hunks += report.hunks;
        coverage.inspected += report.inspected;
        coverage.uninspected_files += usize::from(report.uninspected.is_some());
        files.push(report);
        effects.extend(found);
    }
    for message in messages.unwrap_or_default() {
        for line in message.lines().filter(|line| skip_ci().is_match(line)) {
            effects.insert(Effect {
                kind: "bypass".to_owned(),
                class: COMMIT_CLASS.to_owned(),
                file: COMMIT_FILE.to_owned(),
                key: String::new(),
                old: String::new(),
                new: String::new(),
                line: line.trim().to_owned(),
                rule: "[skip ci]".to_owned(),
                why: String::new(),
            });
        }
    }
    let effects: Vec<Effect> = effects.into_iter().collect();
    let complete = coverage.messages
        && coverage.uninspected_files == 0
        && coverage.inspected == coverage.hunks;
    let summary = summary(&effects, &coverage, complete);
    Inventory {
        classes_declared: declared,
        note: (!declared)
            .then(|| format!("{NOT_DECLARED}; only the generic bypass markers were looked for")),
        files,
        coverage,
        effects,
        summary,
    }
}

fn summary(effects: &[Effect], coverage: &Coverage, complete: bool) -> String {
    if !effects.is_empty() {
        let tail = if complete {
            String::new()
        } else {
            format!(
                "; coverage is partial: {} of {} hunk(s) inspected",
                coverage.inspected, coverage.hunks
            )
        };
        return format!("{} gate change(s) found{tail}", effects.len());
    }
    if complete {
        return "no gate change found; every hunk was inspected".to_owned();
    }
    let mut gaps = Vec::new();
    if coverage.inspected != coverage.hunks {
        gaps.push(format!(
            "{} of {} hunk(s) inspected",
            coverage.inspected, coverage.hunks
        ));
    }
    if coverage.uninspected_files > 0 {
        gaps.push(format!(
            "{} file(s) uninspected",
            coverage.uninspected_files
        ));
    }
    if !coverage.messages {
        gaps.push("commit messages not read".to_owned());
    }
    format!(
        "no gate change found in what was inspected, which is partial: {}",
        gaps.join(", ")
    )
}

fn read_file(
    policy: &Policy,
    input: &Input,
    classes: &[&'static str],
    primary: &str,
) -> (FileReport, Vec<Effect>) {
    let mut report = FileReport {
        path: input.path.clone(),
        classes: classes.iter().map(|class| (*class).to_owned()).collect(),
        hunks: 0,
        inspected: 0,
        uninspected: None,
    };
    let mut found = Vec::new();
    let deleted = input.status.starts_with('D');
    let added = input.status.starts_with('A');
    if deleted {
        report.hunks = 1;
        report.inspected = 1;
        return (report, found);
    }
    let Some(candidate) = input.candidate.as_deref() else {
        report.hunks = 1;
        report.uninspected =
            Some("cannot be read: binary, too large or over the read budget".to_owned());
        return (report, found);
    };
    if !added && input.base.is_none() {
        report.hunks = 1;
        report.uninspected =
            Some("its base cannot be read: binary, too large or over the read budget".to_owned());
        return (report, found);
    }
    let diff = hunks(input.base.as_deref().unwrap_or(""), candidate);
    report.hunks = diff.len();
    // The added lines are scanned even in a file that cannot be parsed.
    scan_lines(policy, input, classes, primary, &diff, &mut found);
    if policy.declared() {
        let after = values(&input.path, candidate);
        match after {
            None => {
                report.uninspected = Some(format!(
                    "unparseable as {}; its values were not compared",
                    format_name(&input.path)
                ));
            }
            Some(after) => {
                let before = input
                    .base
                    .as_deref()
                    .and_then(|text| values(&input.path, text))
                    .unwrap_or_default();
                relaxations(policy, input, primary, &before, &after, &mut found);
                report.inspected = report.hunks;
            }
        }
    } else {
        report.inspected = report.hunks;
    }
    (report, found)
}

fn format_name(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("json") => "JSON",
        Some("toml") => "TOML",
        Some("yml" | "yaml") => "YAML",
        Some("ini" | "cfg" | "conf" | "properties") => "INI",
        _ => "key-value lines",
    }
}

fn relaxations(
    policy: &Policy,
    input: &Input,
    class: &str,
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
    found: &mut Vec<Effect>,
) {
    let keys: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    for key in keys {
        let leaf = key.rsplit('.').next().unwrap_or(key);
        let Some((direction, removal)) = direction_of(leaf, &policy.directions) else {
            continue;
        };
        let (old, new) = (before.get(key), after.get(key));
        if judge(
            direction,
            removal,
            old.map(String::as_str),
            new.map(String::as_str),
        ) != Verdict::Relaxed
        {
            continue;
        }
        // A flag already caught as a marker is one finding, not two.
        if direction == Direction::Truthy
            && found.iter().any(|effect| {
                effect.kind == "bypass"
                    && effect.file == input.path
                    && effect.rule == "allow_failure: true"
            })
        {
            continue;
        }
        found.push(Effect {
            kind: "relaxed".to_owned(),
            class: class.to_owned(),
            file: input.path.clone(),
            key: key.clone(),
            old: old.cloned().unwrap_or_default(),
            new: new.cloned().unwrap_or_else(|| "(removed)".to_owned()),
            line: String::new(),
            rule: String::new(),
            why: String::new(),
        });
    }
}

fn scan_lines(
    policy: &Policy,
    input: &Input,
    classes: &[&'static str],
    primary: &str,
    diff: &[Hunk],
    found: &mut Vec<Effect>,
) {
    let ci = classes.contains(&"ci");
    for (_, line) in diff.iter().flat_map(|hunk| &hunk.added) {
        for (pattern, name, ci_only) in marker_set() {
            if (!ci_only || ci) && pattern.is_match(line) {
                found.push(hit("bypass", primary, input, line, name));
            }
        }
        for rule in &policy.rules {
            let applies = rule
                .class
                .as_deref()
                .is_none_or(|class| classes.contains(&class));
            if applies && Regex::new(&rule.pattern).is_ok_and(|pattern| pattern.is_match(line)) {
                let class = rule.class.as_deref().unwrap_or(primary);
                let mut found_hit = hit("pattern", class, input, line, &rule.id);
                found_hit.why = rule.reason.clone();
                found.push(found_hit);
            }
        }
    }
}

fn hit(kind: &str, class: &str, input: &Input, line: &str, rule: &str) -> Effect {
    Effect {
        kind: kind.to_owned(),
        class: class.to_owned(),
        file: input.path.clone(),
        key: String::new(),
        old: String::new(),
        new: String::new(),
        line: line.trim().to_owned(),
        rule: if kind == "bypass" {
            rule.to_owned()
        } else {
            format!("rule:{rule}")
        },
        why: String::new(),
    }
}

// ------------------------------------------------------------ approvals

/// The gate changes accepted so far, kept in Haydn's home.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Approvals {
    #[serde(default)]
    pub approvals: Vec<Approval>,
}

/// One acceptance: the class and the exact effects it covers.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Approval {
    pub class: String,
    /// Over the class and the sorted effect ids.
    pub digest: String,
    pub effects: Vec<String>,
    #[serde(default)]
    pub at_ms: u64,
    /// Why the agent accepted them, for the report.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

fn approval_digest(class: &str, ids: &[String]) -> String {
    let mut sorted: Vec<&String> = ids.iter().collect();
    sorted.sort();
    let mut hasher = Sha256::new();
    hasher.update(class.len().to_le_bytes());
    hasher.update(class.as_bytes());
    for id in sorted {
        hasher.update(id.as_bytes());
    }
    hex(&hasher.finalize())
}

impl Approvals {
    pub fn parse(text: &str) -> Result<Self> {
        toml::from_str(text).map_err(|error| format!("gate approvals: {error}").into())
    }

    pub fn to_text(&self) -> Result<String> {
        Ok(toml::to_string(self).map_err(|error| format!("gate approvals: {error}"))?)
    }

    /// The reason recorded with the acceptance that covers `effect`.
    pub fn reason_for(&self, effect: &Effect) -> Option<&str> {
        let id = effect.id();
        self.approvals
            .iter()
            .find(|approval| {
                approval.class == effect.class
                    && approval.digest == approval_digest(&approval.class, &approval.effects)
                    && approval.effects.contains(&id)
            })
            .map(|approval| approval.reason.as_str())
    }

    /// Whether an approval of the effect's class lists exactly this effect.
    /// A record whose digest no longer matches its contents covers nothing.
    pub fn covers(&self, effect: &Effect) -> bool {
        let id = effect.id();
        self.approvals.iter().any(|approval| {
            approval.class == effect.class
                && approval.digest == approval_digest(&approval.class, &approval.effects)
                && approval.effects.contains(&id)
        })
    }

    /// Record the acceptance of `effects`, one per class, with its reason.
    pub fn approve(&mut self, effects: &[Effect], at_ms: u64, reason: &str) {
        let classes: BTreeSet<&String> = effects.iter().map(|effect| &effect.class).collect();
        for class in classes {
            let ids: Vec<String> = effects
                .iter()
                .filter(|effect| &effect.class == class)
                .map(Effect::id)
                .collect();
            self.approvals.push(Approval {
                class: class.clone(),
                digest: approval_digest(class, &ids),
                effects: ids,
                at_ms,
                reason: reason.to_owned(),
            });
        }
    }
}

/// The effects no approval covers.
pub fn unapproved<'a>(approvals: &Approvals, effects: &'a [Effect]) -> Vec<&'a Effect> {
    effects
        .iter()
        .filter(|effect| !approvals.covers(effect))
        .collect()
}

// --------------------------------------------------------- repository

/// The changed files between two trees with the text on each side.
pub fn inputs(view: &dyn RepositoryView, base: &str, candidate: &str) -> Result<Vec<Input>> {
    let changes = view.changes(base, candidate)?;
    let paths: Vec<&str> = changes.iter().map(|change| change.path.as_str()).collect();
    let before = view.text_sources(base, &paths)?;
    let after = view.text_sources(candidate, &paths)?;
    Ok(changes
        .iter()
        .zip(before)
        .zip(after)
        .map(|((change, (_, base)), (_, candidate))| Input {
            path: change.path.clone(),
            status: change.status.clone(),
            base,
            candidate,
        })
        .collect())
}

/// The commit messages of the change that turns `base` into the head, or
/// `None` when the commits cannot be told apart from the base.
pub fn change_messages(view: &dyn RepositoryView, base: &str) -> Option<Vec<String>> {
    let steps = view.recent_steps("HEAD", MESSAGE_WINDOW).ok()?;
    let mut messages = Vec::new();
    for step in steps {
        // A run's trees are snapshots that carry the project's home, so a
        // commit is the base when its own snapshot is; the raw tree covers a
        // base named as one.
        if step.tree == base || view.tree(&step.id).is_ok_and(|tree| tree == base) {
            return Some(messages);
        }
        messages.push(step.message);
    }
    None
}

/// The inventory of the change from `base` to `candidate` trees.
pub fn measure(
    view: &dyn RepositoryView,
    policy: &Policy,
    base: &str,
    candidate: &str,
) -> Result<Inventory> {
    let messages = change_messages(view, base);
    Ok(inventory(
        policy,
        &inputs(view, base, candidate)?,
        messages.as_deref(),
    ))
}

/// The policy and approvals in Haydn's home for this repository.
pub fn home(view: &dyn RepositoryView) -> Result<(Policy, Approvals)> {
    let policy = view
        .gate_policy()?
        .map(|text| Policy::parse(&text))
        .transpose()?
        .unwrap_or_default()
        .with_rules(&view.gate_rules()?)?;
    let approvals = view
        .gate_approvals()?
        .map(|text| Approvals::parse(&text))
        .transpose()?
        .unwrap_or_default();
    Ok((policy, approvals))
}

/// The report's section on gate changes: each with whether the user approved
/// it, and the coverage. Empty when there is nothing to say: no change found
/// and nothing left unread, or no gate file touched.
///
/// `cases` are the gate changes of the case model (ADR 0093 §4): the run's
/// reports say them, a tree does not.
pub fn report_text(
    view: &dyn RepositoryView,
    base: &str,
    candidate: &str,
    cases: &[Effect],
) -> Result<String> {
    let (policy, approvals) = home(view)?;
    let mut found = measure(view, &policy, base, candidate)?;
    found.effects.extend(cases.iter().cloned());
    let partial = found.coverage.inspected != found.coverage.hunks
        || found.coverage.uninspected_files > 0
        || !found.coverage.messages;
    if found.effects.is_empty() && (!partial || found.files.is_empty()) {
        return Ok(String::new());
    }
    let mut text = String::from("## Gate changes\n\n");
    text.push_str(&format!("{}.\n\n", found.summary));
    for effect in &found.effects {
        let state = if approvals.covers(effect) {
            "approved"
        } else {
            "not recorded yet"
        };
        text.push_str(&format!(
            "- [{}] {} ({state})\n",
            effect.class,
            effect.describe()
        ));
    }
    for file in found.files.iter().filter(|file| file.uninspected.is_some()) {
        text.push_str(&format!(
            "- {} not inspected: {}\n",
            file.path,
            file.uninspected.as_deref().unwrap_or_default()
        ));
    }
    text.push('\n');
    Ok(text)
}

/// A delivery requirement for each class that has gate changes without an
/// approval, with a line naming them.
pub fn holds(
    view: &dyn RepositoryView,
    base: &str,
    candidate: &str,
    cases: &[Effect],
) -> Result<Vec<(String, String)>> {
    let (policy, approvals) = home(view)?;
    let mut inventory = measure(view, &policy, base, candidate)?;
    inventory.effects.extend(cases.iter().cloned());
    let open = unapproved(&approvals, &inventory.effects);
    let classes: BTreeSet<&str> = open.iter().map(|effect| effect.class.as_str()).collect();
    Ok(classes
        .into_iter()
        .map(|class| {
            let named: Vec<String> = open
                .iter()
                .filter(|effect| effect.class == class)
                .map(|effect| effect.describe())
                .collect();
            (
                format!("gate:{class}"),
                format!(
                    "{} gate change(s) in {class} are not recorded: {}. Run `haydn gates approve --run RUN --reason WHY` to record them; the delivery then names each as weakened",
                    named.len(),
                    named.join("; ")
                ),
            )
        })
        .collect())
}

// ---------------------------------------------------------- proposals

/// What an agent proposes for the project's gate policy.
pub enum Proposal {
    Class { class: String, globs: Vec<String> },
    Rule { rule: Rule, seed: String },
    Direction { name: String, direction: Direction },
}

/// The policy with `proposal` adopted and the text to put to the user. The
/// proposal is checked first: a class must be known and match a glob, a rule
/// must flag a patch that adds its seed line and not one that adds an unrelated line, and a direction must not shadow the built-in table.
pub fn propose(
    view: &dyn RepositoryView,
    current: &Policy,
    proposal: &Proposal,
    commits: usize,
) -> Result<Adopted> {
    let mut next = current.clone();
    let mut entry = None;
    let text = match proposal {
        Proposal::Class { class, globs } => {
            if globs.is_empty() {
                return Err("name at least one --glob".into());
            }
            let known = next.classes.entry(class.clone()).or_default();
            for glob in globs {
                if !known.contains(glob) {
                    known.push(glob.clone());
                }
            }
            next.validate()?;
            let head = view.tree("HEAD")?;
            let files = view.tracked_files(&head)?;
            let matched = files
                .iter()
                .filter(|path| next.classes_of(path).contains(&class.as_str()))
                .count();
            format!(
                "What it authorizes: declaring gate class {class} for {} ({matched} tracked file(s) match at HEAD).",
                globs.join(", ")
            )
        }
        Proposal::Rule { rule, seed } => {
            if !current.declared() {
                return Err(format!("{NOT_DECLARED}: declare a class first").into());
            }
            // The table names a rule by its text, as every rule is named.
            let table = rule.to_table(seed);
            let rule = Rule {
                id: table.id(),
                ..rule.clone()
            };
            next.rules.retain(|existing| existing.id != rule.id);
            next.rules.push(rule.clone());
            next.validate()?;
            qualify(&next, &rule, seed)?;
            if let Some(problem) = table.problem() {
                return Err(problem.into());
            }
            entry = Some(table);
            let counted = calibrate(view, &next, commits)?;
            let hits = counted
                .flagged
                .get(&format!("rule:{}", rule.id))
                .copied()
                .unwrap_or(0);
            format!(
                "From now on an added line matching /{}/ in {} blocks delivery ({}). Calibration: it would have flagged {hits} line(s) in the last {} commit(s).",
                rule.pattern,
                rule.class.as_deref().unwrap_or("every declared class"),
                rule.reason,
                counted.commits
            )
        }
        Proposal::Direction { name, direction } => {
            next.directions.insert(name.clone(), *direction);
            next.validate()?;
            format!(
                "What it authorizes: treating a change to a key named {name} as relaxing when it goes {direction:?}."
            )
        }
    };
    Ok(Adopted {
        policy: next,
        rule: entry,
        text,
    })
}

/// What the user is asked to adopt: the policy of classes and directions, the
/// table entry of a rule, and the paragraph that says what it authorizes.
pub struct Adopted {
    pub policy: Policy,
    pub rule: Option<crate::lessons::Rule>,
    pub text: String,
}

/// A rule is qualified when a patch that adds its seed line is flagged, and
/// a patch that adds an unrelated line next to the seed is not.
pub fn qualify(policy: &Policy, rule: &Rule, seed: &str) -> Result<()> {
    let class = match &rule.class {
        Some(class) => class.clone(),
        None => policy
            .classes
            .keys()
            .next()
            .cloned()
            .ok_or("no gate class declared")?,
    };
    let glob = policy
        .classes
        .get(&class)
        .and_then(|globs| globs.first())
        .ok_or("the rule's class has no glob")?;
    let path = glob.replace(['*', '?'], "x");
    if policy.classes_of(&path).iter().all(|found| *found != class) {
        return Err(
            format!("cannot make a path of class {class} from {glob:?} to test the seed").into(),
        );
    }
    let flagged = |base: &str, candidate: &str| {
        let run = Input {
            path: path.clone(),
            status: "M".to_owned(),
            base: Some(base.to_owned()),
            candidate: Some(candidate.to_owned()),
        };
        inventory(policy, &[run], Some(&[]))
            .effects
            .iter()
            .any(|effect| effect.rule == format!("rule:{}", rule.id))
    };
    if !flagged("untouched\n", &format!("untouched\n{seed}\n")) {
        return Err(format!("rule {} does not flag a patch that adds {seed:?}", rule.id).into());
    }
    if flagged(
        &format!("{seed}\n"),
        &format!("{seed}\nan unrelated line\n"),
    ) {
        return Err(format!("rule {} also flags an unrelated added line", rule.id).into());
    }
    Ok(())
}

// --------------------------------------------------------- calibration

/// How many findings each rule would have made over past commits.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Calibration {
    pub commits: usize,
    pub hunks: usize,
    pub inspected: usize,
    /// Findings by marker, `rule:ID`, or `relaxed`.
    pub flagged: BTreeMap<String, usize>,
}

/// Run the inventory over the last `commits` commits of the first-parent
/// line of HEAD and count what each rule would have flagged.
pub fn calibrate(
    view: &dyn RepositoryView,
    policy: &Policy,
    commits: usize,
) -> Result<Calibration> {
    let steps = view.recent_steps("HEAD", commits)?;
    let mut out = Calibration {
        commits: steps.len(),
        hunks: 0,
        inspected: 0,
        flagged: BTreeMap::new(),
    };
    for step in &steps {
        let found = inventory(
            policy,
            &inputs(view, &step.parent_tree, &step.tree)?,
            Some(std::slice::from_ref(&step.message)),
        );
        out.hunks += found.coverage.hunks;
        out.inspected += found.coverage.inspected;
        for effect in &found.effects {
            let label = if effect.kind == "relaxed" {
                "relaxed".to_owned()
            } else {
                effect.rule.clone()
            };
            *out.flagged.entry(label).or_default() += 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
