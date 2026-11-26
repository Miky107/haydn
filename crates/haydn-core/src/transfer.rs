//! Moving a run's ownership from one store to another.
//!
//! A store owns every run it opened or imported. Export writes a sealed
//! bundle addressed to one destination store and records the handoff;
//! from then on the source store refuses every state change for the run.
//! Import admits the bundle only into the addressed store and records the
//! receipt there. Without a clock, ownership never lapses: it moves only
//! by an explicit export.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Result;

pub const VERSION: u32 = 1;
pub const BUNDLE_FORMAT: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// The run left this store; the peer owns it.
    Out,
    /// The run arrived from the peer; this store owns it.
    In,
}

/// One recorded ownership handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TransferRecord {
    /// The handoff number for the run, counted across every store it
    /// passed through.
    pub sequence: u32,
    pub direction: Direction,
    pub peer_store: String,
    /// The run revision the handoff carried.
    pub revision: u64,
    /// The bundle seal.
    pub digest: String,
}

/// Which store may change a run, as this store's records show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "owner", rename_all = "snake_case")]
pub enum Ownership {
    /// This store owns the run.
    Local,
    /// The run was handed to another store; this copy is read-only.
    Transferred { store_id: String, revision: String },
}

impl Ownership {
    pub fn from_records(records: &[TransferRecord]) -> Self {
        match records.last() {
            Some(record) if record.direction == Direction::Out => Self::Transferred {
                store_id: record.peer_store.clone(),
                revision: record.revision.to_string(),
            },
            _ => Self::Local,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BundleEvent {
    pub revision: u64,
    pub kind: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BundleRequest {
    pub request_id: String,
    pub payload: String,
    pub result: String,
}

/// What a bundle carries: the full ordered history and every recorded
/// request for one run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BundleContent {
    pub format: u32,
    pub run_id: String,
    pub source_store: String,
    pub destination_store: String,
    /// Counts handoffs of this run across stores; a store admits only a
    /// handoff newer than any it recorded, so a bundle imports once.
    pub handoff: u32,
    pub revision: u64,
    pub events: Vec<BundleEvent>,
    pub requests: Vec<BundleRequest>,
    /// When each context compaction of the session was recorded, in
    /// milliseconds, oldest first. The `[handoff] after_compactions` limit
    /// counts them, so the run's new store must see the same count.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compactions: Vec<u64>,
}

/// A bundle file: its content and the SHA-256 of the content's encoding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    pub content: BundleContent,
    pub seal: String,
}

impl Bundle {
    pub fn seal(content: BundleContent) -> Result<Self> {
        let seal = digest(&content)?;
        Ok(Self { content, seal })
    }

    /// Parse a bundle and check its format, shape and seal.
    pub fn open(bytes: &[u8]) -> Result<Self> {
        crate::strict_json::validate(bytes)?;
        let bundle: Self = serde_json::from_slice(bytes)?;
        let content = &bundle.content;
        if content.format != BUNDLE_FORMAT {
            return Err(format!("unsupported transfer bundle format {}", content.format).into());
        }
        if digest(content)? != bundle.seal {
            return Err("transfer bundle seal does not match its content".into());
        }
        let ordered = content
            .events
            .iter()
            .enumerate()
            .all(|(index, event)| event.revision == index as u64 + 1);
        if content.events.is_empty()
            || !ordered
            || content.events.last().map(|event| event.revision) != Some(content.revision)
        {
            return Err("transfer bundle history is not contiguous up to its revision".into());
        }
        Ok(bundle)
    }
}

fn digest(content: &BundleContent) -> Result<String> {
    let encoded = serde_json::to_vec(content)?;
    Ok(Sha256::digest(&encoded)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// What `transfer identity` reports: the identity a bundle must name.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct StoreIdentity {
    pub schema_version: u32,
    pub path: String,
    pub store_id: String,
}

/// What `transfer export` reports.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct TransferExport {
    pub schema_version: u32,
    pub run_id: String,
    pub revision: String,
    pub source_store: String,
    pub destination_store: String,
    pub bundle: String,
    pub seal: String,
    /// False when an earlier export of the same revision to the same store
    /// was written again; no new handoff was recorded.
    pub recorded: bool,
}

/// What `transfer import` reports.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct TransferImport {
    pub schema_version: u32,
    pub run_id: String,
    pub revision: String,
    pub source_store: String,
    pub store_id: String,
    pub seal: String,
    pub events_added: u32,
    pub requests_added: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content() -> BundleContent {
        BundleContent {
            format: BUNDLE_FORMAT,
            run_id: "run".into(),
            source_store: "a".into(),
            destination_store: "b".into(),
            handoff: 1,
            revision: 2,
            events: vec![
                BundleEvent {
                    revision: 1,
                    kind: "opened".into(),
                    state: "{}".into(),
                },
                BundleEvent {
                    revision: 2,
                    kind: "reserved".into(),
                    state: "{}".into(),
                },
            ],
            requests: Vec::new(),
            compactions: Vec::new(),
        }
    }

    #[test]
    fn a_sealed_bundle_opens_and_a_changed_one_does_not() -> Result<()> {
        let bundle = Bundle::seal(content())?;
        let bytes = serde_json::to_vec(&bundle)?;
        assert_eq!(Bundle::open(&bytes)?, bundle);

        let mut changed = bundle.clone();
        changed.content.destination_store = "c".into();
        let error = Bundle::open(&serde_json::to_vec(&changed)?).unwrap_err();
        assert!(error.to_string().contains("seal"), "{error}");

        let mut gap = content();
        gap.events.remove(0);
        gap.revision = 2;
        let error = Bundle::open(&serde_json::to_vec(&Bundle::seal(gap)?)?).unwrap_err();
        assert!(error.to_string().contains("contiguous"), "{error}");
        Ok(())
    }

    #[test]
    fn compactions_are_sealed_and_a_bundle_without_them_still_opens() -> Result<()> {
        let plain = Bundle::seal(content())?;
        let encoded = serde_json::to_string(&plain)?;
        assert!(!encoded.contains("compactions"), "{encoded}");
        assert!(
            Bundle::open(encoded.as_bytes())?
                .content
                .compactions
                .is_empty()
        );

        let counted = Bundle::seal(BundleContent {
            compactions: vec![10, 20],
            ..content()
        })?;
        assert_ne!(counted.seal, plain.seal);
        let reopened = Bundle::open(&serde_json::to_vec(&counted)?)?;
        assert_eq!(reopened.content.compactions, [10, 20]);

        let mut changed = counted.clone();
        changed.content.compactions.pop();
        let error = Bundle::open(&serde_json::to_vec(&changed)?).unwrap_err();
        assert!(error.to_string().contains("seal"), "{error}");
        Ok(())
    }

    #[test]
    fn ownership_follows_the_last_handoff() {
        let record = |direction| TransferRecord {
            sequence: 1,
            direction,
            peer_store: "b".into(),
            revision: 3,
            digest: "d".into(),
        };
        assert_eq!(Ownership::from_records(&[]), Ownership::Local);
        assert_eq!(
            Ownership::from_records(&[record(Direction::Out)]),
            Ownership::Transferred {
                store_id: "b".into(),
                revision: "3".into()
            }
        );
        assert_eq!(
            Ownership::from_records(&[record(Direction::Out), record(Direction::In)]),
            Ownership::Local
        );
    }
}
