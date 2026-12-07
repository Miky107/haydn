//! Delivery evidence: which verifier receipts, reviews and target refs a
//! subject tree has, and the confirmed local delivery record.

use super::*;
use crate::gates::{GateClass, GateMode, GateWarning};
use crate::generated;
use crate::isolation::{IsolationShortfall, shortfall};
use crate::receipts::CaseDetail;
use response::DeliveryPreview;
use scope::{AttributedChange, ChangeOwner};
use std::collections::BTreeMap;

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct Delivery {
    pub(super) id: String,
    pub(super) evidence: DeliveryEvidence,
    /// Recorded without an operator confirmation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    automatic: bool,
    /// What its report verifiers totalled; a later delivery in the
    /// repository may not be worse (ADR 0069).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) report_totals: Vec<super::report_gate::Recorded>,
    /// When it was recorded.
    #[serde(default, skip_serializing_if = "super::is_zero_ms")]
    pub(super) at_ms: u64,
}

impl Delivery {
    pub(super) fn subject(&self) -> &str {
        &self.evidence.subject
    }

    /// The `warning` requirements the delivery was recorded without.
    pub(super) fn waivers(&self) -> &[GateWarning] {
        &self.evidence.warnings
    }
}

#[derive(Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub(super) struct DeliveryEvidence {
    pub(super) subject: String,
    pub(super) baseline: String,
    pub(super) policy_tree: String,
    #[serde(default)]
    scope: Vec<String>,
    /// The task revision the delivery answers; 0 before any revision.
    #[serde(default, skip_serializing_if = "super::is_zero")]
    pub(super) task_revision: u32,
    pub(super) target_ref: Option<String>,
    pub(super) observed_target_tree: Option<String>,
    pub(super) policy_ref: Option<String>,
    pub(super) observed_policy_tree: Option<String>,
    pub(super) verifier_attempts: Vec<(String, String)>,
    pub(super) independent_evaluation_id: Option<String>,
    /// Changed paths outside the scope, by owner; existing work does not block.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    out_of_scope: Vec<AttributedChange>,
    blockers: Vec<DeliveryBlocker>,
    /// Open mutation survivors that touch the change; they block only when
    /// the policy sets a bar for them (ADR 0099).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    open_survivors: Vec<super::quality::OpenSurvivor>,
    /// Unmet requirements whose gate runs in `warning` mode; a recorded
    /// delivery keeps them as its waivers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<GateWarning>,
    /// What each accepted verifier reported beyond its exit status.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) case_detail: BTreeMap<String, CaseDetail>,
    /// Changes that weakened how the work is judged, with their reasons
    /// (ADR 0106): the candidate is delivered with them, not plainly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    weakened: Vec<crate::weakening::Weakening>,
    /// The same, as one line a report can carry: `verified with 1 weakened
    /// check: ...`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    weakened_summary: Option<String>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub(super) struct DeliveryBlocker {
    requirement: String,
    reason: String,
    /// What the reason means and who can meet it, in one line.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    hint: String,
    /// Set when a passing receipt ran with weaker isolation than the root policy requires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    isolation: Option<IsolationShortfall>,
}

/// The reason a tagged debug line the change adds holds delivery.
pub(super) const DEBUG_TAG_LEFT: &str = "debug_output_left";

/// The reason a passing receipt below the required isolation level leaves its requirement unmet.
/// A gate changed in a way only the user can accept (ADR 0093).
pub(super) const GATE_CHANGE_UNAPPROVED: &str = "gate_change_unapproved";

pub(super) const ISOLATION_BELOW_REQUIRED: &str = "isolation_below_required";

impl DeliveryEvidence {
    pub(super) fn block(&mut self, requirement: impl Into<String>, reason: impl Into<String>) {
        let reason = reason.into();
        self.blockers.push(DeliveryBlocker {
            requirement: requirement.into(),
            hint: crate::gates::hint(&reason).to_owned(),
            reason,
            isolation: None,
        });
    }

    fn block_isolation(&mut self, requirement: &str, shortfall: IsolationShortfall) {
        self.blockers.push(DeliveryBlocker {
            requirement: requirement.to_owned(),
            reason: ISOLATION_BELOW_REQUIRED.to_owned(),
            hint: crate::gates::hint(ISOLATION_BELOW_REQUIRED).to_owned(),
            isolation: Some(shortfall),
        });
    }

