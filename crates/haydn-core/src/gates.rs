//! Gate enforcement modes and host hook policy, from the `[gates]` and
//! `[hooks]` tables of `.haydn.toml`.
//!
//! Each requirement class that holds delivery runs in one of three modes:
//! `error` holds (the default), `warning` reports the unmet requirement
//! without holding, and `off` drops it. A verifier can carry its own mode:
//! the root policy's `[[gates.verifiers]]` entry, else its class's mode.
//! The root policy sets the modes; a nested policy only tightens them for its scope. Integrity
//! requirements (the delivery policy, target, policy tree and task
//! revision) are not gates and always hold.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How a verifier's result gates delivery. The root policy's own gate for
/// the same verifier takes precedence.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    pub verifier: String,
    pub mode: GateMode,
}

/// `off` drops a gate, `warning` reports it without holding and `error`
/// (the default) holds; they are ordered from loosest to strictest.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum GateMode {
    Off,
    Warning,
    #[default]
    Error,
}

/// A requirement class a mode applies to.
#[derive(
    Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum GateClass {
    /// Successful receipts from the delivery policy's required verifiers.
    Verification,
    /// Regenerated outputs that match their declared generated regions.
    Generated,
    /// Review findings without a disposition, or left unresolved.
    Findings,
    /// Candidate changes outside the run's admitted scope.
    Scope,
    /// The independent review the delivery policy requires.
    Review,
    /// Metered budget ceilings that hold new work.
    Budgets,
    /// The reviewers and approvals the provider records for the head.
    ExternalApprovals,
    /// Work outside the run's bound checkout and branch, or on the
    /// repository's default branch. Reported, not held, by default.
    Worktree,
    /// The run's acceptance criteria.
    Criteria,
}

impl GateClass {
    pub const ALL: [GateClass; 9] = [
        GateClass::Verification,
        GateClass::Generated,
        GateClass::Findings,
        GateClass::Scope,
        GateClass::Review,
        GateClass::Budgets,
        GateClass::ExternalApprovals,
        GateClass::Worktree,
        GateClass::Criteria,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            GateClass::Verification => "verification",
            GateClass::Generated => "generated",
            GateClass::Findings => "findings",
            GateClass::Scope => "scope",
            GateClass::Review => "review",
            GateClass::Budgets => "budgets",
            GateClass::ExternalApprovals => "external_approvals",
            GateClass::Worktree => "worktree",
            GateClass::Criteria => "criteria",
        }
    }

    /// The mode a class takes when no policy names it.
    pub fn default_mode(self) -> GateMode {
        match self {
            GateClass::Worktree => GateMode::Warning,
            _ => GateMode::Error,
        }
    }

    /// A verifier's own mode applies to these classes.
    fn per_verifier(self) -> bool {
        matches!(self, GateClass::Verification | GateClass::Generated)
    }
}

/// The `[gates]` table: one mode per requirement class, absent meaning
/// the class's default mode at the root and unchanged in a nested policy, and a mode per
/// verifier.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GateModes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<GateMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated: Option<GateMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub findings: Option<GateMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<GateMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<GateMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budgets: Option<GateMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_approvals: Option<GateMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<GateMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<GateMode>,
    /// Modes for single verifiers, overriding their class's mode.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verifiers: Vec<Gate>,
}

impl GateModes {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The mode of a requirement class.
    pub fn mode(&self, class: GateClass) -> GateMode {
        self.slot(class).unwrap_or(class.default_mode())
    }

    pub fn enforced(&self, class: GateClass) -> bool {
        self.mode(class) == GateMode::Error
    }

    /// The mode of one requirement: a verifier's own mode when it has one,
    /// else its class's.
    pub fn requirement(&self, class: GateClass, requirement: &str) -> GateMode {
        self.verifiers
            .iter()
            .find(|gate| class.per_verifier() && gate.verifier == requirement)
            .map_or_else(|| self.mode(class), |gate| gate.mode)
    }

    fn slot(&self, class: GateClass) -> &Option<GateMode> {
        match class {
            GateClass::Verification => &self.verification,
            GateClass::Generated => &self.generated,
            GateClass::Findings => &self.findings,
            GateClass::Scope => &self.scope,
            GateClass::Review => &self.review,
            GateClass::Budgets => &self.budgets,
            GateClass::ExternalApprovals => &self.external_approvals,
            GateClass::Worktree => &self.worktree,
            GateClass::Criteria => &self.criteria,
        }
    }

