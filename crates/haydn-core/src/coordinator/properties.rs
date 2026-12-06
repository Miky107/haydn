//! A formal lever's properties (ADR 0087). The lever declares the names it
//! checks and prints its result in a report format Haydn reads; each
//! property gets a status from that report. A broken property becomes a
//! criterion that the code reproduces its counterexample, proved by a
//! verifier that runs on the real code. A property that turns green while
//! only the model changed is a model fix, not a code fix: delivery needs a
//! decision that says why the model was wrong.
//!
//! Nothing here reads a counterexample or a chart: the lever prints them
//! between evidence markers and Haydn keeps their digests.

use super::lever_gate::{self, LeverGate};
use super::*;
use crate::detect::{EntryKind, Observation};
use crate::levers;
use crate::reports::properties::Status;
use ports::SessionRecord;

pub(super) const UNBOUND: &str = "counterexample_unbound";
pub(super) const MODEL_ONLY: &str = "counterexample_model_only";
pub(super) const BROKEN: &str = "property_broken";
pub(super) const UNCHECKED: &str = "property_unchecked";

/// One property's status on a candidate, as the lever's report gave it.
#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Observed {
    pub name: String,
    pub status: Status,
}

/// A decision that retires a counterexample criterion: the words the agent
/// logged with `haydn log --kind decision`, kept as written.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct Decided {
    pub text: String,
    pub at_ms: u64,
}

/// The status of every declared property in the lever's stdout, each
/// unchecked when the report cannot be read; and why, when it cannot.
pub(super) fn read(
    run: &Run,
    lever: &levers::Binding,
    verifier: &str,
    attempt: &Attempt,
) -> (Vec<Observed>, Option<String>) {
    if lever.properties.is_empty() {
        return (Vec::new(), None);
    }
    let format = run
        .bindings
        .iter()
        .find(|binding| binding.id == verifier)
        .and_then(|binding| binding.report.as_ref())
        .map(|report| report.format);
    let stdout = attempt
        .receipt
        .as_ref()
        .and_then(|receipt| receipt.exit())
        .and_then(|exit| exit.stdout.as_ref());
    let outcome = match (format, stdout) {
        (Some(_), Some(stdout)) if stdout.truncated => {
            Err("the report was cut at the output limit, so it says nothing; print less".to_owned())
        }
        (Some(format), Some(stdout)) => {
            crate::reports::properties::statuses(format, &stdout.text, &lever.properties)
                .map_err(|error| error.to_string())
        }
        _ => Err("the check printed no report".to_owned()),
    };
    match outcome {
        Ok(found) => (
            found
                .into_iter()
                .map(|(name, status)| Observed { name, status })
                .collect(),
            None,
        ),
        Err(reason) => (
            crate::reports::properties::all_unchecked(&lever.properties)
                .into_iter()
                .map(|(name, status)| Observed { name, status })
                .collect(),
            Some(reason),
        ),
    }
}

pub(super) fn status_of(gate: &LeverGate, property: &str) -> Status {
    gate.properties
        .iter()
        .find(|observed| observed.name == property)
        .map_or(Status::Unchecked, |observed| observed.status)
}

/// The digest of `property`'s counterexample, as the lever printed it.
pub(super) fn counterexample<'a>(
    gate: &'a LeverGate,
    property: &str,
) -> Option<&'a lever_gate::Printed> {
    let name = levers::counterexample_name(property);
    gate.artifacts.iter().find(|printed| printed.name == name)
}

/// Why a property criterion is unmet on `subject`, or `None` when it held
/// there under a lever that is currently qualified.
pub(super) fn shortfall(
    run: &Run,
    verifier: &str,
    property: &str,
    subject: Option<&str>,
) -> Option<&'static str> {
    let Some(gate) = subject.and_then(|subject| lever_gate::latest(run, verifier, subject)) else {
        return Some(lever_gate::UNRECORDED);
    };
    match status_of(gate, property) {
        Status::Broken => Some(BROKEN),
        Status::Unchecked => Some(UNCHECKED),
        Status::Held => lever_gate::shortfall(run, verifier, subject),
    }
}

