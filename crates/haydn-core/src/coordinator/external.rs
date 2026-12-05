//! External writes (ADR 0005): haydn records a draft of an outward
//! write, the local operator approves its exact body, and the agent
//! publishes it with its own tools and records where. Haydn never
//! publishes.

use std::path::Path;

use super::*;
use crate::artifacts::{digest, validate_digest};

/// Where an outward write lands.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    PrComment,
    IssueComment,
    TicketUpdate,
}

/// A recorded outward write and how far it went.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct ExternalDraft {
    pub(super) draft_id: String,
    pub(super) target: TargetKind,
    /// The provider's name for the target, such as `owner/repo#12`.
    pub(super) target_ref: String,
    pub(super) body: String,
    /// `sha256:` digest of `body` as UTF-8.
    pub(super) body_digest: String,
    /// The user approved `body_digest` in the chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) approved_ms: Option<u64>,
    /// The local operator refused `body_digest`; the draft stays as it is
    /// and a corrected text is drafted again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) rejected_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) publication: Option<Publication>,
    /// The review thread this draft answers and the evidence it cites; the
    /// evidence was checked before the draft was accepted (ADR 0085).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reply: Option<super::babysit::ReplyRecord>,
}

/// Where the agent published an approved draft.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct Publication {
    pub(super) url: String,
    pub(super) recorded_ms: u64,
}

/// How far a draft went.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum DraftState {
    Drafted,
    Approved,
    Rejected,
    Published,
}

impl ExternalDraft {
    pub(super) fn state(&self) -> DraftState {
        match (&self.publication, self.approved_ms, self.rejected_ms) {
            (Some(_), _, _) => DraftState::Published,
            (None, Some(_), _) => DraftState::Approved,
            (None, None, Some(_)) => DraftState::Rejected,
            (None, None, None) => DraftState::Drafted,
        }
    }
}

const BODY_LIMIT: usize = 65_536;

fn printable(text: &str, limit: usize, multiline: bool) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= limit
        && !text
            .chars()
            .any(|c| c.is_control() && !(multiline && matches!(c, '\n' | '\r' | '\t')))
}

fn check_url(url: &str) -> std::result::Result<(), &'static str> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    match rest {
        Some(rest) if !rest.is_empty() && printable(url, 2000, false) && !url.contains(' ') => {
            Ok(())
        }
        _ => Err("the publication URL must be an http or https URL of at most 2000 characters"),
    }
}

/// Why a draft must be refused for carrying a secret, if it does. A draft
/// is refused, not redacted: what the operator approves is what is
/// published. The secret itself is not repeated. The scan is the egress
/// edge's, so a draft is held to the patterns every other send is.
pub(super) fn secret_refusal(
    edge: Option<&dyn crate::egress::Edge>,
    cwd: &Path,
    target_ref: &str,
    body: &str,
) -> Option<String> {
    let mut found = super::egress::scan_body(edge, cwd, "target", target_ref);
    found.extend(super::egress::scan_body(edge, cwd, "body", body));
    found.sort();
    found.dedup();
    (!found.is_empty()).then(|| {
        format!(
            "the draft contains a secret ({}); remove it and draft again",
            found.join("; ")
        )
    })
}

pub(super) fn draft(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    target: TargetKind,
    target_ref: String,
    body: String,
    reply: Option<super::babysit::ReplyRecord>,
) -> Result<Response> {
    if !printable(&target_ref, 500, false) {
        return Ok(reject(
            "the target ref must contain 1 to 500 printable characters",
        ));
    }
    if !printable(&body, BODY_LIMIT, true) {
        return Ok(reject(
            "the body must contain 1 to 65536 characters with no control characters but line breaks and tabs",
        ));
    }
    let draft = ExternalDraft {
        draft_id: context.ids.new_id(),
        target,
        target_ref,
        body_digest: digest(body.as_bytes()),
        body,
        approved_ms: None,
        rejected_ms: None,
        publication: None,
        reply,
    };
    run.external_drafts.push(draft.clone());
    record_run(tx, context.clock, run, "external_drafted")?;
    Ok(Disposition::ExternalDrafted {
        run_id: run.id.clone(),
        decided_revision: run.revision.to_string(),
        draft: Box::new(draft),
    }
    .into())
}

pub(super) fn approve(
    clock: &dyn Clock,
    tx: &dyn Transaction,
    run: &mut Run,
    draft_id: &str,
    body_digest: &str,
) -> Result<Response> {
    let Some(draft) = run
        .external_drafts
        .iter_mut()
        .find(|draft| draft.draft_id == draft_id)
    else {
        return Ok(reject("the run records no such draft"));
    };
    if draft.body_digest != body_digest {
        return Ok(refuse(
            Disposition::Stale,
            "the digest does not name this draft's body",
        ));
    }
    match draft.state() {
        DraftState::Drafted => {}
        DraftState::Rejected => {
            return Ok(refuse(
                Disposition::Conflict,
                "the operator rejected the draft; edit it and draft it again",
            ));
        }
        _ => {
            return Ok(refuse(
                Disposition::Conflict,
                "the draft was already approved",
            ));
        }
    }
    draft.approved_ms = Some(clock.now_ms());
    let draft = draft.clone();
    record_run(tx, clock, run, "external_approved")?;
    Ok(Disposition::ExternalApproved {
        run_id: run.id.clone(),
        decided_revision: run.revision.to_string(),
        draft: Box::new(draft),
    }
    .into())
}

