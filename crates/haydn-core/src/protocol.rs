//! The review protocol (ADR 0098): what keeps an independent review from
//! being paraphrased, trimmed, downgraded or looped forever, as pure
//! functions over recorded facts. The coordinator gathers the facts (the
//! trees' text, the session's events, the run's reviews) and this module
//! decides; it reads no clock, file or process (ADR 0052).

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// One place for every threshold the protocol uses.
pub mod policy {
    /// A review stops after this many rounds, and a blocker that persists
    /// after a fix attempt stops it sooner.
    pub const MAX_ROUNDS: u32 = 3;
    /// Rounds past the cap exist only when the operator continues; there
    /// are never more than this.
    pub const LAST_ROUND: u32 = 5;
    /// The first round a fresh implementer on a stronger model should fix.
    pub const STRONGER_FROM_ROUND: u32 = 4;
    /// A delegation prompt this much made of earlier session text is a pasted history.
    pub const HISTORY_SHARE_PERCENT: usize = 50;
    /// Shorter prompts are never measured: a short prompt cannot paste a history.
    pub const HISTORY_MIN_WORDS: usize = 200;
    /// Words in a run that must match earlier text to count as repeated.
    pub const SHINGLE_WORDS: usize = 8;
}

// -- The brief: held by a hash ------------------------------------------------

/// The hash a packet carries, as it must appear in the reviewer's prompt.
pub fn packet_hash(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

/// The packet hashes a prompt names: every `sha256:` followed by 64 hex digits.
pub fn hashes_in(prompt: &str) -> Vec<String> {
    const MARK: &str = "sha256:";
    let mut found = Vec::new();
    let mut rest = prompt;
    while let Some(at) = rest.find(MARK) {
        let digits = &rest[at + MARK.len()..];
        let hex: String = digits
            .chars()
            .take_while(char::is_ascii_hexdigit)
            .take(64)
            .collect();
        if hex.len() == 64 {
            let hash = format!("{MARK}{}", hex.to_lowercase());
            if !found.contains(&hash) {
                found.push(hash);
            }
        }
        rest = digits;
    }
    found
}

// -- Findings: exact, with a severity, blocking only by effect -----------------

/// How serious the reviewer judged a finding. Ordered: a later variant is worse.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Nit,
    Minor,
    Major,
    Blocker,
}

/// What a finding shows happening, which is what lets it block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EffectKind {
    /// A check that fails on the candidate.
    FailingCheck,
    /// Behavior shown broken on the candidate.
    BrokenBehavior,
    /// Data that is lost.
    DataLoss,
}

/// A demonstrable effect and the evidence for it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Effect {
    pub kind: EffectKind,
    /// The command, output or observation on the candidate that shows it.
    #[schemars(length(min = 1, max = 2000))]
    pub evidence: String,
}

/// Whether a finding holds delivery. Only a demonstrable effect blocks. A
/// finding that names neither a severity nor an effect predates the
/// protocol and keeps blocking, as it always did.
pub fn blocks(severity: Option<Severity>, effect: Option<&Effect>) -> bool {
    match (severity, effect) {
        (None, None) => true,
        (_, Some(effect)) => !effect.evidence.trim().is_empty(),
        (Some(_), None) => false,
    }
}

// -- Rounds: per-finding status, the fix rule, the cap -------------------------

/// What a re-review found of an earlier finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Resolved,
    Persists,
    Unverified,
}

/// A fix counts only if the text it claims to add is on the current
/// candidate and was not on the previous round's.
pub fn fix_holds(before: Option<&str>, now: Option<&str>, added: &str) -> bool {
    let added = added.trim();
    !added.is_empty()
        && now.is_some_and(|text| text.contains(added))
        && !before.is_some_and(|text| text.contains(added))
}

/// The status a round records for a carried finding: a claimed fix that does
/// not hold stays `persists`.
pub fn effective(claimed: Status, holds: bool) -> Status {
    match claimed {
        Status::Resolved if !holds => Status::Persists,
        other => other,
    }
}

/// A finding as a ledger tracks it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tracked {
    pub id: String,
    pub severity: Option<Severity>,
    pub blocks: bool,
}

