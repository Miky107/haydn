//! Presets and the catalogs that index them.
//!
//! A preset is a named, versioned policy fragment: verifiers, generated
//! rules, a workflow, runner suggestions and gate modes. The root policy pins
//! one by version or digest; the repository policy overrides what it
//! supplies. It grants no operator authority: the manifest has no place for
//! delivery, approvals, budgets, retention or owners, and a runner
//! suggestion approves nothing. Playbooks are not catalog items; see
//! `playbook` (ADR 0084).

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Result;

mod fetch;
mod layer;
pub mod report;
use crate::generated::{self, Declaration};
use crate::repository::{
    Binding, RepositoryView, TreeEntry, Workflow, validate_path, validate_verifier_id,
};
pub use fetch::{CatalogFetcher, Fetched, fetch, is_object, validate_reference, validate_url};
pub use layer::{Applied, AppliedPreset, Layer, open, resolve};

pub const SCHEMA_VERSION: u32 = 1;
/// The index file at the root of every catalog.
pub const INDEX: &str = "catalog.toml";
pub const FILE_LIMIT: usize = 256 * 1024;
const SNAPSHOT_LIMIT: usize = 8 * 1024 * 1024;
const MAX_FILES: usize = 4096;
const MAX_ENTRIES: usize = 256;
const MAX_RUNNERS: usize = 16;

/// A catalog's regular files at one fixed identity, by catalog-relative path.
#[derive(Default)]
pub struct Snapshot {
    files: BTreeMap<String, Vec<u8>>,
    bytes: usize,
}

impl Snapshot {
    pub fn insert(&mut self, path: &str, bytes: Vec<u8>) -> Result<()> {
        validate_path(path)?;
        if bytes.len() > FILE_LIMIT {
            return Err(format!("catalog file {path} exceeds the size limit").into());
        }
        self.bytes += bytes.len();
        if self.files.len() == MAX_FILES || self.bytes > SNAPSHOT_LIMIT {
            return Err("catalog exceeds the snapshot limit".into());
        }
        self.files.insert(path.to_owned(), bytes);
        Ok(())
    }

    /// The regular files under PREFIX of a policy tree.
    pub fn from_tree(
        repository: &dyn RepositoryView,
        entries: &[TreeEntry],
        prefix: &str,
    ) -> Result<Self> {
        validate_path(prefix)?;
        let mut snapshot = Self::default();
        for entry in entries.iter().filter(|entry| entry.is_regular()) {
            if let Some(path) = entry.path.strip_prefix(&format!("{prefix}/")) {
                snapshot.insert(path, repository.blob(&entry.object, FILE_LIMIT)?)?;
            }
        }
        Ok(snapshot)
    }

    fn read(&self, path: &str) -> Result<&[u8]> {
        Ok(self
            .files
            .get(path)
            .ok_or_else(|| format!("catalog has no file {path}"))?)
    }

    /// The digest of every file of the snapshot.
    fn digest(&self) -> String {
        let mut hasher = Sha256::new();
        for (path, bytes) in &self.files {
            hasher.update((path.len() as u64).to_be_bytes());
            hasher.update(path);
            hasher.update((bytes.len() as u64).to_be_bytes());
            hasher.update(bytes);
        }
        let hex: String = hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("sha256:{hex}")
    }
}

/// Where a catalog's files came from.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Origin {
    /// The presets that ship with haydn.
    Builtin,
    /// A local directory, identified by the digest of its files.
    Directory { path: String },
    /// A Git repository read at one commit. `pinned` is true when the
    /// reference already named that commit; otherwise the commit records
    /// where the moving reference pointed.
    Git {
        url: String,
        reference: String,
        commit: String,
        pinned: bool,
    },
    /// A directory of the approved policy tree.
    Policy { path: String },
}

/// `catalog.toml`: what a catalog offers and where each manifest lives.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Index {
    pub schema_version: u32,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Each `path` names a preset manifest file.
    #[serde(default)]
    pub presets: Vec<Entry>,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub name: String,
    pub version: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A preset manifest.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    pub schema_version: u32,
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub verifications: Vec<Binding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generated: Vec<Declaration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<Workflow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runners: Vec<RunnerSuggestion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gates: Vec<Gate>,
}

/// A runner image the preset's verifiers expect. Only the operator approves
/// a runner; a suggestion is a hint for that decision.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunnerSuggestion {
    pub image: String,
    pub purpose: String,
}

