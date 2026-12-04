//! Portable receipt export: one settled attempt, or one recorded delivery
//! with the attempts it cites, read from the run and its event history.

use serde::Deserialize;
use serde::de::IgnoredAny;

use super::receipt::Evidence;
use super::response::Disposition;
use super::{Attempt, AttemptState, Response, Run, load_run, validate_id};
use crate::Result;
use crate::artifacts::digest;
use crate::coordinator::ports::{Records, RunStore};
use crate::receipts::{
    AttemptSection, Body, CitedAttempt, DeliverySection, Document, Output, RunSection, Runner,
    Signer, Stream, Times, Verifier, canonical,
};

/// Which receipt `receipt export` writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// The run's latest settled attempt.
    Latest,
    /// An attempt by id, or by its 1-based position in the run.
    Attempt(String),
    /// The run's latest recorded delivery.
    Delivery,
}

/// What one historical revision recorded, as much as the receipt needs.
#[derive(Deserialize)]
pub(super) struct Snapshot {
    #[serde(default)]
    lease: Option<Stamp>,
    baseline: String,
    policy_tree: String,
    attempts: Vec<Seen>,
    #[serde(default)]
    deliveries: Vec<SeenDelivery>,
}

#[derive(Deserialize)]
struct Stamp {
    renewed_at_ms: u64,
}

#[derive(Deserialize)]
pub(super) struct Seen {
    id: String,
    runner: Option<String>,
    pub(super) disposition: AttemptState,
    pub(super) receipt: Option<IgnoredAny>,
}

#[derive(Deserialize)]
struct SeenDelivery {
    id: String,
}

/// The run's history, read once.
pub(super) struct History {
    snapshots: Vec<Snapshot>,
    /// `(request id, decision)` for every recorded request of the run.
    decisions: Vec<(String, Disposition)>,
}

impl History {
    pub(super) fn read(records: &dyn Records, run: &str) -> Result<Self> {
        let mut snapshots = Vec::new();
        for (revision, _, state) in records.events(run)? {
            snapshots.push(
                serde_json::from_str(&state)
                    .map_err(|error| format!("revision {revision} is unreadable: {error}"))?,
            );
        }
        let decisions = records
            .requests()?
            .into_iter()
            .filter_map(|(id, _, result)| {
                let response: Response = serde_json::from_str(&result).ok()?;
                (response.run_id() == Some(run)).then_some((id, response.disposition))
            })
            .collect();
        Ok(Self {
            snapshots,
            decisions,
        })
    }

    /// The clock reading of the first revision where `holds` is true.
    fn first(&self, holds: impl Fn(&Snapshot) -> bool) -> Option<&Snapshot> {
        self.snapshots.iter().find(|snapshot| holds(snapshot))
    }

    fn when(&self, holds: impl Fn(&Snapshot) -> bool) -> Option<u64> {
        self.first(holds)?
            .lease
            .as_ref()
            .map(|stamp| stamp.renewed_at_ms)
    }

    pub(super) fn attempt_time(&self, id: &str, holds: impl Fn(&Seen) -> bool) -> Option<u64> {
        self.when(|snapshot| {
            snapshot
                .attempts
                .iter()
                .any(|seen| seen.id == id && holds(seen))
        })
    }

    fn request(&self, matches: impl Fn(&Disposition) -> bool) -> Option<String> {
        self.decisions
            .iter()
            .find(|(_, disposition)| matches(disposition))
            .map(|(id, _)| id.clone())
    }
}

/// Export a portable receipt for `run_id`, signed when a signer is given.
pub fn export_receipt(
    store: &dyn RunStore,
    run_id: &str,
    selection: &Selection,
    signer: Option<&dyn Signer>,
) -> Result<Document> {
    validate_id(run_id)?;
    let missing = || format!("run {run_id} is not recorded in this store");
    if !store.exists() {
        return Err(missing().into());
    }
    let records = store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or_else(missing)?;
    let history = History::read(records.as_ref(), run_id)?;
    let section = RunSection {
        run_id: run.id.clone(),
        revision: run.revision,
        store_id: records.store_id()?,
        repository: run.repository.display().to_string(),
    };
    let body = match selection {
        Selection::Delivery => delivery_body(&run, &history, section)?,
        Selection::Latest | Selection::Attempt(_) => {
            let attempt = select(&run, selection)?;
            Body::Verification {
                run: section,
                attempt: Box::new(attempt_section(&run, &history, attempt)?),
            }
        }
    };
    Document::seal(body, signer)
}

fn select<'a>(run: &'a Run, selection: &Selection) -> Result<&'a Attempt> {
    match selection {
        Selection::Attempt(wanted) => {
            let found = run
                .attempts
                .iter()
                .find(|attempt| attempt.id == *wanted)
                .or_else(|| {
                    let position = wanted.parse::<usize>().ok()?.checked_sub(1)?;
                    run.attempts.get(position)
                })
                .ok_or_else(|| format!("run {} has no attempt {wanted}", run.id))?;
            if found.receipt.is_none() {
                return Err(format!(
                    "attempt {} has not settled; only a settled attempt has a receipt",
                    found.id
                )
                .into());
            }
            Ok(found)
        }
        _ => run
            .attempts
            .iter()
            .rev()
            .find(|attempt| attempt.receipt.is_some())
            .ok_or_else(|| format!("run {} has no settled attempt", run.id).into()),
    }
}

