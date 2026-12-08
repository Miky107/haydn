//! Detectors (ADR 0070): situations Haydn decides from the run and the
//! session's recorded events instead of waiting for the model to notice.
//!
//! Every detector is a pure function. Its input is the situation (run
//! state, the tree, the repository) plus the events recorded for the
//! session, and, at a stop, the reply text the host passes. Its output is
//! a [`Verdict`]: [`Decision::Allow`], [`Decision::Inject`] or
//! [`Decision::BlockOnce`]. The same input gives the same output.
//!
//! A detector speaks at most once for what it saw: the caller records each
//! non-allow verdict as an [`Observation::Decision`], and the detector
//! reads those records back, so an agent is never held in a loop. Events
//! name tools, files, skills and trees. They never hold file content,
//! prompts or replies.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::kinds::WorkKind;
use crate::protocol;

/// What a detector asks the host to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Put this in front of the model without blocking anything.
    Inject(String),
    /// Hold a stop, once, for this reason.
    BlockOnce(String),
    /// Let a stop through and say why it waits.
    Release(String),
}

/// The detectors, as recorded in a [`Observation::Decision`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Detector {
    EditWithoutRun,
    AttackThePremise,
    MissingEvaluation,
    CitedWithoutLoading,
    StaleReport,
    GenericDelegate,
    UnrecordedChoice,
    ReadyNodes,
    ResearchFirst,
    RepeatedCorrection,
    DocOnlyRepeat,
    /// What a starting session was told, kept so it is not told again
    /// (ADR 0081).
    SessionAdvice,
    NoRecord,
    /// A stop held, or let through, for unattended work (ADR 0089).
    UnattendedStop,
    /// A trigger of the table told its guidance for a run (`triggers`).
    Trigger,
    /// Rounds of checks that moved nothing (ADR 0089).
    Plateau,
    /// An edit outside the run's declared scope (ADR 0089).
    SideFix,
    EnforceNotProse,
    /// A stop held for the next action of a run's unmet gates, or of what a
    /// delegated agent holds (ADR 0089).
    DeliveryHold,
    /// A stop was held in the user's current turn; the turn is its scope, so
    /// the turn holds no second stop (see [`held_this_turn`]).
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
    /// run, wherever its checkout is, so its stop is held for the run.
    Follows { run: String },
    /// The session worked in the checkout the event names, by an edit or a
    /// `haydn` command that named no run: the latest one per session. A run
    /// followed before it, in another checkout, is no longer the work in hand.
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

fn short(tree: &str) -> &str {
    tree.get(..12).unwrap_or(tree)
}

/// Edits to two or more distinct files in a repository, with no run open.
pub fn edit_without_run(situation: &Situation, events: &[Event]) -> Verdict {
    const SELF: Detector = Detector::EditWithoutRun;
    let (Some(repo), Binding::None) = (&situation.repo, &situation.binding) else {
        return Verdict::allow(SELF);
    };
    let edited: BTreeSet<&str> = events
        .iter()
        .filter(|event| event.repo.as_ref() == Some(repo))
        .filter_map(|event| match &event.observation {
            Observation::Edit { paths, .. } => Some(paths.iter().map(String::as_str)),
            _ => None,
        })
        .flatten()
        .collect();
    let scope = repo.clone();
    if edited.len() < 2 || events.iter().any(|event| event.decided(SELF, &scope)) {
        return Verdict::allow(SELF);
    }
    let files = edited
        .iter()
        .take(3)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    Verdict {
        detector: SELF,
        scope,
        decision: Decision::Inject(format!(
            "Haydn: this session has edited {} files ({files}) and no run is open for this checkout. Open one before more edits: on the default branch `git switch -c task/NAME` first, then `haydn start`, then record what must hold with `haydn criterion add --id ID --check VERIFIER \"behavior\"` (or `haydn criterion import TICKET.md`). Load `haydn:build` for the steps.",
            edited.len()
        )),
    }
}

/// The same criterion failed twice with edits between the attempts, and
/// the agent edits a third time.
pub fn attack_the_premise(situation: &Situation, events: &[Event]) -> Verdict {
    const SELF: Detector = Detector::AttackThePremise;
    let Some(run) = situation.run() else {
        return Verdict::allow(SELF);
    };
    let clocks: Vec<u32> = events
        .iter()
        .filter_map(|event| match &event.observation {
            Observation::Edit {
                attempts: Some(attempts),
                ..
            } => Some(*attempts),
            _ => None,
        })
        .collect();
    // The latest edit is the third one: the attempts it follows are those
    // the run held before it.
    let Some(&latest) = events
        .iter()
        .rev()
        .find(|event| matches!(event.observation, Observation::Edit { .. }))
        .and_then(|event| match &event.observation {
            Observation::Edit { attempts, .. } => attempts.as_ref(),
            _ => None,
        })
    else {
        return Verdict::allow(SELF);
    };
    for criterion in &run.criteria {
        let before: Vec<&FailedAttempt> = criterion
            .failed
            .iter()
            .filter(|attempt| attempt.ordinal < latest)
            .collect();
        let [.., first, second] = before.as_slice() else {
            continue;
        };
        let between = clocks
            .iter()
            .any(|&clock| clock > first.ordinal && clock <= second.ordinal);
        if !between || latest <= second.ordinal {
            continue;
        }
        let scope = format!("{}:{}:{}", criterion.id, first.id, second.id);
        if events.iter().any(|event| event.decided(SELF, &scope)) {
            return Verdict::allow(SELF);
        }
        return Verdict {
            detector: SELF,
            decision: Decision::Inject(format!(
                "Haydn run {}: the check for criterion {} failed twice (attempts {} and {}) with edits between them, and you are editing again. {}",
                run.id,
                criterion.id,
                first.id,
                second.id,
                crate::triggers::NEW_FACT
            )),
            scope,
        };
    }
    Verdict::allow(SELF)
}

/// Nodes of the run graph are enabled and unfired. It says so once for each
/// set, so a node that becomes ready is named when work next continues.
pub fn ready_nodes(situation: &Situation, events: &[Event]) -> Verdict {
    const SELF: Detector = Detector::ReadyNodes;
    let Some(run) = situation.run().filter(|run| !run.ready.is_empty()) else {
        return Verdict::allow(SELF);
    };
    let scope = run.ready.join(",");
    if events.iter().any(|event| event.decided(SELF, &scope)) {
        return Verdict::allow(SELF);
    }
    Verdict {
        detector: SELF,
        decision: Decision::Inject(format!(
            "Haydn run {}: graph node{} {} {} enabled and not fired. `haydn graph next` lists what to launch, in order; `haydn graph packet NODE` is the brief to give each; finish one only with `haydn graph done NODE`.",
            run.id,
            if run.ready.len() == 1 { "" } else { "s" },
            run.ready.join(", "),
            if run.ready.len() == 1 { "is" } else { "are" },
        )),
        scope,
    }
}

/// A stop where every criterion is met and nothing evaluated the candidate.
pub fn missing_evaluation(situation: &Situation, events: &[Event]) -> Verdict {
    const SELF: Detector = Detector::MissingEvaluation;
    let Some(run) = situation.run() else {
        return Verdict::allow(SELF);
    };
    let scope = situation.tree_scope();
    if run.criteria.is_empty()
        || !run.criteria.iter().all(|criterion| criterion.met)
        || run.evaluated
        || events.iter().any(|event| event.decided(SELF, &scope))
    {
        return Verdict::allow(SELF);
    }
    Verdict {
        detector: SELF,
        decision: Decision::BlockOnce(format!(
            "Haydn run {id}: every acceptance criterion is met on tree {tree}, and no independent evaluation is recorded for it. Run `haydn evaluate prepare --run {id} --subject {tree} --request-id NEW_UUID`. Then launch the `haydn-evaluator` role on the packet it releases, and report its verdicts before you say the work is done.",
            id = run.id,
            tree = situation.tree.as_deref().unwrap_or("TREE"),
        )),
        scope,
    }
}

/// A stop whose run has criteria and no `haydn report` for this tree.
pub fn stale_report(situation: &Situation, events: &[Event]) -> Verdict {
    const SELF: Detector = Detector::StaleReport;
    let (Some(run), Some(tree)) = (situation.run(), situation.tree.as_deref()) else {
        return Verdict::allow(SELF);
    };
    let reported = events
        .iter()
        .rev()
        .find(|event| matches!(event.observation, Observation::Report))
        .and_then(|event| event.tree.as_deref());
    if run.criteria.is_empty()
        || tree == run.baseline
        || reported == Some(tree)
        || events.iter().any(|event| event.decided(SELF, tree))
    {
        return Verdict::allow(SELF);
    }
    Verdict {
        detector: SELF,
        scope: tree.to_owned(),
        decision: Decision::BlockOnce(format!(
            "Haydn run {}: no `haydn report` was produced for the current tree ({}). Run `haydn report --run {}` and include its output in your reply.",
            run.id,
            short(tree),
            run.id
        )),
    }
}

