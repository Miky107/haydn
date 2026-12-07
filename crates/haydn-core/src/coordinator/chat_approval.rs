//! Requests an older Haydn kept in the store (ADR 0106).
//!
//! Haydn used to put an operator action to the user and wait for the answer.
//! It asks nothing now, and nothing writes these rows, but a store that holds
//! them still reads: the trail and the report show what an earlier run did.

use super::ports::Records;
use crate::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatState {
    Pending,
    Approved,
    Refused,
    Used,
    Closed,
}

impl ChatState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Refused => "refused",
            Self::Used => "used",
            Self::Closed => "closed",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "pending" => Self::Pending,
            "approved" => Self::Approved,
            "refused" => Self::Refused,
            "used" => Self::Used,
            "closed" => Self::Closed,
            _ => return None,
        })
    }
}

/// One request an older Haydn recorded, as the store keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatApproval {
    pub id: String,
    pub digest: String,
    pub word: String,
    /// What the action was, in one paragraph.
    pub summary: String,
    pub checkout: String,
    pub tree: String,
    pub run_id: Option<String>,
    pub requested_ms: u64,
    pub state: ChatState,
    pub decided_ms: Option<u64>,
    pub used_ms: Option<u64>,
    pub channel: Option<String>,
}

impl ChatApproval {
    /// The action in one line, for a report.
    pub fn headline(&self) -> &str {
        self.summary.split(". ").next().unwrap_or(&self.summary)
    }
}

/// The requests an older Haydn recorded for a run, for its report.
pub fn recorded_for(records: &dyn Records, run_id: &str) -> Result<Vec<ChatApproval>> {
    Ok(records
        .chat_approvals()?
        .into_iter()
        .filter(|request| {
            request.state == ChatState::Used && request.run_id.as_deref() == Some(run_id)
        })
        .collect())
}
