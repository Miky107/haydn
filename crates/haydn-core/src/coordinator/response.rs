//! What the coordinator and the run-lifecycle commands report. Every
//! response names its shape in `disposition`; recorded responses are
//! replayed from the run store, so they read back.

use std::path::PathBuf;

use schemars::{JsonSchema, Schema};
use serde::{Deserialize, Serialize};

use super::approvals::{ApprovalRecord, ProviderFailure};
use super::assignments::{AssignmentDecision, AssignmentRefusal, Integration, IntegrationRefusal};
use super::continuation::{ContinueReport, Transition};
use super::control::Stop;
use super::delivery::{Delivery, DeliveryEvidence};
use super::evaluation::{Evaluation, Independence, ProtocolSummary};
use super::experiments::{
    ArenaStep, AttemptAdmission, AttemptRecord, EffectReconciliation, ExperimentDecision,
    ExperimentRefusal, ExperimentStop,
};
use super::external::ExternalDraft;
use super::findings::RecordedDisposition;
use super::policy::PolicyRevision;
use super::receipt::Receipt;
use super::restrictions::RestrictionProposal;
use super::scope::{ScopeReconciliation, ScopeRevision};
use super::task::{Choice, Decision, TaskRevision};
use super::{Attempt, AttemptState};
use crate::checkpoint::Checkpoint;
use crate::repository::{Binding, BoundWorkflow, DeliveryPolicy, PolicyConflict};
use crate::review::Packet;

/// One case a qualification ran.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct QualRan {
    pub case: crate::honest::QualCase,
    /// The check behaved as the case demands.
    pub behaved: bool,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Response {
    schema_version: u32,
    #[serde(flatten)]
    pub(super) disposition: Disposition,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "disposition", rename_all = "snake_case")]
