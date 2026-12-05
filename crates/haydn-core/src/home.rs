//! Haydn's home: where a project's policy, environment and notes live
//! instead of its repository (ADR 0071).
//!
//! The rules are here and the effects are in the adapters: the layout of the
//! home, the project key, and where each home file appears in the snapshot a
//! run is pinned to. A snapshot is the project's tree with the home's files
//! placed where the policy reader, the environment builder and the scope
//! rules already look for them, so a candidate edit to a home file is a
//! policy proposal exactly as an edit to `.haydn.toml` was.

use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The policy of a project, what `.haydn.toml` held.
pub const POLICY_FILE: &str = "policy.toml";
/// The notes of a project, private and shared alike.
pub const NOTES_FILE: &str = "notes.toml";
/// The glossary of a project: terms and the aliases to avoid (ADR 0100).
pub const GLOSSARY_FILE: &str = "glossary.toml";
/// The ratchet of a project, owned by `ratchet`.
pub const RATCHET_FILE: &str = "ratchet.toml";
/// The user's approvals of gate changes (ADR 0093); state, not policy.
pub const GATE_APPROVALS_FILE: &str = "gate-approvals.toml";
/// What Haydn knows about the project on this device; never shared.
pub const PROJECT_FILE: &str = "project.toml";
/// Nested policies: `scopes/DIR/policy.toml` governs `DIR`.
pub const SCOPES: &str = "scopes";

/// Files of the home that are never part of a pinned snapshot: they change
/// without the policy changing, and pinning them would invalidate every
/// receipt each time a note is written.
pub const STATE_FILES: &[&str] = &[
    NOTES_FILE,
    GLOSSARY_FILE,
    RATCHET_FILE,
    PROJECT_FILE,
    GATE_APPROVALS_FILE,
    ".gitignore",
    "home",
];

/// The home directory that holds a lever's own files, one directory per lever.
pub const LEVERS: &str = "levers";

/// The snapshot's pin: a file naming the home commit its files came from, or
/// `none`. It is how a tree says which policy it carries.
pub const MARKER: &str = ".haydn/home";

/// Where a snapshot keeps the files that used to live in the repository.
const SNAPSHOT_DIRECTORY: &str = ".haydn";
const SNAPSHOT_POLICY: &str = ".haydn.toml";

/// Whether `path` is one Haydn used to read from a repository. A snapshot
/// never takes these from the project; the home supplies them.
pub fn is_legacy(path: &str) -> bool {
    path == SNAPSHOT_POLICY
        || path.ends_with("/.haydn.toml")
        || path == SNAPSHOT_DIRECTORY
        || path.starts_with(".haydn/")
}

/// The path a home file takes in a snapshot, or `None` for a file the
/// snapshot does not carry.
pub fn placement(home_path: &str) -> Option<String> {
    if home_path.is_empty()
        || home_path.starts_with(".git/")
        || home_path == ".git"
        || STATE_FILES.contains(&home_path)
    {
        return None;
    }
    if home_path == POLICY_FILE {
        return Some(SNAPSHOT_POLICY.to_owned());
    }
    if let Some(rest) = home_path.strip_prefix("scopes/") {
        let directory = rest.strip_suffix("/policy.toml")?;
        return (!directory.is_empty()).then(|| format!("{directory}/{SNAPSHOT_POLICY}"));
    }
    Some(format!("{SNAPSHOT_DIRECTORY}/{home_path}"))
}

/// Whether `path` is a policy file of a project's home: `repos/KEY/policy.toml`
/// or a nested `repos/KEY/scopes/DIR/policy.toml` under a `haydn` data
/// directory. It reads the path alone; the data directory is the operator's.
pub fn is_policy_path(path: &std::path::Path) -> bool {
    let parts: Vec<_> = path
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    parts.windows(2).enumerate().any(|(at, pair)| {
        if pair[0] != "haydn" || pair[1] != "repos" {
            return false;
        }
        // Past the project's directory.
        let rest = parts.get(at + 3..).unwrap_or_default();
        rest == [POLICY_FILE]
            || (rest.len() >= 3
                && rest[0] == SCOPES
                && rest.last().is_some_and(|name| name == POLICY_FILE))
    })
}

/// What becomes of one legacy repository file when it moves to the home.
#[derive(Debug, PartialEq, Eq)]
pub enum Moved {
    /// The file is copied to this home path.
    File(String),
    /// The file holds shared notes, which merge into the home's notes.
    Notes,
    /// The home has no place for the file; the reason says why.
    Refused(&'static str),
}

/// The digest a file is named by when a user is asked to approve it.
pub fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("sha256:{:x}", Sha256::digest(bytes))
}