    /// Cites a passing attempt a gate short of `error` lets delivery rely
    /// on, though it misses the evidence that gate would demand.
    fn cite_waived(&mut self, run: &Run, requirement: &str, attempt: &Attempt) {
        let waived = gate_of(run, requirement)
            .is_some_and(|gate| run.gates.requirement(gate, requirement) != GateMode::Error);
        let passed = attempt
            .receipt
            .as_ref()
            .is_some_and(|receipt| receipt.outcome == Outcome::CommandSucceeded);
        if waived && passed {
            self.verifier_attempts
                .push((requirement.to_owned(), attempt.id.clone()));
        }
    }

    fn new(run: &Run, subject: String) -> Self {
        Self {
            subject,
            baseline: run.baseline.clone(),
            policy_tree: run.policy_tree.clone(),
            scope: run.scope.clone(),
            task_revision: super::task::current(run),
            target_ref: None,
            observed_target_tree: None,
            policy_ref: None,
            observed_policy_tree: None,
            verifier_attempts: Vec::new(),
            independent_evaluation_id: None,
            out_of_scope: Vec::new(),
            blockers: Vec::new(),
            open_survivors: Vec::new(),
            warnings: Vec::new(),
            case_detail: BTreeMap::new(),
            weakened: run.weakenings.clone(),
            weakened_summary: crate::weakening::summary(&run.weakenings),
        }
    }

    /// Apply the run's gate modes: an `error` gate keeps its blocker, a
    /// `warning` gate reports it, and an `off` gate drops it.
    fn apply_gates(&mut self, run: &Run) {
        for blocker in std::mem::take(&mut self.blockers) {
            let gate = gate_of(run, &blocker.requirement);
            match gate.map(|gate| (gate, run.gates.requirement(gate, &blocker.requirement))) {
                None | Some((_, GateMode::Error)) => self.blockers.push(blocker),
                Some((gate, GateMode::Warning)) => self.warnings.push(GateWarning {
                    gate,
                    requirement: blocker.requirement,
                    reason: blocker.reason,
                    hint: blocker.hint,
                }),
                Some((_, GateMode::Off)) => {}
            }
        }
    }

    pub(super) fn preview(self, run: &Run) -> Response {
        let kind = if self.blockers.is_empty() {
            Disposition::DeliveryReady
        } else {
            Disposition::DeliveryPending
        };
        kind(DeliveryPreview {
            run_id: run.id.clone(),
            revision: run.revision.to_string(),
            evidence: self,
        })
        .into()
    }
}

/// The gate a delivery requirement belongs to; integrity requirements
/// (delivery policy, target, policy tree and task revision) have none.
pub(super) fn gate_of(run: &Run, requirement: &str) -> Option<GateClass> {
    match requirement {
        "scope" => Some(GateClass::Scope),
        "worktree" => Some(GateClass::Worktree),
        "independent_review" | "reviewer_qualification" => Some(GateClass::Review),
        "external_approvals" | "external_checks" | "babysit" => Some(GateClass::ExternalApprovals),
        "delivery_policy" | "target" | "policy" | "task_revision" => None,
        // A recorded decision settles a design hold, not a mode.
        _ if requirement.starts_with("design:") => None,
        _ if requirement.starts_with("gate:") => None,
        "application_check" | "survivors" => Some(GateClass::Criteria),
        _ if requirement.starts_with("finding:") => Some(GateClass::Findings),
        _ if requirement.starts_with("cannot_verify:") => Some(GateClass::Review),
        _ if requirement.starts_with("criterion:")
            || requirement.starts_with("kind:")
            || requirement.starts_with("hypothesis:")
            || requirement.starts_with("rule:")
            || requirement.starts_with("text:") =>
        {
            Some(GateClass::Criteria)
        }
        _ if requirement.starts_with("ratchet:") => Some(GateClass::Verification),
        _ if requirement.starts_with("side_fix:") => Some(GateClass::Scope),
        _ if run
            .bindings
            .iter()
            .any(|binding| binding.id == requirement && binding.regeneration.is_some()) =>
        {
            Some(GateClass::Generated)
        }
        _ => Some(GateClass::Verification),
    }
}