/// Whether the property holds on `subject` with the covered code exactly as
/// it was when it broke: the model changed, the code did not.
pub(super) fn model_only(
    run: &Run,
    verifier: &str,
    property: &str,
    code: &str,
    subject: Option<&str>,
) -> bool {
    subject
        .and_then(|subject| lever_gate::latest(run, verifier, subject))
        .is_some_and(|gate| status_of(gate, property) == Status::Held && gate.code == code)
}

/// The identifier and statement of the criterion a break creates.
fn criterion_of(verifier: &str, property: &str, digest: Option<&str>) -> (String, String) {
    let short = digest
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .map_or("none", |hex| &hex[..hex.len().min(12)]);
    let statement = match digest {
        Some(_) => format!("the code reproduces counterexample sha256:{short} of {property}"),
        None => {
            format!("the code shows {property} broken (the lever printed no counterexample for it)")
        }
    };
    (format!("cex-{verifier}-{property}-{short}"), statement)
}

/// Add the red criterion of every broken property of `gate` that has none
/// yet, and retire the ones a decision already covers. Returns what it
/// added.
pub(super) fn on_recorded(
    run: &mut Run,
    gate: &LeverGate,
    now_ms: u64,
    decisions: &[Decision],
) -> Vec<String> {
    let mut added = Vec::new();
    for observed in gate
        .properties
        .iter()
        .filter(|observed| observed.status == Status::Broken)
    {
        let printed = counterexample(gate, &observed.name);
        let (id, statement) = criterion_of(
            &gate.verifier,
            &observed.name,
            printed.map(|printed| printed.digest.as_str()),
        );
        if run.criteria.iter().any(|criterion| criterion.id == id)
            || run.criteria.len() >= criteria::LIMIT
            || super::experiments::rubric_frozen_by(run).is_some()
        {
            continue;
        }
        run.criteria.push(Criterion::counterexample(
            id.clone(),
            statement,
            criteria::Proof::Counterexample {
                verifier: gate.verifier.clone(),
                property: observed.name.clone(),
                digest: printed.map(|printed| printed.digest.clone()),
                code: gate.code.clone(),
                created_ms: now_ms,
                by: None,
            },
        ));
        added.push(id);
    }
    let _ = decide(run, decisions);
    added
}

/// A decision of the run's journal.
pub(super) struct Decision {
    pub text: String,
    pub because: Option<String>,
    pub at_ms: u64,
}

/// The decisions the journal holds for a run.
pub(super) fn decisions(events: &[SessionRecord]) -> Vec<Decision> {
    events
        .iter()
        .filter_map(|record| match &record.event.observation {
            Observation::Journal {
                entry: EntryKind::Decision,
                text,
                because,
                ..
            } => Some(Decision {
                text: text.clone(),
                because: because.clone(),
                at_ms: record.event.at_ms,
            }),
            _ => None,
        })
        .collect()
}

/// Whether `words` name `property`: as a whole token, never inside another
/// name.
pub(super) fn names(words: &str, property: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    words.match_indices(property).any(|(at, _)| {
        !words[..at].chars().next_back().is_some_and(word)
            && !words[at + property.len()..]
                .chars()
                .next()
                .is_some_and(word)
    })
}

/// Let each decision that names a property retire the counterexample
/// criterion that is waiting for one. A decision made before the criterion
/// existed was not about it.
pub(super) fn decide(run: &mut Run, decisions: &[Decision]) -> usize {
    let mut retired = 0;
    for criterion in &mut run.criteria {
        if criterion.dropped.is_some() || criterion.decided.is_some() {
            continue;
        }
        let criteria::Proof::Counterexample {
            property,
            created_ms,
            ..
        } = &criterion.proof
        else {
            continue;
        };
        let Some(found) = decisions.iter().find(|decision| {
            decision.at_ms >= *created_ms
                && (names(&decision.text, property)
                    || decision
                        .because
                        .as_deref()
                        .is_some_and(|because| names(because, property)))
        }) else {
            continue;
        };
        criterion.decided = Some(Decided {
            text: match &found.because {
                Some(because) => format!("{} (because {because})", found.text),
                None => found.text.clone(),
            },
            at_ms: found.at_ms,
        });
        retired += 1;
    }
    retired
}

