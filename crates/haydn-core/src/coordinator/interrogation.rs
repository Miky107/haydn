//! Interrogation (ADR 0076): adversaries try to break a candidate from the
//! initial context alone, Haydn reruns every break they claim, a judge
//! decides whether a reproduced break breaks what the run promised, and
//! every break that does becomes a criterion that stays red until its repro
//! passes. Nothing here fixes anything.
//!
//! What an adversary or a judge reads is assembled here, from an allow-list
//! of the run's records: the request, the run's criteria, the committed
//! documents they cite, and the candidate's tree. The journal, the decision
//! notes, the session events, the reports and the earlier reviews are not on
//! the list, so a new kind of record cannot reach the packet by being added
//! to the run.

use std::collections::BTreeSet;

use schemars::Schema;

use super::criteria::{self, Proof};
use super::evaluation::{
    Independence, RecordedFinding, ReviewerAttestation, prepare_packet, review_criteria_paths,
};
use super::*;
use crate::review::{Finding, Manifest, Packet};

/// What an adversary is told to do.
pub const BRIEF: &str = "Break this change. Prove each finding with a command that reproduces it against the candidate: a failing test, a repro script, or command output showing the wrong behavior. Report each finding with a title, the exact command, the output it printed and the output the intent requires. Leave out anything you did not run: style, naming, structure, and risks that need a future change. No findings is a valid result.";

/// What the judge is told to do.
pub const JUDGE_BRIEF: &str = "Haydn reran each finding below against the candidate and it failed. For each, decide whether the failure breaks something the run promises: its criteria or the request. A break names the promise it breaks, quoted word for word from the request, the criteria or the documents here. A real failure that breaks no promise is a note. Findings that share a root cause are duplicates of one of them. Decide every finding.";

const DEFAULT_ADVERSARIES: u32 = 2;
const MAX_ADVERSARIES: u32 = 4;
const MAX_FINDINGS: usize = 16;
const MAX_INTERROGATIONS: usize = 16;
const MAX_REQUEST: usize = 16 * 1024;
const MAX_PATCH: usize = 64 * 1024;
/// How much of each output stream the judge sees, from its end.
const TAIL: usize = 3_000;

/// One adversarial pass over one candidate tree.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct Interrogation {
    id: String,
    request_id: String,
    /// The candidate tree the adversaries attack.
    subject: String,
    /// What the packet carried, without its texts.
    packet: Manifest,
    /// When the packet was released: a delegation before this never saw it.
    #[serde(default)]
    prepared_ms: u64,
    adversaries: u32,
    /// The request the packet carried besides the run's criteria.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    submissions: Vec<Slot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    findings: Vec<Claimed>,
    /// Who judged, as far as Haydn can tell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    judge: Option<Independence>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
struct Slot {
    slot: u32,
    /// When the return was recorded.
    #[serde(default)]
    recorded_ms: u64,
    independence: Independence,
}

/// A break an adversary claimed, with what Haydn did about it.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
struct Claimed {
    /// `<interrogation id>.<n>`, numbered from 1 in submission order.
    id: String,
    slot: u32,
    claim: Claim,
    reproduction: Reproduction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verdict: Option<Verdict>,
    /// The break as the findings machinery shows it.
    finding: Finding,
    /// Runs of the repro on a candidate, newest last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    checks: Vec<Check>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
struct Check {
    /// The candidate the repro files were put on.
    for_subject: String,
    attempt_id: String,
}

/// What an adversary submits for each finding.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Claim {
    /// What is broken, in at most 160 characters.
    title: String,
    /// The exact command, as an argument vector, run at the root of the
    /// candidate.
    command: Vec<String>,
    /// Files the command needs, as a unified diff that adds or changes
    /// files on the candidate. Leave it out when the command needs none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    patch: Option<String>,
    /// The output the command printed.
    observed: String,
    /// The output the intent requires.
    required: String,
    /// Text the command prints when the break shows, for a command that
    /// exits 0 either way. Without it only a non-zero exit shows the break.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fails_with: Option<String>,
}

/// What Haydn's rerun showed.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum Reproduction {
    /// Not rerun yet.
    Pending,
    /// The rerun showed a failure.
    Reproduced { attempt_id: String },
    /// Dropped: the rerun did not show one, or could not be made.
    NotReproduced {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt_id: Option<String>,
    },
}

/// What the judge decided about a reproduced break.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub(super) enum Verdict {
    /// It breaks a promise the run made; the finding stays and a criterion
    /// holds delivery until the repro passes.
    BreaksIntent {
        promise: String,
        rationale: String,
        criterion: String,
    },
    /// A real failure that breaks no promise: recorded, not a blocker.
    Note { rationale: String },
    /// The same root cause as another finding, which carries it.
    Duplicate { of: String, rationale: String },
}

/// What a judge returns.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Judgment {
    schema_version: u32,
    interrogation_id: String,
    verdicts: Vec<Decision>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Decision {
    /// The finding's id as the judge packet gives it.
    finding: String,
    outcome: Ruling,
    rationale: String,
    /// For `breaks_intent`: the promise broken, quoted word for word.
    #[serde(default)]
    promise: Option<String>,
    /// For `duplicate`: the finding that carries the root cause.
    #[serde(default)]
    of: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Ruling {
    BreaksIntent,
    Note,
    Duplicate,
}

/// What an adversary returns.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    schema_version: u32,
    interrogation_id: String,
    /// Which adversary this is, from 1.
    slot: u32,
    findings: Vec<Claim>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    AwaitingAdversaries,
    Reproducing,
    AwaitingVerdicts,
    Judged,
}

#[derive(Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum PacketKind {
    Adversary,
    Judge,
}

/// What an adversary or a judge reads, and nothing else.
#[derive(Serialize, JsonSchema)]
struct AgentPacket {
    schema_version: u32,
    kind: PacketKind,
    interrogation_id: String,
    brief: String,
    /// What kind of work the run declared at `start`, when it declared one.
    #[serde(skip_serializing_if = "Option::is_none")]
    work_kind: Option<crate::kinds::WorkKind>,
    /// The user's request or ticket, when the run has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    request: Option<String>,
    /// What the run promises, in the requester's words.
    run_criteria: Vec<PacketCriterion>,
    /// The candidate, its changes, the changed sources and the documents
    /// the criteria cite.
    #[serde(flatten)]
    candidate: Packet,
    /// Judge only: each break Haydn reproduced, with the rerun's receipt.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    reproduced: Vec<Reproduced>,
    /// The JSON the return must match.
    return_schema: Schema,
}

#[derive(Serialize, JsonSchema)]
struct PacketCriterion {
    id: String,
    statement: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    proof: Option<Proof>,
}

