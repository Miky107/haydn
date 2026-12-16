//! Detectors (ADR 0070): situations Haydn decides from the run and the
//! session's recorded events instead of waiting for the model to notice.
//!
//! Every detector is a pure function. Its input is the situation (run
//! state, the tree, the repository) plus the events recorded for the
//! session, and, at a stop, the reply text the host passes. Its output is
//! a [`Verdict`]: [`Decision::Allow`] or [`Decision::Inject`]. The same
//! input gives the same output.
//!
//! A detector speaks at most once for what it saw: the caller records each
//! non-allow verdict as an [`Observation::Decision`], and the detector
//! reads those records back, so an agent is never held in a loop. Events
//! name tools, files, skills and trees. They never hold file content,
//! prompts or replies.

use serde::{Deserialize, Serialize};

use crate::kinds::WorkKind;
use crate::protocol;

/// What a detector asks the host to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Put this in front of the model without blocking anything.
    Inject(String),
}

/// The detectors, as recorded in a [`Observation::Decision`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Detector {
    EditWithoutRun,
    AttackThePremise,
    MissingEvaluation,
    StaleReport,
    GenericDelegate,
    ReadyNodes,
    ResearchFirst,
    RepeatedCorrection,
    DocOnlyRepeat,
    /// What a starting session was told, kept so it is not told again
    /// (ADR 0081).
    SessionAdvice,
    /// Kept so records of the stop holds Haydn once made still read; none is made now.
    UnattendedStop,
    /// A trigger of the table told its guidance for a run (`triggers`).
    Trigger,
    /// Rounds of checks that moved nothing (ADR 0089).
    Plateau,
    /// An edit outside the run's declared scope (ADR 0089).
    SideFix,
    EnforceNotProse,
    /// Kept so records of the stop holds Haydn once made still read; none is made now.
    DeliveryHold,
    /// Kept so records of the stop holds Haydn once made still read; none is made now.
    StopHeld,
}

/// A detector's decision and what it was about. A decision is not repeated
/// for the same scope, so a block or a release has a scope that stays the
/// same while what it is about does: never empty. Only an inject meant to
/// repeat, such as the lint of each delegation, has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub detector: Detector,
    pub scope: String,
    pub decision: Decision,
}

impl Verdict {
    pub(crate) fn allow(detector: Detector) -> Self {
        Self {
            detector,
            scope: String::new(),
            decision: Decision::Allow,
        }
    }

    pub fn allows(&self) -> bool {
        self.decision == Decision::Allow
    }
}

/// What a journal entry records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    /// Something worth keeping that is neither of the others.
    Note,
    /// A reversible choice made instead of asking the user.
    Decision,
    /// Something the agent found out.
    Finding,
    /// What a unit of work is expected to improve, before it is done (ADR 0079).
    Hypothesis,
    /// A human ruling, in the user's own words (ADR 0079).
    Ruling,
}

impl EntryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Note => "note",
            Self::Decision => "decision",
            Self::Finding => "finding",
            Self::Hypothesis => "hypothesis",
            Self::Ruling => "ruling",
        }
    }
}

/// How a ruling came to be recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RulingSource {
    /// A ruling copied by a hook from the user's own words.
    Approval,
    /// A turn the agent marked as a ruling; Haydn copied the words.
    Marked,
}

impl RulingSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approval => "approval",
            Self::Marked => "marked",
        }
    }
}

/// A file a savepoint kept, by the digest of its bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptFile {
    pub name: String,
    pub digest: String,
    pub size: u64,
}

/// How a check on a tree came out, as the decision trail states it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckResult {
    Passed,
    Failed,
    /// The verifier's report is worse than the base's.
    Regression,
    /// The verifier's report could not be compared with the base's.
    Incomparable,
    /// The check ended without a verdict: a deadline, a cancellation.
    Inconclusive,
}

impl CheckResult {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Regression => "regression",
            Self::Incomparable => "incomparable",
            Self::Inconclusive => "inconclusive",
        }
    }
}

