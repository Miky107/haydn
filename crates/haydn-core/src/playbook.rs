//! Project playbooks: anchored changes to the bundled playbooks (ADR 0084).
//!
//! A project playbook is one Markdown file in pstack's format. Its frontmatter
//! names the bundled playbook stems it `extends` (none for a standalone one)
//! and one sentence, `when`, naming the requests it serves. Each change is a
//! list item that starts with `**After**`, `**Before**`, `**Replace**` or
//! `**In**` and a straight-quoted run of the bundled step's own words.
//!
//! Everything here is a pure function of texts: the bundled playbooks the
//! binary carries, the documents the adapters read, and the digests of
//! adopted gate changes the policy lists. Composition is deterministic and
//! never guesses: a change whose anchor matches no step, matches several, or
//! names a missing stem is reported and not applied.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::kinds::WorkKind;

/// Where the repository's own, team-owned playbooks live. Haydn only reads it.
pub const REPOSITORY_DIRECTORY: &str = ".agents/playbooks";
/// The largest playbook file read.
pub const FILE_LIMIT: usize = 256 * 1024;
/// The most playbook files read from one source.
pub const FILES_LIMIT: usize = 64;

/// The playbooks the plugin ships, by stem. `plugin/skills.toml` lists them
/// with `type = "playbook"`; a test keeps the two in step.
pub const BUNDLED: &[(&str, &str)] = &[
    (
        "bugfix",
        include_str!("../../../plugin/skills/bugfix/SKILL.md"),
    ),
    (
        "feature",
        include_str!("../../../plugin/skills/feature/SKILL.md"),
    ),
    (
        "refactor",
        include_str!("../../../plugin/skills/refactor/SKILL.md"),
    ),
    (
        "investigate",
        include_str!("../../../plugin/skills/investigate/SKILL.md"),
    ),
    (
        "research",
        include_str!("../../../plugin/skills/research/SKILL.md"),
    ),
    (
        "shape",
        include_str!("../../../plugin/skills/shape/SKILL.md"),
    ),
    (
        "ticket",
        include_str!("../../../plugin/skills/ticket/SKILL.md"),
    ),
    (
        "review-change",
        include_str!("../../../plugin/skills/review-change/SKILL.md"),
    ),
    (
        "security",
        include_str!("../../../plugin/skills/security/SKILL.md"),
    ),
    (
        "performance",
        include_str!("../../../plugin/skills/performance/SKILL.md"),
    ),
];

/// The steps a delivery gate of a work kind (ADR 0072) rests on, as the bold
/// lead each step starts with. A `Replace` of one is refused. A test checks
/// that every lead still starts a bundled step.
const GATED: &[(WorkKind, &str, &[&str])] = &[
    (
        WorkKind::Bugfix,
        "bugfix",
        &["Reproduce it", "Add the regression test", "Verify"],
    ),
    (
        WorkKind::Feature,
        "feature",
        &[
            "Fix the criteria",
            "Open the run and record every criterion",
            "Red, then green",
        ],
    ),
    (
        WorkKind::Refactor,
        "refactor",
        &["Pin behavior", "Verify and evaluate"],
    ),
    (WorkKind::Perf, "performance", &["Let Haydn measure"]),
];

/// `[playbooks]` of the root policy. Only the operator's adoption of a
/// policy tree changes it, so listing a digest here is the authority a
/// project playbook needs to replace a step a delivery gate rests on.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// `change_digest` values of changes the operator adopted.
    #[serde(default)]
    pub adopted: Vec<String>,
}

impl Policy {
    pub fn is_default(&self) -> bool {
        self.adopted.is_empty()
    }

    pub fn validate(&self) -> crate::Result<()> {
        for digest in &self.adopted {
            let hex = digest.strip_prefix("sha256:").unwrap_or("");
            if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return Err(format!("[playbooks] adopted: {digest:?} is not sha256:HEX").into());
            }
        }
        Ok(())
    }
}

/// The bundled playbook a work kind declares, when there is one.
pub fn kind_stem(kind: WorkKind) -> Option<&'static str> {
    match kind {
        WorkKind::Bugfix => Some("bugfix"),
        WorkKind::Feature => Some("feature"),
        WorkKind::Refactor => Some("refactor"),
        WorkKind::Perf => Some("performance"),
        WorkKind::Oneliner => None,
    }
}

/// The playbook `start --kind` carries: the stem and the text `playbook show`
/// prints for it, with the extensions of `documents`. `None` for a kind that
/// has no bundled playbook.
pub fn for_kind(
    kind: WorkKind,
    documents: &[Document],
    adopted: &[String],
) -> Option<(&'static str, String)> {
    let stem = kind_stem(kind)?;
    compose(stem, Some(kind), documents, adopted).map(|shown| (stem, shown.text()))
}

