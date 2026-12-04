//! Enforce, don't narrate (ADR 0094): the pure rules behind `haydn text`.
//!
//! Agent-facing text (RULES.md, rules, skills, spec documents) is the
//! project's declared globs. Within the scope of a run only, each claim in
//! it is classified by the agent as one that restates the code, one a check
//! could enforce, or irreducible judgment. A claim classified as
//! enforceable may leave the text only once a check, rule, lever or gate
//! rule with a current qualification replaces it.
//!
//! Everything here is a function of values: no file, clock or process is
//! touched, and nothing knows a language.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::levers;

const MAX_GLOBS: usize = 64;
/// A file larger than this is listed but never read for mentions.
pub const READ_LIMIT: usize = 1 << 20;

/// `[agent_text]` of the project's policy, which lives in Haydn's home.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    pub globs: Vec<String>,
}

/// The `[agent_text]` block that declares `globs` in the policy of the home.
pub fn policy_block(globs: &[String]) -> String {
    let quoted: Vec<String> = globs
        .iter()
        .map(|glob| serde_json::to_string(glob).unwrap_or_default())
        .collect();
    format!("[agent_text]\nglobs = [{}]\n", quoted.join(", "))
}

/// `policy` with its `[agent_text]` table replaced by one declaring `globs`.
pub fn declare_in(policy: &str, globs: &[String]) -> String {
    let mut kept = Vec::new();
    let mut inside = false;
    for line in policy.lines() {
        let header = line.trim_start().starts_with('[');
        if header {
            inside = line.trim() == "[agent_text]";
        }
        if !inside {
            kept.push(line);
        }
    }
    let mut text = kept.join("\n").trim_end().to_owned();
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    text + &policy_block(globs)
}

/// What the agent says a claim is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    /// The code already says it: delete it.
    Restates,
    /// A check, rule, lever or gate rule could enforce it: enforce, then delete.
    Enforceable,
    /// Irreducible judgment: keep it, concise.
    Judgment,
}

impl Class {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Restates => "restates",
            Self::Enforceable => "enforceable",
            Self::Judgment => "judgment",
        }
    }
}

/// Why `globs` cannot be declared, naming the one to fix.
pub fn validate_globs(globs: &[String]) -> Result<()> {
    if globs.is_empty() || globs.len() > MAX_GLOBS {
        return Err(format!("declare 1 to {MAX_GLOBS} globs").into());
    }
    for glob in globs {
        if !levers::valid_pattern(glob) {
            return Err(format!(
                "`{glob}` is not a repository-relative glob: no leading `/`, no `..`, at most 300 characters"
            )
            .into());
        }
    }
    Ok(())
}

/// Whether `path` is agent-facing text under the declared `globs`.
pub fn is_agent_text(globs: &[String], path: &str) -> bool {
    globs.iter().any(|glob| levers::matches(glob, path))
}

/// The path a read tool reported, relative to the checkout, when it is
/// agent text. Nothing else is recorded: a read of any other file is not an
/// event.
pub fn read_path(globs: &[String], root: &Path, absolute: &Path) -> Option<String> {
    let relative = absolute.strip_prefix(root).ok()?.to_str()?;
    (!globs.is_empty() && is_agent_text(globs, relative)).then(|| relative.to_owned())
}

/// A tracked agent-text file of the candidate tree.
pub struct File<'a> {
    pub path: &'a str,
    pub bytes: usize,
    /// Its text, when it is UTF-8 and small enough to read.
    pub text: Option<&'a str>,
}

/// What the run's records say, by path.
#[derive(Default)]
pub struct Facts {
    /// Paths the run changed, added or deleted.
    pub touched: BTreeSet<String>,
    /// Opens recorded under the run, by path.
    pub opened_in_run: BTreeMap<String, u32>,
    /// Opens recorded in any session of the project, by path.
    pub opened_total: BTreeMap<String, u32>,
}