/// What Haydn attached to a journal entry when it was written. The agent
/// supplies the entry's words; none of this comes from it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attached {
    /// The commit at HEAD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The latest check receipt on the current tree: its attempt id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<String>,
    /// That check's result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<CheckResult>,
    /// How many attempts the run held then: its own clock, which orders the
    /// entry against the checks (`triggers`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempts: Option<u32>,
}

/// What a host hook reported, reduced to names and paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Observation {
    /// Files an edit tool wrote, relative to the repository root.
    Edit {
        paths: Vec<String>,
        /// How many attempts the bound run held when the edit happened:
        /// the run's own clock, which orders edits against checks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempts: Option<u32>,
        /// The delegated agent that wrote them; `None` for the session's own thread.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    /// A skill the session loaded.
    Skill { name: String },
    /// A delegated agent the session launched; `None` when it named no type.
    Agent {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_type: Option<String>,
        /// The model the launch asked for, when it named one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// The host's identifier of the launching call, which names the agent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call: Option<String>,
        /// The packet hashes the launch's prompt carried (ADR 0098); the
        /// prompt itself is never kept.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        packet_hashes: Vec<String>,
        /// The host reported the launch's prompt. One that does not leaves
        /// the brief unseen, which is not the same as altered (ADR 0098).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        prompt_reported: bool,
    },
    /// The model a session runs, as its host reported at a start.
    Model { model: String },
    /// A note the session start already told, so it is not told twice.
    Brief { topic: String },
    /// The agent claimed to be done; the event's tree is the tree then.
    Stop,
    /// `haydn report` was produced; the event's tree is the tree then.
    Report,
    /// An entry of the run journal, written with `haydn log` (ADR 0070).
    Journal {
        entry: EntryKind,
        text: String,
        /// Why, for a decision.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        because: Option<String>,
        /// The alternative a decision did not take.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instead: Option<String>,
        /// What Haydn found when the entry was written; the event's tree
        /// is the working tree then.
        #[serde(default)]
        attached: Attached,
        /// A label the run graph's slots and receipts name (ADR 0077).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
        /// The hypothesis a decision keeps despite its receipts (ADR 0079).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hypothesis: Option<String>,
        /// Where a finding came from (ADR 0080, ADR 0086): a pull request, a
        /// commit, a URL, `path:line` or `transcript:SESSION_ID`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    /// A correction note was written (ADR 0080). It names notes and rules,
    /// never their text.
    Correction {
        /// The note's id.
        note: String,
        /// Earlier corrections that say the same on the same paths.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        repeats: Vec<String>,
        /// The rule of the project's table the correction restates, when that
        /// rule is only written down: its id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        doc_rule: Option<String>,
        /// The bundled playbook step the correction names, which a repeat
        /// proposes a change to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<crate::playbook::StepRef>,
    },
    /// What a unit of work is expected to improve, registered before it;
    /// the event's tree is the working tree then (ADR 0079).
    Hypothesis {
        id: String,
        text: String,
        /// The criterion whose check should move; the run's checks when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        criterion: Option<String>,
        /// How many attempts the run held then: its own clock, which orders
        /// the receipts before the hypothesis from those after it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempts: Option<u32>,
    },
    /// The user's last turn in this context, copied by a hook and replaced by
    /// the next one; an empty text stands for a turn too long to keep.
    UserTurn { text: String },
    /// A human ruling, quoted from the user and never from the agent.
    Ruling {
        text: String,
        source: RulingSource,
        /// The question a ruling answered, when the host reported one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asked: Option<String>,
        /// What the agent said the ruling is about; `unattended` and
        /// `attended` set the mode of the run (ADR 0089).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tag: Option<String>,
    },
    /// `haydn recall` ran: the agent looked at the project's whole record
    /// before saying what it holds (ADR 0086).
    Recall,
    /// A check finished on the event's tree. The attempt holds the receipt
    /// and the result; the event puts it in time for the trail.
    Check { verifier: String, attempt: String },
    /// The framing of long work was told in the chat (ADR 0079).
    Framed,
    /// A detector spoke for `scope`.
    Decision { detector: Detector, scope: String },
    /// A `graph fire --agent ID` ran in this session: the session works for `ID`,
    /// so its events renew `ID`'s leases (ADR 0097).
    Bound { agent: String },
    /// The session ran a `haydn` command that names this run: it works that
    /// run, wherever its checkout is. Kept so records read; none is made now.
    Follows { run: String },
    /// The session worked in the checkout the event names, by an edit or a
    /// `haydn` command that named no run: the latest one per session. A run
    /// followed before it, in another checkout, is no longer the work in hand.
    /// Kept so records read; none is made now.
    Worked,
    /// The agent that owns a lease did something in the run (ADR 0097). `subject`
    /// is `node:ID` or `slot:TARGET`; `via` names the event that renewed it.
    Heartbeat {
        subject: String,
        owner: String,
        via: String,
    },
    /// The guard refused a command because the run is unattended and the
    /// command would destroy work (ADR 0095).
    Guard {
        /// What the command was, in words.
        what: String,
        /// What it would have destroyed.
        lost: String,
        /// The safe alternative it was given.
        instead: String,
    },
    /// Recorded by a session start up to 0.8.3, to say a host reports the
    /// user's replies. Nothing records or reads it now; kept so an older
    /// store still reads.
    Answers,
    /// A safe pause the user asked for: the commit, what was kept and
    /// where the run goes next (ADR 0089). The event's tree is the
    /// working tree then.
    Savepoint {
        commit: String,
        kept: Vec<KeptFile>,
        next: String,
        /// The user's words that asked for it, when the run was unattended.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        words: Option<String>,
    },
    /// A session opened a file of the project's agent text (ADR 0094). The
    /// path only: no content and no size of what was read.
    Read { path: String },
    /// The host delivered a read tool's result, so reads it did not deliver
    /// were not reads. Without one, an inventory says reads are not reported.
    ReadsReported,
    /// The agent's word on one line of agent text as the run's baseline
    /// had it (ADR 0094).
    Classified {
        file: String,
        line: u32,
        /// A digest of the line's words, so a claim is the same claim.
        digest: String,
        class: crate::agent_text::Class,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        check: Option<String>,
        reason: String,
    },
    /// A host hook ran in this checkout (ADR 0105): the latest one per
    /// session. It says that the host's hooks fire, never what they decided.
    HookSeen { event: String },
    /// A run was opened in this checkout; the time hooks are expected after.
    RunOpened,
    /// A `mutants` result, kept per run and per project, under the project's
    /// key as `repo`, so survivors stay open across runs (ADR 0099).
    Mutation { result: crate::quality::Mutation },
    /// A survivor closed: killed, declared equivalent, or deleted.
    SurvivorResolved { resolved: crate::quality::Resolved },
}

impl Observation {
    /// The word the store files the observation under.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Edit { .. } => "edit",
            Self::Skill { .. } => "skill",
            Self::Agent { .. } => "agent",
            Self::Stop => "stop",
            Self::Report => "report",
            Self::Journal { .. } => "journal",
            Self::Check { .. } => "check",
            Self::Hypothesis { .. } => "hypothesis",
            Self::UserTurn { .. } => "user_turn",
            Self::Framed => "framed",
            Self::Ruling { .. } => "ruling",
            Self::Correction { .. } => "correction",
            Self::Decision { .. } => "decision",
            Self::Answers => "answers",
            Self::Guard { .. } => "guard",
            Self::Model { .. } => "model",
            Self::Recall => "recall",
            Self::Savepoint { .. } => "savepoint",
            Self::Heartbeat { .. } => "heartbeat",
            Self::Bound { .. } => "bound",
            Self::Follows { .. } => "follows",
            Self::Worked => "worked",
            Self::Read { .. } => "read",
            Self::ReadsReported => "reads_reported",
            Self::Classified { .. } => "classified",
            Self::Mutation { .. } => "mutation",
            Self::SurvivorResolved { .. } => "survivor_resolved",
            Self::Brief { .. } => "brief",
            Self::HookSeen { .. } => "hook_seen",
            Self::RunOpened => "run_opened",
        }
    }
}

