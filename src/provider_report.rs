use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{Result, repository::validate_path};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub schema_version: u32,
    pub provider: Provider,
    pub verifier_inputs: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub name: String,
    pub version: String,
    pub method: String,
    pub configuration: String,
}

impl Binding {
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != 1 {
            return Err("unsupported provider report version".into());
        }
        if [
            &self.provider.name,
            &self.provider.version,
            &self.provider.method,
            &self.provider.configuration,
        ]
        .into_iter()
        .any(|tag| !valid_tag(tag))
        {
            return Err("invalid provider identity".into());
        }
        if self.verifier_inputs.is_empty()
            || self.verifier_inputs.iter().collect::<BTreeSet<_>>().len()
                != self.verifier_inputs.len()
        {
            return Err("provider report requires distinct verifier input paths".into());
        }
        for path in &self.verifier_inputs {
            validate_path(path)?;
        }
        Ok(())
    }
}

pub fn valid_tag(tag: &str) -> bool {
    !tag.is_empty() && tag.trim() == tag && tag.len() <= 256 && !tag.chars().any(char::is_control)
}
