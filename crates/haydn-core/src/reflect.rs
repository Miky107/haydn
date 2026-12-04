//! Reflect on a run (ADR 0088): candidates read from the store, routed by
//! kind, kept with the agent's verdicts, and turned into writes to Haydn's
//! home only after the user approves each one.
//!
//! Everything here is a pure value or a pure function. The caller reads the
//! store, the notes and the home, and applies the edits this module plans.
//! A candidate names its evidence by pointer (`event:KEY`, `receipt:ID`,
//! `note:ID`, `requirement:ID`, `tree:ID`, `transcript:SESSION`); it never
//! holds a prompt, a reply or file content, because the events it is read
//! from do not.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::Result;
use crate::detect::{CheckResult, CriterionFacts, EntryKind, Event, Observation};
use crate::generated::sha256_hex;
use crate::notes::Correction;

/// What a candidate is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The user corrected something in the run.
    Correction,
    /// A detector spoke (ADR 0070), or its situation is visible in the events.
    DetectorFiring,
    /// A criterion's check failed more than once, with edits in between.
    RepeatedFailure,
    /// A check the run's kind required never ran.
    MissingCheck,
    /// A change that a check refuted was undone.
    RevertedHypothesis,
    /// A decision that was logged and then undone.
    RevertedDecision,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Correction => "correction",
            Self::DetectorFiring => "detector_firing",
            Self::RepeatedFailure => "repeated_failure",
            Self::MissingCheck => "missing_check",
            Self::RevertedHypothesis => "reverted_hypothesis",
            Self::RevertedDecision => "reverted_decision",
        }
    }
}

/// Where an accepted proposal goes. Exactly one per candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Destination {
    /// A check could enforce it: a rule (or a backlog item for one) in
    /// Haydn's home, which the operator adopts into the policy.
    Prevent,
    /// A skill should have fired: a should-trigger query, as a patch of
    /// `evals/triggers.json` for the Haydn maintainer.
    Trigger,
    /// Judgment about how this codebase does things: an anchored change to
    /// the project's playbook in Haydn's home.
    Playbook,
    /// The same lesson in two or more projects: the operator's memory.
    OperatorMemory,
}

impl Destination {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prevent => "prevent",
            Self::Trigger => "trigger",
            Self::Playbook => "playbook",
            Self::OperatorMemory => "operator_memory",
        }
    }

    /// What the destination is, for a person deciding to approve a write.
    pub fn describes(self) -> &'static str {
        match self {
            Self::Prevent => {
                "a pending rule in Haydn's home, which the operator adopts into the policy"
            }
            Self::Trigger => {
                "a patch of evals/triggers.json in Haydn's home, for the Haydn maintainer"
            }
            Self::Playbook => "an anchored change to this project's playbook in Haydn's home",
            Self::OperatorMemory => "the operator's memory in Haydn's home",
        }
    }
}

/// The agent's call on one candidate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Accept,
    Reject,
    Backlog,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Reject => "reject",
            Self::Backlog => "backlog",
        }
    }
}

/// One thing the run suggests learning, with where it came from and where
/// it would go.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub id: String,
    pub kind: Kind,
    /// The detector's name, for a detector firing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detector: Option<String>,
    /// The skill that should have fired, when the candidate names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill: Option<String>,
    pub summary: String,
    /// The paths it is about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    pub evidence: Vec<String>,
    pub destination: Destination,
    /// The text of a correction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lesson: Option<String>,
    /// Found by an agent in a transcript, not read from the store.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unverified: bool,
}

impl Candidate {
    fn new(
        kind: Kind,
        detector: Option<String>,
        summary: String,
        evidence: Vec<String>,
        destination: Destination,
    ) -> Self {
        let id = candidate_id(kind, detector.as_deref(), &evidence);
        Self {
            id,
            kind,
            detector,
            skill: None,
            summary,
            paths: Vec::new(),
            evidence,
            destination,
            lesson: None,
            unverified: false,
        }
    }
}

fn candidate_id(kind: Kind, detector: Option<&str>, evidence: &[String]) -> String {
    let mut text = format!("{}\n{}", kind.as_str(), detector.unwrap_or_default());
    for pointer in evidence {
        text.push('\n');
        text.push_str(pointer);
    }
    format!("rf-{}", &sha256_hex(text.as_bytes())[..8])
}

/// An observation as the store keeps it, with the key that names it.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub key: String,
    /// The event was filed under the run, not only under a session.
    pub run_bound: bool,
    pub event: Event,
}

/// What `extract` reads.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// The run's events, oldest first.
    pub events: Vec<Recorded>,
    /// The corrections the run's notes files hold.
    pub notes: Vec<Correction>,
    /// The run's open criteria and how their checks failed.
    pub criteria: Vec<CriterionFacts>,
    /// What the run's kind left unmet: requirement and reason.
    pub shortfalls: Vec<(String, String)>,
    /// How each finished attempt of the run came out.
    pub results: BTreeMap<String, CheckResult>,
    /// Normalized lessons other projects on this device have kept.
    pub elsewhere: BTreeSet<String>,
}

