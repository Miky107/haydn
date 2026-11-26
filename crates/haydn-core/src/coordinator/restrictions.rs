//! Learned-restriction proposals (ADRs 0047 and 0053): recorded failures
//! with a confirmed cause support an advisory proposal for the smallest
//! mechanism that prevents them. A proposal grants nothing; the operator
//! adopts its candidate policy with `revise-policy`.

use super::evaluation::recorded_findings;
use super::*;

/// What an agent proposes after a correction.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposalInput {
    /// The applicable requirement the failures missed.
    pub requirement: String,
    /// The cause that connects the confirmed instances.
    pub cause: String,
    /// The consequence the mechanism prevents.
    pub consequence: String,
    /// The existing owner and the boundary that could eliminate or detect the error.
    pub owner: String,
    /// The repeatable route by which the mistake recurs; a single occurrence needs one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    pub mechanism: Mechanism,
    pub instances: Vec<Instance>,
    /// A policy ref that carries the proposed check; adoption revises the run to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub demonstration: Option<Demonstration>,
    /// The computable fact a `command` proposal answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fact: Option<FactCase>,
}

/// The smallest mechanism with adequate coverage.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Mechanism {
    /// Make the wrong path unavailable through the owning interface.
    OwningBoundary,
    Checker,
    RegressionTest,
    VerifierBinding,
    /// Brief guidance, for a decision that needs contextual judgment.
    Guidance,
    /// A command that answers a computable fact the model repeatedly gets wrong.
    Command,
}

impl Mechanism {
    fn needs_demonstration(self) -> bool {
        !matches!(self, Self::Guidance | Self::Command)
    }
}

/// One recorded failure or omission the proposal rests on.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    /// A run of the same repository in the same store.
    pub run_id: String,
    pub evidence: InstanceEvidence,
    pub cause: CauseStatus,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InstanceEvidence {
    /// A finding of an observed review.
    Finding { finding_id: String },
    /// A finished attempt whose command failed.
    Attempt { attempt_id: String },
}

/// Whether the proposal's cause explains the instance.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CauseStatus {
    Confirmed,
    /// Plausible but unconfirmed; kept open and not counted.
    Unconfirmed,
    /// Superficially similar with another cause; not counted.
    Different,
}

/// A known mistake the check rejects and a valid case it accepts.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Demonstration {
    /// A finished attempt of the check whose command failed on the mistake.
    pub known_failure: String,
    /// A finished attempt of the same check whose command succeeded on a valid case.
    pub valid_control: String,
}

/// The fact, the command that answers it and the trial budget of its evaluation.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FactCase {
    /// The question with one correct, computable answer.
    pub fact: String,
    /// The command whose result is the fact.
    pub command: String,
    /// Model trials the evaluation may spend, 1 to 20.
    pub budget: u32,
}

/// The grader's verdict on one model answer, against the command's result.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TrialGrade {
    Correct,
    Wrong,
    Refused,
}

/// The graded trials of a `command` proposal, from the trial runner.
#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct FactEvaluation {
    pub fact: FactCase,
    pub grades: Vec<TrialGrade>,
    pub wrong: u32,
}

/// Several comments or retries about one occurrence supply one instance.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Occurrence {
    pub run_id: String,
    /// The candidate tree the failure was observed on.
    pub subject: String,
    pub evidence: Vec<InstanceEvidence>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// Two or more confirmed occurrences.
    Recurring,
    /// One confirmed occurrence with a repeatable route and a material consequence.
    SingleCase,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct DemonstrationRecord {
    pub verifier: String,
    pub known_failure: String,
    pub failure_subject: String,
    pub valid_control: String,
    pub control_subject: String,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct CandidatePolicy {
    pub policy_tree: String,
    pub added_verifiers: Vec<String>,
    pub changed_verifiers: Vec<String>,
}

/// A recorded, advisory proposal. Its verification is recorded here; its
/// approval is a later operator policy revision.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct RestrictionProposal {
    pub proposal_id: String,
    pub request_id: String,
    pub requirement: String,
    pub cause: String,
    pub consequence: String,
    pub owner: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    pub mechanism: Mechanism,
    pub basis: Basis,
    pub occurrences: Vec<Occurrence>,
    /// Instances with a plausible but unconfirmed cause, kept open.
    pub open_instances: Vec<Instance>,
    /// Instances with a different cause, which do not count.
    pub excluded_instances: Vec<Instance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub demonstration: Option<DemonstrationRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate: Option<CandidatePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evaluation: Option<FactEvaluation>,
}