#[derive(Serialize, JsonSchema)]
struct Reproduced {
    finding: String,
    title: String,
    command: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    patch: Option<String>,
    /// The output the adversary says the intent requires. A claim.
    required: String,
    /// What Haydn's rerun printed. Evidence.
    receipt: Rerun,
}

#[derive(Serialize, JsonSchema)]
struct Rerun {
    /// The tree the rerun ran on: the candidate with the repro files.
    tree: String,
    outcome: String,
    exit_code: Option<i32>,
    stdout_tail: String,
    stderr_tail: String,
}

/// What every `interrogate` command reports.
#[derive(Serialize, JsonSchema)]
pub struct Interrogated {
    schema_version: u32,
    run_id: String,
    interrogation_id: String,
    subject: String,
    stage: Stage,
    adversaries: Vec<SlotView>,
    /// Who judged, once a judge has.
    #[serde(skip_serializing_if = "Option::is_none")]
    judge: Option<Independence>,
    findings: Vec<FindingView>,
    /// The next step, in a sentence.
    next: String,
    /// Whether this tree may be integrated on the strength of the run's
    /// interrogations, when the command was asked about one.
    #[serde(skip_serializing_if = "Option::is_none")]
    clearance: Option<Clearance>,
    /// The reruns the command made, in order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    reruns: Vec<Replay>,
    /// Why a rerun could not run, when none could: no runner, or a run that
    /// has not finished.
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting: Option<String>,
    /// The packet to hand a fresh context, when the command releases one.
    #[serde(skip_serializing_if = "Option::is_none")]
    packet: Option<AgentPacket>,
}

impl Interrogated {
    pub fn interrogation_id(&self) -> &str {
        &self.interrogation_id
    }

    /// Add what a command's reruns showed, and why any could not run.
    pub fn with_reruns(mut self, reruns: Vec<Replay>, waiting: Option<String>) -> Self {
        self.reruns = reruns;
        self.waiting = waiting;
        self
    }
}

/// The answer to "may this tree go in": the run interrogated its candidate,
/// the judge decided every break, and each one that stays is met there.
#[derive(Serialize, JsonSchema)]
struct Clearance {
    tree: String,
    cleared: bool,
    /// Why not: `interrogation_missing`, `interrogation_incomplete`,
    /// `interrogation_independence_unverified`, `criterion_unverified` or
    /// `criterion_repro_failing`.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct SlotView {
    slot: u32,
    submitted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    independence: Option<Independence>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct FindingView {
    finding_id: String,
    adversary: u32,
    title: String,
    command: Vec<String>,
    reproduction: Reproduction,
    #[serde(skip_serializing_if = "Option::is_none")]
    verdict: Option<Verdict>,
}

/// One interrogation in `findings`: every claim and what became of it.
#[derive(Serialize, JsonSchema)]
pub(super) struct Summary {
    interrogation_id: String,
    subject: String,
    stage: Stage,
    findings: Vec<FindingView>,
}

/// A rerun Haydn makes: one command on one tree.
pub struct PlanItem {
    pub finding_id: String,
    /// The verifier name the rerun is recorded under.
    pub verifier: String,
    pub argv: Vec<String>,
    pub patch: Option<String>,
    /// The tree the interrogation attacked, which the patch applies to.
    pub original: String,
    /// A repository file the rerun is recorded against.
    pub source: String,
}

/// What a settled rerun showed.
#[derive(Serialize, JsonSchema)]
pub struct Replay {
    schema_version: u32,
    finding_id: String,
    /// `reproduced`, `not_reproduced`, `passes` or `fails`.
    observation: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

// ---- the packet ----

/// Collapse every run of whitespace, so a quote survives line wrapping.
fn squash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn plain(value: &str, limit: usize, newlines: bool) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= limit
        && !value
            .chars()
            .any(|c| c.is_control() && !(newlines && matches!(c, '\n' | '\t')))
}

fn find<'a>(run: &'a Run, id: &str) -> Option<&'a Interrogation> {
    run.interrogations.iter().find(|found| found.id == id)
}

impl Interrogation {
    fn stage(&self) -> Stage {
        if self.submissions.len() < self.adversaries as usize {
            Stage::AwaitingAdversaries
        } else if self
            .findings
            .iter()
            .any(|claimed| matches!(claimed.reproduction, Reproduction::Pending))
        {
            Stage::Reproducing
        } else if self.unjudged().next().is_some() {
            Stage::AwaitingVerdicts
        } else {
            Stage::Judged
        }
    }

    fn unjudged(&self) -> impl Iterator<Item = &Claimed> {
        self.findings.iter().filter(|claimed| {
            matches!(claimed.reproduction, Reproduction::Reproduced { .. })
                && claimed.verdict.is_none()
        })
    }
}

/// The request the packet states: the one given, else the run's latest task.
fn request_text(run: &Run, given: Option<&str>) -> Option<String> {
    given.map(str::to_owned).or_else(|| {
        run.task_revisions
            .last()
            .map(|task| task.outcome_text().to_owned())
    })
}

fn run_criteria(run: &Run) -> Vec<PacketCriterion> {
    let task = run.task_revisions.last().into_iter().flat_map(|task| {
        task.criteria_text()
            .iter()
            .enumerate()
            .map(|(index, statement)| PacketCriterion {
                id: format!("task-{}", index + 1),
                statement: statement.clone(),
                proof: None,
            })
    });
    criteria::open_proofs(run)
        .into_iter()
        .map(|(id, statement, proof)| PacketCriterion {
            id,
            statement,
            proof: Some(proof),
        })
        .chain(task)
        .collect()
}

fn agent_packet(
    context: RunContext<'_>,
    run: &Run,
    interrogation: &Interrogation,
    kind: PacketKind,
) -> Result<AgentPacket> {
    let candidate = prepare_packet(context, run, &interrogation.subject)?;
    let (brief, return_schema, reproduced) = match kind {
        PacketKind::Adversary => (BRIEF, schemars::schema_for!(Submission), Vec::new()),
        PacketKind::Judge => (
            JUDGE_BRIEF,
            schemars::schema_for!(Judgment),
            reproductions(run, interrogation),
        ),
    };
    Ok(AgentPacket {
        schema_version: 1,
        kind,
        interrogation_id: interrogation.id.clone(),
        brief: brief.to_owned(),
        work_kind: run.kind,
        request: interrogation.request.clone(),
        run_criteria: run_criteria(run),
        candidate,
        reproduced,
        return_schema,
    })
}

fn attempt<'a>(run: &'a Run, id: &str) -> Option<&'a Attempt> {
    run.attempts.iter().find(|attempt| attempt.id == id)
}

fn tail(text: &str) -> String {
    let mut start = text.len().saturating_sub(TAIL);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_owned()
}

