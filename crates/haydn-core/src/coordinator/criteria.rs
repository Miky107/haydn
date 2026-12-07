//! Acceptance criteria as delivery requirements (ADR 0058). Each criterion
//! names what proves it: a declared verifier, optionally one of its cases,
//! or a person's attestation. Delivery waits until every one has that proof
//! on the exact candidate. The agent may add criteria; only the operator
//! drops one or attests.

use super::*;
use crate::cases::CaseState;
use crate::reports::Condition;

/// The most criteria one run holds.
pub(super) const LIMIT: usize = 50;

/// What shows a criterion is met.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Proof {
    /// A declared verifier passes on the candidate, and reports the named
    /// case passed when one is given.
    Check {
        verifier: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        case: Option<String>,
        /// A condition on the verifier's report against the run's base
        /// tree (ADR 0069), beyond the verifier passing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        require: Option<Condition>,
        /// The examples the check reads, so `mutants --examples` can change
        /// an expected value and see whether the check notices (ADR 0099).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        examples: Option<crate::quality::Examples>,
    },
    /// The named person or role confirms it, in the chat.
    Attestation { by: String },
    /// A declared performance comparison has measurements, and Haydn ran
    /// every one of them; a protocol that is only a rough estimate may rely
    /// on sets the agent published (ADR 0078).
    Comparison { comparison: String },
    /// An interrogation proved a break; its repro, run on the candidate with
    /// the repro files in place, passes (ADR 0076). Only a verdict adds it.
    Repro { finding: String },
    /// A declared property of a formal lever held on the candidate, in the
    /// report the lever printed there (ADR 0087).
    Property { verifier: String, property: String },
    /// The code reproduces a counterexample the lever printed for a broken
    /// property. Haydn creates it when the property breaks; the agent binds
    /// it to a verifier that runs on the real code, which must fail before
    /// the fix and pass after it.
    Counterexample {
        /// The lever whose property broke.
        verifier: String,
        property: String,
        /// The digest of the counterexample the lever printed, when it did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        digest: Option<String>,
        /// The digest of the code the lever covers when it broke: a model
        /// fix leaves it as it was.
        code: String,
        created_ms: u64,
        /// The verifier that runs on the code.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct Criterion {
    pub(super) id: String,
    /// The observable behavior, in the requester's words.
    pub(super) statement: String,
    pub(super) proof: Proof,
    /// The behavior already held before the change, so its check need not
    /// have failed in this run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) existing_behavior: bool,
    /// Candidates the operator attested.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) attested: Vec<String>,
    /// Why the operator dropped it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) dropped: Option<String>,
    /// The decision that retires a counterexample criterion when only the
    /// model changed (ADR 0087).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) decided: Option<super::properties::Decided>,
    /// When the ruling that approved the property was recorded: the user's
    /// own words, which `report` quotes beside the criterion (ADR 0087).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) ruling_at_ms: Option<u64>,
}

impl Criterion {
    pub(super) fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn counterexample(id: String, statement: String, proof: Proof) -> Self {
        Self {
            id,
            statement,
            proof,
            existing_behavior: false,
            attested: Vec::new(),
            dropped: None,
            decided: None,
            ruling_at_ms: None,
        }
    }
}

/// An operator's decision about a criterion.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub enum Settlement {
    Attest { subject: String },
    Drop { reason: String },
}

pub(super) const UNVERIFIED: &str = "criterion_unverified";
pub(super) const NEVER_FAILED: &str = "criterion_never_failed";
pub(super) const UNATTESTED: &str = "criterion_unattested";
pub(super) const UNMEASURED: &str = "comparison_unmeasured";
pub(super) const AGENT_MEASURED: &str = "comparison_agent_executed";
/// The repro of a proven break ran on the candidate and still fails.
pub(super) const REPRO_FAILING: &str = "criterion_repro_failing";

fn text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= limit
        && !value.chars().any(char::is_control)
}

/// What a request asks to add as a criterion.
pub(super) struct Draft {
    pub(super) statement: String,
    pub(super) proof: Proof,
    pub(super) existing_behavior: bool,
    /// Link the user's latest ruling as what approved it.
    pub(super) ruling: bool,
}