/// Why a file is in scope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "why", content = "path", rename_all = "snake_case")]
pub enum Why {
    /// The run touched the file.
    Touched,
    /// The file names this touched path literally.
    Mentions(String),
    /// A session of the run opened it.
    Read,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub path: String,
    pub bytes: usize,
    pub reasons: Vec<Why>,
    pub opened_in_run: u32,
    pub opened_total: u32,
}

/// Whether `text` names `path` literally: not inside a longer path or word.
pub fn mentions(text: &str, path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let word = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'/');
    let bytes = text.as_bytes();
    text.match_indices(path).any(|(at, found)| {
        let before = at.checked_sub(1).map(|i| bytes[i]);
        let after = bytes.get(at + found.len()).copied();
        before.is_none_or(|b| !word(b) && b != b'.') && after.is_none_or(|b| !word(b))
    })
}

/// The scope rule: the agent-text files that meet at least one condition
/// (touched, mention a touched path, opened in the run) and no other.
pub fn inventory(globs: &[String], files: &[File<'_>], facts: &Facts) -> Vec<Entry> {
    let mut found = Vec::new();
    for file in files.iter().filter(|file| is_agent_text(globs, file.path)) {
        let mut reasons = Vec::new();
        if facts.touched.contains(file.path) {
            reasons.push(Why::Touched);
        }
        let opened_in_run = facts.opened_in_run.get(file.path).copied().unwrap_or(0);
        if opened_in_run > 0 {
            reasons.push(Why::Read);
        }
        if let Some(text) = file.text {
            reasons.extend(
                facts
                    .touched
                    .iter()
                    .filter(|path| path.as_str() != file.path && mentions(text, path))
                    .take(3)
                    .map(|path| Why::Mentions(path.clone())),
            );
        }
        if reasons.is_empty() {
            continue;
        }
        found.push(Entry {
            path: file.path.to_owned(),
            bytes: file.bytes,
            reasons,
            opened_in_run,
            opened_total: facts.opened_total.get(file.path).copied().unwrap_or(0),
        });
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// The in-scope files nobody opened in the run.
pub fn never_opened(entries: &[Entry]) -> Vec<&Entry> {
    entries
        .iter()
        .filter(|entry| entry.opened_in_run == 0)
        .collect()
}

/// A short digest of a line's words, which names a claim across edits.
pub fn line_digest(line: &str) -> String {
    let digest = Sha256::digest(line.trim().as_bytes());
    digest[..6].iter().map(|b| format!("{b:02x}")).collect()
}

/// The 1-based line of `text`, when it exists and says something.
pub fn claim_line(text: &str, line: u32) -> Option<&str> {
    let found = text
        .lines()
        .nth(usize::try_from(line).ok()?.checked_sub(1)?)?;
    (!found.trim().is_empty()).then_some(found)
}

/// `FILE:LINE`, the way a claim is named.
pub fn parse_claim(claim: &str) -> Result<(String, u32)> {
    let (file, line) = claim
        .rsplit_once(':')
        .ok_or("name a claim as FILE:LINE, the line as the run's baseline has it")?;
    let line: u32 = line
        .parse()
        .ok()
        .filter(|line| *line > 0)
        .ok_or("the line is a number from 1")?;
    if file.is_empty() || !levers::valid_pattern(file) {
        return Err("FILE is a path relative to the checkout".into());
    }
    Ok((file.to_owned(), line))
}

/// A baseline line the candidate no longer has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deleted {
    pub file: String,
    /// The line number at the baseline.
    pub line: u32,
    pub digest: String,
}

/// The non-blank baseline lines of `file` the candidate lacks: a line
/// counts once per occurrence, so a repeated line removed once is one
/// deletion. A reworded line is a deletion and an addition.
pub fn deleted_lines(file: &str, base: &str, candidate: &str) -> Vec<Deleted> {
    let mut remaining: BTreeMap<&str, u32> = BTreeMap::new();
    for line in candidate.lines().map(str::trim) {
        *remaining.entry(line).or_default() += 1;
    }
    let mut gone = Vec::new();
    for (index, line) in base.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match remaining.get_mut(line) {
            Some(count) if *count > 0 => *count -= 1,
            _ => gone.push(Deleted {
                file: file.to_owned(),
                line: index as u32 + 1,
                digest: line_digest(line),
            }),
        }
    }
    gone
}

/// What the agent recorded about one claim.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub file: String,
    pub line: u32,
    pub digest: String,
    pub class: Class,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    pub reason: String,
}

