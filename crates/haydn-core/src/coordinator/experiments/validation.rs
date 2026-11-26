//! What an experiment's protocol must hold before it is recorded.

use std::path::{Component, Path};

use super::{ArmRole, ExperimentEffects, ExperimentProtocol, MAX_ITEMS, MAX_TEXT};
use crate::Result;
use crate::coordinator::{Run, validate_id};
use crate::limits::{Governs, Kind, Unit, validate_budgets, validate_deadlines};

pub(super) fn text(field: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() || value.chars().count() > MAX_TEXT {
        return Err(format!("{field} must contain 1 to {MAX_TEXT} characters").into());
    }
    Ok(())
}

pub(super) fn texts(field: &str, values: &[String]) -> Result<()> {
    if values.len() > MAX_ITEMS {
        return Err(format!("{field} lists more than {MAX_ITEMS} items").into());
    }
    values.iter().try_for_each(|value| text(field, value))
}

pub(super) fn validate_protocol(run: &Run, protocol: &ExperimentProtocol) -> Result<()> {
    text("decision", &protocol.decision)?;
    text("question", &protocol.question)?;
    text(
        "distinguishing_observation",
        &protocol.distinguishing_observation,
    )?;
    text("stop_condition", &protocol.stop_condition)?;
    text("cleanup", &protocol.cleanup)?;
    texts("constraints", &protocol.constraints)?;
    texts("inputs", &protocol.inputs)?;
    texts("outputs", &protocol.outputs)?;
    if protocol.conditions.is_empty() {
        return Err("the protocol names no material conditions".into());
    }
    texts("conditions", &protocol.conditions)?;
    if protocol.arms.is_empty() || protocol.arms.len() > MAX_ITEMS {
        return Err(format!("the protocol needs 1 to {MAX_ITEMS} arms").into());
    }
    for (index, arm) in protocol.arms.iter().enumerate() {
        validate_id(&arm.id)?;
        if protocol.arms[..index]
            .iter()
            .any(|other| other.id == arm.id)
        {
            return Err(format!("duplicate arm id {}", arm.id).into());
        }
        text("arm description", &arm.description)?;
        match (&arm.conditions, arm.role) {
            (Some(_), ArmRole::Alternative) => {
                return Err("alternatives are observed under the protocol's conditions".into());
            }
            (Some(conditions), ArmRole::Control) => texts("arm conditions", conditions)?,
            (None, _) => {}
        }
    }
    if !protocol
        .arms
        .iter()
        .any(|arm| arm.role == ArmRole::Alternative)
    {
        return Err("the protocol declares no alternative".into());
    }
    match &protocol.effects {
        ExperimentEffects::ReadOnly => {}
        ExperimentEffects::Scratch { paths } => {
            if paths.is_empty() {
                return Err("a scratch grant names at least one path".into());
            }
            texts("scratch paths", paths)?;
            if paths.iter().any(|path| {
                Path::new(path)
                    .components()
                    .any(|component| component == Component::ParentDir)
            }) {
                return Err("scratch paths cannot leave their directory".into());
            }
        }
        ExperimentEffects::Shared { description } => text("shared effects", description)?,
    }
    texts("reused_checks", &protocol.reused_checks)?;
    for verifier in &protocol.reused_checks {
        if !run.bindings.iter().any(|binding| &binding.id == verifier) {
            return Err(format!("reused check {verifier} is not a verifier of the run").into());
        }
    }
    validate_budgets(&protocol.budgets)?;
    if protocol
        .budgets
        .iter()
        .any(|budget| budget.verifier.is_some())
    {
        return Err("experiment budgets cannot name a verifier".into());
    }
    validate_deadlines(&protocol.deadlines)?;
    if protocol
        .deadlines
        .iter()
        .any(|deadline| deadline.governs == Governs::CheckpointHolds)
    {
        return Err("experiment deadlines govern new_launches or running_work".into());
    }
    let ceiling = protocol
        .budgets
        .iter()
        .any(|budget| budget.unit == Unit::Attempts && budget.kind == Kind::Ceiling);
    let deadline = protocol
        .deadlines
        .iter()
        .any(|deadline| deadline.governs == Governs::NewLaunches);
    if !ceiling && !deadline {
        return Err("an experiment needs an attempts ceiling or a new_launches deadline".into());
    }
    Ok(())
}