/// The work kind whose gates a stem's playbook rests on, absent a declared one.
pub fn stem_kind(stem: &str) -> Option<WorkKind> {
    WorkKind::ALL
        .into_iter()
        .find(|kind| kind_stem(*kind) == Some(stem))
}

/// Which source a document came from, in the order they apply: each layer
/// is applied on top of the previous one.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Layer {
    /// The operator's own playbooks, in Haydn's home, for every project.
    Operator,
    /// The project's playbooks, in Haydn's home, keyed by the project.
    Project,
    /// The repository's `.agents/playbooks/`, read from the pinned policy
    /// tree. Haydn never creates, edits or suggests writing it.
    Repository,
}

impl Layer {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Project => "project",
            Self::Repository => "repository",
        }
    }
}

/// One playbook file as an adapter read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Document {
    pub layer: Layer,
    /// The name the commands print and `playbook use` takes.
    pub file: String,
    /// Where it was read: an absolute path in Haydn's home, or a path of the
    /// policy tree.
    pub path: String,
    pub text: String,
}

impl Document {
    pub fn digest(&self) -> String {
        digest(&self.text)
    }
}

/// `sha256:HEX` of a text.
pub fn digest(text: &str) -> String {
    let hex: String = Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256:{hex}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Verb {
    After,
    Before,
    Replace,
    In,
}

impl Verb {
    fn parse(word: &str) -> Option<Self> {
        match word {
            "After" => Some(Self::After),
            "Before" => Some(Self::Before),
            "Replace" => Some(Self::Replace),
            "In" => Some(Self::In),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::After => "After",
            Self::Before => "Before",
            Self::Replace => "Replace",
            Self::In => "In",
        }
    }
}

/// One change of a playbook, as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub verb: Verb,
    /// The quoted run of the bundled step's words.
    pub anchor: String,
    /// What follows the anchor: the step to add, the replacement (empty
    /// removes the step), or the note for the step.
    pub text: String,
    /// The 1-based line of the file.
    pub line: usize,
}

/// A playbook file after reading: its frontmatter and its changes, and what
/// is wrong with it independent of the bundled playbooks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed {
    pub extends: Vec<String>,
    pub when: String,
    pub changes: Vec<Change>,
    pub problems: Vec<Problem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProblemKind {
    /// The frontmatter has no `when:` line.
    MissingWhen,
    /// `extends` names a playbook this version does not bundle.
    UnknownStem,
    /// A change verb with no straight-quoted step text to anchor on.
    NoAnchor,
    /// A change with nothing to add.
    EmptyChange,
    /// A change in a playbook that extends nothing.
    NoBase,
    /// The anchor is in no step of the playbooks it extends.
    NotFound,
    /// The anchor is in more than one step.
    Ambiguous,
    /// The change replaces a step a delivery gate of the run's kind rests
    /// on; adopting that applies when you run it.
    Refused,
}

/// Something that stops a playbook or one change of it from applying.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Problem {
    pub kind: ProblemKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub detail: String,
}

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The words of a step without Markdown emphasis or code marks.
fn plain(text: &str) -> String {
    flat(&text.replace(['*', '`'], ""))
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    for quote in ['"', '\''] {
        if value.len() >= 2 && value.starts_with(quote) && value.ends_with(quote) {
            return value[1..value.len() - 1].trim().to_owned();
        }
    }
    value.to_owned()
}

/// A frontmatter value as a one-line scalar, without a trailing comment.
fn field_value(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut quote: Option<char> = None;
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        match quote {
            Some(open) => {
                if (open == '"' && c == '\\')
                    || (c == open && open == '\'' && chars.get(at + 1) == Some(&'\''))
                {
                    at += 1;
                } else if c == open {
                    quote = None;
                }
            }
            None => {
                if c == '#' && (at == 0 || chars[at - 1].is_whitespace()) {
                    return chars[..at].iter().collect::<String>().trim().to_owned();
                }
                if c == '\'' || c == '"' {
                    let before: String = chars[..at].iter().collect();
                    let before = before.trim_end();
                    if before.is_empty() || before.ends_with('[') || before.ends_with(',') {
                        quote = Some(c);
                    }
                }
            }
        }
        at += 1;
    }
    line.trim().to_owned()
}

fn field<'a>(front: &'a [&'a str], name: &str) -> Option<(usize, &'a str)> {
    let prefix = format!("{name}:");
    front.iter().enumerate().find_map(|(at, line)| {
        line.strip_prefix(&prefix)
            .map(|rest| (at, rest.trim_start_matches([' ', '\t'])))
    })
}