    fn slot_mut(&mut self, class: GateClass) -> &mut Option<GateMode> {
        match class {
            GateClass::Verification => &mut self.verification,
            GateClass::Generated => &mut self.generated,
            GateClass::Findings => &mut self.findings,
            GateClass::Scope => &mut self.scope,
            GateClass::Review => &mut self.review,
            GateClass::Budgets => &mut self.budgets,
            GateClass::ExternalApprovals => &mut self.external_approvals,
            GateClass::Worktree => &mut self.worktree,
            GateClass::Criteria => &mut self.criteria,
        }
    }

    /// Apply a nested policy's modes: each may raise a mode, never lower
    /// it. Returns the gates and verifiers the nested policy tried to
    /// loosen.
    pub fn tighten(&mut self, nested: &GateModes) -> Vec<String> {
        let mut loosened = Vec::new();
        for class in GateClass::ALL {
            let Some(declared) = *nested.slot(class) else {
                continue;
            };
            let current = self.mode(class);
            if declared > current {
                *self.slot_mut(class) = Some(declared);
            } else if declared < current {
                loosened.push(class.as_str().to_owned());
            }
        }
        let mut own: BTreeMap<_, _> = self
            .verifiers
            .iter()
            .map(|gate| (gate.verifier.clone(), gate.mode))
            .collect();
        for gate in &nested.verifiers {
            let current = own
                .get(&gate.verifier)
                .copied()
                .unwrap_or_else(|| self.mode(GateClass::Verification));
            if gate.mode > current {
                own.insert(gate.verifier.clone(), gate.mode);
            } else if gate.mode < current {
                loosened.push(format!("verifier {}", gate.verifier));
            }
        }
        self.verifiers = own
            .into_iter()
            .map(|(verifier, mode)| Gate { verifier, mode })
            .collect();
        loosened
    }
}

/// An unmet requirement a `warning` mode reports instead of holding.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub struct GateWarning {
    pub gate: GateClass,
    /// The requirement as a delivery blocker names it, such as a verifier
    /// id, `scope` or `finding:ID`.
    pub requirement: String,
    pub reason: String,
    /// What the reason means and who can meet it, in one line.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hint: String,
}

impl GateWarning {
    pub fn new(gate: GateClass, requirement: String, reason: String) -> Self {
        let hint = hint(&reason).to_owned();
        Self {
            gate,
            requirement,
            reason,
            hint,
        }
    }
}