/// The text of a lesson as it is compared: lowercase, whitespace collapsed,
/// without a final full stop.
///
/// This is the function `task/research-prevent` (`lessons::normalize`) and
/// `task/haydn-home` (`operator::normalize`) both define. It is bridged here
/// until one of them lands; the three are identical.
pub fn normalize(text: &str) -> String {
    let lowered = text.to_lowercase();
    let words: Vec<&str> = lowered.split_whitespace().collect();
    words.join(" ").trim_end_matches('.').to_owned()
}

/// The skill a requirement of a work kind (ADR 0072) is taught by.
fn playbook_of(requirement: &str) -> Option<&'static str> {
    let kind = requirement.strip_prefix("kind:")?;
    match kind.split(':').next()? {
        "bugfix" => Some("bugfix"),
        "feature" => Some("feature"),
        "refactor" => Some("refactor"),
        "perf" => Some("performance"),
        _ => None,
    }
}

/// Where a detector's firing goes, and the skill that should have fired when
/// that is fixed by the detector. Detectors of releases this one does not
/// know are routed to a trigger whose skill the agent names.
pub fn route_detector(name: &str) -> (Destination, Option<&'static str>) {
    match name {
        "attack_the_premise" | "repeated_correction" | "doc_only_repeat" => {
            (Destination::Prevent, None)
        }
        "missing_evaluation" => (Destination::Trigger, Some("evaluate")),
        "unrecorded_choice" => (Destination::Trigger, Some("principle-state-assumptions")),
        "research_first" => (Destination::Trigger, Some("principle-research-first")),
        "edit_without_run" => (Destination::Trigger, Some("build")),
        "stale_report" => (Destination::Trigger, Some("haydn")),
        // A skill cited without loading and a generic delegation do not say
        // which skill: the events never hold the reply or the description.
        _ => (Destination::Trigger, None),
    }
}

fn pointer(record: &Recorded) -> String {
    format!("event:{}", record.key)
}

