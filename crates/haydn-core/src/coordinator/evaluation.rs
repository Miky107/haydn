use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::{
    Result,
    independence::{self, ReviewIdentity, RunKind, Standing},
    protocol,
    review::{self, Finding, Manifest, Packet, ReviewDraft},
};

mod rounds;
pub use rounds::{Escalation, Marked, ProtocolSummary, qualify_reviewer, seeded_assignment};
pub(super) use rounds::{
    blockers as protocol_blockers, cannot_verify_open, hint as protocol_hint,
    never_qualified as unqualified_reviewer,
};

use super::ports::{Operator, RunContext};
use super::request::Request;
use super::{
    Disposition, Response, Run, load_run, record_request, record_run, refuse, reject, replay,
    repository_for_run, response::Assignment, validate_id,
};

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct Evaluation {
    pub(super) id: String,
    pub(super) subject: String,
    packet: Manifest,
    /// The packet was released for an independent review through `evaluate prepare`.
    /// Older stores name this field `native`; an obsolete `role_prompt_version` field is ignored.
    #[serde(default, alias = "native", skip_serializing_if = "std::ops::Not::not")]
    assigned: bool,
    state: EvaluationState,
    observation: Option<Observation>,
    /// The hash of the packet as released; a delegation must carry it (ADR 0098).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    packet_hash: Option<String>,
    /// When the packet was released, so only a later delegation answers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prepared_ms: Option<u64>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
enum Observation {
    Reviewed {
        review: ReviewDraft,
        independence: Independence,
        /// Who reviewed and who implemented, from the events recorded when
        /// the review was; never from the submission (ADR 0074).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity: Option<Box<ReviewIdentity>>,
        /// What the round recorded: its marks, models and reviewer key (ADR 0098).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        protocol: Option<Box<rounds::RoundState>>,
    },
    Unavailable {
        reason: String,
    },
}

/// Whether the review was independent, and on whose word.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(super) enum Independence {
    OperatorAttested {
        attestation: ReviewerAttestation,
    },
    /// The session's hooks recorded the delegation of an agent of this role
    /// after the packet existed (ADR 0076). It shows an agent was launched
    /// to answer, not what it saw.
    Delegated {
        agent: String,
        /// The host's session that delegated.
        session: String,
        /// The key of the recorded event, so one launch answers once.
        event: String,
    },
    Unverified,
    /// The events show no delegation carrying the packet's hash: the brief
    /// was altered or never sent. The review is kept and does not count.
    Altered {
        reason: String,
    },
}

