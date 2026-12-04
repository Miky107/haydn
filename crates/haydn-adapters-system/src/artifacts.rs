//! Artifact payloads as private files beside the run store, one per digest.

use std::fs::{self, DirBuilder, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;

use haydn_core::Result;
use haydn_core::artifacts::validate_digest;
use haydn_core::coordinator::ports::ArtifactStore;

/// Holds payloads in `<store>.artifacts/sha256/<first two hex digits>/<hex>`.
pub struct FsArtifactStore {
    root: PathBuf,
}

impl FsArtifactStore {
    pub fn beside(store: &Path) -> Result<Self> {
        let name = store
            .file_name()
            .ok_or("store path requires a file name")?
            .to_string_lossy();
        Ok(Self {
            root: store.with_file_name(format!("{name}.artifacts")),
        })
    }

    /// Where the payload for `digest` is or would be, so a native command can read it.
    pub fn file_of(&self, digest: &str) -> Result<PathBuf> {
        Ok(self.path(digest)?.1)
    }

    fn path(&self, digest: &str) -> Result<(PathBuf, PathBuf)> {
        validate_digest(digest)?;
        let hex = &digest["sha256:".len()..];
        let directory = self.root.join("sha256").join(&hex[..2]);
        let file = directory.join(hex);
        Ok((directory, file))
    }
}

impl ArtifactStore for FsArtifactStore {
    fn put(&self, digest: &str, bytes: &[u8]) -> Result<()> {
        let (directory, file) = self.path(digest)?;
        if fs::symlink_metadata(&file).is_ok_and(|metadata| metadata.is_file()) {
            return Ok(());
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)?;
        if fs::metadata(&self.root)?.permissions().mode() & 0o077 != 0 {
            return Err("artifact store requires a private directory".into());
        }
        let mut staged = NamedTempFile::new_in(&directory)?;
        staged.write_all(bytes)?;
        staged.as_file().sync_all()?;
        staged.persist(&file)?;
        Ok(())
    }

    fn get(&self, digest: &str, limit: usize) -> Result<Option<Vec<u8>>> {
        let (_, path) = self.path(digest)?;
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
            Ok(metadata) if !metadata.is_file() => return Ok(None),
            Ok(_) => {}
        }
        let mut bytes = Vec::new();
        File::open(&path)?
            .take(u64::try_from(limit)? + 1)
            .read_to_end(&mut bytes)?;
        Ok(Some(bytes))
    }

    fn remove(&self, digest: &str) -> Result<()> {
        let (_, path) = self.path(digest)?;
        match fs::remove_file(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            outcome => Ok(outcome?),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use haydn_core::artifacts::digest;

    #[test]
    fn payloads_are_private_files_addressed_by_digest() -> Result<()> {
        let directory = tempfile::tempdir()?;
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))?;
        let store = FsArtifactStore::beside(&directory.path().join("runs.sqlite3"))?;
        let bytes = b"retained";
        let digest = digest(bytes);
        assert_eq!(store.get(&digest, 64)?, None);
        store.put(&digest, bytes)?;
        store.put(&digest, bytes)?;
        assert_eq!(store.get(&digest, 64)?.as_deref(), Some(&bytes[..]));
        assert_eq!(store.get(&digest, 2)?.map(|read| read.len()), Some(3));
        let (_, file) = store.path(&digest)?;
        assert!(file.starts_with(directory.path().join("runs.sqlite3.artifacts/sha256")));
        assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o077, 0);
        assert!(store.get("sha256:../../escape", 64).is_err());
        store.remove(&digest)?;
        store.remove(&digest)?;
        assert_eq!(store.get(&digest, 64)?, None);
        Ok(())
    }
}
