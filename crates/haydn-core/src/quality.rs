//! Test strength that is tracked, counted and triaged (ADR 0099).
//!
//! Everything here is a pure function of text, trees' file lists and
//! recorded entries: nothing reads a file, runs a process or knows a
//! language. Survivors are keyed by what the mutated code says, so they
//! survive line moves; examples are mutated by their declared format.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::levers;

/// How many evaluated mutation sites make a result strong evidence.
pub const MIN_SITES: usize = 5;
/// Lines of a hunk, on each side of a mutated line, an anchor holds.
const REACH: usize = 8;

// ---------------------------------------------------------------------
// Policy

/// `[mutants]` of the root policy.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MutantsTable {
    /// How many sites a result needs before it counts as strong evidence.
    pub min_sites: Option<usize>,
}

/// `[quality]` of the root policy.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QualityTable {
    /// Globs of the adapter shell: code that only connects the core to the
    /// outside, and is judged by running the real artifact.
    #[serde(default)]
    pub adapters: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Policy {
    pub min_sites: usize,
    #[serde(default)]
    pub adapters: Vec<String>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            min_sites: MIN_SITES,
            adapters: Vec::new(),
        }
    }
}

impl Policy {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Check the two policy tables and join them.
    pub fn new(mutants: Option<&MutantsTable>, quality: Option<&QualityTable>) -> Result<Self> {
        let min_sites = mutants
            .and_then(|table| table.min_sites)
            .unwrap_or(MIN_SITES);
        if min_sites == 0 {
            return Err("[mutants] min_sites takes a number of at least 1".into());
        }
        let adapters = quality
            .map(|table| table.adapters.clone())
            .unwrap_or_default();
        if adapters.len() > 64 {
            return Err("[quality] adapters lists at most 64 globs".into());
        }
        for glob in &adapters {
            if glob.is_empty()
                || glob.starts_with('/')
                || glob.chars().any(char::is_control)
                || glob.split('/').any(|part| part == "..")
            {
                return Err(format!(
                    "[quality] adapters `{glob}` is not a repository-relative glob; write it without a leading `/` or `..`"
                )
                .into());
            }
        }
        Ok(Self {
            min_sites,
            adapters,
        })
    }

    /// Whether `path` belongs to the adapter shell, which the mutation and
    /// coverage bars do not apply to.
    pub fn exempt(&self, path: &str) -> bool {
        self.adapters
            .iter()
            .any(|glob| levers::matches(glob, path.trim_start_matches("./")))
    }

    /// The adapter paths among `paths`.
    pub fn adapters_in<'a>(&self, paths: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let mut found: Vec<String> = paths
            .into_iter()
            .filter(|path| self.exempt(path))
            .map(str::to_owned)
            .collect();
        found.sort();
        found.dedup();
        found
    }
}

/// The adapter paths a change touches when no criterion of the run is
/// proved by an application check: a verifier that runs the real artifact.
/// Empty when the change needs nothing more.
pub fn adapter_gap<'a>(
    policy: &Policy,
    changed: impl IntoIterator<Item = &'a str>,
    application_check: bool,
) -> Vec<String> {
    if application_check {
        return Vec::new();
    }
    policy.adapters_in(changed)
}

// ---------------------------------------------------------------------
// Site counts

/// What a `mutants` run did to its sites.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Sites {
    pub mutated: usize,
    pub killed: usize,
    pub survived: usize,
    /// The check gave no verdict on the mutant: it did not build or run.
    pub failed_to_build: usize,
}

impl Sites {
    /// The sites a `mutants` run tallied: only a kill or a survivor is a
    /// verdict. A mutant that did not build, ran out of time or ran beside an
    /// unmutated copy that did not pass gave none (ADR 0092, ADR 0099).
    pub fn from_counts(tally: &crate::honest::MutantTally) -> Self {
        let no_verdict = tally.non_compiling + tally.timed_out + tally.invalid;
        Self {
            mutated: tally.killed + tally.survived + no_verdict,
            killed: tally.killed,
            survived: tally.survived,
            failed_to_build: no_verdict,
        }
    }

    /// Sites that gave evidence: the check passed or failed on them.
    pub fn evaluated(&self) -> usize {
        self.killed + self.survived
    }