pub(super) fn add(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    id: String,
    draft: Draft,
) -> Result<Response> {
    let Draft {
        statement,
        proof,
        existing_behavior,
        ruling,
    } = draft;
    if validate_id(&id).is_err() || !text(&statement, 500) {
        return Ok(reject(
            "a criterion needs an identifier and a statement of 1 to 500 characters",
        ));
    }
    if let Some(experiment) = super::experiments::rubric_frozen_by(run) {
        return Ok(refuse(
            Disposition::Conflict,
            format!(
                "arena {experiment} fixed its rubric when an arm reported; a criterion recorded now could be chosen to fit a result. Decide or conclude the arena first"
            ),
        ));
    }
    if let Some(reason) = super::planning::seams_refusal(tx, run)? {
        return Ok(reject(reason));
    }
    if run.criteria.iter().any(|criterion| criterion.id == id) {
        return Ok(refuse(
            Disposition::Conflict,
            "the run already has a criterion with this identifier",
        ));
    }
    if run.criteria.len() >= LIMIT {
        return Ok(reject("a run holds at most 50 criteria"));
    }
    match &proof {
        Proof::Check {
            verifier,
            case,
            require,
            examples,
        } => {
            if let Some(examples) = examples
                && (examples.path.is_empty()
                    || examples.path.starts_with('/')
                    || examples.path.split('/').any(|part| part == "..")
                    || !text(&examples.expect, 100))
            {
                return Ok(reject(
                    "examples name a repository-relative file and the column or key that holds the expected value",
                ));
            }
            if let Some(condition) = require {
                if case.is_some() {
                    return Ok(reject(
                        "a criterion requires a report condition or one case, not both",
                    ));
                }
                if !run
                    .bindings
                    .iter()
                    .any(|binding| binding.id == *verifier && binding.report.is_some())
                {
                    return Ok(reject(format!(
                        "{} needs a verifier that declares `report = {{ format = ... }}`; declare it for {verifier} in [[verifications]] of the home's policy.toml, or use `--check {verifier}` alone",
                        condition.as_str()
                    )));
                }
            }
            // A run whose policy declares no verifier proves a criterion with a
            // documented command proposed under this name.
            if !run.bindings.is_empty()
                && let Some(message) = undeclared(run, verifier, false)
            {
                return Ok(reject(format!(
                    "{message}; a claim no check proves takes `--attest WHO` instead"
                )));
            }
            if case.as_ref().is_some_and(|case| !text(case, 300)) {
                return Ok(reject("a case name takes 1 to 300 characters"));
            }
        }
        Proof::Attestation { by } if !text(by, 100) => {
            return Ok(reject("name who attests, in 1 to 100 characters"));
        }
        Proof::Attestation { .. } => {}
        Proof::Counterexample { .. } => {
            return Ok(reject(
                "Haydn adds a counterexample criterion when a declared property breaks; bind a verifier to it with `haydn criterion bind`",
            ));
        }
        Proof::Property { verifier, property } => {
            let declared = run
                .bindings
                .iter()
                .find(|binding| binding.id == *verifier)
                .and_then(|binding| binding.lever.as_deref())
                .is_some_and(|lever| lever.properties.contains(property));
            if !declared {
                return Ok(reject(format!(
                    "{verifier} declares no property {property}: list it in `properties` of the formal lever in [[verifications]] of .haydn.toml"
                )));
            }
        }
        Proof::Comparison { comparison } => {
            if !run
                .performance
                .iter()
                .any(|found| found.protocol.id == *comparison)
            {
                return Ok(reject(format!(
                    "comparison {comparison} is not declared; declare its protocol with `performance protocol` first"
                )));
            }
        }
        Proof::Repro { .. } => {
            return Ok(reject(
                "a repro criterion comes from an interrogation verdict, not from a request",
            ));
        }
    }
    let ruling_at_ms = if ruling {
        if !matches!(proof, Proof::Property { .. }) {
            return Ok(reject(
                "a ruling approves the property of a formal lever: add it with --lever and --property",
            ));
        }
        let Some(latest) = super::rulings::quoted(tx, &run.id)?.pop() else {
            return Ok(reject(
                "the run holds no ruling to link: log the user's approval with `haydn log --kind ruling --quote-last-user-turn` first",
            ));
        };
        Some(latest.at_ms)
    } else {
        None
    };
    run.criteria.push(Criterion {
        id: id.clone(),
        statement,
        proof,
        existing_behavior,
        attested: Vec::new(),
        dropped: None,
        decided: None,
        ruling_at_ms,
    });
    record_run(tx, context.clock, run, "criterion_added")?;
    Ok(Disposition::CriterionRecorded {
        run_id: run.id.clone(),
        criterion_id: id,
        decided_revision: run.revision.to_string(),
    }
    .into())
}

