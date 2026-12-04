//! Selection across variants: an exploratory winner is a hypothesis until a
//! fresh confirmation within the declared budget supports it.

use schemars::JsonSchema;
use serde::Serialize;

use super::assess::{Decision, MeasurementReport, measure_value};
use super::*;

#[derive(Serialize, JsonSchema)]
pub struct Selection {
    /// The measure exploratory candidates are ranked on, lowest first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ranked_on: Option<String>,
    /// Exploratory candidates that did not fail, best first, by their latest
    /// measurement.
    pub ranking: Vec<Ranked>,
    pub confirmations: Vec<Confirmation>,
    /// Confirmation runs left under the declared budget.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining_confirmations: Option<u32>,
    /// The variant a confirmation may test next.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eligible: Option<String>,
    pub investigation: Investigation,
    /// Variants tuned on confirmation data, which a fresh confirmation must
    /// test before any claim.
    pub needs_fresh_confirmation: Vec<String>,
    pub target: Target,
    pub claim: Claim,
}

#[derive(Serialize, JsonSchema)]
pub struct Ranked {
    pub variant: String,
    pub measurement: String,
    pub value: Option<u64>,
}

#[derive(Serialize, JsonSchema)]
pub struct Confirmation {
    pub measurement: String,
    pub variant: String,
    pub outcome: ConfirmationOutcome,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConfirmationOutcome {
    Confirmed,
    Rejected,
    /// Neither met nor failed; it spends the budget without confirming.
    Inconclusive,
    /// A later variant was tuned on these data, so they no longer confirm it.
    NotFresh,
    /// The variant was not eligible, or the investigation had ended; it
    /// spends nothing and confirms nothing.
    Ineligible,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Investigation {
    Open,
    Closed,
}

/// Whether the comparison reached its target.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Met,
    Failed,
    Open,
}

/// The strongest claim the recorded evidence supports.
#[derive(Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Claim {
    /// A fresh confirmation supports the variant.
    Confirmed {
        variant: String,
        measurement: String,
    },
    /// The only candidate met every required criterion.
    Met {
        variant: String,
        measurement: String,
    },
    /// The user asked for a rough estimate, labelled as such.
    RoughEstimate {
        variant: String,
        measurement: String,
        value: Option<u64>,
    },
    /// The best observed variant; not a confirmed improvement.
    BestObserved {
        variant: String,
        measurement: String,
        value: Option<u64>,
    },
    None,
}

/// The measure selection ranks on.
pub(super) fn primary(protocol: &Protocol) -> Option<&Measure> {
    let id = match (&protocol.objective, &protocol.equivalence) {
        (Objective::Speed { measure }, _) => Some(measure),
        (Objective::Maintenance, Some(equivalence)) => Some(&equivalence.measure),
        (Objective::Maintenance, None) => None,
    };
    match id {
        Some(id) => protocol.measures.iter().find(|measure| measure.id == *id),
        None => protocol.measures.first(),
    }
}

