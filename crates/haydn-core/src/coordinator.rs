mod agent_text;
mod approvals;
mod archive;
mod assignments;
mod attribution;
mod audit;
mod automatic;
mod autonomy;
mod babysit;
mod babysit_run;
mod chat_approval;
mod context;
mod continuation;
mod control;
mod criteria;
mod delivery;
mod egress;
#[cfg(test)]
pub(crate) use egress::gate as egress_gate;
pub use egress::{gate_push, is_send};
mod enforcement;
pub use enforcement::enforcement;
mod evaluation;
mod execution;
mod experiments;
mod export;
mod external;
mod findings;
mod follow;
mod generation;
mod graph;
mod guard;
mod honest_gate;
mod hook;
mod hygiene;
mod hypotheses;
mod interrogation;
mod kept;
mod kinds;
mod latency;
mod lease;
mod lever_gate;
mod limits;
mod obligations;
mod observe;
mod opening;
mod performance;
mod playbook;
mod policy;
mod porcelain;
pub mod ports;
mod preview;
mod properties;
mod publish;
pub mod quality;
mod recall;
mod receipt;
mod reflect;
mod report_gate;
mod request;
mod response;
mod restrictions;
mod resume;
mod retention;
mod rules;
mod rulings;
mod runs;
mod scope;
mod scope_review;
mod session;
mod shell;
pub use shell::commit_messages;
mod planning;
mod signals;
pub use planning::{
    DesignState, Handoff as ColdReadHandoff, Prepared as ColdReadPacket, ReadRecorded, Ruled,
    cold_read_handoff, prepare_cold_read, record_cold_read, record_design, record_document,
    rule_on_difference,
};
mod standing;
mod status;
mod task;
#[cfg(test)]
mod tests;
mod trail;
mod unmet;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::cases::ReportState;
use crate::checkpoint::{self, Checkpoint, Control, State, Step, Transition};
use crate::isolation::IsolationWarning;
use crate::repository::{
    Binding, BoundWorkflow, Change, DeliveryPolicy, PolicyConflict, RepositoryProvider,
    RepositoryView, policy_on_tree, validate_proposal, verifiers_outside_scope,
};
use lease::Lease;
pub use lease::LeaseStatus;
use ports::{
    Clock, ExecutionBackend, Executor, Operator, Records, RunContext, RunStore, Transaction,
    TrialRunner,
};

pub use agent_text::{Classified, Inventory, Proposed, classify, inventory, propose};
pub use approvals::{
    AuthorKind, CheckAttribution, CheckOrigin, CheckState, ProviderApproval, ProviderCheck,
    ProviderError, ProviderFailure, ProviderReview, ProviderThread, attribute_checks,
    observe_approvals,
};
pub use archive::{Archival, archive_run, show_artifact};
pub use assignments::integrate;
pub use attribution::{Attribution, CaseHistory, attribute, case_history};
pub use audit::self_audit;
pub use automatic::{
    AttemptEnvironment, PendingApproval, approve_automatically, awaiting_approval,
};
pub use autonomy::{Savepoint, SavepointReport, SavepointRequest, savepoint, savepoint_of};
pub use babysit::{Mode as BabysitMode, ReplyKind, ReplyRecord};
pub use babysit_run::{
    ClaimJudgment, NextReport as BabysitNext, RerunReport, approve_group, claim_attempt,
    draft_reply, next as babysit_next, rerun as babysit_rerun,
};
pub use chat_approval::{
    ChatApproval, ChatOperator, ChatState, LIFETIME_MS as APPROVAL_LIFETIME_MS, Reply, answer,
    refused as refused_before, settle as settle_chat_approvals,
};
pub use continuation::{ContinueReport, approved_runner, attempt_runner, continue_run};
use criteria::Criterion;
pub use criteria::{Proof, Settlement, settle_criterion, undeclared_check};
pub use delivery::deliver;
use delivery::{Delivery, approved_attempt, verification_disposition, verifier_input_status};
pub use evaluation::{
    Escalation, Marked, ProtocolSummary, ReviewerAttestation, prepare_review, qualify_reviewer,
    record_review, seeded_assignment,
};
use evaluation::{Evaluation, review_for_delivery};
pub use execution::supervise;
use execution::{launch, observe_execution};
pub use experiments::{
    ArenaArmSpec, ArenaPacket, ArenaSpec, ArmRef, ExperimentReport, JudgeSubmission,
    JudgmentCriterion, JudoFacts, JudoPackets, JudoSpec, PairwiseReturn,
};
pub use export::{Selection, export_receipt};
pub use external::{TargetKind, approve_external, draft_external, record_publication};
pub use findings::{Evidence, FindingDisposition, FindingReport, dispose_finding};
pub use follow::follow;
pub use generation::generated_evidence;
use generation::regeneration_check;
pub use graph::{
    GraphView, Lending, NextReport, PlanReport, ReclaimPlan, SlotsReport, add_node, decide_node,
    fail_node, finish_node, fire_node, heartbeat, next, node_lease_state, packet, plan, prescribe,
    reclaim_orphans, reclaim_plan, release_slot, retire_node, show as show_graph, show_slots,
    take_slot,
};
pub use honest_gate::{
    Section as HonestSection, case_gate_effects, latest_results, quarantine_case, quarantined,
    section as honest_section,
};
pub use hook::{HookEvent, HookVerdict, bound_request, hook, unreadable_hooks};
pub use hygiene::{PruneReport, footprints, prune_runs};
pub use porcelain::BaseRehomed;

/// Cancel the runs of `cwd`'s repository that are over, and say so to the
/// agent: those whose branch no longer exists and those whose commits are all
/// on the default branch. Nothing is deleted; `None` when there was none.
pub fn retire_ended_runs(context: RunContext<'_>, cwd: &Path) -> Result<Option<String>> {
    hygiene::retire_ended(context.store, context.repositories, context.clock, cwd)
}
pub use interrogation::{
    Claim, Interrogated, Judgment, PlanItem, Replay, Stage, Submission, drop_claim,
    interrogation_status, judge_packet, prepare_interrogation, record_submission, record_verdicts,
    reproduction_plan, settle_reproduction, verification_plan,
};
pub use kept::{
    InputKind, KeepInput, Keeping, KeptInputReport, ReductionPlan, keep_input, reduction_plan,
    replay_result, run_revision,
};
pub use lever_gate::{
    Section as LeverSection, declares_lever, record_lever, section as lever_section,
};
pub use limits::BudgetReport;
use limits::{Assessment, Boundary, RunLimits};
pub use observe::{LogEntry, Logged, Observed, Observer, record_log, record_recall, record_report};
pub use performance::{
    ExecutedSet, LimiterRecorded, MeasuredAttempt, MeasurementRecorded, MeasuringPlan,
    PerformanceReport, PerformanceRun, ProtocolRecorded, Stopped, declare_protocol,
    measured_attempt, measuring_plan, performance_report, record_executed, record_limiter,
    record_measurement,
};
pub use playbook::{PlaybookUsed, use_playbook};
use policy::{PolicyRevision, apply_policy_change, workflow_step};
pub use policy::{WorkflowStep, revise_policy};
pub use porcelain::{
    CheckChoice, add_arena_criterion, add_criterion, assign, attempt_excerpt, bind_criterion,
    current_run, decide_arena, judge_arena, judge_pairwise, judo_outcome, judo_packet,
    latest_observation, latest_run, open_arena, printed_evidence, rehome_base, report,
    report_arena_arm, reserve_check, retire_assignment, ruling_locator, run_baseline, start_run,
    verified_trees, working_checkout,
};
pub use preview::{PreviewReport, preview};
pub use publish::{PublishDecision, admit_publication, revoke_publication};
pub use recall::{
    Inputs as RecallInputs, Options as RecallOptions, Recall, ThreadStatus, recall, thread_status,
};
pub use receipt::Outcome;
use receipt::Receipt;
pub use reflect::reflect_facts;
pub use report_gate::{
    DebtLine, FaultOrigin, Section as ReportSection, SectionOutcome, WaivedLine, base_needed,
    compare_report, declares_report, qualify_instrument, section as report_section, verifier_files,
    waive_debt,
};
pub use request::schema as request_schema;
use request::{Input, Request};
pub use response::Response;
use response::{
    Approval, AttemptDecision, CaseDisposition, CaseHandoff, Check, CheckpointDecision,
    Disposition, Handoff, Inspection, Next, PendingAttempt, Rejection, Verification, refuse,
    reject,
};
pub use restrictions::{
    FactCase, ProposalInput, RestrictionReport, TrialGrade, propose_restriction,
};
pub use resume::{ContinueOutput, Resume, resume_point};
pub use retention::{Pruning, prune_artifacts};
pub use rules::{
    Corrected, RuleLine, RulesView, policy_block, propose_rule, record_correction, rules_view,
    waive_rule,
};
pub use runs::{
    RequestRecord, RunFilter, RunHistory, RunList, RunStatus, history, list_runs, request_run_id,
    search_runs, show_request, transferable,
};
pub use scope::revise_scope;
use scope::{ScopeRevision, apply_scope_change, in_scope, scope_exclusions};
pub use scope_review::{ChangeGroup, GroupingRequest, ScopeReviewPacket, scope_review};
pub use signals::{design_policy, signals_for_run, signals_standalone};
use standing::StandingApproval;
pub use standing::{Revocation, revoke_standing};
pub use status::{NextAction, StatusReport, status};
use task::{Decision, TaskRevision};
pub use task::{decide, revise_task};
pub use trail::{TrailFormat, render as render_trail, timestamp, trail};