fn base_names(front: &[&str]) -> Vec<String> {
    let Some((at, rest)) = field(front, "extends") else {
        return Vec::new();
    };
    let value = field_value(rest);
    if !value.is_empty() {
        let value = value
            .strip_prefix('[')
            .and_then(|inner| inner.strip_suffix(']'))
            .unwrap_or(&value);
        return value
            .split(',')
            .map(unquote)
            .filter(|name| !name.is_empty())
            .collect();
    }
    let mut names = Vec::new();
    for line in &front[at + 1..] {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        match line.trim_start_matches(' ').strip_prefix("- ") {
            Some(item) => names.push(unquote(&field_value(item.trim_start()))),
            None => break,
        }
    }
    names
}

/// The lines of a body outside fenced code, as (index, text). A fence
/// opener reads as a blank line; the fenced lines are dropped.
fn prose_lines(body: &[&str]) -> Vec<(usize, String)> {
    fn marker(line: &str) -> Option<(String, &str)> {
        let trimmed = line.trim_start();
        let first = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let run = trimmed.chars().take_while(|c| *c == first).count();
        (run >= 3).then(|| (first.to_string().repeat(run), &trimmed[run..]))
    }
    let mut out = Vec::new();
    let mut fence: Option<String> = None;
    for (at, line) in body.iter().enumerate() {
        let found = marker(line);
        match (&fence, found) {
            (Some(open), Some((run, rest))) if run.starts_with(open.as_str()) => {
                if rest.trim().is_empty() {
                    fence = None;
                }
            }
            (Some(_), _) => {}
            (None, Some((run, rest))) if run.starts_with('~') || !rest.contains('`') => {
                fence = Some(run);
                out.push((at, String::new()));
            }
            (None, _) => out.push((at, (*line).to_owned())),
        }
    }
    out
}

fn numbered(line: &str) -> Option<(usize, &str)> {
    let digits = line.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let rest = &line[digits..];
    let rest = rest.strip_prefix(['.', ')'])?;
    let spaces = rest.chars().take_while(|c| *c == ' ').count();
    (spaces > 0).then(|| (digits + 1 + spaces, &rest[spaces..]))
}

fn heading_or_bullet(line: &str) -> bool {
    let indent = line.chars().take_while(|c| *c == ' ').count();
    if indent > 3 {
        return false;
    }
    let rest = &line[indent..];
    let hashes = rest.chars().take_while(|c| *c == '#').count();
    (1..=6).contains(&hashes) && rest[hashes..].starts_with([' ', '\t'])
        || ["- ", "* ", "+ "]
            .iter()
            .any(|bullet| rest.starts_with(bullet))
}

fn list_item(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches(' ');
    if let Some(item) = ["- ", "* ", "+ "]
        .iter()
        .find_map(|bullet| rest.strip_prefix(bullet))
    {
        return Some(item.trim_start());
    }
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let after = rest[digits..].strip_prefix(['.', ')'])?;
    after.strip_prefix(' ').map(str::trim_start)
}

/// The steps of a bundled playbook's body: its numbered steps, else each
/// paragraph and each list item.
pub fn steps_of(body: &[&str]) -> Vec<String> {
    struct Step {
        indent: usize,
        lines: Vec<String>,
    }
    let mut steps: Vec<Step> = Vec::new();
    let mut current = false;
    let mut after_blank = true;
    for (_, line) in prose_lines(body) {
        if let Some((indent, rest)) = numbered(&line) {
            steps.push(Step {
                indent,
                lines: vec![rest.to_owned()],
            });
            current = true;
        } else if current && !line.trim().is_empty() {
            let step = steps.last_mut().expect("a current step exists");
            if line.starts_with(&" ".repeat(step.indent))
                || (!after_blank && !heading_or_bullet(&line))
            {
                step.lines.push(line.trim().to_owned());
            } else {
                current = false;
            }
        }
        after_blank = line.trim().is_empty();
    }
    if !steps.is_empty() {
        return steps
            .iter()
            .map(|step| flat(&step.lines.join(" ")))
            .collect();
    }
    prose_blocks(body)
}

fn prose_blocks(body: &[&str]) -> Vec<String> {
    let mut blocks: Vec<Vec<String>> = Vec::new();
    let mut current = false;
    let mut paragraph = false;
    for (_, line) in prose_lines(body) {
        let item = list_item(&line);
        let trimmed = line.trim();
        let heading = heading_or_bullet(&line) && !line.trim_start().starts_with(['-', '*', '+']);
        let setext = {
            let indent = line.chars().take_while(|c| *c == ' ').count();
            indent <= 3
                && !trimmed.is_empty()
                && (trimmed.chars().all(|c| c == '=') || trimmed.chars().all(|c| c == '-'))
        };
        if trimmed.is_empty() || heading {
            current = false;
        } else if current && paragraph && setext {
            blocks.pop();
            current = false;
        } else if item.is_some() || !current {
            blocks.push(vec![item.map_or_else(|| trimmed.to_owned(), str::to_owned)]);
            paragraph = item.is_none();
            current = true;
        } else if let Some(block) = blocks.last_mut() {
            block.push(trimmed.to_owned());
        }
    }
    blocks.iter().map(|lines| flat(&lines.join(" "))).collect()
}