/// Why an enforceable deletion is held.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Held {
    pub file: String,
    pub line: u32,
    /// `enforceable_without_check`, or the reason the cited check does not stand.
    pub reason: String,
}

/// What a change does to the claims of the text it edits.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Outcome {
    /// Enforceable claims deleted with a current qualification, with the check.
    pub converted: Vec<(String, u32, String)>,
    /// Enforceable claims deleted without one: they hold delivery.
    pub held: Vec<Held>,
    /// Deleted as restating the code.
    pub restated: Vec<(String, u32)>,
    /// Deleted although classified as judgment.
    pub judgment_deleted: Vec<(String, u32)>,
    /// Deleted with no classification: reported, never held.
    pub unclassified: Vec<(String, u32)>,
}

/// The deletion gate. `claims` are in recording order, so the latest word
/// on a line wins; `standing` says why a cited check does not stand, or
/// `None` when its qualification is current.
pub fn gate(
    deleted: &[Deleted],
    claims: &[Claim],
    standing: &dyn Fn(&str) -> Option<String>,
) -> Outcome {
    let mut outcome = Outcome::default();
    for gone in deleted {
        let claim = claims
            .iter()
            .rev()
            .find(|claim| claim.file == gone.file && claim.line == gone.line)
            .filter(|claim| claim.digest == gone.digest);
        let at = (gone.file.clone(), gone.line);
        match claim {
            None => outcome.unclassified.push(at),
            Some(claim) => match (claim.class, claim.check.as_deref()) {
                (Class::Restates, _) => outcome.restated.push(at),
                (Class::Judgment, _) => outcome.judgment_deleted.push(at),
                (Class::Enforceable, None) => outcome.held.push(Held {
                    file: at.0,
                    line: at.1,
                    reason: "enforceable_without_check".to_owned(),
                }),
                (Class::Enforceable, Some(check)) => match standing(check) {
                    None => outcome.converted.push((at.0, at.1, check.to_owned())),
                    Some(reason) => outcome.held.push(Held {
                        file: at.0,
                        line: at.1,
                        reason,
                    }),
                },
            },
        }
    }
    outcome
}

/// The injected reminder when a run edits an agent-text file.
pub const BOY_SCOUT: &str = "this file is in scope for enforce-not-prose: classify its claims, enforce what can be enforced, keep judgment short";

#[cfg(test)]
mod tests {
    use super::*;

    fn globs(list: &[&str]) -> Vec<String> {
        list.iter().map(|g| (*g).to_owned()).collect()
    }

    fn file<'a>(path: &'a str, text: &'a str) -> File<'a> {
        File {
            path,
            bytes: text.len(),
            text: Some(text),
        }
    }

    #[test]
    fn globs_are_validated_and_select_paths() {
        assert!(validate_globs(&[]).is_err());
        assert!(validate_globs(&globs(&["/etc/x"])).is_err());
        assert!(validate_globs(&globs(&["../x"])).is_err());
        assert!(validate_globs(&globs(&["RULES.md", "docs/**"])).is_ok());
        let g = globs(&["RULES.md", "**/GUIDE.md", "plugin/skills/**", "docs/*.md"]);
        assert!(is_agent_text(&g, "RULES.md"));
        assert!(is_agent_text(&g, "GUIDE.md"));
        assert!(is_agent_text(&g, "a/b/GUIDE.md"));
        assert!(is_agent_text(&g, "plugin/skills/build/SKILL.md"));
        assert!(is_agent_text(&g, "docs/x.md"));
        assert!(!is_agent_text(&g, "docs/deep/x.md"));
        assert!(!is_agent_text(&g, "src/a.rs"));
        assert!(!is_agent_text(&g, "sub/RULES.md"));
    }