/// Add the criterion a verdict makes of a proven break. Refuses when the
/// run holds no more criteria.
pub(super) fn add_repro(
    run: &mut Run,
    id: String,
    statement: String,
    finding: String,
) -> std::result::Result<(), &'static str> {
    if run.criteria.len() >= LIMIT {
        return Err("a run holds at most 50 criteria");
    }
    run.criteria.push(Criterion {
        id,
        statement,
        proof: Proof::Repro { finding },
        existing_behavior: false,
        attested: Vec::new(),
        dropped: None,
        decided: None,
        ruling_at_ms: None,
    });
    Ok(())
}

/// The run's open criteria as the packet of an interrogation states them:
/// identifier, statement and what proves each.
pub(super) fn open_proofs(run: &Run) -> Vec<(String, String, Proof)> {
    run.criteria
        .iter()
        .filter(|criterion| criterion.dropped.is_none())
        .map(|criterion| {
            (
                criterion.id.clone(),
                criterion.statement.clone(),
                criterion.proof.clone(),
            )
        })
        .collect()
}

pub(super) fn settle(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    id: &str,
    settlement: Settlement,
) -> Result<Response> {
    let subject = match &settlement {
        Settlement::Attest { subject } => {
            Some(repository_for_run(context.repositories, run)?.tree(subject)?)
        }
        Settlement::Drop { .. } => None,
    };
    let Some(criterion) = run
        .criteria
        .iter_mut()
        .find(|criterion| criterion.id == id && criterion.dropped.is_none())
    else {
        return Ok(reject("the run has no such open criterion"));
    };
    let event = match settlement {
        Settlement::Attest { .. } => {
            if !matches!(criterion.proof, Proof::Attestation { .. }) {
                return Ok(reject("this criterion is proved by a check, not attested"));
            }
            criterion.attested.extend(subject);
            "criterion_attested"
        }
        Settlement::Drop { reason } => {
            if !text(&reason, 500) {
                return Ok(reject("a reason takes 1 to 500 characters"));
            }
            run.weakenings.extend(crate::weakening::weakenings(
                &[crate::weakening::Change::DroppedCriterion(id.to_owned())],
                &reason,
            ));
            criterion.dropped = Some(reason);
            "criterion_dropped"
        }
    };
    record_run(tx, context.clock, run, event)?;
    Ok(Disposition::CriterionRecorded {
        run_id: run.id.clone(),
        criterion_id: id.to_owned(),
        decided_revision: run.revision.to_string(),
    }
    .into())
}

/// How a finished attempt reported the criterion's check: `Some(true)`
/// passed, `Some(false)` failed, `None` it says neither.
pub(super) fn observed(attempt: &Attempt, verifier: &str, case: Option<&str>) -> Option<bool> {
    if attempt.binding.id != verifier
        || attempt.disposition != AttemptState::Finished
        || attempt.input.is_some()
        // A run narrowed to some cases or files says nothing about the
        // verifier as declared (ADR 0092).
        || !attempt.selection.is_empty()
    {
        return None;
    }
    let receipt = attempt.receipt.as_ref()?;
    match case {
        None => match receipt.outcome {
            Outcome::CommandSucceeded => Some(true),
            Outcome::CommandFailed => Some(false),
            _ => None,
        },
        Some(name) => {
            let report = receipt.exit()?.case_report.as_ref()?;
            let found = report.cases.iter().find(|case| case.name == name)?;
            match found.disposition {
                CaseState::Passed => Some(receipt.outcome == Outcome::CommandSucceeded),
                CaseState::Failed => Some(false),
                _ => None,
            }
        }
    }
}

impl Criterion {
    /// The check that proves it by passing and, when it needs a first
    /// failure, failing: not one that compares a report, not an attestation,
    /// not behavior that already held, and not one the operator dropped.
    fn failing_first(&self) -> Option<(&str, Option<&str>)> {
        match &self.proof {
            Proof::Check {
                verifier,
                case,
                require: None,
                ..
            } if !self.existing_behavior && self.dropped.is_none() => {
                Some((verifier, case.as_deref()))
            }
            Proof::Counterexample { by: Some(by), .. }
                if self.dropped.is_none() && self.decided.is_none() =>
            {
                Some((by, None))
            }
            _ => None,
        }
    }
}

