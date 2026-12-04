//! The playbooks a run applies (ADR 0084). A kind's selection and the
//! agent's choice both end here: the run keeps each playbook's source and
//! the digest of the bytes it applied, so `report` and a review packet say
//! which team rules shaped the work.

use super::*;
use crate::playbook::Record;

const KEPT: usize = 32;

/// What `haydn playbook use` reports.
#[derive(Serialize, JsonSchema)]
pub struct PlaybookUsed {
    pub recorded: bool,
    pub run_id: String,
    #[serde(flatten)]
    pub playbook: Record,
}

pub(super) fn record(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    playbook: Record,
) -> Result<Response> {
    if let Err(reason) = playbook.validate() {
        return Ok(reject(reason));
    }
    // The same file read again supersedes what the run recorded of it.
    run.playbooks
        .retain(|kept| !(kept.layer == playbook.layer && kept.file == playbook.file));
    let (file, digest) = (playbook.file.clone(), playbook.digest.clone());
    run.playbooks.push(playbook);
    let excess = run.playbooks.len().saturating_sub(KEPT);
    run.playbooks.drain(..excess);
    record_run(tx, context.clock, run, "playbook_used")?;
    Ok(Disposition::PlaybookRecorded {
        run_id: run.id.clone(),
        file,
        digest,
        decided_revision: run.revision.to_string(),
    }
    .into())
}

/// Record that the run bound to `directory`, or the one named, applies
/// `playbook`.
pub fn use_playbook(
    context: RunContext<'_>,
    directory: &Path,
    named: Option<String>,
    playbook: Record,
) -> Result<PlaybookUsed> {
    let run_id = super::porcelain::current_run(context, directory, named)?;
    use_in(context, &run_id, playbook)
}

/// Record `playbook` in the run `run_id`.
pub fn use_in(context: RunContext<'_>, run_id: &str, playbook: Record) -> Result<PlaybookUsed> {
    if let Err(reason) = playbook.validate() {
        return Err(reason.into());
    }
    let response = super::report_gate::submit_now_report(
        context,
        run_id,
        Input::UsePlaybook {
            playbook: playbook.clone(),
        },
    )?;
    if !matches!(response.disposition, Disposition::PlaybookRecorded { .. }) {
        return Err(format!(
            "the run did not take the playbook: {}",
            serde_json::to_string(&response)?
        )
        .into());
    }
    Ok(PlaybookUsed {
        recorded: true,
        run_id: run_id.to_owned(),
        playbook,
    })
}

/// The playbooks of a run for `haydn report`, empty when it applied none.
pub(super) fn report_text(run: &Run) -> String {
    use std::fmt::Write as _;
    if run.playbooks.is_empty() {
        return String::new();
    }
    let mut out = String::from("## Playbooks\n\n");
    for playbook in &run.playbooks {
        let _ = writeln!(
            out,
            "- `{}` ({}, {}) {}",
            playbook.file,
            playbook.layer.as_str(),
            playbook.how.as_str(),
            playbook.digest
        );
    }
    out.push('\n');
    out
}