/// A skill's text without its frontmatter, as lines.
fn body_lines(text: &str) -> (Vec<String>, usize) {
    let lines: Vec<String> = normalize(text).lines().map(str::to_owned).collect();
    match header(&lines.iter().map(String::as_str).collect::<Vec<_>>()) {
        Some((_, end)) => (lines[end..].to_vec(), end),
        None => (lines, 0),
    }
}

fn normalize(text: &str) -> String {
    text.strip_prefix('\u{feff}')
        .unwrap_or(text)
        .replace("\r\n", "\n")
}

/// The frontmatter's line range and the index of the first body line.
fn header<'a>(lines: &[&'a str]) -> Option<(Vec<&'a str>, usize)> {
    if lines.first().is_none_or(|line| line.trim_end() != "---") {
        return None;
    }
    let close = lines[1..]
        .iter()
        .position(|line| line.trim_end() == "---")?
        + 1;
    Some((lines[1..close].to_vec(), close + 1))
}

/// The steps of the bundled playbook `stem`, or `None` when this version
/// bundles none.
pub fn bundled_steps(stem: &str) -> Option<Vec<String>> {
    SHIPPED.steps(stem)
}

/// The bundled playbooks as a value, so a test can read a release that
/// rewrote a step. The shipped bundle is `SHIPPED`.
#[derive(Clone, Copy)]
pub struct Bundle<'a>(pub &'a [(&'a str, &'a str)]);

pub const SHIPPED: Bundle<'static> = Bundle(BUNDLED);

impl Bundle<'_> {
    pub fn steps(&self, stem: &str) -> Option<Vec<String>> {
        let (_, text) = self.0.iter().find(|(name, _)| *name == stem)?;
        let (body, _) = body_lines(text);
        Some(steps_of(
            &body.iter().map(String::as_str).collect::<Vec<_>>(),
        ))
    }

    pub fn stems(&self) -> Vec<&str> {
        self.0.iter().map(|(stem, _)| *stem).collect()
    }
}

/// The stems of the bundled playbooks.
pub fn stems() -> Vec<&'static str> {
    SHIPPED.stems()
}

/// A change line: the verb and, when the quoted words follow, the anchor and
/// what comes after them.
fn change_line(line: &str) -> Option<(Verb, Option<(String, String)>)> {
    let indent = line.chars().take_while(|c| *c == ' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let rest = if let Some(rest) = rest.strip_prefix(['-', '*']) {
        rest
    } else {
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        rest[digits..].strip_prefix('.').filter(|_| digits > 0)?
    };
    let spaced = rest.trim_start();
    if spaced.len() == rest.len() {
        return None;
    }
    let rest = spaced.strip_prefix("**")?;
    let end = rest.find("**")?;
    let verb = Verb::parse(&rest[..end])?;
    let rest = &rest[end + 2..];
    let quoted = rest.trim_start();
    let anchor = (quoted.len() < rest.len())
        .then(|| quoted.strip_prefix('"'))
        .flatten()
        .and_then(|inner| {
            let close = inner.find('"')?;
            (close > 0).then(|| (inner[..close].to_owned(), inner[close + 1..].to_owned()))
        });
    Some((verb, anchor))
}

/// What follows a change's anchor, without the punctuation that joins them.
fn clean_text(text: &str) -> String {
    flat(text)
        .trim_start_matches([':', ',', ';', '-', '\u{2014}', '\u{2013}', ' '])
        .trim()
        .to_owned()
}

/// Read a playbook file: its frontmatter, its changes and what is wrong with
/// the file by itself.
pub fn parse(text: &str) -> Parsed {
    let text = normalize(text);
    let lines: Vec<&str> = text.lines().collect();
    let (front, start) = header(&lines).unwrap_or_default();
    let mut problems = Vec::new();
    let when = field(&front, "when")
        .map(|(_, rest)| unquote(&field_value(rest)))
        .unwrap_or_default();
    if when.is_empty() {
        problems.push(Problem {
            kind: ProblemKind::MissingWhen,
            line: None,
            detail: "its frontmatter needs a \"when:\" line".to_owned(),
        });
    }
    let extends = base_names(&front);
    let body = &lines[start.min(lines.len())..];
    let prose = prose_lines(body);
    let mut changes = Vec::new();
    let mut at = 0;
    while at < prose.len() {
        let (index, line) = &prose[at];
        at += 1;
        let Some((verb, anchored)) = change_line(line) else {
            continue;
        };
        let number = start + index + 1;
        let Some((anchor, rest)) = anchored else {
            problems.push(Problem {
                kind: ProblemKind::NoAnchor,
                line: Some(number),
                detail: format!(
                    "a change has no straight-quoted step text to anchor on: {}",
                    line.trim().chars().take(80).collect::<String>()
                ),
            });
            continue;
        };
        let mut text = rest;
        // Indented lines under the item continue it.
        while let Some((next, more)) = prose.get(at) {
            let continues = !more.trim().is_empty()
                && more.starts_with(' ')
                && list_item(more).is_none()
                && *next == prose[at - 1].0 + 1;
            if !continues {
                break;
            }
            text.push(' ');
            text.push_str(more.trim());
            at += 1;
        }
        changes.push(Change {
            verb,
            anchor: flat(&anchor),
            text: clean_text(&text),
            line: number,
        });
    }
    Parsed {
        extends,
        when,
        changes,
        problems,
    }
}