    #[test]
    fn a_read_is_kept_only_for_agent_text_inside_the_checkout() {
        let g = globs(&["RULES.md", "docs/**"]);
        let root = Path::new("/r");
        assert_eq!(
            read_path(&g, root, Path::new("/r/RULES.md")).as_deref(),
            Some("RULES.md")
        );
        assert_eq!(
            read_path(&g, root, Path::new("/r/docs/a/b.md")).as_deref(),
            Some("docs/a/b.md")
        );
        assert_eq!(read_path(&g, root, Path::new("/r/src/main.rs")), None);
        assert_eq!(read_path(&g, root, Path::new("/elsewhere/RULES.md")), None);
        assert_eq!(read_path(&[], root, Path::new("/r/RULES.md")), None);
    }

    #[test]
    fn a_mention_is_a_literal_path_not_a_fragment_of_one() {
        assert!(mentions("see src/a.rs for it", "src/a.rs"));
        assert!(mentions("`src/a.rs`.", "src/a.rs"));
        assert!(mentions("src/a.rs:12", "src/a.rs"));
        assert!(!mentions("see lib/src/a.rs", "src/a.rs"));
        assert!(!mentions("src/a.rsx", "src/a.rs"));
        assert!(!mentions("data.rs", "a.rs"));
        assert!(!mentions("anything", ""));
    }

