use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::checkpoint::{Control, Transition};
use crate::limits::{Budget, Deadline, Unit};
use crate::repository::Binding;

use super::approvals::ProviderReview;
use super::evaluation::ReviewerAttestation;
use super::experiments::{
    ArenaScore, ArenaSpec, ArmRef, EffectOutcome, ExperimentConclusion, ExperimentObservation,
    ExperimentProtocol, JudgeAttestation, JudgmentCriterion, PairwiseReturn,
};
use super::external::TargetKind;
use super::findings::FindingDisposition;
use super::restrictions::{FactEvaluation, ProposalInput};

// A request is decoded once and consumed; boxing its input would only add
// an allocation to the single path that reads it.
#[allow(clippy::large_enum_variant)]
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Request {
    Inspect {
        schema_version: u32,
        run_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        verification_subject: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        delivery_subject: Option<String>,
    },
    Submit {
        schema_version: u32,
        run_id: Option<String>,
        request_id: String,
        expected_revision: Option<String>,
        input: Input,
    },
    Launch {
        schema_version: u32,
        run_id: String,
        request_id: String,
        attempt_id: String,
    },
    Reconcile {
        schema_version: u32,
        run_id: String,
        request_id: String,
        attempt_id: String,
    },
    Evaluate {
        schema_version: u32,
        run_id: String,
        request_id: String,
        subject: String,
        /// Opaque: the retired operation is refused without reading it.
        evaluator: serde_json::Value,
    },
    PrepareReview {
        schema_version: u32,
        run_id: String,
        request_id: String,
        subject: String,
    },
    RecordReview {
        schema_version: u32,
        run_id: String,
        request_id: String,
        assignment_id: String,
        review: String,
        attestation: Option<ReviewerAttestation>,
    },
    QualifyReviewer {
        schema_version: u32,
        run_id: String,
        request_id: String,
        role: String,
        model: String,
        role_digest: String,
        fixture: String,
        review: String,
    },
    Deliver {
        schema_version: u32,
        run_id: String,
        request_id: String,
        subject: String,
    },
    /// Move an assignment's target ref to its commit (ADR 0013).
    Integrate {
        schema_version: u32,
        run_id: String,
        request_id: String,
        assignment_id: String,
        commit: String,
        /// The agent integrating; it holds the target's slot (ADR 0097).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        /// The run revision the caller saw; a different one writes nothing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_revision: Option<String>,
    },
    /// Hold new admissions, launches, integrations and deliveries of the run (ADR 0042).
    /// `checkpoint continue` releases the hold.
    Pause {
        schema_version: u32,
        run_id: String,
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Retire an unlaunched attempt or request stopping its execution (ADR 0042).
    Cancel {
        schema_version: u32,
        run_id: String,
        request_id: String,
        attempt_id: String,
    },
    /// A bounded `continue` (ADR 0011), recorded so that the same request
    /// id replays it. Only the `continue` command takes it; `ordinal`
    /// marks the record of one of its transitions.
    Continue {
        schema_version: u32,
        run_id: String,
        request_id: String,
        max_transitions: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ordinal: Option<u32>,
    },
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Input {
    Open {
        repository: PathBuf,
        baseline: String,
        policy_ref: String,
        #[serde(default)]
        scope: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        instruction_files: Vec<String>,
        /// Run budgets in addition to the ones the policy declares.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        budgets: Vec<Budget>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        deadlines: Vec<Deadline>,
        /// A tree with the user's changes that predate the run, which the
        /// run must preserve.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        existing_work: Option<String>,
        /// The kind of work, which selects delivery gates (ADR 0072).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_kind: Option<crate::kinds::WorkKind>,
        /// What a oneliner changes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        /// The project playbooks the kind selected (ADR 0084).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        playbooks: Vec<crate::playbook::Record>,
    },
    Reserve {
        verifier: String,
        subject: String,
        /// Digest of a kept failing input to replay; the command reads it
        /// at `$HAYDN_INPUT`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<String>,
        /// The subject is a deliberately broken variant, run to see whether
        /// the check catches it; its failure shows nothing about the change.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        probe: bool,
        /// Run only these cases or files, through the report's `select`
        /// template. The receipt records the narrowing, and a narrowed
        /// receipt never satisfies a criterion (ADR 0092).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        selection: Vec<String>,
    },
    Propose {
        binding: Binding,
        source: String,
        subject: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        probe: bool,
    },
    ArmCheckpoint {
        /// Defaults to `verifier_launch`; a run pause is requested with `pause`.
        #[serde(default, skip_serializing_if = "Transition::is_verifier_launch")]
        transition: Transition,
        verifier: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    ControlCheckpoint {
        hold_id: String,
        control: Control,
    },
    ReviseScope {
        scope: Vec<String>,
        reason: String,
    },
    /// The policy tree that replaces the run's policy.
    RevisePolicy {
        policy_tree: String,
        reason: String,
    },
    /// The requested outcome and acceptance criteria that replace the current task.
    ReviseTask {
        outcome: String,
        criteria: Vec<String>,
        reason: String,
    },
    /// The operator's numbered option for the decision presentation with this digest.
    Decide {
        decision_id: String,
        digest: String,
        option: u32,
    },
    OpenExperiment {
        protocol: Box<ExperimentProtocol>,
    },
    AdmitExperimentAttempt {
        experiment_id: String,
        arm: String,
    },
    RecordExperimentAttempt {
        experiment_id: String,
        attempt_id: String,
        observation: ExperimentObservation,
    },
    ReconcileExperimentEffect {
        experiment_id: String,
        effect_id: String,
        outcome: EffectOutcome,
    },
    ConcludeExperiment {
        experiment_id: String,
        conclusion: ExperimentConclusion,
    },
    /// Open competing arms of one task as an experiment (ADR 0073).
    OpenArena {
        spec: Box<ArenaSpec>,
    },
    /// Add a judgment criterion before any arm reports.
    AddArenaCriterion {
        experiment_id: String,
        criterion: JudgmentCriterion,
    },
    /// An arm is done: record what its own tree shows.
    ReportArenaArm {
        experiment_id: String,
        arm: String,
        commit: String,
    },
    /// An independent judge's score for every arm on every rubric item.
    RecordArenaJudgment {
        experiment_id: String,
        judge: JudgeAttestation,
        scores: Vec<ArenaScore>,
    },
    /// A judo arena's pairwise judgment in both orders, with the judge's
    /// standing for the project (ADR 0082).
    RecordArenaPairwise {
        experiment_id: String,
        returned: PairwiseReturn,
        standing: crate::taste::Standing,
    },
    /// Choose the arm that becomes the base.
    DecideArena {
        experiment_id: String,
        arm: String,
        /// Why the choice overrides a ranking; required when it does.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Attribute a candidate's changes and record which ones the scope
    /// does not cover.
    ReconcileScope {
        subject: String,
    },
    /// Record an advisory learned-restriction proposal (ADR 0047).
    ProposeRestriction {
        proposal: Box<ProposalInput>,
        /// Set only by `propose-restriction` from the trial runner, so a
        /// request cannot supply its own grades.
        #[serde(skip)]
        evaluation: Option<FactEvaluation>,
    },
    /// A playbook the run applies, with the digest of the bytes read (ADR 0084).
    UsePlaybook {
        playbook: crate::playbook::Record,
    },
    /// Record the disposition of a recorded review finding.
    /// An acceptance criterion delivery must wait for. Criteria can be
    /// added at any time; dropping one applies when you run it.
    AddCriterion {
        criterion_id: String,
        statement: String,
        proof: super::criteria::Proof,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        existing_behavior: bool,
        /// The user's latest ruling approved the criterion's property; the
        /// criterion keeps a link to it (ADR 0087).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ruling: bool,
    },
    SettleCriterion {
        criterion_id: String,
        settlement: super::criteria::Settlement,
    },
    /// Bind a counterexample criterion to the verifier that reproduces it
    /// on the real code (ADR 0087).
    BindCriterion {
        criterion_id: String,
        verifier: String,
    },
    /// Compare a report verifier's receipt on a candidate with its receipt
    /// on the run's base tree and record the delta (ADR 0069).
    CompareReport {
        verifier: String,
        subject: String,
    },
    /// What a lever covered and printed on a candidate: the digest its
    /// qualification must match (ADR 0075).
    RecordLever {
        verifier: String,
        subject: String,
    },
    /// What a verifier did on a candidate with a seeded fault: the evidence
    /// that its report can be trusted (ADR 0069).
    Qualify {
        verifier: String,
        subject: String,
        faulted: String,
        patch_digest: String,
        /// The commit the fault patch came from, when it was a real past mistake.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fault_from: Option<super::report_gate::FaultOrigin>,
        /// Which case of the qualification this run is; a fault by default.
        #[serde(default)]
        case: crate::honest::QualCase,
    },
    /// A past fix that could not be turned into a seeded fault: a merge
    /// commit, a pathspec that selects nothing, a patch that does not apply.
    FaultUnchecked {
        origin: super::report_gate::FaultOrigin,
        reason: String,
    },
    /// A case known to flake is quarantined: it still runs, up to three
    /// attempts, and never counts as a pass. The agent runs `quarantine_case`
    /// and it applies when it does (ADR 0092).
    Quarantine {
        verifier: String,
        case: String,
        reason: String,
    },
    /// A touched unit is excused from improving. It applies when the agent
    /// runs `waive_debt`, and is named as a waiver.
    WaiveDebt {
        verifier: String,
        debt: String,
        reason: String,
        /// The first millisecond the waiver no longer holds, when it ends.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_ms: Option<u64>,
    },
    /// A rule a correction restated is excused from being raised. It applies
    /// when the agent runs `waive_rule`, and is named as a waiver.
    WaiveRule {
        rule: String,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_ms: Option<u64>,
    },
    /// Propose a rule for the project's table, with how it is enforced.
    ProposeRule {
        text: String,
        level: crate::lessons::Level,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        check: Option<String>,
    },
    DisposeFinding {
        finding_id: String,
        criterion: String,
        disposition: FindingDisposition,
    },
    /// Admit parallel work that writes `writes` and integrates into
    /// `target_ref`, once it overlaps no active assignment and its
    /// prerequisites are integrated.
    Assign {
        target_ref: String,
        writes: Vec<String>,
        /// Path globs it reads; it waits for active assignments that write
        /// them (ADR 0077).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reads: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        resources: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        prerequisites: Vec<String>,
        /// The branch it is worked on; its worktree may edit `writes`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work_branch: Option<String>,
        /// The arena arm it works. Arms of one arena may write the same paths;
        /// only the chosen one integrates.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        arm: Option<ArmRef>,
    },
    /// Retire an active assignment; it can no longer integrate.
    RetireAssignment {
        assignment_id: String,
        reason: String,
    },
    /// Add a node to the run graph (ADR 0077).
    GraphAdd {
        node: crate::graph::Proposal,
    },
    /// Add the nodes the graph rules prescribed; each only while none exists
    /// for its event.
    GraphPrescribe {
        nodes: Vec<crate::graph::Proposal>,
    },
    /// Bind an enabled node to the agent that launches it.
    GraphFire {
        node: String,
        agent: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        family: Option<String>,
        /// The lease's TTL in milliseconds; the policy's when absent (ADR 0097).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttl_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<String>,
    },
    /// Finish a node, once its receipts exist. A named agent must own the node.
    GraphDone {
        node: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    /// Answer a decision whose parents are answered.
    GraphDecide {
        node: String,
        answer: crate::graph::Answer,
    },
    /// A node could not do its work. A named agent must own the node.
    GraphFail {
        node: String,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    /// Return an orphaned node or slot to the run, or every one of them.
    GraphReclaim {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<String>,
    },
    /// Take the integration slot of a target branch.
    SlotTake {
        target: String,
        agent: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttl_ms: Option<u64>,
    },
    /// Release the slot of a target branch. A named agent must hold it.
    SlotRelease {
        target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    /// Withdraw a node nothing waits for.
    GraphRetire {
        node: String,
        reason: String,
        /// A node whose lease is live or in grace is retired by its owner only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    /// Draft an outward write; haydn records it and never publishes it.
    DraftExternal {
        target: TargetKind,
        target_ref: String,
        body: String,
        /// The review thread the draft answers, with the evidence it cites.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply: Option<super::babysit::ReplyRecord>,
    },
    /// A rerun the agent was allowed or a review claim it tried to
    /// reproduce, recorded by `haydn change rerun` and `change claim`.
    RecordBabysit {
        record: super::babysit::BabysitRecord,
    },
    /// The operator's approval of the draft whose body has this digest.
    ApproveExternal {
        draft_id: String,
        body_digest: String,
    },
    /// The operator's refusal of the draft whose body has this digest. The
    /// draft stays, marked rejected.
    RejectExternal {
        draft_id: String,
        body_digest: String,
    },
    /// Where the agent published an approved draft, and the digest of the
    /// body it published. It needs no run revision.
    RecordPublished {
        draft_id: String,
        body_digest: String,
        url: String,
    },
    /// The review state the provider reported for the run's change
    /// request. Only `haydn external approvals` submits it.
    ObserveApprovals {
        review: ProviderReview,
    },
    /// Metered usage the agent or host observed, charged once per request id.
    /// It needs no run revision: a report can arrive while the run moves on.
    ReportUsage {
        unit: Unit,
        amount: u64,
        /// The attempt the usage belongs to; absent for work outside any attempt.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attempt_id: Option<String>,
    },
}

/// The JSON Schema of one `haydn coordinator` request.
pub fn schema() -> schemars::Schema {
    schemars::schema_for!(Request)
}