fn reproductions(run: &Run, interrogation: &Interrogation) -> Vec<Reproduced> {
    interrogation
        .unjudged()
        .filter_map(|claimed| {
            let Reproduction::Reproduced { attempt_id } = &claimed.reproduction else {
                return None;
            };
            let ran = attempt(run, attempt_id)?;
            let mut receipt = ran.receipt.clone()?;
            receipt.redact();
            let exit = receipt.exit();
            let outcome = serde_json::to_value(receipt.outcome).ok()?;
            Some(Reproduced {
                finding: claimed.id.clone(),
                title: claimed.claim.title.clone(),
                command: claimed.claim.command.clone(),
                patch: claimed.claim.patch.clone(),
                required: claimed.claim.required.clone(),
                receipt: Rerun {
                    tree: ran.subject.clone(),
                    outcome: outcome.as_str().unwrap_or("unknown").to_owned(),
                    exit_code: exit.map(|exit| exit.exit_code),
                    stdout_tail: exit
                        .and_then(|exit| exit.stdout.as_ref())
                        .map(|output| tail(&output.text))
                        .unwrap_or_default(),
                    stderr_tail: exit
                        .and_then(|exit| exit.stderr.as_ref())
                        .map(|output| tail(&output.text))
                        .unwrap_or_default(),
                },
            })
        })
        .collect()
}

// ---- the views ----

fn finding_views(interrogation: &Interrogation) -> Vec<FindingView> {
    interrogation
        .findings
        .iter()
        .map(|claimed| FindingView {
            finding_id: claimed.id.clone(),
            adversary: claimed.slot,
            title: claimed.claim.title.clone(),
            command: claimed.claim.command.clone(),
            reproduction: claimed.reproduction.clone(),
            verdict: claimed.verdict.clone(),
        })
        .collect()
}

fn next_step(run: &Run, interrogation: &Interrogation) -> String {
    match interrogation.stage() {
        Stage::AwaitingAdversaries => format!(
            "Give each of {} fresh adversary contexts the packet and nothing else, then record each return with `haydn interrogate record`.",
            interrogation.adversaries
        ),
        Stage::Reproducing => {
            "Haydn has claimed breaks to rerun: run `haydn interrogate reproduce`.".to_owned()
        }
        Stage::AwaitingVerdicts => {
            "Release the judge's packet with `haydn interrogate judge`, give it to a fresh context, then record its verdicts with `haydn interrogate verdict`.".to_owned()
        }
        Stage::Judged => {
            if open_repros(run).is_empty() {
                "Every break is met or waived; nothing is open.".to_owned()
            } else {
                "Fix each red criterion at its cause, then run `haydn interrogate verify`.".to_owned()
            }
        }
    }
}

fn view(run: &Run, interrogation: &Interrogation, packet: Option<AgentPacket>) -> Interrogated {
    Interrogated {
        schema_version: 1,
        run_id: run.id.clone(),
        interrogation_id: interrogation.id.clone(),
        subject: interrogation.subject.clone(),
        stage: interrogation.stage(),
        adversaries: (1..=interrogation.adversaries)
            .map(|slot| {
                let submitted = interrogation.submissions.iter().find(|s| s.slot == slot);
                SlotView {
                    slot,
                    submitted: submitted.is_some(),
                    independence: submitted.map(|submitted| submitted.independence.clone()),
                }
            })
            .collect(),
        judge: interrogation.judge.clone(),
        findings: finding_views(interrogation),
        next: next_step(run, interrogation),
        clearance: None,
        reruns: Vec::new(),
        waiting: None,
        packet,
    }
}

// ---- the commands ----

fn open_store(context: RunContext<'_>) -> Result<()> {
    if context.store.exists() {
        Ok(())
    } else {
        Err("run store does not exist".into())
    }
}

/// Start an interrogation of `subject` and release the adversaries' packet.
pub fn prepare_interrogation(
    context: RunContext<'_>,
    run_id: &str,
    subject: &str,
    adversaries: Option<u32>,
    request: Option<String>,
    request_id: &str,
) -> Result<Interrogated> {
    validate_id(request_id)?;
    let adversaries = adversaries.unwrap_or(DEFAULT_ADVERSARIES);
    if !(1..=MAX_ADVERSARIES).contains(&adversaries) {
        return Err(format!("an interrogation takes 1 to {MAX_ADVERSARIES} adversaries").into());
    }
    if let Some(text) = &request
        && !plain(text, MAX_REQUEST, true)
    {
        return Err("the request takes 1 to 16384 printable characters".into());
    }
    open_store(context)?;
    let tx = context.store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    if let Some(known) = run
        .interrogations
        .iter()
        .find(|known| known.request_id == request_id)
    {
        let packet = agent_packet(context, &run, known, PacketKind::Adversary)?;
        return Ok(view(&run, known, Some(packet)));
    }
    if run.interrogations.len() >= MAX_INTERROGATIONS {
        return Err("a run holds at most 16 interrogations".into());
    }
    let repo = repository_for_run(context.repositories, &run)?;
    let subject = repo.tree(subject)?;
    let candidate = prepare_packet(context, &run, &subject)?;
    let id = context.ids.new_id();
    run.interrogations.push(Interrogation {
        id: id.clone(),
        request_id: request_id.to_owned(),
        subject,
        packet: candidate.manifest(),
        prepared_ms: context.clock.now_ms(),
        adversaries,
        request: request_text(&run, request.as_deref()),
        submissions: Vec::new(),
        findings: Vec::new(),
        judge: None,
    });
    record_run(
        tx.as_ref(),
        context.clock,
        &mut run,
        "interrogation_prepared",
    )?;
    tx.commit()?;
    let made = find(&run, &id).ok_or("interrogation vanished")?;
    let packet = agent_packet(context, &run, made, PacketKind::Adversary)?;
    Ok(view(&run, made, Some(packet)))
}

/// Who answers: an adversary with the packet, or the judge.
#[derive(Clone, Copy)]
enum Role {
    Adversary,
    Judge,
}

impl Role {
    /// The agent the plugin ships for this role.
    fn agent(self) -> &'static str {
        match self {
            Self::Adversary => "haydn-adversary",
            Self::Judge => "haydn-reviewer",
        }
    }

    fn what(self) -> &'static str {
        match self {
            Self::Adversary => "return",
            Self::Judge => "verdict",
        }
    }
}