/// Whether the criterion's check failed on a tree other than `subject` and
/// then passed on `subject`, by the very same command. `on` limits where it
/// must have failed; `ordered` asks that the failing attempt came first.
fn red_to_green(
    run: &Run,
    verifier: &str,
    case: Option<&str>,
    subject: &str,
    on: Option<&str>,
    ordered: bool,
) -> bool {
    // The run on the base that a report check makes is flagged as a probe
    // so it never becomes the candidate; it is still a run on the base.
    let counts = |attempt: &Attempt| {
        (!attempt.probe || attempt.subject == run.baseline)
            && (attempt.source == ".haydn.toml" || run.bindings.is_empty())
    };
    run.attempts.iter().enumerate().any(|(late, green)| {
        !green.probe
            && counts(green)
            && green.subject == subject
            && observed(green, verifier, case) == Some(true)
            && run.attempts.iter().enumerate().any(|(early, red)| {
                counts(red)
                    && red.subject != subject
                    && on.is_none_or(|tree| red.subject == tree)
                    && red.binding == green.binding
                    && (!ordered || early < late)
                    && observed(red, verifier, case) == Some(false)
            })
    })
}

/// Whether some criterion's check failed on the run's base tree and passes
/// on `subject`: a defect shown, then fixed.
pub(super) fn fixes_a_defect(run: &Run, subject: &str) -> bool {
    run.criteria.iter().any(|criterion| {
        criterion.failing_first().is_some_and(|(verifier, case)| {
            red_to_green(run, verifier, case, subject, Some(&run.baseline), false)
        })
    })
}

/// The criteria whose checks did not fail before they passed on `subject`.
pub(super) fn passed_without_failing_first(run: &Run, subject: &str) -> Vec<String> {
    run.criteria
        .iter()
        .filter(|criterion| {
            criterion.failing_first().is_some_and(|(verifier, case)| {
                !red_to_green(run, verifier, case, subject, None, true)
            })
        })
        .map(|criterion| criterion.id.clone())
        .collect()
}

/// Whether the run holds an open criterion.
pub(super) fn any_open(run: &Run) -> bool {
    run.criteria
        .iter()
        .any(|criterion| criterion.dropped.is_none())
}

/// The check that proves the open criterion `id`: its verifier and case.
pub(super) fn check_of<'a>(run: &'a Run, id: &str) -> Option<(&'a str, Option<&'a str>)> {
    run.criteria
        .iter()
        .find(|criterion| criterion.id == id && criterion.dropped.is_none())
        .and_then(|criterion| match &criterion.proof {
            Proof::Check { verifier, case, .. } => Some((verifier.as_str(), case.as_deref())),
            Proof::Property { verifier, .. } => Some((verifier.as_str(), None)),
            Proof::Counterexample { by, .. } => by.as_deref().map(|verifier| (verifier, None)),
            Proof::Attestation { .. } | Proof::Comparison { .. } | Proof::Repro { .. } => None,
        })
}

/// The checks the open criteria are proved by, with their cases.
pub(super) fn checks(run: &Run) -> Vec<(&str, Option<&str>)> {
    run.criteria
        .iter()
        .filter(|criterion| criterion.dropped.is_none())
        .filter_map(|criterion| match &criterion.proof {
            Proof::Check { verifier, case, .. } => Some((verifier.as_str(), case.as_deref())),
            Proof::Property { verifier, .. } => Some((verifier.as_str(), None)),
            Proof::Counterexample { by, .. } => by.as_deref().map(|verifier| (verifier, None)),
            Proof::Attestation { .. } | Proof::Comparison { .. } | Proof::Repro { .. } => None,
        })
        .collect()
}