    #[test]
    fn the_scope_rule_lists_touched_mentioning_and_opened_files_only() {
        let g = globs(&["RULES.md", "docs/**"]);
        let files = [
            file("RULES.md", "Build with `make`."),
            file("docs/a.md", "The parser lives in src/parse.rs."),
            file("docs/b.md", "Nothing about any touched path."),
            file("docs/c.md", "Unrelated."),
            file("src/parse.rs", "src/parse.rs mentions itself"),
        ];
        let mut facts = Facts::default();
        facts.touched.insert("src/parse.rs".into());
        facts.touched.insert("RULES.md".into());
        facts.opened_in_run.insert("docs/c.md".into(), 2);
        facts.opened_total.insert("docs/c.md".into(), 5);
        facts.opened_total.insert("docs/b.md".into(), 9);
        let found = inventory(&g, &files, &facts);
        let paths: Vec<&str> = found.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["RULES.md", "docs/a.md", "docs/c.md"]);
        assert_eq!(found[1].reasons, [Why::Mentions("src/parse.rs".into())]);
        assert_eq!(found[2].reasons, [Why::Read]);
        assert_eq!((found[2].opened_in_run, found[2].opened_total), (2, 5));
        let never: Vec<&str> = never_opened(&found)
            .iter()
            .map(|e| e.path.as_str())
            .collect();
        assert_eq!(never, ["RULES.md", "docs/a.md"]);
    }

    #[test]
    fn a_file_over_the_read_limit_is_scoped_by_touch_and_reads_only() {
        let g = globs(&["docs/**"]);
        let files = [File {
            path: "docs/big.md",
            bytes: READ_LIMIT + 1,
            text: None,
        }];
        let mut facts = Facts::default();
        facts.touched.insert("src/a.rs".into());
        assert!(inventory(&g, &files, &facts).is_empty());
        facts.touched.insert("docs/big.md".into());
        assert_eq!(inventory(&g, &files, &facts).len(), 1);
    }

    #[test]
    fn deleted_lines_count_each_occurrence_and_skip_blanks() {
        let base = "a\n\n b \nc\nc\nd";
        let gone = deleted_lines("F", base, "a\nc\nnew\nb");
        let lines: Vec<u32> = gone.iter().map(|d| d.line).collect();
        assert_eq!(lines, [5, 6]);
        assert_eq!(gone[0].digest, line_digest("c"));
        assert!(deleted_lines("F", base, base).is_empty());
    }

    fn claim(line: u32, class: Class, check: Option<&str>) -> Claim {
        Claim {
            file: "F".into(),
            line,
            digest: line_digest("x"),
            class,
            check: check.map(str::to_owned),
            reason: "because".into(),
        }
    }

    fn gone(line: u32) -> Deleted {
        Deleted {
            file: "F".into(),
            line,
            digest: line_digest("x"),
        }
    }

    #[test]
    fn the_deletion_gate_holds_only_enforceable_claims_without_a_standing_check() {
        let standing = |check: &str| match check {
            "good" => None,
            "stale" => Some("check_unqualified".to_owned()),
            _ => Some("check_unknown".to_owned()),
        };
        let claims = [
            claim(1, Class::Enforceable, Some("good")),
            claim(2, Class::Enforceable, None),
            claim(3, Class::Enforceable, Some("stale")),
            claim(4, Class::Restates, None),
            claim(5, Class::Judgment, None),
            // The latest word on a line wins.
            claim(6, Class::Enforceable, None),
            claim(6, Class::Restates, None),
        ];
        let deleted: Vec<Deleted> = (1..=8).map(gone).collect();
        let out = gate(&deleted, &claims, &standing);
        assert_eq!(out.converted, [("F".into(), 1, "good".into())]);
        let held: Vec<(u32, &str)> = out
            .held
            .iter()
            .map(|h| (h.line, h.reason.as_str()))
            .collect();
        assert_eq!(
            held,
            [(2, "enforceable_without_check"), (3, "check_unqualified")]
        );
        assert_eq!(out.restated, [("F".into(), 4), ("F".into(), 6)]);
        assert_eq!(out.judgment_deleted, [("F".into(), 5)]);
        assert_eq!(out.unclassified, [("F".into(), 7), ("F".into(), 8)]);
    }

    #[test]
    fn a_classification_of_other_words_does_not_cover_the_line() {
        let mut other = claim(1, Class::Restates, None);
        other.digest = line_digest("something else");
        let out = gate(&[gone(1)], &[other], &|_| None);
        assert!(out.restated.is_empty());
        assert_eq!(out.unclassified.len(), 1);
    }

    #[test]
    fn a_declaration_replaces_the_table_and_keeps_the_rest_of_the_policy() {
        let new = globs(&["AGENTS.md", "docs/**"]);
        let block = "[agent_text]\nglobs = [\"AGENTS.md\", \"docs/**\"]\n";
        assert_eq!(declare_in("", &new), block);
        let policy =
            "schema_version = 1\n[agent_text]\nglobs = [\"old\"]\n[gates]\ncriteria = \"off\"\n";
        let said = declare_in(policy, &new);
        assert_eq!(
            said,
            format!("schema_version = 1\n[gates]\ncriteria = \"off\"\n\n{block}")
        );
        assert_eq!(declare_in(&said, &new), said);
    }

    #[test]
    fn claims_are_named_file_colon_line() {
        assert_eq!(
            parse_claim("docs/a.md:12").unwrap(),
            ("docs/a.md".into(), 12)
        );
        assert!(parse_claim("docs/a.md").is_err());
        assert!(parse_claim("docs/a.md:0").is_err());
        assert!(parse_claim("../a.md:1").is_err());
        assert!(parse_claim(":3").is_err());
        assert_eq!(claim_line("a\n\nb", 3), Some("b"));
        assert_eq!(claim_line("a\n\nb", 2), None);
        assert_eq!(claim_line("a", 0), None);
        assert_eq!(claim_line("a", 4), None);
    }
}