/// The recorded delegation that answers for the next return of `role`: an
/// agent of its type launched in a session of this run after the packet was
/// released (the judge's, after the last adversary answered), and not yet
/// taken by another return.
fn delegation(
    records: &dyn Records,
    run: &Run,
    interrogation: &Interrogation,
    role: Role,
) -> Result<Option<Independence>> {
    let taken: BTreeSet<&str> = run
        .interrogations
        .iter()
        .flat_map(|known| {
            known
                .submissions
                .iter()
                .map(|slot| &slot.independence)
                .chain(known.judge.iter())
        })
        .filter_map(|independence| match independence {
            Independence::Delegated { event, .. } => Some(event.as_str()),
            _ => None,
        })
        .collect();
    let since = match role {
        Role::Adversary => interrogation.prepared_ms,
        Role::Judge => interrogation
            .submissions
            .iter()
            .map(|slot| slot.recorded_ms)
            .max()
            .unwrap_or(interrogation.prepared_ms)
            .max(interrogation.prepared_ms),
    };
    for record in records.run_events(&run.id)? {
        let crate::detect::Observation::Agent {
            subagent_type: Some(agent),
            ..
        } = &record.event.observation
        else {
            continue;
        };
        if record.run_id.as_deref() == Some(run.id.as_str())
            && !record.session.is_empty()
            && agent.rsplit(':').next() == Some(role.agent())
            && record.event.at_ms >= since
            && !taken.contains(record.key.as_str())
        {
            return Ok(Some(Independence::Delegated {
                agent: agent.clone(),
                session: record.session,
                event: record.key,
            }));
        }
    }
    Ok(None)
}

/// Who wrote a return, as far as Haydn can tell. This is the one place the
/// answer lives: the delegation the session's hooks recorded when there is
/// one; else the operator's attestation, as `evaluate record` takes it; else
/// unverified.
fn identity(
    records: &dyn Records,
    operator: &dyn Operator,
    run: &Run,
    interrogation: &Interrogation,
    role: Role,
    attestation: Option<ReviewerAttestation>,
) -> Result<Option<Independence>> {
    if let Some(delegated) = delegation(records, run, interrogation, role)? {
        return Ok(Some(delegated));
    }
    let Some(attestation) = attestation else {
        return Ok(Some(Independence::Unverified));
    };
    for value in [&attestation.session, &attestation.evidence]
        .into_iter()
        .chain(attestation.reference.as_ref())
    {
        if value.trim().is_empty() || value.len() > 1024 || value.chars().any(char::is_control) {
            return Err("invalid reviewer attestation".into());
        }
    }
    operator.require_available()?;
    let presentation = format!(
        "Attest that this {} came from a context that did not see the implementer's work?\nSubject: {}\nReviewer session: {:?}\nReviewer evidence: {:?}\nReviewer reference: {:?}",
        role.what(),
        interrogation.subject,
        attestation.session,
        attestation.evidence,
        attestation.reference.as_deref().unwrap_or("none"),
    );
    if !operator.confirm(&presentation, "attest")? {
        return Ok(None);
    }
    Ok(Some(Independence::OperatorAttested { attestation }))
}

/// The repository paths a unified diff adds or changes. A diff that deletes,
/// renames or carries binary data is refused: a repro puts files on the
/// candidate.
fn patch_paths(patch: &str) -> std::result::Result<Vec<String>, String> {
    if patch.len() > MAX_PATCH || patch.contains('\0') {
        return Err("the repro patch takes at most 64 KiB of text".to_owned());
    }
    let mut paths = Vec::new();
    for line in patch.lines() {
        if line.starts_with("deleted file mode")
            || line.starts_with("rename ")
            || line.starts_with("copy ")
            || line.starts_with("GIT binary patch")
            || line.starts_with("Binary files ")
        {
            return Err(
                "a repro patch adds or changes text files; it does not delete, rename or carry binary data"
                    .to_owned(),
            );
        }
        if let Some(path) = line.strip_prefix("+++ ") {
            let path = path.split('\t').next().unwrap_or("");
            let Some(path) = path.strip_prefix("b/") else {
                return Err("a repro patch names each file as `+++ b/PATH`".to_owned());
            };
            crate::repository::validate_path(path).map_err(|error| error.to_string())?;
            paths.push(path.to_owned());
        }
    }
    if paths.is_empty() || paths.len() > 16 {
        return Err("a repro patch changes 1 to 16 files".to_owned());
    }
    Ok(paths)
}

fn check_claim(claim: &Claim) -> std::result::Result<Vec<String>, String> {
    if !plain(&claim.title, 160, false) {
        return Err("a title takes 1 to 160 printable characters".to_owned());
    }
    if claim.command.is_empty()
        || claim.command.len() > 64
        || claim.command[0].is_empty()
        || claim
            .command
            .iter()
            .any(|arg| arg.len() > 4096 || arg.contains('\0'))
    {
        return Err("a command is 1 to 64 arguments, the first one the program".to_owned());
    }
    for (text, name) in [(&claim.observed, "observed"), (&claim.required, "required")] {
        if !plain(text, 2000, true) {
            return Err(format!("`{name}` takes 1 to 2000 printable characters"));
        }
    }
    if let Some(text) = &claim.fails_with
        && !plain(text, 500, false)
    {
        return Err("`fails_with` takes 1 to 500 printable characters".to_owned());
    }
    match &claim.patch {
        Some(patch) => patch_paths(patch),
        None => Ok(Vec::new()),
    }
}

/// Record an adversary's return. Each claim waits to be rerun.
pub fn record_submission(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: &str,
    submission: Submission,
    attestation: Option<ReviewerAttestation>,
) -> Result<Interrogated> {
    validate_id(&submission.interrogation_id)?;
    if submission.schema_version != 1 {
        return Err("unsupported adversary return version".into());
    }
    if submission.findings.len() > MAX_FINDINGS {
        return Err(format!("an adversary reports at most {MAX_FINDINGS} findings").into());
    }
    let mut touched = Vec::new();
    for (index, claim) in submission.findings.iter().enumerate() {
        touched.push(check_claim(claim).map_err(|error| format!("findings[{index}]: {error}"))?);
    }
    open_store(context)?;
    let read = context.store.read()?;
    let seen = load_run(read.as_ref(), run_id)?.ok_or("unknown run")?;
    let known = find(&seen, &submission.interrogation_id).ok_or("unknown interrogation")?;
    let Some(independence) = identity(
        read.as_ref(),
        operator,
        &seen,
        known,
        Role::Adversary,
        attestation,
    )?
    else {
        return Err("independence attestation declined".into());
    };
    drop(read);
    let tx = context.store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    let paths = review_criteria_paths(&run)
        .into_iter()
        .next()
        .unwrap_or(".")
        .to_owned();
    let index = run
        .interrogations
        .iter()
        .position(|known| known.id == submission.interrogation_id)
        .ok_or("unknown interrogation")?;
    let interrogation = &mut run.interrogations[index];
    if submission.slot == 0 || submission.slot > interrogation.adversaries {
        return Err(format!(
            "this interrogation has adversaries 1 to {}",
            interrogation.adversaries
        )
        .into());
    }
    if interrogation
        .submissions
        .iter()
        .any(|slot| slot.slot == submission.slot)
    {
        return Err("this adversary's return is already recorded".into());
    }
    interrogation.submissions.push(Slot {
        slot: submission.slot,
        recorded_ms: context.clock.now_ms(),
        independence,
    });
    for (claim, files) in submission.findings.into_iter().zip(touched) {
        let id = format!("{}.{}", interrogation.id, interrogation.findings.len() + 1);
        let finding = Finding::proved(
            claim.title.clone(),
            format!(
                "`{}` fails on the candidate. It printed: {} The intent requires: {}",
                claim.command.join(" "),
                claim.observed,
                claim.required
            )
            .chars()
            .take(2000)
            .collect(),
            files.first().cloned().unwrap_or_else(|| paths.clone()),
        );
        interrogation.findings.push(Claimed {
            id,
            slot: submission.slot,
            claim,
            reproduction: Reproduction::Pending,
            verdict: None,
            finding,
            checks: Vec::new(),
        });
    }
    record_run(
        tx.as_ref(),
        context.clock,
        &mut run,
        "interrogation_submitted",
    )?;
    tx.commit()?;
    let recorded = find(&run, &submission.interrogation_id).ok_or("interrogation vanished")?;
    Ok(view(&run, recorded, None))
}