    /// `weak: N sites` under the policy minimum; never strong evidence.
    pub fn weak(&self, minimum: usize) -> Option<String> {
        (self.evaluated() < minimum).then(|| format!("weak: {} sites", self.evaluated()))
    }
}

// ---------------------------------------------------------------------
// Survivors

/// One mutation the check passed on, keyed by what it breaks: the path, the
/// text around the break and the operator, never a line number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Survivor {
    pub id: String,
    pub path: String,
    /// Hash of the normalized lines around the break, inside its hunk.
    pub anchor: String,
    pub anchor_lines: usize,
    pub operator: String,
    /// Which of the same operator's breaks in the region this is.
    pub occurrence: usize,
    /// Where it was, for the reader; never part of the key.
    pub line: usize,
    pub before: String,
    pub after: String,
}

pub fn normalize(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn digest_of(lines: &[String]) -> String {
    let mut hasher = Sha256::new();
    for line in lines {
        hasher.update(line.as_bytes());
        hasher.update(b"\n");
    }
    format!("{:x}", hasher.finalize())[..16].to_owned()
}

/// The anchor of the break at `index`: the normalized non-blank lines of its
/// hunk within reach of it, as a hash and a line count. `added` says which
/// lines the change added; a hunk is a run of added lines.
pub fn anchor_at(lines: &[&str], added: &[bool], index: usize) -> (String, usize) {
    let (mut from, mut to) = (index, index);
    while from > 0 && (added[from - 1] || lines[from - 1].trim().is_empty()) {
        from -= 1;
    }
    while to + 1 < lines.len() && (added[to + 1] || lines[to + 1].trim().is_empty()) {
        to += 1;
    }
    let hunk: Vec<(usize, String)> = (from..=to)
        .filter(|&at| !lines[at].trim().is_empty())
        .map(|at| (at, normalize(lines[at])))
        .collect();
    let center = hunk.iter().position(|(at, _)| *at == index).unwrap_or(0);
    let start = center.saturating_sub(REACH);
    let end = (center + REACH + 1).min(hunk.len());
    let window: Vec<String> = hunk[start..end]
        .iter()
        .map(|(_, text)| text.clone())
        .collect();
    (digest_of(&window), window.len())
}

/// Where the lines of an anchor sit in `text`: the first and last line, 1-based.
pub fn locate(text: &str, anchor: &str, count: usize) -> Option<(u32, u32)> {
    if count == 0 {
        return None;
    }
    let lines: Vec<(usize, String)> = text
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(at, line)| (at + 1, normalize(line)))
        .collect();
    (0..lines.len().saturating_sub(count - 1)).find_map(|start| {
        let window: Vec<String> = lines[start..start + count]
            .iter()
            .map(|(_, text)| text.clone())
            .collect();
        (digest_of(&window) == anchor).then(|| {
            (
                u32::try_from(lines[start].0).unwrap_or(u32::MAX),
                u32::try_from(lines[start + count - 1].0).unwrap_or(u32::MAX),
            )
        })
    })
}

pub fn survivor_id(path: &str, anchor: &str, operator: &str, occurrence: usize) -> String {
    let mut hasher = Sha256::new();
    for part in [path, anchor, operator, &occurrence.to_string()] {
        hasher.update(part.as_bytes());
        hasher.update([0]);
    }
    format!("sv-{}", &format!("{:x}", hasher.finalize())[..8])
}

/// One `mutants` result, as the store keeps it, per run and per project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Mutation {
    pub run: String,
    pub verifier: String,
    pub sites: Sites,
    /// What the check passed on.
    pub survivors: Vec<Survivor>,
    /// The ids of the keyed mutations the check failed on.
    pub killed: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    /// A later run's mutants killed it.
    Killed,
    /// A recorded decision says no test can tell the code from its mutation.
    Equivalent,
    /// The region no longer exists on the candidate.
    Deleted,
}

impl Resolution {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Killed => "killed",
            Self::Equivalent => "equivalent",
            Self::Deleted => "deleted",
        }
    }
}

/// A survivor closed, with why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Resolved {
    pub id: String,
    pub how: Resolution,
    pub run: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// What the store recorded, in the order it happened.
