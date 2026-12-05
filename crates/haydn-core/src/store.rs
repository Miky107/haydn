//! What the run-store maintenance commands report.
//!
//! A store carries a format marker. A release writes only its current
//! format, reads older ones for inspection, and upgrades them in one
//! transaction. A backup is an inspection-only snapshot: it can be read
//! with `--store` but never admits or launches work.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;

/// How this release can use the store at a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Compatibility {
    /// No store exists yet; the first state change creates one.
    Missing,
    /// The store is in this release's format and accepts work.
    Current,
    /// The store is readable; `store upgrade` must run before it accepts work.
    UpgradeAvailable,
    /// A newer release wrote the store; this release refuses to change it.
    Newer,
    /// The file is not a Haydn run store.
    Foreign,
    /// An inspection-only backup; it never accepts work.
    Snapshot,
}

/// Recorded rows, the position a snapshot was taken at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Position {
    pub runs: u32,
    pub requests: u32,
    pub events: u32,
}

/// One applied format migration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Migration {
    pub from_format: u32,
    pub to_format: u32,
    /// The release that applied it.
    pub release: String,
}

/// The durable maintenance intent that fences state changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Maintenance {
    pub operation: String,
    pub owner: String,
    /// False when the owner can no longer write; the next maintenance
    /// operation takes the intent over and state changes are admitted.
    pub active: bool,
}

/// The store was written by a newer release than this one, which therefore
/// cannot read or enforce anything from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreNewer {
    pub format: u32,
    pub supported: u32,
}

impl std::fmt::Display for StoreNewer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "run store format {} is newer than this release supports ({})",
            self.format, self.supported
        )
    }
}

impl std::error::Error for StoreNewer {}

impl StoreNewer {
    /// The agent's own step, for hosts that install plugins from a marketplace.
    pub const UPGRADE: &'static str = "claude plugin update haydn@haydn";

    /// What a hook tells the agent: enforcement is off, and the step that
    /// turns it back on.
    pub fn notice(&self, release: &str) -> String {
        format!(
            "Haydn enforcement is off in this session: this haydn (release {release}, run store format {}) is older than the run store (format {}), so no gate, hold or check applies and nothing is recorded. Run `{}` (or your host's plugin update for haydn); the new release applies from the next session. Until then, report anything unchecked as unverified.",
            self.supported,
            self.format,
            Self::UPGRADE,
        )
    }
}

/// Where an inspection-only snapshot came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Snapshot {
    /// The source store path as given to `store backup`.
    pub source: String,
    /// The source store identity; absent for a format 1 source.
    pub source_store: Option<String>,
    pub source_format: u32,
    pub position: Position,
    /// The release that took the snapshot.
    pub release: String,
}

/// What `haydn store status` reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreStatus {
    pub schema_version: u32,
    pub path: String,
    pub compatibility: Compatibility,
    /// The store's format marker; absent when there is none to read.
    pub format: Option<u32>,
    /// The format this release writes.
    pub current_format: u32,
    pub store_id: Option<String>,
    pub journal_mode: Option<String>,
    pub records: Option<Position>,
    pub maintenance: Option<Maintenance>,
    pub snapshot: Option<Snapshot>,
    pub migrations: Vec<Migration>,
}

/// What `haydn store upgrade` reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreUpgrade {
    pub schema_version: u32,
    pub path: String,
    pub store_id: String,
    pub from_format: u32,
    pub to_format: u32,
    /// Migrations this call applied; empty when the store was current.
    pub applied: Vec<Migration>,
    /// Rows carried through unchanged.
    pub records: Position,
}

/// What `haydn store backup` reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StoreBackup {
    pub schema_version: u32,
    pub backup: String,
    pub snapshot: Snapshot,
}