pub(super) fn approved_attempt<'a>(
    run: &'a Run,
    subject: &str,
    binding: &Binding,
) -> Option<&'a Attempt> {
    run.attempts.iter().rev().find(|attempt| {
        attempt.binding == *binding
            && attempt.subject == subject
            && attempt.source == ".haydn.toml"
            && attempt.disposition != AttemptState::Retired
            && attempt.input.is_none()
    })
}

pub(super) fn verification_disposition<'a>(
    binding: &'a Binding,
    attempt: Option<&Attempt>,
    changes: &[Change],
    policy_files: &[String],
) -> (&'static str, Vec<&'a str>) {
    let Some(attempt) = attempt else {
        return ("receipt_missing", Vec::new());
    };
    let Some(receipt) = attempt
        .receipt
        .as_ref()
        .filter(|_| attempt.disposition == AttemptState::Finished)
    else {
        return ("attempt_pending", Vec::new());
    };
    if receipt.outcome != Outcome::CommandSucceeded {
        return ("command_unsuccessful", Vec::new());
    }
    let Some(report) = &binding.case_report else {
        return (EXIT_SUCCEEDED, Vec::new());
    };
    let Some(cases) = receipt.exit().and_then(|exit| exit.case_report.as_ref()) else {
        return ("case_evidence_pending", Vec::new());
    };
    if cases.disposition != ReportState::RequiredCasesReportedPass {
        return ("case_evidence_pending", Vec::new());
    }
    if cases.failed_points != Some(0) {
        return ("suite_report_conflicts_with_exit", Vec::new());
    }
    verifier_input_status(&report.verifier_inputs, changes, policy_files)
}

pub(super) fn verifier_input_status<'a>(
    inputs: &'a [String],
    changes: &[Change],
    policy_files: &[String],
) -> (&'static str, Vec<&'a str>) {
    if inputs.is_empty()
        || inputs.iter().any(|input| {
            !policy_files
                .iter()
                .any(|path| Path::new(path).starts_with(input))
        })
    {
        return ("verifier_inputs_unavailable", Vec::new());
    }
    let affected: Vec<_> = inputs
        .iter()
        .filter(|input| {
            changes
                .iter()
                .any(|change| Path::new(&change.path).starts_with(input))
        })
        .map(String::as_str)
        .collect();
    if !affected.is_empty() {
        return ("verifier_inputs_changed", affected);
    }
    (CASES_PASSED, Vec::new())
}

/// How the run's repository has drifted from the checkout the run is
/// bound to; nothing for a run opened without a binding.
pub(super) fn worktree_drift(
    repository: &dyn RepositoryView,
    run: &Run,
) -> Vec<crate::worktree::WorktreeIssue> {
    run.checkout.as_ref().map_or_else(Vec::new, |bound| {
        crate::worktree::assess(bound, repository.checkout().ok().flatten().as_ref())
    })
}