/// One line on what an unmet requirement's reason means and who acts;
/// empty for a reason it does not know.
pub fn hint(reason: &str) -> &'static str {
    match reason {
        "enforceable_without_check" => {
            "The change deletes a line classified enforceable; cite what replaces it with `haydn text classify FILE:LINE --class enforceable --check ID --reason TEXT`, or keep the line."
        }
        "check_unknown" | "check_unqualified" | "rule_unknown" => {
            "The check cited for a deleted enforceable claim has no current qualification; show it catches the mistake with `haydn check ID --fault PATCH` or `--fault-from COMMIT`, or cite a rule of `haydn rules list` as `rule:ID`; else keep the line."
        }
        "metered_ceiling_reached" => {
            "Reported usage reached a run-wide ceiling; raising it is a policy revision (`haydn revise-policy`), which the user confirms in the chat."
        }
        "candidate_outside_run_scope" => {
            "The candidate changes paths outside the scope; revert them, or run `haydn revise-scope`, which the user confirms in the chat."
        }
        "criterion_unverified" => {
            "No passing result of its check is on this candidate; run the verifier on it."
        }
        "criterion_never_failed" => {
            "Its check never failed in this run; run it on a tree without the change, or add the criterion as existing behavior."
        }
        "bugfix_not_red_to_green" => {
            "A bugfix needs a criterion whose check failed on the base tree and passes on the candidate; run it on the base with `haydn check VERIFIER --subject BASE_TREE`, then on the candidate."
        }
        "feature_needs_criteria" => {
            "A feature needs the behavior recorded first; add each with `haydn criterion add`."
        }
        "feature_not_red_first" => {
            "Its check never failed before it passed; run it on a tree without the change, then on the candidate."
        }
        "refactor_needs_checks" => {
            "A refactor needs the checks that show behavior unchanged; add one with `haydn criterion add --check VERIFIER` or require a verifier."
        }
        "refactor_not_on_both_trees" => {
            "The same check must pass on the base tree and the candidate; run `haydn check VERIFIER --subject BASE_TREE` and on the candidate."
        }
        "refactor_outcomes_changed" => {
            "A refactor must leave every test outcome as it was; the JUnit delta shows cases that changed or disappeared."
        }
        "perf_not_measured" => {
            "A perf change needs a baseline-versus-candidate measurement: `haydn performance record` for both roles, or the same check run twice on each tree."
        }
        "hypothesis_unresolved" => {
            "A hypothesis has no receipt after it, or its receipts show no progress or a regression; revert its changes, or log a decision that keeps it with `--hypothesis ID`."
        }
        "debug_output_left" => {
            "A line the change adds still carries the debug tag; remove that temporary output."
        }
        "oneliner_too_large" => {
            "A oneliner changes one file and a few lines; the blocker says how far this one goes."
        }
        "research_missing" => {
            "This kind of work researches first: pull requests, history, comments, docs, the web. Record what you find with `haydn log --kind finding \"what\" --source SRC`, where SRC is a pull request (owner/repo#N), a commit, a URL or path:line."
        }
        "research_after_edit" => {
            "A finding with a source must be recorded before the run's first edit, and the first one here came after it. Research is first or it is not research: start a new run on a new branch and record the findings before editing, or relax `kind:research` in the gate modes with `haydn revise-policy`, which the user confirms in the chat."
        }
        "rule_not_raised" => {
            "A correction restated a rule that was only documented. Raise its level in this change: add the type, lint or test, then `haydn rules add \"text\" --level LEVEL --check VERIFIER`; or run `haydn criterion waive --rule ID --reason WHY --expires DATE`, which the user confirms in the chat."
        }
        "rule_unqualified" => {
            "The check that enforces the raised rule was never shown to catch the mistake: run `haydn check VERIFIER --fault-from COMMIT` with the commit that made it, then add the rule again."
        }
        "no_evidence" => {
            "No case ran, or fewer than on the base tree: a result that proves nothing is not a pass. Make the verifier run its cases, then `haydn check VERIFIER`."
        }
        "flaky_case" => {
            "A case failed and then passed on the very same tree: it is flaky, not green. Fix its nondeterminism and change the tree; rerunning does not help."
        }
        "environment_cause" => {
            "The check could not run here (a missing binary, the network, quota or disk), which says nothing about the change. Fix the environment, or confirm it on another runner when the cause was only inferred."
        }
        "check_hung" => {
            "The check stood silent while its processes idled and was killed as hung. Find what it waits for; this is not a timeout."
        }
        "criterion_narrowed" => {
            "Only a narrowed run (some cases or files) passed. A criterion needs its verifier run as declared on the candidate: `haydn check VERIFIER`."
        }
        "vacuous_new_test" => {
            "A new case still passes with the unit under test doing nothing. Make it assert behavior, then show it fails under a null-implementation fault: `haydn check VERIFIER --fault PATCH`."
        }
        "new_test_unproven" => {
            "New cases were not shown to fail under a null-implementation fault. Write a patch that makes the unit under test do nothing and run `haydn check VERIFIER --fault PATCH`."
        }
        "report_not_compared" => {
            "The verifier's receipt has not been compared with the base's; run `haydn check VERIFIER`."
        }
        "report_incomparable" => {
            "The report cannot be compared with the base's; `haydn check VERIFIER` names the reason and the fix."
        }
        "report_regressed" => {
            "The candidate's report is worse than the base's; fix what `haydn check VERIFIER` lists under regressions."
        }
        "report_debt" => {
            "A touched unit is over its bar and no better than on base; improve it, or run `haydn criterion waive`, which the user confirms in the chat."
        }
        "report_unqualified" => {
            "The instrument was never shown to catch a fault in this form; run `haydn check VERIFIER --fault PATCH` with a patch that breaks what it guards."
        }
        "lever_unrecorded" => {
            "A lever's coverage was never recorded on this candidate; run `haydn check VERIFIER`."
        }
        "lever_unqualified" => {
            "The lever was never shown to catch a fault in this form; run `haydn check VERIFIER --fault PATCH` with a patch that breaks what it verifies."
        }
        "lever_stale" => {
            "A path the lever covers changed since it was qualified; run `haydn check VERIFIER --fault PATCH` again."
        }
        "lever_verdict_missing" => {
            "A driver's evidence has no verdict from an independent reviewer; run `haydn evaluate prepare` and have a reviewer return a `verdicts` entry for the feature."
        }
        "lever_verdict_mismatch" => {
            "The reviewer says the driver's evidence does not show the expected end state, whatever its exit status; fix the feature and drive it again."
        }
        "lever_verdict_unclear" => {
            "The reviewer could not tell from the driver's evidence; make it capture what shows the end state, drive again and have it judged again."
        }
        "property_broken" => {
            "The lever's report says the property broke; its counterexample is a code criterion, so fix the code, bind a verifier that reproduces it, then run the lever again."
        }
        "property_unchecked" => {
            "The lever's report does not say the property held: it was skipped, bounded or left out. Make the model check it, or drop it with `haydn revise-policy` after a logged decision; the user confirms it in the chat."
        }
        "counterexample_unbound" => {
            "Bind a verifier that runs on the real code and fails on the baseline with `haydn criterion bind --id ID --check VERIFIER`; the fix must turn it green."
        }
        "counterexample_model_only" => {
            "The property holds again but only the lever's own files changed, so the code is not shown fixed; reproduce the counterexample on the code, or log `haydn log --kind decision` naming the property and why the model was wrong."
        }
        "criterion_unattested" => {
            "A person must confirm it on this candidate with `criterion attest`."
        }
        "ownership_unresolved" => {
            "The run and existing work changed the same paths; settle them with `scope-review`."
        }
        "finding_unresolved" => {
            "A review finding is marked unresolved; refute or defer it with `haydn dispose-finding`, which the user confirms in the chat."
        }
        "finding_undisposed" => {
            "A review finding has no disposition; fix it, then record `dispose_finding`."
        }
        "finding_disposition_stale" => {
            "The finding was disposed for another candidate; dispose it again for this one."
        }
        "receipt_missing" => {
            "No attempt ran this check on the candidate; reserve the verifier and run it."
        }
        "attempt_pending" => {
            "The latest attempt has not settled; run `continue` or `status` again."
        }
        "command_unsuccessful" => {
            "The latest attempt did not pass; read its receipt, fix the candidate and run it again."
        }
        "case_evidence_pending" => {
            "The receipt does not report every required case passing; check the suite's report output."
        }
        "suite_report_conflicts_with_exit" => {
            "The suite reported failed cases although the command exited cleanly; fix the suite or the candidate."
        }
        "verifier_inputs_unavailable" => {
            "The case report names no `verifier_inputs` the policy tree holds; only a policy change meets it."
        }
        "verifier_inputs_changed" => {
            "The candidate edits the verifier's own inputs; revert them, or run `haydn revise-policy`, which the user confirms in the chat."
        }
        "gate_change_unapproved" => {
            "The change weakens a gate or adds a bypass; only the user can accept it, with `haydn gates approve`."
        }
        "gate_policy_unreadable" => {
            "The gate policy or its approvals in Haydn's home do not parse; fix or remove the file."
        }
        "isolation_below_required" => {
            "The passing attempt ran with weaker isolation than the policy requires; run it on a stronger runner."
        }
        "required_verifier_unavailable" => {
            "The run has no verify binding for this required check; run `haydn revise-policy`, which the user confirms in the chat."
        }
        "regeneration_report_unavailable" => {
            "The generator printed no complete manifest; fix the generator's report output."
        }
        "regenerated_outputs_differ" => {
            "Regenerating changes committed outputs; commit the regenerated files."
        }
        "review_missing" => "No independent review covers this candidate; follow the review skill.",
        "review_pending" => {
            "The review is claimed but not recorded yet; wait for the reviewer to record it."
        }
        "review_unavailable" => {
            "The reviewer could not review the candidate; prepare a new review."
        }
        "review_independence_unverified" => {
            "The assigned review is not attested as independent; attest it with `haydn evaluate record`, which the user confirms in the chat."
        }
        "review_not_independent" => {
            "The review does not count as independent; `haydn report` says who reviewed and why. Launch the reviewer as a separate agent, from another model family for a feature or a refactor, or attest it with `haydn evaluate record`, which the user confirms in the chat."
        }
        "review_subject_unavailable" => {
            "The review covers another baseline, candidate or policy; review this candidate."
        }
        "review_packet_incomplete" => {
            "The review packet missed criteria or sources; prepare the review again."
        }
        "review_criteria_changed" => {
            "The review criteria changed since the review; review the candidate again."
        }
        "review_coverage_pending" => {
            "The review reported coverage gaps; review the uncovered parts."
        }
        "provider_approvals_missing" => {
            "No provider approvals are recorded; run `external approvals` after pushing."
        }
        "provider_head_differs" => {
            "The provider's head is not this candidate; push it and run `external approvals` again."
        }
        "reviewers_unassigned" => {
            "The change request lacks the required reviewers; ask for them at the provider."
        }
        "approvals_missing" => {
            "Required reviewers have not approved the current head; only they can approve."
        }
        "external_check_missing" => {
            "A required check has no passing result from its producer on this head; run it and observe again."
        }
        "external_check_failed" => {
            "A required check failed on this head; compare it with the base, fix what the change caused, push and observe again."
        }
        "external_check_pending" => "A required check is still running; observe again later.",
        "babysit_round_cap" => {
            "The fix rounds of the pull request are spent and a check still fails; report what is failing to the user, who decides how to go on."
        }
        "assignment_active" => {
            "A slice of this run is still being worked; integrate it or retire it before delivery."
        }
        "operator_decision_pending" => {
            "A task revision awaits the user's decision: run the command `status` names and put its request to the user in the chat."
        }
        "approved_policy_unavailable" => {
            "The run has no approved delivery policy; run `haydn revise-policy`, which the user confirms in the chat."
        }
        "target_unavailable" | "target_changed" => {
            "The target ref is missing or moved since the run opened; put the choice of how to go on to the user in the chat."
        }
        "policy_unavailable" | "policy_changed" => {
            "The policy ref is missing or moved since the run opened; put the choice of how to go on to the user in the chat."
        }
        "default_branch" => {
            "The work is on the default branch; switch this checkout to a branch of its own, for example `git switch -c task/NAME`, and keep it until delivery."
        }
        "branch_changed" => {
            "The checkout left the run's branch; switch back to it, or to a branch of its own if the run opened on the default branch."
        }
        "other_checkout" => "The work happens in another checkout; return to the run's checkout.",
        "checkout_unavailable" => {
            "The run's checkout can no longer be read; put the choice of how to go on to the user in the chat."
        }
        _ => "",
    }
}