fn verifier_id(finding_id: &str) -> String {
    format!("repro-{finding_id}")
}

/// The repository file a rerun is recorded against. A run records a command
/// that no declared verifier owns against a file of its policy tree, and a
/// declared verifier's own file (`.haydn.toml`) would claim the command is
/// declared. Prefer a document the criteria cite.
fn source_file(context: RunContext<'_>, run: &Run) -> Result<String> {
    if let Some(cited) = review_criteria_paths(run)
        .into_iter()
        .find(|path| *path != ".haydn.toml")
    {
        return Ok(cited.to_owned());
    }
    repository_for_run(context.repositories, run)?
        .tracked_files(&run.policy_tree)?
        .into_iter()
        .find(|path| path != ".haydn.toml")
        .ok_or_else(|| "the run's policy tree has no file to record a rerun against".into())
}

fn plan_item(
    context: RunContext<'_>,
    run: &Run,
    interrogation: &Interrogation,
    claimed: &Claimed,
) -> Result<PlanItem> {
    Ok(PlanItem {
        finding_id: claimed.id.clone(),
        verifier: verifier_id(&claimed.id),
        argv: claimed.claim.command.clone(),
        patch: claimed.claim.patch.clone(),
        original: interrogation.subject.clone(),
        source: source_file(context, run)?,
    })
}

fn read_run(context: RunContext<'_>, run_id: &str) -> Result<Run> {
    open_store(context)?;
    let records = context.store.read()?;
    load_run(records.as_ref(), run_id)?.ok_or_else(|| "unknown run".into())
}

/// The claims of an interrogation that wait to be rerun.
pub fn reproduction_plan(
    context: RunContext<'_>,
    run_id: &str,
    interrogation_id: &str,
) -> Result<Vec<PlanItem>> {
    let run = read_run(context, run_id)?;
    let interrogation = find(&run, interrogation_id).ok_or("unknown interrogation")?;
    interrogation
        .findings
        .iter()
        .filter(|claimed| matches!(claimed.reproduction, Reproduction::Pending))
        .map(|claimed| plan_item(context, &run, interrogation, claimed))
        .collect()
}

/// The proven breaks that still hold delivery: each needs its repro run on
/// the candidate.
pub fn verification_plan(context: RunContext<'_>, run_id: &str) -> Result<Vec<PlanItem>> {
    let run = read_run(context, run_id)?;
    open_repros(&run)
        .into_iter()
        .map(|(interrogation, claimed)| plan_item(context, &run, interrogation, claimed))
        .collect()
}

/// The proven breaks no disposition waives.
fn open_repros(run: &Run) -> Vec<(&Interrogation, &Claimed)> {
    run.interrogations
        .iter()
        .flat_map(|interrogation| {
            interrogation
                .findings
                .iter()
                .map(move |claimed| (interrogation, claimed))
        })
        .filter(|(_, claimed)| {
            matches!(claimed.verdict, Some(Verdict::BreaksIntent { .. }))
                && !waived(run, &claimed.id)
        })
        .collect()
}

/// What an attempt showed about a repro.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Seen {
    Fails,
    Passes,
    Unfinished,
}

/// Whether a settled run of the repro fails or passes. The adversary's own
/// words are never consulted: a non-zero exit fails, and so does the declared
/// failing output printed under a zero exit.
fn seen(attempt: &Attempt, fails_with: Option<&str>) -> Seen {
    if attempt.disposition != AttemptState::Finished {
        return Seen::Unfinished;
    }
    let Some(receipt) = &attempt.receipt else {
        return Seen::Unfinished;
    };
    let printed = fails_with.is_some_and(|text| {
        receipt.exit().is_some_and(|exit| {
            [&exit.stdout, &exit.stderr]
                .into_iter()
                .flatten()
                .any(|output| output.text.contains(text))
        })
    });
    match receipt.outcome {
        Outcome::CommandFailed => Seen::Fails,
        Outcome::CommandSucceeded if printed => Seen::Fails,
        Outcome::CommandSucceeded => Seen::Passes,
        _ => Seen::Unfinished,
    }
}

fn outcome_word(attempt: &Attempt) -> String {
    attempt
        .receipt
        .as_ref()
        .and_then(|receipt| serde_json::to_value(receipt.outcome).ok())
        .and_then(|value| value.as_str().map(|word| word.replace('_', " ")))
        .unwrap_or_else(|| "no receipt".to_owned())
}

