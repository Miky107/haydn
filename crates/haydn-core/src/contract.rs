//! The versioned command contract: what this build accepts and reports.
//!
//! Callers read `haydn version` to learn the contract version and the
//! commands this build supports, and `haydn schema NAME` for the JSON Schema
//! of each structured input and of each typed command output.

use schemars::{JsonSchema, Schema, generate::SchemaSettings};
use serde::Serialize;

use crate::{Result, coordinator, generated, receipts, repository, review};

/// Raised when a command, its JSON input, or its JSON output changes
/// incompatibly.
pub const CONTRACT_VERSION: u32 = 1;

/// Structured inputs with a published JSON Schema.
pub const SCHEMAS: [(&str, &str); 4] = [
    (
        "review",
        "review draft read by validate-review and evaluate record",
    ),
    (
        "coordinator-request",
        "request read by coordinator on stdin",
    ),
    ("policy", "repository policy file .haydn.toml"),
    ("receipt", "portable receipt read by receipt verify"),
];

/// Command outputs with a published JSON Schema, by schema and command.
pub const OUTPUTS: [(&str, &str); 86] = [
    ("version-output", "version"),
    ("discover-output", "discover"),
    ("validate-review-output", "validate-review"),
    ("coordinator-output", "coordinator"),
    ("approve-output", "approve"),
    ("handoff-output", "handoff"),
    ("budget-output", "budget"),
    ("experiments-output", "experiments"),
    ("arena-open-output", "arena open"),
    ("arena-criterion-output", "arena criterion"),
    ("arena-report-output", "arena report"),
    ("arena-packet-output", "arena packet"),
    ("arena-judge-output", "arena judge"),
    ("arena-decide-output", "arena decide"),
    ("deliver-output", "deliver"),
    ("integrate-output", "integrate"),
    ("revise-scope-output", "revise-scope"),
    ("revise-task-output", "revise-task"),
    ("revise-policy-output", "revise-policy"),
    ("decide-output", "decide"),
    ("findings-output", "findings"),
    ("scope-review-output", "scope-review"),
    ("propose-restriction-output", "propose-restriction"),
    ("restrictions-output", "restrictions"),
    ("dispose-finding-refute-output", "dispose-finding refute"),
    ("dispose-finding-defer-output", "dispose-finding defer"),
    ("evaluate-prepare-output", "evaluate prepare"),
    ("evaluate-record-output", "evaluate record"),
    ("interrogate-prepare-output", "interrogate prepare"),
    ("interrogate-record-output", "interrogate record"),
    ("interrogate-reproduce-output", "interrogate reproduce"),
    ("interrogate-judge-output", "interrogate judge"),
    ("interrogate-verdict-output", "interrogate verdict"),
    ("interrogate-verify-output", "interrogate verify"),
    ("interrogate-status-output", "interrogate status"),
    ("pause-output", "pause"),
    ("cancel-output", "cancel"),
    ("checkpoint-continue-output", "checkpoint continue"),
    ("checkpoint-withdraw-output", "checkpoint withdraw"),
    ("checkpoint-step-output", "checkpoint step"),
    ("store-status-output", "store status"),
    ("store-upgrade-output", "store upgrade"),
    ("store-backup-output", "store backup"),
    ("runs-list-output", "runs list"),
    ("request-show-output", "request show"),
    ("history-output", "history"),
    ("cases-output", "cases"),
    ("attribute-output", "attribute"),
    ("keep-input-output", "keep-input"),
    ("status-output", "status"),
    ("continue-output", "continue"),
    ("transfer-identity-output", "transfer identity"),
    ("transfer-export-output", "transfer export"),
    ("transfer-import-output", "transfer import"),
    ("run-archive-output", "run archive"),
    ("artifact-show-output", "artifact show"),
    ("artifact-prune-output", "artifact prune"),
    ("performance-protocol-output", "performance protocol"),
    ("performance-record-output", "performance record"),
    ("performance-report-output", "performance report"),
    ("performance-limiter-output", "performance limiter"),
    ("performance-run-output", "performance run"),
    ("generated-output", "generated"),
    ("preview-output", "preview"),
    ("playbook-list-output", "playbook list"),
    ("playbook-show-output", "playbook show"),
    ("playbook-check-output", "playbook check"),
    ("playbook-use-output", "playbook use"),
    ("playbook-propose-output", "playbook propose"),
    ("hook-output", "hook"),
    ("receipt-export-output", "receipt export"),
    ("receipt-verify-output", "receipt verify"),
    ("external-draft-output", "external draft"),
    ("external-approve-output", "external approve"),
    (
        "external-record-published-output",
        "external record-published",
    ),
    ("external-approvals-output", "external approvals"),
    ("doctor-output", "doctor"),
    ("text-check-output", "text check"),
    ("quality-signals-output", "quality signals"),
    ("quality-coupling-output", "quality coupling"),
    ("taste-judge-prepare-output", "taste judge prepare"),
    ("taste-judge-record-output", "taste judge record"),
    ("taste-calibrate-output", "taste calibrate"),
    ("taste-promote-output", "taste promote"),
    ("egress-list-output", "egress list"),
    ("egress-verify-output", "egress verify"),
];