fn clip(text: &str, limit: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

/// Every candidate the facts hold, in the order they happened by kind:
/// corrections, detector firings, repeated failures, missing checks,
/// reverted hypotheses and reverted decisions. A candidate appears once.
pub fn extract(facts: &Facts) -> Vec<Candidate> {
    let mut found = Vec::new();
    corrections(facts, &mut found);
    firings(facts, &mut found);
    repeated_failures(facts, &mut found);
    missing_checks(facts, &mut found);
    reverts(facts, &mut found);
    let mut seen = BTreeSet::new();
    found.retain(|candidate| seen.insert(candidate.id.clone()));
    found
}

fn corrections(facts: &Facts, found: &mut Vec<Candidate>) {
    for record in &facts.events {
        let Observation::Correction { note, repeats, .. } = &record.event.observation else {
            continue;
        };
        let held = facts.notes.iter().find(|held| &held.id == note);
        let paths = held.map(|held| held.paths.clone()).unwrap_or_default();
        let lesson = held.map(|held| held.text.clone());
        let mut evidence = vec![pointer(record), format!("note:{note}")];
        evidence.extend(repeats.iter().map(|earlier| format!("note:{earlier}")));
        let destination = match &lesson {
            Some(text) if paths.is_empty() && facts.elsewhere.contains(&normalize(text)) => {
                Destination::OperatorMemory
            }
            _ if !paths.is_empty() || !repeats.is_empty() => Destination::Prevent,
            _ => Destination::Playbook,
        };
        let summary = match &lesson {
            Some(text) => format!("the user corrected: {}", clip(text, 300)),
            None => format!("the user wrote correction `{note}`, whose note cannot be read now"),
        };
        let mut candidate = Candidate::new(Kind::Correction, None, summary, evidence, destination);
        candidate.paths = paths;
        candidate.lesson = lesson;
        found.push(candidate);
    }
}

fn firings(facts: &Facts, found: &mut Vec<Candidate>) {
    for record in &facts.events {
        match &record.event.observation {
            Observation::Decision { detector, scope } => {
                let name = serde_json::to_value(detector)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_default();
                let (destination, skill) = route_detector(&name);
                let mut candidate = Candidate::new(
                    Kind::DetectorFiring,
                    Some(name.clone()),
                    format!("detector `{name}` spoke (scope: {})", clip(scope, 120)),
                    vec![pointer(record)],
                    destination,
                );
                candidate.skill = skill.map(str::to_owned);
                found.push(candidate);
            }
            // The generic-delegation detector does not record that it
            // spoke, so the situation is read from the launch itself.
            Observation::Agent { subagent_type, .. }
                if record.run_bound
                    && subagent_type
                        .as_deref()
                        .is_none_or(|kind| matches!(kind.trim(), "" | "general-purpose")) =>
            {
                let name = "generic_delegate";
                let (destination, skill) = route_detector(name);
                let mut candidate = Candidate::new(
                    Kind::DetectorFiring,
                    Some(name.to_owned()),
                    "an agent was delegated work without a Haydn role while a run was open"
                        .to_owned(),
                    vec![pointer(record)],
                    destination,
                );
                candidate.skill = skill.map(str::to_owned);
                found.push(candidate);
            }
            _ => {}
        }
    }
}

fn repeated_failures(facts: &Facts, found: &mut Vec<Candidate>) {
    let edits: Vec<(&Recorded, u32, &Vec<String>)> = facts
        .events
        .iter()
        .filter_map(|record| match &record.event.observation {
            Observation::Edit {
                paths,
                attempts: Some(clock),
                ..
            } => Some((record, *clock, paths)),
            _ => None,
        })
        .collect();
    for criterion in &facts.criteria {
        let mut receipts = BTreeSet::new();
        let mut between = Vec::new();
        for pair in criterion.failed.windows(2) {
            let [first, second] = pair else { continue };
            let inside: Vec<_> = edits
                .iter()
                .filter(|(_, clock, _)| *clock > first.ordinal && *clock <= second.ordinal)
                .collect();
            if inside.is_empty() {
                continue;
            }
            receipts.insert(first.id.clone());
            receipts.insert(second.id.clone());
            between.extend(inside);
        }
        if receipts.is_empty() {
            continue;
        }
        let mut evidence = vec![format!("criterion:{}", criterion.id)];
        evidence.extend(receipts.iter().map(|id| format!("receipt:{id}")));
        let mut paths = BTreeSet::new();
        let mut keys = BTreeSet::new();
        for (record, _, edited) in between {
            if keys.insert(record.key.clone()) {
                evidence.push(pointer(record));
            }
            paths.extend(edited.iter().cloned());
        }
        let mut candidate = Candidate::new(
            Kind::RepeatedFailure,
            None,
            format!(
                "the check for criterion {} failed {} times, with edits between the attempts",
                criterion.id,
                receipts.len()
            ),
            evidence,
            Destination::Prevent,
        );
        candidate.paths = paths.into_iter().collect();
        found.push(candidate);
    }
}

fn missing_checks(facts: &Facts, found: &mut Vec<Candidate>) {
    for (requirement, reason) in &facts.shortfalls {
        let mut candidate = Candidate::new(
            Kind::MissingCheck,
            None,
            format!("the run's kind required `{requirement}` ({reason}), and no check showed it"),
            vec![format!("requirement:{requirement}")],
            Destination::Trigger,
        );
        candidate.skill = playbook_of(requirement).map(str::to_owned);
        found.push(candidate);
    }
}

/// A working tree that comes back: a tree-bearing event at `k` whose tree
/// an earlier event at `j` also had, with a different tree between them.
fn returns(events: &[Recorded]) -> Vec<(usize, usize)> {
    let trees: Vec<(usize, &str)> = events
        .iter()
        .enumerate()
        .filter_map(|(index, record)| record.event.tree.as_deref().map(|tree| (index, tree)))
        .collect();
    let mut spans = Vec::new();
    for (position, (later, tree)) in trees.iter().enumerate() {
        let earlier = trees[..position].iter().rposition(|(_, seen)| seen == tree);
        if let Some(at) = earlier
            && trees[at + 1..position].iter().any(|(_, seen)| seen != tree)
        {
            spans.push((trees[at].0, *later));
        }
    }
    spans
}

fn reverts(facts: &Facts, found: &mut Vec<Candidate>) {
    let events = &facts.events;
    for (from, to) in returns(events) {
        let tree = events[to].event.tree.clone().unwrap_or_default();
        let bounds = [pointer(&events[from]), pointer(&events[to])];
        for record in &events[from + 1..to] {
            if record.event.tree.as_deref() == Some(tree.as_str()) {
                continue;
            }
            let mut evidence = vec![pointer(record)];
            evidence.extend(bounds.clone());
            evidence.push(format!("tree:{tree}"));
            match &record.event.observation {
                Observation::Journal {
                    entry: EntryKind::Decision,
                    text,
                    ..
                } => found.push(Candidate::new(
                    Kind::RevertedDecision,
                    None,
                    format!(
                        "the decision \"{}\" was logged, and the working tree later returned to the one before it",
                        clip(text, 120)
                    ),
                    evidence,
                    Destination::Playbook,
                )),
                Observation::Check { attempt, .. }
                    if matches!(
                        facts.results.get(attempt),
                        Some(CheckResult::Failed | CheckResult::Regression)
                    ) =>
                {
                    evidence.insert(1, format!("receipt:{attempt}"));
                    found.push(Candidate::new(
                        Kind::RevertedHypothesis,
                        None,
                        format!(
                            "a change that failed its check (attempt {attempt}) was undone: the working tree returned to the one before it"
                        ),
                        evidence,
                        Destination::Playbook,
                    ));
                }
                _ => {}
            }
        }
    }
}

// ---------------------------------------------------------------------
// What an agent found in a transcript

/// What `reflect add` takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mined {
    /// The user corrected something.
    Correction,
    /// A skill should have fired and did not.
    Skill,
    /// A check failed again and again on a path.
    Failure,
}

/// A transcript session's id: a short token with no path or space.
pub fn session_problem(session: &str) -> Option<&'static str> {
    let ok = !session.is_empty()
        && session.len() <= 128
        && session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'));
    (!ok).then_some("a transcript session id takes 1 to 128 letters, digits, `-`, `_`, `.` or `:`")
}