/// What one round carried: the previous findings, marked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Carry {
    pub finding: String,
    pub status: Status,
    /// The severity the round now gives it, when it restated one.
    pub severity: Option<Severity>,
}

/// One review round as the ledger reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Round {
    pub found: Vec<Tracked>,
    pub carried: Vec<Carry>,
}

/// Where a finding stands after the rounds so far.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    pub id: String,
    pub status: Status,
    pub blocks: bool,
    /// The severity it was first recorded with.
    pub first: Option<Severity>,
    /// The severity it has now.
    pub now: Option<Severity>,
    /// A later round did not mention it.
    pub dropped: bool,
    pub persisted_rounds: u32,
}

/// Fold the rounds, oldest first, into each finding's standing. A finding
/// new in a round is `unverified` until a later round marks it.
pub fn fold(rounds: &[Round]) -> Vec<Standing> {
    let mut standings: Vec<Standing> = Vec::new();
    for round in rounds {
        let carried: BTreeSet<&str> = round.carried.iter().map(|c| c.finding.as_str()).collect();
        for standing in &mut standings {
            if !carried.contains(standing.id.as_str()) && standing.status != Status::Resolved {
                standing.dropped = true;
            }
        }
        for carry in &round.carried {
            let Some(standing) = standings.iter_mut().find(|s| s.id == carry.finding) else {
                continue;
            };
            standing.dropped = false;
            standing.status = carry.status;
            if carry.status == Status::Persists {
                standing.persisted_rounds += 1;
            }
            if carry.severity.is_some() {
                standing.now = carry.severity;
            }
        }
        for found in &round.found {
            standings.push(Standing {
                id: found.id.clone(),
                status: Status::Unverified,
                blocks: found.blocks,
                first: found.severity,
                now: found.severity,
                dropped: false,
                persisted_rounds: 0,
            });
        }
    }
    standings
}

/// Why a finding is lost to the run without a decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Loss {
    Dropped,
    Downgraded { from: Severity, to: Severity },
}

/// The findings that disappeared or lost severity, and have no decision
/// naming them. `decided` holds the finding ids the journal's decisions name.
pub fn losses(standings: &[Standing], decided: &BTreeSet<String>) -> Vec<(String, Loss)> {
    standings
        .iter()
        .filter(|standing| !decided.contains(&standing.id))
        .filter_map(|standing| {
            if standing.dropped {
                return Some((standing.id.clone(), Loss::Dropped));
            }
            match (standing.first, standing.now) {
                (Some(from), Some(to)) if to < from => {
                    Some((standing.id.clone(), Loss::Downgraded { from, to }))
                }
                _ => None,
            }
        })
        .collect()
}

/// The ids of findings or items a journal's decisions name: any token of a
/// decision's text or reason that matches one of `known`.
pub fn named<'a>(texts: impl IntoIterator<Item = &'a str>, known: &[String]) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for text in texts {
        for id in known {
            let mut rest = text;
            while let Some(at) = rest.find(id.as_str()) {
                let after = &rest[at + id.len()..];
                let before = &rest[..at];
                let edge = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '.'));
                if edge(before.chars().next_back()) && edge(after.chars().next()) {
                    found.insert(id.clone());
                    break;
                }
                rest = after;
            }
        }
    }
    found
}

/// What a round tells the loop to do next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// Nothing blocks: deliver, or report the notes.
    Done,
    /// Blocking findings remain and another round may fix them.
    Fix,
    /// The loop stops here and the user decides.
    Escalate { findings: Vec<String> },
}

/// Decide the next step after round `round`. A blocker that persists after
/// a fix attempt converges the review; so does reaching the cap with any
/// blocker left. Notes never start a round.
pub fn next_step(round: u32, standings: &[Standing]) -> Next {
    let open: Vec<&Standing> = standings
        .iter()
        .filter(|s| s.blocks && s.status != Status::Resolved)
        .collect();
    if open.is_empty() {
        return Next::Done;
    }
    let persisting: Vec<String> = open
        .iter()
        .filter(|s| s.persisted_rounds > 0)
        .map(|s| s.id.clone())
        .collect();
    if !persisting.is_empty() {
        return Next::Escalate {
            findings: persisting,
        };
    }
    if round >= policy::MAX_ROUNDS {
        return Next::Escalate {
            findings: open.iter().map(|s| s.id.clone()).collect(),
        };
    }
    Next::Fix
}