/// Record what a settled rerun showed. With no `for_subject` it decides
/// whether the claim reproduced; with one it records a run of the repro on
/// that candidate, which the finding's criterion reads.
pub fn settle_reproduction(
    context: RunContext<'_>,
    run_id: &str,
    finding_id: &str,
    attempt_id: &str,
    for_subject: Option<&str>,
) -> Result<Replay> {
    open_store(context)?;
    let tx = context.store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    let (index, at) = locate(&run, finding_id)?;
    let ran = attempt(&run, attempt_id).ok_or("unknown attempt")?;
    let claim = &run.interrogations[index].findings[at];
    if ran.binding.id != verifier_id(finding_id) || ran.binding.argv != claim.claim.command {
        return Err("the attempt did not run this finding's command".into());
    }
    let shown = seen(ran, claim.claim.fails_with.as_deref());
    let outcome = outcome_word(ran);
    let claimed = &mut run.interrogations[index].findings[at];
    let observed = match for_subject {
        None => {
            if !matches!(claimed.reproduction, Reproduction::Pending) {
                return Ok(Replay {
                    schema_version: 1,
                    finding_id: finding_id.to_owned(),
                    observation: if matches!(claimed.reproduction, Reproduction::Reproduced { .. })
                    {
                        "reproduced"
                    } else {
                        "not_reproduced"
                    },
                    reason: None,
                });
            }
            let (reproduction, observation, reason) = match shown {
                Seen::Fails => (
                    Reproduction::Reproduced {
                        attempt_id: attempt_id.to_owned(),
                    },
                    "reproduced",
                    None,
                ),
                Seen::Passes => {
                    let reason = "did not reproduce: the rerun on the candidate exited 0 and printed none of the declared failing output".to_owned();
                    (
                        Reproduction::NotReproduced {
                            reason: reason.clone(),
                            attempt_id: Some(attempt_id.to_owned()),
                        },
                        "not_reproduced",
                        Some(reason),
                    )
                }
                Seen::Unfinished => {
                    let reason =
                        format!("did not reproduce: the rerun did not complete ({outcome})");
                    (
                        Reproduction::NotReproduced {
                            reason: reason.clone(),
                            attempt_id: Some(attempt_id.to_owned()),
                        },
                        "not_reproduced",
                        Some(reason),
                    )
                }
            };
            claimed.reproduction = reproduction;
            (observation, reason)
        }
        Some(subject) => {
            claimed.checks.push(Check {
                for_subject: subject.to_owned(),
                attempt_id: attempt_id.to_owned(),
            });
            (
                match shown {
                    Seen::Passes => "passes",
                    Seen::Fails | Seen::Unfinished => "fails",
                },
                None,
            )
        }
    };
    record_run(
        tx.as_ref(),
        context.clock,
        &mut run,
        "interrogation_rerun_settled",
    )?;
    tx.commit()?;
    Ok(Replay {
        schema_version: 1,
        finding_id: finding_id.to_owned(),
        observation: observed.0,
        reason: observed.1,
    })
}

/// Drop a claim whose rerun could not be made, with why.
pub fn drop_claim(
    context: RunContext<'_>,
    run_id: &str,
    finding_id: &str,
    reason: String,
) -> Result<Replay> {
    open_store(context)?;
    let tx = context.store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    let (index, at) = locate(&run, finding_id)?;
    let claimed = &mut run.interrogations[index].findings[at];
    if matches!(claimed.reproduction, Reproduction::Pending) {
        let reason: String = format!("did not reproduce: {reason}")
            .chars()
            .take(500)
            .collect();
        claimed.reproduction = Reproduction::NotReproduced {
            reason,
            attempt_id: None,
        };
        record_run(
            tx.as_ref(),
            context.clock,
            &mut run,
            "interrogation_claim_dropped",
        )?;
        tx.commit()?;
    }
    Ok(Replay {
        schema_version: 1,
        finding_id: finding_id.to_owned(),
        observation: "not_reproduced",
        reason: None,
    })
}

fn locate(run: &Run, finding_id: &str) -> Result<(usize, usize)> {
    run.interrogations
        .iter()
        .enumerate()
        .find_map(|(index, interrogation)| {
            interrogation
                .findings
                .iter()
                .position(|claimed| claimed.id == finding_id)
                .map(|at| (index, at))
        })
        .ok_or_else(|| "unknown finding".into())
}

/// Release the judge's packet: the same initial context and the candidate,
/// with each reproduced break and the rerun's receipt.
pub fn judge_packet(
    context: RunContext<'_>,
    run_id: &str,
    interrogation_id: &str,
) -> Result<Interrogated> {
    let run = read_run(context, run_id)?;
    let interrogation = find(&run, interrogation_id).ok_or("unknown interrogation")?;
    match interrogation.stage() {
        Stage::AwaitingVerdicts => {}
        Stage::AwaitingAdversaries => {
            return Err("not every adversary has returned; record each return first".into());
        }
        Stage::Reproducing => {
            return Err(
                "claimed breaks are still waiting to be rerun: `haydn interrogate reproduce`"
                    .into(),
            );
        }
        Stage::Judged => return Err("nothing is waiting for a verdict".into()),
    }
    let packet = agent_packet(context, &run, interrogation, PacketKind::Judge)?;
    Ok(view(&run, interrogation, Some(packet)))
}

/// Record the judge's verdicts: keep each break that breaks the intent as a
/// finding with a red criterion, note the rest, merge the duplicates.
pub fn record_verdicts(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: &str,
    judgment: Judgment,
    attestation: Option<ReviewerAttestation>,
) -> Result<Interrogated> {
    validate_id(&judgment.interrogation_id)?;
    if judgment.schema_version != 1 {
        return Err("unsupported judge return version".into());
    }
    let run = read_run(context, run_id)?;
    let interrogation = find(&run, &judgment.interrogation_id).ok_or("unknown interrogation")?;
    if interrogation.stage() != Stage::AwaitingVerdicts {
        return Err("this interrogation is not waiting for verdicts".into());
    }
    let packet = prepare_packet(context, &run, &interrogation.subject)?;
    let mut promises = vec![squash(interrogation.request.as_deref().unwrap_or(""))];
    promises.extend(
        run_criteria(&run)
            .iter()
            .map(|criterion| squash(&criterion.statement)),
    );
    promises.extend(packet.requirement_texts().map(squash));
    let decided = decide(interrogation, &judgment.verdicts, &promises)?;
    let records = context.store.read()?;
    let Some(independence) = identity(
        records.as_ref(),
        operator,
        &run,
        interrogation,
        Role::Judge,
        attestation,
    )?
    else {
        return Err("independence attestation declined".into());
    };
    drop(records);
    let tx = context.store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    let at = run
        .interrogations
        .iter()
        .position(|known| known.id == judgment.interrogation_id)
        .ok_or("unknown interrogation")?;
    if run.interrogations[at].stage() != Stage::AwaitingVerdicts {
        return Err("this interrogation is not waiting for verdicts".into());
    }
    let short: String = judgment.interrogation_id.chars().take(8).collect();
    for (finding_id, verdict) in decided {
        let verdict = match verdict {
            Verdict::BreaksIntent {
                promise, rationale, ..
            } => {
                let number = finding_id.rsplit('.').next().unwrap_or("0");
                let criterion = format!("repro-{short}-{number}");
                if run
                    .criteria
                    .iter()
                    .any(|existing| existing.id() == criterion)
                {
                    return Err("a criterion with this identifier already exists".into());
                }
                let at_claim = run.interrogations[at]
                    .findings
                    .iter()
                    .find(|claimed| claimed.id == finding_id)
                    .ok_or("unknown finding")?;
                let statement = statement_of(at_claim);
                criteria::add_repro(&mut run, criterion.clone(), statement, finding_id.clone())?;
                Verdict::BreaksIntent {
                    promise,
                    rationale,
                    criterion,
                }
            }
            other => other,
        };
        let claimed = run.interrogations[at]
            .findings
            .iter_mut()
            .find(|claimed| claimed.id == finding_id)
            .ok_or("unknown finding")?;
        claimed.verdict = Some(verdict);
    }
    run.interrogations[at].judge = Some(independence);
    record_run(tx.as_ref(), context.clock, &mut run, "interrogation_judged")?;
    tx.commit()?;
    let judged = find(&run, &judgment.interrogation_id).ok_or("interrogation vanished")?;
    Ok(view(&run, judged, None))
}

