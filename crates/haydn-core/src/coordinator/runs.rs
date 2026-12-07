//! Read-only discovery over a store: the runs it holds, a recorded request
//! and its disposition, and a run's history rebuilt from its events.

use super::*;
use crate::transfer::{Ownership, TransferRecord};

const VERSION: u32 = 1;

/// Where a run stands: the next step its records call for, that another
/// store owns it now, or that it was archived and is read-only.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    SelectVerifier,
    AwaitApproval,
    CheckpointHeld,
    RevisionHeld,
    Paused,
    Launch,
    ReconcileAttempt,
    InterpretReceipt,
    Deliver,
    Verified,
    Delivered,
    Transferred,
    Archived,
    /// The operator cancelled it (ADR 0103).
    Cancelled,
}

impl RunStatus {
    pub(super) fn of(run: &Run, ownership: &Ownership, archived: bool) -> Self {
        if archived {
            return Self::Archived;
        }
        if run.cancelled.is_some() {
            return Self::Cancelled;
        }
        if matches!(ownership, Ownership::Transferred { .. }) {
            return Self::Transferred;
        }
        match next_step(run) {
            Next::SelectVerifier => Self::SelectVerifier,
            Next::AwaitApproval => Self::AwaitApproval,
            Next::CheckpointHeld => Self::CheckpointHeld,
            Next::RevisionHeld => Self::RevisionHeld,
            Next::Paused => Self::Paused,
            Next::Launch => Self::Launch,
            Next::ReconcileAttempt => Self::ReconcileAttempt,
            Next::InterpretReceipt => Self::InterpretReceipt,
            Next::Deliver => Self::Deliver,
            Next::Verified => Self::Verified,
            Next::Delivered => Self::Delivered,
        }
    }
}

/// Narrow `runs list`; every given filter must match.
#[derive(Default)]
pub struct RunFilter {
    pub repository: Option<PathBuf>,
    pub status: Option<RunStatus>,
    pub subject: Option<String>,
}

/// What `runs list` reports.
#[derive(Serialize, JsonSchema)]
pub struct RunList {
    schema_version: u32,
    /// The identity of the store read; absent before the store exists.
    store_id: Option<String>,
    runs: Vec<RunSummary>,
}

#[derive(Serialize, JsonSchema)]
struct RunSummary {
    run_id: String,
    revision: String,
    status: RunStatus,
    ownership: Ownership,
    repository: PathBuf,
    baseline: String,
    scope: Vec<String>,
    /// The subject of the latest attempt or evaluation.
    subject: Option<String>,
    attempts: u32,
    /// The last recorded event; the store keeps no clock time.
    last_activity: Option<Activity>,
    /// Why the run was closed, when it was: cancelled or archived.
    #[serde(skip_serializing_if = "Option::is_none")]
    closed: Option<String>,
}

/// Why a run was closed: the reason of its cancellation, or of the event
/// that archived it when Haydn did.
fn closed_reason(records: &dyn Records, run: &Run, status: RunStatus) -> Result<Option<String>> {
    if let Some(cancelled) = &run.cancelled {
        return Ok(Some(cancelled.reason.clone()));
    }
    if status != RunStatus::Archived {
        return Ok(None);
    }
    Ok(records
        .events(&run.id)?
        .iter()
        .rev()
        .find_map(|(_, event, _)| event.strip_prefix(super::archive::ARCHIVED))
        .map(str::to_owned))
}

#[derive(Serialize, JsonSchema)]
struct Activity {
    revision: String,
    event: String,
}