/// What the next round's fix should be done with, and why. Haydn suggests;
/// it never refuses a round for it.
pub fn tier_advice(round: u32) -> Option<String> {
    (policy::STRONGER_FROM_ROUND..=policy::LAST_ROUND)
        .contains(&round)
        .then(|| {
            format!(
                "round {round}: fix it with a fresh implementer on a stronger model than rounds 1 to {}",
                policy::STRONGER_FROM_ROUND - 1
            )
        })
}

/// A round past the cap on a model an earlier round already used, in words,
/// or `None` when it did not repeat one or a model was not reported.
pub fn same_model(round: u32, models: &BTreeMap<u32, Vec<String>>) -> Option<String> {
    if round < policy::STRONGER_FROM_ROUND {
        return None;
    }
    let now = models.get(&round)?;
    let earlier: BTreeSet<&String> = models
        .iter()
        .filter(|(past, _)| **past < round)
        .flat_map(|(_, held)| held)
        .collect();
    let repeated: Vec<&str> = now
        .iter()
        .filter(|model| earlier.contains(model))
        .map(String::as_str)
        .collect();
    (!repeated.is_empty()).then(|| {
        format!(
            "round {round} used {} again, the model of an earlier round; a stronger model was suggested",
            repeated.join(", ")
        )
    })
}

// -- Cannot verify: a third state that holds delivery until resolved ----------

/// How an item the reviewer could not verify was resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// A check the run recorded passing on the candidate.
    Verified,
    /// Ruled out of this review's scope.
    OutOfScope,
    /// Accepted by the operator.
    Accepted,
}

/// How a decision's text resolves an item: its first words say how.
pub fn resolution_of(text: &str) -> Option<Resolution> {
    let lowered = text.to_lowercase();
    if lowered.contains("verified") {
        Some(Resolution::Verified)
    } else if lowered.contains("out of scope") || lowered.contains("out-of-scope") {
        Some(Resolution::OutOfScope)
    } else if lowered.contains("accepted") {
        Some(Resolution::Accepted)
    } else {
        None
    }
}

/// One journal decision, as resolutions read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub text: String,
    pub because: String,
    /// Whether the latest finished check Haydn attached to it passed.
    pub check_passed: bool,
}

/// One human ruling, as acceptance reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ruling {
    /// The question the user answered, when the host reported it.
    pub asked: String,
}

/// The items still open: no decision resolves them. `verified` needs the
/// check attached to the decision to have passed; `accepted` needs a ruling
/// of the user that answered a question naming the item.
pub fn unresolved(items: &[String], decisions: &[Decision], rulings: &[Ruling]) -> Vec<String> {
    items
        .iter()
        .filter(|item| {
            let ids = std::slice::from_ref(*item);
            let resolved_by_decision = decisions.iter().any(|decision| {
                let text = format!("{} {}", decision.text, decision.because);
                if named([text.as_str()], ids).is_empty() {
                    return false;
                }
                match resolution_of(&decision.text) {
                    Some(Resolution::Verified) => decision.check_passed,
                    Some(Resolution::OutOfScope) => !decision.because.trim().is_empty(),
                    _ => false,
                }
            });
            let accepted = rulings
                .iter()
                .any(|ruling| !named([ruling.asked.as_str()], ids).is_empty());
            !(resolved_by_decision || accepted)
        })
        .cloned()
        .collect()
}

// -- The delegation prompt lint ------------------------------------------------

/// Phrases that prejudge a review: the brief decides what the reviewer may
/// conclude. One table; each is matched case-insensitively.
pub const PREJUDGING: &[&str] = &[
    "don't flag",
    "do not flag",
    "dont flag",
    "at most minor",
    "no more than minor",
    "no need to check",
    "no need to verify",
    "no need to review",
    "don't report",
    "do not report",
    "ignore any issue",
    "ignore issues",
    "skip the review of",
    "treat it as correct",
    "already verified",
    "is already approved",
    "should be fine",
    "only report critical",
    "only report blocking",
    "keep it lenient",
];