/// How a verifier's result gates delivery. The root policy's own gate for
/// the same verifier takes precedence.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Gate {
    pub verifier: String,
    pub mode: GateMode,
}

/// `off` drops a gate, `warning` reports it without holding and `error`
/// (the default) holds; they are ordered from loosest to strictest.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum GateMode {
    Off,
    Warning,
    #[default]
    Error,
}

/// `preset = { ... }` in the root policy. `catalog` is a directory of the
/// policy tree; without it the built-in catalog applies.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PresetPin {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<String>,
}

/// A preset read from a catalog, with the digest of its manifest bytes.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct ResolvedPreset {
    pub path: String,
    pub digest: String,
    pub preset: Preset,
}

/// One catalog entry as `catalog list` reports it.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Summary {
    pub name: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

pub struct Catalog {
    pub origin: Origin,
    pub index: Index,
    snapshot: Snapshot,
}

const BUILTIN: &[(&str, &str)] = &[
    (INDEX, include_str!("catalog/builtin/catalog.toml")),
    (
        "presets/rust-cli.toml",
        include_str!("catalog/builtin/presets/rust-cli.toml"),
    ),
    (
        "presets/rust-cli-1.1.0.toml",
        include_str!("catalog/builtin/presets/rust-cli-1.1.0.toml"),
    ),
    (
        "presets/node-ts-lib.toml",
        include_str!("catalog/builtin/presets/node-ts-lib.toml"),
    ),
    (
        "presets/python-uv.toml",
        include_str!("catalog/builtin/presets/python-uv.toml"),
    ),
    (
        "presets/go-module.toml",
        include_str!("catalog/builtin/presets/go-module.toml"),
    ),
    (
        "presets/go-module-1.1.0.toml",
        include_str!("catalog/builtin/presets/go-module-1.1.0.toml"),
    ),
    (
        "presets/java-maven.toml",
        include_str!("catalog/builtin/presets/java-maven.toml"),
    ),
    (
        "presets/java-maven-1.1.0.toml",
        include_str!("catalog/builtin/presets/java-maven-1.1.0.toml"),
    ),
];

impl Catalog {
    pub fn builtin() -> Result<Self> {
        let mut snapshot = Snapshot::default();
        for (path, text) in BUILTIN {
            snapshot.insert(path, text.as_bytes().to_vec())?;
        }
        Self::open(Origin::Builtin, snapshot)
    }

    pub fn open(origin: Origin, snapshot: Snapshot) -> Result<Self> {
        let text = std::str::from_utf8(snapshot.read(INDEX)?)?;
        let index: Index = toml::from_str(text).map_err(|error| format!("{INDEX}: {error}"))?;
        if index.schema_version != SCHEMA_VERSION {
            return Err(format!("{INDEX}: unsupported schema version").into());
        }
        validate_name(&index.name)?;
        if index.presets.len() > MAX_ENTRIES {
            return Err(format!("{INDEX}: entry count exceeds the catalog limit").into());
        }
        let mut seen = BTreeSet::new();
        for entry in &index.presets {
            validate_name(&entry.name)?;
            validate_version(&entry.version)?;
            validate_path(&entry.path)?;
            if !seen.insert((&entry.name, &entry.version)) {
                return Err(
                    format!("{INDEX}: {} {} is listed twice", entry.name, entry.version).into(),
                );
            }
        }
        Ok(Self {
            origin,
            index,
            snapshot,
        })
    }

    /// The digest of every file the catalog holds.
    pub fn digest(&self) -> String {
        self.snapshot.digest()
    }

    pub fn presets(&self) -> Vec<(Summary, Option<String>)> {
        self.summaries(&self.index.presets, |entry| {
            self.read_preset(entry).map(|preset| preset.digest)
        })
    }

    /// Each entry with its digest, or the reason it does not resolve.
    fn summaries(
        &self,
        entries: &[Entry],
        digest: impl Fn(&Entry) -> Result<String>,
    ) -> Vec<(Summary, Option<String>)> {
        entries
            .iter()
            .map(|entry| {
                let (digest, problem) = match digest(entry) {
                    Ok(digest) => (Some(digest), None),
                    Err(error) => (None, Some(format!("{}: {error}", entry.path))),
                };
                let summary = Summary {
                    name: entry.name.clone(),
                    version: entry.version.clone(),
                    description: entry.description.clone(),
                    digest,
                };
                (summary, problem)
            })
            .collect()
    }