/// Where a step of a composition came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum Origin {
    /// The bundled playbook's own step.
    Bundled,
    /// A change of a project playbook.
    Change {
        layer: Layer,
        file: String,
        line: usize,
        verb: Verb,
    },
}

/// One step of the composed playbook.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Step {
    /// The step's number in the composed list.
    pub n: usize,
    pub text: String,
    pub origin: Origin,
    /// A `Replace` put this text where the bundled step stood.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    /// `In` changes: notes added to this step, each with its source.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Note {
    pub text: String,
    pub layer: Layer,
    pub file: String,
    pub line: usize,
}

/// The fate of one change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Applied,
    Unanchored,
    Refused,
}

/// One change of a playbook that extends the stem, and what became of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Applied {
    pub layer: Layer,
    pub file: String,
    pub line: usize,
    pub verb: Verb,
    pub anchor: String,
    pub status: Status,
    /// Why it was not applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<Problem>,
    /// The digest a policy lists to adopt a refused change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_digest: Option<String>,
}

/// A playbook that contributed to a composition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Contributor {
    pub layer: Layer,
    pub file: String,
    pub path: String,
    pub digest: String,
    pub when: String,
}

/// A bundled playbook's steps with every applicable change applied.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Composition {
    pub stem: String,
    /// The work kind whose gates protected steps; none protects nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<WorkKind>,
    pub steps: Vec<Step>,
    pub playbooks: Vec<Contributor>,
    pub changes: Vec<Applied>,
}

impl Composition {
    /// The steps as the numbered list the agent copies, each change marked
    /// with its source file.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for step in &self.steps {
            out.push_str(&format!("{}. {}", step.n, step.text));
            if let Origin::Change {
                layer,
                file,
                line,
                verb,
            } = &step.origin
            {
                out.push_str(&format!(
                    " [{} {} {}:{line}]",
                    verb.as_str(),
                    layer.as_str(),
                    file
                ));
            }
            out.push('\n');
            for note in &step.notes {
                out.push_str(&format!(
                    "   In: {} [{} {}:{}]\n",
                    note.text,
                    note.layer.as_str(),
                    note.file,
                    note.line
                ));
            }
        }
        out
    }
}

/// How a change's anchor resolved against the steps of the stems it extends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Anchored {
    At { stem: String, index: usize },
    Unanchored(Problem),
}

/// Resolve every change of a parsed playbook against the stems it extends.
pub fn resolve(parsed: &Parsed) -> Vec<(Change, Anchored)> {
    resolve_in(SHIPPED, parsed)
}

/// `resolve` against another bundle.
pub fn resolve_in(bundle: Bundle<'_>, parsed: &Parsed) -> Vec<(Change, Anchored)> {
    let bases: Vec<(String, Vec<String>)> = parsed
        .extends
        .iter()
        .filter(|stem| !stem.contains(['/', '\\']))
        .filter_map(|stem| bundle.steps(stem).map(|steps| (stem.clone(), steps)))
        .collect();
    parsed
        .changes
        .iter()
        .map(|change| {
            let anchored = if parsed.extends.is_empty() {
                Anchored::Unanchored(Problem {
                    kind: ProblemKind::NoBase,
                    line: Some(change.line),
                    detail:
                        "the playbook extends no bundled playbook, so there is no step to anchor on"
                            .to_owned(),
                })
            } else {
                let mut found = Vec::new();
                let (raw, words) = (flat(&change.anchor), plain(&change.anchor));
                for (stem, steps) in &bases {
                    for (index, step) in steps.iter().enumerate() {
                        if step.contains(&raw) || plain(step).contains(&words) {
                            found.push((stem.clone(), index));
                        }
                    }
                }
                match found.len() {
                    0 => Anchored::Unanchored(Problem {
                        kind: ProblemKind::NotFound,
                        line: Some(change.line),
                        detail: format!("\"{}\" is not in any playbook it extends", change.anchor),
                    }),
                    1 => {
                        let (stem, index) = found.remove(0);
                        Anchored::At { stem, index }
                    }
                    count => Anchored::Unanchored(Problem {
                        kind: ProblemKind::Ambiguous,
                        line: Some(change.line),
                        detail: format!(
                            "\"{}\" is in {count} steps ({}); quote more of the step",
                            change.anchor,
                            found
                                .iter()
                                .map(|(stem, index)| format!("{stem} {}", index + 1))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    }),
                }
            };
            (change.clone(), anchored)
        })
        .collect()
}

/// Whether a delivery gate of `kind` rests on step `index` of `stem`.
pub fn gated(kind: Option<WorkKind>, stem: &str, step: &str) -> bool {
    let Some(kind) = kind else {
        return false;
    };
    GATED
        .iter()
        .filter(|(gated_kind, gated_stem, _)| *gated_kind == kind && *gated_stem == stem)
        .flat_map(|(_, _, leads)| leads.iter())
        .any(|lead| step.starts_with(&format!("**{lead}")))
}

/// The bundled playbook step a correction is about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepRef {
    pub stem: String,
    /// The bold lead the step starts with.
    pub title: String,
}