use crate::gates::{GateClass, GateModes, HookPolicy};

const CASES_PASSED: &str = "configured_cases_reported_pass";
/// A verifier without a case report whose command exited cleanly.
const EXIT_SUCCEEDED: &str = "command_succeeded_without_case_detail";

#[derive(Deserialize, Serialize)]
struct Run {
    id: String,
    revision: i64,
    repository: PathBuf,
    baseline: String,
    policy_tree: String,
    scope: Vec<String>,
    /// Additional instruction file names supplied when the run was opened.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    instruction_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    scope_revisions: Vec<ScopeRevision>,
    bindings: Vec<Binding>,
    policy_sources: Vec<String>,
    command_sources: Vec<String>,
    diagnostics: Vec<String>,
    attempts: Vec<Attempt>,
    #[serde(default)]
    checkpoints: Vec<Checkpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    supervision_handoff: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    evaluations: Vec<Evaluation>,
    /// Adversarial passes over candidates (ADR 0076).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    interrogations: Vec<interrogation::Interrogation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delivery_policy: Option<DeliveryPolicy>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    deliveries: Vec<Delivery>,
    #[serde(default, skip_serializing_if = "RunLimits::is_empty")]
    limits: RunLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lease: Option<Lease>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    experiments: Vec<experiments::Experiment>,
    /// Competing arms registered as experiments (ADR 0073).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    arenas: Vec<experiments::Arena>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    task_revisions: Vec<TaskRevision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    decisions: Vec<Decision>,
    /// The tree of the work that existed when the run opened; its changes
    /// belong to the user, not the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    existing_work: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    finding_dispositions: Vec<findings::RecordedDisposition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    scope_reconciliations: Vec<scope::ScopeReconciliation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    policy_revisions: Vec<PolicyRevision>,
    /// The check order of the policy file that governs the whole scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workflow: Option<BoundWorkflow>,
    /// Verifier ids that several policy files govern; reserving one waits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    policy_conflicts: Vec<PolicyConflict>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    assignments: Vec<assignments::WorkAssignment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    performance: Vec<crate::performance::Comparison>,
    /// Advisory learned-restriction proposals (ADR 0047).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    restriction_proposals: Vec<restrictions::RestrictionProposal>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    kept_inputs: Vec<kept::KeptInput>,
    /// The root policy's retention when the run opened; absent means the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retention: Option<crate::artifacts::RetentionPolicy>,
    /// The root policy's verification isolation when the run opened; absent means the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verification: Option<crate::isolation::VerificationPolicy>,
    /// The bars of `[report.bars]` when the run opened or its policy last changed.
    #[serde(default, skip_serializing_if = "crate::reports::Bars::is_default")]
    report_bars: crate::reports::Bars,
    /// `[mutants]` and `[quality]` when the run opened or its policy last changed.
    #[serde(default, skip_serializing_if = "crate::quality::Policy::is_default")]
    quality: crate::quality::Policy,
    /// Rejected attempts kept as git bundles in the store, each with its
    /// base, head and reason (ADR 0099).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    bundles: Vec<crate::quality::Bundle>,
    /// The kind of work declared at `start`; none keeps the gates every run has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<crate::kinds::WorkKind>,
    /// What a oneliner changes, in its own words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    /// What `[work_kinds]` lets a oneliner change when the run opened or its policy last changed.
    #[serde(default, skip_serializing_if = "crate::kinds::Limits::is_default")]
    work_kind_limits: crate::kinds::Limits,
    /// The project's table of rules when the run opened or its policy last changed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rules: Vec<crate::lessons::Rule>,
    /// Rules proposed in this run; the operator adopts them into the policy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rule_proposals: Vec<rules::RuleProposal>,
    /// Rules the operator excused from being raised, each until a day.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rule_waivers: Vec<rules::RuleWaiver>,
    /// The moment a reading that knows the time judges expiring waivers
    /// against; never stored.
    #[serde(skip)]
    as_of_ms: std::cell::Cell<Option<u64>>,
    /// What `[design]` sets for the signals and the taste judge when the run opened or its policy last changed.
    #[serde(default, skip_serializing_if = "crate::signals::Policy::is_default")]
    design: crate::signals::Policy,
    /// Each report verifier's comparison with its base, newest last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    report_gates: Vec<report_gate::ReportGate>,
    /// Touched units the operator excused from improving.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    report_waivers: Vec<report_gate::Waiver>,
    /// Cases the operator knows to flake: still run, up to three attempts,
    /// and never credited as passes (ADR 0092).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    quarantine: Vec<honest_gate::Quarantined>,
    /// Seeded faults the report verifiers did or did not catch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    qualifications: Vec<report_gate::Qualification>,
    /// Seeded defects a reviewer role was or was not shown to find (ADR 0098).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    reviewer_qualifications: Vec<crate::protocol::Qualification>,
    /// What each lever covered and printed when `check` measured a candidate (ADR 0075).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    lever_gates: Vec<lever_gate::LeverGate>,
    /// The playbooks the run applies, each with its digest (ADR 0084).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    playbooks: Vec<crate::playbook::Record>,
    /// The enforcement mode of each delivery gate.
    #[serde(default, skip_serializing_if = "GateModes::is_default")]
    gates: GateModes,
    /// What `haydn hook` enforces in a host session.
    #[serde(default, skip_serializing_if = "HookPolicy::is_default")]
    hooks: HookPolicy,
    /// Outward writes the agent drafted, in draft order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    external_drafts: Vec<external::ExternalDraft>,
    /// Provider review states, oldest first; the latest one counts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    provider_approvals: Vec<approvals::ApprovalRecord>,
    /// Reruns allowed and review claims reproduced while babysitting (ADR 0085).
    #[serde(default, skip_serializing_if = "babysit::Babysit::is_empty")]
    babysit: babysit::Babysit,
    /// The operator's admission to publish the run's branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    publication: Option<publish::PublishAdmission>,
    /// Confirmations that also cover later attempts (ADR 0056).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    standing_approvals: Vec<StandingApproval>,
    /// Changes that applied and weaken how the work is judged, each with its
    /// reason (ADR 0106); status, delivery and the report name them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    weakenings: Vec<crate::weakening::Weakening>,
    /// Acceptance criteria delivery waits for (ADR 0058).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    criteria: Vec<Criterion>,
    /// The checkout and branch the run opened in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkout: Option<crate::worktree::Checkout>,
    /// When a session should hand the run to a fresh one.
    #[serde(
        default,
        skip_serializing_if = "crate::relay::HandoffPolicy::is_default"
    )]
    handoff: crate::relay::HandoffPolicy,
    /// The root policy's `[graph]` table when the run opened (ADR 0077).
    #[serde(default, skip_serializing_if = "crate::graph::GraphPolicy::is_default")]
    graph_policy: crate::graph::GraphPolicy,
    /// The root policy's `[latency]` table: tier thresholds and pins (ADR 0102).
    #[serde(
        default,
        skip_serializing_if = "crate::latency::LatencyPolicy::is_default"
    )]
    latency: crate::latency::LatencyPolicy,
    /// The root policy's `[reduce]` table (ADR 0102).
    #[serde(
        default,
        skip_serializing_if = "crate::reduce::ReducePolicy::is_default"
    )]
    reduce: crate::reduce::ReducePolicy,
    /// The run's codelet graph, in creation order (ADR 0077).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    graph: Vec<crate::graph::Node>,
    /// The integration slots held, one per target branch (ADR 0097).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    locks: Vec<crate::lease::Lock>,
    /// The agents that fired an integrate node or took a slot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    integrators: Vec<String>,
    /// Set when the operator cancelled the run (ADR 0103); it stays readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cancelled: Option<hygiene::Cancelled>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
struct Attempt {
    id: String,
    subject: String,
    binding: Binding,
    source: String,
    runner: Option<String>,
    disposition: AttemptState,
    receipt: Option<Receipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope_at_reservation: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    scope_start_revoked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    execution: Option<Execution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cancellation: Option<control::Cancellation>,
    /// The task revision the attempt was reserved or last kept under.
    #[serde(default, skip_serializing_if = "is_zero")]
    task_revision: u32,
    /// The kept input a replay runs against. A replay is evidence about
    /// that input only, never about the subject.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input: Option<String>,
    /// Recorded with the approved runner. Older approvals only had containers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    isolation: Option<crate::isolation::Isolation>,
    /// The standing approval that approved this attempt, when no
    /// confirmation was asked for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    standing_approval: Option<String>,
    /// Approved for a container runner without a confirmation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    automatic: bool,
    /// The repository environment the runner image was built from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    environment: Option<AttemptEnvironment>,
    /// Run on a deliberately broken variant to test the check, never as
    /// evidence about the change.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    probe: bool,
    /// The cases or files this run was narrowed to, recorded as a fact: a
    /// narrowed receipt never satisfies a criterion (ADR 0092).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    selection: Vec<String>,
}

impl Attempt {
    /// The limits declared for this attempt: its environment's, else the
    /// verifier's.
    fn declared_resources(&self) -> Option<crate::isolation::Resources> {
        self.environment
            .as_ref()
            .and_then(|environment| environment.resources)
            .or(self.binding.resources)
    }

    fn isolation(&self) -> Option<crate::isolation::Isolation> {
        self.isolation.or(self
            .runner
            .is_some()
            .then_some(crate::isolation::Isolation::Container))
    }
}