pub fn list_runs(store: &dyn RunStore, filter: &RunFilter) -> Result<RunList> {
    if !store.exists() {
        return Ok(RunList {
            schema_version: VERSION,
            store_id: None,
            runs: Vec::new(),
        });
    }
    let records = store.read()?;
    let mut runs = Vec::new();
    for (id, state) in records.runs()? {
        let run: Run = serde_json::from_str(&state)
            .map_err(|error| format!("run {id} has an unreadable record: {error}"))?;
        let ownership = Ownership::from_records(&records.transfers(&id)?);
        let status = RunStatus::of(&run, &ownership, records.archive(&id)?.is_some());
        let subjects = || {
            run.attempts
                .iter()
                .map(|attempt| attempt.subject.as_str())
                .chain(run.evaluations.iter().map(|item| item.subject.as_str()))
        };
        if filter
            .repository
            .as_ref()
            .is_some_and(|repository| *repository != run.repository)
            || filter.status.is_some_and(|wanted| wanted != status)
            || filter
                .subject
                .as_ref()
                .is_some_and(|wanted| !subjects().any(|subject| subject == wanted))
        {
            continue;
        }
        let mut events = records.events(&id)?;
        let closed = closed_reason(records.as_ref(), &run, status)?;
        let last_activity = events.pop().map(|(revision, event, _)| Activity {
            revision: revision.to_string(),
            event,
        });
        runs.push(RunSummary {
            subject: run
                .attempts
                .last()
                .map(|attempt| attempt.subject.clone())
                .or_else(|| run.evaluations.last().map(|item| item.subject.clone())),
            attempts: u32::try_from(run.attempts.len()).unwrap_or(u32::MAX),
            run_id: run.id,
            revision: run.revision.to_string(),
            status,
            ownership,
            repository: run.repository,
            baseline: run.baseline,
            scope: run.scope,
            last_activity,
            closed,
        });
    }
    Ok(RunList {
        schema_version: VERSION,
        store_id: records.store_id()?,
        runs,
    })
}

/// What `request show` reports: a recorded request, the run it belongs to
/// and the disposition first recorded for it.
#[derive(Serialize, JsonSchema)]
pub struct RequestRecord {
    schema_version: u32,
    request_id: String,
    /// The run the request opened or addressed; an open's run appears only
    /// in its decision.
    run_id: Option<String>,
    request: Request,
    decision: Response,
}

pub fn show_request(store: &dyn RunStore, request_id: &str) -> Result<RequestRecord> {
    validate_id(request_id)?;
    let missing = || format!("request {request_id} is not recorded in this store");
    if !store.exists() {
        return Err(missing().into());
    }
    let records = store.read()?;
    let Some((payload, result)) = records.request(request_id)? else {
        return Err(match records.retired(request_id)? {
            Some(retired) => format!(
                "request {request_id} was retired with archived run {} at {}",
                retired.run_id, retired.retired_ms
            ),
            None => missing(),
        }
        .into());
    };
    let request: Request = serde_json::from_str(&payload)?;
    let decision: Response = serde_json::from_str(&result)?;
    Ok(RequestRecord {
        schema_version: VERSION,
        request_id: request_id.to_owned(),
        run_id: request_run(&request, &decision).map(str::to_owned),
        request,
        decision,
    })
}

/// The run a stored request and its decision belong to.
pub fn request_run_id(payload: &str, result: &str) -> Result<Option<String>> {
    let request: Request = serde_json::from_str(payload)?;
    let decision: Response = serde_json::from_str(result)?;
    Ok(request_run(&request, &decision).map(str::to_owned))
}

/// What `history` reports: each recorded revision of a run in order and
/// the ownership handoffs.
#[derive(Serialize, JsonSchema)]
pub struct RunHistory {
    schema_version: u32,
    run_id: String,
    store_id: Option<String>,
    ownership: Ownership,
    /// The last event's state equals the current record, and revisions run
    /// from 1 without gaps.
    consistent: bool,
    revisions: Vec<Revision>,
    transfers: Vec<TransferRecord>,
    /// The run's recorded `continue` invocations, oldest first.
    continuations: Vec<super::continuation::ContinuationSummary>,
}

#[derive(Serialize, JsonSchema)]
struct Revision {
    revision: String,
    event: String,
    /// The next step this revision called for.
    next: Next,
    attempts: Vec<AttemptStep>,
    checkpoints: u32,
    evaluations: u32,
    deliveries: u32,
}