/// The delivery evidence with the repository ratchet applied: a report
/// verifier whose totals are worse than at the last delivery holds it.
pub(super) fn delivery_evidence_held(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    run: &Run,
    subject: &str,
) -> Result<DeliveryEvidence> {
    // Waivers that end are judged at this moment, here and in the gates below.
    run.as_of_ms.set(Some(clock.now_ms()));
    let mut evidence = delivery_evidence(repositories, run, subject)?;
    // Hypotheses live in the run's journal, which the run's state does not
    // hold, so they join the blockers here, where the records are at hand.
    let repository = repository_for_run(repositories, run)?;
    let unresolved =
        super::hypotheses::unmet(records, repository.as_ref(), run, &evidence.subject)?;
    // Research first and the rules a correction restated read the session's
    // records, which only a read with the store has.
    if let Some(reason) = super::rules::research_shortfall(records, run)? {
        evidence.block(super::rules::RESEARCH, reason);
    }
    for (requirement, reason) in super::rules::rule_shortfalls(records, repositories, run)? {
        evidence.block(requirement, reason);
    }
    evidence.apply_gates(run);
    if run.delivery_policy.is_some()
        && let Ok(repository) = repository_for_run(repositories, run)
    {
        let undecided =
            super::signals::size_blockers(records, repository.as_ref(), run, &evidence.subject)?;
        if !undecided.is_empty() {
            for (requirement, reason, hint) in undecided {
                evidence.blockers.push(DeliveryBlocker {
                    requirement,
                    reason,
                    hint,
                    isolation: None,
                });
            }
            evidence.apply_gates(run);
        }
    }
    let side_fixes = super::autonomy::side_fixes(
        records,
        repository_for_run(repositories, run)?.as_ref(),
        run,
        &evidence.subject,
    )?;
    let split = !side_fixes.is_empty();
    for side in side_fixes {
        evidence.blockers.push(DeliveryBlocker {
            requirement: format!("side_fix:{}", side.path),
            reason: "side_fix_unresolved".to_owned(),
            hint: side.reason,
            isolation: None,
        });
    }
    if split {
        evidence.apply_gates(run);
    }
    let held = super::report_gate::ratchet(records, run, &evidence.subject)?;
    let quality = super::quality::delivery(records, repository.as_ref(), run, &evidence.subject)?;
    evidence.open_survivors = quality.survivors;
    if !quality.blockers.is_empty() {
        for (requirement, reason, hint) in quality.blockers {
            evidence.blockers.push(DeliveryBlocker {
                requirement,
                reason: reason.to_owned(),
                hint,
                isolation: None,
            });
        }
        evidence.apply_gates(run);
    }
    let unresolved: Vec<_> = unresolved
        .into_iter()
        .chain(super::planning::cold_reads_unmet(
            records,
            repository.as_ref(),
            run,
            &evidence.subject,
        )?)
        .collect();
    if !unresolved.is_empty() {
        for (requirement, reason, hint) in unresolved {
            evidence.blockers.push(DeliveryBlocker {
                requirement,
                reason: reason.to_owned(),
                hint,
                isolation: None,
            });
        }
        evidence.apply_gates(run);
    }
    let protocol = super::evaluation::protocol_blockers(records, run, &evidence.subject)?;
    if !protocol.is_empty() {
        for (requirement, reason) in protocol {
            let hint = super::evaluation::protocol_hint(run, &requirement, reason);
            evidence.blockers.push(DeliveryBlocker {
                requirement,
                reason: reason.to_owned(),
                hint,
                isolation: None,
            });
        }
        evidence.apply_gates(run);
    }
    if !held.is_empty() {
        for (verifier, worse) in held {
            evidence.blockers.push(DeliveryBlocker {
                requirement: format!("ratchet:{verifier}"),
                reason: "report_ratchet_worse".to_owned(),
                hint: format!(
                    "{verifier} totals are worse than at the repository's last delivery ({}); improve them, or change the verifier's command to start a new series",
                    worse.join(", ")
                ),
                isolation: None,
            });
        }
        evidence.apply_gates(run);
    }
    let deleted = super::agent_text::blockers(records, repositories, run, &evidence.subject)?;
    if !deleted.is_empty() {
        for (requirement, reason) in deleted {
            evidence.block(requirement, reason);
        }
        evidence.apply_gates(run);
    }
    Ok(evidence)
}

