//! What every packet opens with: the request and what the run promises, in
//! the requester's words. An interrogation's adversary and judge and a run
//! graph node each read these; each adds only its own material after them.

use schemars::JsonSchema;
use serde::Serialize;

use super::criteria::{self, Proof};
use super::*;

/// One promise the run makes, with what proves it when it has a proof.
#[derive(Serialize, JsonSchema)]
pub(super) struct PacketCriterion {
    pub(super) id: String,
    pub(super) statement: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) proof: Option<Proof>,
}

/// Which of the run's recorded tasks a request falls back to.
#[derive(Clone, Copy)]
pub(super) enum Asked {
    /// What was asked before the first revision changed it.
    First,
    /// What the run is held to now.
    Latest,
}

pub(super) struct Opening {
    pub(super) request: Option<String>,
    pub(super) criteria: Vec<PacketCriterion>,
}

/// The request, `given` or else the run's recorded task, and the run's open
/// criteria followed by the criteria written into the task.
pub(super) fn opening(run: &Run, given: Option<String>, asked: Asked) -> Opening {
    let request = given.or_else(|| match asked {
        Asked::First => run
            .task_revisions
            .first()
            .and_then(|task| task.initial_outcome().map(str::to_owned)),
        Asked::Latest => run
            .task_revisions
            .last()
            .map(|task| task.outcome_text().to_owned()),
    });
    let task = run.task_revisions.last().into_iter().flat_map(|task| {
        task.criteria_text()
            .iter()
            .enumerate()
            .map(|(index, statement)| PacketCriterion {
                id: format!("task-{}", index + 1),
                statement: statement.clone(),
                proof: None,
            })
    });
    let criteria = criteria::open_proofs(run)
        .into_iter()
        .map(|(id, statement, proof)| PacketCriterion {
            id,
            statement,
            proof: Some(proof),
        })
        .chain(task)
        .collect();
    Opening { request, criteria }
}

/// The identifier and statement of each criterion the run proves, for a
/// packet that names no proofs.
pub(super) fn proved(opening: &Opening) -> Vec<(String, String)> {
    opening
        .criteria
        .iter()
        .filter(|criterion| criterion.proof.is_some())
        .map(|criterion| (criterion.id.clone(), criterion.statement.clone()))
        .collect()
}