/// What importing one policy file does, for the one who approves it.
pub fn policy_changes(target: &str, bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let Ok(table) = text.parse::<toml::Table>() else {
        return "adds a file the gates run or read".to_owned();
    };
    let verifiers: Vec<&str> = table
        .get("verifications")
        .and_then(toml::Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|item| item.get("id").and_then(toml::Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let delivery = table.get("delivery").and_then(toml::Value::as_table);
    let mut parts = vec![format!("adds {target}")];
    if !verifiers.is_empty() {
        parts.push(format!("declares the checks {}", verifiers.join(", ")));
    }
    if let Some(delivery) = delivery {
        if let Some(target_ref) = delivery.get("target_ref").and_then(toml::Value::as_str) {
            parts.push(format!("delivers to {target_ref}"));
        }
        if let Some(required) = delivery
            .get("required_verifiers")
            .and_then(toml::Value::as_array)
        {
            let names: Vec<&str> = required.iter().filter_map(toml::Value::as_str).collect();
            parts.push(format!("requires {}", names.join(", ")));
        }
    }
    parts.join("; ")
}

/// Where a legacy repository file goes in the home.
pub fn moved(legacy: &str) -> Moved {
    if legacy == SNAPSHOT_POLICY {
        return Moved::File(POLICY_FILE.to_owned());
    }
    if let Some(directory) = legacy.strip_suffix("/.haydn.toml") {
        return Moved::File(format!("{SCOPES}/{directory}/{POLICY_FILE}"));
    }
    match legacy.strip_prefix(".haydn/") {
        Some("notes.toml") => Moved::Notes,
        Some(name) if placement(name).is_none() => {
            Moved::Refused("the home keeps a file of that name for itself")
        }
        Some(POLICY_FILE) => Moved::Refused("the home reads policy.toml as the project's policy"),
        Some(name) if name.starts_with("scopes/") => {
            Moved::Refused("the home reads scopes/ as nested policies")
        }
        Some(name) => Moved::File(name.to_owned()),
        None => Moved::Refused("not a Haydn file"),
    }
}

/// How the project key was derived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KeySource {
    /// The repository's root commit: the same in every clone, on every device.
    RootCommit,
    /// The common Git directory, for a repository with no commits or whose
    /// history is shallow. It differs between clones.
    GitDirectory,
}

/// The identity of a project, the same for every clone of its repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct ProjectKey {
    pub key: String,
    pub source: KeySource,
}

impl ProjectKey {
    /// The key of a repository whose parentless commits are `roots`: the
    /// smallest hash among them. Without a complete history it is a digest
    /// of the canonical common Git directory.
    pub fn derive(roots: &[String], complete_history: bool, common_dir: &Path) -> Self {
        match roots.iter().min().filter(|_| complete_history) {
            Some(root) => Self {
                key: root.to_ascii_lowercase(),
                source: KeySource::RootCommit,
            },
            None => Self {
                key: format!("dir-{}", directory_digest(common_dir)),
                source: KeySource::GitDirectory,
            },
        }
    }

    /// The home's directory name: the repository's own name, for people, and
    /// the key.
    pub fn directory(&self, name: &str) -> String {
        format!("{name}-{}", self.key)
    }
}