/// The skill names a reply mentions, as written: `haydn:NAME`,
/// `haydn-NAME` or `principle-NAME`, standing alone as a word.
pub fn cited_skills(reply: &str) -> Vec<String> {
    let bytes = reply.as_bytes();
    let name_byte = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    let mut cited: Vec<String> = Vec::new();
    for (start, _) in reply.char_indices() {
        let rest = &reply[start..];
        let Some(prefix) = ["haydn:", "haydn-", "principle-", "skill://"]
            .into_iter()
            .find(|prefix| rest.starts_with(prefix))
        else {
            continue;
        };
        // A path, an identifier or a longer word is not a skill reference.
        let alone = start == 0
            || !(bytes[start - 1].is_ascii_alphanumeric()
                || matches!(bytes[start - 1], b'_' | b'-' | b'/' | b'.' | b':' | b'@'));
        if !alone {
            continue;
        }
        let length = rest
            .bytes()
            .skip(prefix.len())
            .take_while(|&byte| name_byte(byte))
            .count();
        let written = rest[..prefix.len() + length].trim_end_matches('-');
        if written.len() > prefix.len() && !cited.iter().any(|seen| seen == written) {
            cited.push(written.to_owned());
        }
    }
    cited
}

/// A skill's name without its plugin or flat-host prefix, so that
/// `haydn:build`, `haydn-build` and `build` are one skill.
pub fn skill_key(name: &str) -> &str {
    name.strip_prefix("haydn:")
        .or_else(|| name.strip_prefix("haydn-"))
        .or_else(|| name.strip_prefix("skill://"))
        .unwrap_or(name)
}

/// Skills the reply explicitly says it used. Names in descriptions, proposals
/// and instructions to the user are not claims about this session.
fn claimed_skills(reply: &str) -> impl Iterator<Item = String> + '_ {
    const CLAIMS: &[&str] = &[
        "i used ",
        "i loaded ",
        "i followed ",
        "i applied ",
        "i chose to follow ",
        "used ",
        "loaded ",
        "followed ",
        "applied ",
        "usé ",
        "cargué ",
        "seguí ",
        "apliqué ",
        "utilicé ",
    ];
    reply
        .split(['.', '\n', ';', '!', '?'])
        .filter_map(|sentence| {
            let sentence = sentence.trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, '-' | '*' | '_' | '>')
            });
            let lower = sentence.to_lowercase();
            CLAIMS
                .iter()
                .find(|claim| lower.starts_with(**claim))
                .and_then(|claim| sentence.get(claim.len()..))
        })
        .flat_map(cited_skills)
}

/// Hold an explicit claim of using an unloaded shipped skill once per session.
pub fn cited_without_loading(events: &[Event], reply: &str, shipped: Option<&[String]>) -> Verdict {
    const SELF: Detector = Detector::CitedWithoutLoading;
    let Some(shipped) = shipped else {
        return Verdict::allow(SELF);
    };
    let loaded: BTreeSet<&str> = events
        .iter()
        .filter_map(|event| match &event.observation {
            Observation::Skill { name } => Some(skill_key(name)),
            _ => None,
        })
        .collect();
    let told: BTreeSet<&str> = events
        .iter()
        .filter_map(|event| match &event.observation {
            Observation::Decision { detector, scope } if *detector == SELF => Some(scope),
            _ => None,
        })
        .flat_map(|scope| scope.split(','))
        .collect();
    let mut missing: Vec<(String, String)> = Vec::new();
    for name in claimed_skills(reply) {
        let key = skill_key(&name).to_owned();
        if shipped.iter().any(|skill| skill_key(skill) == key)
            && !loaded.contains(key.as_str())
            && !told.contains(key.as_str())
            && !missing.iter().any(|(seen, _)| *seen == key)
        {
            missing.push((key, format!("`{name}`")));
        }
    }
    if missing.is_empty() {
        return Verdict::allow(SELF);
    }
    missing.sort();
    let scope = missing
        .iter()
        .map(|(key, _)| key.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let names: Vec<&str> = missing.iter().map(|(_, name)| name.as_str()).collect();
    Verdict {
        detector: SELF,
        scope,
        decision: Decision::BlockOnce(format!(
            "Your reply says it used {} but this session never loaded {}. Load each with the Skill tool and follow it, or remove the reference.",
            names.join(", "),
            if names.len() == 1 { "it" } else { "them" }
        )),
    }
}

/// Whether prose says its writer chose, assumed or picked something.
pub fn says_it_chose(reply: &str) -> bool {
    const VERBS: [&str; 14] = [
        "chose", "chosen", "assumed", "assuming", "picked", "decided", "opted", "went", "settled",
        "elegí", "asumí", "decidí", "opté", "escogí",
    ];
    const SUBJECTS: [&str; 7] = ["i", "i'm", "i've", "we", "we've", "we're", "i'd"];
    let lowered = reply.to_lowercase();
    let words: Vec<&str> = lowered
        .split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '’'))
        .filter(|word| !word.is_empty())
        .collect();
    words.iter().enumerate().any(|(at, word)| {
        let word = word.replace('’', "'");
        if !VERBS.contains(&word.as_str()) {
            return false;
        }
        // Spanish verbs carry their subject; English ones need a speaker
        // just before them, so a quoted "the tool picked" does not match.
        !word.is_ascii()
            || words[at.saturating_sub(2)..at]
                .iter()
                .any(|before| SUBJECTS.contains(&before.replace('’', "'").as_str()))
    })
}

/// A stop after edits whose reply says something was chosen, with no
/// decision logged. Matching prose is not exact, so this only reminds.
pub fn unrecorded_choice(situation: &Situation, events: &[Event], reply: &str) -> Verdict {
    const SELF: Detector = Detector::UnrecordedChoice;
    let scope = situation.tree_scope();
    let edited = events
        .iter()
        .any(|event| matches!(event.observation, Observation::Edit { .. }));
    let recorded = events.iter().any(|event| is_decision(&event.observation));
    if !edited
        || recorded
        || !says_it_chose(reply)
        || events.iter().any(|event| event.decided(SELF, &scope))
    {
        return Verdict::allow(SELF);
    }
    Verdict {
        detector: SELF,
        scope,
        decision: Decision::Inject(REMINDER.to_owned()),
    }
}

const REMINDER: &str = "Haydn: your last reply says you chose or assumed something, and no decision is logged. Log each reversible choice you made without asking with `haydn log \"the choice\" --kind decision --because \"the reason\" [--instead \"the alternative not taken\"]`; `haydn report` lists them for the user.";

fn is_decision(observation: &Observation) -> bool {
    matches!(
        observation,
        Observation::Journal {
            entry: EntryKind::Decision,
            ..
        }
    )
}

/// Reminders a stop left for the next hook that can reach the model: those
/// still unanswered and not yet delivered.
pub fn pending_reminders(events: &[Event]) -> Vec<Verdict> {
    let mut pending = pending_of(events, Detector::UnrecordedChoice, REMINDER, is_decision);
    pending.extend(pending_of(events, Detector::NoRecord, NO_RECORD, is_recall));
    pending
}

fn is_recall(observation: &Observation) -> bool {
    matches!(observation, Observation::Recall)
}

fn pending_of(
    events: &[Event],
    detector: Detector,
    message: &str,
    answers: fn(&Observation) -> bool,
) -> Vec<Verdict> {
    let delivered = |scope: &str| {
        events
            .iter()
            .any(|event| event.decided(detector, &format!("delivered:{scope}")))
    };
    let mut pending = Vec::new();
    for (at, event) in events.iter().enumerate() {
        let Observation::Decision {
            detector: seen,
            scope,
        } = &event.observation
        else {
            continue;
        };
        if *seen != detector || scope.starts_with("delivered:") || delivered(scope) {
            continue;
        }
        let answered = events[at..].iter().any(|later| answers(&later.observation));
        pending.push(Verdict {
            detector,
            scope: format!("delivered:{scope}"),
            decision: if answered {
                Decision::Allow
            } else {
                Decision::Inject(message.to_owned())
            },
        });
    }
    pending
}

/// Whether prose says that something was never recorded, or that there is
/// no record of it.
pub fn says_no_record(reply: &str) -> bool {
    const PHRASES: [&str; 26] = [
        "never recorded",
        "never been recorded",
        "never logged",
        "not recorded",
        "not been recorded",
        "wasn't recorded",
        "isn't recorded",
        "weren't recorded",
        "nothing recorded",
        "nothing was recorded",
        "nothing is recorded",
        "no record",
        "no records",
        "no recorded",
        "no trace of",
        "no hay registro",
        "no hay registros",
        "no existe registro",
        "no existen registros",
        "sin registro",
        "nunca se registró",
        "nunca se registro",
        "nunca fue registrado",
        "no se registró",
        "no quedó registrado",
        "no está registrado",
    ];
    let lowered = reply.to_lowercase();
    let words: Vec<&str> = lowered
        .split(|c: char| !(c.is_alphanumeric() || c == '\'' || c == '’'))
        .filter(|word| !word.is_empty())
        .collect();
    let words: Vec<String> = words.iter().map(|word| word.replace('’', "'")).collect();
    PHRASES.iter().any(|phrase| {
        let wanted: Vec<&str> = phrase.split(' ').collect();
        words.windows(wanted.len()).any(|window| {
            window
                .iter()
                .zip(&wanted)
                .all(|(seen, wanted)| seen == wanted)
        })
    })
}