/// One recorded observation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub observation: Observation,
    /// The repository root the observation is about, when it has one.
    pub repo: Option<String>,
    /// The tree of the working copy at the time, when it was taken.
    pub tree: Option<String>,
    pub at_ms: u64,
}

impl Event {
    pub(crate) fn decided(&self, detector: Detector, scope: &str) -> bool {
        matches!(&self.observation,
            Observation::Decision { detector: seen, scope: when } if *seen == detector && when == scope)
    }
}

/// How a criterion's check failed once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedAttempt {
    /// Its position in the run's attempts, oldest first.
    pub ordinal: u32,
    pub id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CriterionFacts {
    pub id: String,
    /// Met on the run's latest candidate.
    pub met: bool,
    /// Finished attempts of its check that failed, oldest first.
    pub failed: Vec<FailedAttempt>,
}

/// The facts of the run bound to the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunFacts {
    pub id: String,
    /// The tree the run started from.
    pub baseline: String,
    /// Open criteria only; a dropped one is not listed.
    pub criteria: Vec<CriterionFacts>,
    /// An evaluation is recorded for the run's latest candidate.
    pub evaluated: bool,
    /// Graph nodes that are enabled and that resources let fire now
    /// (ADR 0077); empty when the run holds no graph.
    pub ready: Vec<String>,
    /// The kind of work the run declared.
    pub kind: Option<WorkKind>,
    /// What unattended work reads (ADR 0089).
    pub autonomy: Box<crate::autonomy::Autonomy>,
}

