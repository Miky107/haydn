//! Snapshot staging adapter: temporary directories beside the run store.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use crate::Result;
use crate::coordinator::ports::{Snapshot, SnapshotStager};

/// Allocates snapshot directories in the directory that holds the run store,
/// so they share its filesystem and permissions.
pub struct TempDirStager {
    parent: PathBuf,
}

impl TempDirStager {
    pub fn beside(store: &Path) -> Result<Self> {
        let parent = store
            .parent()
            .ok_or("store path requires a containing directory")?;
        Ok(Self {
            parent: parent.to_owned(),
        })
    }
}

impl SnapshotStager for TempDirStager {
    fn allocate(&self) -> Result<Box<dyn Snapshot>> {
        let directory = TempDir::new_in(&self.parent)?;
        let path = fs::canonicalize(directory.path())?;
        Ok(Box::new(StagedSnapshot { directory, path }))
    }

    fn discard(&self, snapshot: &Path) {
        let _ = fs::remove_dir_all(snapshot);
    }
}

/// Removed on drop unless retained after the execution that uses it is recorded.
struct StagedSnapshot {
    directory: TempDir,
    path: PathBuf,
}

impl Snapshot for StagedSnapshot {
    fn path(&self) -> &Path {
        &self.path
    }

    fn retain(mut self: Box<Self>) {
        self.directory.disable_cleanup(true);
    }
}