#[derive(Serialize, JsonSchema)]
struct AttemptStep {
    attempt_id: String,
    verifier: String,
    subject: String,
    disposition: AttemptState,
    #[serde(skip_serializing_if = "Option::is_none")]
    isolation: Option<crate::isolation::Isolation>,
}

impl RunHistory {
    pub fn store_id(&self) -> Option<&str> {
        self.store_id.as_deref()
    }

    pub fn ownership(&self) -> &Ownership {
        &self.ownership
    }
}

pub fn history(store: &dyn RunStore, run_id: &str) -> Result<RunHistory> {
    validate_id(run_id)?;
    let missing = || format!("run {run_id} is not recorded in this store");
    if !store.exists() {
        return Err(missing().into());
    }
    let records = store.read()?;
    let current = records.run_state(run_id)?.ok_or_else(missing)?;
    let events = records.events(run_id)?;
    let consistent = events.last().is_some_and(|(_, _, state)| *state == current)
        && events
            .iter()
            .enumerate()
            .all(|(index, (revision, _, _))| *revision == index as i64 + 1);
    let mut revisions = Vec::with_capacity(events.len());
    for (revision, event, state) in events {
        let run: Run = serde_json::from_str(&state)
            .map_err(|error| format!("revision {revision} is unreadable: {error}"))?;
        revisions.push(Revision {
            revision: revision.to_string(),
            event,
            next: next_step(&run),
            attempts: run
                .attempts
                .into_iter()
                .map(|attempt| AttemptStep {
                    isolation: attempt.isolation(),
                    attempt_id: attempt.id,
                    verifier: attempt.binding.id,
                    subject: attempt.subject,
                    disposition: attempt.disposition,
                })
                .collect(),
            checkpoints: count(run.checkpoints.len()),
            evaluations: count(run.evaluations.len()),
            deliveries: count(run.deliveries.len()),
        });
    }
    let transfers = records.transfers(run_id)?;
    Ok(RunHistory {
        schema_version: VERSION,
        run_id: run_id.to_owned(),
        store_id: records.store_id()?,
        ownership: Ownership::from_records(&transfers),
        consistent,
        revisions,
        transfers,
        continuations: super::continuation::continuations(records.as_ref(), run_id)?,
    })
}

fn count(length: usize) -> u32 {
    u32::try_from(length).unwrap_or(u32::MAX)
}

/// Whether a run's current state may move to another store.
///
/// An approved attempt holds launch permission on this store's backend and
/// a running one has an effect in flight here; both settle locally first.
/// Reserved and uncertain attempts travel as they are.
pub fn transferable(run_id: &str, state: &str) -> Result<()> {
    let run: Run = serde_json::from_str(state)?;
    if run.id != run_id {
        return Err(format!("the recorded state belongs to run {}, not {run_id}", run.id).into());
    }
    if let Some(attempt) = run.attempts.iter().find(|attempt| {
        matches!(
            attempt.disposition,
            AttemptState::Approved | AttemptState::Running
        )
    }) {
        return Err(format!(
            "attempt {} is {}; launch and reconcile it, or let it settle, before transfer",
            attempt.id,
            match attempt.disposition {
                AttemptState::Approved => "approved",
                _ => "running",
            }
        )
        .into());
    }
    Ok(())
}

/// What `runs search` reports.
#[derive(Serialize, JsonSchema)]
pub struct RunSearch {
    schema_version: u32,
    query: String,
    runs: Vec<RunMatch>,
    /// What was searched and what the result left out; an empty result is
    /// no evidence, not absence.
    coverage: crate::memory::Coverage,
}

#[derive(Serialize, JsonSchema)]
struct RunMatch {
    run_id: String,
    repository: PathBuf,
    /// The branch the run was opened on.
    branch: Option<String>,
    status: RunStatus,
    /// Lines of the run's records that contain every word of the query.
    matches: Vec<String>,
}

