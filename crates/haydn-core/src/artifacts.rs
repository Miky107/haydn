//! Retained artifacts, owned-resource cleanup and run archival.
//!
//! Payload bytes live in a content-addressed store behind a port; the run
//! store catalogues each payload and every reference to it. A reader
//! recomputes the digest at delivery, so a changed or removed payload shows
//! as unavailable while its historical reference stays.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Result;

pub const VERSION: u32 = 1;

/// The largest payload one artifact may publish.
pub const LIMIT: usize = 8 * 1024 * 1024;

/// The content address of `bytes`, as `sha256:<hex>`.
pub fn digest(bytes: &[u8]) -> String {
    let hex: String = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256:{hex}")
}

pub fn validate_digest(digest: &str) -> Result<()> {
    match digest.strip_prefix("sha256:") {
        Some(hex)
            if hex.len() == 64
                && hex
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) =>
        {
            Ok(())
        }
        _ => Err("artifact digest must be sha256: followed by 64 lowercase hex digits".into()),
    }
}

/// One published payload, as the run store catalogues it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactRecord {
    pub digest: String,
    pub size: u64,
    pub media_type: String,
    /// What produced the bytes, such as `haydn` or a recorded execution source.
    pub producer: String,
    pub published_ms: u64,
}

/// A run's scoped link to a published payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactReference {
    pub run_id: String,
    pub role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    /// The preview that published the payload, derived from its request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_id: Option<String>,
    pub digest: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The run state as archived.
    RunRecord,
    /// An attempt's retained standard output.
    Stdout,
    /// An attempt's retained standard error.
    Stderr,
    /// A performance measurement set; the reference's attempt field holds
    /// `<comparison>.<measurement>`.
    Measurement,
    /// An input kept because the attempt failed a named case with it.
    FailingInput,
    /// The manifest of a previewed candidate that is not a stored tree.
    SubjectManifest,
    /// The bytes of a previewed patch.
    Patch,
    /// The kept input an attempt was launched against.
    LaunchInput,
    /// A command's whole document, kept because its summary was shorter
    /// (ADR 0081). Its run is the one the document names, or [`OUTPUT_RUN`].
    Output,
    /// A rejected attempt's commits as a git bundle (ADR 0099).
    Bundle,
}

/// The run an output artifact names when its command was not about a run.
/// No run has this identifier, so such a payload is reclaimed by retention
/// like one no run references.
pub const OUTPUT_RUN: &str = "-";

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RunRecord => "run_record",
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
            Self::Measurement => "measurement",
            Self::FailingInput => "failing_input",
            Self::SubjectManifest => "subject_manifest",
            Self::Patch => "patch",
            Self::LaunchInput => "launch_input",
            Self::Output => "output",
            Self::Bundle => "bundle",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        Ok(match text {
            "run_record" => Self::RunRecord,
            "stdout" => Self::Stdout,
            "stderr" => Self::Stderr,
            "measurement" => Self::Measurement,
            "failing_input" => Self::FailingInput,
            "subject_manifest" => Self::SubjectManifest,
            "patch" => Self::Patch,
            "launch_input" => Self::LaunchInput,
            "output" => Self::Output,
            "bundle" => Self::Bundle,
            _ => return Err(format!("unknown artifact role {text}").into()),
        })
    }
}

/// The settled disposition of one owned execution resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CleanupRecord {
    pub run_id: String,
    pub attempt_id: String,
    /// The execution identifier recorded at launch.
    pub resource: String,
    /// The runtime that holds the resource.
    pub runtime: String,
    /// The store that owns the run and settles the obligation.
    pub owner: String,
    pub policy: CleanupPolicy,
    pub disposition: CleanupDisposition,
    /// Resources found under the same name that are not the recorded one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preserved: Vec<String>,
    /// The staged snapshot directory discarded once the resource settled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    pub settled_ms: u64,
}

