//! The effects of a babysit (ADR 0085): read the provider and the
//! repository, record what was observed, and check a reply's evidence
//! before a draft is accepted. The decisions are in `babysit`.

use std::collections::BTreeMap;
use std::path::Path;

use super::approvals::ProviderReview;
use super::babysit::{
    BabysitRecord, Claim, DEFAULT_MAX_ROUNDS, EvidenceFacts, Facts, Flake, Frontier, Mode,
    ReplyRecord, Rerun, Target, escalation, flake, frontier, reply_gaps, thread_key,
};
use super::external::{DraftState, TargetKind};
use super::ports::{Choice, ProviderApprovals};
use super::*;
use crate::detect::{EntryKind, Observation};

/// What `change next` reports.
#[derive(Serialize)]
pub struct NextReport {
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// `recorded`, `unchanged` or `not_recorded`: whether Haydn kept this
    /// look at the change request in the run, which counts the rounds.
    pub observed: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_recorded: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub frontier: Option<Frontier>,
    /// Why the provider could not report, for the operator.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<serde_json::Value>,
}

fn same_look(left: &ProviderReview, right: &ProviderReview) -> bool {
    left.head == right.head && left.checks == right.checks && left.mergeable == right.mergeable
}

/// The run's decision entries about a babysit, oldest first.
fn decisions(records: &dyn Records, run: &str) -> Result<Vec<String>> {
    Ok(records
        .session_events(None, Some(run), None)?
        .into_iter()
        .filter(|record| record.run_id.as_deref() == Some(run))
        .filter_map(|record| match record.event.observation {
            Observation::Journal {
                entry: EntryKind::Decision,
                text,
                ..
            } => Some(text),
            _ => None,
        })
        .collect())
}

pub(super) fn max_rounds(run: &Run) -> u32 {
    run.delivery_policy
        .as_ref()
        .and_then(|policy| policy.babysit_rounds)
        .unwrap_or(DEFAULT_MAX_ROUNDS)
}

/// The reviews observed for `change`, oldest first.
pub(super) fn history<'a>(run: &'a Run, change: &str) -> Vec<&'a ProviderReview> {
    run.provider_approvals
        .iter()
        .map(|record| &record.review)
        .filter(|review| review.change == change)
        .collect()
}

/// Files this change moved or deleted since the run's baseline, whose
/// callers the base may have grown since.
fn drift_risk(context: RunContext<'_>, run: &Run, review: &ProviderReview) -> Vec<String> {
    let Ok(repository) = repository_for_run(context.repositories, run) else {
        return Vec::new();
    };
    let Ok(head) = repository.tree(&review.head) else {
        return Vec::new();
    };
    let mut paths: Vec<String> = repository
        .changes(&run.baseline, &head)
        .unwrap_or_default()
        .into_iter()
        .filter(|change| change.status.starts_with('D') || change.status.starts_with('R'))
        .map(|change| change.path)
        .collect();
    paths.sort();
    paths.dedup();
    paths.truncate(20);
    paths
}