    /// The preset NAME that matches VERSION and DIGEST, whichever are given.
    pub fn preset(
        &self,
        name: &str,
        version: Option<&str>,
        digest: Option<&str>,
    ) -> Result<ResolvedPreset> {
        let found = self.matching(&self.index.presets, name, version, digest, |entry| {
            self.read_preset(entry)
                .map(|preset| (preset.digest.clone(), preset))
        })?;
        Ok(found)
    }

    fn matching<T>(
        &self,
        entries: &[Entry],
        name: &str,
        version: Option<&str>,
        digest: Option<&str>,
        read: impl Fn(&Entry) -> Result<(String, T)>,
    ) -> Result<T> {
        let mut candidates = entries
            .iter()
            .filter(|entry| entry.name == name && version.is_none_or(|v| v == entry.version))
            .peekable();
        if candidates.peek().is_none() {
            let version = version.map_or(String::new(), |version| format!(" {version}"));
            return Err(format!("catalog {} has no {name}{version}", self.index.name).into());
        }
        let mut found = None;
        for entry in candidates {
            let (actual, item) = read(entry)?;
            if digest.is_none_or(|digest| digest == actual) {
                if found.is_some() {
                    return Err(
                        format!("{name} matches several catalog entries; pin a version").into(),
                    );
                }
                found = Some(item);
            }
        }
        found.ok_or_else(|| format!("{name} does not match the pinned digest").into())
    }

    fn read_preset(&self, entry: &Entry) -> Result<ResolvedPreset> {
        let bytes = self.snapshot.read(&entry.path)?;
        let preset: Preset = toml::from_str(std::str::from_utf8(bytes)?)?;
        if preset.name != entry.name || preset.version != entry.version {
            return Err("manifest name or version differs from the index".into());
        }
        preset.validate()?;
        Ok(ResolvedPreset {
            path: entry.path.clone(),
            digest: format!("sha256:{}", generated::sha256_hex(bytes)),
            preset,
        })
    }
}

impl Preset {
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != SCHEMA_VERSION {
            return Err("unsupported preset schema version".into());
        }
        validate_name(&self.name)?;
        validate_version(&self.version)?;
        generated::validate(&self.generated)?;
        let bindings = self
            .verifications
            .iter()
            .cloned()
            .chain(self.generated.iter().map(Declaration::binding))
            .collect::<Vec<_>>();
        validate_bindings(&bindings)?;
        if let Some(workflow) = &self.workflow {
            workflow.validate(&bindings.iter().collect::<Vec<_>>())?;
        }
        if self.runners.len() > MAX_RUNNERS {
            return Err("runner suggestion count exceeds the preset limit".into());
        }
        for runner in &self.runners {
            if runner.image.is_empty()
                || runner.image.len() > 256
                || runner
                    .image
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control())
                || runner.purpose.len() > 256
            {
                return Err("invalid runner suggestion".into());
            }
        }
        let mut gated = BTreeSet::new();
        for gate in &self.gates {
            if !gated.insert(&gate.verifier) {
                return Err(format!("preset gates verifier {} twice", gate.verifier).into());
            }
            if bindings.iter().all(|binding| binding.id != gate.verifier) {
                return Err(format!("preset gates undeclared verifier {}", gate.verifier).into());
            }
        }
        Ok(())
    }
}

fn validate_bindings(bindings: &[Binding]) -> Result<()> {
    let mut ids = BTreeSet::new();
    for binding in bindings {
        binding.validate()?;
        if !ids.insert(&binding.id) {
            return Err(format!("duplicate verifier id {}", binding.id).into());
        }
    }
    Ok(())
}

/// Validate a pin and the catalog directory it names.
pub fn validate_pin(name: &str, version: Option<&str>, digest: Option<&str>) -> Result<()> {
    validate_name(name)?;
    if version.is_none() && digest.is_none() {
        return Err(format!("{name} needs a pinned version or digest").into());
    }
    if let Some(version) = version {
        validate_version(version)?;
    }
    if let Some(digest) = digest {
        let hex = digest.strip_prefix("sha256:").unwrap_or("");
        if hex.len() != 64
            || !hex
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(format!("{name} digest is not sha256:HEX").into());
        }
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<()> {
    validate_verifier_id(name).map_err(|_| format!("invalid catalog name {name:?}"))?;
    Ok(())
}

fn validate_version(version: &str) -> Result<()> {
    if version.is_empty()
        || version.len() > 64
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".+-".contains(&byte))
    {
        return Err(format!("invalid version {version:?}").into());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
