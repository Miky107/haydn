use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Checkpoint {
    pub id: String,
    pub verifier: Option<String>,
    pub reason: Option<String>,
    pub state: State,
    pub reached_at_attempt: Option<String>,
    pub step: Option<Step>,
}

#[derive(Clone, Copy, Eq, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Armed,
    Held,
    Released,
    Withdrawn,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Step {
    pub attempt_id: String,
    pub consumed: bool,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Control {
    Step { attempt_id: String },
    Continue,
    Withdraw,
}

impl Checkpoint {
    pub fn armed(id: String, verifier: Option<String>, reason: Option<String>) -> Self {
        Self {
            id,
            verifier,
            reason,
            state: State::Armed,
            reached_at_attempt: None,
            step: None,
        }
    }

    pub fn matches(&self, verifier: &str) -> bool {
        self.verifier.as_deref().is_none_or(|id| id == verifier)
    }

    pub fn blocks(&self, verifier: &str, attempt_id: &str) -> bool {
        self.state == State::Held
            && self.matches(verifier)
            && !self
                .step
                .as_ref()
                .is_some_and(|step| !step.consumed && step.attempt_id == attempt_id)
    }
}

pub struct Boundary {
    pub newly_held: bool,
    pub blocking_ids: Vec<String>,
}

pub fn before_launch(checkpoints: &mut [Checkpoint], verifier: &str, attempt_id: &str) -> Boundary {
    let mut boundary = Boundary {
        newly_held: false,
        blocking_ids: Vec::new(),
    };
    for checkpoint in checkpoints
        .iter_mut()
        .filter(|checkpoint| checkpoint.matches(verifier))
    {
        if checkpoint.state == State::Armed {
            checkpoint.state = State::Held;
            checkpoint.reached_at_attempt = Some(attempt_id.to_owned());
            boundary.newly_held = true;
        }
        if checkpoint.blocks(verifier, attempt_id) {
            boundary.blocking_ids.push(checkpoint.id.clone());
        }
    }
    if boundary.blocking_ids.is_empty() {
        for checkpoint in checkpoints
            .iter_mut()
            .filter(|checkpoint| checkpoint.state == State::Held && checkpoint.matches(verifier))
        {
            if let Some(step) = &mut checkpoint.step {
                step.consumed = true;
            }
        }
    }
    boundary
}
