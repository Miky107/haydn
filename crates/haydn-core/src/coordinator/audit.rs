//! Check a handoff's self-audit against the run (ADR 0102).

use super::*;
use crate::audit::{Receipt, SelfAudit, check};
use std::collections::BTreeMap;

/// `audit` with each "verified" claim checked against this run's receipts
/// and each open criterion accounted for.
pub fn self_audit(context: RunContext<'_>, run_id: &str, audit: SelfAudit) -> Result<SelfAudit> {
    if !context.store.exists() {
        return Err("run store does not exist".into());
    }
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("run does not exist")?;
    // A probe or a replay shows nothing about the candidate: it is no receipt
    // a claim of "verified" may cite.
    let receipts: BTreeMap<String, Receipt> = run
        .attempts
        .iter()
        .filter(|attempt| attempt.input.is_none() && !attempt.probe)
        .filter_map(|attempt| {
            let receipt = attempt.receipt.as_ref()?;
            Some((
                attempt.id.clone(),
                if receipt.outcome == Outcome::CommandSucceeded {
                    Receipt::Passed
                } else {
                    Receipt::Failed
                },
            ))
        })
        .collect();
    let weakened: Vec<String> = crate::weakening::distinct(&run.weakenings)
        .into_iter()
        .map(crate::weakening::Weakening::describe)
        .collect();
    Ok(check(
        audit,
        &receipts,
        &super::criteria::open_ids(&run),
        &weakened,
    ))
}