fn statement_of(claimed: &Claimed) -> String {
    format!(
        "`{}` passes: {}",
        claimed.claim.command.join(" "),
        claimed.claim.title
    )
    .chars()
    .take(500)
    .collect()
}

/// Check the verdicts against the reproduced breaks and the promises the
/// packet carried, and return them in finding order.
fn decide(
    interrogation: &Interrogation,
    decisions: &[Decision],
    promises: &[String],
) -> Result<Vec<(String, Verdict)>> {
    let wanted: BTreeSet<&str> = interrogation
        .unjudged()
        .map(|claimed| claimed.id.as_str())
        .collect();
    let given: BTreeSet<&str> = decisions.iter().map(|d| d.finding.as_str()).collect();
    if given.len() != decisions.len() || given != wanted {
        return Err(format!(
            "decide every reproduced finding exactly once: {}",
            wanted.iter().copied().collect::<Vec<_>>().join(", ")
        )
        .into());
    }
    let outcome_of = |id: &str| {
        decisions
            .iter()
            .find(|d| d.finding == id)
            .map(|d| d.outcome)
    };
    let mut verdicts = Vec::new();
    for decision in decisions {
        if !plain(&decision.rationale, 2000, true) {
            return Err(format!(
                "{}: a rationale takes 1 to 2000 printable characters",
                decision.finding
            )
            .into());
        }
        let rationale = decision.rationale.clone();
        let verdict = match decision.outcome {
            Ruling::BreaksIntent => {
                let promise = decision.promise.as_deref().unwrap_or("");
                if decision.of.is_some() || !plain(promise, 1000, true) {
                    return Err(format!(
                        "{}: a break that breaks the intent quotes the promise it breaks",
                        decision.finding
                    )
                    .into());
                }
                let quoted = squash(promise);
                if !promises.iter().any(|text| text.contains(&quoted)) {
                    return Err(format!(
                        "{}: the promise is not a word-for-word quote of the request, the criteria or the documents in the packet",
                        decision.finding
                    )
                    .into());
                }
                Verdict::BreaksIntent {
                    promise: promise.trim().to_owned(),
                    rationale,
                    criterion: String::new(),
                }
            }
            Ruling::Note => {
                if decision.promise.is_some() || decision.of.is_some() {
                    return Err(
                        format!("{}: a note carries only a rationale", decision.finding).into(),
                    );
                }
                Verdict::Note { rationale }
            }
            Ruling::Duplicate => {
                let of = decision.of.as_deref().unwrap_or("");
                if decision.promise.is_some()
                    || of == decision.finding
                    || !wanted.contains(of)
                    || outcome_of(of) == Some(Ruling::Duplicate)
                {
                    return Err(format!(
                        "{}: a duplicate names another reproduced finding that is not itself a duplicate",
                        decision.finding
                    )
                    .into());
                }
                Verdict::Duplicate {
                    of: of.to_owned(),
                    rationale,
                }
            }
        };
        verdicts.push((decision.finding.clone(), verdict));
    }
    verdicts.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(verdicts)
}

/// Report one interrogation, or the run's latest.
pub fn interrogation_status(
    context: RunContext<'_>,
    run_id: &str,
    interrogation_id: Option<&str>,
    tree: Option<&str>,
) -> Result<Interrogated> {
    let run = read_run(context, run_id)?;
    let interrogation = match interrogation_id {
        Some(id) => find(&run, id),
        None => run.interrogations.last(),
    }
    .ok_or("the run has no such interrogation")?;
    let mut seen = view(&run, interrogation, None);
    if let Some(tree) = tree {
        let tree = repository_for_run(context.repositories, &run)?.tree(tree)?;
        let verdict = cleared(&run, &tree);
        seen.clearance = Some(Clearance {
            cleared: verdict.is_ok(),
            reason: verdict.err().map(str::to_owned),
            tree,
        });
    }
    Ok(seen)
}

// ---- what the rest of the coordinator reads ----

/// Whether an operator disposition waives the break's finding.
fn waived(run: &Run, finding_id: &str) -> bool {
    matches!(
        super::findings::disposition(run, finding_id),
        Some(
            super::findings::FindingDisposition::Deferred { .. }
                | super::findings::FindingDisposition::Refuted { .. }
        )
    )
}

/// Why a proven break's criterion is unmet on `subject`: its repro has not
/// run there, or ran and still fails. `None` when it passes there or the
/// operator waived the finding.
pub(super) fn repro_shortfall(
    run: &Run,
    finding_id: &str,
    subject: Option<&str>,
) -> Option<&'static str> {
    if waived(run, finding_id) {
        return None;
    }
    let Ok((index, at)) = locate(run, finding_id) else {
        return Some(criteria::UNVERIFIED);
    };
    let claimed = &run.interrogations[index].findings[at];
    // Probes never make a candidate the run's latest, so a status with none
    // reads the tree the repro was last run on.
    let Some(subject) = subject.or_else(|| claimed.checks.last().map(|c| c.for_subject.as_str()))
    else {
        return Some(criteria::UNVERIFIED);
    };
    let latest = claimed
        .checks
        .iter()
        .rev()
        .find(|check| check.for_subject == subject)
        .and_then(|check| attempt(run, &check.attempt_id));
    match latest.map(|ran| seen(ran, claimed.claim.fails_with.as_deref())) {
        Some(Seen::Passes) => None,
        Some(Seen::Fails) => Some(criteria::REPRO_FAILING),
        Some(Seen::Unfinished) | None => Some(criteria::UNVERIFIED),
    }
}

