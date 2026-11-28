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

/// Where a repository already says what it builds and tests with, so whoever
/// writes the environment reuses it rather than guessing (ADR 0053). Lines
/// are matched by their shape; the report names each source line.
#[derive(Debug, Default, serde::Serialize, schemars::JsonSchema)]
pub struct Facts {
    pub schema_version: u32,
    pub tree: String,
    /// Images the repository's CI, development container or own image
    /// definitions start from.
    pub images: Vec<Fact>,
    /// Services the CI or a compose file runs beside the code.
    pub services: Vec<Fact>,
    /// Tool versions pinned by version files and CI setup steps.
    pub tools: Vec<Fact>,
    /// Files read for these facts.
    pub sources: Vec<String>,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema)]
pub struct Fact {
    /// The image, the service's image, or the tool.
    pub name: String,
    /// The version, for a tool.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub path: String,
    pub line: usize,
}

const FACT_FILE_LIMIT: usize = 512 * 1024;

/// Files whose name alone pins a tool's version.
const VERSION_FILES: [(&str, &str); 7] = [
    (".nvmrc", "node"),
    (".node-version", "node"),
    (".python-version", "python"),
    (".ruby-version", "ruby"),
    (".java-version", "java"),
    ("rust-toolchain", "rust"),
    (".go-version", "go"),
];

pub fn facts(repository: &dyn RepositoryView, reference: &str) -> Result<Facts> {
    let tree = repository.tree(reference)?;
    let mut facts = Facts {
        schema_version: 1,
        tree: tree.clone(),
        ..Facts::default()
    };
    for entry in repository.entries(&tree)? {
        if !entry.is_regular() {
            continue;
        }
        let path = entry.path.as_str();
        let name = path.rsplit('/').next().unwrap_or(path);
        let lower = name.to_ascii_lowercase();
        let workflow = (path.starts_with(".github/workflows/")
            || name == ".gitlab-ci.yml"
            || path.starts_with(".circleci/")
            || name == "bitbucket-pipelines.yml")
            && (lower.ends_with(".yml") || lower.ends_with(".yaml"));
        let compose = (lower.starts_with("docker-compose") || lower.starts_with("compose"))
            && (lower.ends_with(".yml") || lower.ends_with(".yaml"));
        let definition = lower == "dockerfile"
            || lower == "containerfile"
            || lower.ends_with(".dockerfile")
            || lower.starts_with("dockerfile.");
        let devcontainer = name == "devcontainer.json" || name == ".devcontainer.json";
        let version_file = VERSION_FILES.iter().find(|(file, _)| *file == name);
        let other = matches!(
            name,
            ".tool-versions" | "go.mod" | "rust-toolchain.toml" | "mise.toml" | ".mise.toml"
        );
        if !(workflow || compose || definition || devcontainer || version_file.is_some() || other)
            || path.starts_with(DIRECTORY)
        {
            continue;
        }
        let Ok(bytes) = repository.blob(&entry.object, FACT_FILE_LIMIT) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        facts.sources.push(path.to_owned());
        let fact = |name: &str, version: Option<&str>, line: usize| Fact {
            name: name.to_owned(),
            version: version.map(str::to_owned),
            path: path.to_owned(),
            line,
        };
        if let Some((_, tool)) = version_file {
            if let Some((index, line)) = text
                .lines()
                .enumerate()
                .find(|(_, line)| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
            {
                facts.tools.push(fact(tool, Some(line.trim()), index + 1));
            }
            continue;
        }
        let mut in_services = false;
        for (index, raw) in text.lines().enumerate() {
            let line = raw.trim();
            let number = index + 1;
            if definition {
                if let Some(rest) = strip_word(line, "FROM") {
                    let image = rest.split_whitespace().find(|word| !word.starts_with("--"));
                    if let Some(image) =
                        image.filter(|image| !image.eq_ignore_ascii_case("scratch"))
                    {
                        facts.images.push(fact(image, None, number));
                    }
                }
                continue;
            }
            if devcontainer {
                if let Some(image) = json_string(line, "image") {
                    facts.images.push(fact(&image, None, number));
                }
                continue;
            }
            match name {
                ".tool-versions" => {
                    let mut words = line.split_whitespace();
                    if let (Some(tool), Some(version)) = (words.next(), words.next())
                        && !tool.starts_with('#')
                    {
                        facts.tools.push(fact(tool, Some(version), number));
                    }
                    continue;
                }
                "go.mod" => {
                    if let Some(version) = strip_word(line, "go") {
                        facts.tools.push(fact("go", Some(version.trim()), number));
                    }
                    continue;
                }
                "rust-toolchain.toml" => {
                    if let Some(version) = toml_string(line, "channel") {
                        facts.tools.push(fact("rust", Some(&version), number));
                    }
                    continue;
                }
                "mise.toml" | ".mise.toml" => {
                    if let Some((tool, version)) = line.split_once('=')
                        && !line.starts_with('[')
                        && !line.starts_with('#')
                    {
                        let version = version.trim().trim_matches('"');
                        facts.tools.push(fact(tool.trim(), Some(version), number));
                    }
                    continue;
                }
                _ => {}
            }
            // CI workflows and compose files.
            let indent = raw.len() - raw.trim_start().len();
            if line.starts_with("services:") {
                in_services = true;
                continue;
            }
            if in_services && indent == 0 && !line.is_empty() {
                in_services = false;
            }
            if let Some(image) = yaml_value(line, "image") {
                let target = if compose || in_services {
                    &mut facts.services
                } else {
                    &mut facts.images
                };
                target.push(fact(&image, None, number));
            } else if let Some(image) = yaml_value(line, "container")
                && !image.is_empty()
            {
                facts.images.push(fact(&image, None, number));
            } else if let Some((key, value)) = line.trim_start_matches("- ").split_once(':') {
                // `node-version: 20` and the like, under a setup step.
                let key = key.trim();
                if let Some(tool) = key.strip_suffix("-version")
                    && !tool.is_empty()
                    && tool.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                {
                    let version = value.trim().trim_matches(['"', '\'']);
                    if !version.is_empty() && !version.starts_with("${{") {
                        facts.tools.push(fact(tool, Some(version), number));
                    }
                }
            }
        }
    }
    Ok(facts)
}

fn strip_word<'a>(line: &'a str, word: &str) -> Option<&'a str> {
    let rest = line.get(word.len()..)?;
    (line[..word.len()].eq_ignore_ascii_case(word) && rest.starts_with([' ', '\t']))
        .then_some(rest.trim())
}