/// Sixteen hex digits of the digest of a canonical directory path.
pub fn directory_digest(path: &Path) -> String {
    let digest = Sha256::digest(path.as_os_str().as_encoded_bytes());
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The repository's directory name, safe in a path. A linked worktree shares
/// its common Git directory, so every worktree names the project alike.
pub fn project_name(common_dir: &Path) -> String {
    let named = match common_dir.file_name().and_then(|name| name.to_str()) {
        Some(".git") | None => common_dir.parent().and_then(Path::file_name),
        Some(_) => common_dir.file_name(),
    };
    let name: String = named
        .and_then(|name| name.to_str())
        .unwrap_or("repository")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let name = name.trim_start_matches('.');
    if name.is_empty() {
        "repository".to_owned()
    } else {
        name.to_owned()
    }
}

/// `project.toml`: what Haydn knows of the project on this device. The
/// operator memory uses it to check, on this device, that a lesson names
/// nothing of the repository it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub name: String,
    pub key_source: KeySource,
    /// The last checkout Haydn saw; a path, never shared.
    pub root: String,
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_home_policy_file_is_named_by_its_place_alone() {
        use std::path::Path;
        let policy = |path: &str| is_policy_path(Path::new(path));
        assert!(policy("/h/.local/share/haydn/repos/shop-abc/policy.toml"));
        assert!(policy(
            "/h/.local/share/haydn/repos/shop-abc/scopes/crates/a/policy.toml"
        ));
        assert!(!policy("/h/.local/share/haydn/repos/shop-abc/notes.toml"));
        assert!(!policy(
            "/h/.local/share/haydn/repos/shop-abc/levers/g/policy.toml"
        ));
        assert!(!policy("/h/.local/share/haydn/operator/policy.toml"));
        assert!(!policy("/work/shop/policy.toml"));
        assert!(!policy("/h/.local/share/haydn/repos/policy.toml"));
    }

    use super::*;

    #[test]
    fn a_snapshot_places_each_home_file_where_its_reader_looks() {
        assert_eq!(placement("policy.toml").as_deref(), Some(".haydn.toml"));
        assert_eq!(
            placement("scopes/web/app/policy.toml").as_deref(),
            Some("web/app/.haydn.toml")
        );
        assert_eq!(
            placement("Containerfile").as_deref(),
            Some(".haydn/Containerfile")
        );
        assert_eq!(
            placement("environment.toml").as_deref(),
            Some(".haydn/environment.toml")
        );
        assert_eq!(
            placement("checks/run.sh").as_deref(),
            Some(".haydn/checks/run.sh")
        );
    }

    #[test]
    fn state_files_and_git_internals_stay_out_of_a_snapshot() {
        for name in ["notes.toml", "ratchet.toml", "project.toml", ".gitignore"] {
            assert_eq!(placement(name), None, "{name}");
        }
        assert_eq!(placement(".git/config"), None);
        assert_eq!(placement("scopes/policy.toml"), None);
        assert_eq!(placement("scopes/x/other.toml"), None);
    }

    #[test]
    fn legacy_paths_are_the_ones_a_repository_used_to_carry() {
        for path in [".haydn.toml", "web/.haydn.toml", ".haydn/Containerfile"] {
            assert!(is_legacy(path), "{path}");
        }
        for path in ["haydn.toml", "docs/.haydn", "src/haydn/mod.rs", ".haydnrc"] {
            assert!(!is_legacy(path), "{path}");
        }
    }

    #[test]
    fn a_legacy_file_moves_to_the_place_that_places_it_back() {
        for legacy in [
            ".haydn.toml",
            "web/.haydn.toml",
            ".haydn/Containerfile",
            ".haydn/environment.toml",
            ".haydn/checks/run.sh",
        ] {
            let Moved::File(home) = moved(legacy) else {
                panic!("{legacy}");
            };
            assert_eq!(placement(&home).as_deref(), Some(legacy), "{legacy}");
        }
        assert_eq!(moved(".haydn/notes.toml"), Moved::Notes);
        assert!(matches!(moved(".haydn/ratchet.toml"), Moved::Refused(_)));
        assert!(matches!(moved(".haydn/policy.toml"), Moved::Refused(_)));
        assert!(matches!(moved(".haydn/scopes/a"), Moved::Refused(_)));
    }

    #[test]
    fn the_key_is_the_smallest_root_commit_and_falls_back_to_the_directory() {
        let roots = ["bbb".to_owned(), "AAA".to_owned()];
        let key = ProjectKey::derive(&roots, true, Path::new("/w/r/.git"));
        assert_eq!(key.key, "aaa");
        assert_eq!(key.source, KeySource::RootCommit);
        assert_eq!(key.directory("r"), "r-aaa");
        let again = ProjectKey::derive(&roots, true, Path::new("/elsewhere/r/.git"));
        assert_eq!(key, again, "every clone has the one key");
        let unborn = ProjectKey::derive(&[], true, Path::new("/w/r/.git"));
        assert_eq!(unborn.source, KeySource::GitDirectory);
        assert!(unborn.key.starts_with("dir-"));
        let shallow = ProjectKey::derive(&roots, false, Path::new("/w/r/.git"));
        assert_eq!(shallow, unborn);
        assert_ne!(
            unborn,
            ProjectKey::derive(&[], true, Path::new("/w/other/.git"))
        );
    }

    #[test]
    fn the_project_name_is_a_safe_directory_name() {
        assert_eq!(project_name(Path::new("/work/rust/.git")), "rust");
        assert_eq!(project_name(Path::new("/srv/rust.git")), "rust.git");
        assert_eq!(project_name(Path::new("/w/my repo/.git")), "my-repo");
        assert_eq!(project_name(Path::new("/.git")), "repository");
    }
}