/// The shortest lead a correction can name without it being a common word.
const NAMED_AT_LEAST: usize = 8;

/// The bundled step whose bold lead `text` names, comparing without case.
/// A correction that says what a step says, again, is the playbook asking
/// to change (`haydn playbook propose`), not another rule.
pub fn step_named(text: &str) -> Option<StepRef> {
    let lowered = text.to_lowercase();
    for stem in SHIPPED.stems() {
        for step in SHIPPED.steps(stem).unwrap_or_default() {
            let Some(title) = step
                .strip_prefix("**")
                .and_then(|rest| rest.split_once("**"))
                .map(|(title, _)| title.trim_end_matches(['.', ':', ' ']))
            else {
                continue;
            };
            if title.chars().count() >= NAMED_AT_LEAST && lowered.contains(&title.to_lowercase()) {
                return Some(StepRef {
                    stem: stem.to_owned(),
                    title: title.to_owned(),
                });
            }
        }
    }
    None
}

/// The digest an operator lists under `[playbooks] adopted` to let one
/// change replace a gated step: the stem, the verb, the bundled step's words
/// and the change's text.
pub fn change_digest(stem: &str, change: &Change, step: &str) -> String {
    digest(&format!(
        "{stem}\n{}\n{}\n{}",
        change.verb.as_str(),
        step,
        change.text
    ))
}

fn added(change: &Change, document: &Document) -> Step {
    Step {
        n: 0,
        text: change.text.clone(),
        origin: Origin::Change {
            layer: document.layer,
            file: document.file.clone(),
            line: change.line,
            verb: change.verb,
        },
        replaces: None,
        notes: Vec::new(),
    }
}

struct Slot {
    bundled: String,
    shown: Option<Step>,
    before: Vec<Step>,
    after: Vec<Step>,
}

/// Documents in the order they apply: operator, project, repository, each by
/// file name.
fn ordered(documents: &[Document]) -> Vec<&Document> {
    let mut ordered: Vec<&Document> = documents.iter().collect();
    ordered.sort_by(|a, b| (a.layer, &a.file).cmp(&(b.layer, &b.file)));
    ordered
}

/// Apply every applicable change of `documents` to the bundled playbook
/// `stem`. `kind` names the gates that protect steps (the stem's own kind
/// when none is given) and `adopted` lists the change digests the policy
/// adopted. `None` when this version bundles no such playbook.
pub fn compose(
    stem: &str,
    kind: Option<WorkKind>,
    documents: &[Document],
    adopted: &[String],
) -> Option<Composition> {
    compose_in(SHIPPED, stem, kind, documents, adopted)
}