pub(super) fn delivery_evidence(
    repositories: &dyn RepositoryProvider,
    run: &Run,
    subject: &str,
) -> Result<DeliveryEvidence> {
    let repository = repository_for_run(repositories, run)?;
    let mut evidence = DeliveryEvidence::new(run, repository.tree(subject)?);
    let Some(policy) = &run.delivery_policy else {
        evidence.block("delivery_policy", "approved_policy_unavailable");
        return Ok(evidence);
    };
    let policy_ref = policy.policy_ref.as_deref().unwrap_or(&policy.target_ref);
    evidence.target_ref = Some(policy.target_ref.clone());
    evidence.policy_ref = Some(policy_ref.to_owned());
    evidence.observed_target_tree = repository.tree(&policy.target_ref).ok();
    evidence.observed_policy_tree = if policy_ref == policy.target_ref {
        evidence.observed_target_tree.clone()
    } else {
        repository.tree(policy_ref).ok()
    };
    match evidence.observed_target_tree.as_deref() {
        None => evidence.block("target", "target_unavailable"),
        // The base may have moved to the current home's environment: it is the
        // same project, so the target has not changed.
        Some(tree) if !repository.same_project(tree, &run.baseline)? => {
            evidence.block("target", "target_changed");
        }
        Some(_) => {}
    }
    match evidence.observed_policy_tree.as_deref() {
        None => evidence.block("policy", "policy_unavailable"),
        Some(tree) if tree != run.policy_tree => evidence.block("policy", "policy_changed"),
        Some(_) => {}
    }
    evidence.out_of_scope =
        scope::attribute(repository.as_ref(), run, &evidence.subject, &run.scope)?
            .into_iter()
            .filter(|change| !change.in_scope)
            .collect();
    for (owner, reason) in [
        (ChangeOwner::Run, "candidate_outside_run_scope"),
        (ChangeOwner::Ambiguous, "ownership_unresolved"),
    ] {
        if evidence
            .out_of_scope
            .iter()
            .any(|change| change.owner == owner)
        {
            evidence.block("scope", reason);
        }
    }
    for issue in worktree_drift(repository.as_ref(), run) {
        evidence.block("worktree", issue.reason.as_str());
    }
    acceptance(repository.as_ref(), run, policy, &mut evidence)?;
    evidence.apply_gates(run);
    Ok(evidence)
}

/// The acceptance criteria `subject` has yet to meet before an integration
/// accepts it: open findings, a pending task decision, and the verifiers
/// and review the delivery policy requires.
pub(super) fn unmet_criteria(
    repository: &dyn RepositoryView,
    run: &Run,
    subject: &str,
) -> Result<Vec<DeliveryBlocker>> {
    let mut evidence = DeliveryEvidence::new(run, subject.to_owned());
    let policy = run.delivery_policy.clone().unwrap_or(DeliveryPolicy {
        target_ref: String::new(),
        policy_ref: None,
        required_verifiers: Vec::new(),
        independent_review: false,
        external_approvals: None,
        external_checks: None,
        confirmation: None,
        babysit_rounds: None,
        debug_tag: None,
    });
    acceptance(repository, run, &policy, &mut evidence)?;
    evidence.apply_gates(run);
    Ok(evidence.blockers)
}

