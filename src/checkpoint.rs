use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize, JsonSchema)]
pub struct Checkpoint {
    pub id: String,
    /// The managed transition the hold stops; older runs only armed verifier launches.
    #[serde(default)]
    pub transition: Transition,
    pub verifier: Option<String>,
    pub reason: Option<String>,
    pub state: State,
    pub reached_at_attempt: Option<String>,
    /// The subject tree whose delivery or integration reached the hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reached_at_subject: Option<String>,
    pub step: Option<Step>,
}

/// A run pause holds every managed transition, including admission of new work.
#[derive(Clone, Copy, Default, Debug, Eq, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Transition {
    #[default]
    VerifierLaunch,
    Delivery,
    Integration,
    Pause,
}

impl Transition {
    pub fn is_verifier_launch(&self) -> bool {
        *self == Self::VerifierLaunch
    }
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
    pub fn armed(
        id: String,
        transition: Transition,
        verifier: Option<String>,
        reason: Option<String>,
    ) -> Self {
        Self {
            id,
            transition,
            verifier,
            reason,
            state: State::Armed,
            reached_at_attempt: None,
            reached_at_subject: None,
            step: None,
        }
    }

    pub fn pause(id: String, reason: Option<String>) -> Self {
        Self {
            state: State::Held,
            ..Self::armed(id, Transition::Pause, None, reason)
        }
    }

    /// Whether the hold covers launching this verifier.
    pub fn matches(&self, verifier: &str) -> bool {
        match self.transition {
            Transition::Pause => true,
            Transition::VerifierLaunch => self.verifier.as_deref().is_none_or(|id| id == verifier),
            Transition::Delivery | Transition::Integration => false,
        }
    }

    pub fn covers(&self, transition: Transition) -> bool {
        self.transition == Transition::Pause || self.transition == transition
    }

    pub fn is_held_pause(&self) -> bool {
        self.transition == Transition::Pause && self.state == State::Held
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

/// Reach every armed hold on a delivery or integration of `subject` and report the ones that block it.
pub fn before_transition(
    checkpoints: &mut [Checkpoint],
    transition: Transition,
    subject: &str,
) -> Boundary {
    let mut boundary = Boundary {
        newly_held: false,
        blocking_ids: Vec::new(),
    };
    for checkpoint in checkpoints
        .iter_mut()
        .filter(|checkpoint| checkpoint.covers(transition))
    {
        if checkpoint.state == State::Armed {
            checkpoint.state = State::Held;
            checkpoint.reached_at_subject = Some(subject.to_owned());
            boundary.newly_held = true;
        }
        if checkpoint.state == State::Held {
            boundary.blocking_ids.push(checkpoint.id.clone());
        }
    }
    boundary
}

/// The held run pauses that refuse admission of new work.
pub fn pauses(checkpoints: &[Checkpoint]) -> Vec<String> {
    checkpoints
        .iter()
        .filter(|checkpoint| checkpoint.is_held_pause())
        .map(|checkpoint| checkpoint.id.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_hold_is_reached_once_and_spares_launches() {
        let mut holds = vec![Checkpoint::armed(
            "d".into(),
            Transition::Delivery,
            None,
            None,
        )];
        assert!(!holds[0].matches("unit"));
        assert!(
            before_launch(&mut holds, "unit", "a")
                .blocking_ids
                .is_empty()
        );
        assert!(holds[0].state == State::Armed);
        let reached = before_transition(&mut holds, Transition::Delivery, "tree");
        assert!(reached.newly_held);
        assert_eq!(reached.blocking_ids, ["d"]);
        assert_eq!(holds[0].reached_at_subject.as_deref(), Some("tree"));
        let again = before_transition(&mut holds, Transition::Delivery, "other");
        assert!(!again.newly_held);
        assert_eq!(holds[0].reached_at_subject.as_deref(), Some("tree"));
        assert!(
            before_transition(&mut holds, Transition::Integration, "tree")
                .blocking_ids
                .is_empty()
        );
    }

    #[test]
    fn integration_hold_matches_only_integration() {
        let mut holds = vec![Checkpoint::armed(
            "i".into(),
            Transition::Integration,
            None,
            None,
        )];
        assert!(
            before_transition(&mut holds, Transition::Delivery, "tree")
                .blocking_ids
                .is_empty()
        );
        let reached = before_transition(&mut holds, Transition::Integration, "tree");
        assert_eq!(reached.blocking_ids, ["i"]);
    }

    #[test]
    fn pause_holds_every_transition_until_released() {
        let mut holds = vec![Checkpoint::pause("p".into(), None)];
        assert_eq!(pauses(&holds), ["p"]);
        assert_eq!(before_launch(&mut holds, "unit", "a").blocking_ids, ["p"]);
        for transition in [Transition::Delivery, Transition::Integration] {
            let boundary = before_transition(&mut holds, transition, "tree");
            assert!(!boundary.newly_held);
            assert_eq!(boundary.blocking_ids, ["p"]);
        }
        holds[0].state = State::Released;
        assert!(pauses(&holds).is_empty());
        assert!(
            before_launch(&mut holds, "unit", "a")
                .blocking_ids
                .is_empty()
        );
    }

    #[test]
    fn older_checkpoints_read_as_verifier_launch_holds() {
        let held: Checkpoint = serde_json::from_str(
            r#"{"id":"c","verifier":null,"reason":null,"state":"held","reached_at_attempt":"a","step":null}"#,
        )
        .unwrap();
        assert!(held.transition.is_verifier_launch());
        assert!(held.matches("unit"));
    }
}