const NO_RECORD: &str = "Haydn: your last reply says something was never recorded, and no `haydn recall` ran in this session. Run `haydn recall` and sweep the shared record (PRs, issues, channels, docs, error tracking, with your own tools) before saying there is no record, and keep what you find with `haydn log --kind finding --source SRC`.";

/// A reply that says nothing was recorded, in a session that did not run
/// `haydn recall`. It only reminds, once per session.
pub fn no_record(events: &[Event], reply: &str) -> Verdict {
    const SELF: Detector = Detector::NoRecord;
    const SCOPE: &str = "no-record";
    if !says_no_record(reply)
        || events.iter().any(|event| is_recall(&event.observation))
        || events.iter().any(|event| event.decided(SELF, SCOPE))
    {
        return Verdict::allow(SELF);
    }
    Verdict {
        detector: SELF,
        scope: SCOPE.to_owned(),
        decision: Decision::Inject(NO_RECORD.to_owned()),
    }
}

/// The Haydn roles a delegation can name, with the words that point to each.
const ROLES: [(&str, &[&str]); 7] = [
    ("haydn-reviewer", &["review", "audit"]),
    ("haydn-evaluator", &["evaluat", "judge", "grade"]),
    (
        "haydn-adversary",
        &["attack", "adversar", "break ", "red team", "red-team"],
    ),
    ("haydn-designer", &["design", "propos", "architect"]),
    (
        "haydn-investigator",
        &[
            "investigat",
            "research",
            "explor",
            "trace",
            "find out",
            "understand",
            "why ",
            "how does",
        ],
    ),
    ("haydn-integrator", &["integrat", "land "]),
    (
        "haydn-implementer",
        &[
            "implement",
            "fix",
            "add ",
            "build",
            "write",
            "refactor",
            "change",
            "update",
            "create",
        ],
    ),
];

/// The names of every role [`generic_delegate`] can point to.
pub fn role_names() -> impl Iterator<Item = &'static str> {
    ROLES.iter().map(|(name, _)| *name)
}

/// The role a delegation's description points to.
pub fn role_for(description: &str) -> Option<&'static str> {
    let lowered = format!("{} ", description.to_lowercase());
    ROLES
        .iter()
        .find(|(_, words)| words.iter().any(|word| lowered.contains(word)))
        .map(|(name, _)| *name)
}

/// What a delegation's launch carried, for the prompt lint (ADR 0098).
pub struct Launch<'a> {
    pub model: Option<&'a str>,
    /// Read at the hook and never kept.
    pub prompt: &'a str,
}

/// A delegation under a bound run: one launched without a Haydn role is
/// pointed to one, and one launched for a Haydn step is linted. A lint
/// warning never blocks. The role advice is given once per
/// session and role: a second delegation that fits the same role hears
/// nothing more.
pub fn generic_delegate(
    situation: &Situation,
    events: &[Event],
    subagent_type: Option<&str>,
    description: &str,
    launch: &Launch,
    earlier: &mut dyn FnMut() -> Option<String>,
) -> Verdict {
    const SELF: Detector = Detector::GenericDelegate;
    let generic = subagent_type.is_none_or(|kind| matches!(kind.trim(), "" | "general-purpose"));
    let haydn_role = subagent_type
        .is_some_and(|kind| role_names().any(|name| kind.rsplit(':').next() == Some(name)));
    let Some(run) = situation.run().filter(|_| generic || haydn_role) else {
        return Verdict::allow(SELF);
    };
    let role = role_for(description);
    let scope = format!("{}:{}", run.id, role.unwrap_or("any"));
    let mut parts = Vec::new();
    if generic && !events.iter().any(|event| event.decided(SELF, &scope)) {
        let roles = ROLES
            .iter()
            .map(|(name, _)| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let advice = match role {
            Some(role) => format!("this work fits `{role}`; launch it with that agent type"),
            None => format!("launch it with the Haydn role that fits: {roles}"),
        };
        parts.push(format!(
            "Haydn run {} is open, and this delegated agent has no Haydn role: {advice}, so it works within the run's criteria and scope.",
            run.id
        ));
    }
    let advised = !parts.is_empty();
    let warnings = protocol::lint(launch.model, launch.prompt, earlier);
    if !warnings.is_empty() {
        parts.push(format!(
            "Check this delegation before it runs: {}.",
            warnings.join("; ")
        ));
    }
    if parts.is_empty() {
        return Verdict::allow(SELF);
    }
    Verdict {
        detector: SELF,
        scope: if advised { scope } else { String::new() },
        decision: Decision::Inject(parts.join(" ")),
    }
}

/// The kinds of work that research first (ADR 0080); a oneliner is exempt.
pub fn researches_first(kind: WorkKind) -> bool {
    !matches!(kind, WorkKind::Oneliner)
}

/// Whether the journal holds a finding that names its source.
pub fn has_sourced_finding(events: &[Event]) -> bool {
    events.iter().any(|event| {
        matches!(
            &event.observation,
            Observation::Journal {
                entry: EntryKind::Finding,
                source: Some(_),
                ..
            }
        )
    })
}

/// An edit in a run of a kind that researches first, with no finding that
/// names a source recorded yet. It reminds; delivery is what refuses.
pub fn research_first(situation: &Situation, events: &[Event]) -> Verdict {
    const SELF: Detector = Detector::ResearchFirst;
    let Some(run) = situation.run() else {
        return Verdict::allow(SELF);
    };
    let edited = events
        .iter()
        .any(|event| matches!(event.observation, Observation::Edit { .. }));
    if !run.kind.is_some_and(researches_first)
        || !edited
        || has_sourced_finding(events)
        || events.iter().any(|event| event.decided(SELF, &run.id))
    {
        return Verdict::allow(SELF);
    }
    Verdict {
        detector: SELF,
        scope: run.id.clone(),
        decision: Decision::Inject(format!(
            "Haydn run {}: research first: PRs, history, comments, docs, web, and record what you find with haydn log --kind finding --source",
            run.id
        )),
    }
}

/// A correction that says what an earlier one did, on the same paths: the
/// second occurrence, which a reminder has not stopped.
pub fn repeated_correction(events: &[Event]) -> Verdict {
    const SELF: Detector = Detector::RepeatedCorrection;
    for event in events {
        let Observation::Correction {
            note,
            repeats,
            step,
            ..
        } = &event.observation
        else {
            continue;
        };
        if repeats.is_empty() || events.iter().any(|seen| seen.decided(SELF, note)) {
            continue;
        }
        // A correction about a step of a playbook asks the playbook to change.
        let playbook = step.as_ref().map_or_else(String::new, |step| {
            format!(
                " The correction names the `{}` step of the `{}` playbook: propose the change there with `haydn playbook propose {} --change replace --anchor \"{}\" --text \"TEXT\" --when \"WHEN\"` rather than another rule.",
                step.title, step.stem, step.stem, step.title
            )
        });
        return Verdict {
            detector: SELF,
            scope: note.clone(),
            decision: Decision::Inject(format!(
                "Haydn: the correction `{note}` says what `{}` said, on the same paths: this is the second time. Guidance did not stop it. Apply the `prevent` technique (load `haydn:prevent`): fix at the highest level that works (the wrong path removed, a type or lint error, a test), prove the check on the real past mistake with `haydn check VERIFIER --fault-from COMMIT`, and record the rule with `haydn rules add \"text\" --level LEVEL --check VERIFIER`.{playbook}",
                repeats.join("`, `")
            )),
        };
    }
    Verdict::allow(SELF)
}

/// A correction that restates a rule nothing enforces.
pub fn doc_only_repeat(events: &[Event]) -> Verdict {
    const SELF: Detector = Detector::DocOnlyRepeat;
    for event in events {
        let Observation::Correction {
            note,
            doc_rule: Some(rule),
            ..
        } = &event.observation
        else {
            continue;
        };
        let scope = format!("{rule}:{note}");
        if events.iter().any(|seen| seen.decided(SELF, &scope)) {
            continue;
        }
        return Verdict {
            detector: SELF,
            scope,
            decision: Decision::Inject(format!(
                "Haydn: this rule existed and nothing enforced it: raise its level in this change. The correction `{note}` restates rule `{rule}`, which is only documented. Make it a type, lint or test error, qualify the check with `haydn check VERIFIER --fault-from COMMIT`, and record it with `haydn rules add \"text\" --level LEVEL --check VERIFIER`; delivery waits for it."
            )),
        };
    }
    Verdict::allow(SELF)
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

/// A run edits agent text: say once per file that it is in scope for
/// enforce-not-prose. It only informs, and needs a bound run.
pub fn agent_text_edited(
    situation: &Situation,
    events: &[Event],
    globs: &[String],
    edited: &[String],
) -> Vec<Verdict> {
    const SELF: Detector = Detector::EnforceNotProse;
    if situation.run().is_none() {
        return Vec::new();
    }
    let mut said: BTreeSet<&str> = BTreeSet::new();
    edited
        .iter()
        .filter(|path| crate::agent_text::is_agent_text(globs, path))
        .filter(|path| !events.iter().any(|event| event.decided(SELF, path)))
        .filter(|path| said.insert(path.as_str()))
        .map(|path| Verdict {
            detector: SELF,
            scope: path.clone(),
            decision: Decision::Inject(format!("Haydn: {}", crate::agent_text::BOY_SCOUT)),
        })
        .collect()
}

/// What to say after an edit was recorded.
pub fn after_edit(situation: &Situation, events: &[Event]) -> Vec<Verdict> {
    [
        edit_without_run(situation, events),
        attack_the_premise(situation, events),
        ready_nodes(situation, events),
        research_first(situation, events),
        repeated_correction(events),
        doc_only_repeat(events),
        crate::autonomy::plateau(situation, events),
        crate::autonomy::side_fix(situation, events),
    ]
    .into_iter()
    .filter(|verdict| !verdict.allows())
    .collect()
}

/// What `references/cli.md` tells the agent about a held stop. The text is
/// kept here, beside the detector that keeps the promise, and a test reads
/// the shipped reference for it, so prose and behavior cannot drift apart.
pub const HOLD_RULE: &str = "A stop is held at most once for each run, tree and next action. When the next action is unchanged since that hold, or `continue` already reported it `repeated`, the stop passes with a `systemMessage` that names what is pending, once. A delegated agent's stop is held only for the nodes and slots whose lease it holds, never for the run's gates.";

/// Who takes the next step of a hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Acts {
    /// The agent can: the hold names the command.
    Agent,
    /// `continue` already reported the step repeated: it waits on something
    /// outside this session, and nothing the agent runs moves it.
    Waits,
}

/// What holds a stop: the next action of a run's unmet gates, or of what a
/// delegated agent holds the lease for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hold {
    pub run: String,
    /// The next action, as a value that stays the same while it does.
    pub next: String,
    /// What is unmet, in a few words.
    pub summary: String,
    /// The step an agent that can take it takes, in words.
    pub step: String,
    /// The hold's words for an agent that can take the step.
    pub reason: String,
    /// What is pending, in plain words for the person the host shows a
    /// passing stop to: no identifier, command or internal name.
    pub told: String,
    pub acts: Acts,
    /// What the run's record calls for and the run was not told yet; the
    /// hold that blocks says it, and the caller marks it told (`triggers`).
    pub guidance: Vec<crate::triggers::Condition>,
}