/// The frontier of a change request: what blocks it, in order, and the one
/// next action. With a run, this look is kept so rounds and flakes can be
/// told from what was seen before; without one nothing is written.
pub fn next(
    context: RunContext<'_>,
    provider: &dyn ProviderApprovals,
    repository: &Path,
    directory: &Path,
    named: Option<String>,
) -> Result<NextReport> {
    let review = match provider.review(repository) {
        Ok(review) => review,
        Err(error) => {
            return Ok(NextReport {
                schema_version: 1,
                change: None,
                run_id: named,
                observed: "not_recorded",
                not_recorded: None,
                head: None,
                frontier: None,
                unavailable: Some(
                    serde_json::json!({"reason": error.reason, "detail": error.detail}),
                ),
            });
        }
    };
    let run_id = match named {
        Some(run) => Some(run),
        None if context.store.exists() => {
            super::porcelain::current_run(context, directory, None).ok()
        }
        None => None,
    };
    let mut observed = "not_recorded";
    let mut not_recorded =
        Some("no run: name one with `--run` to count rounds and reruns".to_owned());
    if let Some(id) = &run_id {
        let records = context.store.read()?;
        let run = load_run(records.as_ref(), id)?.ok_or("unknown run")?;
        drop(records);
        let unchanged = history(&run, &review.change)
            .last()
            .is_some_and(|last| same_look(last, &review));
        if unchanged {
            observed = "unchanged";
            not_recorded = None;
        } else {
            let request = Request::Submit {
                schema_version: 1,
                run_id: Some(id.clone()),
                request_id: context.ids.new_id(),
                expected_revision: None,
                input: Input::ObserveApprovals {
                    review: review.clone(),
                },
            };
            // The provider, not the agent, is the source of the review.
            match dispatch(context, request, None, true)?.disposition {
                Disposition::ApprovalsObserved { .. } => {
                    observed = "recorded";
                    not_recorded = None;
                }
                Disposition::Rejected(rejection) => {
                    not_recorded = Some(rejection.reason);
                }
                _ => not_recorded = Some("the run did not take the observation".to_owned()),
            }
        }
    }
    let (mode, max, reruns, claims, past, drift) = match &run_id {
        Some(id) => {
            let records = context.store.read()?;
            let run = load_run(records.as_ref(), id)?.ok_or("unknown run")?;
            let mode = Mode::declared(decisions(records.as_ref(), id)?.iter().map(String::as_str));
            let past: Vec<ProviderReview> =
                history(&run, &review.change).into_iter().cloned().collect();
            let drift = if super::babysit::conflicted(&review) {
                drift_risk(context, &run, &review)
            } else {
                Vec::new()
            };
            (
                mode,
                max_rounds(&run),
                run.babysit.reruns.clone(),
                run.babysit.claims.clone(),
                past,
                drift,
            )
        }
        None => (
            Mode::default(),
            DEFAULT_MAX_ROUNDS,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        ),
    };
    // The look just recorded is the last of the history; the review itself
    // stands for it, so it is not counted twice.
    let before: Vec<&ProviderReview> = past
        .iter()
        .take(
            past.len()
                .saturating_sub(usize::from(observed != "not_recorded")),
        )
        .collect();
    let found = frontier(&Facts {
        review: &review,
        history: &before,
        mode,
        max_rounds: max,
        reruns: &reruns,
        claims: &claims,
        drift_risk: drift,
    });
    Ok(NextReport {
        schema_version: 1,
        change: Some(review.change.clone()),
        run_id,
        observed,
        not_recorded,
        head: Some(review.head.clone()),
        frontier: Some(found),
        unavailable: None,
    })
}

pub(super) fn record(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    record: BabysitRecord,
) -> Result<Response> {
    match record {
        BabysitRecord::Rerun(rerun) => {
            if run.babysit.reruns.contains(&rerun) {
                return Ok(refuse(
                    Disposition::Conflict,
                    "this check already had its one rerun on this head",
                ));
            }
            run.babysit.reruns.push(rerun);
        }
        BabysitRecord::Claim(claim) => {
            if !run
                .attempts
                .iter()
                .any(|attempt| attempt.id == claim.attempt && attempt.receipt.is_some())
            {
                return Ok(reject(
                    "the run holds no finished attempt with that identifier",
                ));
            }
            // The latest reproduction of a thread counts.
            run.babysit
                .claims
                .retain(|seen| !(seen.change == claim.change && seen.thread == claim.thread));
            run.babysit.claims.push(claim);
        }
    }
    record_run(tx, context.clock, run, "babysit_recorded")?;
    Ok(Disposition::BabysitRecorded {
        run_id: run.id.clone(),
        decided_revision: run.revision.to_string(),
    }
    .into())
}

/// The babysit stopped at the round cap: the latest look at the last
/// change request babysat still shows a failure the change may have caused.
pub(super) const ROUND_CAP: &str = "babysit_round_cap";

pub(super) fn stop(run: &Run) -> Option<&'static str> {
    let change = &run.provider_approvals.last()?.review.change;
    let seen = history(run, change);
    let latest = seen.last()?;
    (super::babysit::rounds(&seen) >= max_rounds(run) && super::babysit::red(latest))
        .then_some(ROUND_CAP)
}

