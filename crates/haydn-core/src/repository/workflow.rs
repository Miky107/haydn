//! `[workflow]`: the order in which a policy runs its declared checks.
//! The agent invokes each check explicitly; the order launches nothing.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::Binding;
use crate::Result;

/// The shared workflow stages, in the order a workflow lists them.
const STAGES: [&str; 2] = ["reproduce", "verify"];
const MAX_CHECKS: usize = 64;

/// Ordered stages of one policy file.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    pub stages: Vec<Stage>,
}

/// One shared stage and the declared verifiers it runs, in order.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Stage {
    pub stage: String,
    pub checks: Vec<String>,
}

/// The workflow that governs the whole run scope, and the policy file
/// that declares it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub struct BoundWorkflow {
    pub source: String,
    pub stages: Vec<Stage>,
}

impl Workflow {
    /// `declared` holds the verifiers of the file and its enclosing policy files.
    pub fn validate(&self, declared: &[&Binding]) -> Result<()> {
        if self.stages.is_empty() {
            return Err("workflow declares no stages".into());
        }
        let mut previous = None;
        let mut seen = BTreeSet::new();
        for stage in &self.stages {
            let position = STAGES
                .iter()
                .position(|name| *name == stage.stage)
                .ok_or("unsupported workflow stage")?;
            if previous.is_some_and(|previous| previous >= position) {
                return Err("workflow stages follow the shared order, once each".into());
            }
            previous = Some(position);
            if stage.checks.is_empty() {
                return Err(format!("workflow stage {} names no checks", stage.stage).into());
            }
            for check in &stage.checks {
                if !seen.insert(check.as_str()) {
                    return Err(format!("workflow names check {check} twice").into());
                }
                if !declared
                    .iter()
                    .any(|binding| binding.id == *check && binding.stage == stage.stage)
                {
                    return Err(format!(
                        "workflow check {check} is not a declared {} verifier",
                        stage.stage
                    )
                    .into());
                }
            }
        }
        if seen.len() > MAX_CHECKS {
            return Err("workflow check count exceeds the policy limit".into());
        }
        Ok(())
    }
}

impl BoundWorkflow {
    /// Each check in workflow order, with its stage.
    pub fn checks(&self) -> impl Iterator<Item = (&str, &str)> {
        self.stages.iter().flat_map(|stage| {
            stage
                .checks
                .iter()
                .map(move |check| (stage.stage.as_str(), check.as_str()))
        })
    }
}