/// A candidate an agent mined from a transcript. It is labelled unverified:
/// nothing in the store backs it, and the evidence points at the session.
pub fn mined(
    kind: Mined,
    text: &str,
    source: &str,
    paths: &[String],
    skill: Option<&str>,
    elsewhere: &BTreeSet<String>,
) -> Result<Candidate> {
    let session = source
        .strip_prefix("transcript:")
        .ok_or("--source names a transcript: `transcript:SESSION_ID`")?;
    if let Some(problem) = session_problem(session) {
        return Err(problem.into());
    }
    let text = text.trim();
    if text.is_empty() || text.chars().count() > 500 || text.chars().any(char::is_control) {
        return Err("what the transcript showed takes 1 to 500 printable characters".into());
    }
    let evidence = vec![
        source.to_owned(),
        format!("text:{}", &sha256_hex(text.as_bytes())[..12]),
    ];
    let mut candidate = match kind {
        Mined::Correction => {
            let destination = if paths.is_empty() && elsewhere.contains(&normalize(text)) {
                Destination::OperatorMemory
            } else if paths.is_empty() {
                Destination::Playbook
            } else {
                Destination::Prevent
            };
            let mut candidate = Candidate::new(
                Kind::Correction,
                None,
                format!("the user corrected: {text}"),
                evidence,
                destination,
            );
            candidate.lesson = Some(text.to_owned());
            candidate
        }
        Mined::Skill => {
            let skill = skill.ok_or("a missed skill needs `--skill NAME`")?;
            if let Some(problem) = skill_problem(skill) {
                return Err(problem.into());
            }
            let mut candidate = Candidate::new(
                Kind::DetectorFiring,
                None,
                format!("a skill should have fired: {text}"),
                evidence,
                Destination::Trigger,
            );
            candidate.skill = Some(skill.to_owned());
            candidate
        }
        Mined::Failure => {
            if paths.is_empty() {
                return Err(
                    "a repeated failure names the path it kept failing on: add `--path`".into(),
                );
            }
            Candidate::new(
                Kind::RepeatedFailure,
                None,
                format!("a check kept failing: {text}"),
                evidence,
                Destination::Prevent,
            )
        }
    };
    candidate.paths = paths.to_vec();
    candidate.unverified = true;
    Ok(candidate)
}

/// A skill name: lowercase words joined by hyphens.
pub fn skill_problem(skill: &str) -> Option<&'static str> {
    let ok = !skill.is_empty()
        && skill.len() <= 64
        && skill.starts_with(|c: char| c.is_ascii_lowercase())
        && skill
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    (!ok)
        .then_some("a skill is named by lowercase letters, digits and `-`, as `plugin/skills` does")
}

// ---------------------------------------------------------------------
// Proposals

/// One accepted proposal, parsed from the text the agent wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Proposal {
    /// A should-trigger query for `skill`.
    Trigger { skill: String, query: String },
    /// A rule the operator adopts into the policy, when a check enforces
    /// it; else a backlog item for the check still to be written.
    Rule(RuleProposal),
    /// A change to the project's playbook.
    Playbook { document: String },
    /// The lesson as it recurred; there is no text to write.
    Memory,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuleProposal {
    pub text: String,
    /// `doc`, `test`, `lint`, `type` or `architecture`; with `check`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    /// The verifier that enforces the rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// A commit that shows the mistake, for `check --fault-from` to use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault_from: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TriggerFile {
    #[serde(default)]
    skill: Option<String>,
    query: String,
}

const LEVELS: [&str; 5] = ["doc", "test", "lint", "type", "architecture"];

/// The playbooks a project playbook may extend.
///
/// Bridged from `task/playbooks` (`playbook::BUNDLED`), which owns the list
/// and checks every anchor against the bundled steps.
pub const PLAYBOOKS: [&str; 10] = [
    "bugfix",
    "feature",
    "refactor",
    "investigate",
    "research",
    "shape",
    "ticket",
    "review-change",
    "security",
    "performance",
];

const PROPOSAL_LIMIT: usize = 4096;

fn printable(text: &str, limit: usize) -> bool {
    let text = text.trim();
    !text.is_empty() && text.chars().count() <= limit && !text.chars().any(char::is_control)
}