/// Whether the operator adopted a proposal.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Adoption {
    /// Verified at most; no operator policy revision adopted it.
    Advisory,
    /// The operator revised the run to the candidate policy.
    Adopted { policy_request_id: String },
    /// The proposal carries no candidate policy; adopting it is a change outside the run.
    OutsidePolicy,
}

#[derive(Clone, Serialize, JsonSchema)]
pub struct ProposalStatus {
    #[serde(flatten)]
    pub proposal: RestrictionProposal,
    pub adoption: Adoption,
}

/// A proposal of another run of the same repository, for reuse.
#[derive(Clone, Serialize, JsonSchema)]
pub struct RelatedProposal {
    pub run_id: String,
    pub proposal_id: String,
    pub requirement: String,
    pub mechanism: Mechanism,
    pub basis: Basis,
    pub adoption: Adoption,
}

#[derive(Serialize, JsonSchema)]
pub struct RestrictionReport {
    pub run_id: String,
    pub revision: String,
    pub proposals: Vec<ProposalStatus>,
    pub related: Vec<RelatedProposal>,
}

/// Record a proposal. A `command` proposal is first evaluated by the trial runner.
pub fn propose_restriction(
    context: RunContext<'_>,
    trials: &dyn TrialRunner,
    run_id: String,
    revision: String,
    request_id: String,
    proposal: ProposalInput,
) -> Result<Response> {
    validate_id(&request_id)?;
    let mut request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id),
        request_id: request_id.clone(),
        expected_revision: Some(revision),
        input: Input::ProposeRestriction {
            proposal: Box::new(proposal),
            evaluation: None,
        },
    };
    let records = context.store.read()?;
    if let Some(result) = replay(
        records.as_ref(),
        &request_id,
        &serde_json::to_string(&request)?,
    )? {
        return Ok(result);
    }
    drop(records);
    if let Request::Submit {
        input: Input::ProposeRestriction {
            proposal,
            evaluation,
        },
        ..
    } = &mut request
        && proposal.mechanism == Mechanism::Command
        && let Some(fact) = &proposal.fact
    {
        if !(1..=20).contains(&fact.budget) {
            return Ok(reject("a trial budget is 1 to 20 trials"));
        }
        let Some(grades) = trials.run(fact, fact.budget)? else {
            return Ok(refuse(
                Disposition::Pending,
                "no trial runner is configured; the model's error on this fact stays a coverage gap",
            ));
        };
        if grades.len() > fact.budget as usize {
            return Err("the trial runner exceeded the trial budget".into());
        }
        let wrong = grades
            .iter()
            .filter(|grade| **grade == TrialGrade::Wrong)
            .count() as u32;
        *evaluation = Some(FactEvaluation {
            fact: fact.clone(),
            grades,
            wrong,
        });
    }
    dispatch(context, request, None, false)
}

pub(super) fn propose(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    request_id: &str,
    input: ProposalInput,
    evaluation: Option<FactEvaluation>,
) -> Result<Response> {
    let proposal = match check(context, tx, run, request_id, input, evaluation)? {
        Ok(proposal) => proposal,
        Err(reason) => return Ok(reject(reason)),
    };
    run.restriction_proposals.push(proposal.clone());
    record_run(tx, context.clock, run, "restriction_proposed")?;
    Ok(Disposition::RestrictionProposed {
        run_id: run.id.clone(),
        decided_revision: run.revision.to_string(),
        proposal: Box::new(proposal),
    }
    .into())
}

type Checked<T> = Result<std::result::Result<T, String>>;

