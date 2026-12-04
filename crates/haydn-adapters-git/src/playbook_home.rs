//! Where a project's playbooks live in Haydn's home (ADR 0084).
//!
//! This is the one bridge to `task/haydn-home` (ADR 0071). Until the home
//! lands, it names the two directories by the layout that ADR fixes: the
//! operator's playbooks in `$XDG_DATA_HOME/haydn/playbooks/` and the
//! project's in `$XDG_DATA_HOME/haydn/repos/<name>-<key>/playbooks/`. When
//! the home lands, the body becomes `self.home()?.directory.join("playbooks")`
//! and the operator's directory moves under `operator/`.

use std::fs;
use std::path::{Path, PathBuf};

use haydn_core::Result;

use super::{Repository, git, git_unless};

/// The directories a playbook may be read from, and written to by
/// `playbook propose`, in Haydn's home. Naming them creates nothing.
#[derive(Debug, Clone)]
pub struct PlaybookHomes {
    pub operator: PathBuf,
    pub project: PathBuf,
}

fn data_dir() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_DATA_HOME").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => haydn_adapters_system::config::home()
            .ok_or("HOME is unavailable")?
            .join(".local")
            .join("share"),
    };
    if !base.is_absolute() {
        return Err("data directory must be absolute".into());
    }
    Ok(base.join("haydn"))
}

/// The repository's directory name, safe in a path; a linked worktree names
/// the project as its main checkout does.
fn project_name(common: &Path) -> String {
    let named = match common.file_name().and_then(|name| name.to_str()) {
        Some(".git") | None => common.parent().and_then(Path::file_name),
        Some(_) => common.file_name(),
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

impl Repository {
    /// The operator's and this project's playbook directories.
    pub fn playbook_homes(&self) -> Result<PlaybookHomes> {
        let data = data_dir()?;
        let common = git(&self.root, &["rev-parse", "--git-common-dir"], 64 * 1024)?;
        let common = String::from_utf8(common)?;
        let common = fs::canonicalize(self.root.join(common.trim_end_matches('\n')))?;
        let shallow = git(&self.root, &["rev-parse", "--is-shallow-repository"], 64)?;
        let complete = String::from_utf8(shallow)?.trim() == "false";
        let roots = git_unless(
            &self.root,
            &["rev-list", "--max-parents=0", "HEAD"],
            1024 * 1024,
            Some(128),
        )?
        .map(String::from_utf8)
        .transpose()?
        .unwrap_or_default();
        // The smallest root commit identifies the project in every clone;
        // without a complete history the common Git directory does.
        let key = roots
            .lines()
            .min()
            .filter(|_| complete)
            .map(str::to_ascii_lowercase)
            .unwrap_or_else(|| {
                let digest =
                    haydn_core::generated::sha256_hex(common.as_os_str().as_encoded_bytes());
                format!("dir-{}", &digest[..16])
            });
        Ok(PlaybookHomes {
            operator: data.join("playbooks"),
            project: data
                .join("repos")
                .join(format!("{}-{key}", project_name(&common)))
                .join("playbooks"),
        })
    }
}