impl Proposal {
    /// Read `text` as the proposal a candidate's destination takes.
    pub fn parse(candidate: &Candidate, text: &str) -> Result<Self> {
        if text.len() > PROPOSAL_LIMIT {
            return Err("a proposal takes at most 4 KiB".into());
        }
        match candidate.destination {
            Destination::Trigger => {
                let file: TriggerFile =
                    toml::from_str(text).map_err(|error| format!("the trigger proposal: {error}"))?;
                let skill = match (&candidate.skill, file.skill) {
                    (Some(fixed), Some(named)) if *fixed != named => {
                        return Err(format!(
                            "this candidate is about the skill `{fixed}`; the proposal names `{named}`"
                        )
                        .into());
                    }
                    (Some(fixed), _) => fixed.clone(),
                    (None, Some(named)) => named,
                    (None, None) => {
                        return Err(
                            "name the skill that should have fired: `skill = \"NAME\"`".into()
                        );
                    }
                };
                if let Some(problem) = skill_problem(&skill) {
                    return Err(problem.into());
                }
                let query = file.query.trim().to_owned();
                if query.chars().count() < 8 || !printable(&query, 300) {
                    return Err("a trigger query is what a user would say: 8 to 300 printable characters on one line".into());
                }
                Ok(Self::Trigger { skill, query })
            }
            Destination::Prevent => {
                let rule: RuleProposal =
                    toml::from_str(text).map_err(|error| format!("the rule proposal: {error}"))?;
                if !printable(&rule.text, 500) {
                    return Err("a rule's text takes 1 to 500 printable characters".into());
                }
                match (&rule.level, &rule.check) {
                    (Some(level), check) => {
                        if !LEVELS.contains(&level.as_str()) {
                            return Err(format!("a rule's level is one of {}", LEVELS.join(", ")).into());
                        }
                        match (level == "doc", check) {
                            (false, None) => {
                                return Err(format!(
                                    "a rule at level {level} is enforced by a check: add `check = \"VERIFIER\"`, or leave out `level` to keep it in the backlog"
                                )
                                .into());
                            }
                            (true, Some(_)) => {
                                return Err("a rule at level doc has no check".into());
                            }
                            _ => {}
                        }
                    }
                    (None, Some(_)) => return Err("a check needs the rule's `level`".into()),
                    (None, None) => {}
                }
                if let Some(check) = &rule.check
                    && !printable(check, 100)
                {
                    return Err("a check names a verifier of the policy".into());
                }
                if let Some(commit) = &rule.fault_from
                    && !((7..=64).contains(&commit.len())
                        && commit.bytes().all(|byte| byte.is_ascii_hexdigit()))
                {
                    return Err("`fault_from` is a commit: 7 to 64 hex characters".into());
                }
                Ok(Self::Rule(rule))
            }
            Destination::Playbook => {
                if let Some(problem) = playbook_problem(text) {
                    return Err(problem.into());
                }
                Ok(Self::Playbook {
                    document: text.trim_end().to_owned() + "\n",
                })
            }
            Destination::OperatorMemory => {
                Err("the operator's memory keeps the lesson as it recurred; accept it without a proposal".into())
            }
        }
    }
}

/// Why `text` is not a project playbook change, in words that name the fix.
///
/// The shape of `plugin/references/playbooks.md`: frontmatter with `extends`
/// and `when`, then list items that start with a verb and a quoted anchor.
/// Whether the anchor matches one step of the bundled playbook is
/// `haydn playbook check`'s question once `task/playbooks` lands.
pub fn playbook_problem(text: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return Some("a playbook change starts with `---`, then `extends:` and `when:`".to_owned());
    }
    let (mut extends, mut when) = (None, None);
    let mut closed = false;
    for line in lines.by_ref() {
        let line = line.trim();
        if line == "---" {
            closed = true;
            break;
        }
        match line.split_once(':') {
            Some(("extends", value)) => extends = Some(value.trim().to_owned()),
            Some(("when", value)) => when = Some(value.trim().to_owned()),
            _ if line.is_empty() => {}
            _ => {
                return Some(format!(
                    "the frontmatter takes `extends` and `when`, not `{line}`"
                ));
            }
        }
    }
    if !closed {
        return Some("close the frontmatter with `---`".to_owned());
    }
    let Some(extends) = extends.filter(|value| !value.is_empty()) else {
        return Some("`extends:` names the playbooks it changes".to_owned());
    };
    for stem in extends.split(',').map(str::trim) {
        if !PLAYBOOKS.contains(&stem) {
            return Some(format!(
                "`{stem}` is not a bundled playbook: {}",
                PLAYBOOKS.join(", ")
            ));
        }
    }
    if !when.is_some_and(|value| printable(&value, 200)) {
        return Some("`when:` is one sentence naming the requests it serves".to_owned());
    }
    let mut changes = 0;
    for line in lines.map(str::trim).filter(|line| !line.is_empty()) {
        if let Some(problem) = change_problem(line) {
            return Some(problem);
        }
        changes += 1;
    }
    (changes == 0)
        .then(|| "add at least one change: `- **After** \"words of a step\" text`".to_owned())
}

fn change_problem(line: &str) -> Option<String> {
    let form = "each change is `- **After|Before|Replace|In** \"words of the step\" text`";
    let Some(rest) = line.strip_prefix("- **") else {
        return Some(form.to_owned());
    };
    let Some((verb, rest)) = rest.split_once("**") else {
        return Some(form.to_owned());
    };
    if !matches!(verb, "After" | "Before" | "Replace" | "In") {
        return Some(format!("`{verb}` is not After, Before, Replace or In"));
    }
    let Some(rest) = rest.trim_start().strip_prefix('"') else {
        return Some("quote the words of the step the change is anchored to".to_owned());
    };
    let Some((anchor, text)) = rest.split_once('"') else {
        return Some("close the quote around the anchor".to_owned());
    };
    if anchor.trim().is_empty() {
        return Some("the anchor is the step's own words".to_owned());
    }
    if verb != "Replace" && text.trim().is_empty() {
        return Some(format!("`{verb}` needs the text to add"));
    }
    None
}

// ---------------------------------------------------------------------
// The ledger: the agent's verdicts, kept in Haydn's state