fn check(
    context: RunContext<'_>,
    records: &dyn Records,
    run: &Run,
    request_id: &str,
    input: ProposalInput,
    evaluation: Option<FactEvaluation>,
) -> Checked<RestrictionProposal> {
    for (name, value) in [
        ("requirement", Some(&input.requirement)),
        ("cause", Some(&input.cause)),
        ("consequence", Some(&input.consequence)),
        ("owner", Some(&input.owner)),
        ("route", input.route.as_ref()),
    ] {
        if value.is_some_and(|text| {
            text.trim().is_empty()
                || text.chars().count() > 500
                || text.chars().any(char::is_control)
        }) {
            return Ok(Err(format!(
                "proposal {name} must contain 1 to 500 printable characters"
            )));
        }
    }
    if input.instances.is_empty() || input.instances.len() > 50 {
        return Ok(Err("a proposal names 1 to 50 instances".into()));
    }
    let mut occurrences: Vec<Occurrence> = Vec::new();
    let (mut open_instances, mut excluded_instances) = (Vec::new(), Vec::new());
    for instance in input.instances {
        let subject = match failure_subject(records, run, &instance)? {
            Ok(subject) => subject,
            Err(reason) => return Ok(Err(reason)),
        };
        match instance.cause {
            CauseStatus::Unconfirmed => open_instances.push(instance),
            CauseStatus::Different => excluded_instances.push(instance),
            CauseStatus::Confirmed => match occurrences
                .iter_mut()
                .find(|seen| seen.run_id == instance.run_id && seen.subject == subject)
            {
                Some(seen) => {
                    if !seen.evidence.contains(&instance.evidence) {
                        seen.evidence.push(instance.evidence);
                    }
                }
                None => occurrences.push(Occurrence {
                    run_id: instance.run_id,
                    subject,
                    evidence: vec![instance.evidence],
                }),
            },
        }
    }
    let basis = match (occurrences.len(), &input.route) {
        (0, _) => {
            return Ok(Err(
                "no instance has a confirmed cause; keep the correction scoped to its task".into(),
            ));
        }
        (1, None) => {
            return Ok(Err(
                "a single occurrence supports a proposal only with a repeatable route".into(),
            ));
        }
        (1, Some(_)) => Basis::SingleCase,
        _ => Basis::Recurring,
    };
    let demonstration = match &input.demonstration {
        Some(demonstration) => match demonstrated(run, demonstration) {
            Ok(record) => Some(record),
            Err(reason) => return Ok(Err(reason)),
        },
        None if input.mechanism.needs_demonstration() => {
            return Ok(Err(
                "this mechanism needs a demonstration with a known failure and a valid control"
                    .into(),
            ));
        }
        None => None,
    };
    let candidate = match &input.candidate_policy {
        Some(policy_ref) => match candidate(context, run, policy_ref, demonstration.as_ref())? {
            Ok(candidate) => Some(candidate),
            Err(reason) => return Ok(Err(reason)),
        },
        None if input.mechanism == Mechanism::VerifierBinding => {
            return Ok(Err(
                "a verifier binding proposal needs a candidate policy".into()
            ));
        }
        None => None,
    };
    let evaluation = match (input.mechanism, &input.fact, evaluation) {
        (Mechanism::Command, None, _) => {
            return Ok(Err("a command proposal names the fact it answers".into()));
        }
        (Mechanism::Command, Some(_), None) => {
            return Ok(Err(
                "a command proposal is evaluated through propose-restriction".into(),
            ));
        }
        (Mechanism::Command, Some(_), Some(evaluation)) if evaluation.wrong < 2 => {
            return Ok(Err(format!(
                "the model got the fact wrong in {} of {} trials; a command needs a repeated error",
                evaluation.wrong,
                evaluation.grades.len()
            )));
        }
        (Mechanism::Command, Some(_), evaluation) => evaluation,
        (_, Some(_), _) => return Ok(Err("only a command proposal names a fact".into())),
        (_, None, _) => None,
    };
    Ok(Ok(RestrictionProposal {
        proposal_id: context.ids.new_id(),
        request_id: request_id.to_owned(),
        requirement: input.requirement,
        cause: input.cause,
        consequence: input.consequence,
        owner: input.owner,
        route: input.route,
        mechanism: input.mechanism,
        basis,
        occurrences,
        open_instances,
        excluded_instances,
        demonstration,
        candidate,
        evaluation,
    }))
}

/// The candidate tree an instance's failure was observed on.
fn failure_subject(records: &dyn Records, run: &Run, instance: &Instance) -> Checked<String> {
    let loaded;
    let source = if instance.run_id == run.id {
        run
    } else {
        loaded = match load_run(records, &instance.run_id)? {
            Some(other) if other.repository == run.repository => other,
            Some(_) => return Ok(Err("an instance run belongs to another repository".into())),
            None => return Ok(Err("an instance names an unknown run".into())),
        };
        &loaded
    };
    Ok(match &instance.evidence {
        InstanceEvidence::Finding { finding_id } => recorded_findings(source)
            .into_iter()
            .find(|found| found.id == *finding_id)
            .map(|found| found.subject.to_owned())
            .ok_or_else(|| format!("run {} records no finding {finding_id}", source.id)),
        InstanceEvidence::Attempt { attempt_id } => source
            .attempts
            .iter()
            .find(|attempt| attempt.id == *attempt_id && failed(attempt))
            .map(|attempt| attempt.subject.clone())
            .ok_or_else(|| format!("run {} records no failed attempt {attempt_id}", source.id)),
    })
}