impl Independence {
    /// Whether something other than the author's own word backs it.
    pub(super) fn is_verified(&self) -> bool {
        !matches!(self, Self::Unverified | Self::Altered { .. })
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum EvaluationState {
    Claimed,
    Observed,
    Unavailable,
}

impl Evaluation {
    pub(super) fn retire_pending(&mut self, reason: &str) {
        if self.state == EvaluationState::Claimed {
            self.state = EvaluationState::Unavailable;
            self.observation = Some(Observation::Unavailable {
                reason: reason.to_owned(),
            });
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewSubmission {
    schema_version: u32,
    assignment_id: String,
    /// Opaque until the packet validates it; recorded verbatim for replay.
    review: Box<RawValue>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReviewerAttestation {
    /// Opaque identifier of the session that produced the review, recorded as given.
    pub session: String,
    /// Opaque evidence locator for that session, recorded as given.
    pub evidence: String,
    /// Optional opaque label supplied by the caller (for example a digest of the
    /// instructions the reviewer received). Recorded, never interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

pub fn prepare_review(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: &str,
    subject: &str,
    request_id: &str,
) -> Result<Response> {
    validate_id(request_id)?;
    let payload = serde_json::to_string(&Request::PrepareReview {
        schema_version: 1,
        run_id: run_id.to_owned(),
        request_id: request_id.to_owned(),
        subject: subject.to_owned(),
    })?;
    let conn = context.store.read()?;
    if let Some(result) = replay(conn.as_ref(), request_id, &payload)? {
        return Ok(result);
    }
    operator.require_available()?;
    let run = load_run(conn.as_ref(), run_id)?.ok_or("unknown run")?;
    let repo = repository_for_run(context.repositories, &run)?;
    let subject = repo.tree(subject)?;
    let upto = run.evaluations.len();
    let packet = prepare_review_packet(context, &run, &subject, upto)?;
    let manifest = packet.manifest();
    let schema = review::draft07_schema();
    let round = rounds::reviews(&run, upto).len() as u32 + 1;
    if round > protocol::policy::LAST_ROUND {
        return Ok(reject(format!(
            "review round {round} exceeds the {} rounds a review ever takes; decide the open findings",
            protocol::policy::LAST_ROUND
        )));
    }
    let stopped = rounds::escalated(&run, upto);
    // Past the cap, or after the loop escalated, only the user continues.
    let beyond = round > protocol::policy::MAX_ROUNDS || !stopped.is_empty();
    let advice = protocol::tier_advice(round);
    let repository = run
        .repository
        .file_name()
        .unwrap_or(run.repository.as_os_str())
        .to_string_lossy();
    let mut scope = manifest
        .scope
        .iter()
        .take(3)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if manifest.scope.len() > 3 {
        scope.push_str(&format!(" and {} more paths", manifest.scope.len() - 3));
    }
    if scope.is_empty() {
        scope = "the repository".to_owned();
    }
    let snapshot = subject.get(..12).unwrap_or(&subject);
    let mut presentation = format!(
        "Start an independent code review of {repository} (round {round}, snapshot {snapshot})? \
         Scope: {scope}. Approving shares the scoped changes and supporting evidence with a reviewer. \
         Declining keeps this review pending."
    );
    if beyond {
        presentation.push_str(&format!(
            "\nThe review loop stopped: {} rounds is the cap{}. Continue only if you decide to.",
            protocol::policy::MAX_ROUNDS,
            if stopped.is_empty() {
                String::new()
            } else {
                format!(", and a blocker persisted ({})", stopped.join(", "))
            },
        ));
    }
    let binding = serde_json::to_string(&(&run.id, packet.brief_hash()))?;
    if !operator.confirm_bound(
        &presentation,
        if beyond { "continue" } else { "review" },
        &binding,
    )? {
        return Ok(refuse(
            Disposition::Declined,
            "review packet release declined",
        ));
    }
    drop(conn);
    let tx = context.store.begin()?;
    if let Some(result) = replay(tx.as_ref(), request_id, &payload)? {
        return Ok(result);
    }
    let mut current = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    if current.revision != run.revision {
        return Ok(refuse(
            Disposition::Stale,
            "run changed before packet release",
        ));
    }
    let id = context.ids.new_id();
    current.evaluations.push(Evaluation {
        id: id.clone(),
        subject,
        packet: manifest,
        assigned: true,
        state: EvaluationState::Claimed,
        observation: None,
        packet_hash: packet.brief_hash().map(str::to_owned),
        prepared_ms: Some(context.clock.now_ms()),
    });
    record_run(
        tx.as_ref(),
        context.clock,
        &mut current,
        "evaluation_claimed",
    )?;
    let claim = |assignment| Disposition::EvaluationClaimed {
        run_id: run_id.to_owned(),
        evaluation_id: id.clone(),
        decided_revision: current.revision.to_string(),
        assignment,
        round,
        advice: advice.clone(),
    };
    record_request(tx.as_ref(), request_id, &payload, &claim(None).into())?;
    tx.commit()?;
    Ok(Response::from(claim(Some(Assignment {
        schema_version: 1,
        assignment_id: id.clone(),
        packet,
        review_schema: schema,
    }))))
}

pub fn record_review(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: &str,
    request_id: &str,
    submission: ReviewSubmission,
    attestation: Option<ReviewerAttestation>,
    role_digest: &dyn Fn(&str) -> Option<String>,
) -> Result<Response> {
    validate_id(request_id)?;
    validate_id(&submission.assignment_id)?;
    if submission.schema_version != 1 {
        return Ok(refuse(
            Disposition::Unsupported,
            "unsupported review return version",
        ));
    }
    let payload = serde_json::to_string(&Request::RecordReview {
        schema_version: 1,
        run_id: run_id.to_owned(),
        request_id: request_id.to_owned(),
        assignment_id: submission.assignment_id.clone(),
        review: submission.review.get().to_owned(),
        attestation: attestation.clone(),
    })?;
    let conn = context.store.read()?;
    if let Some(result) = replay(conn.as_ref(), request_id, &payload)? {
        return Ok(result);
    }
    let run = load_run(conn.as_ref(), run_id)?.ok_or("unknown run")?;
    let index = run
        .evaluations
        .iter()
        .position(|evaluation| evaluation.assigned && evaluation.id == submission.assignment_id)
        .ok_or("unknown review assignment")?;
    let assigned = &run.evaluations[index];
    if assigned.state != EvaluationState::Claimed {
        return Ok(refuse(Disposition::Stale, "review assignment is closed"));
    }
    let packet = prepare_review_packet(context, &run, &assigned.subject, index)?;
    if packet.manifest() != assigned.packet
        || assigned
            .packet_hash
            .as_deref()
            .is_some_and(|hash| packet.brief_hash() != Some(hash))
    {
        return Ok(refuse(
            Disposition::Stale,
            "review assignment no longer matches the run",
        ));
    }
    let review = packet.validate(submission.review.get().as_bytes())?;
    let events = conn.run_events(run_id)?;
    let brief = assigned
        .packet_hash
        .as_deref()
        .map_or(rounds::Brief::Carried, |hash| {
            rounds::brief_sent(&events, hash, assigned.prepared_ms.unwrap_or(0))
        });
    let brief_sent = brief != rounds::Brief::Altered;
    let identity = {
        let identity = independence::identify(
            events
                .iter()
                .map(|held| (held.session.as_str(), &held.event)),
        );
        identity.known().then(|| Box::new(identity))
    };
    let independence = if let Some(attestation) = attestation {
        for value in [&attestation.session, &attestation.evidence]
            .into_iter()
            .chain(attestation.reference.as_ref())
        {
            if value.trim().is_empty() || value.len() > 1024 || value.chars().any(char::is_control)
            {
                return Err("invalid reviewer attestation".into());
            }
        }
        let presentation = format!(
            "Attest that this review was performed independently of the implementer, from this packet only?\nAssignment: {}\nSubject: {}\nReviewer session: {:?}\nReviewer evidence: {:?}\nReviewer reference: {:?}\nReview: {}",
            assigned.id,
            assigned.subject,
            attestation.session,
            attestation.evidence,
            attestation.reference.as_deref().unwrap_or("none"),
            serde_json::to_string(&review)?
        );
        if !operator.confirm(&presentation, "attest")? {
            return Ok(refuse(
                Disposition::Declined,
                "independence attestation declined",
            ));
        }
        Independence::OperatorAttested { attestation }
    } else if identity
        .as_ref()
        .is_some_and(|held| held.reviewer.is_some())
        && !brief_sent
    {
        Independence::Altered {
            reason: "not independent: brief altered or missing".to_owned(),
        }
    } else {
        Independence::Unverified
    };
    let (state, summary) = rounds::admit(
        context,
        &run,
        index,
        &packet,
        &review,
        &events,
        identity.as_deref(),
        role_digest,
        brief == rounds::Brief::Unreported,
    )?;
    drop(conn);
    let tx = context.store.begin()?;
    if let Some(result) = replay(tx.as_ref(), request_id, &payload)? {
        return Ok(result);
    }
    let mut current = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    if current.revision != run.revision {
        return Ok(refuse(
            Disposition::Stale,
            "run changed before review admission",
        ));
    }
    let assigned = &mut current.evaluations[index];
    assigned.state = EvaluationState::Observed;
    assigned.observation = Some(Observation::Reviewed {
        review,
        independence: independence.clone(),
        identity,
        protocol: Some(Box::new(state)),
    });
    record_run(
        tx.as_ref(),
        context.clock,
        &mut current,
        "evaluation_observation_recorded",
    )?;
    let result = Response::from(Disposition::EvaluationRecorded {
        run_id: run_id.to_owned(),
        evaluation_id: submission.assignment_id,
        decided_revision: current.revision.to_string(),
        independence,
        protocol: Some(summary),
    });
    record_request(tx.as_ref(), request_id, &payload, &result)?;
    tx.commit()?;
    Ok(result)
}

pub(super) fn prepare_packet(context: RunContext<'_>, run: &Run, subject: &str) -> Result<Packet> {
    let repo = repository_for_run(context.repositories, run)?;
    let paths = review_criteria_paths(run).into_iter().collect::<Vec<_>>();
    let packet = Packet::prepare(
        repo.as_ref(),
        &run.baseline,
        subject,
        &run.policy_tree,
        &run.scope,
        &paths,
        super::lever_gate::features(run, subject),
    )?
    .with_playbooks(run.playbooks.clone());
    if serde_json::to_vec(&packet)?.len() > 256 * 1024 {
        return Err("review packet exceeds 256 KiB, use a narrower candidate scope".into());
    }
    Ok(packet)
}

/// The packet of an assigned review of `subject`, sealed with its hash: a
/// re-review round also carries the findings to mark and only the fix's changes.
fn prepare_review_packet(
    context: RunContext<'_>,
    run: &Run,
    subject: &str,
    upto: usize,
) -> Result<Packet> {
    let mut packet = prepare_packet(context, run, subject)?;
    if let Some(last) = rounds::reviews(run, upto).last() {
        let repo = repository_for_run(context.repositories, run)?;
        let changes = repo.changes(&last.evaluation.subject, subject)?;
        if let Some(brief) = rounds::brief(run, upto, subject, changes) {
            packet = packet.with_round(brief);
        }
    }
    let packet = packet.sealed()?;
    if serde_json::to_vec(&packet)?.len() > 256 * 1024 {
        return Err("review packet exceeds 256 KiB, use a narrower candidate scope".into());
    }
    Ok(packet)
}

pub(super) fn review_criteria_paths(run: &Run) -> BTreeSet<&str> {
    run.policy_sources
        .iter()
        .map(String::as_str)
        .chain(
            run.bindings
                .iter()
                .map(|binding| binding.criterion.split('#').next().unwrap_or("")),
        )
        .collect()
}

pub(super) fn review_for_delivery<'a>(
    run: &'a Run,
    subject: &str,
) -> std::result::Result<&'a str, &'static str> {
    let evaluation = run
        .evaluations
        .iter()
        .rev()
        .find(|evaluation| evaluation.subject == subject)
        .ok_or("review_missing")?;
    match evaluation.state {
        EvaluationState::Claimed => return Err("review_pending"),
        EvaluationState::Unavailable => return Err("review_unavailable"),
        EvaluationState::Observed => {}
    }
    let Some(Observation::Reviewed {
        review,
        independence,
        identity,
        ..
    }) = &evaluation.observation
    else {
        return Err("review_unavailable");
    };
    if matches!(independence, Independence::Altered { .. }) {
        return Err("review_brief_altered");
    }
    if !matches!(independence, Independence::OperatorAttested { .. }) {
        // Without an operator's word, the events decide (ADR 0074).
        match identity {
            Some(identity) => {
                if let Standing::Not(_) = independence::judge(identity, run_kind(run)) {
                    return Err("review_not_independent");
                }
            }
            None if evaluation.assigned => return Err("review_independence_unverified"),
            None => {}
        }
    }
    let packet = &evaluation.packet;
    if packet.baseline != run.baseline
        || packet.candidate != subject
        || packet.policy_tree != run.policy_tree
    {
        return Err("review_subject_unavailable");
    }
    if packet.criteria.is_empty()
        || packet.sources.is_empty()
        || !packet.criteria.iter().all(|entry| entry.available)
        || !packet.sources.iter().all(|entry| entry.available)
    {
        return Err("review_packet_incomplete");
    }
    let packet_criteria: BTreeSet<_> = packet
        .criteria
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    if packet_criteria != review_criteria_paths(run) {
        return Err("review_criteria_changed");
    }
    if !review.coverage_gaps.is_empty() {
        return Err("review_coverage_pending");
    }
    Ok(&evaluation.id)
}

/// The verdict an independent reviewer gave a driver feature on `subject`,
/// when the packet they judged held the very end state and evidence
/// (`digest`) the run has now. Only a packet released through
/// `evaluate prepare` and attested independent counts.
pub(super) fn verdict_for(
    run: &Run,
    subject: &str,
    feature: &str,
    digest: &str,
) -> Option<crate::levers::Verdict> {
    run.evaluations
        .iter()
        .rev()
        .filter(|evaluation| {
            evaluation.subject == subject
                && evaluation.assigned
                && evaluation.state == EvaluationState::Observed
                && evaluation
                    .packet
                    .features
                    .iter()
                    .any(|entry| entry.feature == feature && entry.digest == digest)
        })
        .find_map(|evaluation| match &evaluation.observation {
            Some(Observation::Reviewed {
                review,
                independence: Independence::OperatorAttested { .. },
                ..
            }) => review
                .verdicts
                .iter()
                .find(|verdict| verdict.feature() == feature)
                .map(|verdict| verdict.verdict()),
            _ => None,
        })
}

/// What kind of work the run declared at its start, as the independence
/// judgment reads it.
pub(super) fn run_kind(run: &Run) -> Option<RunKind> {
    use crate::kinds::WorkKind;
    run.kind.map(|kind| match kind {
        WorkKind::Bugfix => RunKind::Bugfix,
        WorkKind::Feature => RunKind::Feature,
        WorkKind::Refactor => RunKind::Refactor,
        WorkKind::Perf => RunKind::Perf,
        WorkKind::Oneliner => RunKind::Oneliner,
    })
}

/// What a report says about who reviewed the run's `subject` (the latest
/// reviewed tree when none is given) and whether it counts.
pub(super) fn independence_text(run: &Run, subject: Option<&str>) -> Option<String> {
    let evaluation = run.evaluations.iter().rev().find(|evaluation| {
        evaluation.state == EvaluationState::Observed
            && subject.is_none_or(|subject| evaluation.subject == subject)
    })?;
    let Some(Observation::Reviewed {
        independence,
        identity,
        protocol,
        ..
    }) = &evaluation.observation
    else {
        return None;
    };
    let label = if protocol
        .as_ref()
        .is_some_and(|state| state.brief_unverified)
    {
        format!(" ({})", rounds::UNVERIFIED_BRIEF)
    } else {
        String::new()
    };
    let attested = matches!(independence, Independence::OperatorAttested { .. });
    let described = identity
        .as_ref()
        .map(|identity| independence::describe(identity, run_kind(run)));
    let text: String = match (attested, described) {
        (true, _) => {
            "Independent review: the operator attested that the review was independent.".to_owned()
        }
        (false, Some(text)) => match identity
            .as_ref()
            .map(|identity| independence::judge(identity, run_kind(run)))
        {
            Some(Standing::Not(_)) => format!("BLOCKED: independent review. {text}"),
            _ => format!("Independent review: {text}"),
        },
        (false, None) => {
            "BLOCKED: independent review. No events say who reviewed or who implemented, so only an attestation, which the user confirms in the chat, can show it was independent.".to_owned()
        }
    };
    Some(format!("{text}{label}"))
}

/// A finding of an observed review, named `<evaluation id>.<n>`.
pub(super) struct RecordedFinding<'a> {
    pub(super) id: String,
    pub(super) evaluation_id: &'a str,
    pub(super) subject: &'a str,
    pub(super) finding: &'a Finding,
    /// The criteria of the packet the reviewer judged against.
    pub(super) criteria: Vec<&'a str>,
    /// An interrogation's break that stays: a criterion holds delivery, not
    /// the finding's disposition.
    pub(super) by_criterion: bool,
}

/// The observed review of an evaluation: its subject and draft.
pub(super) fn reviewed<'a>(
    run: &'a Run,
    evaluation_id: &str,
) -> Option<(&'a str, &'a ReviewDraft)> {
    run.evaluations
        .iter()
        .filter(|evaluation| {
            evaluation.id == evaluation_id && evaluation.state == EvaluationState::Observed
        })
        .find_map(|evaluation| match &evaluation.observation {
            Some(Observation::Reviewed { review, .. }) => {
                Some((evaluation.subject.as_str(), review))
            }
            _ => None,
        })
}

pub(super) fn recorded_findings(run: &Run) -> Vec<RecordedFinding<'_>> {
    let mut found = reviewed_findings(run);
    found.extend(super::interrogation::findings(run));
    found
}

fn reviewed_findings(run: &Run) -> Vec<RecordedFinding<'_>> {
    run.evaluations
        .iter()
        .filter_map(|evaluation| {
            reviewed(run, &evaluation.id).map(|(subject, review)| (evaluation, subject, review))
        })
        .flat_map(|(evaluation, subject, review)| {
            review
                .findings
                .iter()
                .enumerate()
                .map(move |(index, finding)| RecordedFinding {
                    id: format!("{}.{}", evaluation.id, index + 1),
                    evaluation_id: &evaluation.id,
                    subject,
                    finding,
                    criteria: evaluation
                        .packet
                        .criteria
                        .iter()
                        .map(|criterion| criterion.path.as_str())
                        .collect(),
                    by_criterion: false,
                })
        })
        .collect()
}