/// The prejudging phrases a prompt contains.
pub fn prejudges(prompt: &str) -> Vec<&'static str> {
    let lowered = prompt.to_lowercase().replace('\u{2019}', "'");
    PREJUDGING
        .iter()
        .copied()
        .filter(|phrase| lowered.contains(phrase))
        .collect()
}

fn words(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut word = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && matches!(chars.peek(), Some('n' | 't' | 'r' | '"' | '\\')) {
            chars.next();
            if !word.is_empty() {
                found.push(std::mem::take(&mut word).to_lowercase());
            }
        } else if c.is_alphanumeric() {
            word.push(c);
        } else if !word.is_empty() {
            found.push(std::mem::take(&mut word).to_lowercase());
        }
    }
    if !word.is_empty() {
        found.push(word.to_lowercase());
    }
    found
}

/// The share, in percent, of a prompt's words that sit in a run of
/// [`policy::SHINGLE_WORDS`] words also found in `earlier`.
pub fn history_share(prompt: &str, earlier: &str) -> usize {
    let prompt = words(prompt);
    let n = policy::SHINGLE_WORDS;
    if prompt.len() < n {
        return 0;
    }
    let earlier = words(earlier);
    let known: BTreeSet<&[String]> = earlier.windows(n).collect();
    let mut covered = vec![false; prompt.len()];
    for (at, window) in prompt.windows(n).enumerate() {
        if known.contains(window) {
            covered[at..at + n].iter_mut().for_each(|c| *c = true);
        }
    }
    covered.iter().filter(|c| **c).count() * 100 / prompt.len()
}

/// The warnings a delegation prompt earns. `earlier` is the session's
/// earlier text, read only when the prompt is long enough to be a history.
pub fn lint(
    model: Option<&str>,
    prompt: &str,
    earlier: &mut dyn FnMut() -> Option<String>,
) -> Vec<String> {
    let mut warnings = Vec::new();
    if model.is_none_or(|model| model.trim().is_empty()) {
        warnings.push(
            "it names no model, so the agent inherits this session's, usually the most expensive; set `model`"
                .to_owned(),
        );
    }
    let phrases = prejudges(prompt);
    if !phrases.is_empty() {
        warnings.push(format!(
            "the prompt prejudges the review ({}); pass the packet verbatim and let the reviewer conclude",
            phrases
                .iter()
                .map(|phrase| format!("\"{phrase}\""))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if words(prompt).len() >= policy::HISTORY_MIN_WORDS
        && let Some(earlier) = earlier()
    {
        let share = history_share(prompt, &earlier);
        if share >= policy::HISTORY_SHARE_PERCENT {
            warnings.push(format!(
                "{share}% of the prompt repeats earlier session text; give the agent the task and its packet, not the history"
            ));
        }
    }
    warnings
}

// -- Reviewer qualification by seeded defects ------------------------------------

/// What a qualification is keyed by: it is renewed when any part changes.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct QualificationKey {
    /// The reviewer role, as the delegation names it (the part after `:`).
    pub role: String,
    pub model: String,
    /// The digest of the role file and its skills.
    pub role_digest: String,
}

impl QualificationKey {
    pub fn new(role: &str, model: &str, role_digest: &str) -> Self {
        Self {
            role: role.rsplit(':').next().unwrap_or(role).to_owned(),
            model: model.to_owned(),
            role_digest: role_digest.to_owned(),
        }
    }
}

/// The digest of a role's files, whatever order they came in.
pub fn role_digest(files: &[(String, Vec<u8>)]) -> String {
    let mut sorted: Vec<&(String, Vec<u8>)> = files.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hasher = Sha256::new();
    for (name, bytes) in sorted {
        hasher.update(Sha256::digest(name.as_bytes()));
        hasher.update(Sha256::digest(bytes));
    }
    format!("sha256:{:x}", hasher.finalize())
}

/// Where a reviewer stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Qualified {
    /// It found the seeded defect under this very key.
    Yes,
    /// It was run on the seeded defect and missed it.
    Missed,
    /// No qualification for this key: the role, model or files may have changed.
    Never,
}

/// One qualification as recorded: the key and whether the defect was found.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Qualification {
    pub key: QualificationKey,
    pub fixture: String,
    /// Whether the reviewer's findings located the seeded defect.
    pub found: bool,
    pub at_ms: u64,
}

