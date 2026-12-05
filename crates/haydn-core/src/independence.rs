//! Whose review counts as independent (ADR 0074), judged from the events
//! host hooks recorded, never from what a submission says.
//!
//! The reviewer is the agent the session launched for the review; the
//! implementers are whoever the run's edit events name. A review is
//! independent when it did not come from the implementing session's own
//! thread or from an agent that also edited the run. A feature, a
//! refactor or an arena decision also needs the reviewer's model family to
//! differ from the implementer's. A family nobody reported cannot be
//! compared, so only the agent check applies and the report says so.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::detect::{Event, Observation};

/// Who did something in a session, as far as the host reported it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Actor {
    pub session: String,
    /// The delegated agent: the identifier an edit payload carries, or the
    /// launching call of a reviewer. `None` for the session's own thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The kind of agent launched, for a reviewer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// The model the actor runs, when the host said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Who reviewed a run and who implemented it, taken from its events.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewIdentity {
    /// The latest reviewer launched for the run, when one was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<Actor>,
    /// Everyone whose edits the run recorded.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub implementers: Vec<Actor>,
}

impl ReviewIdentity {
    /// Whether the events said anything: without them, as on a host that
    /// reports none, only an operator's attestation can show independence.
    pub fn known(&self) -> bool {
        self.reviewer.is_some() || !self.implementers.is_empty()
    }
}

/// What kind of work a run is, which decides how much independence it needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunKind {
    /// A change small enough to need no evaluation.
    Oneliner,
    Bugfix,
    Feature,
    Refactor,
    /// Work judged by a measurement the report gates hold.
    Perf,
    /// A decision between competing options.
    Arena,
}

impl RunKind {
    /// Whether the reviewer must come from another model family.
    fn needs_other_family(self) -> bool {
        matches!(self, Self::Feature | Self::Refactor | Self::Arena)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Oneliner => "oneliner",
            Self::Bugfix => "bugfix",
            Self::Feature => "feature",
            Self::Refactor => "refactor",
            Self::Perf => "perf",
            Self::Arena => "arena",
        }
    }
}

/// The words that name a family, as data: this crate names no vendor (ADR 0051).
const FAMILIES: &str = include_str!("families.txt");

/// The family of a model identifier, or `None` when the table has none for it.
pub fn family(model: &str) -> Option<&'static str> {
    let model = model.to_lowercase();
    FAMILIES
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once(' '))
        .find(|(word, _)| model.contains(word))
        .map(|(_, family)| family)
}

/// Whether a launched agent's kind says it reviews or evaluates.
pub fn reviews(role: &str) -> bool {
    let role = role.to_lowercase();
    role.contains("reviewer") || role.contains("evaluator")
}

/// Who reviewed and who implemented, from the events of a run (each with
/// its session) and of the sessions they came from, oldest first.
pub fn identify<'a>(events: impl IntoIterator<Item = (&'a str, &'a Event)>) -> ReviewIdentity {
    let events: Vec<_> = events.into_iter().collect();
    let model_of = |session: &str| {
        events
            .iter()
            .rev()
            .find_map(|(held, event)| match &event.observation {
                Observation::Model { model } if *held == session => Some(model.clone()),
                _ => None,
            })
    };
    let mut identity = ReviewIdentity::default();
    for (session, event) in &events {
        match &event.observation {
            Observation::Edit { agent, .. } => {
                let actor = Actor {
                    session: (*session).to_owned(),
                    agent: agent.clone(),
                    role: None,
                    model: if agent.is_none() {
                        model_of(session)
                    } else {
                        None
                    },
                };
                if !identity
                    .implementers
                    .iter()
                    .any(|held| (&held.session, &held.agent) == (&actor.session, &actor.agent))
                {
                    identity.implementers.push(actor);
                }
            }
            Observation::Agent {
                subagent_type: Some(role),
                model,
                call,
                ..
            } if reviews(role) => {
                identity.reviewer = Some(Actor {
                    session: (*session).to_owned(),
                    agent: call.clone(),
                    role: Some(role.clone()),
                    model: model.clone().or_else(|| model_of(session)),
                });
            }
            _ => {}
        }
    }
    identity
}

/// Whether the family check applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FamilyCheck {
    /// The kind of run does not ask for it.
    NotRequired,
    /// Both sides' families are known and differ.
    Passed,
    /// A model was not reported or is not in the table.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Standing {
    Independent(FamilyCheck),
    /// It does not count, for this reason.
    Not(String),
}