const MATCH_LIMIT: usize = 8;
const TAIL: usize = 600;

/// Earlier runs whose records mention every word of `query`: their task,
/// criteria, findings, commands and the end of failing output. It reads
/// what runs recorded, not conversations.
pub fn search_runs(
    store: &dyn RunStore,
    query: &str,
    repository: Option<&Path>,
) -> Result<RunSearch> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return Err("give words to search for".into());
    }
    let mut runs = Vec::new();
    let mut read = 0;
    let mut truncated = false;
    let mut cut_ids = Vec::new();
    if store.exists() {
        let records = store.read()?;
        for (id, state) in records.runs()? {
            let run: Run = serde_json::from_str(&state)
                .map_err(|error| format!("run {id} has an unreadable record: {error}"))?;
            if repository.is_some_and(|wanted| wanted != run.repository) {
                continue;
            }
            read += 1;
            let mut lines: Vec<String> = Vec::new();
            let ownership = Ownership::from_records(&records.transfers(&id)?);
            let status = RunStatus::of(&run, &ownership, records.archive(&id)?.is_some());
            if let Some(reason) = closed_reason(records.as_ref(), &run, status)? {
                lines.push(format!("closed: {reason}"));
            }
            for revision in &run.task_revisions {
                lines.push(format!("task: {}", revision.outcome_text()));
            }
            for criterion in super::criteria::states(&run) {
                let value = serde_json::to_value(&criterion)?;
                lines.push(format!(
                    "criterion {}: {} ({})",
                    value["id"].as_str().unwrap_or_default(),
                    value["statement"].as_str().unwrap_or_default(),
                    value["state"].as_str().unwrap_or_default()
                ));
            }
            for (found, _) in super::findings::open_findings(&run) {
                lines.push(format!(
                    "finding: {} ({})",
                    found.finding.title(),
                    found.finding.path()
                ));
            }
            for attempt in &run.attempts {
                let Some(receipt) = &attempt.receipt else {
                    continue;
                };
                let outcome = serde_json::to_value(receipt.outcome)?;
                let outcome = outcome.as_str().unwrap_or_default().to_owned();
                lines.push(format!(
                    "check `{}`: {outcome}",
                    attempt.binding.argv.join(" ")
                ));
                if receipt.outcome != Outcome::CommandSucceeded
                    && let Some(exit) = receipt.exit()
                {
                    for output in [&exit.stdout, &exit.stderr].into_iter().flatten() {
                        let text = &output.text;
                        let mut start = text.len().saturating_sub(TAIL);
                        while !text.is_char_boundary(start) {
                            start += 1;
                        }
                        lines.extend(
                            text[start..]
                                .lines()
                                .filter(|line| !line.trim().is_empty())
                                .map(|line| format!("output: {}", line.trim())),
                        );
                    }
                }
            }
            let mut matches: Vec<String> = lines
                .into_iter()
                .filter(|line| {
                    let lower = line.to_lowercase();
                    words.iter().all(|word| lower.contains(word.as_str()))
                })
                .collect();
            if matches.is_empty() {
                continue;
            }
            if matches.len() > MATCH_LIMIT {
                matches.truncate(MATCH_LIMIT);
                truncated = true;
                cut_ids.push(id.clone());
            }
            runs.push(RunMatch {
                status,
                branch: run.checkout.as_ref().and_then(|bound| bound.branch.clone()),
                repository: run.repository,
                run_id: id,
                matches,
            });
        }
    }
    let mut coverage = crate::memory::Coverage::new(vec![if store.exists() {
        match repository {
            Some(repository) => format!("{read} runs of {}", repository.display()),
            None => format!("{read} runs in the store"),
        }
    } else {
        "no run store".to_owned()
    }]);
    coverage.truncated = truncated;
    coverage.omitted_ids = cut_ids;
    let coverage = coverage.conclude(runs.len());
    Ok(RunSearch {
        schema_version: VERSION,
        query: query.to_owned(),
        runs,
        coverage,
    })
}