/// The commands whose concise result has its own schema, `NAME-summary`,
/// as `haydn version` lists them: one per summarized command that has a
/// published output schema. `--full` prints the document `NAME-output`
/// describes; the summary adds `summary`, `command`, `counts`, `omitted`
/// and `detail` (ADR 0081).
pub fn summaries() -> impl Iterator<Item = (String, &'static str)> {
    OUTPUTS
        .iter()
        .filter(|(_, command)| crate::concise::spec(command).is_some())
        .map(|(name, command)| (name.replace("-output", "-summary"), *command))
}

fn summary_schema(name: &str) -> Option<Result<Schema>> {
    let (_, command) = summaries().find(|(summary, _)| summary == name)?;
    let full = name.replace("-summary", "-output");
    Some(schema(&full).and_then(|full| {
        let narrowed = crate::concise::summary_schema(command, serde_json::to_value(full)?);
        Schema::try_from(narrowed).map_err(|error| error.to_string().into())
    }))
}

pub fn schema(name: &str) -> Result<Schema> {
    if let Some(summary) = summary_schema(name) {
        return summary;
    }
    Ok(match name {
        "review" => review::schema(),
        "coordinator-request" => coordinator::request_schema(),
        "policy" => repository::policy_schema(),
        "receipt" => schemars::schema_for!(receipts::Document),
        "version-output" => output::<Version>(),
        "discover-output" => output::<repository::Discovery>(),
        "generated-output" => output::<generated::Report>(),
        "validate-review-output" => output::<review::ValidatedReview>(),
        "coordinator-output" => output::<coordinator::Response>(),
        "approve-output" => output::<coordinator::Response>(),
        "handoff-output" => output::<coordinator::Response>(),
        "budget-output" => output::<coordinator::BudgetReport>(),
        "experiments-output" => output::<coordinator::ExperimentReport>(),
        "arena-open-output"
        | "arena-criterion-output"
        | "arena-report-output"
        | "arena-judge-output"
        | "arena-decide-output" => output::<coordinator::Response>(),
        "arena-packet-output" => output::<coordinator::ArenaPacket>(),
        "deliver-output" => output::<coordinator::Response>(),
        "integrate-output" => output::<coordinator::Response>(),
        "pause-output" => output::<coordinator::Response>(),
        "cancel-output" => output::<coordinator::Response>(),
        "revise-scope-output" => output::<coordinator::Response>(),
        "revise-task-output" => output::<coordinator::Response>(),
        "revise-policy-output" => output::<coordinator::Response>(),
        "decide-output" => output::<coordinator::Response>(),
        "findings-output" => output::<coordinator::FindingReport>(),
        "scope-review-output" => output::<coordinator::ScopeReviewPacket>(),
        "propose-restriction-output" => output::<coordinator::Response>(),
        "restrictions-output" => output::<coordinator::RestrictionReport>(),
        "dispose-finding-refute-output" => output::<coordinator::Response>(),
        "dispose-finding-defer-output" => output::<coordinator::Response>(),
        "evaluate-prepare-output" => output::<coordinator::Response>(),
        "evaluate-record-output" => output::<coordinator::Response>(),
        "interrogate-prepare-output" => output::<coordinator::Interrogated>(),
        "interrogate-record-output" => output::<coordinator::Interrogated>(),
        "interrogate-reproduce-output" => output::<coordinator::Interrogated>(),
        "interrogate-judge-output" => output::<coordinator::Interrogated>(),
        "interrogate-verdict-output" => output::<coordinator::Interrogated>(),
        "interrogate-verify-output" => output::<coordinator::Interrogated>(),
        "interrogate-status-output" => output::<coordinator::Interrogated>(),
        "checkpoint-continue-output" => output::<coordinator::Response>(),
        "checkpoint-withdraw-output" => output::<coordinator::Response>(),
        "checkpoint-step-output" => output::<coordinator::Response>(),
        "store-status-output" => output::<crate::store::StoreStatus>(),
        "store-upgrade-output" => output::<crate::store::StoreUpgrade>(),
        "store-backup-output" => output::<crate::store::StoreBackup>(),
        "runs-list-output" => output::<coordinator::RunList>(),
        "request-show-output" => output::<coordinator::RequestRecord>(),
        "history-output" => output::<coordinator::RunHistory>(),
        "cases-output" => output::<coordinator::CaseHistory>(),
        "attribute-output" => output::<coordinator::Attribution>(),
        "keep-input-output" => output::<coordinator::KeptInputReport>(),
        "status-output" => output::<coordinator::StatusReport>(),
        "continue-output" => output::<coordinator::ContinueOutput>(),
        "transfer-identity-output" => output::<crate::transfer::StoreIdentity>(),
        "transfer-export-output" => output::<crate::transfer::TransferExport>(),
        "transfer-import-output" => output::<crate::transfer::TransferImport>(),
        "run-archive-output" => output::<crate::artifacts::ArchiveReport>(),
        "artifact-show-output" => output::<crate::artifacts::ArtifactView>(),
        "artifact-prune-output" => output::<crate::artifacts::PruneReport>(),
        "performance-protocol-output" => output::<coordinator::ProtocolRecorded>(),
        "performance-record-output" => output::<coordinator::MeasurementRecorded>(),
        "performance-report-output" => output::<coordinator::PerformanceReport>(),
        "performance-limiter-output" => output::<coordinator::LimiterRecorded>(),
        "performance-run-output" => output::<coordinator::PerformanceRun>(),
        "preview-output" => output::<coordinator::PreviewReport>(),
        "playbook-list-output" => output::<crate::playbook::ListReport>(),
        "playbook-show-output" => output::<crate::playbook::ShowReport>(),
        "playbook-check-output" => output::<crate::playbook::CheckReport>(),
        "playbook-use-output" => output::<coordinator::PlaybookUsed>(),
        "playbook-propose-output" => output::<crate::playbook::ProposeReport>(),
        "hook-output" => output::<crate::hooks::HookOutput>(),
        "receipt-export-output" => output::<receipts::Document>(),
        "receipt-verify-output" => output::<receipts::VerifyReport>(),
        "external-draft-output" => output::<coordinator::Response>(),
        "external-approve-output" => output::<coordinator::Response>(),
        "external-record-published-output" => output::<coordinator::Response>(),
        "external-approvals-output" => output::<coordinator::Response>(),
        "doctor-output" => output::<crate::doctor::DoctorReport>(),
        "text-check-output" => output::<crate::outbound::TextReport>(),
        "quality-signals-output" => output::<crate::signals::Signals>(),
        "quality-coupling-output" => output::<crate::coupling::Partners>(),
        "taste-judge-prepare-output" => output::<coordinator::JudoPackets>(),
        "taste-judge-record-output" => output::<coordinator::Response>(),
        "taste-calibrate-output" => output::<crate::taste::Calibrate>(),
        "taste-promote-output" => output::<Vec<crate::taste::Promoted>>(),
        "egress-list-output" => output::<crate::egress::Listing>(),
        "egress-verify-output" => output::<crate::egress::Verification>(),
        _ => return Err(format!("unknown schema {name}; see haydn version").into()),
    })
}