/// `key: value` on one YAML line, unquoted; an empty value is none.
fn yaml_value(line: &str, key: &str) -> Option<String> {
    let line = line.trim_start().trim_start_matches("- ");
    let rest = line.strip_prefix(key)?.strip_prefix(':')?;
    let value = rest.split(" #").next()?.trim().trim_matches(['"', '\'']);
    (!value.is_empty() && !value.starts_with('{') && !value.starts_with('['))
        .then(|| value.to_owned())
}

fn json_string(line: &str, key: &str) -> Option<String> {
    let rest = line
        .strip_prefix(&format!("\"{key}\""))?
        .trim_start()
        .strip_prefix(':')?;
    let value = rest.trim().trim_end_matches(',').trim();
    value
        .strip_prefix('"')?
        .strip_suffix('"')
        .map(str::to_owned)
}

fn toml_string(line: &str, key: &str) -> Option<String> {
    let (name, value) = line.split_once('=')?;
    (name.trim() == key).then(|| value.trim().trim_matches('"').to_owned())
}

#[cfg(test)]
mod fact_tests {
    use super::*;

    #[test]
    fn lines_are_read_by_their_shape() {
        assert_eq!(
            yaml_value("  image: postgres:17 # db", "image").as_deref(),
            Some("postgres:17")
        );
        assert_eq!(
            yaml_value("- image: 'node:20'", "image").as_deref(),
            Some("node:20")
        );
        assert!(yaml_value("image:", "image").is_none());
        assert_eq!(
            strip_word("FROM --platform=x node:20 AS build", "FROM"),
            Some("--platform=x node:20 AS build")
        );
        assert!(strip_word("FROMAGE", "FROM").is_none());
        assert_eq!(
            json_string(r#""image": "mcr.io/x:1","#, "image").as_deref(),
            Some("mcr.io/x:1")
        );
        assert_eq!(
            toml_string("channel = \"1.80\"", "channel").as_deref(),
            Some("1.80")
        );
    }
}