fn acceptance(
    repository: &dyn RepositoryView,
    run: &Run,
    policy: &DeliveryPolicy,
    evidence: &mut DeliveryEvidence,
) -> Result<()> {
    for (requirement, reason) in findings::finding_blockers(repository, run, &evidence.subject)? {
        evidence.block(requirement, reason);
    }
    let subject = evidence.subject.clone();
    for (requirement, reason) in super::criteria::unmet(run, Some(&subject)) {
        evidence.block(requirement, reason);
    }
    for (requirement, reason) in super::kinds::shortfalls(run, Some(&subject)) {
        evidence.block(requirement, reason);
    }
    if let Some(hint) = super::kinds::too_large(repository, run, &subject)? {
        evidence.blockers.push(DeliveryBlocker {
            requirement: "kind:oneliner".to_owned(),
            reason: super::kinds::TOO_LARGE.to_owned(),
            hint,
            isolation: None,
        });
    }
    // A weakened gate holds delivery until the user confirms the change (ADR 0093).
    match crate::gate_integrity::holds(
        repository,
        &run.baseline,
        &evidence.subject,
        &super::honest_gate::case_effects(run, &evidence.subject),
    ) {
        Ok(held) => {
            for (requirement, hint) in held {
                evidence.blockers.push(DeliveryBlocker {
                    requirement,
                    reason: GATE_CHANGE_UNAPPROVED.to_owned(),
                    hint,
                    isolation: None,
                });
            }
        }
        Err(error) => evidence.blockers.push(DeliveryBlocker {
            requirement: "gate:policy".to_owned(),
            reason: "gate_policy_unreadable".to_owned(),
            hint: format!("the gate policy or its approvals cannot be read: {error}"),
            isolation: None,
        }),
    }
    let tag = policy
        .debug_tag
        .as_deref()
        .unwrap_or(crate::debug_tag::DEFAULT_TAG);
    for found in crate::debug_tag::left(repository, &run.baseline, &subject, tag)? {
        evidence.block(
            format!("debug_tag:{}:{}", found.path, found.line),
            DEBUG_TAG_LEFT,
        );
    }
    if super::task::pending(run) {
        evidence.block("task_revision", "operator_decision_pending");
    }
    if !policy.required_verifiers.is_empty() {
        let policy_files = repository.tracked_files(&run.policy_tree)?;
        let changes = repository.changes(&run.policy_tree, &evidence.subject)?;
        let minimum = run.verification.unwrap_or_default().isolation;
        for required in &policy.required_verifiers {
            let Some(binding) = run
                .bindings
                .iter()
                .find(|binding| binding.id == *required && binding.stage == "verify")
            else {
                evidence.block(required, "required_verifier_unavailable");
                continue;
            };
            let attempt = approved_attempt(run, &evidence.subject, binding);
            let status = match regeneration_check(repository, binding, attempt, &evidence.subject)?
            {
                Some(check) => check.status.as_str(),
                None => verification_disposition(binding, attempt, &changes, &policy_files).0,
            };
            let detail = match status {
                CASES_PASSED => Some(CaseDetail::Cases),
                EXIT_SUCCEEDED => Some(CaseDetail::None),
                _ if status == generated::Status::RegeneratedOutputsMatch.as_str() => {
                    Some(CaseDetail::Outputs)
                }
                _ => None,
            };
            // A pass that proves nothing (zero cases, a flaky case) or that
            // could not run is not a pass (ADR 0092).
            if attempt.is_some()
                && detail.is_some()
                && let Some(reason) =
                    super::honest_gate::shortfall(run, required, Some(&evidence.subject))
            {
                evidence.block(required, reason);
            }
            // A verifier that declares a report also owes its comparison with
            // the base: the boy-scout gate, the default of ADR 0069.
            if binding.report.is_some()
                && attempt.is_some()
                && detail.is_some()
                && let Some(reason) = super::report_gate::shortfall(
                    run,
                    required,
                    Some(&evidence.subject),
                    crate::reports::Condition::BoyScout,
                )
            {
                evidence.block(required, reason);
            }
            if attempt.is_some()
                && detail.is_some()
                && let Some(reason) =
                    super::lever_gate::shortfall(run, required, Some(&evidence.subject))
            {
                evidence.block(required, reason);
            }
            if let Some((attempt, detail)) = attempt.zip(detail) {
                match shortfall(minimum, attempt.isolation()) {
                    Some(shortfall) => {
                        evidence.block_isolation(required, shortfall);
                        evidence.cite_waived(run, required, attempt);
                    }
                    None => {
                        evidence
                            .verifier_attempts
                            .push((required.clone(), attempt.id.clone()));
                        evidence.case_detail.insert(required.clone(), detail);
                    }
                }
            } else {
                evidence.block(required, status);
                if let Some(attempt) = attempt {
                    evidence.cite_waived(run, required, attempt);
                }
            }
        }
    }
    if policy.independent_review && !super::kinds::waives_review(run) {
        match review_for_delivery(run, &evidence.subject) {
            Ok(id) => evidence.independent_evaluation_id = Some(id.to_owned()),
            Err(reason) => evidence.block("independent_review", reason),
        }
    }
    if let Some(required) = &policy.external_approvals
        && let Some(reason) = approvals::shortfall(required, run, &evidence.subject)
    {
        evidence.block("external_approvals", reason);
    }
    if let Some(required) = &policy.external_checks
        && let Some(reason) = approvals::checks_shortfall(required, run, &evidence.subject)
    {
        evidence.block("external_checks", reason);
    }
    if let Some(reason) = super::babysit_run::stop(run) {
        evidence.block("babysit", reason);
    }
    Ok(())
}

pub fn deliver(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: &str,
    subject: &str,
    request_id: &str,
) -> Result<Response> {
    record_delivery(context, Some(operator), run_id, subject, request_id)
}

