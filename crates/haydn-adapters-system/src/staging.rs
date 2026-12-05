//! Snapshot staging adapter: temporary directories beside the run store.

use crate::pathfs;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use tempfile::TempDir;

use haydn_core::Result;
use haydn_core::coordinator::ports::{Snapshot, SnapshotStager};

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
        let path = pathfs::canonicalize(directory.path())?;
        Ok(Box::new(StagedSnapshot {
            directory,
            path,
            input: None,
        }))
    }

    fn discard(&self, snapshot: &Path) {
        let _ = pathfs::remove_file(input_beside(snapshot));
        let _ = pathfs::remove_dir_all(snapshot);
    }
}

fn input_beside(snapshot: &Path) -> PathBuf {
    let mut path = snapshot.as_os_str().to_owned();
    path.push(".input");
    PathBuf::from(path)
}

/// Removed on drop unless retained after the execution that uses it is recorded.
struct StagedSnapshot {
    directory: TempDir,
    path: PathBuf,
    input: Option<PathBuf>,
}

impl Snapshot for StagedSnapshot {
    fn path(&self) -> &Path {
        &self.path
    }

    fn stage_input(&mut self, bytes: &[u8]) -> Result<PathBuf> {
        let path = input_beside(&self.path);
        let mut file = pathfs::open_with(
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644),
            &path,
        )?;
        self.input = Some(path.clone());
        // The runner reads it as an unprivileged user, whatever the umask.
        file.set_permissions(fs::Permissions::from_mode(0o644))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(path)
    }

    fn retain(mut self: Box<Self>) {
        self.directory.disable_cleanup(true);
        self.input = None;
    }
}

impl Drop for StagedSnapshot {
    fn drop(&mut self) {
        if let Some(input) = &self.input {
            let _ = pathfs::remove_file(input);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_staged_input_lives_beside_the_tree_and_goes_with_it() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let stager = TempDirStager::beside(&parent.path().join("runs.sqlite"))?;
        let mut dropped = stager.allocate()?;
        let input = dropped.stage_input(b"seed")?;
        assert!(dropped.stage_input(b"again").is_err());
        drop(dropped);
        assert!(!input.exists());

        let mut kept = stager.allocate()?;
        let tree = kept.path().to_owned();
        let input = kept.stage_input(b"seed")?;
        kept.retain();
        assert_eq!(fs::read(&input)?, b"seed");
        assert_eq!(fs::metadata(&input)?.permissions().mode() & 0o777, 0o644);
        stager.discard(&tree);
        assert!(!input.exists() && !tree.exists());
        Ok(())
    }
}