pub enum Entry<'a> {
    Mutation(&'a Mutation),
    Resolved(&'a Resolved),
}

/// A survivor and what became of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Standing {
    pub survivor: Survivor,
    /// The run that first saw it survive.
    pub first_run: String,
    /// How many `mutants` results it survived.
    pub seen: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved: Option<Resolved>,
}

/// Fold the history of a project into its survivors, oldest first. A
/// survivor opens when a result passes on it and closes when a later result
/// kills it or it is resolved; a survivor that comes back reopens, except one
/// declared equivalent, which stays closed.
pub fn standing(history: &[Entry<'_>]) -> Vec<Standing> {
    let mut order: Vec<String> = Vec::new();
    let mut held: BTreeMap<String, Standing> = BTreeMap::new();
    for entry in history {
        match entry {
            Entry::Mutation(result) => {
                for id in &result.killed {
                    if let Some(known) = held.get_mut(id)
                        && known.resolved.is_none()
                    {
                        known.resolved = Some(Resolved {
                            id: id.clone(),
                            how: Resolution::Killed,
                            run: result.run.clone(),
                            reason: None,
                        });
                    }
                }
                for survivor in &result.survivors {
                    let known = held.entry(survivor.id.clone()).or_insert_with(|| {
                        order.push(survivor.id.clone());
                        Standing {
                            survivor: survivor.clone(),
                            first_run: result.run.clone(),
                            seen: 0,
                            resolved: None,
                        }
                    });
                    known.seen += 1;
                    known.survivor = survivor.clone();
                    if known
                        .resolved
                        .as_ref()
                        .is_some_and(|how| how.how != Resolution::Equivalent)
                    {
                        known.resolved = None;
                    }
                }
            }
            Entry::Resolved(resolved) => {
                if let Some(known) = held.get_mut(&resolved.id)
                    && known.resolved.is_none()
                {
                    known.resolved = Some((*resolved).clone());
                }
            }
        }
    }
    order
        .into_iter()
        .filter_map(|id| held.remove(&id))
        .collect()
}

/// A decision the journal holds: its text and reason.
pub struct Decision<'a> {
    pub text: &'a str,
    pub because: Option<&'a str>,
    pub run: &'a str,
}

/// Open survivors a recorded decision names, resolved as equivalent. The
/// decision names the survivor by its id and says why no test can tell them
/// apart.
pub fn equivalents(open: &[&Survivor], decisions: &[Decision<'_>]) -> Vec<Resolved> {
    open.iter()
        .filter_map(|survivor| {
            let decision = decisions
                .iter()
                .find(|decision| decision.text.contains(&survivor.id))?;
            Some(Resolved {
                id: survivor.id.clone(),
                how: Resolution::Equivalent,
                run: decision.run.to_owned(),
                reason: Some(
                    decision
                        .because
                        .unwrap_or(decision.text)
                        .chars()
                        .take(500)
                        .collect(),
                ),
            })
        })
        .collect()
}

/// Open survivors whose region `exists` no longer finds, resolved as deleted.
pub fn deleted(open: &[&Survivor], run: &str, exists: impl Fn(&Survivor) -> bool) -> Vec<Resolved> {
    open.iter()
        .filter(|survivor| !exists(survivor))
        .map(|survivor| Resolved {
            id: survivor.id.clone(),
            how: Resolution::Deleted,
            run: run.to_owned(),
            reason: None,
        })
        .collect()
}

// ---------------------------------------------------------------------
// Acceptance examples

/// The examples a criterion carries: a file, its format and the column or
/// key that holds the expected value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Examples {
    pub path: String,
    pub format: ExamplesFormat,
    pub expect: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExamplesFormat {
    /// `Examples:` tables of a Gherkin feature.
    Gherkin,
    /// Comma-separated rows with a header line; one row per line.
    Csv,
    /// A JSON array of row objects.
    Json,
}

/// One example whose expected value was changed.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ExampleMutant {
    /// The line of the row, or the index of a JSON row, 1-based.
    pub row: usize,
    pub before: String,
    pub after: String,
    /// The whole file with the change, not reported.
    #[serde(skip)]
    pub bytes: Vec<u8>,
}