/// A cleanup the run took on before allocating an execution. It names the
/// attempt's containment scope at once and each resource as it becomes
/// known; a cleanup record for the attempt discharges it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CleanupObligation {
    pub run_id: String,
    pub attempt_id: String,
    /// The approved runner that allocates the resources.
    pub runtime: String,
    /// The store that owns the run and settles the obligation.
    pub owner: String,
    pub policy: CleanupPolicy,
    /// The execution identifier, once the runtime created it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// The staged snapshot directory, once allocated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    pub recorded_ms: u64,
}

/// Days a payload outlives the archive of every run that references it, unless the root
/// policy declares otherwise.
pub const DEFAULT_RETENTION_DAYS: u32 = 30;

const MAX_RETENTION_DAYS: u32 = 3650;

const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// The root policy's `[retention]` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetentionPolicy {
    /// Days, 1 to 3650, a payload stays after every run referencing it is archived.
    pub artifact_days: u32,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            artifact_days: DEFAULT_RETENTION_DAYS,
        }
    }
}

impl RetentionPolicy {
    pub fn validate(self) -> Result<()> {
        if (1..=MAX_RETENTION_DAYS).contains(&self.artifact_days) {
            Ok(())
        } else {
            Err(format!("retention artifact_days must be 1 to {MAX_RETENTION_DAYS}").into())
        }
    }

    pub fn ms(self) -> u64 {
        u64::from(self.artifact_days) * DAY_MS
    }
}

/// A payload reclaimed under its retention; its catalogue entry and
/// references stay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Expiration {
    pub digest: String,
    pub expired_ms: u64,
    /// The retention that had elapsed.
    pub retention_ms: u64,
}

/// What stays of a request record retired with its archived run, so a late
/// copy of the request is refused rather than run again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RetiredRequest {
    pub request_id: String,
    pub run_id: String,
    pub retired_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CleanupPolicy {
    /// Remove the recorded resource by its exact identity when its ownership label still names
    /// the attempt; preserve anything else.
    RemoveOwned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CleanupDisposition {
    /// The recorded resource was present, owned, and removed.
    Removed,
    /// The runtime holds no resource with the recorded identity.
    Absent,
}

impl CleanupDisposition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Removed => "removed",
            Self::Absent => "absent",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        Ok(match text {
            "removed" => Self::Removed,
            "absent" => Self::Absent,
            _ => return Err(format!("unknown cleanup disposition {text}").into()),
        })
    }
}

/// The revision at which a run became read-only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ArchiveRecord {
    pub run_id: String,
    pub revision: u64,
    pub archived_ms: u64,
}

/// What `artifact prune` reports: the payloads and request records it reclaimed.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct PruneReport {
    pub schema_version: u32,
    pub pruned_ms: u64,
    pub expired: Vec<Expiration>,
    pub retired_requests: Vec<RetiredRequest>,
}

/// What `run archive` reports.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ArchiveReport {
    pub schema_version: u32,
    pub run_id: String,
    /// The run revision the archive event recorded.
    pub archived_revision: String,
    pub archived_ms: u64,
    pub artifacts: Vec<PublishedArtifact>,
    pub cleanups: Vec<CleanupRecord>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct PublishedArtifact {
    pub role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    pub digest: String,
    pub size: u64,
    pub media_type: String,
    /// The retained text was cut at its bound when it was observed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// What `artifact show` reports.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct ArtifactView {
    pub schema_version: u32,
    #[serde(flatten)]
    pub record: ArtifactRecord,
    pub availability: Availability,
    /// When retention reclaimed the payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expired_ms: Option<u64>,
    pub references: Vec<ArtifactReference>,
    /// The payload as text, when it is available and valid UTF-8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    /// The stored bytes match the catalogued digest.
    Available,
    /// The payload store holds no bytes for the digest.
    Missing,
    /// The stored bytes no longer match the digest; they are not delivered.
    Corrupt,
    /// Retention reclaimed the payload; its record and references remain.
    Expired,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digests_are_full_lowercase_sha256() {
        let empty = digest(b"");
        assert_eq!(
            empty,
            "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert!(validate_digest(&empty).is_ok());
        assert!(validate_digest(&empty.to_uppercase()).is_err());
        assert!(validate_digest("sha256:../../etc").is_err());
        assert!(validate_digest(&empty[..70]).is_err());
    }
}