/// The report's section on babysitting: rounds, reruns, claims and replies.
pub(super) fn report_text(run: &Run) -> String {
    use std::fmt::Write as _;
    let Some(change) = run
        .provider_approvals
        .last()
        .map(|record| &record.review.change)
    else {
        return String::new();
    };
    let seen = history(run, change);
    let rounds = super::babysit::rounds(&seen);
    let mut out = format!(
        "\n## Babysit\n\n- {change}: {rounds} fix, push and recheck rounds of {} allowed{}\n",
        max_rounds(run),
        if stop(run).is_some() {
            "; stopped, and these checks still fail"
        } else {
            ""
        }
    );
    for rerun in &run.babysit.reruns {
        let _ = writeln!(
            out,
            "- rerun of {} on {}: one allowed, used",
            rerun.check, rerun.head
        );
    }
    for claim in &run.babysit.claims {
        let _ = writeln!(
            out,
            "- thread {}: {}",
            claim.thread,
            match &claim.criterion {
                Some(id) if claim.reproduced =>
                    format!("reproduced by {}, criterion {id}", claim.check),
                _ => format!(
                    "not reproduced by {} (attempt {})",
                    claim.check, claim.attempt
                ),
            }
        );
    }
    for draft in run
        .external_drafts
        .iter()
        .filter(|draft| draft.reply.is_some())
    {
        if let Some(reply) = &draft.reply {
            let _ = writeln!(
                out,
                "- reply to thread {} ({} citing {}): {}",
                reply.thread,
                serde_json::to_string(&reply.kind)
                    .unwrap_or_default()
                    .trim_matches('"'),
                reply.evidence,
                match draft.state() {
                    DraftState::Drafted => "drafted, waiting for the user's approval",
                    DraftState::Approved => "approved by the user, not yet published",
                    DraftState::Rejected => "rejected by the user; edit it and draft it again",
                    DraftState::Published => "approved by the user and published",
                }
            );
        }
    }
    out
}

/// What `change rerun` reports.
#[derive(Serialize)]
pub struct RerunReport {
    pub schema_version: u32,
    pub allowed: bool,
    pub change: Option<String>,
    pub head: Option<String>,
    pub check: String,
    pub reason: String,
}

/// Allow and record one rerun of a failing check on the head, or say why
/// not. The agent reruns it with its own tools; Haydn writes nothing to
/// the provider.
pub fn rerun(
    context: RunContext<'_>,
    provider: &dyn ProviderApprovals,
    repository: &Path,
    run_id: &str,
    check: &str,
) -> Result<RerunReport> {
    let refuse_with = |change: Option<String>, head: Option<String>, reason: String| RerunReport {
        schema_version: 1,
        allowed: false,
        change,
        head,
        check: check.to_owned(),
        reason,
    };
    let review = match provider.review(repository) {
        Ok(review) => review,
        Err(error) => {
            return Ok(refuse_with(
                None,
                None,
                format!("the provider could not report: {}", error.detail),
            ));
        }
    };
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let mode = Mode::declared(
        decisions(records.as_ref(), run_id)?
            .iter()
            .map(String::as_str),
    );
    drop(records);
    let change = Some(review.change.clone());
    let head = Some(review.head.clone());
    if mode != Mode::Drive {
        return Ok(refuse_with(
            change,
            head,
            format!("the mode is {mode:?}: it proposes no check action"),
        ));
    }
    let Some(failing) = review
        .checks
        .iter()
        .find(|seen| seen.name == check && seen.state == CheckState::Failed)
    else {
        return Ok(refuse_with(
            change,
            head,
            "the check is not failing on the head".to_owned(),
        ));
    };
    let attribution = attribute_checks(&review)
        .into_iter()
        .find(|seen| seen.name == check && seen.producer == failing.producer)
        .map(|seen| seen.attribution);
    if attribution == Some(CheckOrigin::FailsOnBase) {
        return Ok(refuse_with(
            change,
            head,
            "the check fails on the base too: it is not this change's, report it".to_owned(),
        ));
    }
    let past: Vec<&ProviderReview> = history(&run, &review.change);
    let reason = match flake(failing, &past, &review, &run.babysit.reruns) {
        Flake::RerunAllowed => None,
        Flake::RerunSpent => {
            Some("this check already had its one rerun on this head: fix it at the cause")
        }
        Flake::Unstable { .. } => Some(
            "this check differs between two runs of this head: report it as unstable with both results; no further rerun",
        ),
    };
    if let Some(reason) = reason {
        return Ok(refuse_with(change, head, reason.to_owned()));
    }
    let recorded = Rerun {
        change: review.change.clone(),
        head: review.head.clone(),
        check: check.to_owned(),
        producer: failing.producer.clone(),
    };
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id.to_owned()),
        request_id: context.ids.new_id(),
        expected_revision: None,
        input: Input::RecordBabysit {
            record: BabysitRecord::Rerun(recorded),
        },
    };
    match dispatch(context, request, None, true)?.disposition {
        Disposition::BabysitRecorded { .. } => Ok(RerunReport {
            schema_version: 1,
            allowed: true,
            change,
            head,
            check: check.to_owned(),
            reason: "one rerun of this check on this head is recorded; run it once with your own tools, then call `haydn change next`".to_owned(),
        }),
        Disposition::Conflict(_) => Ok(refuse_with(
            change,
            head,
            "this check already had its one rerun on this head".to_owned(),
        )),
        _ => Ok(refuse_with(change, head, "the run did not take the record".to_owned())),
    }
}