/// A stop held for a [`Hold`]. It blocks at most once for each run, tree and
/// next action. When the step was already tried, or is unchanged since the
/// last hold, the stop passes with one message naming what is pending, and
/// nothing after it: an agent is never held, or
/// told, again for what it cannot move.
pub fn delivery_hold(situation: &Situation, events: &[Event], hold: &Hold) -> Verdict {
    hold_or_release(situation, events, hold, true)
}

/// [`delivery_hold`], which blocks only when `may_block`: a stop the turn has
/// already held passes with the message of the person's, and blocks no more.
fn hold_or_release(
    situation: &Situation,
    events: &[Event],
    hold: &Hold,
    may_block: bool,
) -> Verdict {
    const SELF: Detector = Detector::DeliveryHold;
    let held = format!("{}:{}:{}", hold.run, situation.tree_scope(), hold.next);
    let released = format!("release:{held}");
    let said = match &hold.acts {
        Acts::Agent if may_block && !events.iter().any(|event| event.decided(SELF, &held)) => {
            let told = hold
                .guidance
                .iter()
                .map(|condition| condition.row().guidance);
            return Verdict {
                detector: SELF,
                scope: held,
                decision: Decision::BlockOnce(
                    std::iter::once(hold.reason.as_str())
                        .chain(told)
                        .collect::<Vec<_>>()
                        .join(" "),
                ),
            };
        }
        // The host shows a passing stop to the person, not the agent: it is
        // said in their words, with nothing of Haydn's inside.
        Acts::Agent => format!(
            "Haydn: {} The agent stopped without taking the next step.",
            hold.told
        ),
        Acts::Waits => format!(
            "Haydn: {} It is waiting on something outside this session.",
            hold.told
        ),
    };
    if events.iter().any(|event| event.decided(SELF, &released)) {
        return Verdict::allow(SELF);
    }
    Verdict {
        detector: SELF,
        scope: released,
        decision: Decision::Release(said),
    }
}

/// What to say when the agent stops. The blocks are the detectors that
/// hold the stop, once each; the injects wait for a hook that can reach
/// the model, because a stop that is not held ends the turn.
pub fn at_stop(
    situation: &Situation,
    events: &[Event],
    reply: Option<&str>,
    shipped: Option<&[String]>,
    hold: Option<&Hold>,
) -> Vec<Verdict> {
    let reply = reply.unwrap_or_default();
    // A turn holds one stop: what is due now is said together in that one
    // hold, and a later stop of the same turn is not held for it again.
    let may_block = held_this_turn(events).is_none_or(|turn| {
        !events
            .iter()
            .any(|event| event.decided(Detector::StopHeld, &turn))
    });
    let verdicts = [
        hold.map_or_else(
            || Verdict::allow(Detector::DeliveryHold),
            |hold| hold_or_release(situation, events, hold, may_block),
        ),
        missing_evaluation(situation, events),
        stale_report(situation, events),
        cited_without_loading(events, reply, shipped),
        unrecorded_choice(situation, events, reply),
        no_record(events, reply),
        crate::autonomy::unattended_stop(situation, events),
    ];
    verdicts
        .into_iter()
        .filter(|verdict| !verdict.allows())
        .filter(|verdict| may_block || !matches!(verdict.decision, Decision::BlockOnce(_)))
        .collect()
}

/// The scope that stands for the user's current turn, when the host reports
/// the user's turns: a stop held in it is the turn's one hold.
pub fn held_this_turn(events: &[Event]) -> Option<String> {
    crate::autonomy::turn(events).map(|turn| format!("turn:{turn}"))
}