fn is_zero_ms(value: &u64) -> bool {
    *value == 0
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
struct Execution {
    /// Backend-assigned execution identifier. Older stores recorded it as `container_id`.
    #[serde(alias = "container_id")]
    execution_id: String,
    /// The staged tree's directory; absent for a container adopted without one on record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshot: Option<PathBuf>,
    deadline_exceeded: bool,
    /// The runner killed the process as hung, not as out of time (ADR 0092).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    hung: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    supervisor_pid: Option<u32>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[derive(Debug)]
enum AttemptState {
    Reserved,
    Approved,
    Running,
    Finished,
    Retired,
    OutcomeUnknown,
}

impl AttemptState {
    fn settled(&self) -> bool {
        matches!(self, Self::Finished | Self::Retired)
    }
}

pub fn respond(
    context: RunContext<'_>,
    bytes: &[u8],
    executor: Option<Executor<'_>>,
) -> Result<Response> {
    crate::strict_json::validate(bytes)?;
    dispatch(context, serde_json::from_slice(bytes)?, executor, false)
}

/// Pause a run. Agents may pause; only the local operator continues the pause.
pub fn pause(
    context: RunContext<'_>,
    run_id: String,
    request_id: String,
    reason: Option<String>,
) -> Result<Response> {
    let request = Request::Pause {
        schema_version: 1,
        run_id,
        request_id,
        reason,
    };
    dispatch(context, request, None, false)
}

/// Cancel an attempt, requesting a stop from its runner when it has launched.
pub fn cancel(
    context: RunContext<'_>,
    run_id: String,
    attempt_id: String,
    request_id: String,
    executor: Option<Executor<'_>>,
) -> Result<Response> {
    let request = Request::Cancel {
        schema_version: 1,
        run_id,
        request_id,
        attempt_id,
    };
    dispatch(context, request, executor, false)
}

fn dispatch(
    context: RunContext<'_>,
    request: Request,
    executor: Option<Executor<'_>>,
    operator_confirmed: bool,
) -> Result<Response> {
    let store = context.store;
    let version = match &request {
        Request::Inspect { schema_version, .. }
        | Request::Submit { schema_version, .. }
        | Request::Launch { schema_version, .. }
        | Request::Reconcile { schema_version, .. }
        | Request::Evaluate { schema_version, .. }
        | Request::PrepareReview { schema_version, .. }
        | Request::RecordReview { schema_version, .. }
        | Request::QualifyReviewer { schema_version, .. }
        | Request::Deliver { schema_version, .. }
        | Request::Integrate { schema_version, .. }
        | Request::Pause { schema_version, .. }
        | Request::Cancel { schema_version, .. }
        | Request::Continue { schema_version, .. } => *schema_version,
    };
    if version != 1 {
        return Ok(refuse(
            Disposition::Unsupported,
            "unsupported coordinator schema version",
        ));
    }
    let payload = serde_json::to_string(&request)?;
    match request {
        Request::Inspect {
            run_id,
            request_id,
            verification_subject,
            delivery_subject,
            ..
        } => inspect(
            context,
            &run_id,
            request_id.as_deref(),
            verification_subject.as_deref(),
            delivery_subject.as_deref(),
        ),
        Request::Submit {
            run_id,
            request_id,
            expected_revision,
            input,
            ..
        } => submit(
            context,
            &request_id,
            &payload,
            run_id.as_deref(),
            expected_revision.as_deref(),
            input,
            operator_confirmed,
        ),
        Request::Launch {
            run_id,
            request_id,
            attempt_id,
            ..
        } => launch(
            context,
            &request_id,
            &payload,
            &run_id,
            &attempt_id,
            executor,
        ),
        Request::Reconcile {
            run_id,
            request_id,
            attempt_id,
            ..
        } => {
            validate_id(&request_id)?;
            validate_id(&attempt_id)?;
            observe_execution(
                store,
                context.clock,
                &run_id,
                &attempt_id,
                executor,
                Some((&request_id, &payload)),
                None,
            )
        }
        Request::Evaluate { .. }
        | Request::PrepareReview { .. }
        | Request::RecordReview { .. }
        | Request::QualifyReviewer { .. } => {
            Ok(reject("evaluation requires local operator confirmation"))
        }
        Request::Deliver { .. } => Ok(reject("delivery requires local operator confirmation")),
        Request::Integrate { .. } => Ok(reject("integration requires the integrate command")),
        Request::Continue { .. } => Ok(reject("a continuation requires the continue command")),
        Request::Pause {
            run_id,
            request_id,
            reason,
            ..
        } => control::pause(context, &request_id, &payload, &run_id, reason),
        Request::Cancel {
            run_id,
            request_id,
            attempt_id,
            ..
        } => control::cancel(
            context,
            &request_id,
            &payload,
            &run_id,
            &attempt_id,
            executor,
        ),
    }
}

/// What the operator is asked to approve.
pub struct ApprovalTarget<'a> {
    pub run_id: &'a str,
    pub attempt_id: &'a str,
    /// Also approve this many later attempts of the same verifier, with
    /// the identifier the approval is recorded under.
    pub standing: Option<(u32, String)>,
}

pub fn approve(
    store: &dyn RunStore,
    clock: &dyn Clock,
    operator: &dyn Operator,
    target: ApprovalTarget<'_>,
    backend: &dyn ExecutionBackend,
    warning: Option<IsolationWarning>,
) -> Result<Response> {
    let ApprovalTarget {
        run_id,
        attempt_id,
        standing,
    } = target;
    operator.require_available()?;
    let conn = store.read()?;
    let run = load_run(conn.as_ref(), run_id)?.ok_or("unknown run")?;
    let attempt = run
        .attempts
        .iter()
        .find(|attempt| attempt.id == attempt_id)
        .ok_or("unknown attempt")?;
    if attempt.disposition != AttemptState::Reserved {
        return Err("attempt is not awaiting approval".into());
    }
    if task::held(&run, attempt) {
        return Err(
            "attempt belongs to an earlier task revision; decide whether it still runs".into(),
        );
    }
    let approved_runner = backend.identity();
    let isolation = backend.isolation();
    let question = match isolation {
        crate::isolation::Isolation::Container => "Approve one container execution?",
        crate::isolation::Isolation::Process => "Approve one host process execution?",
    };
    let mut presentation = format!(
        "{question}\nRepository: {:?}\nPolicy tree: {}\nRun paths: {:?}\nSubject: {}\nVerifier: {}\nSource: {:?}\nCriterion: {:?}\nCommand: {:?}\nRunner: {}\nIsolation: {}",
        run.repository,
        run.policy_tree,
        run.scope,
        attempt.subject,
        attempt.binding.id,
        attempt.source,
        attempt.binding.criterion,
        attempt.binding.argv,
        approved_runner,
        isolation.as_str()
    );
    let limits = attempt.binding.resources.unwrap_or_default().limits();
    match isolation {
        crate::isolation::Isolation::Container => {
            write!(presentation, "\nLimits: {}", limits.describe())?;
        }
        crate::isolation::Isolation::Process => write!(
            presentation,
            "\nLimits: {} MiB of memory, {} processes, the deadline in CPU time and no network, each applied only where the platform can; the receipt records which were enforced",
            limits.memory_mib, limits.processes
        )?,
    }
    if isolation < crate::isolation::Isolation::Container {
        write!(
            presentation,
            "\nWarning: the command runs as a host process; container isolation is recommended"
        )?;
        if let Some(path) = backend.search_path() {
            write!(
                presentation,
                "\nPATH: {path}; a program installed elsewhere is not found (exit 127)"
            )?;
        }
    }
    let required = run.verification.unwrap_or_default().isolation;
    if let Some(shortfall) = crate::isolation::shortfall(required, Some(isolation)) {
        write!(
            presentation,
            "\nThe root policy requires {} isolation; this receipt will not satisfy delivery",
            shortfall.required.as_str()
        )?;
    }
    if let Some(input) = &attempt.input {
        write!(presentation, "\nInput: {input} at $HAYDN_INPUT")?;
    }
    if let Some((uses, _)) = &standing {
        if let Some(reason) = standing::refusal(&run, attempt, isolation, *uses) {
            return Err(reason.into());
        }
        write!(
            presentation,
            "\nStanding approval: also run this verifier, on this runner, for up to {uses} later candidates of this run without asking again. It ends if the verifier, policy, run paths or task change, and `haydn revoke-standing` withdraws it"
        )?;
    }
    if !operator.confirm(&presentation, "approve")? {
        return Ok(refuse(Disposition::Declined, "approval declined"));
    }
    drop(conn);
    let tx = store.begin()?;
    let mut current = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    if current.revision != run.revision {
        return Ok(refuse(Disposition::Stale, "run changed before approval"));
    }
    let attempt = current
        .attempts
        .iter_mut()
        .find(|attempt| attempt.id == attempt_id)
        .ok_or("unknown attempt")?;
    attempt.runner = Some(approved_runner.clone());
    attempt.isolation = Some(isolation);
    attempt.disposition = AttemptState::Approved;
    if let Some((uses, id)) = standing {
        standing::grant(&mut current, id, attempt_id, &approved_runner, uses)?;
    }
    record_run(tx.as_ref(), clock, &mut current, "approved")?;
    tx.commit()?;
    Ok(Response::from(Disposition::Approved(Approval {
        decision: AttemptDecision {
            run_id: run_id.to_owned(),
            attempt_id: attempt_id.to_owned(),
            decided_revision: current.revision.to_string(),
        },
        runner: approved_runner,
        isolation,
        warning,
    })))
}

/// The repository a recorded run belongs to.
pub fn run_repository(store: &dyn RunStore, run_id: &str) -> Result<PathBuf> {
    let missing = || format!("run {run_id} is not recorded in this store");
    if !store.exists() {
        return Err(missing().into());
    }
    let records = store.read()?;
    Ok(load_run(records.as_ref(), run_id)?
        .ok_or_else(missing)?
        .repository)
}

pub fn control_checkpoint(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: String,
    hold_id: String,
    revision: String,
    request_id: String,
    control: Control,
) -> Result<Response> {
    operator.require_available()?;
    let conn = context.store.read()?;
    let run = load_run(conn.as_ref(), &run_id)?.ok_or("unknown run")?;
    let hold = run
        .checkpoints
        .iter()
        .find(|hold| hold.id == hold_id)
        .ok_or("unknown checkpoint")?;
    let presentation = format!(
        "Repository: {:?}\nRun: {}\nCheckpoint: {}\nTransition: {:?}\nVerifier: {:?}\nReason: {:?}\nControl: {}",
        run.repository,
        run.id,
        hold.id,
        hold.transition,
        hold.verifier,
        hold.reason,
        serde_json::to_string(&control)?
    );
    if !operator.confirm(&presentation, "confirm")? {
        return Ok(refuse(Disposition::Declined, "checkpoint control declined"));
    }
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id),
        request_id,
        expected_revision: Some(revision),
        input: Input::ControlCheckpoint { hold_id, control },
    };
    dispatch(context, request, None, true)
}