/// Bind a counterexample criterion to the verifier that reproduces it on the
/// real code.
pub(super) fn bind(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    id: &str,
    verifier: &str,
) -> Result<Response> {
    let Some(binding) = run.bindings.iter().find(|binding| binding.id == verifier) else {
        let step = super::criteria::undeclared(run, verifier, false).unwrap_or_default();
        return Ok(reject(format!(
            "{step}; the verifier is the test that reproduces the counterexample on the code"
        )));
    };
    if binding
        .lever
        .as_deref()
        .is_some_and(|lever| lever.kind == levers::Kind::Formal)
    {
        return Ok(reject(format!(
            "{verifier} is a formal lever: it checks the model, and a counterexample must be reproduced on the code; bind a verifier that runs the real code"
        )));
    }
    let Some(criterion) = run
        .criteria
        .iter_mut()
        .find(|criterion| criterion.id == id && criterion.dropped.is_none())
    else {
        return Ok(reject("the run has no such open criterion"));
    };
    let criteria::Proof::Counterexample {
        verifier: lever,
        by,
        ..
    } = &mut criterion.proof
    else {
        return Ok(reject(
            "only a criterion Haydn created from a broken property takes a verifier this way",
        ));
    };
    if lever == verifier {
        return Ok(reject(format!(
            "{verifier} is the lever whose property broke; bind a verifier that runs the real code"
        )));
    }
    *by = Some(verifier.to_owned());
    record_run(tx, context.clock, run, "criterion_bound")?;
    Ok(Disposition::CriterionRecorded {
        run_id: run.id.clone(),
        criterion_id: id.to_owned(),
        decided_revision: run.revision.to_string(),
    }
    .into())
}

/// Properties the policy `old` declares that `new` no longer does, as
/// `VERIFIER/PROPERTY`: a removal or a rename.
pub(super) fn removed(old: &[Binding], new: &[Binding]) -> Vec<(String, String)> {
    let mut gone = Vec::new();
    for binding in old {
        let Some(lever) = binding.lever.as_deref() else {
            continue;
        };
        let kept = new
            .iter()
            .find(|found| found.id == binding.id)
            .and_then(|found| found.lever.as_deref());
        for property in &lever.properties {
            if !kept.is_some_and(|kept| kept.properties.contains(property)) {
                gone.push((binding.id.clone(), property.clone()));
            }
        }
    }
    gone
}

/// The removed properties no decision names.
pub(super) fn undecided(
    removed: &[(String, String)],
    decisions: &[Decision],
) -> Vec<(String, String)> {
    removed
        .iter()
        .filter(|(_, property)| {
            !decisions.iter().any(|decision| {
                names(&decision.text, property)
                    || decision
                        .because
                        .as_deref()
                        .is_some_and(|because| names(because, property))
            })
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decision_names_a_property_as_a_whole_token() {
        assert!(names(
            "retry-terminates was wrong: the bound was 3",
            "retry-terminates"
        ));
        assert!(names("drop (no-lost-update)", "no-lost-update"));
        assert!(!names(
            "retry-terminates-fast was wrong",
            "retry-terminates"
        ));
        assert!(!names("preretry-terminates", "retry-terminates"));
        assert!(!names("nothing here", "retry-terminates"));
    }

    #[test]
    fn a_break_names_its_criterion_by_the_counterexample() {
        let (id, statement) = criterion_of("model", "p", Some("sha256:0123456789abcdef"));
        assert_eq!(id, "cex-model-p-0123456789ab");
        assert_eq!(
            statement,
            "the code reproduces counterexample sha256:0123456789ab of p"
        );
        let (id, statement) = criterion_of("model", "p", None);
        assert_eq!(id, "cex-model-p-none");
        assert!(statement.contains("printed no counterexample"));
    }

    fn decision(text: &str, at_ms: u64) -> Decision {
        Decision {
            text: text.into(),
            because: None,
            at_ms,
        }
    }

    #[test]
    fn only_a_decision_naming_a_removed_property_covers_it() {
        let gone = vec![
            ("m".to_owned(), "a".to_owned()),
            ("m".to_owned(), "b".to_owned()),
        ];
        let left = undecided(&gone, &[decision("a was the wrong rule", 1)]);
        assert_eq!(left, vec![("m".to_owned(), "b".to_owned())]);
        assert!(undecided(&gone, &[decision("a and b were wrong", 1)]).is_empty());
    }
}
