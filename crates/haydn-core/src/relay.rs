//! When a session should hand its run to a fresh one: after the host has
//! compacted the session's context, or the run has made attempts, as many
//! times as the root policy's `[handoff]` table allows.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The root policy's `[handoff]` table.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HandoffPolicy {
    /// Recommend a handoff once the host has compacted this many times.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_compactions: Option<u32>,
    /// Recommend a handoff once the run has made this many attempts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_attempts: Option<u32>,
}

impl HandoffPolicy {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The first limit the counts reach, compactions before attempts.
    pub fn reached(&self, compactions: u32, attempts: u32) -> Option<(HandoffReason, u32, u32)> {
        [
            (
                HandoffReason::Compactions,
                compactions,
                self.after_compactions,
            ),
            (HandoffReason::Attempts, attempts, self.after_attempts),
        ]
        .into_iter()
        .find_map(|(reason, count, limit)| {
            limit
                .filter(|limit| count >= *limit)
                .map(|limit| (reason, count, limit))
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HandoffReason {
    /// The host compacted the session's context.
    Compactions,
    /// The run made attempts.
    Attempts,
}

/// A recommendation to hand the run to a fresh session.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub struct HandoffAdvice {
    pub reason: HandoffReason,
    pub count: u32,
    pub limit: u32,
    /// `haydn handoff` for the latest candidate; absent before any attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
}

impl HandoffAdvice {
    pub fn message(&self, run: &str) -> String {
        let what = match (self.reason, self.count == 1) {
            (HandoffReason::Compactions, true) => "context compaction",
            (HandoffReason::Compactions, false) => "context compactions",
            (HandoffReason::Attempts, true) => "attempt",
            (HandoffReason::Attempts, false) => "attempts",
        };
        let next = match &self.argv {
            Some(argv) => format!(
                "run `{}` and start a fresh session from its packet",
                argv.join(" ")
            ),
            None => "write a handoff and start a fresh session".to_owned(),
        };
        format!(
            "haydn run {run} has had {} {what}, at or past the policy's limit of {}; {next}.",
            self.count, self.limit
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_reached_limit_names_the_reason() {
        let policy = HandoffPolicy {
            after_compactions: Some(2),
            after_attempts: Some(5),
        };
        assert_eq!(policy.reached(1, 4), None);
        assert_eq!(
            policy.reached(2, 9),
            Some((HandoffReason::Compactions, 2, 2))
        );
        assert_eq!(policy.reached(0, 5), Some((HandoffReason::Attempts, 5, 5)));
        assert_eq!(HandoffPolicy::default().reached(99, 99), None);
    }
}