/// An open thread of the change request, found by its key.
pub fn claim_target<'a>(
    review: &'a ProviderReview,
    key: &str,
) -> Option<&'a super::approvals::ProviderThread> {
    review
        .threads
        .iter()
        .find(|thread| thread_key(thread) == key)
}

/// Record what reproducing a review claim found.
fn record_claim(context: RunContext<'_>, run_id: &str, claim: Claim) -> Result<Response> {
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id.to_owned()),
        request_id: context.ids.new_id(),
        expected_revision: None,
        input: Input::RecordBabysit {
            record: BabysitRecord::Claim(claim),
        },
    };
    dispatch(context, request, None, true)
}

/// Draft a reply to a review thread, after its evidence is checked against
/// the pull request's current head. A draft without valid evidence is
/// refused, and the refusal names what is missing.
#[allow(clippy::too_many_arguments)]
pub fn draft_reply(
    context: RunContext<'_>,
    provider: &dyn ProviderApprovals,
    run_id: String,
    revision: String,
    request_id: String,
    target_ref: String,
    body: String,
    reply: ReplyRecord,
) -> Result<Response> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), &run_id)?.ok_or("unknown run")?;
    drop(records);
    let review = match provider.review(&run.repository) {
        Ok(review) => review,
        Err(error) => {
            return Ok(reject(format!(
                "the reply's evidence cannot be checked: the provider could not report ({})",
                error.detail
            )));
        }
    };
    let Some(thread) = claim_target(&review, &reply.thread) else {
        return Ok(reject(format!(
            "no open thread {} on {}'s current head; run `haydn change next` for the open ones",
            reply.thread, review.change
        )));
    };
    let repository = repository_for_run(context.repositories, &run)?;
    let touching: Vec<String> = match &thread.path {
        Some(path) => repository
            .history(&review.head, path, None, 1000)
            .map(|commits| commits.into_iter().map(|commit| commit.id).collect())
            .unwrap_or_default(),
        None => Vec::new(),
    };
    let head_files: BTreeMap<String, String> = repository
        .tree(&review.head)
        .and_then(|tree| repository.entries(&tree))
        .map(|entries| {
            entries
                .into_iter()
                .filter(|entry| entry.is_regular())
                .map(|entry| (entry.path, entry.object))
                .collect()
        })
        .unwrap_or_default();
    let facts = EvidenceFacts {
        touching: &touching,
        known_commit: &|commit| repository.tree(commit).is_ok(),
        lines_on_head: &|path| {
            let object = head_files.get(path)?;
            let bytes = repository.blob(object, 4 * 1024 * 1024).ok()?;
            let newlines = bytes.iter().filter(|byte| **byte == b'\n').count();
            Some((newlines + usize::from(!bytes.is_empty() && !bytes.ends_with(b"\n"))) as u64)
        },
        receipt_exists: &|attempt| {
            run.attempts
                .iter()
                .any(|seen| seen.id == attempt && seen.receipt.is_some())
        },
    };
    let claim = run
        .babysit
        .claims
        .iter()
        .find(|claim| claim.change == review.change && claim.thread == reply.thread);
    let target = Target {
        path: thread.path.as_deref(),
        escalate: escalation(&thread.opening, thread.path.as_deref()),
        claim,
    };
    let gaps = reply_gaps(&reply, &body, &target, &facts);
    if !gaps.is_empty() {
        return Ok(reject(format!(
            "the reply's evidence does not hold: {}",
            gaps.join("; ")
        )));
    }
    super::external::draft_with(
        context,
        run_id,
        revision,
        request_id,
        TargetKind::PrComment,
        target_ref,
        body,
        Some(reply),
    )
}