fn inspect(
    context: RunContext<'_>,
    run_id: &str,
    request_id: Option<&str>,
    verification_subject: Option<&str>,
    delivery_subject: Option<&str>,
) -> Result<Response> {
    let store = context.store;
    if [request_id, verification_subject, delivery_subject]
        .into_iter()
        .flatten()
        .count()
        > 1
    {
        return Ok(refuse(
            Disposition::Conflict,
            "choose one inspection target",
        ));
    }
    if !store.exists() {
        return Ok(refuse(Disposition::Pending, "run store does not exist"));
    }
    let conn = store.read()?;
    let Some(run) = load_run(conn.as_ref(), run_id)? else {
        return Ok(refuse(Disposition::Pending, "run does not exist"));
    };
    if let Some(subject) = verification_subject {
        return inspect_verification(context.repositories, &run, subject);
    }
    if let Some(subject) = delivery_subject {
        return Ok(delivery::delivery_evidence_held(
            conn.as_ref(),
            context.repositories,
            context.clock,
            &run,
            subject,
        )?
        .preview(&run));
    }
    if let Some(request_id) = request_id {
        validate_id(request_id)?;
        if let Some((payload, result)) = conn.request(request_id)? {
            let decision: Response = serde_json::from_str(&result)?;
            let request = serde_json::from_str::<Request>(&payload)?;
            if request_run(&request, &decision) == Some(run_id) {
                return Ok(Disposition::Recorded {
                    run_id: run_id.to_owned(),
                    request_id: request_id.to_owned(),
                    decision: Box::new(decision),
                }
                .into());
            }
        }
        return Ok(refuse(
            Disposition::Pending,
            "request is not recorded for this run",
        ));
    }
    let next = next_step(&run);
    Ok(Disposition::Inspected(Box::new(Inspection {
        run_id: run.id,
        revision: run.revision.to_string(),
        next,
        repository: run.repository,
        baseline: run.baseline,
        policy_tree: run.policy_tree,
        scope: run.scope,
        verifications: run.bindings,
        diagnostics: run.diagnostics,
        scope_revisions: run.scope_revisions,
        policy_sources: run.policy_sources,
        command_sources: run.command_sources,
        attempts: run.attempts,
        checkpoints: run.checkpoints,
        evaluations: run.evaluations,
        delivery_policy: run.delivery_policy,
        deliveries: run.deliveries,
        task_revisions: run.task_revisions,
        decisions: run.decisions,
        policy_revisions: run.policy_revisions,
        workflow: run.workflow,
        policy_conflicts: run.policy_conflicts,
    }))
    .into())
}

fn inspect_verification(
    repositories: &dyn RepositoryProvider,
    run: &Run,
    subject: &str,
) -> Result<Response> {
    let repository = repository_for_run(repositories, run)?;
    let subject = repository.tree(subject)?;
    let outside = scope_exclusions(repository.as_ref(), run, &subject, &run.scope)?;
    if !outside.is_empty() {
        return Ok(Disposition::VerificationOutsideScope {
            subject,
            run_id: run.id.clone(),
            revision: run.revision.to_string(),
            paths: outside,
            checks: Vec::new(),
        }
        .into());
    }
    let policy_files = repository.tracked_files(&run.policy_tree)?;
    let changes = repository.changes(&run.policy_tree, &subject)?;
    let checks: Vec<Check> = run
        .bindings
        .iter()
        .filter(|binding| binding.stage == "verify")
        .map(|binding| -> Result<Check> {
            let attempt = approved_attempt(run, &subject, binding);
            let (result, inputs) =
                match regeneration_check(repository.as_ref(), binding, attempt, &subject)? {
                    Some(check) => (check.status.as_str(), Vec::new()),
                    None => verification_disposition(binding, attempt, &changes, &policy_files),
                };
            let case_handoff = if attempt.is_none() && !binding.fresh_execution {
                reuse_scoped_cases(
                    run,
                    binding,
                    &|attempt| repository.changes(&attempt.subject, &subject),
                    &changes,
                    &policy_files,
                )
            } else {
                Vec::new()
            };
            Ok(Check {
                verifier: binding.id.clone(),
                criterion: binding.criterion.clone(),
                disposition: result.to_owned(),
                attempt_id: attempt.map(|attempt| attempt.id.clone()),
                receipt: attempt.and_then(|attempt| attempt.receipt.clone()),
                affected_verifier_inputs: inputs.into_iter().map(str::to_owned).collect(),
                case_handoff,
            })
        })
        .collect::<Result<_>>()?;
    let evaluation = run
        .evaluations
        .iter()
        .rev()
        .find(|evaluation| evaluation.subject == subject)
        .cloned();
    Ok(Disposition::VerificationInspected(Box::new(Verification {
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        policy_tree: run.policy_tree.clone(),
        subject,
        checks,
        diagnostics: run.diagnostics.clone(),
        evaluation,
    }))
    .into())
}

fn reuse_scoped_cases(
    run: &Run,
    binding: &Binding,
    difference: &dyn Fn(&Attempt) -> Result<Vec<Change>>,
    changes: &[Change],
    policy_files: &[String],
) -> Vec<CaseHandoff> {
    let Some(report) = binding
        .case_report
        .as_ref()
        .filter(|report| !report.case_inputs.is_empty())
    else {
        return Vec::new();
    };
    if verifier_input_status(&report.verifier_inputs, changes, policy_files).0 != CASES_PASSED {
        return Vec::new();
    }
    let mut pending = report.case_inputs.clone();
    let mut results = Vec::new();
    for attempt in run.attempts.iter().rev().filter(|attempt| {
        attempt.binding == *binding
            && attempt.source == ".haydn.toml"
            && attempt.disposition == AttemptState::Finished
            && attempt.input.is_none()
    }) {
        if pending.is_empty() {
            break;
        }
        let Ok(difference) = difference(attempt) else {
            continue;
        };
        if touches_inputs(&difference, &report.verifier_inputs) {
            continue;
        }
        pending.retain(|name, paths| {
            if touches_inputs(&difference, paths) {
                return true;
            }
            let passed = attempt
                .receipt
                .as_ref()
                .is_some_and(|receipt| receipt.case_passed(name));
            results.push(CaseHandoff {
                case: name.clone(),
                disposition: if passed {
                    CaseDisposition::Reused {
                        attempt_id: attempt.id.clone(),
                        source_subject: attempt.subject.clone(),
                        runner: attempt.runner.clone(),
                        inputs: paths.clone(),
                    }
                } else {
                    CaseDisposition::CurrentReceiptRequired
                },
            });
            false
        });
    }
    results.extend(pending.into_keys().map(|case| CaseHandoff {
        case,
        disposition: CaseDisposition::CurrentReceiptRequired,
    }));
    results
}

fn touches_inputs(changes: &[Change], inputs: &[String]) -> bool {
    changes.iter().any(|change| {
        inputs
            .iter()
            .any(|input| Path::new(&change.path).starts_with(input))
    })
}

/// Report the budgets, charges and deadlines of one run.
pub fn budget_report(context: RunContext<'_>, run_id: &str) -> Result<BudgetReport> {
    let store = context.store;
    if !store.exists() {
        return Err("run store does not exist".into());
    }
    let records = store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?;
    Ok(run
        .limits
        .report(&run.id, run.revision, &run.attempts, context.clock))
}

/// Report the design experiments of one run and how their arms compare.
pub fn experiment_report(context: RunContext<'_>, run_id: &str) -> Result<ExperimentReport> {
    let store = context.store;
    if !store.exists() {
        return Err("run store does not exist".into());
    }
    let records = store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?;
    Ok(experiments::report(&run, context.clock))
}

/// What an independent judge reads for one arena: the arms by neutral label.
pub fn arena_packet(
    context: RunContext<'_>,
    run_id: &str,
    experiment_id: &str,
) -> Result<ArenaPacket> {
    let store = context.store;
    if !store.exists() {
        return Err("run store does not exist".into());
    }
    let records = store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?;
    experiments::packet(&run, experiment_id)
}