pub(super) enum Disposition {
    Unsupported(Reason),
    Rejected(Rejection),
    Declined(Reason),
    Stale(Reason),
    Conflict(Reason),
    Pending(Reason),
    Unchanged(Reason),
    Accepted {
        run_id: String,
        decided_revision: String,
    },
    Armed {
        run_id: String,
        checkpoint_id: String,
        decided_revision: String,
        claimed_attempt_ids: Vec<String>,
    },
    Withdrawn(CheckpointDecision),
    StepExists(CheckpointDecision),
    Continued(CheckpointDecision),
    StepAllowed(CheckpointDecision),
    ScopeRevised {
        run_id: String,
        decided_revision: String,
        scope_revision: Option<ScopeRevision>,
    },
    /// The operator replaced the task; held work waits on `decision`, if any.
    PolicyRevised {
        run_id: String,
        decided_revision: String,
        policy_revision: Box<PolicyRevision>,
    },
    TaskRevised {
        run_id: String,
        decided_revision: String,
        task_revision: Box<TaskRevision>,
        decision: Option<Box<Decision>>,
    },
    DecisionSettled {
        run_id: String,
        decision_id: String,
        option: u32,
        choice: Choice,
        attempt_ids: Vec<String>,
        decided_revision: String,
    },
    /// The answer arrived after the decision's premise changed; `replacement` asks again.
    DecisionRepresented {
        run_id: String,
        superseded_id: String,
        replacement: Option<Box<Decision>>,
        decided_revision: String,
    },
    /// The attempt belongs to an earlier task revision and cannot launch.
    RevisionHeld {
        run_id: String,
        attempt_id: String,
        task_revision: u32,
        decision_id: Option<String>,
        decided_revision: String,
    },
    /// The candidate's changes, attributed; `blocking` lists the paths
    /// that hold delivery until the scope covers them or they go.
    ScopeReconciled {
        run_id: String,
        decided_revision: String,
        reconciliation: ScopeReconciliation,
        blocking: Vec<String>,
    },
    /// A criterion was added, attested or dropped.
    CriterionRecorded {
        run_id: String,
        criterion_id: String,
        decided_revision: String,
    },
    /// A report verifier's comparison with its base, or a waiver, was recorded.
    ReportRecorded {
        run_id: String,
        verifier: String,
        decided_revision: String,
    },
    /// A rule was proposed or waived.
    RuleRecorded {
        run_id: String,
        rule: String,
        decided_revision: String,
    },
    /// A playbook the run applies was recorded.
    PlaybookRecorded {
        run_id: String,
        file: String,
        digest: String,
        decided_revision: String,
    },
    /// What a verifier did on a tree with a seeded fault. `refused` says why
    /// it qualifies nothing.
    QualificationRecorded {
        run_id: String,
        verifier: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        detected_by: Option<String>,
        /// The cases that failed on the faulted tree and passed on the
        /// candidate; a fault with case-level results is caught by these.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        caught_by_cases: Vec<String>,
        patch_digest: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refused: Option<String>,
        /// The case this run was and whether the check behaved as it demands.
        #[serde(default)]
        case: crate::honest::QualCase,
        #[serde(default)]
        behaved: bool,
        /// Every case the qualification has run for this instrument, so far.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        cases_ran: Vec<QualRan>,
        decided_revision: String,
    },
    /// A past fix could not be turned into a seeded fault; it stays on the
    /// run as not checkable, never as a pass.
    FaultUnchecked {
        run_id: String,
        commit: String,
        reason: String,
        decided_revision: String,
    },
    FindingDisposed {
        run_id: String,
        decided_revision: String,
        finding: RecordedDisposition,
    },
    /// A recorded outward write that waits for the operator's approval.
    ExternalDrafted {
        run_id: String,
        decided_revision: String,
        draft: Box<ExternalDraft>,
    },
    /// The operator approved the draft's body; the agent may publish it.
    ExternalApproved {
        run_id: String,
        decided_revision: String,
        draft: Box<ExternalDraft>,
    },
    /// The operator rejected the draft's body; it stays a draft and is
    /// never published.
    ExternalRejected {
        run_id: String,
        decided_revision: String,
        draft: Box<ExternalDraft>,
    },
    /// The agent published the approved body at `draft.publication.url`.
    ExternalPublished {
        run_id: String,
        decided_revision: String,
        draft: Box<ExternalDraft>,
    },
    /// A rerun allowed or a claim reproduced while babysitting was recorded.
    BabysitRecorded {
        run_id: String,
        decided_revision: String,
    },
    /// The provider's review state, recorded against the tree of its head.
    ApprovalsObserved {
        run_id: String,
        decided_revision: String,
        record: Box<ApprovalRecord>,
        /// Reviewers whose only approvals are on older commits; they do not count.
        stale_approvals: Vec<String>,
    },
    /// The provider could not report the review state; nothing was recorded
    /// and the approvals gate stays as it was.
    ProviderUnavailable {
        run_id: String,
        reason: ProviderFailure,
        detail: String,
    },
    /// Advisory: adopting it is an operator policy revision.
    RestrictionProposed {
        run_id: String,
        decided_revision: String,
        proposal: Box<RestrictionProposal>,
    },
    Reserved(AttemptDecision),
    Approved(Approval),
    LaunchClaimed(AttemptDecision),
    AttemptAlreadyDisposed {
        attempt_id: String,
        state: AttemptState,
    },
    CheckpointHeld {
        run_id: String,
        attempt_id: String,
        checkpoint_ids: Vec<String>,
        decided_revision: String,
    },
    /// A held checkpoint or run pause stops this transition before it crosses.
    TransitionHeld {
        run_id: String,
        boundary: HeldBoundary,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
        checkpoint_ids: Vec<String>,
        decided_revision: String,
    },
    /// The run is paused; continuing the hold applies when you run it.
    Paused {
        run_id: String,
        hold_id: String,
        decided_revision: String,
        /// Reserved or approved attempts whose launch the pause now holds.
        held_attempt_ids: Vec<String>,
        /// Attempts already launched; the pause does not stop them.
        active_attempt_ids: Vec<String>,
    },
    CancellationRecorded {
        run_id: String,
        attempt_id: String,
        decided_revision: String,
        state: AttemptState,
        stop: Stop,
    },
    /// A run budget ceiling refuses the admission (ADR 0030).
    BudgetExhausted {
        run_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        attempt_id: Option<String>,
        budget_id: String,
        limit: u64,
        settled: u64,
        outstanding: u64,
    },
    /// A metered usage report is recorded (ADR 0030).
    UsageRecorded {
        run_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        attempt_id: Option<String>,
        decided_revision: String,
        /// Run-wide metered ceilings the reported usage has reached; they
        /// hold new work.
        held_budget_ids: Vec<String>,
    },
    /// A recorded deadline has expired for this boundary (ADR 0045).
    DeadlineExpired {
        run_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        attempt_id: Option<String>,
        deadline_ids: Vec<String>,
        observed_at_ms: u64,
        decided_revision: String,
    },
    /// A design experiment is open for attempts (ADR 0049).
    ExperimentOpened(ExperimentDecision),
    /// The experiment is recorded, but no attempt can be admitted.
    ExperimentNotAdmitted(ExperimentRefusal),
    ExperimentAttemptAdmitted(AttemptAdmission),
    ExperimentAttemptRecorded(Box<AttemptRecord>),
    ExperimentEffectReconciled(EffectReconciliation),
    /// A limit, the grant or the stop condition ended admission.
    ExperimentStopped(ExperimentStop),
    ExperimentConcluded(ExperimentDecision),
    /// An arena step was recorded (ADR 0073); `verdict` says what is left.
    Arena(ArenaStep),
    AssignmentAdmitted(AssignmentDecision),
    AssignmentNotAdmitted(AssignmentRefusal),
    AssignmentRetired(AssignmentDecision),
    /// A run graph transition was applied (ADR 0077).
    GraphChanged(super::graph::GraphChange),
    /// A run graph transition was refused, with what is missing.
    GraphRefused(super::graph::GraphRefusal),
    Integrated(Integration),
    IntegrationBlocked(IntegrationRefusal),
    /// A `continue` invocation, its transitions and why it stopped (ADR 0011).
    ContinuationRecorded {
        run_id: String,
        report: Box<ContinueReport>,
    },
    /// One transition of a continuation, recorded as it completes.
    ContinuationStepped {
        run_id: String,
        continuation_id: String,
        ordinal: u32,
        transition: Box<Transition>,
    },
    Observed {
        run_id: String,
        attempt_id: String,
        observed_revision: String,
        receipt: Option<Receipt>,
    },
    EvaluationClaimed {
        run_id: String,
        evaluation_id: String,
        decided_revision: String,
        /// Released with the claim; the recorded claim and its replays omit it.
        #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
        assignment: Option<Assignment>,
        /// Which review round this packet is (ADR 0098).
        #[serde(default = "first_round")]
        round: u32,
        /// What a round past the cap should be done with; a suggestion.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        advice: Option<String>,
    },
    EvaluationRecorded {
        run_id: String,
        evaluation_id: String,
        decided_revision: String,
        independence: Independence,
        /// The round's blocking findings, notes, marks and next step.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protocol: Option<ProtocolSummary>,
    },
    ReviewerQualified {
        run_id: String,
        decided_revision: String,
        role: String,
        model: String,
        role_digest: String,
        fixture: String,
        /// Whether the reviewer's findings located the seeded defect.
        found: bool,
    },
    DeliveryReady(DeliveryPreview),
    DeliveryPending(DeliveryPreview),
    LocalDeliveryRecorded {
        run_id: String,
        delivery_id: String,
        decided_revision: String,
        evidence: DeliveryEvidence,
    },
    Recorded {
        run_id: String,
        request_id: String,
        /// The response first recorded for the request.
        decision: Box<Response>,
    },
    Inspected(Box<Inspection>),
    VerificationOutsideScope {
        subject: String,
        run_id: String,
        revision: String,
        paths: Vec<String>,
        /// Always empty: no check applies to a subject outside the scope.
        checks: Vec<Check>,
    },
    VerificationInspected(Box<Verification>),
    HandoffInspected(Box<Handoff>),
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct Reason {
    reason: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct Rejection {
    pub reason: String,
    /// Changed paths outside the run scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paths: Option<Vec<String>>,
}

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum HeldBoundary {
    /// Reserving or proposing a new attempt.
    Admission,
    Delivery,
    Integration,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct CheckpointDecision {
    pub run_id: String,
    pub checkpoint_id: String,
    pub decided_revision: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct AttemptDecision {
    pub run_id: String,
    pub attempt_id: String,
    pub decided_revision: String,
}

/// An approval names the runner it bound and how strongly that runner isolates the command.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct Approval {
    #[serde(flatten)]
    pub decision: AttemptDecision,
    pub runner: String,
    pub isolation: crate::isolation::Isolation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<crate::isolation::IsolationWarning>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Assignment {
    pub schema_version: u32,
    pub assignment_id: String,
    pub packet: Packet,
    /// The draft-07 JSON Schema of the review draft.
    pub review_schema: Schema,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct DeliveryPreview {
    pub run_id: String,
    pub revision: String,
    pub evidence: DeliveryEvidence,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Next {
    SelectVerifier,
    AwaitApproval,
    CheckpointHeld,
    /// The next attempt belongs to an earlier task revision and waits on a decision.
    RevisionHeld,
    /// A run pause holds new work until the local operator continues it.
    Paused,
    Launch,
    ReconcileAttempt,
    InterpretReceipt,
    /// The latest candidate passed every required check; delivery is next.
    Deliver,
    /// Every check on the latest candidate passed and the run's policy
    /// declares no delivery.
    Verified,
    /// A local delivery is recorded for the latest candidate.
    Delivered,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct Inspection {
    pub run_id: String,
    pub revision: String,
    pub next: Next,
    pub repository: PathBuf,
    pub baseline: String,
    pub policy_tree: String,
    pub scope: Vec<String>,
    pub verifications: Vec<Binding>,
    pub diagnostics: Vec<String>,
    pub scope_revisions: Vec<ScopeRevision>,
    pub policy_sources: Vec<String>,
    pub command_sources: Vec<String>,
    pub attempts: Vec<Attempt>,
    pub checkpoints: Vec<Checkpoint>,
    pub evaluations: Vec<Evaluation>,
    pub delivery_policy: Option<DeliveryPolicy>,
    pub deliveries: Vec<Delivery>,
    #[serde(default)]
    pub task_revisions: Vec<TaskRevision>,
    #[serde(default)]
    pub decisions: Vec<Decision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub policy_revisions: Vec<PolicyRevision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<BoundWorkflow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub policy_conflicts: Vec<PolicyConflict>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct Verification {
    pub run_id: String,
    pub revision: String,
    pub policy_tree: String,
    pub subject: String,
    pub checks: Vec<Check>,
    pub diagnostics: Vec<String>,
    /// The latest evaluation of the subject.
    pub evaluation: Option<Evaluation>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct Check {
    pub verifier: String,
    pub criterion: String,
    pub disposition: String,
    pub attempt_id: Option<String>,
    pub receipt: Option<Receipt>,
    pub affected_verifier_inputs: Vec<String>,
    pub case_handoff: Vec<CaseHandoff>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct CaseHandoff {
    pub case: String,
    #[serde(flatten)]
    pub disposition: CaseDisposition,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "disposition", rename_all = "snake_case")]
pub enum CaseDisposition {
    Reused {
        attempt_id: String,
        source_subject: String,
        runner: Option<String>,
        inputs: Vec<String>,
    },
    CurrentReceiptRequired,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct Handoff {
    pub run_id: String,
    pub revision: String,
    pub repository: PathBuf,
    pub subject: String,
    pub baseline: String,
    pub policy_tree: String,
    pub scope: Vec<String>,
    /// The latest scope revision.
    pub scope_revision: Option<ScopeRevision>,
    /// A `verification_inspected` or `verification_outside_scope` response.
    pub verification: Response,
    /// A `delivery_ready` or `delivery_pending` response.
    pub delivery: Response,
    pub pending_attempts: Vec<PendingAttempt>,
    pub checkpoints: Vec<Checkpoint>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct PendingAttempt {
    pub attempt_id: String,
    pub subject: String,
    pub disposition: AttemptState,
}

impl Response {
    /// The transition named a revision the run is no longer at, so it wrote
    /// nothing (`--if-revision`; ADR 0097).
    pub fn is_stale(&self) -> bool {
        matches!(self.disposition, Disposition::Stale(_))
    }

    /// The run a recorded response decided on, if it names one.
    /// An attempt is reserved and waits for its next step.
    pub fn is_reserved(&self) -> bool {
        matches!(self.disposition, Disposition::Reserved(_))
    }

    pub(super) fn run_id(&self) -> Option<&str> {
        use Disposition::*;
        match &self.disposition {
            Accepted { run_id, .. }
            | Armed { run_id, .. }
            | ScopeRevised { run_id, .. }
            | TaskRevised { run_id, .. }
            | PolicyRevised { run_id, .. }
            | DecisionSettled { run_id, .. }
            | DecisionRepresented { run_id, .. }
            | RevisionHeld { run_id, .. }
            | ScopeReconciled { run_id, .. }
            | FindingDisposed { run_id, .. }
            | CriterionRecorded { run_id, .. }
            | ReportRecorded { run_id, .. }
            | RuleRecorded { run_id, .. }
            | PlaybookRecorded { run_id, .. }
            | QualificationRecorded { run_id, .. }
            | FaultUnchecked { run_id, .. }
            | ExternalDrafted { run_id, .. }
            | ExternalApproved { run_id, .. }
            | ExternalRejected { run_id, .. }
            | ExternalPublished { run_id, .. }
            | ApprovalsObserved { run_id, .. }
            | BabysitRecorded { run_id, .. }
            | RestrictionProposed { run_id, .. }
            | CheckpointHeld { run_id, .. }
            | TransitionHeld { run_id, .. }
            | Paused { run_id, .. }
            | CancellationRecorded { run_id, .. }
            | BudgetExhausted { run_id, .. }
            | UsageRecorded { run_id, .. }
            | ContinuationRecorded { run_id, .. }
            | ContinuationStepped { run_id, .. }
            | DeadlineExpired { run_id, .. }
            | Observed { run_id, .. }
            | EvaluationClaimed { run_id, .. }
            | EvaluationRecorded { run_id, .. }
            | ReviewerQualified { run_id, .. }
            | LocalDeliveryRecorded { run_id, .. }
            | Recorded { run_id, .. }
            | VerificationOutsideScope { run_id, .. } => Some(run_id),
            Withdrawn(decision)
            | StepExists(decision)
            | Continued(decision)
            | StepAllowed(decision) => Some(&decision.run_id),
            Reserved(decision) | LaunchClaimed(decision) => Some(&decision.run_id),
            Approved(approval) => Some(&approval.decision.run_id),
            DeliveryReady(preview) | DeliveryPending(preview) => Some(&preview.run_id),
            Inspected(inspection) => Some(&inspection.run_id),
            VerificationInspected(verification) => Some(&verification.run_id),
            HandoffInspected(handoff) => Some(&handoff.run_id),
            ExperimentOpened(decision) | ExperimentConcluded(decision) => Some(&decision.run_id),
            ExperimentNotAdmitted(refusal) => Some(&refusal.run_id),
            ExperimentAttemptAdmitted(admission) => Some(&admission.run_id),
            ExperimentAttemptRecorded(record) => Some(&record.run_id),
            ExperimentEffectReconciled(effect) => Some(&effect.run_id),
            ExperimentStopped(stop) => Some(&stop.run_id),
            Arena(step) => Some(&step.run_id),
            AssignmentAdmitted(decision) | AssignmentRetired(decision) => Some(&decision.run_id),
            AssignmentNotAdmitted(refusal) => Some(&refusal.run_id),
            GraphChanged(change) => Some(&change.run_id),
            GraphRefused(refusal) => Some(&refusal.run_id),
            Integrated(integration) => Some(&integration.run_id),
            IntegrationBlocked(refusal) => Some(&refusal.run_id),
            Unsupported(_)
            | Rejected(_)
            | Declined(_)
            | Stale(_)
            | Conflict(_)
            | Pending(_)
            | Unchanged(_)
            | ProviderUnavailable { .. }
            | AttemptAlreadyDisposed { .. } => None,
        }
    }
}

impl From<Disposition> for Response {
    fn from(disposition: Disposition) -> Self {
        Self {
            schema_version: 1,
            disposition,
        }
    }
}

/// A response that only says why nothing was decided.
pub(super) fn refuse(kind: fn(Reason) -> Disposition, reason: impl Into<String>) -> Response {
    kind(Reason {
        reason: reason.into(),
    })
    .into()
}

pub(super) fn reject(reason: impl Into<String>) -> Response {
    Disposition::Rejected(Rejection {
        reason: reason.into(),
        paths: None,
    })
    .into()
}

fn first_round() -> u32 {
    1
}