/// What `change claim` found.
#[derive(Serialize)]
pub struct ClaimJudgment {
    pub schema_version: u32,
    pub thread: String,
    /// The reproduction ran to the end and its command failed.
    pub reproduced: bool,
    pub attempt: String,
    /// The red criterion a reproduction became.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub criterion: Option<String>,
    /// Why no criterion was recorded for a reproduction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub criterion_refused: Option<serde_json::Value>,
    /// Set when the thread is the user's to decide.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub escalate: Option<super::babysit::Topic>,
    /// Why the claim could not be judged yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unjudged: Option<String>,
    pub next: String,
}

/// Judge a review thread's claim from the receipt of an attempt that ran
/// the agent's reproduction, and record it. Haydn reads the outcome from
/// the run; the agent's word about it never counts. A reproduction becomes
/// a red criterion that the same check must turn green.
pub fn claim_attempt(
    context: RunContext<'_>,
    run_id: &str,
    review: &ProviderReview,
    thread: &str,
    attempt: &str,
) -> Result<ClaimJudgment> {
    let found = claim_target(review, thread).ok_or_else(|| {
        format!(
            "no open thread {thread} on {}; `haydn change next` lists them",
            review.change
        )
    })?;
    let escalate = escalation(&found.opening, found.path.as_deref());
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    drop(records);
    let unjudged = |why: String| {
        ClaimJudgment {
        schema_version: 1,
        thread: thread.to_owned(),
        reproduced: false,
        attempt: attempt.to_owned(),
        criterion: None,
        criterion_refused: None,
        escalate,
        unjudged: Some(why),
        next: "neither reproduced nor disproved: get the reproduction to finish (approve it, fix what it reports), then run `change claim --attempt ID`".to_owned(),
    }
    };
    let Some(found_attempt) = run.attempts.iter().find(|seen| seen.id == attempt) else {
        return Ok(unjudged("the run holds no such attempt".to_owned()));
    };
    // One rule for what a reproduction showed, the one interrogation applies
    // to an adversary's claim: the run's receipt, never the agent's word.
    let reproduced = match super::interrogation::seen(found_attempt, None) {
        super::interrogation::Seen::Fails => true,
        super::interrogation::Seen::Passes => false,
        super::interrogation::Seen::Unfinished => {
            return Ok(unjudged(format!(
                "the attempt is not finished ({:?})",
                found_attempt.disposition
            )));
        }
    };
    let verifier = found_attempt.binding.id.clone();
    let location = match (&found.path, found.line) {
        (Some(path), Some(line)) => format!("{path}:{line}"),
        (Some(path), None) => path.clone(),
        _ => "a review thread".to_owned(),
    };
    let (mut criterion, mut criterion_refused) = (None, None);
    if reproduced {
        let id = format!("claim-{thread}");
        let response = super::porcelain::add_criterion(
            context,
            run_id,
            id.clone(),
            format!(
                "The defect a review thread reports at {location} stays fixed: `{verifier}` passes"
            ),
            super::criteria::Proof::Check {
                verifier: verifier.clone(),
                case: None,
                require: None,
                examples: None,
            },
            false,
            false,
        )?;
        match response.disposition {
            Disposition::CriterionRecorded { .. } => criterion = Some(id),
            _ => criterion_refused = Some(serde_json::to_value(&response)?),
        }
    }
    record_claim(
        context,
        run_id,
        Claim {
            change: review.change.clone(),
            thread: thread.to_owned(),
            check: verifier.clone(),
            attempt: attempt.to_owned(),
            reproduced,
            criterion: criterion.clone(),
        },
    )?;
    let next = match (reproduced, escalate, &criterion) {
        (true, _, Some(_)) => format!(
            "reproduced: the criterion is red. Fix it at the cause until `haydn check {verifier}` passes, push, then draft a reply that cites the pushed commit"
        ),
        (true, _, None) => "reproduced, but no criterion could be recorded (see criterion_refused): ask the user to attest it or declare the verifier; do not dispute it".to_owned(),
        (false, Some(_), _) => "not reproduced, but this thread is sensitive: the agent never disproves it alone; ask the user".to_owned(),
        (false, None, _) => format!(
            "not reproduced: a reply that disputes the thread cites `receipt:{attempt}` or a `path:line` on the head"
        ),
    };
    Ok(ClaimJudgment {
        schema_version: 1,
        thread: thread.to_owned(),
        reproduced,
        attempt: attempt.to_owned(),
        criterion,
        criterion_refused,
        escalate,
        unjudged: None,
        next,
    })
}