/// Which run a session works under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Binding {
    None,
    /// More than one open run is bound here, so none is picked.
    Ambiguous,
    Bound(RunFacts),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Situation {
    /// The checkout root, or `None` outside a git repository.
    pub repo: Option<String>,
    /// The tree of the working copy now, when it could be taken.
    pub tree: Option<String>,
    pub binding: Binding,
}

impl Situation {
    pub(crate) fn run(&self) -> Option<&RunFacts> {
        match &self.binding {
            Binding::Bound(run) => Some(run),
            _ => None,
        }
    }

    /// What a decision about "this tree" is scoped to: the tree, and while
    /// it cannot be read (a bare repository, no work tree) the checkout, so
    /// a decision still speaks once.
    pub fn tree_scope(&self) -> String {
        match (&self.tree, &self.repo) {
            (Some(tree), _) => tree.clone(),
            (None, Some(repo)) => format!("checkout:{repo}"),
            (None, None) => UNREADABLE.to_owned(),
        }
    }
}

/// The scope of a decision made where neither a tree nor a checkout is known.
const UNREADABLE: &str = "unreadable";

/// The Haydn roles a delegation can name.
const ROLES: [&str; 7] = [
    "haydn-reviewer",
    "haydn-evaluator",
    "haydn-adversary",
    "haydn-designer",
    "haydn-investigator",
    "haydn-integrator",
    "haydn-implementer",
];

/// The names of every role [`generic_delegate`] can point to.
pub fn role_names() -> impl Iterator<Item = &'static str> {
    ROLES.into_iter()
}

/// What a delegation's launch carried, for the prompt lint (ADR 0098).
pub struct Launch<'a> {
    pub model: Option<&'a str>,
    /// Read at the hook and never kept.
    pub prompt: &'a str,
}