/// A text the host shows the person holds nothing of Haydn's: no command,
/// no quoted name, no identifier and no internal state name.
#[cfg(test)]
pub(crate) fn assert_plain(text: &str) {
    assert!(
        !text.contains('`'),
        "a quoted name reaches the person: {text}"
    );
    assert!(
        !text.to_lowercase().contains("haydn "),
        "a command reaches the person: {text}"
    );
    for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-')) {
        assert!(
            !word.contains('_'),
            "an internal name reaches the person: {word} in {text}"
        );
        let hex = word.chars().filter(char::is_ascii_hexdigit).count();
        assert!(
            hex < 8
                || word
                    .chars()
                    .any(|c| c.is_ascii_alphabetic() && !c.is_ascii_hexdigit()),
            "an identifier reaches the person: {word} in {text}"
        );
        assert!(
            !(word.contains('-') && word.chars().any(|c| c.is_ascii_digit())),
            "an identifier reaches the person: {word} in {text}"
        );
    }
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

    fn edit(path: &str, attempts: Option<u32>) -> Event {
        event(Observation::Edit {
            paths: vec![path.to_owned()],
            attempts,
            agent: None,
        })
    }

    fn skill(name: &str) -> Event {
        event(Observation::Skill {
            name: name.to_owned(),
        })
    }

    fn reported(tree: &str) -> Event {
        Event {
            tree: Some(tree.to_owned()),
            ..event(Observation::Report)
        }
    }

    fn decided(detector: Detector, scope: &str) -> Event {
        event(Observation::Decision {
            detector,
            scope: scope.to_owned(),
        })
    }

    fn criterion(id: &str, met: bool, failed: &[(u32, &str)]) -> CriterionFacts {
        CriterionFacts {
            id: id.to_owned(),
            met,
            failed: failed
                .iter()
                .map(|(ordinal, id)| FailedAttempt {
                    ordinal: *ordinal,
                    id: (*id).to_owned(),
                })
                .collect(),
        }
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
            Decision::Inject(text) | Decision::BlockOnce(text) | Decision::Release(text) => text,
            Decision::Allow => "",
        }
    }

    #[test]
    fn two_distinct_edited_files_without_a_run_inject_once() {
        let none = with(Binding::None, None);
        let one = [edit("a.rs", None), edit("a.rs", None)];
        assert!(edit_without_run(&none, &one).allows());
        let two = [edit("a.rs", None), edit("b.rs", None)];
        let verdict = edit_without_run(&none, &two);
        assert!(matches!(verdict.decision, Decision::Inject(_)));
        assert!(message(&verdict).contains("`haydn start`"));
        assert!(message(&verdict).contains("a.rs, b.rs"));
        assert_eq!(verdict, edit_without_run(&none, &two));
        let told = [
            two[0].clone(),
            two[1].clone(),
            decided(Detector::EditWithoutRun, REPO),
        ];
        assert!(edit_without_run(&none, &told).allows());
    }

    #[test]
    fn edits_elsewhere_or_under_a_run_or_outside_a_repository_stay_quiet() {
        let two = [edit("a.rs", None), edit("b.rs", None)];
        let ambiguous = with(Binding::Ambiguous, None);
        assert!(edit_without_run(&ambiguous, &two).allows());
        assert!(edit_without_run(&bound(vec![], false, "t"), &two).allows());
        let outside = Situation {
            repo: None,
            ..with(Binding::None, None)
        };
        assert!(edit_without_run(&outside, &two).allows());
        let other = Event {
            repo: Some("/other".to_owned()),
            ..edit("b.rs", None)
        };
        assert!(edit_without_run(&with(Binding::None, None), &[two[0].clone(), other]).allows());
    }

    #[test]
    fn a_third_edit_after_two_failures_with_edits_between_attacks_the_premise() {
        let failed = [(0, "att-a"), (2, "att-b")];
        let situation = bound(vec![criterion("c1", false, &failed)], false, "t");
        // Edits at run clocks 1 (between the attempts) and 3 (after both).
        let events = [edit("a.rs", Some(1)), edit("a.rs", Some(3))];
        let verdict = attack_the_premise(&situation, &events);
        let Decision::Inject(text) = &verdict.decision else {
            panic!("{verdict:?}");
        };
        assert!(text.contains("att-a") && text.contains("att-b") && text.contains("c1"));
        assert_eq!(verdict.scope, "c1:att-a:att-b");
        assert_eq!(verdict, attack_the_premise(&situation, &events));
        let told = [
            events[0].clone(),
            events[1].clone(),
            decided(Detector::AttackThePremise, "c1:att-a:att-b"),
        ];
        assert!(attack_the_premise(&situation, &told).allows());
    }

    #[test]
    fn the_premise_is_left_alone_without_edits_between_or_after() {
        let failed = [(0, "att-a"), (2, "att-b")];
        let situation = bound(vec![criterion("c1", false, &failed)], false, "t");
        // No edit between the attempts: both failures saw the same tree.
        assert!(attack_the_premise(&situation, &[edit("a.rs", Some(3))]).allows());
        // The latest edit is not after the second failure.
        assert!(
            attack_the_premise(&situation, &[edit("a.rs", Some(1)), edit("a.rs", Some(2))])
                .allows()
        );
        // One failure is not two.
        let once = bound(vec![criterion("c1", false, &[(0, "att-a")])], false, "t");
        assert!(
            attack_the_premise(&once, &[edit("a.rs", Some(1)), edit("a.rs", Some(3))]).allows()
        );
        // Edits recorded without a run carry no clock.
        assert!(attack_the_premise(&situation, &[edit("a.rs", None), edit("a.rs", None)]).allows());
        // The failures belong to different criteria.
        let split = bound(
            vec![
                criterion("c1", false, &[(0, "att-a")]),
                criterion("c2", false, &[(2, "att-b")]),
            ],
            false,
            "t",
        );
        assert!(
            attack_the_premise(&split, &[edit("a.rs", Some(1)), edit("a.rs", Some(3))]).allows()
        );
    }

    #[test]
    fn a_stop_with_every_criterion_met_and_no_evaluation_blocks_once_per_tree() {
        let met = bound(
            vec![criterion("c1", true, &[]), criterion("c2", true, &[])],
            false,
            "tree-1",
        );
        let verdict = missing_evaluation(&met, &[]);
        assert!(matches!(verdict.decision, Decision::BlockOnce(_)));
        assert!(message(&verdict).contains("haydn evaluate prepare --run run-1"));
        assert!(message(&verdict).contains("haydn-evaluator"));
        assert_eq!(verdict, missing_evaluation(&met, &[]));
        let told = [decided(Detector::MissingEvaluation, "tree-1")];
        assert!(missing_evaluation(&met, &told).allows());
        let moved = bound(vec![criterion("c1", true, &[])], false, "tree-2");
        assert!(!missing_evaluation(&moved, &told).allows());
    }

    #[test]
    fn evaluation_is_not_missing_when_recorded_or_a_criterion_is_open_or_none_exist() {
        let evaluated = bound(vec![criterion("c1", true, &[])], true, "t");
        assert!(missing_evaluation(&evaluated, &[]).allows());
        let open = bound(
            vec![criterion("c1", true, &[]), criterion("c2", false, &[])],
            false,
            "t",
        );
        assert!(missing_evaluation(&open, &[]).allows());
        assert!(missing_evaluation(&bound(vec![], false, "t"), &[]).allows());
        assert!(missing_evaluation(&with(Binding::None, Some("t")), &[]).allows());
    }

    #[test]
    fn a_stop_without_a_report_for_the_current_tree_blocks_once() {
        let situation = bound(vec![criterion("c1", false, &[])], false, "tree-1");
        let verdict = stale_report(&situation, &[reported("tree-0")]);
        assert!(matches!(verdict.decision, Decision::BlockOnce(_)));
        assert!(message(&verdict).contains("haydn report --run run-1"));
        assert_eq!(verdict, stale_report(&situation, &[reported("tree-0")]));
        assert!(!stale_report(&situation, &[]).allows());
        assert!(stale_report(&situation, &[reported("tree-0"), reported("tree-1")]).allows());
        // Only the latest report counts.
        assert!(!stale_report(&situation, &[reported("tree-1"), reported("tree-0")]).allows());
        let told = [decided(Detector::StaleReport, "tree-1")];
        assert!(stale_report(&situation, &told).allows());
    }

    #[test]
    fn a_report_is_not_owed_without_criteria_changes_or_a_tree() {
        assert!(stale_report(&bound(vec![], false, "tree-1"), &[]).allows());
        let unchanged = bound(vec![criterion("c1", false, &[])], false, "base");
        assert!(stale_report(&unchanged, &[]).allows());
        let untaken = with(
            Binding::Bound(run(vec![criterion("c1", false, &[])], false)),
            None,
        );
        assert!(stale_report(&untaken, &[]).allows());
        assert!(stale_report(&with(Binding::None, Some("t")), &[]).allows());
    }

    #[test]
    fn replies_name_skills_by_the_three_patterns_only_as_whole_words() {
        let reply = "Used `haydn:build`, then haydn-review and (principle-simplicity). \
            See crates/haydn-core/src, haydn_core, my-haydn-x and haydn: nothing. \
            Again haydn:build and haydn-evaluator.";
        assert_eq!(
            cited_skills(reply),
            [
                "haydn:build",
                "haydn-review",
                "principle-simplicity",
                "haydn-evaluator"
            ]
        );
        assert_eq!(skill_key("haydn:build"), "build");
        assert_eq!(skill_key("haydn-build"), "build");
        assert_eq!(skill_key("principle-simplicity"), "principle-simplicity");
        assert_eq!(skill_key("build"), "build");
    }

    #[test]
    fn a_reply_citing_a_shipped_skill_never_loaded_blocks_once() {
        let shipped: Vec<String> = ["build", "review", "principle-simplicity", "haydn"]
            .map(str::to_owned)
            .into();
        let reply = "I followed haydn:build and principle-simplicity; haydn-core is a crate.";
        let verdict = cited_without_loading(&[skill("haydn:review")], reply, Some(&shipped));
        let Decision::BlockOnce(text) = &verdict.decision else {
            panic!("{verdict:?}");
        };
        assert!(text.contains("`haydn:build`") && text.contains("`principle-simplicity`"));
        assert!(!text.contains("haydn-core") && !text.contains("haydn:review"));
        assert_eq!(
            verdict,
            cited_without_loading(&[skill("haydn:review")], reply, Some(&shipped))
        );
        // A load under another spelling counts, and so does a loaded set.
        let loaded = [skill("build"), skill("principle-simplicity")];
        assert!(cited_without_loading(&loaded, reply, Some(&shipped)).allows());
        let told = [decided(Detector::CitedWithoutLoading, &verdict.scope)];
        assert!(cited_without_loading(&told, reply, Some(&shipped)).allows());
        // Without the plugin's skills nothing can be said.
        assert!(cited_without_loading(&[], reply, None).allows());
    }

    #[test]
    fn a_skill_is_held_once_for_the_session_whatever_the_tree_and_a_new_one_is_held_alone() {
        let shipped: Vec<String> = ["build", "review"].map(str::to_owned).into();
        let first = cited_without_loading(&[], "I used haydn:build.", Some(&shipped));
        assert_eq!(
            first.scope, "build",
            "the scope names the skill, not a tree"
        );
        let told = [decided(Detector::CitedWithoutLoading, &first.scope)];
        // The same skill passes in a later reply, described again or cited again.
        for later in ["haydn:build again.", "haydn-build is described here."] {
            assert!(
                cited_without_loading(&told, later, Some(&shipped)).allows(),
                "{later}"
            );
        }
        // Another skill is its own first mention, and the held one is not named again.
        let second = cited_without_loading(
            &told,
            "I followed haydn:build and haydn:review.",
            Some(&shipped),
        );
        let Decision::BlockOnce(text) = &second.decision else {
            panic!("{second:?}");
        };
        assert!(
            text.contains("`haydn:review`") && !text.contains("`haydn:build`"),
            "{text}"
        );
        assert_eq!(second.scope, "review");
        // Two at once are told together and then both are done.
        let both = cited_without_loading(&[], "I used haydn:review, haydn:build", Some(&shipped));
        assert_eq!(both.scope, "build,review");
        let told = [decided(Detector::CitedWithoutLoading, &both.scope)];
        assert!(
            cited_without_loading(&told, "I used haydn:review, haydn:build", Some(&shipped))
                .allows()
        );
    }

    #[test]
    fn a_decision_has_a_scope_that_holds_when_the_working_tree_cannot_be_read() {
        let shipped: Vec<String> = ["build"].map(str::to_owned).into();
        let reply = "I chose to follow haydn:build.";
        // No tree, with or without a checkout: the bare repository of the session that found this.
        for (repo, tree) in [(Some("/bare"), None), (None, None)] {
            let situation = Situation {
                repo: repo.map(str::to_owned),
                tree: tree.map(str::to_owned),
                binding: Binding::Bound(run(vec![criterion("c1", true, &[])], false)),
            };
            let edited = [edit("a.rs", None)];
            let mut events = edited.to_vec();
            let spoken = at_stop(&situation, &events, Some(reply), Some(&shipped), None);
            assert_eq!(
                spoken.iter().map(|v| v.detector).collect::<Vec<_>>(),
                [
                    Detector::MissingEvaluation,
                    Detector::CitedWithoutLoading,
                    Detector::UnrecordedChoice
                ]
            );
            for verdict in &spoken {
                assert!(!verdict.scope.is_empty(), "{verdict:?} has no scope");
                events.push(decided(verdict.detector, &verdict.scope));
            }
            // Each spoke once: the same stop is let through.
            let again = at_stop(&situation, &events, Some(reply), Some(&shipped), None);
            assert!(again.is_empty(), "{repo:?}: {again:?}");
        }
    }

    fn hold(acts: Acts) -> Hold {
        Hold {
            run: "run-1".to_owned(),
            next: "reconcile".to_owned(),
            summary: "unmet delivery gates criteria L1 (criterion_unverified)".to_owned(),
            step: "`haydn coordinator` with its request on stdin".to_owned(),
            reason: "haydn run run-1 has unmet delivery gates. Next action: reconcile".to_owned(),
            told: "The work is not ready to deliver: 1 check has not passed on the latest version."
                .to_owned(),
            acts,
            guidance: Vec::new(),
        }
    }

    #[test]
    fn a_hold_that_blocks_says_what_the_run_is_due_and_a_release_does_not() {
        let due = Hold {
            guidance: vec![crate::triggers::Condition::Target],
            ..hold(Acts::Agent)
        };
        let situation = Situation {
            repo: Some(REPO.to_owned()),
            tree: Some("t1".to_owned()),
            binding: Binding::None,
        };
        let blocked = delivery_hold(&situation, &[], &due);
        let Decision::BlockOnce(text) = &blocked.decision else {
            panic!("{blocked:?}");
        };
        assert!(
            text.starts_with(&due.reason) && text.contains("haydn:arena"),
            "{text}"
        );
        let events = [decided(Detector::DeliveryHold, &blocked.scope)];
        let released = delivery_hold(&situation, &events, &due);
        assert!(
            matches!(&released.decision, Decision::Release(said) if !said.contains("haydn:arena"))
        );
        let plain = delivery_hold(&situation, &[], &hold(Acts::Agent));
        assert_eq!(
            plain.decision,
            Decision::BlockOnce(hold(Acts::Agent).reason)
        );
    }

    fn say(verdict: &Verdict) -> &str {
        match &verdict.decision {
            Decision::BlockOnce(text) | Decision::Release(text) => text,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_hold_blocks_once_for_a_run_tree_and_next_action_then_releases_once() {
        let situation = with(Binding::None, Some("t1"));
        let pending = hold(Acts::Agent);
        let first = delivery_hold(&situation, &[], &pending);
        assert!(
            matches!(first.decision, Decision::BlockOnce(_)),
            "{first:?}"
        );
        assert_eq!(first.scope, "run-1:t1:reconcile");
        // The agent stops again with nothing changed: released, with what and who, once.
        let mut events = vec![decided(first.detector, &first.scope)];
        let second = delivery_hold(&situation, &events, &pending);
        let Decision::Release(text) = &second.decision else {
            panic!("{second:?}");
        };
        // The host shows it to the person: what is pending, in their words.
        assert!(
            text.contains("not ready to deliver") && text.contains("without taking the next step"),
            "{text}"
        );
        assert_plain(text);
        events.push(decided(second.detector, &second.scope));
        assert!(delivery_hold(&situation, &events, &pending).allows());
        // A tree that moved, or another next action, is a new situation: held once more.
        let moved = with(Binding::None, Some("t2"));
        assert!(matches!(
            delivery_hold(&moved, &events, &pending).decision,
            Decision::BlockOnce(_)
        ));
        let other = Hold {
            next: "deliver".to_owned(),
            ..pending.clone()
        };
        assert!(matches!(
            delivery_hold(&situation, &events, &other).decision,
            Decision::BlockOnce(_)
        ));
        // Another run's hold is not this one's.
        let elsewhere = Hold {
            run: "run-2".to_owned(),
            ..pending
        };
        assert!(matches!(
            delivery_hold(&situation, &events, &elsewhere).decision,
            Decision::BlockOnce(_)
        ));
    }

    #[test]
    #[should_panic(expected = "reaches the person")]
    fn the_release_a_person_was_shown_before_held_haydn_internals() {
        assert_plain(
            "Haydn run 0a1b2c3d-4e5f: unmet delivery gates: `L1` has no passing verification. `haydn continue` reported the next step repeated.",
        );
    }

    #[test]
    fn a_step_that_waits_outside_the_session_never_blocks() {
        let situation = with(Binding::None, None);
        let verdict = delivery_hold(&situation, &[], &hold(Acts::Waits));
        let Decision::Release(text) = &verdict.decision else {
            panic!("{verdict:?}");
        };
        assert!(!verdict.scope.is_empty());
        assert!(
            text.contains("not ready to deliver") && text.contains("outside this session"),
            "{text}"
        );
        assert_plain(text);
        // Said once, then silent, held or not before.
        let told = [decided(verdict.detector, &verdict.scope)];
        assert!(delivery_hold(&situation, &told, &hold(Acts::Waits)).allows());
    }

    #[test]
    fn the_shipped_reference_states_the_rule_the_hold_keeps() {
        let reference = include_str!("../../../plugin/references/cli.md");
        assert!(
            reference.contains(HOLD_RULE),
            "plugin/references/cli.md must carry detect::HOLD_RULE verbatim"
        );
    }

    #[test]
    fn a_hold_scope_is_never_empty_even_with_no_tree_and_no_checkout() {
        let nowhere = Situation {
            repo: None,
            ..with(Binding::None, None)
        };
        let verdict = delivery_hold(&nowhere, &[], &hold(Acts::Agent));
        assert_eq!(verdict.scope, "run-1:unreadable:reconcile");
        let bare = with(Binding::None, None);
        assert_eq!(bare.tree_scope(), "checkout:/r");
    }

    #[test]
    fn what_a_stop_says_never_tells_the_user_or_operator_to_run_anything() {
        // The agent runs every command; the user is asked nothing.
        let situation = with(Binding::None, Some("t"));
        let mut said = vec![
            say(&delivery_hold(&situation, &[], &hold(Acts::Waits))).to_owned(),
            say(&delivery_hold(&situation, &[], &hold(Acts::Agent))).to_owned(),
        ];
        let told = [decided(Detector::DeliveryHold, "run-1:t:reconcile")];
        said.push(say(&delivery_hold(&situation, &told, &hold(Acts::Agent))).to_owned());
        let met = bound(vec![criterion("c1", true, &[])], false, "t");
        said.push(say(&missing_evaluation(&met, &[])).to_owned());
        for text in said {
            let lowered = text.to_lowercase();
            for banned in [
                "ask the operator",
                "operator command",
                "the operator runs",
                "run it themselves",
                "user can run",
                "user runs",
                "ask the user",
                "approv",
            ] {
                assert!(!lowered.contains(banned), "`{banned}` in: {text}");
            }
        }
    }

    /// A delegation with a model and a clean prompt, so only the role matters.
    fn delegate(situation: &Situation, kind: Option<&str>, description: &str) -> Verdict {
        let launch = Launch {
            model: Some("opus"),
            prompt: "Do the task.",
        };
        generic_delegate(situation, &[], kind, description, &launch, &mut || None)
    }

    #[test]
    fn a_haydn_role_launch_is_linted_and_only_warned() {
        let situation = bound(vec![], false, "t");
        let run = |kind: Option<&str>, model, prompt: &str| {
            let launch = Launch { model, prompt };
            generic_delegate(&situation, &[], kind, "Review", &launch, &mut || None)
        };
        assert!(run(Some("haydn:haydn-reviewer"), Some("opus"), "Review it.").allows());
        let unmodeled = run(Some("haydn-reviewer"), None, "Review it.");
        assert!(message(&unmodeled).contains("no model"));
        assert!(matches!(unmodeled.decision, Decision::Inject(_)));
        let leading = run(
            Some("haydn-reviewer"),
            Some("opus"),
            "Review it. Don't flag naming.",
        );
        assert!(message(&leading).contains("prejudges"));
        // Not a Haydn step: no lint.
        assert!(run(Some("Explore"), None, "don't flag").allows());
    }

    #[test]
    fn the_same_delegation_advice_is_given_once_per_session() {
        let situation = bound(vec![], false, "t");
        let launch = Launch {
            model: Some("opus"),
            prompt: "",
        };
        let said = |events: &[Event], description: &str| {
            generic_delegate(&situation, events, None, description, &launch, &mut || None)
        };
        let first = said(&[], "Review the diff");
        assert!(!first.allows());
        let told = [decided(Detector::GenericDelegate, &first.scope)];
        assert!(said(&told, "Audit the diff").allows());
        // Advice for another role is new.
        assert!(!said(&told, "Fix the parser").allows());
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
    fn a_generic_delegate_under_a_run_is_pointed_to_a_role() {
        let situation = bound(vec![], false, "t");
        for kind in [None, Some("general-purpose"), Some("")] {
            let verdict = delegate(&situation, kind, "Review the diff for regressions");
            assert!(message(&verdict).contains("`haydn-reviewer`"), "{kind:?}");
            assert!(matches!(verdict.decision, Decision::Inject(_)));
            // The advice is kept per run and role, so it is not repeated.
            assert_eq!(verdict.scope, "run-1:haydn-reviewer");
        }
        assert!(
            message(&delegate(&situation, None, "Fix the parser")).contains("`haydn-implementer`")
        );
        assert!(message(&delegate(&situation, None, "hello")).contains("`haydn-investigator`"));
        assert!(delegate(&situation, Some("haydn-reviewer"), "review").allows());
        assert!(delegate(&situation, Some("Explore"), "find files").allows());
        assert!(delegate(&with(Binding::None, None), None, "review").allows());
        assert!(delegate(&with(Binding::Ambiguous, None), None, "review").allows());
    }

    #[test]
    fn every_role_the_detector_names_is_distinct() {
        let names: BTreeSet<_> = role_names().collect();
        assert_eq!(names.len(), ROLES.len());
        assert!(names.iter().all(|name| name.starts_with("haydn-")));
    }

    #[test]
    fn prose_that_chose_or_assumed_is_recognized() {
        for yes in [
            "I chose the smaller option.",
            "I've assumed UTC here.",
            "We decided to keep the old flag.",
            "Assuming that, I went with a map.",
            "Since I picked sqlite, no migration is needed.",
            "Elegí la opción más simple.",
            "I'm assuming the store exists.",
        ] {
            assert!(says_it_chose(yes), "{yes}");
        }
        for no in [
            "The tool picked a default.",
            "Done. All checks pass.",
            "Which approach should we use?",
            "The user decided earlier.",
            "",
        ] {
            assert!(!says_it_chose(no), "{no}");
        }
    }

    #[test]
    fn enabled_graph_nodes_are_named_once_for_each_set() {
        let mut facts = run(Vec::new(), false);
        let none = Situation {
            repo: Some(REPO.to_owned()),
            tree: None,
            binding: Binding::Bound(facts.clone()),
        };
        assert!(ready_nodes(&none, &[]).allows());
        facts.ready = vec!["n2".to_owned(), "n3".to_owned()];
        let ready = Situation {
            binding: Binding::Bound(facts),
            ..none
        };
        let verdict = ready_nodes(&ready, &[]);
        let Decision::Inject(text) = &verdict.decision else {
            panic!("an inject, got {:?}", verdict.decision);
        };
        assert!(text.contains("n2, n3") && text.contains("haydn graph next"));
        assert_eq!(verdict.scope, "n2,n3");
        // Said once for this set; a different set is said again.
        assert!(ready_nodes(&ready, &[decided(Detector::ReadyNodes, "n2,n3")]).allows());
        assert!(!ready_nodes(&ready, &[decided(Detector::ReadyNodes, "n2")]).allows());
        // It rides along after an edit, and no run, no nudge.
        assert_eq!(after_edit(&ready, &[edit("a.rs", None)]).len(), 1);
        let unbound = Situation {
            binding: Binding::None,
            ..ready
        };
        assert!(ready_nodes(&unbound, &[]).allows());
    }

    #[test]
    fn an_unrecorded_choice_after_edits_only_reminds_and_only_once() {
        let situation = with(Binding::None, Some("t"));
        let edits = [edit("a.rs", None)];
        let reply = "I chose to keep the old flag.";
        let verdict = unrecorded_choice(&situation, &edits, reply);
        assert!(matches!(verdict.decision, Decision::Inject(_)));
        assert!(message(&verdict).contains("haydn log"));
        assert!(message(&verdict).contains("--kind decision"));
        assert_eq!(verdict, unrecorded_choice(&situation, &edits, reply));
        assert!(unrecorded_choice(&situation, &[], reply).allows());
        assert!(unrecorded_choice(&situation, &edits, "All done.").allows());
        let recorded = [
            edits[0].clone(),
            event(Observation::Journal {
                entry: EntryKind::Decision,
                text: "keep the flag".to_owned(),
                because: Some("callers use it".to_owned()),
                instead: None,
                source: None,
                attached: Attached::default(),
                tag: None,
                hypothesis: None,
            }),
        ];
        assert!(unrecorded_choice(&situation, &recorded, reply).allows());
        // A note or a finding is not a decision.
        let noted = [
            edits[0].clone(),
            event(Observation::Journal {
                entry: EntryKind::Note,
                text: "keep the flag".to_owned(),
                because: None,
                instead: None,
                source: None,
                attached: Attached::default(),
                tag: None,
                hypothesis: None,
            }),
        ];
        assert!(!unrecorded_choice(&situation, &noted, reply).allows());
        let told = [edits[0].clone(), decided(Detector::UnrecordedChoice, "t")];
        assert!(unrecorded_choice(&situation, &told, reply).allows());
    }

    #[test]
    fn a_stop_reminder_waits_for_the_next_hook_and_is_delivered_once() {
        let left = [decided(Detector::UnrecordedChoice, "t")];
        let [reminder] = pending_reminders(&left).try_into().unwrap();
        assert!(matches!(reminder.decision, Decision::Inject(_)));
        assert_eq!(reminder.scope, "delivered:t");
        let delivered = [
            left[0].clone(),
            decided(Detector::UnrecordedChoice, "delivered:t"),
        ];
        assert!(pending_reminders(&delivered).is_empty());
        // A decision logged since the stop answers it.
        let answered = [
            left[0].clone(),
            event(Observation::Journal {
                entry: EntryKind::Decision,
                text: "c".to_owned(),
                because: Some("b".to_owned()),
                instead: None,
                source: None,
                attached: Attached::default(),
                tag: None,
                hypothesis: None,
            }),
        ];
        assert!(pending_reminders(&answered).iter().all(Verdict::allows));
        assert!(pending_reminders(&[]).is_empty());
    }

    #[test]
    fn the_stop_and_edit_aggregates_keep_only_what_speaks() {
        let situation = bound(vec![criterion("c1", true, &[])], false, "tree-1");
        let verdicts = at_stop(&situation, &[reported("tree-1")], Some("done"), None, None);
        assert_eq!(
            verdicts.iter().map(|v| v.detector).collect::<Vec<_>>(),
            [Detector::MissingEvaluation]
        );
        let none = with(Binding::None, None);
        assert!(after_edit(&none, &[edit("a.rs", None)]).is_empty());
        assert_eq!(
            after_edit(&none, &[edit("a.rs", None), edit("b.rs", None)]).len(),
            1
        );
    }

    fn finding(source: Option<&str>) -> Event {
        event(Observation::Journal {
            entry: EntryKind::Finding,
            text: "the retry lives in the client".to_owned(),
            because: None,
            instead: None,
            attached: Attached::default(),
            tag: None,
            hypothesis: None,
            source: source.map(str::to_owned),
        })
    }

    fn of_kind(kind: Option<WorkKind>) -> Situation {
        let mut facts = run(vec![], false);
        facts.kind = kind;
        with(Binding::Bound(facts), Some("t"))
    }

    #[test]
    fn an_edit_before_any_sourced_finding_says_to_research_first_once() {
        let edits = [edit("a.rs", None)];
        for kind in [
            WorkKind::Bugfix,
            WorkKind::Feature,
            WorkKind::Refactor,
            WorkKind::Perf,
        ] {
            let situation = of_kind(Some(kind));
            let verdict = research_first(&situation, &edits);
            assert!(matches!(verdict.decision, Decision::Inject(_)), "{kind:?}");
            assert!(
                message(&verdict).contains("research first: PRs, history, comments, docs, web")
            );
            assert!(message(&verdict).contains("haydn log --kind finding --source"));
            assert_eq!(verdict.scope, "run-1");
            let told = [edits[0].clone(), decided(Detector::ResearchFirst, "run-1")];
            assert!(research_first(&situation, &told).allows());
        }
    }

    #[test]
    fn research_is_left_alone_for_a_oneliner_a_kindless_run_or_a_sourced_finding() {
        let edits = [edit("a.rs", None)];
        assert!(research_first(&of_kind(Some(WorkKind::Oneliner)), &edits).allows());
        assert!(research_first(&of_kind(None), &edits).allows());
        assert!(research_first(&with(Binding::None, None), &edits).allows());
        let situation = of_kind(Some(WorkKind::Bugfix));
        assert!(research_first(&situation, &[]).allows());
        let sourced = [finding(Some("src/a.rs:3")), edits[0].clone()];
        assert!(research_first(&situation, &sourced).allows());
        // A finding with no source is not research.
        let bare = [finding(None), edits[0].clone()];
        assert!(!research_first(&situation, &bare).allows());
    }

    fn corrected(note: &str, repeats: &[&str], doc_rule: Option<&str>) -> Event {
        event(Observation::Correction {
            note: note.to_owned(),
            repeats: repeats.iter().map(|id| (*id).to_owned()).collect(),
            doc_rule: doc_rule.map(str::to_owned),
            step: None,
        })
    }

    #[test]
    fn a_repeated_correction_names_both_and_points_to_prevent_once() {
        assert!(repeated_correction(&[corrected("two", &[], None)]).allows());
        let events = [corrected("two", &["one"], None)];
        let verdict = repeated_correction(&events);
        assert!(matches!(verdict.decision, Decision::Inject(_)));
        let text = message(&verdict);
        assert!(text.contains("`two`") && text.contains("`one`"));
        assert!(text.contains("haydn:prevent") && text.contains("--fault-from"));
        assert_eq!(verdict.scope, "two");
        let told = [
            events[0].clone(),
            decided(Detector::RepeatedCorrection, "two"),
        ];
        assert!(repeated_correction(&told).allows());
    }

    #[test]
    fn a_repeated_correction_about_a_playbook_step_proposes_the_change_there() {
        let step = crate::playbook::step_named("Always Reproduce it before you touch the code")
            .expect("a bundled step");
        let named = event(Observation::Correction {
            note: "two".to_owned(),
            repeats: vec!["one".to_owned()],
            doc_rule: None,
            step: Some(step),
        });
        let verdict = repeated_correction(&[named]);
        let text = message(&verdict);
        assert!(
            text.contains("haydn playbook propose bugfix --change replace"),
            "{text}"
        );
        assert!(text.contains("\"Reproduce it\""), "{text}");
        // One that names no step keeps to the prevent technique alone.
        let verdict = repeated_correction(&[corrected("two", &["one"], None)]);
        let plain = message(&verdict);
        assert!(!plain.contains("playbook propose"), "{plain}");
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
    fn a_correction_of_a_doc_only_rule_says_nothing_enforced_it() {
        assert!(doc_only_repeat(&[corrected("two", &["one"], None)]).allows());
        let events = [corrected("two", &[], Some("abc"))];
        let verdict = doc_only_repeat(&events);
        assert!(
            message(&verdict).contains(
                "this rule existed and nothing enforced it: raise its level in this change"
            )
        );
        assert_eq!(verdict.scope, "abc:two");
        let told = [
            events[0].clone(),
            decided(Detector::DocOnlyRepeat, "abc:two"),
        ];
        assert!(doc_only_repeat(&told).allows());
    }

    #[test]
    fn prose_that_says_nothing_was_recorded_is_recognized() {
        for said in [
            "That was never recorded anywhere.",
            "There is no record of that decision.",
            "I found no records for this.",
            "Nothing was recorded about the outage.",
            "It wasn't recorded, as far as I can tell.",
            "It wasn’t recorded.",
            "No hay registro de ese cambio.",
            "Eso nunca se registró.",
        ] {
            assert!(says_no_record(said), "{said}");
        }
        for said in [
            "I recorded the decision.",
            "The recorder is on the shelf.",
            "There is a record of it in the journal.",
            "Records exist for each run.",
            "Done.",
        ] {
            assert!(!says_no_record(said), "{said}");
        }
    }

    #[test]
    fn a_reply_with_no_record_and_no_recall_injects_once_per_session() {
        let said = "There is no record of that.";
        let verdict = no_record(&[], said);
        assert_eq!(verdict.detector, Detector::NoRecord);
        let Decision::Inject(text) = &verdict.decision else {
            panic!("{verdict:?}");
        };
        assert!(text.contains("haydn recall"));
        assert!(text.contains("sweep the shared record"));
        assert!(!verdict.scope.is_empty());
        // Said once: the decision the caller records silences the next one.
        let told = [decided(Detector::NoRecord, &verdict.scope)];
        assert!(no_record(&told, said).allows());
        // A reply that claims nothing of the sort is left alone.
        assert!(no_record(&[], "All done.").allows());
    }

    #[test]
    fn a_recall_in_the_session_keeps_the_detector_silent() {
        let said = "Nothing was recorded for that.";
        let recalled = [event(Observation::Recall)];
        assert!(no_record(&recalled, said).allows());
        // Recall after the reply answers a reminder still waiting to be delivered.
        let stop = [
            decided(Detector::NoRecord, "no-record"),
            event(Observation::Recall),
        ];
        let pending = pending_reminders(&stop);
        assert_eq!(pending.len(), 1);
        assert!(pending[0].allows());
        // Without one, the reminder waits for the next hook and goes out once.
        let waiting = [decided(Detector::NoRecord, "no-record")];
        let pending = pending_reminders(&waiting);
        assert!(matches!(pending[0].decision, Decision::Inject(_)));
        let delivered = [
            waiting[0].clone(),
            decided(Detector::NoRecord, &pending[0].scope),
        ];
        assert!(pending_reminders(&delivered).is_empty());
    }

    #[test]
    fn the_stop_aggregate_includes_the_no_record_reminder() {
        let none = with(Binding::None, None);
        let verdicts = at_stop(&none, &[], Some("There is no record of it."), None, None);
        assert_eq!(
            verdicts.iter().map(|v| v.detector).collect::<Vec<_>>(),
            [Detector::NoRecord]
        );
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

    #[test]
    fn editing_agent_text_in_a_run_informs_once_per_file() {
        let globs = vec!["RULES.md".to_owned(), "docs/**".to_owned()];
        let run = bound(Vec::new(), false, "t");
        let edited = [
            "RULES.md".to_owned(),
            "src/a.rs".to_owned(),
            "docs/a.md".to_owned(),
        ];
        let verdicts = agent_text_edited(&run, &[], &globs, &edited);
        let scopes: Vec<&str> = verdicts.iter().map(|v| v.scope.as_str()).collect();
        assert_eq!(scopes, ["RULES.md", "docs/a.md"]);
        for verdict in &verdicts {
            assert!(matches!(verdict.decision, Decision::Inject(_)));
            assert!(message(verdict).contains(crate::agent_text::BOY_SCOUT));
        }
        let told = [decided(Detector::EnforceNotProse, "RULES.md")];
        let again = agent_text_edited(&run, &told, &globs, &edited);
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].scope, "docs/a.md");
        // The same file twice in one call is one reminder; nothing without a run or globs.
        let twice = ["RULES.md".to_owned(), "RULES.md".to_owned()];
        assert_eq!(agent_text_edited(&run, &[], &globs, &twice).len(), 1);
        assert!(agent_text_edited(&with(Binding::None, None), &[], &globs, &edited).is_empty());
        assert!(agent_text_edited(&run, &[], &[], &edited).is_empty());
    }
}