/// Whether the review counts as independent for a run of `kind`.
pub fn judge(identity: &ReviewIdentity, kind: Option<RunKind>) -> Standing {
    let Some(reviewer) = &identity.reviewer else {
        return Standing::Not(
            "no reviewer agent was launched for this run, so the review came from the implementing thread"
                .to_owned(),
        );
    };
    if let Some(agent) = &reviewer.agent
        && identity
            .implementers
            .iter()
            .any(|held| held.agent.as_ref() == Some(agent))
    {
        return Standing::Not("the reviewing agent also edited this run".to_owned());
    }
    let Some(kind) = kind.filter(|kind| kind.needs_other_family()) else {
        return Standing::Independent(FamilyCheck::NotRequired);
    };
    let reviewing = reviewer.model.as_deref().and_then(family);
    let implementing: Vec<_> = identity
        .implementers
        .iter()
        .map(|held| held.model.as_deref().and_then(family))
        .collect();
    match reviewing {
        Some(reviewing) if !implementing.is_empty() && implementing.iter().all(Option::is_some) => {
            if implementing.contains(&Some(reviewing)) {
                Standing::Not(format!(
                    "the reviewer and the implementer are both model family {reviewing}, and a {} run needs different families",
                    kind.name()
                ))
            } else {
                Standing::Independent(FamilyCheck::Passed)
            }
        }
        _ => Standing::Independent(FamilyCheck::Unknown),
    }
}

fn shorten(text: &str) -> String {
    text.chars().take(12).collect()
}

fn describe_actor(actor: &Actor) -> String {
    let mut text = match (&actor.role, &actor.agent) {
        (Some(role), Some(agent)) => format!("agent `{role}` ({})", shorten(agent)),
        (Some(role), None) => format!("agent `{role}`"),
        (None, Some(agent)) => format!("agent {}", shorten(agent)),
        (None, None) => "the session's own thread".to_owned(),
    };
    text.push_str(&format!(", session {}", shorten(&actor.session)));
    match actor.model.as_deref() {
        Some(model) => match family(model) {
            Some(family) => text.push_str(&format!(", model {model} (family {family})")),
            None => text.push_str(&format!(", model {model} (family unknown)")),
        },
        None => text.push_str(", model not reported"),
    }
    text
}