/// A value other than `value`, of the same kind.
fn changed_value(value: &str) -> String {
    let value = value.trim();
    if let Ok(number) = value.parse::<i64>() {
        return number.saturating_add(1).to_string();
    }
    if let Ok(number) = value.parse::<f64>()
        && number.is_finite()
    {
        return (number + 1.0).to_string();
    }
    match value {
        "true" => "false".to_owned(),
        "false" => "true".to_owned(),
        _ => format!("{value}x"),
    }
}

/// Changes of the expected value of each example row, at most `limit`.
pub fn example_mutants(spec: &Examples, text: &str, limit: usize) -> Result<Vec<ExampleMutant>> {
    let found = match spec.format {
        ExamplesFormat::Gherkin => table_rows(text, &spec.expect, true),
        ExamplesFormat::Csv => table_rows(text, &spec.expect, false),
        ExamplesFormat::Json => return json_rows(text, &spec.expect, limit),
    };
    if found.is_empty() {
        return Err(format!(
            "{} has no example row with a column named {:?}; declare the column that holds the expected value",
            spec.path, spec.expect
        )
        .into());
    }
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    Ok(found
        .into_iter()
        .take(limit)
        .map(|(row, before, after, rewritten)| {
            let mut bytes = String::with_capacity(text.len() + 8);
            for (at, line) in lines.iter().enumerate() {
                if at + 1 == row {
                    bytes.push_str(&rewritten);
                    bytes.push_str(&line[line.trim_end_matches(['\n', '\r']).len()..]);
                } else {
                    bytes.push_str(line);
                }
            }
            ExampleMutant {
                row,
                before,
                after,
                bytes: bytes.into_bytes(),
            }
        })
        .collect())
}

/// Byte ranges of the cells of a row: the text between separators.
fn cells(line: &str, gherkin: bool) -> Vec<(usize, usize)> {
    let mut cells = Vec::new();
    let mut start = if gherkin {
        match line.find('|') {
            Some(first) => first + 1,
            None => return cells,
        }
    } else {
        0
    };
    let mut quoted = false;
    let mut escaped = false;
    let first = start;
    for (at, character) in line.char_indices().skip_while(|(at, _)| *at < first) {
        match character {
            '\\' if gherkin => escaped = !escaped,
            '"' if !gherkin => quoted = !quoted,
            '|' if gherkin && !escaped => {
                cells.push((start, at));
                start = at + 1;
            }
            ',' if !gherkin && !quoted => {
                cells.push((start, at));
                start = at + 1;
            }
            _ => escaped = false,
        }
    }
    if !gherkin {
        cells.push((start, line.len()));
    }
    cells
}

/// Rows of tables whose header names `expect`: (line, before, after, new line).
fn table_rows(text: &str, expect: &str, gherkin: bool) -> Vec<(usize, String, String, String)> {
    let mut found = Vec::new();
    let mut column: Option<usize> = None;
    let mut in_examples = !gherkin;
    let mut header_seen = false;
    for (at, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        if gherkin {
            let trimmed = line.trim_start();
            if trimmed.starts_with("Examples:") || trimmed.starts_with("Scenarios:") {
                (in_examples, header_seen, column) = (true, false, None);
                continue;
            }
            if !trimmed.starts_with('|') {
                if !trimmed.is_empty() && !trimmed.starts_with('#') && !trimmed.starts_with('@') {
                    (in_examples, header_seen, column) = (false, false, None);
                }
                continue;
            }
            if !in_examples {
                continue;
            }
        } else if line.trim().is_empty() {
            continue;
        }
        let spans = cells(line, gherkin);
        if !header_seen {
            header_seen = true;
            column = spans
                .iter()
                .position(|&(from, to)| line[from..to].trim().trim_matches('"') == expect);
            continue;
        }
        let Some(&(from, to)) = column.and_then(|column| spans.get(column)) else {
            continue;
        };
        let cell = &line[from..to];
        let value = cell.trim().trim_matches('"');
        let after = changed_value(value);
        let quoted = cell.trim().starts_with('"');
        let leading = &cell[..cell.len() - cell.trim_start().len()];
        let trailing = &cell[cell.trim_end().len()..];
        let shown = if quoted {
            format!("\"{after}\"")
        } else {
            after.clone()
        };
        let rewritten = format!("{}{leading}{shown}{trailing}{}", &line[..from], &line[to..]);
        found.push((at + 1, value.to_owned(), after, rewritten));
    }
    found
}