/// A delegation under a bound run is linted, whether it names a Haydn role or
/// none. A lint warning never blocks, and no role is mandated.
pub fn generic_delegate(
    situation: &Situation,
    subagent_type: Option<&str>,
    launch: &Launch,
    earlier: &mut dyn FnMut() -> Option<String>,
) -> Verdict {
    const SELF: Detector = Detector::GenericDelegate;
    let generic = subagent_type.is_none_or(|kind| matches!(kind.trim(), "" | "general-purpose"));
    let haydn_role = subagent_type
        .is_some_and(|kind| role_names().any(|name| kind.rsplit(':').next() == Some(name)));
    if situation.run().is_none() || !(generic || haydn_role) {
        return Verdict::allow(SELF);
    };
    let warnings = protocol::lint(launch.model, launch.prompt, earlier);
    if warnings.is_empty() {
        return Verdict::allow(SELF);
    }
    Verdict {
        detector: SELF,
        scope: String::new(),
        decision: Decision::Inject(format!(
            "Check this delegation before it runs: {}.",
            warnings.join("; ")
        )),
    }
}

/// The kinds of work that research first (ADR 0080); a oneliner is exempt.
pub fn researches_first(kind: WorkKind) -> bool {
    !matches!(kind, WorkKind::Oneliner)
}

/// The scope under which a message to a starting session is kept: its
/// digest, so the same words are the same scope.
pub fn advice_scope(message: &str) -> String {
    let digest = crate::artifacts::digest(message.as_bytes());
    digest["sha256:".len()..]
        .chars()
        .take(16)
        .collect::<String>()
}

