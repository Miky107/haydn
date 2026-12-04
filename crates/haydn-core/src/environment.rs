//! The environment a repository's verifiers run in (ADR 0057):
//! `.haydn/Containerfile` (or `.haydn/Dockerfile`), with `.haydn/environment.toml` naming the files its
//! build reads and the limits a run needs. Haydn knows no language or
//! package manager; whoever writes the definition does.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::Result;
use crate::isolation::Resources;
use crate::repository::{EntryKind, RepositoryView, TreeEntry};

/// The directory a repository keeps its environment in.
pub const DIRECTORY: &str = ".haydn";
/// The image definition; any OCI build tool reads either name.
pub const DEFINITION: &str = ".haydn/Containerfile";
pub const DOCKERFILE: &str = ".haydn/Dockerfile";
pub const SETTINGS: &str = ".haydn/environment.toml";

/// Bounds on what a build reads from the repository.
const FILE_LIMIT: usize = 16 * 1024 * 1024;
const TOTAL_LIMIT: usize = 128 * 1024 * 1024;
const FILES: usize = 5_000;

/// What to build, and the files the build may read.
#[derive(Debug, PartialEq, Eq)]
pub struct Recipe {
    pub dockerfile: String,
    pub files: Vec<RecipeFile>,
}

/// A repository file the build reads, as the tree records it.
#[derive(Debug, PartialEq, Eq)]
pub struct RecipeFile {
    pub path: String,
    pub executable: bool,
    pub bytes: Vec<u8>,
}

impl Recipe {
    /// A name that changes whenever the build's inputs change.
    pub fn tag(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(self.dockerfile.as_bytes());
        for file in &self.files {
            digest.update([0, u8::from(file.executable)]);
            digest.update(file.path.as_bytes());
            digest.update([0]);
            digest.update(file.bytes.len().to_le_bytes());
            digest.update(&file.bytes);
        }
        format!("haydn-runner:{}", short(&digest.finalize()))
    }
}

/// One tree's environment.
#[derive(Debug)]
pub struct Environment {
    pub recipe: Recipe,
    /// The limits the definition declares for a run.
    pub resources: Option<Resources>,
    /// A digest of the definition: the Dockerfile and the settings.
    pub definition: String,
    /// Everything under `.haydn/` is as the approved policy tree has it, so
    /// the candidate did not write or change what verifies it.
    pub approved: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    /// Files, or directories, the build copies; nothing else is visible.
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    resources: Option<Resources>,
}

/// Whether `path` is part of what verifies a candidate. Every file under
/// the directory counts, since a check script weakens a run as much as its
/// image; notes are statements and change nothing that runs.
pub fn owns(path: &Path) -> bool {
    path.starts_with(DIRECTORY) && path != Path::new(crate::notes::NOTES)
}

/// The environment `subject` defines, or `None` when it defines none.
pub fn environment(
    repository: &dyn RepositoryView,
    policy_tree: &str,
    subject: &str,
) -> Result<Option<Environment>> {
    let entries: BTreeMap<String, TreeEntry> = regular(repository, subject)?;
    let Some(dockerfile) = entries.get(DEFINITION).or_else(|| entries.get(DOCKERFILE)) else {
        return Ok(None);
    };
    let dockerfile = text(repository, dockerfile)?;
    let settings_text = match entries.get(SETTINGS) {
        Some(entry) => text(repository, entry)?,
        None => String::new(),
    };
    let settings: Settings =
        toml::from_str(&settings_text).map_err(|error| format!("{SETTINGS}: {error}"))?;
    if let Some(resources) = &settings.resources {
        resources.validate()?;
    }
    let approved_entries = regular(repository, policy_tree)?;
    let owned = |entries: &BTreeMap<String, TreeEntry>| {
        entries
            .iter()
            .filter(|(path, _)| owns(Path::new(path)))
            .map(|(path, entry)| (path.clone(), entry.kind, entry.object.clone()))
            .collect::<Vec<_>>()
    };
    let approved = owned(&entries) == owned(&approved_entries);
    let mut files = Vec::new();
    let mut total = 0usize;
    for (path, entry) in &entries {
        let wanted = settings
            .files
            .iter()
            .any(|listed| Path::new(path).starts_with(listed));
        if !wanted {
            continue;
        }
        let bytes = repository.blob(&entry.object, FILE_LIMIT)?;
        total = total.saturating_add(bytes.len());
        if files.len() == FILES || total > TOTAL_LIMIT {
            return Err(format!(
                "{SETTINGS} selects more than {FILES} files or {TOTAL_LIMIT} bytes; list only what the build reads"
            )
            .into());
        }
        files.push(RecipeFile {
            path: path.clone(),
            executable: entry.kind == EntryKind::Executable,
            bytes,
        });
    }
    for listed in &settings.files {
        if !files
            .iter()
            .any(|file| Path::new(&file.path).starts_with(listed))
        {
            return Err(format!("{SETTINGS} lists {listed}, which the tree does not hold").into());
        }
    }
    let mut digest = Sha256::new();
    digest.update(dockerfile.as_bytes());
    digest.update([0]);
    digest.update(settings_text.as_bytes());
    Ok(Some(Environment {
        recipe: Recipe { dockerfile, files },
        resources: settings.resources,
        definition: format!("sha256:{}", short(&digest.finalize())),
        approved,
    }))
}

fn regular(repository: &dyn RepositoryView, tree: &str) -> Result<BTreeMap<String, TreeEntry>> {
    Ok(repository
        .entries(tree)?
        .into_iter()
        .filter(TreeEntry::is_regular)
        .map(|entry| (entry.path.clone(), entry))
        .collect())
}

fn text(repository: &dyn RepositoryView, entry: &TreeEntry) -> Result<String> {
    Ok(String::from_utf8(
        repository.blob(&entry.object, FILE_LIMIT)?,
    )?)
}

fn short(digest: &[u8]) -> String {
    digest.iter().take(16).fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}