/// `compose` against another bundle.
pub fn compose_in(
    bundle: Bundle<'_>,
    stem: &str,
    kind: Option<WorkKind>,
    documents: &[Document],
    adopted: &[String],
) -> Option<Composition> {
    let steps = bundle.steps(stem)?;
    let kind = kind.or_else(|| stem_kind(stem));
    let mut slots: Vec<Slot> = steps
        .iter()
        .map(|step| Slot {
            bundled: step.clone(),
            shown: Some(Step {
                n: 0,
                text: step.clone(),
                origin: Origin::Bundled,
                replaces: None,
                notes: Vec::new(),
            }),
            before: Vec::new(),
            after: Vec::new(),
        })
        .collect();
    let mut playbooks = Vec::new();
    let mut changes = Vec::new();
    for document in ordered(documents) {
        let parsed = parse(&document.text);
        if !parsed.extends.iter().any(|name| name == stem) {
            continue;
        }
        playbooks.push(Contributor {
            layer: document.layer,
            file: document.file.clone(),
            path: document.path.clone(),
            digest: document.digest(),
            when: parsed.when.clone(),
        });
        for (change, anchored) in resolve_in(bundle, &parsed) {
            let mut record = Applied {
                layer: document.layer,
                file: document.file.clone(),
                line: change.line,
                verb: change.verb,
                anchor: change.anchor.clone(),
                status: Status::Applied,
                problem: None,
                change_digest: None,
            };
            match anchored {
                Anchored::Unanchored(problem) => {
                    record.status = Status::Unanchored;
                    record.problem = Some(problem);
                }
                Anchored::At { stem: at, .. } if at != stem => continue,
                Anchored::At { index, .. } => {
                    let slot = &mut slots[index];
                    let digest = change_digest(stem, &change, &slot.bundled);
                    if change.verb == Verb::Replace
                        && gated(kind, stem, &slot.bundled)
                        && !adopted.contains(&digest)
                    {
                        record.status = Status::Refused;
                        record.change_digest = Some(digest);
                        record.problem = Some(Problem {
                            kind: ProblemKind::Refused,
                            line: Some(change.line),
                            detail: format!(
                                "the step is what a {} delivery gate rests on; a change may add \
                                 steps but only the operator adopts replacing it, by listing {} \
                                 under [playbooks] adopted in the policy of the project's home \
                                 (`haydn home`), which `haydn revise-policy --adopt-home` \
                                 records",
                                kind.map_or("work-kind", WorkKind::as_str),
                                record.change_digest.as_deref().unwrap_or_default()
                            ),
                        });
                    } else if change.text.is_empty() && change.verb != Verb::Replace {
                        record.status = Status::Unanchored;
                        record.problem = Some(Problem {
                            kind: ProblemKind::EmptyChange,
                            line: Some(change.line),
                            detail: "the change has nothing to add after its quoted text"
                                .to_owned(),
                        });
                    } else {
                        match change.verb {
                            Verb::After => slot.after.push(added(&change, document)),
                            Verb::Before => slot.before.push(added(&change, document)),
                            Verb::Replace if change.text.is_empty() => slot.shown = None,
                            Verb::Replace => {
                                let mut step = added(&change, document);
                                step.replaces = Some(slot.bundled.clone());
                                slot.shown = Some(step);
                            }
                            Verb::In => {
                                let note = Note {
                                    text: change.text.clone(),
                                    layer: document.layer,
                                    file: document.file.clone(),
                                    line: change.line,
                                };
                                match &mut slot.shown {
                                    Some(step) => step.notes.push(note),
                                    None => {
                                        record.status = Status::Unanchored;
                                        record.problem = Some(Problem {
                                            kind: ProblemKind::NotFound,
                                            line: Some(change.line),
                                            detail: "an earlier change removed the step".to_owned(),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
            changes.push(record);
        }
    }
    let mut out: Vec<Step> = Vec::new();
    for slot in slots {
        out.extend(slot.before);
        out.extend(slot.shown);
        out.extend(slot.after);
    }
    for (at, step) in out.iter_mut().enumerate() {
        step.n = at + 1;
    }
    Some(Composition {
        stem: stem.to_owned(),
        kind,
        steps: out,
        playbooks,
        changes,
    })
}

/// A playbook as `playbook list` shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Listed {
    pub layer: Layer,
    pub file: String,
    pub path: String,
    pub extends: Vec<String>,
    pub when: String,
    pub digest: String,
    /// Chosen by the run's kind: it extends that kind's bundled playbook.
    pub selected: bool,
}

pub fn list(documents: &[Document], kind: Option<WorkKind>) -> Vec<Listed> {
    let stem = kind.and_then(kind_stem);
    ordered(documents)
        .into_iter()
        .map(|document| {
            let parsed = parse(&document.text);
            Listed {
                layer: document.layer,
                file: document.file.clone(),
                path: document.path.clone(),
                selected: stem.is_some_and(|stem| parsed.extends.iter().any(|name| name == stem)),
                extends: parsed.extends,
                when: parsed.when,
                digest: document.digest(),
            }
        })
        .collect()
}

/// The documents a declared kind selects, without the agent: those whose
/// `extends` names the kind's bundled playbook.
pub fn selected(documents: &[Document], kind: WorkKind) -> Vec<&Document> {
    let Some(stem) = kind_stem(kind) else {
        return Vec::new();
    };
    ordered(documents)
        .into_iter()
        .filter(|document| {
            parse(&document.text)
                .extends
                .iter()
                .any(|name| name == stem)
        })
        .collect()
}

/// One playbook file's findings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Checked {
    pub layer: Layer,
    pub file: String,
    pub digest: String,
    pub problems: Vec<Problem>,
}

/// What `playbook check` found: `ok` when every playbook extends only stems
/// this version bundles and every change is anchored and applicable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Check {
    pub ok: bool,
    pub stems: Vec<String>,
    pub playbooks: Vec<Checked>,
}

pub fn check(documents: &[Document], kind: Option<WorkKind>, adopted: &[String]) -> Check {
    check_in(SHIPPED, documents, kind, adopted)
}

/// `check` against another bundle.
pub fn check_in(
    bundle: Bundle<'_>,
    documents: &[Document],
    kind: Option<WorkKind>,
    adopted: &[String],
) -> Check {
    let mut playbooks = Vec::new();
    for document in ordered(documents) {
        let parsed = parse(&document.text);
        let mut problems = parsed.problems.clone();
        for stem in &parsed.extends {
            if stem.contains(['/', '\\']) || bundle.steps(stem).is_none() {
                problems.push(Problem {
                    kind: ProblemKind::UnknownStem,
                    line: None,
                    detail: format!("extends `{stem}`, which this version has no playbook for"),
                });
            }
        }
        for (_, anchored) in resolve_in(bundle, &parsed) {
            if let Anchored::Unanchored(problem) = anchored {
                problems.push(problem);
            }
        }
        // A change in a playbook that extends several stems is judged once,
        // by the stem it anchors in.
        let mut judged = BTreeSet::new();
        for stem in &parsed.extends {
            if !judged.insert(stem.clone()) {
                continue;
            }
            if let Some(composition) =
                compose_in(bundle, stem, kind, std::slice::from_ref(document), adopted)
            {
                for change in composition.changes {
                    let reported = match change.problem {
                        Some(problem)
                            if change.status == Status::Refused
                                || problem.kind == ProblemKind::EmptyChange =>
                        {
                            Some(problem)
                        }
                        _ => None,
                    };
                    problems.extend(reported);
                }
            }
        }
        problems.sort_by_key(|problem| problem.line);
        playbooks.push(Checked {
            layer: document.layer,
            file: document.file.clone(),
            digest: document.digest(),
            problems,
        });
    }
    Check {
        ok: playbooks.iter().all(|checked| checked.problems.is_empty()),
        stems: bundle.stems().into_iter().map(str::to_owned).collect(),
        playbooks,
    }
}

/// How a run came to apply a playbook.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum How {
    /// The run's kind selected it: it extends that kind's bundled playbook.
    Selected,
    /// The agent chose it with `playbook use`.
    Chosen,
}

impl How {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Selected => "selected",
            Self::Chosen => "chosen",
        }
    }
}

/// A playbook a run applied, with where it came from and the digest of the
/// bytes it applied.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Record {
    pub layer: Layer,
    pub file: String,
    pub digest: String,
    pub extends: Vec<String>,
    pub how: How,
}

impl Record {
    pub fn of(document: &Document, how: How) -> Self {
        Self {
            layer: document.layer,
            file: document.file.clone(),
            digest: document.digest(),
            extends: parse(&document.text).extends,
            how,
        }
    }

    /// Whether the record's own fields are within what a run keeps.
    pub fn validate(&self) -> Result<(), &'static str> {
        let digest = self.digest.strip_prefix("sha256:").unwrap_or("");
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err("a playbook digest is sha256:HEX");
        }
        if self.file.is_empty()
            || self.file.chars().count() > 256
            || self.file.chars().any(char::is_control)
            || self.extends.len() > 16
            || self.extends.iter().any(|stem| {
                stem.is_empty() || stem.chars().count() > 64 || stem.chars().any(char::is_control)
            })
        {
            return Err(
                "a playbook record names a file of 1 to 256 characters and at most 16 stems",
            );
        }
        Ok(())
    }
}