fn delivery_body(run: &Run, history: &History, section: RunSection) -> Result<Body> {
    let delivery = run
        .deliveries
        .last()
        .ok_or_else(|| format!("run {} has recorded no delivery", run.id))?;
    let evidence = &delivery.evidence;
    let mut attempts = Vec::new();
    for (verifier, attempt_id) in &evidence.verifier_attempts {
        let attempt = run
            .attempts
            .iter()
            .find(|attempt| attempt.id == *attempt_id && attempt.receipt.is_some())
            .ok_or_else(|| {
                format!(
                    "delivery {} cites {verifier} attempt {attempt_id}, which has no receipt",
                    delivery.id
                )
            })?;
        attempts.push(attempt_section(run, history, attempt)?);
    }
    let id = delivery.id.clone();
    Ok(Body::Delivery {
        run: section,
        delivery: Box::new(DeliverySection {
            request_id: history.request(|disposition| {
                matches!(disposition, Disposition::LocalDeliveryRecorded { delivery_id, .. } if *delivery_id == id)
            }),
            recorded_ms: history
                .when(|snapshot| snapshot.deliveries.iter().any(|seen| seen.id == id)),
            delivery_id: id,
            base_tree: evidence.baseline.clone(),
            candidate_tree: evidence.subject.clone(),
            policy_tree: evidence.policy_tree.clone(),
            task_revision: evidence.task_revision,
            target_ref: evidence.target_ref.clone(),
            observed_target_tree: evidence.observed_target_tree.clone(),
            policy_ref: evidence.policy_ref.clone(),
            observed_policy_tree: evidence.observed_policy_tree.clone(),
            verifier_attempts: evidence
                .verifier_attempts
                .iter()
                .map(|(verifier, attempt_id)| CitedAttempt {
                    verifier: verifier.clone(),
                    attempt_id: attempt_id.clone(),
                    case_detail: evidence.case_detail.get(verifier).copied(),
                })
                .collect(),
            independent_evaluation_id: evidence.independent_evaluation_id.clone(),
        }),
        attempts,
    })
}

fn attempt_section(run: &Run, history: &History, attempt: &Attempt) -> Result<AttemptSection> {
    let receipt = attempt
        .receipt
        .as_ref()
        .ok_or_else(|| format!("attempt {} has not settled", attempt.id))?;
    let id = attempt.id.as_str();
    let reserved = history.first(|snapshot| snapshot.attempts.iter().any(|seen| seen.id == id));
    let exit = receipt.exit();
    let mut outputs = Vec::new();
    if let Some(exit) = exit {
        for (stream, output) in [
            (Stream::Stdout, &exit.stdout),
            (Stream::Stderr, &exit.stderr),
        ] {
            if let Some(output) = output {
                outputs.push(Output::new(stream, output.text.clone(), output.truncated));
            }
        }
    }
    let (runtime, image) = match attempt.runner.as_deref() {
        Some(identity) => match identity.split_once(":sha256:") {
            Some((runtime, image)) => (Some(runtime.to_owned()), Some(format!("sha256:{image}"))),
            None => (Some(identity.to_owned()), None),
        },
        None => (None, None),
    };
    Ok(AttemptSection {
        attempt_id: attempt.id.clone(),
        request_id: history.request(|disposition| {
            matches!(disposition, Disposition::Reserved(decision) if decision.attempt_id == id)
        }),
        launch_request_id: history.request(|disposition| {
            matches!(disposition, Disposition::LaunchClaimed(decision) if decision.attempt_id == id)
        }),
        base_tree: reserved.map_or(&run.baseline, |snapshot| &snapshot.baseline).clone(),
        candidate_tree: attempt.subject.clone(),
        policy_tree: reserved
            .map_or(&run.policy_tree, |snapshot| &snapshot.policy_tree)
            .clone(),
        task_revision: attempt.task_revision,
        verifier: Verifier {
            binding_id: attempt.binding.id.clone(),
            stage: attempt.binding.stage.clone(),
            criterion: attempt.binding.criterion.clone(),
            source: attempt.source.clone(),
            argv: attempt.binding.argv.clone(),
            binding_digest: digest(&canonical(&attempt.binding)?),
        },
        runner: Runner {
            approved: attempt.runner.clone(),
            runtime,
            image,
            executed: exit.and_then(|exit| exit.runner.clone()),
        },
        isolation: attempt.isolation(),
        limits: exit.and_then(|exit| exit.limits),
        enforcement: exit.and_then(|exit| exit.enforcement.clone()),
        outcome: receipt.outcome,
        cause: receipt.cause().cloned(),
        case_evidence: exit.map(|exit| {
            let results = attempt
                .binding
                .report
                .as_ref()
                .zip(exit.stdout.as_ref())
                .and_then(|(report, stdout)| {
                    crate::reports::case_results(report.format, &stdout.text)
                });
            crate::honest::assess(results.as_ref(), None)
        }),
        selection: attempt.selection.clone(),
        exit_code: exit.map(|exit| exit.exit_code),
        exit_source: exit.map(|exit| exit.source.clone()),
        detail: match &receipt.evidence {
            Evidence::Launch { detail, .. } => Some(detail.clone()),
            _ => None,
        },
        outputs,
        times: Times {
            reserved_ms: reserved
                .and_then(|snapshot| snapshot.lease.as_ref())
                .map(|stamp| stamp.renewed_at_ms),
            approved_ms: history.attempt_time(id, |seen| seen.runner.is_some()),
            launched_ms: history.attempt_time(id, |seen| {
                seen.disposition == AttemptState::Running || seen.receipt.is_some()
            }),
            settled_ms: history.attempt_time(id, |seen| seen.receipt.is_some()),
        },
    })
}