/// What `external approve-group` decided for each pending draft.
#[derive(Serialize)]
pub struct GroupReport {
    pub schema_version: u32,
    pub approved: Vec<String>,
    /// Drafts the operator refused; they stay drafts, marked rejected, and a
    /// corrected text is drafted again.
    pub rejected: Vec<String>,
    /// Drafts the operator gave no verdict on.
    pub left_pending: Vec<String>,
}

/// Put every drafted reply of the run to the operator, each in full, and
/// record a verdict on each: approved, or rejected. Each is recorded alone,
/// against the digest of its own text.
pub fn approve_group(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: &str,
) -> Result<GroupReport> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    drop(records);
    let pending: Vec<&external::ExternalDraft> = run
        .external_drafts
        .iter()
        .filter(|draft| draft.state() == DraftState::Drafted)
        .collect();
    let mut report = GroupReport {
        schema_version: 1,
        approved: Vec::new(),
        rejected: Vec::new(),
        left_pending: Vec::new(),
    };
    if pending.is_empty() {
        return Ok(report);
    }
    operator.require_available()?;
    let heading = format!(
        "Approve outward writes. Haydn does not publish them; the agent does, with each exact body.\nRepository: {:?}\nRun: {}",
        run.repository, run.id
    );
    let mut items = Vec::new();
    for draft in &pending {
        let (label, why) = match &draft.reply {
            Some(reply) => (
                reply.thread.clone(),
                format!(
                    "reply to thread {}, {} citing {}",
                    reply.thread,
                    serde_json::to_string(&reply.kind)?.trim_matches('"'),
                    reply.evidence
                ),
            ),
            None => (
                "comment".to_owned(),
                "no thread, no checked evidence".to_owned(),
            ),
        };
        items.push(Choice {
            label,
            text: format!(
                "{} {} ({})\nDraft: {}  Digest: {}\n--- body ---\n{}\n--- end of body ---",
                serde_json::to_string(&draft.target)?.trim_matches('"'),
                draft.target_ref,
                why,
                draft.draft_id,
                draft.body_digest,
                draft.body,
            ),
        });
    }
    let verdicts = operator.choose(&heading, &items)?;
    for (draft, verdict) in pending.iter().zip(verdicts) {
        let (input, kept) = match verdict {
            Some(true) => (
                Input::ApproveExternal {
                    draft_id: draft.draft_id.clone(),
                    body_digest: draft.body_digest.clone(),
                },
                &mut report.approved,
            ),
            Some(false) => (
                Input::RejectExternal {
                    draft_id: draft.draft_id.clone(),
                    body_digest: draft.body_digest.clone(),
                },
                &mut report.rejected,
            ),
            None => {
                report.left_pending.push(draft.draft_id.clone());
                continue;
            }
        };
        let request = Request::Submit {
            schema_version: 1,
            run_id: Some(run_id.to_owned()),
            request_id: context.ids.new_id(),
            expected_revision: None,
            input,
        };
        match dispatch(context, request, None, true)?.disposition {
            Disposition::ExternalApproved { .. } | Disposition::ExternalRejected { .. } => {
                kept.push(draft.draft_id.clone());
            }
            _ => report.left_pending.push(draft.draft_id.clone()),
        }
    }
    Ok(report)
}