/// The findings an interrogation adds to the run's findings: reproduced
/// breaks the judge has not yet decided, which hold delivery as any finding
/// does, and the breaks that stay, which a criterion holds.
pub(super) fn findings(run: &Run) -> Vec<RecordedFinding<'_>> {
    run.interrogations
        .iter()
        .flat_map(|interrogation| {
            interrogation.findings.iter().filter_map(move |claimed| {
                if !matches!(claimed.reproduction, Reproduction::Reproduced { .. }) {
                    return None;
                }
                let by_criterion = match &claimed.verdict {
                    None => false,
                    Some(Verdict::BreaksIntent { .. }) => true,
                    Some(_) => return None,
                };
                Some(RecordedFinding {
                    id: claimed.id.clone(),
                    evaluation_id: &interrogation.id,
                    subject: &interrogation.subject,
                    finding: &claimed.finding,
                    criteria: interrogation
                        .packet
                        .criteria
                        .iter()
                        .map(|criterion| criterion.path.as_str())
                        .collect(),
                    by_criterion,
                })
            })
        })
        .collect()
}

/// Whether a finding comes from an interrogation.
pub(super) fn owns(run: &Run, finding_id: &str) -> bool {
    locate(run, finding_id).is_ok()
}

pub(super) fn summaries(run: &Run) -> Vec<Summary> {
    run.interrogations
        .iter()
        .map(|interrogation| Summary {
            interrogation_id: interrogation.id.clone(),
            subject: interrogation.subject.clone(),
            stage: interrogation.stage(),
            findings: finding_views(interrogation),
        })
        .collect()
}

/// What an arena refusal tells the agent to do about `reason`.
pub(super) fn clearance_hint(reason: &str) -> &'static str {
    match reason {
        "interrogation_missing" => {
            "run `haydn interrogate prepare --subject TREE` on this tree, hand the packet to fresh adversaries and record their returns"
        }
        "interrogation_incomplete" => {
            "finish the interrogation: record every adversary's return, rerun the claims and record the judge's verdicts (`haydn interrogate status`)"
        }
        "interrogation_independence_unverified" => {
            "the delivery policy requires independent review: record the returns from delegated adversaries or attest them with `--reviewer-session` and `--reviewer-evidence`"
        }
        "criterion_unverified" => {
            "run `haydn interrogate verify --subject TREE` so each kept break is rerun on this tree"
        }
        _ => "fix the break a kept finding proves, then `haydn interrogate verify --subject TREE`",
    }
}

/// Why a tree may not be integrated on the strength of an interrogation, or
/// `Ok` when the run interrogated its candidate, the judge decided every
/// reproduced break, and each break that stays is met on `subject` or waived.
/// Arena calls this before it integrates a base.
pub(super) fn cleared(run: &Run, subject: &str) -> std::result::Result<(), &'static str> {
    // The tree itself was interrogated, or a fix of an interrogated tree was
    // verified on it: an interrogation of another arm's tree says nothing here.
    let covered = run.interrogations.iter().any(|interrogation| {
        interrogation.subject == subject
            || interrogation.findings.iter().any(|claimed| {
                claimed
                    .checks
                    .iter()
                    .any(|check| check.for_subject == subject)
            })
    });
    if !covered {
        return Err("interrogation_missing");
    }
    for interrogation in &run.interrogations {
        if interrogation.stage() != Stage::Judged {
            return Err("interrogation_incomplete");
        }
        if run
            .delivery_policy
            .as_ref()
            .is_some_and(|policy| policy.independent_review)
            && (interrogation
                .submissions
                .iter()
                .any(|slot| !slot.independence.is_verified())
                || interrogation
                    .judge
                    .as_ref()
                    .is_some_and(|judge| !judge.is_verified()))
        {
            return Err("interrogation_independence_unverified");
        }
        for claimed in &interrogation.findings {
            if matches!(claimed.verdict, Some(Verdict::BreaksIntent { .. }))
                && let Some(reason) = repro_shortfall(run, &claimed.id, Some(subject))
            {
                return Err(reason);
            }
        }
    }
    Ok(())
}

fn title_of<'a>(interrogation: &'a Interrogation, id: &'a str) -> &'a str {
    interrogation
        .findings
        .iter()
        .find(|claimed| claimed.id == id)
        .map_or(id, |claimed| claimed.claim.title.as_str())
}

/// The reasons an interrogation leaves, in words, for `haydn report`.
pub(super) fn report_text(run: &Run) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for interrogation in &run.interrogations {
        if interrogation.findings.is_empty() {
            continue;
        }
        for claimed in &interrogation.findings {
            let title = &claimed.claim.title;
            let line = match (&claimed.reproduction, &claimed.verdict) {
                (Reproduction::Pending, _) => format!("{title}: not rerun yet"),
                (Reproduction::NotReproduced { reason, .. }, _) => {
                    format!("{title}: dropped, {reason}")
                }
                (Reproduction::Reproduced { .. }, None) => {
                    format!("{title}: reproduced, waiting for the judge")
                }
                (
                    _,
                    Some(Verdict::BreaksIntent {
                        promise, criterion, ..
                    }),
                ) => {
                    format!("{title}: breaks \"{promise}\" (criterion {criterion})")
                }
                (_, Some(Verdict::Note { rationale })) => {
                    format!("{title}: a note, no promise broken. {rationale}")
                }
                (_, Some(Verdict::Duplicate { of, .. })) => {
                    format!("{title}: merged into \"{}\"", title_of(interrogation, of))
                }
            };
            if out.is_empty() {
                out.push_str("\n## Interrogation\n\n");
            }
            let _ = writeln!(out, "- {line}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quote_survives_line_wrapping_but_not_a_paraphrase() {
        let text = squash("Export the\n  totals   as CSV.");
        assert!(text.contains(&squash("the totals as CSV")));
        assert!(!text.contains(&squash("export totals")));
    }

    #[test]
    fn a_repro_patch_adds_or_changes_text_files_only() {
        let add = "diff --git a/t/x.sh b/t/x.sh\nnew file mode 100644\n--- /dev/null\n+++ b/t/x.sh\n@@ -0,0 +1 @@\n+false\n";
        assert_eq!(patch_paths(add).unwrap(), vec!["t/x.sh".to_owned()]);
        assert!(
            patch_paths("diff --git a/x b/x\ndeleted file mode 100644\n--- a/x\n+++ /dev/null\n")
                .is_err()
        );
        assert!(patch_paths("diff --git a/a b/b\nrename from a\nrename to b\n").is_err());
        assert!(patch_paths("+++ b/../escape\n").is_err());
        assert!(patch_paths("no diff here").is_err());
    }

    #[test]
    fn a_claim_needs_a_command_and_plain_text() {
        let claim = |command: Vec<&str>, title: &str| Claim {
            title: title.to_owned(),
            command: command.into_iter().map(str::to_owned).collect(),
            patch: None,
            observed: "3".to_owned(),
            required: "7".to_owned(),
            fails_with: None,
        };
        assert!(check_claim(&claim(vec!["sh", "-c", "false"], "wrong total")).is_ok());
        assert!(check_claim(&claim(vec![], "wrong total")).is_err());
        assert!(check_claim(&claim(vec!["sh"], "  ")).is_err());
    }
}