/// Report every finding of one run's observed reviews and its disposition.
pub fn finding_report(context: RunContext<'_>, run_id: &str) -> Result<FindingReport> {
    let store = context.store;
    if !store.exists() {
        return Err("run store does not exist".into());
    }
    let records = store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?;
    Ok(findings::report(&run))
}

/// Report a run's restriction proposals, whether the operator adopted
/// them, and the proposals of other runs of the same repository.
pub fn restriction_report(context: RunContext<'_>, run_id: &str) -> Result<RestrictionReport> {
    let store = context.store;
    if !store.exists() {
        return Err("run store does not exist".into());
    }
    let records = store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?;
    restrictions::report(records.as_ref(), run)
}

pub fn handoff(
    context: RunContext<'_>,
    repository: &Path,
    run_id: &str,
    subject: &str,
) -> Result<Response> {
    let store = context.store;
    if !store.exists() {
        return Ok(refuse(Disposition::Pending, "run store does not exist"));
    }
    let conn = store.read()?;
    let Some(run) = load_run(conn.as_ref(), run_id)? else {
        return Ok(refuse(Disposition::Pending, "run does not exist"));
    };
    let repository = context.repositories.open(repository)?;
    if repository.root() != run.repository {
        return Ok(refuse(
            Disposition::Conflict,
            "selected run belongs to a different repository",
        ));
    }
    let subject = repository.tree(subject)?;
    let mut verification = inspect_verification(context.repositories, &run, &subject)?;
    // The handoff is read by whoever takes the run over: no secret leaves
    // in it, whatever older receipts or checkpoint reasons recorded.
    let checks = match &mut verification.disposition {
        Disposition::VerificationInspected(inspected) => &mut inspected.checks,
        Disposition::VerificationOutsideScope { checks, .. } => checks,
        _ => &mut Vec::new(),
    };
    for receipt in checks.iter_mut().filter_map(|check| check.receipt.as_mut()) {
        receipt.redact();
    }
    let delivery = delivery::delivery_evidence_held(
        conn.as_ref(),
        context.repositories,
        context.clock,
        &run,
        &subject,
    )?
    .preview(&run);
    let pending_attempts = run
        .attempts
        .iter()
        .filter(|attempt| !attempt.disposition.settled())
        .map(|attempt| PendingAttempt {
            attempt_id: attempt.id.clone(),
            subject: attempt.subject.clone(),
            disposition: attempt.disposition,
        })
        .collect();
    let mut checkpoints = run.checkpoints;
    for reason in checkpoints
        .iter_mut()
        .filter_map(|point| point.reason.as_mut())
    {
        *reason = crate::redact::redact(reason).0;
    }
    Ok(Response::from(Disposition::HandoffInspected(Box::new(
        Handoff {
            revision: run.revision.to_string(),
            scope_revision: run.scope_revisions.last().cloned(),
            run_id: run.id,
            repository: run.repository,
            subject,
            baseline: run.baseline,
            policy_tree: run.policy_tree,
            scope: run.scope,
            verification,
            delivery,
            pending_attempts,
            checkpoints,
        },
    ))))
}

