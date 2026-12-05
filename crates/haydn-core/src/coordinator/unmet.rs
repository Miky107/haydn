//! The delivery gates a run's records leave unmet for its latest
//! candidate, read without the repository: what `status` warns about and
//! what `haydn hook` holds a session on.

use super::*;
use crate::gates::{GateClass, GateMode, GateWarning};

pub(super) struct Unmet {
    pub gate: GateClass,
    pub requirement: String,
    pub reason: String,
    /// The agent can meet it; otherwise it needs the user's confirmation in the chat.
    pub agent: bool,
}

/// The candidate tree the run worked on last.
pub(super) fn latest_subject(run: &Run) -> Option<&str> {
    super::current_attempt(run)
        .map(|attempt| attempt.subject.as_str())
        .or_else(|| {
            run.scope_reconciliations
                .last()
                .map(|latest| latest.subject.as_str())
        })
}

/// A local delivery is recorded for the latest candidate.
pub(super) fn delivered(run: &Run) -> bool {
    latest_subject(run).is_some_and(|subject| {
        run.deliveries
            .iter()
            .any(|delivery| delivery.subject() == subject)
    })
}

pub(super) fn unmet(run: &Run) -> Vec<Unmet> {
    let mut unmet = Vec::new();
    let mut push = |gate, requirement: &str, reason: &str, agent| {
        unmet.push(Unmet {
            gate,
            requirement: requirement.to_owned(),
            reason: reason.to_owned(),
            agent,
        })
    };
    // Slices still being worked are part of the candidate to come.
    for assignment in run
        .assignments
        .iter()
        .filter(|assignment| assignment.state == super::assignments::AssignmentState::Active)
    {
        push(
            GateClass::Criteria,
            &format!("assignment:{}", assignment.id),
            "assignment_active",
            true,
        );
    }
    for held in run.limits.metered_held(None) {
        let requirement = format!("budget:{}", held.budget_id);
        push(
            GateClass::Budgets,
            &requirement,
            "metered_ceiling_reached",
            false,
        );
    }
    if delivered(run) {
        return unmet;
    }
    if let Some(latest) = run.scope_reconciliations.last() {
        let blocking = latest.blocking(&run.scope);
        for (owner, reason) in [
            (scope::ChangeOwner::Run, "candidate_outside_run_scope"),
            (scope::ChangeOwner::Ambiguous, "ownership_unresolved"),
        ] {
            if blocking.iter().any(|change| change.owner == owner) {
                push(GateClass::Scope, "scope", reason, true);
            }
        }
    }
    for (found, unresolved) in findings::open_findings(run) {
        let requirement = format!("finding:{}", found.id);
        if unresolved {
            push(
                GateClass::Findings,
                &requirement,
                "finding_unresolved",
                false,
            );
        } else {
            push(
                GateClass::Findings,
                &requirement,
                "finding_undisposed",
                true,
            );
        }
    }
    for (requirement, reason) in super::criteria::unmet(run, latest_subject(run)) {
        let agent = reason != super::criteria::UNATTESTED;
        push(GateClass::Criteria, &requirement, reason, agent);
    }
    for (requirement, reason) in super::kinds::shortfalls(run, latest_subject(run)) {
        push(GateClass::Criteria, &requirement, reason, true);
    }
    let Some(policy) = &run.delivery_policy else {
        return unmet;
    };
    let subject = latest_subject(run);
    for required in &policy.required_verifiers {
        let mut attempts = run.attempts.iter().filter(|attempt| {
            attempt.binding.id == *required && Some(attempt.subject.as_str()) == subject
        });
        let passed = |attempt: &Attempt| {
            attempt.disposition == AttemptState::Finished
                && attempt
                    .receipt
                    .as_ref()
                    .is_some_and(|receipt| receipt.outcome == Outcome::CommandSucceeded)
        };
        if attempts.clone().any(passed) {
            let declares_report = run
                .bindings
                .iter()
                .any(|binding| binding.id == *required && binding.report.is_some());
            if let Some(reason) = super::honest_gate::shortfall(run, required, subject) {
                push(GateClass::Verification, required, reason, true);
            }
            if declares_report
                && let Some(reason) = super::report_gate::shortfall(
                    run,
                    required,
                    subject,
                    crate::reports::Condition::BoyScout,
                )
            {
                push(GateClass::Verification, required, reason, true);
            }
            if let Some(reason) = super::lever_gate::shortfall(run, required, subject) {
                push(GateClass::Verification, required, reason, true);
            }
            continue;
        }
        // Say why: a receipt that did not pass is not a missing one.
        let reason = match attempts.next_back() {
            Some(attempt) if attempt.receipt.is_some() => "command_unsuccessful",
            Some(attempt) if attempt.disposition != AttemptState::Retired => "attempt_pending",
            _ => "receipt_missing",
        };
        let gate = delivery::gate_of(run, required).unwrap_or(GateClass::Verification);
        push(gate, required, reason, true);
    }
    if policy.independent_review && !super::kinds::waives_review(run) {
        let reason = match subject {
            Some(subject) => review_for_delivery(run, subject).err(),
            None => Some("review_missing"),
        };
        if let Some(reason) = reason {
            push(GateClass::Review, "independent_review", reason, true);
        }
    }
    if let Some(required) = &policy.external_approvals {
        let reason = match subject {
            Some(subject) => approvals::shortfall(required, run, subject),
            None => Some(approvals::MISSING),
        };
        if let Some(reason) = reason {
            // Only people at the provider approve; the agent can ask, or observe again.
            let agent = reason != approvals::UNAPPROVED;
            push(
                GateClass::ExternalApprovals,
                "external_approvals",
                reason,
                agent,
            );
        }
    }
    if let Some(reason) = super::babysit_run::stop(run) {
        // The round cap is a report to the user; only they decide how to go on.
        push(GateClass::ExternalApprovals, "babysit", reason, false);
    }
    if let Some(required) = &policy.external_checks {
        let reason = match subject {
            Some(subject) => approvals::checks_shortfall(required, run, subject),
            None => Some(approvals::MISSING),
        };
        if let Some(reason) = reason {
            // A pending check is the provider's to finish.
            let agent = reason != approvals::CHECK_PENDING;
            push(
                GateClass::ExternalApprovals,
                "external_checks",
                reason,
                agent,
            );
        }
    }
    unmet
}

/// Unmet requirements whose gate runs in `warning` mode.
pub(super) fn warnings(run: &Run) -> Vec<GateWarning> {
    unmet(run)
        .into_iter()
        .filter(|unmet| run.gates.requirement(unmet.gate, &unmet.requirement) == GateMode::Warning)
        .map(|unmet| GateWarning::new(unmet.gate, unmet.requirement, unmet.reason))
        .collect()
}

/// Unmet `error` requirements the agent can act on.
pub(super) fn holding(run: &Run) -> Vec<Unmet> {
    unmet(run)
        .into_iter()
        .filter(|unmet| {
            unmet.agent && run.gates.requirement(unmet.gate, &unmet.requirement) == GateMode::Error
        })
        .collect()
}
