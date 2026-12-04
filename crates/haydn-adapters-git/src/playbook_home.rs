//! Where a project's playbooks live in Haydn's home (ADR 0084, ADR 0071):
//! the project's in its home's `playbooks/`, the operator's in the operator's
//! memory directory's `playbooks/`.

use std::path::PathBuf;

use haydn_core::Result;

use super::{Repository, operator};

/// The directories a playbook may be read from, and written to by
/// `playbook propose`, in Haydn's home. Naming them creates nothing.
#[derive(Debug, Clone)]
pub struct PlaybookHomes {
    pub operator: PathBuf,
    pub project: PathBuf,
}

impl Repository {
    /// The operator's and this project's playbook directories.
    pub fn playbook_homes(&self) -> Result<PlaybookHomes> {
        Ok(PlaybookHomes {
            operator: operator::directory()?.join("playbooks"),
            project: self.home()?.directory.join("playbooks"),
        })
    }
}