/// The verifiers the open criteria are proved by.
pub(super) fn verifiers(run: &Run) -> Vec<&str> {
    let mut found: Vec<&str> = run
        .criteria
        .iter()
        .filter(|criterion| criterion.dropped.is_none())
        .filter_map(|criterion| match &criterion.proof {
            Proof::Check { verifier, .. } => Some(verifier.as_str()),
            Proof::Counterexample { by, .. } => by.as_deref(),
            Proof::Property { verifier, .. } => Some(verifier.as_str()),
            Proof::Attestation { .. } | Proof::Comparison { .. } | Proof::Repro { .. } => None,
        })
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// Why a check has no pass on `subject`: it ran narrowed, hung, could not
/// run, or plainly did not pass.
fn unverified(run: &Run, verifier: &str, subject: Option<&str>) -> &'static str {
    if super::honest_gate::narrowed_only(run, verifier, subject) {
        return super::honest_gate::NARROWED;
    }
    match super::honest_gate::shortfall(run, verifier, subject) {
        Some(
            reason @ (super::honest_gate::HUNG
            | super::honest_gate::ENVIRONMENT
            | super::honest_gate::FLAKY),
        ) => reason,
        _ => UNVERIFIED,
    }
}

/// Why `criterion` is unmet on `subject`, or `None` when it is met.
pub(super) fn shortfall(
    run: &Run,
    criterion: &Criterion,
    subject: Option<&str>,
) -> Option<&'static str> {
    match &criterion.proof {
        Proof::Attestation { .. } => {
            let attested = subject
                .is_some_and(|subject| criterion.attested.iter().any(|tree| tree == subject));
            (!attested).then_some(UNATTESTED)
        }
        Proof::Comparison { comparison } => {
            let Some(found) = run
                .performance
                .iter()
                .find(|found| found.protocol.id == *comparison)
            else {
                return Some(UNMEASURED);
            };
            if !found
                .measurements
                .iter()
                .any(|recording| recording.role == crate::performance::Role::Candidate)
            {
                return Some(UNMEASURED);
            }
            (!found.protocol.rough_estimate
                && found.measurements.iter().any(|recording| {
                    recording.executed_by == crate::performance::ExecutedBy::Agent
                }))
            .then_some(AGENT_MEASURED)
        }
        Proof::Repro { finding } => super::interrogation::repro_shortfall(run, finding, subject),
        Proof::Check {
            verifier,
            require: Some(condition),
            ..
        } => {
            let passed = run.attempts.iter().any(|attempt| {
                !attempt.probe
                    && Some(attempt.subject.as_str()) == subject
                    && (attempt.source == ".haydn.toml" || run.bindings.is_empty())
                    && observed(attempt, verifier, None) == Some(true)
            });
            if !passed {
                return Some(unverified(run, verifier, subject));
            }
            // The comparison with the base is the control: the check need
            // not have failed first.
            super::honest_gate::shortfall(run, verifier, subject)
                .or_else(|| super::report_gate::shortfall(run, verifier, subject, *condition))
                .or_else(|| super::lever_gate::shortfall(run, verifier, subject))
        }
        Proof::Check { verifier, case, .. } => {
            // A refactor keeps behavior and a oneliner is too small to show a
            // defect: neither needs its check to have failed first.
            let exempt = criterion.existing_behavior
                || matches!(
                    run.kind,
                    Some(crate::kinds::WorkKind::Oneliner | crate::kinds::WorkKind::Refactor)
                );
            check_shortfall(run, verifier, case.as_deref(), subject, exempt)
        }
        Proof::Property { verifier, property } => {
            super::properties::shortfall(run, verifier, property, subject)
        }
        Proof::Counterexample {
            verifier,
            property,
            code,
            by,
            ..
        } => {
            // The code reproduces it: a verifier on the real code failed
            // before and passes now. Nothing is exempt from failing first.
            let code_reason = match by {
                Some(by) => check_shortfall(run, by, None, subject, false),
                None => Some(super::properties::UNBOUND),
            };
            if code_reason.is_some()
                && super::properties::model_only(run, verifier, property, code, subject)
            {
                // The property turned green and the code is as it was: the
                // model was changed, and the code is not shown fixed.
                return criterion
                    .decided
                    .is_none()
                    .then_some(super::properties::MODEL_ONLY);
            }
            code_reason
        }
    }
}