fn submit(
    context: RunContext<'_>,
    request_id: &str,
    payload: &str,
    run_id: Option<&str>,
    expected_revision: Option<&str>,
    input: Input,
    operator_confirmed: bool,
) -> Result<Response> {
    let store = context.store;
    validate_id(request_id)?;
    if matches!(input, Input::ReviseScope { .. }) && !operator_confirmed {
        return Ok(reject(
            "scope revision requires local operator confirmation",
        ));
    }
    if matches!(input, Input::RevisePolicy { .. }) && !operator_confirmed {
        return Ok(reject(
            "policy revision requires local operator confirmation",
        ));
    }
    if matches!(input, Input::ReviseTask { .. }) && !operator_confirmed {
        return Ok(reject("task revision requires local operator confirmation"));
    }
    if matches!(input, Input::Decide { .. }) && !operator_confirmed {
        return Ok(reject("a decision requires local operator confirmation"));
    }
    if matches!(input, Input::ControlCheckpoint { .. }) && !operator_confirmed {
        return Ok(reject(
            "checkpoint control requires local operator confirmation",
        ));
    }
    if matches!(input, Input::ApproveExternal { .. }) && !operator_confirmed {
        return Ok(reject(
            "approving an outward write requires local operator confirmation",
        ));
    }
    if matches!(input, Input::RejectExternal { .. }) && !operator_confirmed {
        return Ok(reject(
            "rejecting an outward write requires local operator confirmation",
        ));
    }
    if matches!(input, Input::RecordBabysit { .. }) && !operator_confirmed {
        return Ok(reject(
            "reruns and claims are recorded only by `haydn change rerun` and `haydn change claim`",
        ));
    }
    if matches!(input, Input::ObserveApprovals { .. }) && !operator_confirmed {
        return Ok(reject(
            "provider approvals come only from the provider, through `haydn external approvals`",
        ));
    }
    if let Input::DisposeFinding { disposition, .. } = &input
        && disposition.needs_operator()
        && !operator_confirmed
    {
        return Ok(reject(
            "refuting or deferring a finding requires local operator confirmation",
        ));
    }
    if let Input::DraftExternal {
        target_ref, body, ..
    } = &input
    {
        let repository = match run_id {
            Some(id) => load_run(context.store.read()?.as_ref(), id)?
                .map_or_else(|| PathBuf::from("."), |run| run.repository),
            None => PathBuf::from("."),
        };
        if let Some(refusal) = external::secret_refusal(context.edge, &repository, target_ref, body)
        {
            // Refused before the request log, which would keep the secret.
            return Ok(reject(refusal));
        }
    }
    if matches!(input, Input::WaiveRule { .. }) && !operator_confirmed {
        return Ok(reject(
            "waiving a rule's escalation requires local operator confirmation",
        ));
    }
    if matches!(input, Input::WaiveDebt { .. }) && !operator_confirmed {
        return Ok(reject(
            "waiving a touched unit's improvement requires local operator confirmation",
        ));
    }
    if matches!(input, Input::Quarantine { .. }) && !operator_confirmed {
        return Ok(reject(
            "quarantining a case requires local operator confirmation",
        ));
    }
    if matches!(input, Input::SettleCriterion { .. }) && !operator_confirmed {
        return Ok(reject(
            "attesting or dropping a criterion requires local operator confirmation",
        ));
    }
    let tx = store.begin()?;
    if let Some(result) = replay(tx.as_ref(), request_id, payload)? {
        return Ok(result);
    }
    let result = match input {
        Input::Open {
            repository,
            baseline,
            policy_ref,
            scope,
            instruction_files,
            budgets,
            deadlines,
            existing_work,
            work_kind: kind,
            description,
            playbooks,
        } => {
            if run_id.is_some() || expected_revision.is_some() {
                return Ok(refuse(
                    Disposition::Conflict,
                    "opening a run takes no existing run or revision",
                ));
            }
            if let (Some(text), None) = (&description, &kind) {
                return Ok(reject(crate::kinds::kind_required(text)));
            }
            if kind == Some(crate::kinds::WorkKind::Oneliner) && description.is_none() {
                return Ok(reject(
                    "a oneliner says what it changes; run `haydn start --kind oneliner \"what it changes\"`",
                ));
            }
            if let Some(text) = &description
                && let Err(why) = crate::kinds::description(text)
            {
                return Ok(reject(why));
            }
            if let Some(why) = playbooks
                .iter()
                .find_map(|playbook| playbook.validate().err())
            {
                return Ok(reject(why));
            }
            let repo = context.repositories.open(&repository)?;
            let baseline = repo.tree(&baseline)?;
            let policy_tree = repo.tree(&policy_ref)?;
            let existing_work = existing_work
                .map(|work| repo.tree(&work))
                .transpose()?
                .filter(|work| *work != baseline);
            let discovery =
                policy_on_tree(repo.as_ref(), &policy_tree, &scope, &instruction_files)?;
            let limits = match RunLimits::open(context.clock, discovery.budgets, budgets, deadlines)
            {
                Ok(limits) => limits,
                Err(error) => {
                    let result = reject(error.to_string());
                    record_request(tx.as_ref(), request_id, payload, &result)?;
                    tx.commit()?;
                    return Ok(result);
                }
            };
            let mut run = Run {
                id: context.ids.new_id(),
                revision: 0,
                repository: discovery.repository,
                baseline,
                policy_tree: discovery.policy_tree,
                scope,
                instruction_files,
                scope_revisions: Vec::new(),
                bindings: discovery.verifications,
                policy_sources: discovery.policy_sources,
                command_sources: discovery.command_sources,
                diagnostics: discovery.diagnostics,
                attempts: Vec::new(),
                checkpoints: Vec::new(),
                supervision_handoff: None,
                evaluations: Vec::new(),
                interrogations: Vec::new(),
                delivery_policy: discovery.delivery,
                deliveries: Vec::new(),
                limits,
                lease: None,
                experiments: Vec::new(),
                arenas: Vec::new(),
                task_revisions: Vec::new(),
                decisions: Vec::new(),
                existing_work,
                finding_dispositions: Vec::new(),
                scope_reconciliations: Vec::new(),
                policy_revisions: Vec::new(),
                workflow: discovery.workflow,
                policy_conflicts: discovery.conflicts,
                assignments: Vec::new(),
                performance: Vec::new(),
                restriction_proposals: Vec::new(),
                kept_inputs: Vec::new(),
                retention: discovery.retention,
                report_bars: discovery.report_bars,
                quality: discovery.quality,
                bundles: Vec::new(),
                kind,
                description,
                work_kind_limits: discovery.work_kind_limits,
                rules: discovery.rules,
                rule_proposals: Vec::new(),
                rule_waivers: Vec::new(),
                as_of_ms: std::cell::Cell::new(None),
                design: discovery.design,
                report_gates: Vec::new(),
                lever_gates: Vec::new(),
                playbooks,
                report_waivers: Vec::new(),
                quarantine: Vec::new(),
                qualifications: Vec::new(),
                reviewer_qualifications: Vec::new(),
                verification: discovery.verification,
                gates: discovery.gates,
                hooks: discovery.hooks,
                external_drafts: Vec::new(),
                provider_approvals: Vec::new(),
                babysit: babysit::Babysit::default(),
                publication: None,
                standing_approvals: Vec::new(),
                weakenings: Vec::new(),
                criteria: Vec::new(),
                checkout: repo.checkout().ok().flatten(),
                handoff: discovery.handoff,
                graph_policy: discovery.graph,
                latency: discovery.latency,
                reduce: discovery.reduce,
                graph: Vec::new(),
                locks: Vec::new(),
                integrators: Vec::new(),
                cancelled: None,
            };
            record_run(tx.as_ref(), context.clock, &mut run, "opened")?;
            enforcement::file_opened(tx.as_ref(), &run, repo.root(), context.clock.now_ms())?;
            Disposition::Accepted {
                run_id: run.id,
                decided_revision: run.revision.to_string(),
            }
            .into()
        }
        input => {
            let Some(run_id) = run_id else {
                return Ok(refuse(Disposition::Conflict, "transition requires a run"));
            };
            let Some(mut run) = load_run(tx.as_ref(), run_id)? else {
                return Ok(refuse(Disposition::Pending, "run does not exist"));
            };
            if let Input::ReportUsage {
                unit,
                amount,
                attempt_id,
            } = input
            {
                limits::report_usage(
                    context.clock,
                    tx.as_ref(),
                    &mut run,
                    request_id,
                    unit,
                    amount,
                    attempt_id,
                )?
            } else if let Input::Decide {
                decision_id,
                digest,
                option,
            } = input
            {
                // The digest, not the run revision, binds the answer to what was presented.
                task::settle(
                    context.ids,
                    tx.as_ref(),
                    context.clock,
                    &mut run,
                    request_id,
                    &decision_id,
                    &digest,
                    option,
                )?
            } else if let Input::ApproveExternal {
                draft_id,
                body_digest,
            } = input
            {
                // The digest, not the run revision, binds the approval to the body.
                external::approve(
                    context.clock,
                    tx.as_ref(),
                    &mut run,
                    &draft_id,
                    &body_digest,
                )?
            } else if let Input::RejectExternal {
                draft_id,
                body_digest,
            } = input
            {
                external::reject_draft(
                    context.clock,
                    tx.as_ref(),
                    &mut run,
                    &draft_id,
                    &body_digest,
                )?
            } else if let Input::RecordPublished {
                draft_id,
                body_digest,
                url,
            } = input
            {
                // Publication happens outside the run, so it needs no revision.
                external::record_published(
                    context.clock,
                    tx.as_ref(),
                    &mut run,
                    &draft_id,
                    &body_digest,
                    url,
                )?
            } else if let Input::RecordBabysit { record } = input {
                babysit_run::record(context, tx.as_ref(), &mut run, record)?
            } else if let Input::ObserveApprovals { review } = input {
                // The provider's head, not the run revision, binds the review.
                approvals::record(context, tx.as_ref(), &mut run, review)?
            } else if expected_revision != Some(run.revision.to_string().as_str()) {
                refuse(
                    Disposition::Stale,
                    "transition requires the current run revision",
                )
            } else {
                match input {
                    Input::ArmCheckpoint {
                        transition,
                        verifier,
                        reason,
                    } => {
                        if let Some(verifier) = &verifier {
                            validate_id(verifier)?;
                        }
                        if transition == Transition::Pause {
                            return Ok(reject("pause the run with the pause operation"));
                        }
                        if verifier.is_some() && !transition.is_verifier_launch() {
                            return Ok(reject(
                                "only a verifier launch checkpoint selects a verifier",
                            ));
                        }
                        if reason.as_ref().is_some_and(|reason| {
                            reason.trim().is_empty() || reason.chars().count() > 500
                        }) {
                            return Err("checkpoint reason must contain 1 to 500 characters".into());
                        }
                        let checkpoint =
                            Checkpoint::armed(context.ids.new_id(), transition, verifier, reason);
                        let claimed: Vec<_> = run
                            .attempts
                            .iter()
                            .filter(|attempt| {
                                checkpoint.matches(&attempt.binding.id)
                                    && matches!(
                                        attempt.disposition,
                                        AttemptState::Running | AttemptState::OutcomeUnknown
                                    )
                            })
                            .map(|attempt| attempt.id.clone())
                            .collect();
                        let id = checkpoint.id.clone();
                        run.checkpoints.push(checkpoint);
                        record_run(tx.as_ref(), context.clock, &mut run, "checkpoint_armed")?;
                        Disposition::Armed {
                            run_id: run.id,
                            checkpoint_id: id,
                            decided_revision: run.revision.to_string(),
                            claimed_attempt_ids: claimed,
                        }
                        .into()
                    }
                    Input::ControlCheckpoint { hold_id, control } => {
                        change_checkpoint(tx.as_ref(), context.clock, &mut run, &hold_id, control)?
                    }
                    Input::ReviseScope { scope, reason } => apply_scope_change(
                        context.repositories,
                        tx.as_ref(),
                        context.clock,
                        &mut run,
                        request_id,
                        scope,
                        reason,
                    )?,
                    Input::RevisePolicy {
                        policy_tree,
                        reason,
                    } => apply_policy_change(
                        context.repositories,
                        tx.as_ref(),
                        context.clock,
                        &mut run,
                        request_id,
                        policy_tree,
                        reason,
                    )?,
                    Input::ReviseTask {
                        outcome,
                        criteria,
                        reason,
                    } => task::apply_task_revision(
                        context.ids,
                        tx.as_ref(),
                        context.clock,
                        &mut run,
                        request_id,
                        outcome,
                        criteria,
                        reason,
                    )?,
                    selection @ (Input::Reserve { .. } | Input::Propose { .. }) => {
                        match control::admission_hold(&run) {
                            Some(held) => held,
                            None => reserve(context, tx.as_ref(), &mut run, selection)?,
                        }
                    }
                    experiment @ (Input::OpenExperiment { .. }
                    | Input::AdmitExperimentAttempt { .. }
                    | Input::RecordExperimentAttempt { .. }
                    | Input::ReconcileExperimentEffect { .. }
                    | Input::ConcludeExperiment { .. }
                    | Input::OpenArena { .. }
                    | Input::AddArenaCriterion { .. }
                    | Input::ReportArenaArm { .. }
                    | Input::RecordArenaJudgment { .. }
                    | Input::RecordArenaPairwise { .. }
                    | Input::DecideArena { .. }) => {
                        experiments::submit(context, tx.as_ref(), &mut run, experiment)?
                    }
                    Input::Open { .. }
                    | Input::Decide { .. }
                    | Input::ReportUsage { .. }
                    | Input::ApproveExternal { .. }
                    | Input::RejectExternal { .. }
                    | Input::RecordPublished { .. }
                    | Input::RecordBabysit { .. }
                    | Input::ObserveApprovals { .. } => {
                        unreachable!()
                    }
                    Input::CompareReport { verifier, subject } => {
                        report_gate::compare(context, tx.as_ref(), &mut run, &verifier, &subject)?
                    }
                    Input::UsePlaybook { playbook } => {
                        playbook::record(context, tx.as_ref(), &mut run, playbook)?
                    }
                    Input::RecordLever { verifier, subject } => {
                        lever_gate::record(context, tx.as_ref(), &mut run, &verifier, &subject)?
                    }
                    Input::Qualify {
                        verifier,
                        subject,
                        faulted,
                        patch_digest,
                        fault_from,
                        case,
                    } => report_gate::qualify(
                        context,
                        tx.as_ref(),
                        &mut run,
                        &verifier,
                        &subject,
                        &faulted,
                        &patch_digest,
                        fault_from,
                        case,
                    )?,
                    Input::Quarantine {
                        verifier,
                        case,
                        reason,
                    } => honest_gate::quarantine(
                        context,
                        tx.as_ref(),
                        &mut run,
                        &verifier,
                        &case,
                        reason,
                    )?,
                    Input::WaiveDebt {
                        verifier,
                        debt,
                        reason,
                        expires_ms,
                    } => report_gate::waive(
                        context,
                        tx.as_ref(),
                        &mut run,
                        &verifier,
                        &debt,
                        reason,
                        expires_ms,
                    )?,
                    Input::WaiveRule {
                        rule,
                        reason,
                        expires_ms,
                    } => rules::waive(context, tx.as_ref(), &mut run, &rule, reason, expires_ms)?,
                    Input::ProposeRule { text, level, check } => {
                        rules::propose(context, tx.as_ref(), &mut run, text, level, check)?
                    }
                    Input::AddCriterion {
                        criterion_id,
                        statement,
                        proof,
                        existing_behavior,
                        ruling,
                    } => criteria::add(
                        context,
                        tx.as_ref(),
                        &mut run,
                        criterion_id,
                        criteria::Draft {
                            statement,
                            proof,
                            existing_behavior,
                            ruling,
                        },
                    )?,
                    Input::BindCriterion {
                        criterion_id,
                        verifier,
                    } => {
                        properties::bind(context, tx.as_ref(), &mut run, &criterion_id, &verifier)?
                    }
                    Input::SettleCriterion {
                        criterion_id,
                        settlement,
                    } => {
                        criteria::settle(context, tx.as_ref(), &mut run, &criterion_id, settlement)?
                    }
                    Input::ReconcileScope { subject } => {
                        scope::reconcile_scope(context, tx.as_ref(), &mut run, &subject)?
                    }
                    Input::Assign {
                        target_ref,
                        writes,
                        reads,
                        resources,
                        prerequisites,
                        work_branch,
                        arm,
                    } => assignments::admit(
                        context,
                        tx.as_ref(),
                        &mut run,
                        assignments::Slice {
                            target_ref,
                            writes,
                            reads,
                            resources,
                            prerequisites,
                            work_branch,
                            arm,
                        },
                    )?,
                    Input::GraphAdd { node } => graph::add(context, tx.as_ref(), &mut run, node)?,
                    Input::GraphPrescribe { nodes } => {
                        graph::prescribed(context, tx.as_ref(), &mut run, nodes)?
                    }
                    Input::GraphFire {
                        node,
                        agent,
                        family,
                        ttl_ms,
                        worktree,
                    } => graph::fire(
                        context,
                        tx.as_ref(),
                        &mut run,
                        &node,
                        &agent,
                        family,
                        graph::Grant { ttl_ms, worktree },
                    )?,
                    Input::GraphDone {
                        node,
                        commit,
                        agent,
                    } => graph::done(context, tx.as_ref(), &mut run, &node, commit, agent)?,
                    Input::GraphFail {
                        node,
                        reason,
                        agent,
                    } => graph::fail(context, tx.as_ref(), &mut run, &node, reason, agent)?,
                    Input::GraphReclaim { node } => {
                        graph::reclaim(context, tx.as_ref(), &mut run, node.as_deref())?
                    }
                    Input::SlotTake {
                        target,
                        agent,
                        ttl_ms,
                    } => graph::slot_take(context, tx.as_ref(), &mut run, &target, &agent, ttl_ms)?,
                    Input::SlotRelease { target, agent } => {
                        graph::slot_release(context, tx.as_ref(), &mut run, &target, agent)?
                    }
                    Input::GraphDecide { node, answer } => {
                        graph::decide(context, tx.as_ref(), &mut run, &node, answer)?
                    }
                    Input::GraphRetire {
                        node,
                        reason,
                        agent,
                    } => graph::retire(context, tx.as_ref(), &mut run, &node, reason, agent)?,
                    Input::RetireAssignment {
                        assignment_id,
                        reason,
                    } => assignments::retire(
                        context.clock,
                        tx.as_ref(),
                        &mut run,
                        &assignment_id,
                        reason,
                    )?,
                    Input::ProposeRestriction {
                        proposal,
                        evaluation,
                    } => restrictions::propose(
                        context,
                        tx.as_ref(),
                        &mut run,
                        request_id,
                        *proposal,
                        evaluation,
                    )?,
                    Input::DisposeFinding {
                        finding_id,
                        criterion,
                        disposition,
                    } => findings::dispose(
                        context,
                        tx.as_ref(),
                        &mut run,
                        finding_id,
                        criterion,
                        disposition,
                    )?,
                    Input::DraftExternal {
                        target,
                        target_ref,
                        body,
                        reply,
                    } => external::draft(
                        context,
                        tx.as_ref(),
                        &mut run,
                        target,
                        target_ref,
                        body,
                        reply,
                    )?,
                }
            }
        }
    };
    record_request(tx.as_ref(), request_id, payload, &result)?;
    tx.commit()?;
    Ok(result)
}

