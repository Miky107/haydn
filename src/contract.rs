//! The versioned command contract: what this build accepts and reports.
//!
//! Callers read `haydn version` to learn the contract version and the
//! commands this build supports, and `haydn schema NAME` for the JSON Schema
//! of each structured input and of each typed command output.

use schemars::{JsonSchema, generate::SchemaSettings};
use serde_json::{Value, json};

use crate::{Result, coordinator, repository, review};

/// Raised when a command, its JSON input, or its JSON output changes
/// incompatibly.
pub const CONTRACT_VERSION: u32 = 1;

/// Structured inputs with a published JSON Schema.
pub const SCHEMAS: [(&str, &str); 3] = [
    (
        "review",
        "review draft read by validate-review and evaluate record",
    ),
    (
        "coordinator-request",
        "request read by coordinator on stdin",
    ),
    ("policy", "repository policy file .haydn.toml"),
];

/// Command outputs with a published JSON Schema, by schema and command.
pub const OUTPUTS: [(&str, &str); 5] = [
    ("discover-output", "discover"),
    ("review-output", "review"),
    ("read-source-output", "read-source"),
    ("validate-review-output", "validate-review"),
    ("dependencies-output", "dependencies"),
];

pub fn schema(name: &str) -> Result<Value> {
    match name {
        "review" => review::schema(),
        "coordinator-request" => coordinator::request_schema(),
        "policy" => repository::policy_schema(),
        "discover-output" => output::<repository::Discovery>(),
        "review-output" => output::<repository::TreeDiff>(),
        "read-source-output" => output::<repository::SourceText>(),
        "validate-review-output" => output::<review::ValidatedReview>(),
        "dependencies-output" => output::<crate::dependencies::Evidence>(),
        _ => Err(format!("unknown schema {name}; see haydn version").into()),
    }
}

/// An output schema describes what serialization writes, so a field that
/// may be skipped is optional.
fn output<T: JsonSchema>() -> Result<Value> {
    let schema = SchemaSettings::default()
        .for_serialize()
        .into_generator()
        .into_root_schema_for::<T>();
    Ok(serde_json::to_value(schema)?)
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
        "outputs": OUTPUTS
            .iter()
            .map(|(name, command)| json!({"name": name, "command": command}))
            .collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_schema_is_an_object_schema() {
        for (name, _) in SCHEMAS.iter().chain(&OUTPUTS) {
            let schema = schema(name).unwrap();
            assert!(schema.get("$schema").is_some(), "{name}");
            assert!(schema.get("title").is_some(), "{name}");
        }
        assert!(schema("missing").is_err());
    }
}