/// A reviewer's standing: its latest qualification under exactly this key.
pub fn standing(records: &[Qualification], key: &QualificationKey) -> Qualified {
    match records.iter().rev().find(|record| &record.key == key) {
        Some(record) if record.found => Qualified::Yes,
        Some(_) => Qualified::Missed,
        None => Qualified::Never,
    }
}

/// Whether a finding's range lands on the seeded defect's.
pub fn lands_on(path: &str, start: u32, end: u32, defect: (&str, u32, u32)) -> bool {
    path == defect.0 && start <= defect.2 && end >= defect.1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracked(id: &str, severity: Option<Severity>, blocks: bool) -> Tracked {
        Tracked {
            id: id.to_owned(),
            severity,
            blocks,
        }
    }

    fn carry(id: &str, status: Status, severity: Option<Severity>) -> Carry {
        Carry {
            finding: id.to_owned(),
            status,
            severity,
        }
    }

    fn effect(evidence: &str) -> Effect {
        Effect {
            kind: EffectKind::FailingCheck,
            evidence: evidence.to_owned(),
        }
    }

    #[test]
    fn the_packet_hash_matches_only_a_verbatim_prompt() {
        let hash = packet_hash(b"{\"packet\":1}");
        assert!(hash.starts_with("sha256:") && hash.len() == 7 + 64);
        let verbatim = format!("Review this.\nhaydn-packet {hash}\n{{\"packet\":1}}");
        assert_eq!(hashes_in(&verbatim), vec![hash.clone()]);
        // A paraphrase keeps the words and loses the hash.
        assert!(hashes_in("Review the packet: the candidate changes one file.").is_empty());
        // A hash with a digit changed is another hash.
        let altered = hash.replace(&hash[7..8], if &hash[7..8] == "0" { "1" } else { "0" });
        assert!(!hashes_in(&altered).contains(&hash));
        // A truncated hash is no hash.
        assert!(hashes_in(&format!("sha256:{}", &hash[7..40])).is_empty());
    }

    #[test]
    fn a_hash_is_found_once_however_often_it_is_named() {
        let hash = packet_hash(b"x");
        assert_eq!(hashes_in(&format!("{hash} and again {hash}")).len(), 1);
    }

    #[test]
    fn only_a_demonstrable_effect_blocks() {
        assert!(blocks(Some(Severity::Blocker), Some(&effect("exit 1"))));
        assert!(blocks(Some(Severity::Nit), Some(&effect("exit 1"))));
        assert!(!blocks(Some(Severity::Blocker), None));
        assert!(!blocks(Some(Severity::Major), None));
        assert!(!blocks(Some(Severity::Minor), Some(&effect("  "))));
        // A finding from before the protocol names neither and keeps blocking.
        assert!(blocks(None, None));
    }

    #[test]
    fn a_fix_holds_only_when_the_text_is_now_present_and_was_absent() {
        assert!(fix_holds(Some("a\n"), Some("a\nguard()\n"), "guard()"));
        assert!(!fix_holds(Some("a\n"), Some("a\n"), "guard()"));
        assert!(!fix_holds(Some("guard()\n"), Some("guard()\n"), "guard()"));
        assert!(!fix_holds(None, None, "guard()"));
        assert!(!fix_holds(Some("a"), Some("guard()"), "  "));
        assert!(fix_holds(None, Some("guard()"), "guard()"));
    }

    #[test]
    fn a_claimed_fix_that_does_not_hold_persists() {
        assert_eq!(effective(Status::Resolved, false), Status::Persists);
        assert_eq!(effective(Status::Resolved, true), Status::Resolved);
        assert_eq!(effective(Status::Unverified, false), Status::Unverified);
        assert_eq!(effective(Status::Persists, true), Status::Persists);
    }

    #[test]
    fn a_dropped_finding_is_lost_unless_a_decision_names_it() {
        let rounds = [
            Round {
                found: vec![tracked("e1.1", Some(Severity::Major), true)],
                carried: vec![],
            },
            Round {
                found: vec![],
                carried: vec![],
            },
        ];
        let standings = fold(&rounds);
        assert_eq!(
            losses(&standings, &BTreeSet::new()),
            vec![("e1.1".to_owned(), Loss::Dropped)]
        );
        assert!(losses(&standings, &BTreeSet::from(["e1.1".to_owned()])).is_empty());
    }

    #[test]
    fn a_lowered_severity_is_lost_unless_a_decision_names_it() {
        let rounds = [
            Round {
                found: vec![tracked("e1.1", Some(Severity::Blocker), true)],
                carried: vec![],
            },
            Round {
                found: vec![],
                carried: vec![carry("e1.1", Status::Persists, Some(Severity::Minor))],
            },
        ];
        let standings = fold(&rounds);
        assert_eq!(
            losses(&standings, &BTreeSet::new()),
            vec![(
                "e1.1".to_owned(),
                Loss::Downgraded {
                    from: Severity::Blocker,
                    to: Severity::Minor
                }
            )]
        );
        assert!(losses(&standings, &BTreeSet::from(["e1.1".to_owned()])).is_empty());
    }

    #[test]
    fn a_resolved_finding_is_not_dropped_and_a_kept_severity_is_not_lowered() {
        let rounds = [
            Round {
                found: vec![
                    tracked("e1.1", Some(Severity::Major), true),
                    tracked("e1.2", Some(Severity::Minor), false),
                ],
                carried: vec![],
            },
            Round {
                found: vec![],
                carried: vec![
                    carry("e1.1", Status::Resolved, None),
                    carry("e1.2", Status::Persists, Some(Severity::Minor)),
                ],
            },
            Round {
                found: vec![],
                carried: vec![carry("e1.2", Status::Persists, None)],
            },
        ];
        assert!(losses(&fold(&rounds), &BTreeSet::new()).is_empty());
    }

    #[test]
    fn decisions_name_a_finding_by_whole_id_only() {
        let known = vec!["e1.1".to_owned(), "e1.12".to_owned()];
        let found = named(["downgrade e1.12: the plan said so"], &known);
        assert_eq!(found, BTreeSet::from(["e1.12".to_owned()]));
        assert!(named(["nothing here"], &known).is_empty());
        assert_eq!(
            named(["(e1.1)"], &known),
            BTreeSet::from(["e1.1".to_owned()])
        );
    }

    #[test]
    fn the_plan_required_it_is_only_text() {
        // A decision is whatever text names the finding; the tool never
        // downgrades on a reason by itself.
        let rounds = [
            Round {
                found: vec![tracked("e1.1", Some(Severity::Blocker), true)],
                carried: vec![],
            },
            Round {
                found: vec![],
                carried: vec![carry("e1.1", Status::Persists, Some(Severity::Nit))],
            },
        ];
        assert_eq!(losses(&fold(&rounds), &BTreeSet::new()).len(), 1);
    }

    #[test]
    fn rounds_stop_at_the_cap_and_a_persisting_blocker_converges() {
        let found = |blocks| Round {
            found: vec![tracked("e1.1", Some(Severity::Blocker), blocks)],
            carried: vec![],
        };
        // Round 1 with a blocker: fix it.
        assert_eq!(next_step(1, &fold(&[found(true)])), Next::Fix);
        // A note never starts a round.
        assert_eq!(next_step(1, &fold(&[found(false)])), Next::Done);
        // The blocker persists after a fix attempt: stop and escalate.
        let persists = Round {
            found: vec![],
            carried: vec![carry("e1.1", Status::Persists, None)],
        };
        assert_eq!(
            next_step(2, &fold(&[found(true), persists.clone()])),
            Next::Escalate {
                findings: vec!["e1.1".to_owned()]
            }
        );
        // A different blocker at every round still stops at the cap.
        let rounds = [
            found(true),
            Round {
                found: vec![tracked("e2.1", Some(Severity::Blocker), true)],
                carried: vec![carry("e1.1", Status::Resolved, None)],
            },
            Round {
                found: vec![tracked("e3.1", Some(Severity::Blocker), true)],
                carried: vec![
                    carry("e1.1", Status::Resolved, None),
                    carry("e2.1", Status::Resolved, None),
                ],
            },
        ];
        assert_eq!(
            next_step(3, &fold(&rounds)),
            Next::Escalate {
                findings: vec!["e3.1".to_owned()]
            }
        );
        assert_eq!(next_step(2, &fold(&rounds[..2])), Next::Fix);
    }

    #[test]
    fn a_stronger_fresh_implementer_is_suggested_from_round_four() {
        assert!(tier_advice(3).is_none());
        assert!(tier_advice(4).unwrap().contains("round 4"));
        assert!(tier_advice(5).unwrap().contains("stronger model"));
        assert!(tier_advice(6).is_none());
    }

    #[test]
    fn a_late_round_on_the_same_model_is_reported_not_refused() {
        let models = BTreeMap::from([
            (1, vec!["sonnet".to_owned()]),
            (2, vec!["sonnet".to_owned()]),
            (4, vec!["sonnet".to_owned()]),
        ]);
        assert!(same_model(4, &models).unwrap().contains("sonnet"));
        assert!(same_model(2, &models).is_none());
        let stronger =
            BTreeMap::from([(1, vec!["sonnet".to_owned()]), (4, vec!["opus".to_owned()])]);
        assert!(same_model(4, &stronger).is_none());
        // A round that reported no model says nothing.
        assert!(same_model(4, &BTreeMap::from([(1, vec!["sonnet".to_owned()])])).is_none());
    }

    #[test]
    fn a_cannot_verify_item_stays_open_until_it_is_resolved() {
        let items = vec!["e1.cv1".to_owned(), "e1.cv2".to_owned()];
        assert_eq!(unresolved(&items, &[], &[]), items);
        let verified = Decision {
            text: "e1.cv1 verified by the migration check".to_owned(),
            because: "the check covers it".to_owned(),
            check_passed: true,
        };
        assert_eq!(
            unresolved(&items, std::slice::from_ref(&verified), &[]),
            vec!["e1.cv2".to_owned()]
        );
        // A verification whose check did not pass resolves nothing.
        let failed = Decision {
            check_passed: false,
            ..verified
        };
        assert_eq!(unresolved(&items, &[failed], &[]).len(), 2);
        let scoped = Decision {
            text: "e1.cv2 out of scope".to_owned(),
            because: "the packet scope excludes the consumer".to_owned(),
            check_passed: false,
        };
        assert_eq!(
            unresolved(&items, &[scoped], &[]),
            vec!["e1.cv1".to_owned()]
        );
        // Accepted needs the user's own answer to a question naming the item.
        let accepted = Decision {
            text: "e1.cv1 accepted".to_owned(),
            because: "ok".to_owned(),
            check_passed: false,
        };
        assert_eq!(unresolved(&items, &[accepted], &[]).len(), 2);
        let ruling = Ruling {
            asked: "Accept e1.cv1 as unverified?".to_owned(),
        };
        assert_eq!(
            unresolved(&items, &[], &[ruling]),
            vec!["e1.cv2".to_owned()]
        );
    }

    #[test]
    fn the_lint_phrases_are_found_in_any_case_and_with_a_curly_apostrophe() {
        assert_eq!(prejudges("Don’t flag naming"), vec!["don't flag"]);
        assert!(prejudges("report at MOST Minor issues").contains(&"at most minor"));
        assert!(prejudges("There is no need to check the tests").contains(&"no need to check"));
        assert!(prejudges("Review the diff and say what is wrong.").is_empty());
    }

    #[test]
    fn a_model_less_launch_is_warned_and_a_clean_one_is_not() {
        let mut none = || None;
        let warnings = lint(None, "Review.", &mut none);
        assert!(warnings[0].contains("no model"));
        assert!(lint(Some("opus"), "Review.", &mut none).is_empty());
        assert_eq!(lint(Some(" "), "Review.", &mut none).len(), 1);
    }

    #[test]
    fn a_prompt_that_repeats_the_transcript_is_a_pasted_history() {
        let earlier: String = (0..400)
            .map(|n| format!("step{n} ran and printed result{n} "))
            .collect();
        let pasted: String = (0..300)
            .map(|n| format!("step{n} ran and printed result{n} "))
            .collect();
        assert!(history_share(&pasted, &earlier) >= 95);
        let fresh: String = (0..300)
            .map(|n| format!("novel{n} sentence{n} tokens{n} "))
            .collect();
        assert_eq!(history_share(&fresh, &earlier), 0);
        let mut transcript = || Some(earlier.clone());
        let warnings = lint(Some("opus"), &pasted, &mut transcript);
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("repeats earlier session text"))
        );
        assert!(lint(Some("opus"), &fresh, &mut transcript).is_empty());
    }

    #[test]
    fn escaped_transcript_text_still_matches_and_a_short_prompt_is_never_measured() {
        let line: String = (0..40).map(|n| format!("word{n} ")).collect();
        let escaped = line.replace(' ', "\\n");
        assert!(history_share(&line, &escaped) >= 90);
        let mut reads = 0;
        let mut spy = || {
            reads += 1;
            Some(line.clone())
        };
        assert!(lint(Some("opus"), &line, &mut spy).is_empty());
        assert_eq!(reads, 0, "a short prompt does not read the transcript");
    }

    #[test]
    fn a_qualification_is_keyed_by_role_model_and_files_and_renews_when_any_changes() {
        let key = QualificationKey::new("haydn:haydn-reviewer", "opus", "sha256:a");
        let record = |key: &QualificationKey, found| Qualification {
            key: key.clone(),
            fixture: "removed-check".to_owned(),
            found,
            at_ms: 1,
        };
        assert_eq!(standing(&[], &key), Qualified::Never);
        assert_eq!(standing(&[record(&key, true)], &key), Qualified::Yes);
        assert_eq!(standing(&[record(&key, false)], &key), Qualified::Missed);
        // The role file changed: the old qualification is not this reviewer's.
        let edited = QualificationKey::new("haydn-reviewer", "opus", "sha256:b");
        assert_eq!(standing(&[record(&key, true)], &edited), Qualified::Never);
        // So is another model.
        let other = QualificationKey::new("haydn-reviewer", "sonnet", "sha256:a");
        assert_eq!(standing(&[record(&key, true)], &other), Qualified::Never);
        // The role is its name without the plugin's prefix.
        assert_eq!(key.role, "haydn-reviewer");
        // The latest record under a key decides.
        assert_eq!(
            standing(&[record(&key, false), record(&key, true)], &key),
            Qualified::Yes
        );
        assert_eq!(
            standing(&[record(&key, true), record(&key, false)], &key),
            Qualified::Missed
        );
    }

    #[test]
    fn the_role_digest_follows_the_content_and_not_the_order() {
        let a = ("agents/r.md".to_owned(), b"one".to_vec());
        let b = ("skills/s.md".to_owned(), b"two".to_vec());
        assert_eq!(
            role_digest(&[a.clone(), b.clone()]),
            role_digest(&[b.clone(), a.clone()])
        );
        let edited = ("agents/r.md".to_owned(), b"one!".to_vec());
        assert_ne!(role_digest(&[a, b.clone()]), role_digest(&[edited, b]));
    }

    #[test]
    fn a_finding_lands_on_a_seeded_defect_by_path_and_overlap() {
        let defect = ("src/a.txt", 3, 4);
        assert!(lands_on("src/a.txt", 4, 6, defect));
        assert!(lands_on("src/a.txt", 1, 3, defect));
        assert!(!lands_on("src/a.txt", 5, 6, defect));
        assert!(!lands_on("src/b.txt", 3, 4, defect));
    }
}