fn change_checkpoint(
    tx: &dyn Transaction,
    clock: &dyn Clock,
    run: &mut Run,
    hold_id: &str,
    control: Control,
) -> Result<Response> {
    let Some(hold) = run.checkpoints.iter_mut().find(|hold| hold.id == hold_id) else {
        return Ok(refuse(Disposition::Pending, "checkpoint does not exist"));
    };
    if matches!(control, Control::Withdraw) {
        if hold.state != State::Armed {
            return Ok(refuse(
                Disposition::Conflict,
                "only an armed checkpoint can be withdrawn",
            ));
        }
        hold.state = State::Withdrawn;
        record_run(tx, clock, run, "checkpoint_withdrawn")?;
        return Ok(checkpoint_result(run, Disposition::Withdrawn, hold_id));
    }
    if hold.state != State::Held {
        return Ok(refuse(Disposition::Conflict, "checkpoint is not held"));
    }
    if let Some(step) = &hold.step {
        if matches!(&control, Control::Step { attempt_id } if attempt_id == &step.attempt_id) {
            return Ok(checkpoint_result(run, Disposition::StepExists, hold_id));
        }
        if step.consumed
            && run
                .attempts
                .iter()
                .any(|attempt| attempt.id == step.attempt_id && !attempt.disposition.settled())
        {
            return Ok(refuse(
                Disposition::Pending,
                "settle the consumed step before changing this hold",
            ));
        }
    }
    let (kind, event): (fn(CheckpointDecision) -> Disposition, _) = match control {
        Control::Withdraw => unreachable!(),
        Control::Continue => {
            hold.state = State::Released;
            if let Some(step) = hold.step.as_ref().filter(|step| !step.consumed) {
                let attempt_id = step.attempt_id.clone();
                retire_unused_step(run, &attempt_id)?;
            }
            (Disposition::Continued, "checkpoint_released")
        }
        Control::Step { .. } if !hold.transition.is_verifier_launch() => {
            return Ok(refuse(
                Disposition::Conflict,
                "only a verifier launch hold admits a step",
            ));
        }
        Control::Step { attempt_id } => {
            if hold.step.as_ref().is_some_and(|step| !step.consumed) {
                return Ok(refuse(
                    Disposition::Conflict,
                    "hold already has an unused step allowance",
                ));
            }
            let eligible = run.attempts.iter().any(|attempt| {
                attempt.id == attempt_id
                    && attempt.disposition == AttemptState::Approved
                    && hold.matches(&attempt.binding.id)
            });
            if !eligible {
                return Ok(refuse(
                    Disposition::Pending,
                    "step requires an approved attempt matching this hold",
                ));
            }
            hold.step = Some(Step {
                attempt_id,
                consumed: false,
            });
            (Disposition::StepAllowed, "checkpoint_step_allowed")
        }
    };
    record_run(tx, clock, run, event)?;
    Ok(checkpoint_result(run, kind, hold_id))
}

fn retire_unused_step(run: &mut Run, attempt_id: &str) -> Result<()> {
    let attempt = run
        .attempts
        .iter_mut()
        .find(|attempt| attempt.id == attempt_id)
        .ok_or("step attempt is missing")?;
    if attempt.disposition != AttemptState::Approved {
        return Err("unused step attempt has an unexpected disposition".into());
    }
    attempt.disposition = AttemptState::Retired;
    clear_unused_steps(&mut run.checkpoints, attempt_id);
    Ok(())
}

fn clear_unused_steps(checkpoints: &mut [Checkpoint], attempt_id: &str) {
    for hold in checkpoints {
        if hold
            .step
            .as_ref()
            .is_some_and(|step| step.attempt_id == attempt_id && !step.consumed)
        {
            hold.step = None;
        }
    }
}

fn checkpoint_result(run: &Run, kind: fn(CheckpointDecision) -> Disposition, id: &str) -> Response {
    kind(CheckpointDecision {
        run_id: run.id.clone(),
        checkpoint_id: id.to_owned(),
        decided_revision: run.revision.to_string(),
    })
    .into()
}