/// Record delivery of a candidate that meets every requirement. Without
/// an operator the record is automatic (ADR 0057); holds apply either way.
pub(super) fn record_delivery(
    context: RunContext<'_>,
    operator: Option<&dyn Operator>,
    run_id: &str,
    subject: &str,
    request_id: &str,
) -> Result<Response> {
    let store = context.store;
    validate_id(request_id)?;
    let payload = serde_json::to_string(&Request::Deliver {
        schema_version: 1,
        run_id: run_id.to_owned(),
        request_id: request_id.to_owned(),
        subject: subject.to_owned(),
    })?;
    let conn = store.read()?;
    if let Some(result) = replay(conn.as_ref(), request_id, &payload)? {
        return Ok(result);
    }
    let run = load_run(conn.as_ref(), run_id)?.ok_or("unknown run")?;
    let preview = delivery_evidence_held(
        conn.as_ref(),
        context.repositories,
        context.clock,
        &run,
        subject,
    )?;
    if !preview.blockers.is_empty() {
        return Ok(preview.preview(&run));
    }
    if run.checkpoints.iter().any(|hold| {
        hold.covers(Transition::Delivery) && matches!(hold.state, State::Armed | State::Held)
    }) {
        drop(conn);
        let tx = store.begin()?;
        if let Some(result) = replay(tx.as_ref(), request_id, &payload)? {
            return Ok(result);
        }
        let mut current =
            load_run(tx.as_ref(), run_id)?.ok_or("run disappeared before delivery")?;
        let Some(result) = control::transition_hold(
            tx.as_ref(),
            context.clock,
            &mut current,
            Transition::Delivery,
            &preview.subject,
        )?
        else {
            return Ok(refuse(
                Disposition::Stale,
                "run changed before delivery confirmation",
            ));
        };
        record_request(tx.as_ref(), request_id, &payload, &result)?;
        tx.commit()?;
        return Ok(result);
    }
    if let Some(operator) = operator {
        operator.require_available()?;
        let mut presentation = format!(
            "Confirm the local delivery record after comparing the applicable evidence.\nRepository: {:?}\nEvidence: {}",
            run.repository,
            serde_json::to_string(&preview)?
        );
        if run.attempts.iter().any(|attempt| {
            attempt.subject == preview.subject
                && attempt
                    .environment
                    .as_ref()
                    .is_some_and(|environment| !environment.approved)
        }) {
            presentation.push_str(
                "\nThis candidate writes or changes the environment that verified it: review the home's policy and environment files before you confirm.",
            );
        }
        if !operator.confirm(&presentation, "deliver")? {
            return Ok(refuse(Disposition::Declined, "local delivery declined"));
        }
    }
    drop(conn);
    let tx = store.begin()?;
    if let Some(result) = replay(tx.as_ref(), request_id, &payload)? {
        return Ok(result);
    }
    let mut current = load_run(tx.as_ref(), run_id)?.ok_or("run disappeared before delivery")?;
    if current.revision != run.revision {
        return Ok(refuse(
            Disposition::Stale,
            "run changed before delivery confirmation",
        ));
    }
    let evidence = delivery_evidence_held(
        tx.as_ref(),
        context.repositories,
        context.clock,
        &current,
        &preview.subject,
    )?;
    let result = if !evidence.blockers.is_empty() {
        evidence.preview(&current)
    } else if evidence != preview {
        refuse(
            Disposition::Stale,
            "delivery evidence changed before confirmation",
        )
    } else {
        let id = if let Some(existing) = current
            .deliveries
            .iter()
            .find(|delivery| delivery.evidence == evidence)
        {
            existing.id.clone()
        } else {
            let id = context.ids.new_id();
            let report_totals = super::report_gate::totals_of(&current, &evidence.subject);
            current.deliveries.push(Delivery {
                id: id.clone(),
                evidence,
                automatic: operator.is_none(),
                report_totals,
                at_ms: context.clock.now_ms(),
            });
            record_run(
                tx.as_ref(),
                context.clock,
                &mut current,
                "local_delivery_recorded",
            )?;
            id
        };
        Disposition::LocalDeliveryRecorded {
            run_id: run_id.to_owned(),
            delivery_id: id,
            decided_revision: current.revision.to_string(),
            evidence: preview,
        }
        .into()
    };
    record_request(tx.as_ref(), request_id, &payload, &result)?;
    tx.commit()?;
    Ok(result)
}