/// Where an entry stands.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum State {
    /// Judged; nothing has been written.
    #[default]
    Recorded,
    /// The user approved it and it was written to `at`.
    Applied { at: String },
    /// The user did not approve it.
    Declined,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub candidate: Candidate,
    pub verdict: Verdict,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<String>,
    #[serde(flatten)]
    pub state: State,
}

/// A run's reflection as Haydn keeps it, apart from the home and the repo.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ledger {
    #[serde(default)]
    pub schema_version: u32,
    pub run: String,
    /// Candidates an agent mined from transcripts.
    #[serde(default)]
    pub transcripts: Vec<Candidate>,
    #[serde(default)]
    pub entries: Vec<Entry>,
}

impl Ledger {
    pub fn new(run: &str) -> Self {
        Self {
            schema_version: 1,
            run: run.to_owned(),
            ..Self::default()
        }
    }

    /// Every candidate the run offers: those read from the store, then the
    /// ones mined from transcripts.
    pub fn candidates(&self, extracted: Vec<Candidate>) -> Vec<Candidate> {
        let mut all = extracted;
        for mined in &self.transcripts {
            if !all.iter().any(|known| known.id == mined.id) {
                all.push(mined.clone());
            }
        }
        all
    }

    pub fn add_transcript(&mut self, candidate: Candidate) {
        if !self
            .transcripts
            .iter()
            .any(|known| known.id == candidate.id)
        {
            self.transcripts.push(candidate);
        }
    }

    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.candidate.id == id)
    }

    /// Keep the agent's call on `candidate`. An accepted candidate carries
    /// a proposal its destination can take; the others keep a reason.
    pub fn record(
        &mut self,
        candidate: &Candidate,
        verdict: Verdict,
        reason: &str,
        proposal: Option<&str>,
    ) -> Result<()> {
        if !printable(reason, 500) {
            return Err("a reason takes 1 to 500 printable characters".into());
        }
        if matches!(
            self.entry(&candidate.id),
            Some(Entry {
                state: State::Applied { .. },
                ..
            })
        ) {
            return Err(format!("{} was applied; it cannot be judged again", candidate.id).into());
        }
        let proposal = match (verdict, proposal) {
            (Verdict::Accept, Some(text)) => {
                Proposal::parse(candidate, text)?;
                Some(text.to_owned())
            }
            (Verdict::Accept, None) if candidate.destination == Destination::OperatorMemory => None,
            (Verdict::Accept, None) => {
                return Err(format!(
                    "accepting {} needs `--proposal FILE`: {}",
                    candidate.id,
                    proposal_form(candidate.destination)
                )
                .into());
            }
            (_, Some(_)) => {
                return Err("a proposal is kept only with `--verdict accept`".into());
            }
            (_, None) => None,
        };
        if verdict == Verdict::Accept
            && candidate.destination == Destination::OperatorMemory
            && candidate.lesson.is_none()
        {
            return Err("this lesson's note cannot be read now, so it cannot be promoted".into());
        }
        let entry = Entry {
            candidate: candidate.clone(),
            verdict,
            reason: reason.trim().to_owned(),
            proposal,
            state: State::Recorded,
        };
        match self
            .entries
            .iter_mut()
            .find(|held| held.candidate.id == candidate.id)
        {
            Some(held) => *held = entry,
            None => self.entries.push(entry),
        }
        Ok(())
    }

    /// An accepted entry the user has not yet decided on.
    pub fn pending(&self) -> impl Iterator<Item = &Entry> {
        self.entries
            .iter()
            .filter(|entry| entry.verdict == Verdict::Accept && entry.state == State::Recorded)
    }

    pub fn settle(&mut self, id: &str, state: State) {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.candidate.id == id)
        {
            entry.state = state;
        }
    }
}

/// What a proposal for a destination looks like.
pub fn proposal_form(destination: Destination) -> &'static str {
    match destination {
        Destination::Trigger => {
            "a TOML file: `query = \"what a user would say\"`, and `skill = \"NAME\"` when the candidate names none"
        }
        Destination::Prevent => {
            "a TOML file: `text = \"the rule\"`, and either `level` with `check` (a rule) or neither (a backlog item), and `fault_from = \"COMMIT\"` when a commit shows the mistake"
        }
        Destination::Playbook => {
            "a Markdown file: frontmatter with `extends:` and `when:`, then `- **After** \"words of a step\" text`"
        }
        Destination::OperatorMemory => "none: the lesson crosses as it recurred",
    }
}

// ---------------------------------------------------------------------
// Presenting, then writing