/// The operator refused the draft whose body has this digest. It stays a
/// draft, marked rejected, and is never approved or published.
pub(super) fn reject_draft(
    clock: &dyn Clock,
    tx: &dyn Transaction,
    run: &mut Run,
    draft_id: &str,
    body_digest: &str,
) -> Result<Response> {
    let Some(draft) = run
        .external_drafts
        .iter_mut()
        .find(|draft| draft.draft_id == draft_id)
    else {
        return Ok(reject("the run records no such draft"));
    };
    if draft.body_digest != body_digest {
        return Ok(refuse(
            Disposition::Stale,
            "the digest does not name this draft's body",
        ));
    }
    if draft.state() != DraftState::Drafted {
        return Ok(refuse(
            Disposition::Conflict,
            "only a draft that waits for approval can be rejected",
        ));
    }
    draft.rejected_ms = Some(clock.now_ms());
    let draft = draft.clone();
    record_run(tx, clock, run, "external_rejected")?;
    Ok(Disposition::ExternalRejected {
        run_id: run.id.clone(),
        decided_revision: run.revision.to_string(),
        draft: Box::new(draft),
    }
    .into())
}

pub(super) fn record_published(
    clock: &dyn Clock,
    tx: &dyn Transaction,
    run: &mut Run,
    draft_id: &str,
    body_digest: &str,
    url: String,
) -> Result<Response> {
    if let Err(reason) = check_url(&url) {
        return Ok(reject(reason));
    }
    let Some(draft) = run
        .external_drafts
        .iter_mut()
        .find(|draft| draft.draft_id == draft_id)
    else {
        return Ok(reject("the run records no such draft"));
    };
    if let Some(publication) = &draft.publication {
        return Ok(refuse(
            Disposition::Conflict,
            format!("the draft was already published at {}", publication.url),
        ));
    }
    if draft.state() == DraftState::Rejected {
        return Ok(refuse(
            Disposition::Conflict,
            "the operator rejected the draft; edit it and draft it again before publishing",
        ));
    }
    if draft.approved_ms.is_none() {
        return Ok(reject(
            "the operator has not approved the draft; publish only an approved body",
        ));
    }
    if draft.body_digest != body_digest {
        return Ok(reject("the published body differs from the approved one"));
    }
    draft.publication = Some(Publication {
        url,
        recorded_ms: clock.now_ms(),
    });
    let draft = draft.clone();
    record_run(tx, clock, run, "external_published")?;
    Ok(Disposition::ExternalPublished {
        run_id: run.id.clone(),
        decided_revision: run.revision.to_string(),
        draft: Box::new(draft),
    }
    .into())
}

/// Approve a draft's exact body at an interactive local terminal.
pub fn approve_external(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: String,
    request_id: String,
    draft_id: String,
    body_digest: String,
) -> Result<Response> {
    validate_id(&request_id)?;
    validate_id(&draft_id)?;
    validate_digest(&body_digest)?;
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id.clone()),
        request_id: request_id.clone(),
        expected_revision: None,
        input: Input::ApproveExternal {
            draft_id: draft_id.clone(),
            body_digest: body_digest.clone(),
        },
    };
    let conn = context.store.read()?;
    if let Some(result) = replay(
        conn.as_ref(),
        &request_id,
        &serde_json::to_string(&request)?,
    )? {
        return Ok(result);
    }
    let run = load_run(conn.as_ref(), &run_id)?.ok_or("unknown run")?;
    let Some(draft) = run
        .external_drafts
        .iter()
        .find(|draft| draft.draft_id == draft_id)
    else {
        return Ok(reject("the run records no such draft"));
    };
    // A stale digest or a settled draft only reports; nothing needs the operator.
    if draft.body_digest == body_digest && draft.state() == DraftState::Drafted {
        operator.require_available()?;
        let presentation = format!(
            "Approve this outward write. Haydn does not publish it; the agent does, with this exact body.\nRepository: {:?}\nRun: {}\nDraft: {}\nTarget: {}\nTarget ref: {}\nBody digest: {}\n--- body ---\n{}\n--- end of body ---",
            run.repository,
            run.id,
            draft.draft_id,
            serde_json::to_string(&draft.target)?.trim_matches('"'),
            draft.target_ref,
            draft.body_digest,
            draft.body,
        );
        if !operator.confirm(&presentation, "approve")? {
            return Ok(refuse(Disposition::Declined, "draft approval declined"));
        }
    }
    drop(conn);
    dispatch(context, request, None, true)
}

/// Record a draft of an outward write; `external draft`.
#[allow(clippy::too_many_arguments)]
pub fn draft_external(
    context: RunContext<'_>,
    run_id: String,
    revision: String,
    request_id: String,
    target: TargetKind,
    target_ref: String,
    body: String,
) -> Result<Response> {
    draft_with(
        context, run_id, revision, request_id, target, target_ref, body, None,
    )
}

/// A draft that answers a review thread; its evidence was checked first.
#[allow(clippy::too_many_arguments)]
pub(super) fn draft_with(
    context: RunContext<'_>,
    run_id: String,
    revision: String,
    request_id: String,
    target: TargetKind,
    target_ref: String,
    body: String,
    reply: Option<super::babysit::ReplyRecord>,
) -> Result<Response> {
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id),
        request_id,
        expected_revision: Some(revision),
        input: Input::DraftExternal {
            target,
            target_ref,
            body,
            reply,
        },
    };
    dispatch(context, request, None, false)
}

/// Record where the agent published an approved draft, with the body it
/// published; `external record-published`.
pub fn record_publication(
    context: RunContext<'_>,
    run_id: String,
    request_id: String,
    draft_id: String,
    body: &[u8],
    url: String,
) -> Result<Response> {
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id),
        request_id,
        expected_revision: None,
        input: Input::RecordPublished {
            draft_id,
            body_digest: digest(body),
            url,
        },
    };
    dispatch(context, request, None, false)
}