/// An output schema describes what serialization writes, so a field that
/// may be skipped is optional.
fn output<T: JsonSchema>() -> Schema {
    SchemaSettings::default()
        .for_serialize()
        .into_generator()
        .into_root_schema_for::<T>()
}

/// What `haydn version` reports.
#[derive(Serialize, JsonSchema)]
pub struct Version {
    schema_version: u32,
    name: &'static str,
    version: &'static str,
    contract_version: u32,
    /// Command paths this build accepts.
    commands: Vec<String>,
    schemas: Vec<InputSchema>,
    outputs: Vec<OutputSchema>,
    /// The schemas of the concise results, for the commands that print one.
    summaries: Vec<OutputSchema>,
}

#[derive(Serialize, JsonSchema)]
struct InputSchema {
    name: &'static str,
    /// What reads the input.
    input: &'static str,
}

#[derive(Serialize, JsonSchema)]
struct OutputSchema {
    name: String,
    /// The command path that prints the output.
    command: &'static str,
}

/// Describe this build. `commands` lists the command paths the caller may run.
pub fn version(commands: &[String]) -> Version {
    Version {
        schema_version: 1,
        name: "haydn",
        version: env!("CARGO_PKG_VERSION"),
        contract_version: CONTRACT_VERSION,
        commands: commands.to_vec(),
        schemas: SCHEMAS
            .iter()
            .map(|&(name, input)| InputSchema { name, input })
            .collect(),
        outputs: OUTPUTS
            .iter()
            .map(|&(name, command)| OutputSchema {
                name: name.to_owned(),
                command,
            })
            .collect(),
        summaries: summaries()
            .map(|(name, command)| OutputSchema { name, command })
            .collect(),
    }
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

    #[test]
    fn every_summarized_command_publishes_a_summary_schema() {
        let listed: Vec<_> = summaries().collect();
        for spec in crate::concise::SPECS {
            // A command without a published output schema has none to narrow.
            let published = OUTPUTS.iter().any(|(_, command)| *command == spec.command);
            assert_eq!(
                listed.iter().any(|(_, command)| *command == spec.command),
                published,
                "{}",
                spec.command
            );
        }
        for (name, _) in &listed {
            let summary = schema(name).unwrap();
            let properties = summary.get("properties").unwrap();
            assert!(properties.get("summary").is_some(), "{name}");
            assert!(properties.get("detail").is_some(), "{name}");
        }
        assert!(schema("status-summary").is_ok());
        assert!(schema("hook-summary").is_err());
    }
}