/// The `[hooks]` table: what `haydn hook` enforces in a host session.
/// Root policy only.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HookPolicy {
    /// `false` makes every hook a silent allow.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Hold the agent from stopping while an `error` gate it can act on
    /// is unmet.
    #[serde(default = "yes")]
    pub stop: bool,
    /// Deny file edits outside the active run's admitted scope.
    #[serde(default)]
    pub scope_edits: bool,
    /// Deny `git commit` and `git push` while the candidate is undelivered.
    #[serde(default)]
    pub undelivered_commits: bool,
    /// Deny Git commands that discard work on the run's branch.
    #[serde(default = "yes")]
    pub destructive_commands: bool,
    /// Deny pushes and pull request changes the operator has not admitted.
    #[serde(default = "yes")]
    pub publish_admission: bool,
    /// Commands this repository never lets an agent run in a run's
    /// checkout, such as a deploy or a database reset.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_commands: Vec<DeniedCommand>,
    /// Rounds of checks that move nothing toward green before a plateau is
    /// named (ADR 0089). Default 3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plateau_rounds: Option<u32>,
    /// Set by discovery when the project's policy file mentions `[hooks]`
    /// and does not parse: its denials are then unknown, and the guard asks
    /// about every command (ADR 0095). A project that sets it only makes
    /// the guard stricter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreadable: Option<String>,
}