/// Why the check `verifier` does not yet prove a criterion on `subject`:
/// no pass there, an unqualified lever, or, unless `exempt`, no failure of
/// the very same command on another tree.
fn check_shortfall(
    run: &Run,
    verifier: &str,
    case: Option<&str>,
    subject: Option<&str>,
    exempt: bool,
) -> Option<&'static str> {
    let mut passed = run.attempts.iter().filter(|attempt| {
        !attempt.probe
            && Some(attempt.subject.as_str()) == subject
            && (attempt.source == ".haydn.toml" || run.bindings.is_empty())
            && observed(attempt, verifier, case) == Some(true)
    });
    let Some(first) = passed.next() else {
        return Some(unverified(run, verifier, subject));
    };
    if let Some(reason) = super::honest_gate::shortfall(run, verifier, subject) {
        return Some(reason);
    }
    if let Some(reason) = super::lever_gate::shortfall(run, verifier, subject) {
        return Some(reason);
    }
    if exempt {
        return None;
    }
    // A check that never failed shows nothing about new behavior, and
    // only the very same command counts as the same check.
    let failed = std::iter::once(first).chain(passed).any(|green| {
        run.attempts.iter().any(|red| {
            Some(red.subject.as_str()) != subject
                && !red.probe
                && red.binding == green.binding
                && observed(red, verifier, case) == Some(false)
        })
    });
    (!failed).then_some(NEVER_FAILED)
}

/// A criterion about one property of a formal lever, as the lever section
/// and `haydn report` show it.
pub(super) struct Linked {
    pub id: String,
    pub statement: String,
    /// `met`, or why it is unmet on the candidate.
    pub state: String,
    /// For a counterexample criterion: the digest it reproduces, when the
    /// lever printed one, and the verifier bound to it.
    pub counterexample: Option<(Option<String>, Option<String>)>,
    /// The words of the decision that retired it.
    pub decided: Option<String>,
}

pub(super) fn about_property(
    run: &Run,
    verifier: &str,
    property: &str,
    subject: &str,
) -> Vec<Linked> {
    run.criteria
        .iter()
        .filter(|criterion| criterion.dropped.is_none())
        .filter_map(|criterion| {
            let counterexample = match &criterion.proof {
                Proof::Property {
                    verifier: lever,
                    property: name,
                } if lever == verifier && name == property => None,
                Proof::Counterexample {
                    verifier: lever,
                    property: name,
                    digest,
                    by,
                    ..
                } if lever == verifier && name == property => Some((digest.clone(), by.clone())),
                _ => return None,
            };
            Some(Linked {
                id: criterion.id.clone(),
                statement: criterion.statement.clone(),
                state: shortfall(run, criterion, Some(subject))
                    .unwrap_or("met")
                    .to_owned(),
                counterexample,
                decided: criterion
                    .decided
                    .as_ref()
                    .map(|decided| decided.text.clone()),
            })
        })
        .collect()
}

/// The id and statement of every criterion the operator has not dropped.
pub(super) fn open_statements(run: &Run) -> Vec<(String, String)> {
    run.criteria
        .iter()
        .filter(|criterion| criterion.dropped.is_none())
        .map(|criterion| (criterion.id.clone(), criterion.statement.clone()))
        .collect()
}

/// Every open criterion `subject` leaves unmet, with the reason.
pub(super) fn unmet<'a>(
    run: &'a Run,
    subject: Option<&'a str>,
) -> impl Iterator<Item = (String, &'static str)> + 'a {
    run.criteria
        .iter()
        .filter(|criterion| criterion.dropped.is_none())
        .filter_map(move |criterion| {
            shortfall(run, criterion, subject)
                .map(|reason| (format!("criterion:{}", criterion.id), reason))
        })
}

/// A criterion as `status` shows it for the latest candidate.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct CriterionState {
    id: String,
    statement: String,
    proof: Proof,
    /// `met`, `dropped`, or why it is unmet.
    state: String,
    /// The instant of the ruling that approved it, when one is linked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ruling: Option<String>,
}

/// The criteria that were not dropped, as id and statement.
pub(in crate::coordinator) fn statements(run: &Run) -> Vec<(String, String)> {
    run.criteria
        .iter()
        .filter(|criterion| criterion.dropped.is_none())
        .map(|criterion| (criterion.id.clone(), criterion.statement.clone()))
        .collect()
}

pub(super) fn states(run: &Run) -> Vec<CriterionState> {
    let subject = unmet::latest_subject(run);
    run.criteria
        .iter()
        .map(|criterion| CriterionState {
            id: criterion.id.clone(),
            statement: criterion.statement.clone(),
            proof: criterion.proof.clone(),
            state: if criterion.dropped.is_some() {
                "dropped"
            } else {
                shortfall(run, criterion, subject).unwrap_or("met")
            }
            .to_owned(),
            ruling: criterion.ruling_at_ms.map(super::rulings::instant),
        })
        .collect()
}

