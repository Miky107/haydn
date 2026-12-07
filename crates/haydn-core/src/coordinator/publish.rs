//! Admitting the publication of a run's own branch (ADR 0062): one terminal
//! confirmation lets the agent push that branch to `origin` without force and
//! open or update its draft change request. Haydn writes nothing itself; the
//! host hook allows what was admitted and denies the rest.

use super::shell::Publication;
use super::*;
use crate::worktree::Checkout;

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct PublishAdmission {
    pub branch: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub revoked: bool,
}

/// What admitting or revoking publication did.
#[derive(Serialize)]
pub struct PublishDecision {
    pub schema_version: u32,
    pub run_id: String,
    /// The branch the agent may now publish; absent after a revocation.
    pub branch: Option<String>,
    pub detail: String,
}

fn decision(run_id: &str, branch: Option<String>, detail: impl Into<String>) -> PublishDecision {
    PublishDecision {
        schema_version: 1,
        run_id: run_id.to_owned(),
        branch,
        detail: detail.into(),
    }
}

fn admitted(run: &Run) -> Option<&str> {
    run.publication
        .as_ref()
        .filter(|admission| !admission.revoked)
        .map(|admission| admission.branch.as_str())
}

/// Ask the operator to admit publishing the run's branch.
pub fn admit_publication(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: &str,
) -> Result<PublishDecision> {
    operator.require_available()?;
    let tx = context.store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    let branch = run
        .checkout
        .as_ref()
        .and_then(|bound| {
            let branch = bound.branch.as_ref()?;
            (Some(branch) != bound.default_branch.as_ref()).then(|| branch.clone())
        })
        .ok_or("the run has no branch of its own to publish")?;
    let presentation = format!(
        "Run {run_id} in {}\nLet the agent push branch {branch} to origin without force, and open or edit its draft pull request, until you revoke it.\nComments, marking ready and merging stay yours.",
        run.repository.display()
    );
    if !operator.confirm(&presentation, "publish")? {
        return Ok(decision(run_id, None, "not confirmed; nothing changed"));
    }
    run.publication = Some(PublishAdmission {
        branch: branch.clone(),
        revoked: false,
    });
    record_run(tx.as_ref(), context.clock, &mut run, "publication_admitted")?;
    tx.commit()?;
    Ok(decision(
        run_id,
        Some(branch),
        "the agent may publish this branch",
    ))
}

/// Withdraw the admission. It only narrows authority, so it needs no
/// confirmation.
pub fn revoke_publication(context: RunContext<'_>, run_id: &str) -> Result<PublishDecision> {
    let tx = context.store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    let Some(admission) = run.publication.as_mut().filter(|own| !own.revoked) else {
        return Ok(decision(run_id, None, "no publication was admitted"));
    };
    admission.revoked = true;
    record_run(tx.as_ref(), context.clock, &mut run, "publication_revoked")?;
    tx.commit()?;
    Ok(decision(run_id, None, "publication revoked"))
}

/// Why the hook denies `publication` in `here`, the checkout `run` is bound
/// to. Each reason ends in what the agent does next, and that is never
/// something for the user to run: Haydn raises the request, or the agent
/// asks the user in the chat.
pub(super) fn denial(run: &Run, here: &Checkout, publication: &Publication) -> Option<String> {
    let id = &run.id;
    let allowed = admitted(run).filter(|branch| here.branch.as_deref() == Some(*branch));
    let reason = match (publication, allowed) {
        (Publication::Decision, _) => {
            "marking ready, merging, closing and reopening are the user's decisions; ask the user in the chat"
                .to_owned()
        }
        (Publication::OtherPush, _) => {
            "only a plain push of the run's own branch to origin can be admitted (no options and no refspec); for any other push, ask the user in the chat"
                .to_owned()
        }
        (Publication::ReadyChange, _) => {
            "open the pull request with --draft; marking it ready is the user's decision, so ask the user in the chat"
                .to_owned()
        }
        (Publication::Push { branch: Some(named) }, Some(own)) if named != own => {
            format!("only branch {own} is admitted; to publish another, ask the user in the chat")
        }
        (Publication::Push { .. } | Publication::Change, Some(_)) => return None,
        (Publication::Push { .. } | Publication::Change, None) => format!(
            "publishing this branch is not admitted; run `haydn publish admit --run {id}`, which raises the request for the user to answer in the chat"
        ),
    };
    Some(format!("haydn run {id}: {reason}."))
}