fn reserve(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    selection_input: Input,
) -> Result<Response> {
    if run
        .attempts
        .iter()
        .any(|attempt| !attempt.disposition.settled())
    {
        return Ok(refuse(
            Disposition::Pending,
            "settle the existing attempt before reserving another",
        ));
    }
    let requested = match &selection_input {
        Input::Reserve { verifier, .. } => verifier,
        Input::Propose { binding, .. } => &binding.id,
        _ => unreachable!(),
    };
    if run
        .policy_conflicts
        .iter()
        .any(|conflict| &conflict.verifier == requested)
    {
        return Ok(refuse(
            Disposition::Pending,
            "requested verifier is declared by several policy files for this scope; revise the policy or the scope",
        ));
    }
    let repo = repository_for_run(context.repositories, run)?;
    let mut replay = None;
    let mut selection = Vec::new();
    let (binding, subject, source, probe) = match selection_input {
        Input::Reserve {
            verifier,
            subject,
            input,
            probe,
            selection: narrowed,
        } => {
            if let Some(digest) = &input
                && !run
                    .kept_inputs
                    .iter()
                    .any(|kept| kept.verifier == verifier && kept.digest == *digest)
            {
                return Ok(refuse(
                    Disposition::Pending,
                    "a replay needs an input kept for the requested verifier",
                ));
            }
            replay = input;
            let Some(binding) = run.bindings.iter().find(|binding| binding.id == verifier) else {
                if verifiers_outside_scope(repo.as_ref(), &run.policy_tree, &run.scope)?
                    .iter()
                    .any(|binding| binding.id == verifier)
                {
                    return Ok(refuse(
                        Disposition::Pending,
                        "requested verifier is outside the selected run scope",
                    ));
                }
                return Ok(refuse(
                    Disposition::Pending,
                    "requested verifier is unavailable in the selected policy",
                ));
            };
            let mut binding = binding.clone();
            if !narrowed.is_empty() {
                let select = binding
                    .report
                    .as_ref()
                    .map(|report| report.select.clone())
                    .unwrap_or_default();
                let Some(argv) = crate::honest::selected_argv(&binding.argv, &select, &narrowed)
                else {
                    return Ok(refuse(
                        Disposition::Pending,
                        "the verifier declares no way to select cases; add `select = [\"--only\", \"{case}\"]` (its own flag) to its `report` in .haydn.toml",
                    ));
                };
                binding.argv = argv;
                selection = narrowed;
            }
            (binding, subject, ".haydn.toml".to_owned(), probe)
        }
        Input::Propose {
            binding,
            source,
            subject,
            probe,
        } => {
            if run
                .bindings
                .iter()
                .any(|declared| declared.id == binding.id)
                || verifiers_outside_scope(repo.as_ref(), &run.policy_tree, &run.scope)?
                    .iter()
                    .any(|declared| declared.id == binding.id)
            {
                return Ok(refuse(
                    Disposition::Conflict,
                    "a proposal cannot reuse a declared verifier ID",
                ));
            }
            if let Err(error) = validate_proposal(
                repo.as_ref(),
                &run.policy_tree,
                &run.scope,
                &source,
                &binding,
            ) {
                return Ok(reject(error.to_string()));
            }
            (binding, subject, source, probe)
        }
        _ => return Err("invalid verifier selection".into()),
    };
    let subject = repo.tree(&subject)?;
    let outside = scope_exclusions(repo.as_ref(), run, &subject, &run.scope)?;
    if !outside.is_empty() {
        return Ok(Disposition::Rejected(Rejection {
            reason: "subject changes paths outside the selected scope".to_owned(),
            paths: Some(outside),
        })
        .into());
    }
    match run.limits.assess(
        context.clock,
        Boundary::Reserve,
        crate::limits::Governs::NewLaunches,
        None,
    ) {
        Assessment::Open => {}
        Assessment::Expired {
            deadline_ids,
            at_ms,
        } => {
            record_run(tx, context.clock, run, "deadline_expired")?;
            return Ok(Disposition::DeadlineExpired {
                run_id: run.id.clone(),
                attempt_id: None,
                deadline_ids,
                observed_at_ms: at_ms,
                decided_revision: run.revision.to_string(),
            }
            .into());
        }
        Assessment::Unresolved => {
            record_run(tx, context.clock, run, "clock_unresolved")?;
            return Ok(refuse(
                Disposition::Pending,
                "the clock reading is behind a recorded reading; deadline eligibility is unresolved",
            ));
        }
    }
    let attempt_id = context.ids.new_id();
    if let Err(exhausted) = run.limits.admit(
        &run.attempts,
        &binding.id,
        &attempt_id,
        run.gates.enforced(GateClass::Budgets),
    ) {
        return Ok(Disposition::BudgetExhausted {
            run_id: run.id.clone(),
            attempt_id: None,
            budget_id: exhausted.budget_id,
            limit: exhausted.limit,
            settled: exhausted.settled,
            outstanding: exhausted.outstanding,
        }
        .into());
    }
    run.attempts.push(Attempt {
        id: attempt_id.clone(),
        subject,
        binding,
        source,
        runner: None,
        disposition: AttemptState::Reserved,
        receipt: None,
        scope_at_reservation: Some(run.scope.clone()),
        scope_start_revoked: false,
        execution: None,
        cancellation: None,
        task_revision: task::current(run),
        input: replay,
        isolation: None,
        standing_approval: None,
        automatic: false,
        environment: None,
        probe,
        selection,
    });
    record_run(tx, context.clock, run, "reserved")?;
    if standing::consume(run).is_some() {
        record_run(tx, context.clock, run, "approved_standing")?;
    }
    Ok(Disposition::Reserved(AttemptDecision {
        run_id: run.id.clone(),
        attempt_id,
        decided_revision: run.revision.to_string(),
    })
    .into())
}

fn repository_for_run(
    repositories: &dyn RepositoryProvider,
    run: &Run,
) -> Result<Box<dyn RepositoryView>> {
    let repository = repositories.open(&run.repository)?;
    if repository.root() != run.repository {
        return Err("run repository no longer matches its recorded root".into());
    }
    Ok(repository)
}

/// The attempt the run's next step concerns: the last one, unless it is a
/// settled probe, which says nothing about the candidate.
fn current_attempt(run: &Run) -> Option<&Attempt> {
    let last = run.attempts.last()?;
    let settled = matches!(
        last.disposition,
        AttemptState::Finished | AttemptState::Retired
    );
    if last.probe && settled {
        run.attempts.iter().rev().find(|attempt| !attempt.probe)
    } else {
        Some(last)
    }
}

fn next_step(run: &Run) -> Next {
    let active = current_attempt(run).is_some_and(|attempt| {
        matches!(
            attempt.disposition,
            AttemptState::Running | AttemptState::OutcomeUnknown
        )
    });
    if !active && !checkpoint::pauses(&run.checkpoints).is_empty() {
        return Next::Paused;
    }
    if current_attempt(run).is_some_and(|attempt| task::held(run, attempt)) {
        return Next::RevisionHeld;
    }
    current_attempt(run).map_or(Next::SelectVerifier, |attempt| match attempt.disposition {
        AttemptState::Reserved => Next::AwaitApproval,
        AttemptState::Approved
            if run
                .checkpoints
                .iter()
                .any(|hold| hold.blocks(&attempt.binding.id, &attempt.id)) =>
        {
            Next::CheckpointHeld
        }
        AttemptState::Approved => Next::Launch,
        AttemptState::Running | AttemptState::OutcomeUnknown => Next::ReconcileAttempt,
        AttemptState::Finished if passed(attempt) => after_pass(run),
        AttemptState::Finished => Next::InterpretReceipt,
        AttemptState::Retired => Next::SelectVerifier,
    })
}

fn passed(attempt: &Attempt) -> bool {
    attempt
        .receipt
        .as_ref()
        .is_some_and(|receipt| receipt.outcome == Outcome::CommandSucceeded)
}

/// After a passing receipt the run moves on: to a required check still
/// missing, to delivery, or, once delivered, nowhere.
fn after_pass(run: &Run) -> Next {
    if unmet::delivered(run) {
        return Next::Delivered;
    }
    let checks_missing = unmet::holding(run).iter().any(|unmet| {
        matches!(
            unmet.gate,
            GateClass::Verification | GateClass::Generated | GateClass::Criteria
        )
    });
    if checks_missing {
        Next::SelectVerifier
    } else if run.delivery_policy.is_some() {
        Next::Deliver
    } else if failing_check(run).is_some() {
        // One passing command does not cover another that failed on the
        // same tree.
        Next::InterpretReceipt
    } else {
        Next::Verified
    }
}

/// A check whose latest result on the latest candidate did not pass.
fn failing_check(run: &Run) -> Option<&Attempt> {
    let subject = &current_attempt(run)?.subject;
    let mut seen = Vec::new();
    run.attempts
        .iter()
        .rev()
        .filter(|attempt| attempt.subject == *subject && attempt.receipt.is_some())
        .find(|attempt| {
            let latest = !seen.contains(&&attempt.binding);
            seen.push(&attempt.binding);
            latest && !passed(attempt)
        })
}

/// The run a recorded request belongs to; an open names it only in its decision.
fn request_run<'a>(request: &'a Request, decision: &'a Response) -> Option<&'a str> {
    match request {
        Request::Submit { run_id, .. } => run_id.as_deref().or(decision.run_id()),
        Request::Launch { run_id, .. }
        | Request::Reconcile { run_id, .. }
        | Request::Evaluate { run_id, .. }
        | Request::PrepareReview { run_id, .. }
        | Request::RecordReview { run_id, .. }
        | Request::QualifyReviewer { run_id, .. }
        | Request::Deliver { run_id, .. }
        | Request::Integrate { run_id, .. }
        | Request::Pause { run_id, .. }
        | Request::Cancel { run_id, .. }
        | Request::Continue { run_id, .. } => Some(run_id.as_str()),
        Request::Inspect { .. } => None,
    }
}

fn load_run(records: &dyn Records, id: &str) -> Result<Option<Run>> {
    validate_id(id)?;
    Ok(records
        .run_state(id)?
        .map(|state| serde_json::from_str(&state))
        .transpose()?)
}

fn record_run(tx: &dyn Transaction, clock: &dyn Clock, run: &mut Run, event: &str) -> Result<()> {
    hygiene::refuse_cancelled(run, event)?;
    run.revision = run.revision.checked_add(1).ok_or("revision exhausted")?;
    run.lease = Some(Lease::renew(run.lease, clock));
    tx.save_run(&run.id, run.revision, event, &serde_json::to_string(run)?)
}

fn replay(records: &dyn Records, request_id: &str, payload: &str) -> Result<Option<Response>> {
    match records.request(request_id)? {
        Some((previous, result)) if previous == payload => Ok(Some(serde_json::from_str(&result)?)),
        Some(_) => Ok(Some(refuse(
            Disposition::Conflict,
            "request identity has different material inputs",
        ))),
        None => Ok(records.retired(request_id)?.map(|retired| {
            refuse(
                Disposition::Conflict,
                format!("request was retired with archived run {}", retired.run_id),
            )
        })),
    }
}

fn record_request(
    tx: &dyn Transaction,
    request_id: &str,
    payload: &str,
    result: &Response,
) -> Result<()> {
    tx.save_request(request_id, payload, &serde_json::to_string(result)?)
}

pub fn validate_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    {
        return Err("invalid opaque identifier".into());
    }
    Ok(())
}