fn json_rows(text: &str, expect: &str, limit: usize) -> Result<Vec<ExampleMutant>> {
    let document: serde_json::Value = serde_json::from_str(text)
        .map_err(|error| format!("the examples file is not valid JSON: {error}"))?;
    let serde_json::Value::Array(rows) = &document else {
        return Err("a JSON examples file is an array of row objects".into());
    };
    let mut found = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let Some(value) = row.get(expect) else {
            continue;
        };
        let changed = match value {
            serde_json::Value::Number(number) => match number.as_i64() {
                Some(whole) => serde_json::Value::from(whole.saturating_add(1)),
                None => serde_json::Value::from(number.as_f64().unwrap_or(0.0) + 1.0),
            },
            serde_json::Value::Bool(flag) => serde_json::Value::Bool(!flag),
            serde_json::Value::String(text) => serde_json::Value::String(format!("{text}x")),
            serde_json::Value::Null => serde_json::Value::String("x".to_owned()),
            _ => continue,
        };
        let mut mutated = document.clone();
        mutated[index][expect] = changed.clone();
        found.push(ExampleMutant {
            row: index + 1,
            before: value.to_string(),
            after: changed.to_string(),
            bytes: serde_json::to_vec_pretty(&mutated)?,
        });
        if found.len() >= limit {
            break;
        }
    }
    if found.is_empty() {
        return Err(format!(
            "no row of the examples file has the key {expect:?}; declare the key that holds the expected value"
        )
        .into());
    }
    Ok(found)
}

// ---------------------------------------------------------------------
// Rejected attempts

/// A rejected attempt kept as a git bundle in Haydn's state, never in the
/// repository's refs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Bundle {
    /// What was rejected: `node:ID`, `assignment:ID` or `arm:ARENA/ARM`.
    pub subject: String,
    pub digest: String,
    pub size: u64,
    pub base: String,
    pub head: String,
    pub reason: String,
    pub created_ms: u64,
}