/// What `apply` shows before it asks.
pub fn presentation(ledger: &Ledger) -> String {
    use std::fmt::Write as _;
    let mut out = format!("Reflection on run {}\n", ledger.run);
    fn section<'a>(out: &mut String, title: &str, entries: Vec<&'a Entry>) -> Vec<&'a Entry> {
        let _ = write!(out, "\n## {title}\n");
        if entries.is_empty() {
            out.push_str("\nNone.\n");
        }
        entries
    }
    let accepted = section(
        &mut out,
        "Accepted",
        ledger
            .entries
            .iter()
            .filter(|entry| entry.verdict == Verdict::Accept)
            .collect(),
    );
    for entry in accepted {
        let candidate = &entry.candidate;
        let _ = write!(
            out,
            "\n- {} ({}{}) → {}\n  Problem: {}\n  Proposal: {}\n  Why durable: {}\n",
            candidate.id,
            candidate.kind.as_str(),
            if candidate.unverified {
                ", unverified: from a transcript"
            } else {
                ""
            },
            candidate.destination.describes(),
            candidate.summary,
            entry.proposal.as_deref().map_or_else(
                || "the lesson as it recurred".to_owned(),
                |text| clip(text, 400)
            ),
            entry.reason,
        );
        if let State::Applied { at } = &entry.state {
            let _ = writeln!(out, "  Already written: {at}");
        }
    }
    let rejected = section(
        &mut out,
        "Rejected",
        ledger
            .entries
            .iter()
            .filter(|entry| entry.verdict == Verdict::Reject)
            .collect(),
    );
    for entry in rejected {
        let _ = writeln!(out, "\n- {}: {}", entry.candidate.id, entry.reason);
    }
    let backlog = section(
        &mut out,
        "Backlog",
        ledger
            .entries
            .iter()
            .filter(|entry| entry.verdict == Verdict::Backlog)
            .collect(),
    );
    for entry in backlog {
        let _ = writeln!(
            out,
            "\n- {}: {}\n  {}",
            entry.candidate.id, entry.candidate.summary, entry.reason
        );
    }
    out
}

/// The sentence the user is asked to approve for one entry: one paragraph
/// that names the problem, the proposal and where it is written.
pub fn confirmation(entry: &Entry, target: &str) -> String {
    let candidate = &entry.candidate;
    format!(
        "Reflect: write one accepted proposal to Haydn's home. Candidate {} ({}). Problem: {}. Proposal: {}. Destination: {} at {target}. Nothing is written to the repository or the installed plugin.",
        candidate.id,
        candidate.kind.as_str(),
        clip(&candidate.summary, 300),
        entry.proposal.as_deref().map_or_else(
            || "the lesson as it recurred".to_owned(),
            |text| clip(text, 400)
        ),
        candidate.destination.describes(),
    )
}

/// A file to write: relative to Haydn's home for the project, or to the
/// operator's memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Root {
    Home,
    Operator,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub root: Root,
    pub path: String,
    pub content: String,
}

/// The patch file for a trigger proposal: RFC 6902, against
/// `evals/triggers.json`, which maps each skill to `should` and
/// `should_not` queries.
pub fn trigger_patch(skill: &str, query: &str) -> Result<String> {
    let patch = serde_json::json!([{
        "op": "add",
        "path": format!("/{skill}/should/-"),
        "value": query,
    }]);
    Ok(serde_json::to_string_pretty(&patch)? + "\n")
}

#[derive(Default, Deserialize, Serialize)]
struct RulesFile {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rules: Vec<RuleEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    backlog: Vec<BacklogEntry>,
}