/// A command a repository forbids: its leading words, and why.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeniedCommand {
    /// The words a command starts with, such as `terraform destroy`.
    pub command: String,
    /// What to do instead; shown to the agent.
    pub reason: String,
}

fn yes() -> bool {
    true
}

impl Default for HookPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            stop: true,
            scope_edits: false,
            undelivered_commits: false,
            destructive_commands: true,
            publish_admission: true,
            deny_commands: Vec::new(),
            plateau_rounds: None,
            unreadable: None,
        }
    }
}

impl HookPolicy {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Flat rounds of checks before a plateau is named.
    pub fn plateau_rounds(&self) -> u32 {
        self.plateau_rounds.map_or(3, |rounds| rounds.clamp(2, 50))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_unmet_reason_explains_itself_in_one_line() {
        let named = [
            "metered_ceiling_reached",
            "candidate_outside_run_scope",
            "ownership_unresolved",
            "finding_unresolved",
            "finding_undisposed",
            "finding_disposition_stale",
            "case_evidence_pending",
            "suite_report_conflicts_with_exit",
            "verifier_inputs_unavailable",
            "verifier_inputs_changed",
            "isolation_below_required",
            "gate_change_unapproved",
            "gate_policy_unreadable",
            "required_verifier_unavailable",
            "review_missing",
            "review_pending",
            "review_unavailable",
            "review_independence_unverified",
            "review_not_independent",
            "review_subject_unavailable",
            "review_packet_incomplete",
            "review_criteria_changed",
            "review_coverage_pending",
            "provider_approvals_missing",
            "provider_head_differs",
            "reviewers_unassigned",
            "approvals_missing",
            "external_check_missing",
            "external_check_failed",
            "external_check_pending",
            "babysit_round_cap",
            "operator_decision_pending",
            "assignment_active",
            "approved_policy_unavailable",
            "target_unavailable",
            "target_changed",
            "policy_unavailable",
            "policy_changed",
        ];
        let generated = [
            crate::generated::Status::ReceiptMissing,
            crate::generated::Status::AttemptPending,
            crate::generated::Status::CommandUnsuccessful,
            crate::generated::Status::RegenerationReportUnavailable,
            crate::generated::Status::RegeneratedOutputsDiffer,
        ]
        .map(crate::generated::Status::as_str);
        let drift = [
            crate::worktree::Drift::DefaultBranch,
            crate::worktree::Drift::BranchChanged,
            crate::worktree::Drift::OtherCheckout,
            crate::worktree::Drift::CheckoutUnavailable,
        ]
        .map(crate::worktree::Drift::as_str);
        for reason in named.iter().chain(&generated).chain(&drift) {
            let hint = hint(reason);
            assert!(!hint.is_empty() && !hint.contains('\n'), "{reason}");
        }
        assert_eq!(hint("something_new"), "");
        let warning = GateWarning::new(
            GateClass::Verification,
            "unit".into(),
            "receipt_missing".into(),
        );
        assert_eq!(warning.hint, hint("receipt_missing"));
    }

    #[test]
    fn modes_order_off_below_warning_below_error() {
        assert!(GateMode::Off < GateMode::Warning && GateMode::Warning < GateMode::Error);
        assert_eq!(GateModes::default().mode(GateClass::Scope), GateMode::Error);
        assert_eq!(
            GateModes::default().mode(GateClass::Worktree),
            GateMode::Warning
        );
    }

    #[test]
    fn a_nested_policy_only_tightens() {
        let mut root: GateModes = toml::from_str(
            "scope = \"off\"\nfindings = \"warning\"\n\
             [[verifiers]]\nverifier = \"fmt\"\nmode = \"off\"",
        )
        .unwrap();
        let nested: GateModes = toml::from_str(
            "scope = \"warning\"\nreview = \"off\"\n\
             [[verifiers]]\nverifier = \"fmt\"\nmode = \"warning\"\n\
             [[verifiers]]\nverifier = \"lint\"\nmode = \"off\"",
        )
        .unwrap();
        let loosened = root.tighten(&nested);
        assert_eq!(root.scope, Some(GateMode::Warning));
        assert_eq!(root.findings, Some(GateMode::Warning));
        assert_eq!(root.mode(GateClass::Review), GateMode::Error);
        assert_eq!(
            root.requirement(GateClass::Verification, "fmt"),
            GateMode::Warning
        );
        assert_eq!(loosened, ["review", "verifier lint"]);
    }

    #[test]
    fn a_verifier_mode_applies_to_its_receipts_only() {
        let modes = GateModes {
            verification: Some(GateMode::Warning),
            verifiers: vec![Gate {
                verifier: "fmt".into(),
                mode: GateMode::Off,
            }],
            ..GateModes::default()
        };
        assert_eq!(
            modes.requirement(GateClass::Verification, "fmt"),
            GateMode::Off
        );
        assert_eq!(
            modes.requirement(GateClass::Verification, "test"),
            GateMode::Warning
        );
        assert_eq!(modes.requirement(GateClass::Scope, "fmt"), GateMode::Error);
    }

    #[test]
    fn unknown_gates_and_modes_are_rejected() {
        assert!(toml::from_str::<GateModes>("isolation = \"off\"").is_err());
        assert!(toml::from_str::<GateModes>("scope = \"ignore\"").is_err());
        assert!(toml::from_str::<HookPolicy>("stop = 1").is_err());
    }

    #[test]
    fn default_modes_serialize_to_nothing() {
        let modes = GateModes {
            scope: Some(GateMode::Warning),
            ..GateModes::default()
        };
        assert_eq!(
            serde_json::to_string(&modes).unwrap(),
            r#"{"scope":"warning"}"#
        );
        assert!(HookPolicy::default().is_default());
    }
}
