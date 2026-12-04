//! The review protocol over a run (ADR 0098): what each round recorded,
//! how the ledger of findings stands, what holds delivery, and who is
//! qualified to approve. The decisions are pure and live in
//! [`crate::protocol`]; this module gathers their facts from the run and
//! its recorded events.

use std::collections::BTreeMap;

use crate::detect::{CheckResult, EntryKind, Observation as Seen};
use crate::protocol::{
    self, Carry, Decision, Next, Qualification, QualificationKey, Qualified, Round, Ruling,
    Severity, Status, Tracked,
};
use crate::review::{PreviousFinding, RoundBrief};

use super::super::ports::{Records, RunContext, SessionRecord};
use super::{
    Evaluation, EvaluationState, Independence, Observation, ReviewDraft, Run, repository_for_run,
};
use crate::Result;
use crate::independence::ReviewIdentity;
use crate::review::Packet;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What one review round recorded beyond the review itself.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct RoundState {
    pub(super) round: u32,
    /// Each previous finding the round marked: what the reviewer claimed
    /// and what Haydn's check of the trees left standing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) carried: Vec<CarryState>,
    /// The models whose edits made the fix this round reviewed, from the
    /// session's events.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) models: Vec<String>,
    /// Who reviewed, as a qualification is keyed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reviewer: Option<QualificationKey>,
    /// Findings this round stopped the loop for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) escalated: Vec<String>,
    /// The host does not report delegated prompts, so the brief was not seen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) brief_unverified: bool,
    pub(super) recorded_ms: u64,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct CarryState {
    pub(super) finding: String,
    pub(super) claimed: Status,
    pub(super) status: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) severity: Option<Severity>,
}

/// One observed review of an assigned packet, in the order recorded.
pub(super) struct Reviewed<'a> {
    pub(super) evaluation: &'a Evaluation,
    pub(super) review: &'a ReviewDraft,
    pub(super) state: Option<&'a RoundState>,
    pub(super) independence: &'a Independence,
}

/// The assigned reviews observed among the first `upto` evaluations.
pub(super) fn reviews(run: &Run, upto: usize) -> Vec<Reviewed<'_>> {
    run.evaluations
        .iter()
        .take(upto)
        .filter(|evaluation| evaluation.assigned && evaluation.state == EvaluationState::Observed)
        .filter_map(|evaluation| match &evaluation.observation {
            Some(Observation::Reviewed {
                review,
                protocol,
                independence,
                ..
            }) => Some(Reviewed {
                evaluation,
                review,
                state: protocol.as_deref(),
                independence,
            }),
            _ => None,
        })
        .collect()
}

pub(super) fn finding_id(evaluation: &str, index: usize) -> String {
    format!("{evaluation}.{}", index + 1)
}

pub(super) fn item_id(evaluation: &str, index: usize) -> String {
    format!("{evaluation}.cv{}", index + 1)
}