/// A paragraph for a report: who reviewed, who implemented, and whether it counts.
pub fn describe(identity: &ReviewIdentity, kind: Option<RunKind>) -> String {
    let reviewer = identity.reviewer.as_ref().map_or_else(
        || "no reviewer agent was launched".to_owned(),
        describe_actor,
    );
    let implementers = if identity.implementers.is_empty() {
        "no edits were recorded".to_owned()
    } else {
        identity
            .implementers
            .iter()
            .map(describe_actor)
            .collect::<Vec<_>>()
            .join("; ")
    };
    let verdict = match judge(identity, kind) {
        Standing::Not(reason) => format!(
            "It does not count: {reason}. Launch the reviewer as a separate agent{}, or attest the review with `haydn evaluate record`, which the user confirms in the chat.",
            if kind.is_some_and(RunKind::needs_other_family) {
                " from another model family"
            } else {
                ""
            }
        ),
        Standing::Independent(FamilyCheck::Passed) => {
            "It counts: a separate agent from another model family.".to_owned()
        }
        Standing::Independent(FamilyCheck::NotRequired) => {
            "It counts: a separate agent; this kind of run does not ask for another model family."
                .to_owned()
        }
        Standing::Independent(FamilyCheck::Unknown) => {
            "It counts as a separate agent. The family check did not run: a model was not reported or is not one the table knows."
                .to_owned()
        }
    };
    format!("Reviewed by {reviewer}. Implemented by {implementers}. {verdict}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(observation: Observation) -> Event {
        Event {
            observation,
            repo: None,
            tree: None,
            at_ms: 0,
        }
    }

    fn model(name: &str) -> Event {
        at(Observation::Model {
            model: name.to_owned(),
        })
    }

    fn edit(agent: Option<&str>) -> Event {
        at(Observation::Edit {
            paths: vec!["a.rs".to_owned()],
            attempts: None,
            agent: agent.map(str::to_owned),
        })
    }

    fn launch(role: &str, model: Option<&str>, call: &str) -> Event {
        at(Observation::Agent {
            subagent_type: Some(role.to_owned()),
            model: model.map(str::to_owned),
            call: Some(call.to_owned()),
            packet_hashes: Vec::new(),
            prompt_reported: false,
        })
    }

    fn who<'a>(events: &'a [(&'a str, Event)]) -> ReviewIdentity {
        identify(events.iter().map(|(session, event)| (*session, event)))
    }

    #[test]
    fn a_review_from_the_implementing_thread_does_not_count() {
        let identity = who(&[("s1", edit(None))]);
        assert!(identity.known());
        for kind in [None, Some(RunKind::Bugfix), Some(RunKind::Feature)] {
            assert!(
                matches!(judge(&identity, kind), Standing::Not(_)),
                "{kind:?}"
            );
        }
        assert!(describe(&identity, None).contains("no reviewer agent was launched"));
    }

    #[test]
    fn a_launched_reviewer_counts_as_a_distinct_agent() {
        let identity = who(&[
            ("s1", model("sonnet-5-5")),
            ("s1", edit(None)),
            ("s1", launch("haydn:haydn-evaluator", None, "toolu_9")),
        ]);
        // The same family as the implementer, which only a feature or a refactor minds.
        assert_eq!(
            judge(&identity, Some(RunKind::Bugfix)),
            Standing::Independent(FamilyCheck::NotRequired)
        );
        assert_eq!(
            judge(&identity, None),
            Standing::Independent(FamilyCheck::NotRequired)
        );
        assert!(
            matches!(judge(&identity, Some(RunKind::Refactor)), Standing::Not(why) if why.contains("sonnet"))
        );
        assert!(matches!(
            judge(&identity, Some(RunKind::Feature)),
            Standing::Not(_)
        ));
        assert!(matches!(
            judge(&identity, Some(RunKind::Arena)),
            Standing::Not(_)
        ));
    }

    #[test]
    fn a_reviewer_of_another_family_passes_the_family_check() {
        let identity = who(&[
            ("s1", model("sonnet-5-5")),
            ("s1", edit(None)),
            ("s1", launch("haydn-reviewer", Some("opus"), "t")),
        ]);
        assert_eq!(
            judge(&identity, Some(RunKind::Refactor)),
            Standing::Independent(FamilyCheck::Passed)
        );
        let text = describe(&identity, Some(RunKind::Refactor));
        assert!(
            text.contains("haydn-reviewer")
                && text.contains("family opus")
                && text.contains("family sonnet"),
            "{text}"
        );
    }

    #[test]
    fn an_unknown_family_on_either_side_falls_back_to_the_agent_check() {
        for events in [
            // The implementer's model was never reported.
            vec![
                ("s1", edit(None)),
                ("s1", launch("haydn-evaluator", Some("opus"), "t")),
            ],
            // The reviewer inherits a model the table does not know.
            vec![
                ("s1", model("my-local-model")),
                ("s1", edit(None)),
                ("s1", launch("haydn-evaluator", None, "t")),
            ],
            // An agent wrote the edits, and its model is not reported.
            vec![
                ("s1", model("opus-4")),
                ("s1", edit(Some("agent-7"))),
                ("s1", launch("haydn-evaluator", Some("opus"), "t")),
            ],
        ] {
            let identity = who(&events);
            assert_eq!(
                judge(&identity, Some(RunKind::Feature)),
                Standing::Independent(FamilyCheck::Unknown)
            );
            assert!(
                describe(&identity, Some(RunKind::Feature)).contains("family check did not run")
            );
        }
    }

    #[test]
    fn an_agent_that_also_edited_the_run_does_not_count_as_its_reviewer() {
        let identity = who(&[
            ("s1", edit(Some("toolu_9"))),
            ("s1", launch("haydn-evaluator", Some("opus"), "toolu_9")),
        ]);
        assert!(
            matches!(judge(&identity, None), Standing::Not(why) if why.contains("also edited"))
        );
    }

    #[test]
    fn the_latest_reviewer_and_each_implementer_once_are_named() {
        let identity = who(&[
            ("s1", edit(None)),
            ("s1", edit(None)),
            ("s2", edit(Some("a"))),
            ("s1", launch("haydn-evaluator", Some("opus"), "first")),
            ("s1", launch("something-else", None, "x")),
            ("s1", launch("haydn-reviewer", Some("gpt-5"), "second")),
        ]);
        assert_eq!(identity.implementers.len(), 2);
        let reviewer = identity.reviewer.unwrap();
        assert_eq!(reviewer.agent.as_deref(), Some("second"));
        assert_eq!(reviewer.role.as_deref(), Some("haydn-reviewer"));
    }

    #[test]
    fn the_family_table_knows_each_family_it_lists_and_falls_back_to_unknown() {
        let lines: Vec<_> = FAMILIES
            .lines()
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| line.split_once(' '))
            .collect();
        assert!(lines.len() >= 6);
        for (word, name) in lines {
            for model in [
                format!("{word}4"),
                format!("vendor/{word}-large"),
                format!("x-{word}1").to_uppercase(),
            ] {
                assert_eq!(family(&model), Some(name), "{model}");
            }
        }
        for (model, expected) in [
            ("opus-4-1", Some("opus")),
            ("sonnet", Some("sonnet")),
            ("gpt-5.1", Some("gpt")),
            ("llama-3", None),
            ("", None),
        ] {
            assert_eq!(family(model), expected, "{model}");
        }
    }

    #[test]
    fn the_same_events_give_the_same_judgement() {
        let events = [
            ("s1", model("sonnet-5-5")),
            ("s1", edit(None)),
            ("s1", launch("haydn-evaluator", Some("opus"), "t")),
        ];
        assert_eq!(who(&events), who(&events));
        let identity = who(&events);
        let text = describe(&identity, Some(RunKind::Feature));
        assert_eq!(text, describe(&identity, Some(RunKind::Feature)));
        let stored = serde_json::to_string(&identity).unwrap();
        assert_eq!(
            serde_json::from_str::<ReviewIdentity>(&stored).unwrap(),
            identity
        );
    }

    #[test]
    fn an_identity_with_no_events_is_not_known() {
        assert!(!who(&[("s1", at(Observation::Stop))]).known());
    }
}