fn outcome(attempt: &Attempt) -> Option<Outcome> {
    (attempt.disposition == AttemptState::Finished).then_some(attempt.receipt.as_ref()?.outcome)
}

fn failed(attempt: &Attempt) -> bool {
    matches!(
        outcome(attempt),
        Some(Outcome::CommandFailed | Outcome::DeadlineExceeded)
    )
}

fn demonstrated(
    run: &Run,
    demonstration: &Demonstration,
) -> std::result::Result<DemonstrationRecord, String> {
    let find = |id: &str| run.attempts.iter().find(|attempt| attempt.id == id);
    let (Some(failure), Some(control)) = (
        find(&demonstration.known_failure),
        find(&demonstration.valid_control),
    ) else {
        return Err("a demonstration names attempts of this run".into());
    };
    if failure.binding != control.binding {
        return Err("the known failure and the valid control ran different checks".into());
    }
    if outcome(failure) != Some(Outcome::CommandFailed) {
        return Err("the known failure's check did not fail".into());
    }
    if outcome(control) != Some(Outcome::CommandSucceeded) {
        return Err("the valid control's check did not succeed".into());
    }
    if failure.subject == control.subject {
        return Err("the known failure and the valid control share a subject".into());
    }
    Ok(DemonstrationRecord {
        verifier: failure.binding.id.clone(),
        known_failure: failure.id.clone(),
        failure_subject: failure.subject.clone(),
        valid_control: control.id.clone(),
        control_subject: control.subject.clone(),
    })
}

fn candidate(
    context: RunContext<'_>,
    run: &Run,
    policy_ref: &str,
    demonstration: Option<&DemonstrationRecord>,
) -> Checked<CandidatePolicy> {
    let repo = repository_for_run(context.repositories, run)?;
    let policy_tree = repo.tree(policy_ref)?;
    if policy_tree == run.policy_tree {
        return Ok(Err(
            "the candidate policy is the run's current policy".into()
        ));
    }
    let discovery = policy_on_tree(
        repo.as_ref(),
        &policy_tree,
        &run.scope,
        &run.instruction_files,
    )?;
    if let Some(demonstration) = demonstration {
        let ran = run
            .attempts
            .iter()
            .find(|attempt| attempt.id == demonstration.known_failure)
            .map(|attempt| &attempt.binding);
        if !discovery
            .verifications
            .iter()
            .any(|binding| ran.is_some_and(|ran| ran.id == binding.id && ran.argv == binding.argv))
        {
            return Ok(Err(
                "the candidate policy does not declare the demonstrated check".into(),
            ));
        }
    }
    let (mut added_verifiers, mut changed_verifiers) = (Vec::new(), Vec::new());
    for binding in &discovery.verifications {
        match run.bindings.iter().find(|old| old.id == binding.id) {
            None => added_verifiers.push(binding.id.clone()),
            Some(old) if old != binding => changed_verifiers.push(binding.id.clone()),
            Some(_) => {}
        }
    }
    Ok(Ok(CandidatePolicy {
        policy_tree,
        added_verifiers,
        changed_verifiers,
    }))
}

fn adoption(run: &Run, proposal: &RestrictionProposal) -> Adoption {
    let Some(candidate) = &proposal.candidate else {
        return Adoption::OutsidePolicy;
    };
    run.policy_revisions
        .iter()
        .find_map(|revision| revision.adopted(&candidate.policy_tree))
        .map_or(Adoption::Advisory, |request_id| Adoption::Adopted {
            policy_request_id: request_id.to_owned(),
        })
}

pub(super) fn report(records: &dyn Records, run: Run) -> Result<RestrictionReport> {
    let mut related = Vec::new();
    for (id, state) in records.runs()? {
        if id == run.id {
            continue;
        }
        let other: Run = serde_json::from_str(&state)?;
        if other.repository != run.repository {
            continue;
        }
        related.extend(
            other
                .restriction_proposals
                .iter()
                .map(|proposal| RelatedProposal {
                    run_id: other.id.clone(),
                    proposal_id: proposal.proposal_id.clone(),
                    requirement: proposal.requirement.clone(),
                    mechanism: proposal.mechanism,
                    basis: proposal.basis,
                    adoption: adoption(&other, proposal),
                }),
        );
    }
    Ok(RestrictionReport {
        proposals: run
            .restriction_proposals
            .iter()
            .map(|proposal| ProposalStatus {
                adoption: adoption(&run, proposal),
                proposal: proposal.clone(),
            })
            .collect(),
        run_id: run.id,
        revision: run.revision.to_string(),
        related,
    })
}