/// A rule as the policy's `[[rules]]` table holds it (ADR 0080).
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RuleEntry {
    text: String,
    level: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    check: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BacklogEntry {
    candidate: String,
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fault_from: Option<String>,
}

/// The pending-rules file with `proposal` added. A rule the file already
/// holds, by normalized text, is replaced, as a restated rule is in the
/// policy table.
pub fn add_rule(
    existing: Option<&str>,
    candidate: &str,
    proposal: &RuleProposal,
) -> Result<String> {
    let mut file: RulesFile = match existing {
        Some(text) => {
            toml::from_str(text).map_err(|error| format!("the pending rules: {error}"))?
        }
        None => RulesFile::default(),
    };
    let same = normalize(&proposal.text);
    file.rules.retain(|held| normalize(&held.text) != same);
    file.backlog.retain(|held| held.candidate != candidate);
    match (&proposal.level, &proposal.check) {
        (Some(level), check) => file.rules.push(RuleEntry {
            text: proposal.text.trim().to_owned(),
            level: level.clone(),
            check: check.clone(),
        }),
        _ => file.backlog.push(BacklogEntry {
            candidate: candidate.to_owned(),
            text: proposal.text.trim().to_owned(),
            fault_from: proposal.fault_from.clone(),
        }),
    }
    let header = "# Rules proposed by `haydn reflect`. Copy a [[rules]] entry into the project's policy and adopt it\n# with `revise-policy`; a [[backlog]] entry waits for a check, to be qualified with `haydn check --fault-from`.\n\n";
    Ok(header.to_owned() + &toml::to_string(&file)?)
}

/// The id the operator's memory gives a lesson: a digest of its normalized
/// text.
pub fn lesson_id(text: &str) -> String {
    sha256_hex(normalize(text).as_bytes())[..32].to_owned()
}

/// The lessons one project's home keeps from its reflections: what
/// promotion counts across projects.
///
/// Bridged from `task/haydn-home`, whose promotion reads a project's notes;
/// until it lands the project keeps this file in its home.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Sightings {
    pub name: String,
    pub key: String,
    #[serde(default)]
    pub lesson: Vec<Seen>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Seen {
    pub id: String,
    pub text: String,
}

impl Sightings {
    pub fn parse(text: &str) -> Result<Self> {
        toml::from_str(text).map_err(|error| format!("the lessons file: {error}").into())
    }

    /// With `text` added, once.
    pub fn with(mut self, text: &str) -> Self {
        let id = lesson_id(text);
        if !self.lesson.iter().any(|seen| seen.id == id) {
            self.lesson.push(Seen {
                id,
                text: text.trim().to_owned(),
            });
        }
        self
    }

    pub fn render(&self) -> Result<String> {
        Ok(toml::to_string(self)?)
    }

    /// Whether the key identifies a project, not a path.
    pub fn countable(&self) -> bool {
        !self.key.starts_with("dir-")
    }
}

#[derive(Default, Deserialize, Serialize)]
struct LessonsFile {
    #[serde(default)]
    lesson: Vec<OperatorLesson>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OperatorLesson {
    id: String,
    text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    applies_when: Vec<String>,
}

#[derive(Default, Deserialize, Serialize)]
struct CountersFile {
    #[serde(default)]
    counter: Vec<OperatorCounter>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OperatorCounter {
    kind: String,
    id: String,
    keys: Vec<String>,
}

/// Why a lesson stays in the projects that met it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub id: String,
    pub reason: &'static str,
}

/// What promoting did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Promotion {
    pub lessons: String,
    pub counters: String,
    pub promoted: Vec<String>,
    pub refused: Vec<Refused>,
}

/// Why `text` may not leave the projects that met it, if it may not.
///
/// Conservative, because this bridge cannot read a project's tracked files,
/// which is how `task/haydn-home` tells a path from a word: any token with a
/// `/`, a file-like token, a URL, a remote address, or a repository's name
/// keeps the lesson where it is.
pub fn refusal(text: &str, names: &[String]) -> Option<&'static str> {
    let lowered = text.to_lowercase();
    if text.contains("://") {
        return Some("it holds a URL");
    }
    if names
        .iter()
        .any(|name| name.chars().count() >= 3 && lowered.contains(&name.to_lowercase()))
    {
        return Some("it holds a repository's name");
    }
    let tokens = text
        .split(|c: char| c.is_whitespace() || "`'\"()[]{}<>,;".contains(c))
        .map(|token| token.trim_end_matches(['.', ':', '!', '?']))
        .filter(|token| !token.is_empty());
    for token in tokens {
        if token
            .split_once('@')
            .is_some_and(|(user, rest)| !user.is_empty() && rest.contains(':'))
        {
            return Some("it holds a remote address");
        }
        let file_like = token.contains('/')
            || token.contains('\\')
            || token
                .find('.')
                .is_some_and(|dot| dot > 0 && dot + 1 < token.len());
        if file_like {
            return Some("it holds something that may name a path");
        }
    }
    None
}

/// Promote every lesson that two or more projects met into the operator's
/// memory. A project whose key is a directory does not count. `lessons` and
/// `counters` are the memory's files as they are now.
pub fn promote(
    projects: &[Sightings],
    lessons: Option<&str>,
    counters: Option<&str>,
) -> Result<Promotion> {
    let mut memory: LessonsFile = match lessons {
        Some(text) => toml::from_str(text).map_err(|error| format!("lessons.toml: {error}"))?,
        None => LessonsFile::default(),
    };
    let mut counts: CountersFile = match counters {
        Some(text) => toml::from_str(text).map_err(|error| format!("counters.toml: {error}"))?,
        None => CountersFile::default(),
    };
    let mut met: BTreeMap<String, (String, BTreeSet<String>)> = BTreeMap::new();
    for project in projects.iter().filter(|project| project.countable()) {
        for seen in &project.lesson {
            let entry = met
                .entry(seen.id.clone())
                .or_insert_with(|| (seen.text.clone(), BTreeSet::new()));
            entry.1.insert(project.key.clone());
        }
    }
    let names: Vec<String> = projects
        .iter()
        .map(|project| project.name.clone())
        .collect();
    let (mut promoted, mut refused) = (Vec::new(), Vec::new());
    for (id, (text, keys)) in met {
        if keys.len() < 2 {
            continue;
        }
        if let Some(reason) = refusal(&text, &names) {
            refused.push(Refused { id, reason });
            continue;
        }
        if !memory.lesson.iter().any(|held| held.id == id) {
            memory.lesson.push(OperatorLesson {
                id: id.clone(),
                text,
                applies_when: Vec::new(),
            });
        }
        match counts
            .counter
            .iter_mut()
            .find(|held| held.kind == "lesson" && held.id == id)
        {
            Some(held) => {
                let mut union: BTreeSet<String> = held.keys.iter().cloned().collect();
                union.extend(keys);
                held.keys = union.into_iter().collect();
            }
            None => counts.counter.push(OperatorCounter {
                kind: "lesson".to_owned(),
                id: id.clone(),
                keys: keys.into_iter().collect(),
            }),
        }
        promoted.push(id);
    }
    Ok(Promotion {
        lessons: toml::to_string(&memory)?,
        counters: toml::to_string(&counts)?,
        promoted,
        refused,
    })
}

#[cfg(test)]
mod tests;