/// The criteria that are neither met nor dropped on the latest candidate.
pub(super) fn open_ids(run: &Run) -> Vec<String> {
    states(run)
        .into_iter()
        .filter(|criterion| !matches!(criterion.state.as_str(), "met" | "dropped"))
        .map(|criterion| criterion.id)
        .collect()
}

/// The open criteria only a person can settle on the latest candidate.
pub(super) fn awaiting_attestation(run: &Run) -> Vec<String> {
    let subject = unmet::latest_subject(run);
    run.criteria
        .iter()
        .filter(|criterion| {
            criterion.dropped.is_none() && shortfall(run, criterion, subject) == Some(UNATTESTED)
        })
        .map(|criterion| criterion.id.clone())
        .collect()
}

/// Attest or drop a criterion at the operator's terminal.
pub fn settle_criterion(
    context: RunContext<'_>,
    operator: &dyn Operator,
    run_id: String,
    revision: String,
    request_id: String,
    criterion_id: String,
    settlement: Settlement,
) -> Result<Response> {
    validate_id(&request_id)?;
    let word = match &settlement {
        Settlement::Attest { .. } => "attest",
        Settlement::Drop { .. } => "drop",
    };
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run_id.clone()),
        request_id: request_id.clone(),
        expected_revision: Some(revision.clone()),
        input: Input::SettleCriterion {
            criterion_id: criterion_id.clone(),
            settlement: settlement.clone(),
        },
    };
    let conn = context.store.read()?;
    if let Some(result) = replay(
        conn.as_ref(),
        &request_id,
        &serde_json::to_string(&request)?,
    )? {
        return Ok(result);
    }
    let run = load_run(conn.as_ref(), &run_id)?.ok_or("unknown run")?;
    if revision != run.revision.to_string() {
        return Ok(refuse(
            Disposition::Stale,
            "a criterion decision requires the current run revision",
        ));
    }
    let Some(criterion) = run.criteria.iter().find(|found| found.id == criterion_id) else {
        return Ok(reject("the run has no such criterion"));
    };
    operator.require_available()?;
    let presentation = format!(
        "Confirm a decision about an acceptance criterion.\nRepository: {:?}\nRun: {}\nCriterion: {}\nStatement: {:?}\nProof: {}\nDecision: {}",
        run.repository,
        run.id,
        criterion.id,
        criterion.statement,
        serde_json::to_string(&criterion.proof)?,
        serde_json::to_string(&settlement)?,
    );
    if !operator.confirm(&presentation, word)? {
        return Ok(refuse(Disposition::Declined, "criterion decision declined"));
    }
    drop(conn);
    dispatch(context, request, None, true)
}

/// What to do about a check that names a verifier the run's policy does not
/// declare, as one message: the verifier, what the policy does declare, and
/// the exact step that declares it. `documented` adds the way out of a policy
/// that declares none: the command the repository documents, run under that
/// name.
pub(super) fn undeclared(run: &Run, verifier: &str, documented: bool) -> Option<String> {
    if run.bindings.iter().any(|binding| binding.id == verifier) {
        return None;
    }
    let declare = "declare it in `[[verifications]]` of the project's policy (`haydn home` shows where) and move the run to it with `haydn revise-policy --adopt-home`";
    let declared: Vec<&str> = run
        .bindings
        .iter()
        .map(|binding| binding.id.as_str())
        .collect();
    Some(if declared.is_empty() && documented {
        format!(
            "`{verifier}` is not a verifier the run's policy declares, and it declares none: run the command the repository documents under that name, `haydn check {verifier} --source FILE -- COMMAND` (`haydn discover` shows what is documented), or {declare}"
        )
    } else if declared.is_empty() {
        format!(
            "`{verifier}` is not a verifier the run's policy declares, and it declares none: {declare}"
        )
    } else {
        format!(
            "`{verifier}` is not a verifier the run's policy declares (declared: {}): {declare}, or name a declared one",
            declared.join(", ")
        )
    })
}

/// What to say about a check that names a verifier the policy does not
/// declare, when the run accepts it anyway: a policy that declares none lets a
/// documented command take the name. `None` for a declared verifier and for
/// any other proof.
pub fn undeclared_check(
    context: RunContext<'_>,
    run_id: &str,
    proof: &Proof,
) -> Result<Option<String>> {
    let Proof::Check { verifier, .. } = proof else {
        return Ok(None);
    };
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    Ok(undeclared(&run, verifier, true))
}
