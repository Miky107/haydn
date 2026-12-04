//! The receipt an attempt settles with. Its JSON fields are the published wire shape, so every
//! field name and value below stays stable; readers use the typed accessors instead of indexing.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::cases::{self, CaseState};
use crate::output::ReceiptOutput;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    CommandSucceeded,
    CommandFailed,
    DeadlineExceeded,
    /// The output stood still and the process tree idled for the hang
    /// window, so Haydn killed it (ADR 0092). Distinct from a timeout.
    Hung,
    LaunchUnavailable,
    #[serde(rename = "outcome_unknown")]
    Unknown,
    ScopeChangedBeforeStart,
    /// A new-launch or running-work deadline expired before the backend start.
    DeadlineExpiredBeforeStart,
    /// The clock could not establish deadline eligibility before the backend start.
    ClockUnresolvedBeforeStart,
    /// A cancellation withdrew the launch before the backend start.
    CancelledBeforeStart,
    /// A task revision replaced the task the attempt was launched for before the backend start.
    TaskRevisedBeforeStart,
    /// The execution exited unsuccessfully after a recorded cancellation request.
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
pub(super) struct Receipt {
    pub attempt_id: String,
    pub subject: String,
    pub outcome: Outcome,
    /// How strongly the approved runner isolated the command. Older receipts omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<crate::isolation::Isolation>,
    #[serde(flatten)]
    pub evidence: Evidence,
}

/// What the attempt produced. Variants are told apart by their fields, most specific first.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(untagged)]
pub(super) enum Evidence {
    Exit(Box<Exit>),
    Launch {
        argv: Vec<String>,
        detail: String,
        /// Why it did not run: the environment, certainly (ADR 0092).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cause: Option<crate::honest::Cause>,
    },
    Withdrawn {
        provider_execution_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
pub(super) struct Exit {
    pub argv: Vec<String>,
    pub runner: Option<String>,
    pub provider_execution_id: String,
    pub exit_code: i32,
    pub source: String,
    pub stdout: Option<ReceiptOutput>,
    pub stderr: Option<ReceiptOutput>,
    pub logs: Logs,
    pub coverage: Coverage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_report: Option<cases::Report>,
    /// The container limits the verifier declared beyond the defaults.
    /// Absent when the defaults applied or no container ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<crate::isolation::Limits>,
    /// The controls a host process ran under and whether each was enforced.
    /// Absent for a container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enforcement: Option<crate::isolation::Enforcement>,
    /// Why the command did not pass: the diff, or the environment with its
    /// proof (ADR 0092). Absent when it passed or never finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<crate::honest::Cause>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Logs {
    BoundedRetainedOutput,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum Coverage {
    CommandExecution,
}

impl Receipt {
    /// Redact secrets a receipt recorded before redaction existed.
    pub fn redact(&mut self) {
        if let Evidence::Exit(exit) = &mut self.evidence {
            for output in [&mut exit.stdout, &mut exit.stderr].into_iter().flatten() {
                output.redact();
            }
        }
    }

    /// Why the attempt did not pass, when it said.
    pub fn cause(&self) -> Option<&crate::honest::Cause> {
        match &self.evidence {
            Evidence::Exit(exit) => exit.cause.as_ref(),
            Evidence::Launch { cause, .. } => cause.as_ref(),
            Evidence::Withdrawn { .. } => None,
        }
    }

    pub fn exit(&self) -> Option<&Exit> {
        match &self.evidence {
            Evidence::Exit(exit) => Some(exit),
            _ => None,
        }
    }

    /// The exit's case report, only when the suite and the exit status agree: a clean exit with
    /// no failed points, or a failing exit with at least one.
    pub fn agreeing_case_report(&self) -> Option<&cases::Report> {
        let exit = self.exit()?;
        let report = exit.case_report.as_ref()?;
        let agrees = match (self.outcome, exit.exit_code, report.failed_points?) {
            (Outcome::CommandSucceeded, 0, 0) => true,
            (Outcome::CommandFailed, code, failed) => code != 0 && failed > 0,
            _ => false,
        };
        agrees.then_some(report)
    }

    /// Whether the agreeing case report shows this case as passed.
    pub fn case_passed(&self, name: &str) -> bool {
        self.agreeing_case_report()
            .and_then(|report| report.case(name))
            == Some(CaseState::Passed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wire-format goldens: each published shape reads and writes back byte for byte.
    fn round_trip(text: &str) -> Receipt {
        let receipt: Receipt = serde_json::from_str(text).unwrap();
        assert_eq!(serde_json::to_string(&receipt).unwrap(), text);
        receipt
    }

    #[test]
    fn every_published_shape_round_trips_unchanged() {
        let exit = round_trip(concat!(
            r#"{"attempt_id":"a","subject":"s","outcome":"command_failed","argv":["make","test"],"#,
            r#""runner":null,"provider_execution_id":"e","exit_code":9,"source":"docker_inspect","#,
            r#""stdout":{"text":"x","truncated":false},"stderr":null,"#,
            r#""logs":"bounded_retained_output","coverage":"command_execution"}"#
        ));
        assert_eq!(exit.exit().unwrap().exit_code, 9);
        let launch = round_trip(concat!(
            r#"{"attempt_id":"a","subject":"s","outcome":"launch_unavailable","#,
            r#""argv":["make"],"detail":"no runtime"}"#
        ));
        assert!(matches!(launch.evidence, Evidence::Launch { .. }));
        let suite = round_trip(concat!(
            r#"{"attempt_id":"a","subject":"s","outcome":"command_succeeded","argv":["make"],"#,
            r#""runner":"docker","provider_execution_id":"e","exit_code":0,"#,
            r#""source":"docker_inspect","stdout":{"text":"TAP version 13\n","truncated":false},"#,
            r#""stderr":{"text":"","truncated":false},"logs":"bounded_retained_output","#,
            r#""coverage":"command_execution","case_report":{"format":"tap13","#,
            r#""disposition":"required_cases_reported_pass","#,
            r#""cases":[{"name":"parses","disposition":"passed"}],"failed_points":0}}"#
        ));
        assert!(suite.case_passed("parses"));
        assert!(!suite.case_passed("absent"));
        let withdrawn = round_trip(concat!(
            r#"{"attempt_id":"a","subject":"s","outcome":"scope_changed_before_start","#,
            r#""provider_execution_id":"e"}"#
        ));
        assert!(matches!(withdrawn.evidence, Evidence::Withdrawn { .. }));
    }
}