/// Whether the session was already told `message`. A session that has just
/// been compacted lost it from its context, so the caller says it again.
pub fn already_told(events: &[Event], message: &str) -> bool {
    let scope = advice_scope(message);
    events
        .iter()
        .any(|event| event.decided(Detector::SessionAdvice, &scope))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO: &str = "/r";

    fn event(observation: Observation) -> Event {
        Event {
            observation,
            repo: Some(REPO.to_owned()),
            tree: None,
            at_ms: 0,
        }
    }

    fn decided(detector: Detector, scope: &str) -> Event {
        event(Observation::Decision {
            detector,
            scope: scope.to_owned(),
        })
    }

    fn run(criteria: Vec<CriterionFacts>, evaluated: bool) -> RunFacts {
        RunFacts {
            id: "run-1".to_owned(),
            baseline: "base".to_owned(),
            criteria,
            evaluated,
            ready: Vec::new(),
            kind: None,
            autonomy: Box::default(),
        }
    }

    fn with(binding: Binding, tree: Option<&str>) -> Situation {
        Situation {
            repo: Some(REPO.to_owned()),
            tree: tree.map(str::to_owned),
            binding,
        }
    }

    fn bound(criteria: Vec<CriterionFacts>, evaluated: bool, tree: &str) -> Situation {
        with(Binding::Bound(run(criteria, evaluated)), Some(tree))
    }

    fn message(verdict: &Verdict) -> &str {
        match &verdict.decision {
            Decision::Inject(text) => text,
            Decision::Allow => "",
        }
    }

    #[test]
    fn a_delegation_is_linted_and_only_warned_and_never_pointed_to_a_role() {
        let situation = bound(vec![], false, "t");
        let run = |kind: Option<&str>, model, prompt: &str| {
            let launch = Launch { model, prompt };
            generic_delegate(&situation, kind, &launch, &mut || None)
        };
        assert!(run(Some("haydn:haydn-reviewer"), Some("opus"), "Review it.").allows());
        let unmodeled = run(Some("haydn-reviewer"), None, "Review it.");
        assert!(message(&unmodeled).contains("no model"));
        assert!(matches!(unmodeled.decision, Decision::Inject(_)));
        // A generic agent with a clean launch hears nothing: no role is mandated.
        for kind in [None, Some("general-purpose"), Some("")] {
            assert!(run(kind, Some("opus"), "Do the task.").allows(), "{kind:?}");
        }
        // Not a Haydn step: no lint.
        assert!(run(Some("Explore"), None, "Look.").allows());
        let launch = Launch {
            model: None,
            prompt: "",
        };
        assert!(generic_delegate(&with(Binding::None, None), None, &launch, &mut || None).allows());
    }

    #[test]
    fn a_message_already_told_is_not_told_again() {
        let message = "Haydn run r is open for this checkout.";
        let told = [decided(Detector::SessionAdvice, &advice_scope(message))];
        assert!(already_told(&told, message));
        assert!(!already_told(
            &told,
            "Haydn has open runs for this repository."
        ));
        assert!(!already_told(&[], message));
        assert_eq!(advice_scope(message).len(), 16);
    }

    #[test]
    fn every_role_the_detector_names_is_distinct() {
        let names: std::collections::BTreeSet<_> = role_names().collect();
        assert_eq!(names.len(), ROLES.len());
        assert!(names.iter().all(|name| name.starts_with("haydn-")));
    }

    #[test]
    fn a_step_is_named_by_its_lead_and_a_common_word_names_none() {
        let found = crate::playbook::step_named("the add the REGRESSION test step was skipped");
        assert_eq!(
            found.map(|step| step.title),
            Some("Add the regression test".to_owned())
        );
        assert!(crate::playbook::step_named("please verify it").is_none());
        assert!(crate::playbook::step_named("close the file").is_none());
    }

    #[test]
    fn observations_round_trip_through_their_stored_form() {
        for observation in [
            Observation::Edit {
                paths: vec!["a".to_owned()],
                attempts: Some(2),
                agent: Some("sub-1".to_owned()),
            },
            Observation::Skill {
                name: "haydn:build".to_owned(),
            },
            Observation::Agent {
                subagent_type: None,
                model: None,
                call: None,
                packet_hashes: Vec::new(),
                prompt_reported: false,
            },
            Observation::Agent {
                subagent_type: Some("haydn-evaluator".to_owned()),
                model: Some("opus".to_owned()),
                call: Some("toolu_1".to_owned()),
                packet_hashes: vec![format!("sha256:{}", "a".repeat(64))],
                prompt_reported: false,
            },
            Observation::Model {
                model: "opus-4".to_owned(),
            },
            Observation::Brief {
                topic: "stale-runs".to_owned(),
            },
            Observation::Stop,
            Observation::Report,
            Observation::Journal {
                entry: EntryKind::Decision,
                text: "c".to_owned(),
                because: Some("b".to_owned()),
                instead: Some("i".to_owned()),
                source: None,
                attached: Attached {
                    commit: Some("c0".to_owned()),
                    receipt: Some("a1".to_owned()),
                    result: Some(CheckResult::Passed),
                    attempts: None,
                },
                tag: None,
                hypothesis: None,
            },
            Observation::Check {
                verifier: "unit".to_owned(),
                attempt: "a1".to_owned(),
            },
            Observation::Journal {
                entry: EntryKind::Finding,
                text: "c".to_owned(),
                because: None,
                instead: None,
                attached: Attached::default(),
                tag: None,
                hypothesis: None,
                source: Some("acme/tool#1".to_owned()),
            },
            Observation::Correction {
                note: "n".to_owned(),
                repeats: vec!["m".to_owned()],
                doc_rule: Some("r".to_owned()),
                step: None,
            },
            Observation::Recall,
            Observation::Decision {
                detector: Detector::StaleReport,
                scope: "t".to_owned(),
            },
            Observation::Read {
                path: "RULES.md".to_owned(),
            },
            Observation::ReadsReported,
            Observation::Classified {
                file: "RULES.md".to_owned(),
                line: 2,
                digest: "abc".to_owned(),
                class: crate::agent_text::Class::Enforceable,
                check: Some("lint".to_owned()),
                reason: "a lint can".to_owned(),
            },
        ] {
            let text = serde_json::to_string(&observation).unwrap();
            assert!(
                text.contains(&format!("\"kind\":\"{}\"", observation.kind())),
                "{text}"
            );
            assert_eq!(
                serde_json::from_str::<Observation>(&text).unwrap(),
                observation
            );
        }
    }
}