/// What `haydn playbook list` reports.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ListReport {
    pub schema_version: u32,
    pub policy_tree: String,
    /// The bundled playbooks a project playbook may extend.
    pub stems: Vec<String>,
    pub playbooks: Vec<Listed>,
    /// Sources that could not be read.
    pub diagnostics: Vec<String>,
}

/// What `haydn playbook show` reports: the bundled steps with every
/// applicable change applied.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ShowReport {
    pub schema_version: u32,
    pub policy_tree: String,
    #[serde(flatten)]
    pub composition: Composition,
    /// The numbered list to copy into the task list.
    pub text: String,
    pub diagnostics: Vec<String>,
}

/// What `haydn playbook check` reports.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CheckReport {
    pub schema_version: u32,
    pub policy_tree: String,
    #[serde(flatten)]
    pub check: Check,
    pub diagnostics: Vec<String>,
}

/// What `haydn playbook propose` reports.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ProposeReport {
    pub schema_version: u32,
    /// The file of Haydn's home the change was added to.
    pub path: String,
    pub created: bool,
    /// The list item written.
    pub change: String,
    /// The digest to adopt, when the change replaces a step a gate rests on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_digest: Option<String>,
}

/// Render one change as the list item a project playbook holds.
pub fn render_change(verb: Verb, anchor: &str, text: &str) -> String {
    format!(
        "- **{}** \"{}\" {}",
        verb.as_str(),
        flat(anchor),
        flat(text)
    )
}

#[cfg(test)]
mod tests;