pub(super) fn select(
    protocol: &Protocol,
    loaded: &[Loaded<'_>],
    reports: &[MeasurementReport],
) -> Selection {
    let measure = primary(protocol);
    let exploratory = |index: &usize| {
        let recording = loaded[*index].recording;
        recording.role == Role::Candidate && recording.phase == Phase::Exploratory
    };
    // The latest exploratory measurement of each variant.
    let mut latest: Vec<usize> = Vec::new();
    for index in (0..loaded.len()).filter(exploratory) {
        let variant = &loaded[index].recording.variant;
        match latest
            .iter_mut()
            .find(|seen| loaded[**seen].recording.variant == *variant)
        {
            Some(seen) => *seen = index,
            None => latest.push(index),
        }
    }
    let decision = |index: usize| reports[index].decision;
    let all_failed = !latest.is_empty()
        && latest
            .iter()
            .all(|&index| decision(index) == Some(Decision::Failed));
    let mut ranking: Vec<Ranked> = latest
        .iter()
        .filter(|&&index| loaded[index].set.is_some() && decision(index) != Some(Decision::Failed))
        .map(|&index| Ranked {
            variant: loaded[index].recording.variant.clone(),
            measurement: loaded[index].recording.id.clone(),
            value: measure.and_then(|measure| measure_value(measure, loaded[index].set.as_ref()?)),
        })
        .collect();
    ranking.sort_by_key(|ranked| (ranked.value.is_none(), ranked.value));

    let tuned_after = |index: usize| {
        let recording = loaded[index].recording;
        loaded[index + 1..].iter().any(|later| {
            later.recording.variant == recording.variant
                && later.recording.tuned_on.contains(&recording.id)
        })
    };
    let rule = protocol.confirmation.as_ref();
    let mut eligible = ranking.first().map(|ranked| ranked.variant.clone());
    let mut tried: Vec<String> = eligible.iter().cloned().collect();
    let mut used = 0u32;
    let mut closed = false;
    let mut confirmed: Option<usize> = None;
    let mut rejected = false;
    let mut confirmations = Vec::new();
    for index in (0..loaded.len()).filter(|&index| {
        loaded[index].recording.role == Role::Candidate
            && loaded[index].recording.phase == Phase::Confirmation
    }) {
        let recording = loaded[index].recording;
        let outcome = if closed
            || confirmed.is_some()
            || eligible.as_deref() != Some(recording.variant.as_str())
        {
            ConfirmationOutcome::Ineligible
        } else {
            used += 1;
            let outcome = if tuned_after(index) {
                ConfirmationOutcome::NotFresh
            } else {
                match decision(index) {
                    Some(Decision::Met) => ConfirmationOutcome::Confirmed,
                    Some(Decision::Failed) => ConfirmationOutcome::Rejected,
                    _ => ConfirmationOutcome::Inconclusive,
                }
            };
            if outcome == ConfirmationOutcome::Confirmed {
                confirmed = Some(index);
            } else {
                rejected |= outcome == ConfirmationOutcome::Rejected;
                let budget = rule.map_or(1, |rule| rule.max_confirmations);
                let next = match rule.map(|rule| rule.on_rejection) {
                    _ if used >= budget => None,
                    Some(OnRejection::Repeat) => eligible.clone(),
                    Some(OnRejection::PromoteNext) => ranking
                        .iter()
                        .find(|ranked| !tried.contains(&ranked.variant))
                        .map(|ranked| ranked.variant.clone()),
                    Some(OnRejection::Close) | None => None,
                };
                if let Some(next) = &next
                    && !tried.contains(next)
                {
                    tried.push(next.clone());
                }
                closed = next.is_none();
                eligible = next;
            }
            outcome
        };
        confirmations.push(Confirmation {
            measurement: recording.id.clone(),
            variant: recording.variant.clone(),
            outcome,
        });
    }
    if confirmed.is_some() {
        eligible = None;
    }

    let confirmation_ids: Vec<&str> = loaded
        .iter()
        .filter(|item| item.recording.phase == Phase::Confirmation)
        .map(|item| item.recording.id.as_str())
        .collect();
    let mut needs_fresh_confirmation: Vec<String> = Vec::new();
    for item in loaded {
        let recording = item.recording;
        if recording
            .tuned_on
            .iter()
            .any(|id| confirmation_ids.contains(&id.as_str()))
            && !needs_fresh_confirmation.contains(&recording.variant)
        {
            needs_fresh_confirmation.push(recording.variant.clone());
        }
    }

    let target = match (rule, confirmed) {
        (_, _) if all_failed => Target::Failed,
        (Some(_), Some(_)) => Target::Met,
        (Some(_), None) if closed && rejected => Target::Failed,
        (Some(_), None) => Target::Open,
        (None, _) if latest.len() == 1 => match decision(latest[0]) {
            Some(Decision::Met) => Target::Met,
            _ => Target::Open,
        },
        (None, _) => Target::Open,
    };
    let best = ranking.first();
    let claim = if let Some(index) = confirmed {
        Claim::Confirmed {
            variant: loaded[index].recording.variant.clone(),
            measurement: loaded[index].recording.id.clone(),
        }
    } else if rule.is_none() && target == Target::Met {
        Claim::Met {
            variant: loaded[latest[0]].recording.variant.clone(),
            measurement: loaded[latest[0]].recording.id.clone(),
        }
    } else if let Some(best) = best {
        if protocol.rough_estimate {
            Claim::RoughEstimate {
                variant: best.variant.clone(),
                measurement: best.measurement.clone(),
                value: best.value,
            }
        } else {
            Claim::BestObserved {
                variant: best.variant.clone(),
                measurement: best.measurement.clone(),
                value: best.value,
            }
        }
    } else {
        Claim::None
    };
    Selection {
        ranked_on: measure.map(|measure| measure.id.clone()),
        ranking,
        confirmations,
        remaining_confirmations: rule.map(|rule| rule.max_confirmations.saturating_sub(used)),
        eligible: if closed { None } else { eligible },
        investigation: if closed || confirmed.is_some() {
            Investigation::Closed
        } else {
            Investigation::Open
        },
        needs_fresh_confirmation,
        target,
        claim,
    }
}
