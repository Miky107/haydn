//! The versioned command contract: what this build accepts and reports.
//!
//! Callers read `haydn version` to learn the contract version and the
//! commands this build supports, and `haydn schema NAME` for the JSON Schema
//! of each structured input.

use serde_json::{Value, json};

use crate::{Result, coordinator, repository, review};

/// Raised when a command, its JSON input, or its JSON output changes
/// incompatibly.
pub const CONTRACT_VERSION: u32 = 1;

/// Structured inputs with a published JSON Schema.
pub const SCHEMAS: [(&str, &str); 3] = [
    ("review", "review draft read by validate-review and evaluate record"),
    ("coordinator-request", "request read by coordinator on stdin"),
    ("policy", "repository policy file .haydn.toml"),
];

pub fn schema(name: &str) -> Result<Value> {
    match name {
        "review" => review::schema(),
        "coordinator-request" => coordinator::request_schema(),
        "policy" => repository::policy_schema(),
        _ => Err(format!("unknown schema {name}; see haydn version").into()),
    }
}

/// Describe this build. `commands` lists the command paths the caller may run.
pub fn version(commands: &[String]) -> Value {
    json!({
        "schema_version": 1,
        "name": "haydn",
        "version": env!("CARGO_PKG_VERSION"),
        "contract_version": CONTRACT_VERSION,
        "commands": commands,
        "schemas": SCHEMAS
            .iter()
            .map(|(name, input)| json!({"name": name, "input": input}))
            .collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_schema_is_an_object_schema() {
        for (name, _) in SCHEMAS {
            let schema = schema(name).unwrap();
            assert!(schema.get("$schema").is_some(), "{name}");
            assert!(schema.get("title").is_some(), "{name}");
        }
        assert!(schema("missing").is_err());
    }
}