fn rounds_of(reviews: &[Reviewed<'_>]) -> Vec<Round> {
    reviews
        .iter()
        .map(|reviewed| Round {
            found: reviewed
                .review
                .findings
                .iter()
                .enumerate()
                .map(|(index, finding)| Tracked {
                    id: finding_id(&reviewed.evaluation.id, index),
                    severity: finding.severity(),
                    blocks: finding.blocks(),
                })
                .collect(),
            carried: reviewed
                .state
                .map(|state| {
                    state
                        .carried
                        .iter()
                        .map(|carried| Carry {
                            finding: carried.finding.clone(),
                            status: carried.status,
                            severity: carried.severity,
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
        .collect()
}

/// Whether a finding was settled by a disposition that needs evidence.
fn disposed(run: &Run, id: &str) -> bool {
    !matches!(
        super::super::findings::disposition(run, id),
        None | Some(super::super::findings::FindingDisposition::Unresolved { .. })
    )
}

/// The findings of earlier rounds a re-review must mark: not resolved and
/// not settled by a disposition.
pub(super) fn previous_findings(run: &Run, upto: usize) -> Vec<PreviousFinding> {
    let reviews = reviews(run, upto);
    let standings = protocol::fold(&rounds_of(&reviews));
    let mut found = Vec::new();
    for reviewed in &reviews {
        for (index, finding) in reviewed.review.findings.iter().enumerate() {
            let id = finding_id(&reviewed.evaluation.id, index);
            let Some(standing) = standings.iter().find(|standing| standing.id == id) else {
                continue;
            };
            if standing.status == Status::Resolved || disposed(run, &id) {
                continue;
            }
            let (_, path, start_line, end_line) = finding.range();
            found.push(PreviousFinding {
                id,
                title: finding.title().to_owned(),
                path: path.to_owned(),
                start_line,
                end_line,
                severity: standing.now,
                blocks: standing.blocks,
            });
        }
    }
    found
}

/// What the next round of a review is: the round brief of a re-review.
pub(super) fn brief(
    run: &Run,
    upto: usize,
    subject: &str,
    changes: Vec<crate::repository::Change>,
) -> Option<RoundBrief> {
    let reviews = reviews(run, upto);
    let last = reviews.last()?;
    Some(RoundBrief {
        round: reviews.len() as u32 + 1,
        previous: previous_findings(run, upto),
        fix_from: last.evaluation.subject.clone(),
        fix_changes: if last.evaluation.subject == subject {
            Vec::new()
        } else {
            changes
        },
    })
}

/// What the launches of a reviewer after the release say about its brief.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Brief {
    /// A launch carried the packet's hash.
    Carried,
    /// Launches reported their prompt and none carried it.
    Altered,
    /// Launches, but the host does not report prompts: the brief cannot be seen.
    Unreported,
}

/// The label the operator asked for, word for word. The core keeps one word
/// of it (ADR 0051 lists it among the AI terms) out of its own source.
pub(super) const UNVERIFIED_BRIEF: &str = concat!(
    "brief unverified: host does not report sub",
    "agent prompts"
);

pub(super) fn brief_sent(events: &[SessionRecord], hash: &str, since_ms: u64) -> Brief {
    let mut reported = false;
    let mut launched = false;
    for held in events.iter().filter(|held| held.event.at_ms >= since_ms) {
        let Seen::Agent {
            subagent_type: Some(role),
            packet_hashes,
            prompt_reported,
            ..
        } = &held.event.observation
        else {
            continue;
        };
        if !crate::independence::reviews(role) {
            continue;
        }
        launched = true;
        if packet_hashes.iter().any(|seen| seen == hash) {
            return Brief::Carried;
        }
        reported |= prompt_reported;
    }
    if launched && !reported {
        Brief::Unreported
    } else {
        Brief::Altered
    }
}

/// The models whose edits fell in `(from_ms, to_ms]`, in first-seen order.
pub(super) fn models_between(events: &[SessionRecord], from_ms: u64, to_ms: u64) -> Vec<String> {
    let model_of_session = |session: &str| {
        events
            .iter()
            .rev()
            .find_map(|held| match &held.event.observation {
                Seen::Model { model } if held.session == session => Some(model.clone()),
                _ => None,
            })
    };
    let model_of_agent = |agent: &str| {
        events
            .iter()
            .rev()
            .find_map(|held| match &held.event.observation {
                Seen::Agent {
                    call: Some(call),
                    model: Some(model),
                    ..
                } if call == agent => Some(model.clone()),
                _ => None,
            })
    };
    let mut models: Vec<String> = Vec::new();
    for held in events {
        let Seen::Edit { agent, .. } = &held.event.observation else {
            continue;
        };
        if held.event.at_ms <= from_ms || held.event.at_ms > to_ms {
            continue;
        }
        let model = match agent {
            Some(agent) => model_of_agent(agent),
            None => model_of_session(&held.session),
        };
        if let Some(model) = model
            && !models.contains(&model)
        {
            models.push(model);
        }
    }
    models
}

/// What the run's journal and the user's rulings say, for resolutions.
fn journal(events: &[SessionRecord]) -> (Vec<Decision>, Vec<Ruling>) {
    let mut decisions = Vec::new();
    let mut rulings = Vec::new();
    for held in events {
        match &held.event.observation {
            Seen::Journal {
                entry: EntryKind::Decision,
                text,
                because,
                attached,
                ..
            } => decisions.push(Decision {
                text: text.clone(),
                because: because.clone().unwrap_or_default(),
                check_passed: attached.result == Some(CheckResult::Passed),
            }),
            Seen::Ruling { asked, .. } => rulings.push(Ruling {
                asked: asked.clone().unwrap_or_default(),
            }),
            _ => {}
        }
    }
    (decisions, rulings)
}

/// The qualifications this run holds and the repository's other runs earned.
pub(super) fn qualifications(records: &dyn Records, run: &Run) -> Result<Vec<Qualification>> {
    let mut held = run.reviewer_qualifications.clone();
    for (id, state) in records.runs()? {
        if id == run.id {
            continue;
        }
        if let Ok(other) = serde_json::from_str::<Run>(&state)
            && other.repository == run.repository
        {
            held.extend(other.reviewer_qualifications);
        }
    }
    held.sort_by_key(|record| record.at_ms);
    Ok(held)
}

/// Each requirement of the protocol that holds delivery of `subject`.
pub(in crate::coordinator) fn blockers(
    records: &dyn Records,
    run: &Run,
    subject: &str,
) -> Result<Vec<(String, &'static str)>> {
    let reviews = reviews(run, run.evaluations.len());
    if reviews.is_empty() {
        return Ok(Vec::new());
    }
    let events = records.run_events(&run.id)?;
    let (decisions, rulings) = journal(&events);
    let mut blocked: Vec<(String, &'static str)> = Vec::new();

    let standings = protocol::fold(&rounds_of(&reviews));
    let ids: Vec<String> = standings
        .iter()
        .map(|standing| standing.id.clone())
        .collect();
    let mut decided = protocol::named(
        decisions
            .iter()
            .flat_map(|decision| [decision.text.as_str(), decision.because.as_str()]),
        &ids,
    );
    decided.extend(ids.iter().filter(|id| disposed(run, id)).cloned());
    for (id, loss) in protocol::losses(&standings, &decided) {
        let reason = match loss {
            protocol::Loss::Dropped => "finding_dropped",
            protocol::Loss::Downgraded { .. } => "finding_downgraded",
        };
        blocked.push((format!("finding:{id}"), reason));
    }

    let items: Vec<String> = reviews
        .iter()
        .flat_map(|reviewed| {
            (0..reviewed.review.cannot_verify.len())
                .map(|index| item_id(&reviewed.evaluation.id, index))
        })
        .collect();
    for item in protocol::unresolved(&items, &decisions, &rulings) {
        blocked.push((format!("cannot_verify:{item}"), "cannot_verify_unresolved"));
    }

    // An unqualified reviewer's findings count; its silence does not.
    if let Some(reviewed) = reviews
        .iter()
        .rev()
        .find(|r| r.evaluation.subject == subject)
        && reviewed.review.findings.is_empty()
        && !matches!(reviewed.independence, Independence::OperatorAttested { .. })
        && let Some(key) = reviewed.state.and_then(|state| state.reviewer.as_ref())
    {
        match protocol::standing(&qualifications(records, run)?, key) {
            Qualified::Yes => {}
            Qualified::Missed => {
                blocked.push(("reviewer_qualification".to_owned(), "reviewer_unqualified"))
            }
            Qualified::Never => blocked.push((
                "reviewer_qualification".to_owned(),
                "reviewer_never_qualified",
            )),
        }
    }
    Ok(blocked)
}

/// What the round just recorded tells the loop.
pub(super) fn next(
    run: &Run,
    upto: usize,
    current: &Round,
) -> (u32, Vec<protocol::Standing>, Next) {
    let mut rounds = rounds_of(&reviews(run, upto));
    rounds.push(current.clone());
    let round = rounds.len() as u32;
    let standings = protocol::fold(&rounds);
    let next = protocol::next_step(round, &standings);
    (round, standings, next)
}

/// Whether the last observed round of the run stopped the loop.
pub(super) fn escalated(run: &Run, upto: usize) -> Vec<String> {
    reviews(run, upto)
        .last()
        .and_then(|reviewed| reviewed.state)
        .map(|state| state.escalated.clone())
        .unwrap_or_default()
}

/// The models each observed round used, by round.
pub(super) fn models(run: &Run, upto: usize) -> BTreeMap<u32, Vec<String>> {
    reviews(run, upto)
        .iter()
        .filter_map(|reviewed| reviewed.state)
        .map(|state| (state.round, state.models.clone()))
        .collect()
}

/// What `evaluate record` says about the round it admitted.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct ProtocolSummary {
    pub round: u32,
    /// The findings that hold delivery: a demonstrable effect shows each.
    pub blocking: Vec<String>,
    /// Findings that are only notes: reported, and they start no round.
    pub notes: Vec<String>,
    /// Each previous finding this round marked, and where it stands.
    pub marked: Vec<Marked>,
    /// What the reviewer could not verify; each holds delivery until resolved.
    pub cannot_verify: Vec<String>,
    /// Set when the loop stops here and the user decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalation: Option<Escalation>,
    /// Things worth saying that refuse nothing.
    pub reports: Vec<String>,
    pub next: String,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Marked {
    pub finding: String,
    pub claimed: Status,
    pub status: Status,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Escalation {
    pub findings: Vec<String>,
    /// The fix attempts made so far.
    pub attempts: u32,
    /// The candidate trees reviewed, oldest first.
    pub trees: Vec<String>,
}

/// Everything a round adds when its review is admitted: the state it keeps
/// and what it tells the caller.
#[allow(clippy::too_many_arguments)]
pub(super) fn admit(
    context: RunContext<'_>,
    run: &Run,
    index: usize,
    packet: &Packet,
    review: &ReviewDraft,
    events: &[SessionRecord],
    identity: Option<&ReviewIdentity>,
    role_digest: &dyn Fn(&str) -> Option<String>,
    brief_unverified: bool,
) -> Result<(RoundState, ProtocolSummary)> {
    let assigned = &run.evaluations[index];
    let before = reviews(run, index);
    let previous_subject = before.last().map(|last| last.evaluation.subject.as_str());
    let previous_ms = before
        .last()
        .and_then(|last| last.state.map(|state| state.recorded_ms))
        .unwrap_or(0);
    let mut carried = Vec::new();
    for mark in &review.previous {
        let holds = match (mark.status, packet.previous_path(&mark.finding)) {
            (Status::Resolved, Some(path)) => {
                let repo = repository_for_run(context.repositories, run)?;
                let text = |tree: &str| -> Result<Option<String>> {
                    Ok(repo
                        .text_sources(tree, &[path])?
                        .into_iter()
                        .next()
                        .and_then(|(_, text)| text))
                };
                let now = text(&assigned.subject)?;
                let was = match previous_subject {
                    Some(tree) => text(tree)?,
                    None => None,
                };
                protocol::fix_holds(
                    was.as_deref(),
                    now.as_deref(),
                    mark.added.as_deref().unwrap_or(""),
                )
            }
            _ => true,
        };
        carried.push(CarryState {
            finding: mark.finding.clone(),
            claimed: mark.status,
            status: protocol::effective(mark.status, holds),
            severity: mark.severity,
        });
    }
    let recorded_ms = context.clock.now_ms();
    let fixed_with = models_between(
        events,
        previous_ms,
        assigned.prepared_ms.unwrap_or(recorded_ms),
    );
    let reviewer = identity
        .and_then(|identity| identity.reviewer.as_ref())
        .map(|actor| {
            let role = actor.role.as_deref().unwrap_or_default();
            QualificationKey::new(
                role,
                actor.model.as_deref().unwrap_or_default(),
                &role_digest(role).unwrap_or_default(),
            )
        });
    let mut state = RoundState {
        round: before.len() as u32 + 1,
        carried,
        models: fixed_with,
        reviewer,
        escalated: Vec::new(),
        brief_unverified,
        recorded_ms,
    };
    let current = Round {
        found: review
            .findings
            .iter()
            .enumerate()
            .map(|(at, finding)| Tracked {
                id: finding_id(&assigned.id, at),
                severity: finding.severity(),
                blocks: finding.blocks(),
            })
            .collect(),
        carried: state
            .carried
            .iter()
            .map(|carried| Carry {
                finding: carried.finding.clone(),
                status: carried.status,
                severity: carried.severity,
            })
            .collect(),
    };
    let (round, standings, step) = next(run, index, &current);
    let mut trees: Vec<String> = before
        .iter()
        .map(|reviewed| reviewed.evaluation.subject.clone())
        .collect();
    trees.push(assigned.subject.clone());
    let escalation = match &step {
        Next::Escalate { findings } => {
            state.escalated = findings.clone();
            Some(Escalation {
                findings: findings.clone(),
                attempts: round - 1,
                trees,
            })
        }
        _ => None,
    };
    let mut reports: Vec<String> = state
        .carried
        .iter()
        .filter(|carried| carried.claimed == Status::Resolved && carried.status != Status::Resolved)
        .map(|carried| {
            format!(
                "{} was claimed resolved, but the text it adds is not new on this candidate; it persists",
                carried.finding
            )
        })
        .collect();
    if brief_unverified {
        reports.push(UNVERIFIED_BRIEF.to_owned());
    }
    let mut by_round = models(run, index);
    by_round.insert(round, state.models.clone());
    reports.extend(protocol::same_model(round, &by_round));
    let blocking: Vec<String> = standings
        .iter()
        .filter(|standing| standing.blocks && standing.status != Status::Resolved)
        .map(|standing| standing.id.clone())
        .collect();
    let notes: Vec<String> = review
        .findings
        .iter()
        .enumerate()
        .filter(|(_, finding)| !finding.blocks())
        .map(|(at, _)| finding_id(&assigned.id, at))
        .collect();
    let cannot_verify: Vec<String> = (0..review.cannot_verify.len())
        .map(|at| item_id(&assigned.id, at))
        .collect();
    let tier = |round| protocol::tier_advice(round).unwrap_or_default();
    let next_text = match &step {
        Next::Done if cannot_verify.is_empty() => {
            "No blocking finding remains. Report the notes; they start no round.".to_owned()
        }
        Next::Done => "No blocking finding remains. Resolve each cannot-verify item with `haydn log --kind decision` (verified, out of scope) before delivery.".to_owned(),
        Next::Fix => format!(
            "Fix the blocking findings, then `haydn evaluate prepare` round {}; the re-review marks every previous finding resolved, persists or unverified. {}",
            round + 1,
            tier(round + 1)
        ),
        Next::Escalate { findings } => format!(
            "Stop the loop and ask the user: {} still block after {} fix attempt(s). Give them the findings, the attempts and the trees. {}",
            findings.join(", "),
            round - 1,
            tier(round + 1)
        ),
    };
    let summary = ProtocolSummary {
        round,
        blocking,
        notes,
        marked: state
            .carried
            .iter()
            .map(|carried| Marked {
                finding: carried.finding.clone(),
                claimed: carried.claimed,
                status: carried.status,
            })
            .collect(),
        cannot_verify,
        escalation,
        reports,
        next: next_text.trim_end().to_owned(),
    };
    Ok((state, summary))
}

/// The seeded-defect packet a reviewer role is qualified on. The defect is
/// not named: finding it is the point.
#[derive(Serialize, JsonSchema)]
pub struct SeededAssignment {
    pub schema_version: u32,
    pub fixture: String,
    pub packet: Packet,
    /// The draft-07 JSON Schema of the review draft.
    pub review_schema: schemars::Schema,
}

/// The packet of a seeded-defect fixture (`removed-check` by default).
pub fn seeded_assignment(fixture: Option<&str>) -> Result<SeededAssignment> {
    let name = fixture.unwrap_or("removed-check");
    let fixture = crate::seeded::fixture(name).ok_or_else(|| {
        format!(
            "no seeded fixture `{name}`; use one of {}",
            crate::seeded::FIXTURES
                .iter()
                .map(|fixture| fixture.name)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    Ok(SeededAssignment {
        schema_version: 1,
        fixture: fixture.name.to_owned(),
        packet: Packet::seeded(fixture)?,
        review_schema: crate::review::draft07_schema(),
    })
}

/// Record whether a reviewer found a fixture's seeded defect. It is keyed
/// by role, model and the digest of the role's files, and it stands for
/// every run of the repository until one of them changes.
#[allow(clippy::too_many_arguments)]
pub fn qualify_reviewer(
    context: RunContext<'_>,
    run_id: &str,
    request_id: &str,
    role: &str,
    model: &str,
    role_digest: &str,
    fixture: &str,
    review: &serde_json::value::RawValue,
) -> Result<super::Response> {
    use super::super::{
        Disposition, Request, load_run, record_request, record_run, reject, replay, validate_id,
    };
    validate_id(request_id)?;
    for value in [role, model, role_digest] {
        if value.trim().is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
            return Err(
                "a qualification names a role, a model and the digest of the role's files".into(),
            );
        }
    }
    let payload = serde_json::to_string(&Request::QualifyReviewer {
        schema_version: 1,
        run_id: run_id.to_owned(),
        request_id: request_id.to_owned(),
        role: role.to_owned(),
        model: model.to_owned(),
        role_digest: role_digest.to_owned(),
        fixture: fixture.to_owned(),
        review: review.get().to_owned(),
    })?;
    let tx = context.store.begin()?;
    if let Some(result) = replay(tx.as_ref(), request_id, &payload)? {
        return Ok(result);
    }
    let Some(seeded) = crate::seeded::fixture(fixture) else {
        return Ok(reject(format!("no seeded fixture `{fixture}`")));
    };
    let packet = Packet::seeded(seeded)?;
    let draft = packet.validate(review.get().as_bytes())?;
    let found = draft.finds((seeded.path, seeded.defect.0, seeded.defect.1));
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    run.reviewer_qualifications.push(Qualification {
        key: QualificationKey::new(role, model, role_digest),
        fixture: fixture.to_owned(),
        found,
        at_ms: context.clock.now_ms(),
    });
    let excess = run.reviewer_qualifications.len().saturating_sub(32);
    run.reviewer_qualifications.drain(..excess);
    record_run(tx.as_ref(), context.clock, &mut run, "reviewer_qualified")?;
    let key = QualificationKey::new(role, model, role_digest);
    let result = super::Response::from(Disposition::ReviewerQualified {
        run_id: run_id.to_owned(),
        decided_revision: run.revision.to_string(),
        role: key.role,
        model: key.model,
        role_digest: key.role_digest,
        fixture: fixture.to_owned(),
        found,
    });
    record_request(tx.as_ref(), request_id, &payload, &result)?;
    tx.commit()?;
    Ok(result)
}

/// What to do about a protocol requirement that holds delivery.
pub(in crate::coordinator) fn hint(run: &Run, requirement: &str, reason: &str) -> String {
    let id = requirement.split_once(':').map_or("", |(_, id)| id);
    match reason {
        "finding_dropped" => format!(
            "{id} was in an earlier round and the latest review did not mark it; mark it, or record why with `haydn log --kind decision \"{id}: ...\" --because REASON`"
        ),
        "finding_downgraded" => format!(
            "{id} lost severity; record why with `haydn log --kind decision \"{id}: ...\" --because REASON`, or restore it"
        ),
        "cannot_verify_unresolved" => format!(
            "resolve {id}: `haydn log --kind decision \"{id} verified by CHECK\"` after a passing check, `\"{id} out of scope\"` with a reason, or ask the operator to accept it"
        ),
        "reviewer_unqualified" => "the reviewer missed the seeded defect, so its empty review is not approval; get findings from a qualified reviewer".to_owned(),
        "reviewer_never_qualified" => qualify_command(run),
        _ => String::new(),
    }
}

/// A cannot-verify item of the run's latest candidate awaits a resolution,
/// which the user may give by answering a question that names it.
pub(in crate::coordinator) fn cannot_verify_open(records: &dyn Records, run: &Run) -> Result<bool> {
    let reviewed = reviews(run, run.evaluations.len());
    let Some(latest) = reviewed.last() else {
        return Ok(false);
    };
    Ok(blockers(records, run, &latest.evaluation.subject)?
        .iter()
        .any(|(requirement, _)| requirement.starts_with("cannot_verify:")))
}

/// Who reviewed last, as a qualification is keyed.
fn latest_reviewer(run: &Run) -> Option<QualificationKey> {
    reviews(run, run.evaluations.len())
        .iter()
        .rev()
        .find_map(|reviewed| reviewed.state.and_then(|state| state.reviewer.clone()))
}

/// The reviewer whose never-qualified standing holds delivery of the
/// latest reviewed candidate.
pub(in crate::coordinator) fn never_qualified(
    records: &dyn Records,
    run: &Run,
) -> Result<Option<QualificationKey>> {
    let reviewed = reviews(run, run.evaluations.len());
    let Some(latest) = reviewed.last() else {
        return Ok(None);
    };
    let held = blockers(records, run, &latest.evaluation.subject)?
        .iter()
        .any(|(_, reason)| *reason == "reviewer_never_qualified");
    Ok(held.then(|| latest_reviewer(run)).flatten())
}

/// The exact commands that qualify the reviewer of the latest review.
pub(in crate::coordinator) fn qualify_command(run: &Run) -> String {
    let (role, model) = latest_reviewer(run)
        .map_or(("haydn-reviewer".to_owned(), "MODEL".to_owned()), |key| {
            (key.role, key.model)
        });
    format!(
        "this reviewer ({role} on {model}) was never qualified, so its empty review is not approval; run `haydn evaluate qualify-prepare --fixture removed-check`, launch the reviewer on that packet, then `haydn evaluate qualify-record --run {} --request-id NEW_UUID --role haydn:{role} --model {model} --fixture removed-check --draft FILE`",
        run.id
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::Event;

    fn launch(at_ms: u64, role: &str, hashes: &[&str], prompt_reported: bool) -> SessionRecord {
        SessionRecord {
            key: format!("agent:{at_ms}"),
            session: "s".to_owned(),
            run_id: None,
            event: Event {
                observation: Seen::Agent {
                    subagent_type: Some(role.to_owned()),
                    model: Some("opus".to_owned()),
                    call: None,
                    packet_hashes: hashes.iter().map(|hash| (*hash).to_owned()).collect(),
                    prompt_reported,
                },
                repo: None,
                tree: None,
                at_ms,
            },
        }
    }

    #[test]
    fn a_brief_is_carried_altered_or_unseen_by_what_the_host_reports() {
        let hash = "sha256:aa";
        let reviewer = "haydn:haydn-reviewer";
        // The hash arrived with the launch.
        let carried = [launch(5, reviewer, &[hash], true)];
        assert!(matches!(brief_sent(&carried, hash, 1), Brief::Carried));
        // A prompt was reported and lacks it.
        let altered = [launch(5, reviewer, &[], true)];
        assert!(matches!(brief_sent(&altered, hash, 1), Brief::Altered));
        // The host reports no prompt at all: unseen, not altered.
        let unseen = [launch(5, reviewer, &[], false)];
        assert!(matches!(brief_sent(&unseen, hash, 1), Brief::Unreported));
        // One launch with a prompt and one without: a prompt was seen and lacks it.
        let mixed = [
            launch(5, reviewer, &[], false),
            launch(6, reviewer, &[], true),
        ];
        assert!(matches!(brief_sent(&mixed, hash, 1), Brief::Altered));
        // A launch before the release or of another role says nothing.
        let before = [launch(0, reviewer, &[hash], true)];
        assert!(matches!(brief_sent(&before, hash, 1), Brief::Altered));
        let other = [launch(5, "haydn:haydn-implementer", &[hash], true)];
        assert!(matches!(brief_sent(&other, hash, 1), Brief::Altered));
    }
}