/// The native command that restores a bundle onto a branch. Haydn does not
/// run it.
pub fn restore_command(path: &str, branch: &str) -> String {
    format!("git fetch {path} HEAD:{branch}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn survivor(id: &str) -> Survivor {
        Survivor {
            id: id.to_owned(),
            path: "src/a".to_owned(),
            anchor: "h".to_owned(),
            anchor_lines: 1,
            operator: "== → !=".to_owned(),
            occurrence: 0,
            line: 3,
            before: "if a == b".to_owned(),
            after: "if a != b".to_owned(),
        }
    }

    fn result(run: &str, survivors: &[&str], killed: &[&str]) -> Mutation {
        Mutation {
            run: run.to_owned(),
            verifier: "unit".to_owned(),
            sites: Sites::default(),
            survivors: survivors.iter().map(|id| survivor(id)).collect(),
            killed: killed.iter().map(|id| (*id).to_owned()).collect(),
        }
    }

    #[test]
    fn a_survivor_key_survives_a_line_move_and_an_edit_elsewhere() {
        let old = "head\nif a == b {\n  go()\n}\n";
        let lines: Vec<&str> = old.lines().collect();
        let added = [false, true, true, true];
        let (anchor, count) = anchor_at(&lines, &added, 1);
        let moved = format!("one\ntwo\nthree\n{old}tail\n");
        let at = locate(&moved, &anchor, count).expect("found after the move");
        assert_eq!(at, (5, 7));
        assert_eq!(locate(old, &anchor, count), Some((2, 4)));
        // Same break, same key, wherever it sits; another operator is another key.
        assert_eq!(
            survivor_id("src/a", &anchor, "== → !=", 0),
            survivor_id("src/a", &anchor, "== → !=", 0)
        );
        assert_ne!(
            survivor_id("src/a", &anchor, "== → !=", 0),
            survivor_id("src/a", &anchor, "&& → ||", 0)
        );
        assert_ne!(
            survivor_id("src/a", &anchor, "== → !=", 0),
            survivor_id("src/b", &anchor, "== → !=", 0)
        );
        // Whitespace is not part of the text.
        assert_eq!(locate("if  a == b {\n go()\n}\n", &anchor, 3), Some((1, 3)));
        assert_eq!(locate("nothing here\n", &anchor, count), None);
    }

    #[test]
    fn an_anchor_stays_inside_its_hunk() {
        let lines = ["old", "new a", "new b", "old"];
        let added = [false, true, true, false];
        let alone = anchor_at(&lines, &added, 1);
        assert_eq!(alone.1, 2);
        assert_ne!(
            alone,
            anchor_at(&["old", "new a", "old"], &[false, true, false], 1)
        );
    }

    #[test]
    fn sites_under_the_minimum_are_weak() {
        let two = Sites {
            mutated: 3,
            killed: 1,
            survived: 1,
            failed_to_build: 1,
        };
        assert_eq!(two.evaluated(), 2);
        assert_eq!(two.weak(5).as_deref(), Some("weak: 2 sites"));
        assert_eq!(two.weak(2), None);
        assert_eq!(Sites::default().weak(1).as_deref(), Some("weak: 0 sites"));
    }

    #[test]
    fn a_survivor_stays_open_until_a_later_run_kills_it() {
        let first = result("r1", &["sv-1", "sv-2"], &[]);
        let second = result("r2", &["sv-1"], &[]);
        let third = result("r3", &[], &["sv-1"]);
        let state = |entries: &[Entry<'_>]| {
            standing(entries)
                .into_iter()
                .map(|held| {
                    (
                        held.survivor.id,
                        held.resolved.map(|how| how.how),
                        held.seen,
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            state(&[Entry::Mutation(&first), Entry::Mutation(&second)]),
            [("sv-1".into(), None, 2), ("sv-2".into(), None, 1)]
        );
        let closed = state(&[
            Entry::Mutation(&first),
            Entry::Mutation(&second),
            Entry::Mutation(&third),
        ]);
        assert_eq!(closed[0].1, Some(Resolution::Killed));
        assert_eq!(closed[1].1, None);
        // Surviving again reopens a killed one.
        let again = result("r4", &["sv-1"], &[]);
        let reopened = state(&[
            Entry::Mutation(&first),
            Entry::Mutation(&third),
            Entry::Mutation(&again),
        ]);
        assert_eq!(reopened[0].1, None);
    }

    #[test]
    fn a_decision_resolves_a_survivor_as_equivalent_and_it_stays_closed() {
        let open = survivor("sv-9");
        let decisions = [
            Decision {
                text: "sv-9 swaps two equal branches",
                because: Some("both branches return the same value"),
                run: "r1",
            },
            Decision {
                text: "unrelated",
                because: None,
                run: "r1",
            },
        ];
        let resolved = equivalents(&[&open], &decisions);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].how, Resolution::Equivalent);
        assert_eq!(
            resolved[0].reason.as_deref(),
            Some("both branches return the same value")
        );
        assert!(equivalents(&[&survivor("sv-8")], &decisions).is_empty());
        let first = result("r1", &["sv-9"], &[]);
        let again = result("r2", &["sv-9"], &[]);
        let state = standing(&[
            Entry::Mutation(&first),
            Entry::Resolved(&resolved[0]),
            Entry::Mutation(&again),
        ]);
        assert_eq!(
            state[0].resolved.as_ref().map(|how| how.how),
            Some(Resolution::Equivalent)
        );
    }

    #[test]
    fn a_survivor_whose_region_is_gone_is_resolved_as_deleted() {
        let (kept, gone) = (survivor("sv-1"), survivor("sv-2"));
        let resolved = deleted(&[&kept, &gone], "r3", |survivor| survivor.id == "sv-1");
        assert_eq!(resolved.len(), 1);
        assert_eq!(
            (resolved[0].id.as_str(), resolved[0].how),
            ("sv-2", Resolution::Deleted)
        );
    }

    fn examples(format: ExamplesFormat) -> Examples {
        Examples {
            path: "spec".to_owned(),
            format,
            expect: "total".to_owned(),
        }
    }

    #[test]
    fn a_gherkin_example_table_changes_the_expected_column_only() {
        let feature = "Feature: cart\n  Scenario Outline: add\n    When I add <a> and <b>\n    Then the total is <total>\n\n    Examples:\n      | a | b | total |\n      | 1 | 2 | 3     |\n      | 4 | 5 | nine  |\n";
        let found = example_mutants(&examples(ExamplesFormat::Gherkin), feature, 10).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(
            (
                found[0].row,
                found[0].before.as_str(),
                found[0].after.as_str()
            ),
            (8, "3", "4")
        );
        let text = String::from_utf8(found[0].bytes.clone()).unwrap();
        assert!(text.contains("| 1 | 2 | 4     |"), "{text}");
        assert!(text.contains("| 4 | 5 | nine  |"));
        assert_eq!(found[1].after, "ninex");
        assert!(example_mutants(&examples(ExamplesFormat::Gherkin), "Feature: x\n", 5).is_err());
        let other = Examples {
            expect: "missing".into(),
            ..examples(ExamplesFormat::Gherkin)
        };
        assert!(example_mutants(&other, feature, 5).is_err());
    }

    #[test]
    fn csv_rows_change_the_expected_column_and_keep_quotes() {
        let csv = "a,b,total\n1,2,3\n4,\"5,5\",\"7\"\n";
        let found = example_mutants(&examples(ExamplesFormat::Csv), csv, 1).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(
            String::from_utf8(found[0].bytes.clone()).unwrap(),
            "a,b,total\n1,2,4\n4,\"5,5\",\"7\"\n"
        );
        let all = example_mutants(&examples(ExamplesFormat::Csv), csv, 9).unwrap();
        assert_eq!(all[1].before, "7");
        assert!(
            String::from_utf8(all[1].bytes.clone())
                .unwrap()
                .ends_with("4,\"5,5\",\"8\"\n")
        );
    }

    #[test]
    fn json_rows_change_the_expected_key_by_its_kind() {
        let rows = r#"[{"a":1,"total":3},{"a":2,"total":true},{"a":3,"total":"ok"},{"a":4}]"#;
        let found = example_mutants(&examples(ExamplesFormat::Json), rows, 10).unwrap();
        let afters: Vec<&str> = found.iter().map(|found| found.after.as_str()).collect();
        assert_eq!(afters, ["4", "false", "\"okx\""]);
        let first: serde_json::Value = serde_json::from_slice(&found[0].bytes).unwrap();
        assert_eq!(
            (first[0]["total"].clone(), first[1]["total"].clone()),
            (4.into(), true.into())
        );
        assert!(example_mutants(&examples(ExamplesFormat::Json), "{}", 3).is_err());
        assert!(example_mutants(&examples(ExamplesFormat::Json), "[{\"a\":1}]", 3).is_err());
    }

    #[test]
    fn adapter_paths_are_exempt_and_need_an_application_check() {
        let policy = Policy::new(
            None,
            Some(&QualityTable {
                adapters: vec!["src/cli/**".into(), "main.rs".into()],
            }),
        )
        .unwrap();
        assert!(policy.exempt("src/cli/args.rs"));
        assert!(policy.exempt("main.rs"));
        assert!(!policy.exempt("src/core/total.rs"));
        let changed = ["src/core/total.rs", "src/cli/args.rs"];
        assert_eq!(adapter_gap(&policy, changed, false), ["src/cli/args.rs"]);
        assert!(adapter_gap(&policy, changed, true).is_empty());
        assert!(adapter_gap(&policy, ["src/core/total.rs"], false).is_empty());
        assert!(adapter_gap(&Policy::default(), changed, false).is_empty());
    }

    #[test]
    fn the_policy_tables_are_checked() {
        assert_eq!(Policy::new(None, None).unwrap().min_sites, 5);
        let one = MutantsTable { min_sites: Some(1) };
        assert_eq!(Policy::new(Some(&one), None).unwrap().min_sites, 1);
        assert!(Policy::new(Some(&MutantsTable { min_sites: Some(0) }), None).is_err());
        for bad in ["", "/abs", "a/../b"] {
            assert!(
                Policy::new(
                    None,
                    Some(&QualityTable {
                        adapters: vec![bad.into()]
                    })
                )
                .is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_bundle_restores_with_a_native_command() {
        assert_eq!(
            restore_command("/state/b.bundle", "rescued"),
            "git fetch /state/b.bundle HEAD:rescued"
        );
    }
}
