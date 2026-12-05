//! Placing a tree's entries on disk, and refusing the trees a file system
//! cannot hold.
//!
//! Git keeps names as bytes, so one tree can hold `ETH Zürich.svg` twice,
//! spelled with a composed and with a decomposed `ü`, or `README.md` and
//! `Readme.md`. APFS and the default macOS and Windows file systems keep one
//! of each pair, and the second write fails with "File exists" and no name.
//! No table of folding rules is consulted here: the file system answers. Each
//! entry placed is remembered by the identity (device and inode) the file
//! system gave it, so an entry that lands on something already placed is
//! recognized by what it landed on, whatever the rule that made them one.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

use haydn_adapters_system::pathfs;
use haydn_core::Result;

/// A name in backquotes, with its non-ASCII characters spelled out, so two
/// names that read the same can be told apart.
fn shown(name: &str) -> String {
    if name.is_ascii() {
        return format!("`{name}`");
    }
    let spelled: String = name
        .chars()
        .map(|c| {
            if c.is_ascii() {
                c.to_string()
            } else {
                c.escape_unicode().to_string()
            }
        })
        .collect();
    format!("`{name}` ({spelled})")
}

#[derive(Default)]
pub struct Placed {
    /// Identity -> (the name it was placed under, the entry that placed it).
    by_identity: HashMap<(u64, u64), (String, String)>,
}

impl Placed {
    fn note(&mut self, path: &Path, name: &str, entry: &str) -> Result<()> {
        let metadata = pathfs::symlink_metadata(path)?;
        self.by_identity.insert(
            (metadata.dev(), metadata.ino()),
            (name.to_owned(), entry.to_owned()),
        );
        Ok(())
    }

    /// The refusal for `name`, which `path` says already exists: what was
    /// placed there, if this snapshot placed it.
    fn collision(&self, path: &Path, name: &str, entry: &str) -> Box<dyn std::error::Error> {
        let identity = pathfs::symlink_metadata(path)
            .ok()
            .map(|metadata| (metadata.dev(), metadata.ino()));
        let Some((earlier, owner)) = identity.and_then(|id| self.by_identity.get(&id)) else {
            return format!(
                "cannot place {} in the snapshot: {} already exists at {}",
                shown(entry),
                shown(name),
                path.display()
            )
            .into();
        };
        let reason = if earlier.to_lowercase() == name.to_lowercase() {
            "letter case"
        } else {
            "Unicode normalization"
        };
        format!(
            "cannot place {} in the snapshot: {} is the same file or directory on this file system as {}, placed for {}; \
             the two names differ only in {reason}, so the tree cannot be checked out here, and a verifier cannot run on it",
            shown(entry),
            shown(name),
            shown(earlier),
            shown(owner),
        )
        .into()
    }

    /// Every directory above `entry`, created once; a directory that exists
    /// under another spelling is a collision.
    pub fn directories(&mut self, target: &Path, entry: &str) -> Result<()> {
        let mut name = String::new();
        let mut path = target.to_path_buf();
        let parent = Path::new(entry).parent().unwrap_or(Path::new(""));
        for component in parent.components() {
            let Component::Normal(part) = component else {
                return Err(format!("snapshot path `{entry}` is not relative").into());
            };
            path.push(part);
            if !name.is_empty() {
                name.push('/');
            }
            name.push_str(&part.to_string_lossy());
            match pathfs::create_dir(&path) {
                Ok(()) => self.note(&path, &name, entry)?,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    let same = pathfs::symlink_metadata(&path).ok().is_some_and(|found| {
                        self.by_identity
                            .get(&(found.dev(), found.ino()))
                            .is_some_and(|(placed, _)| *placed == name)
                    });
                    if !same {
                        return Err(self.collision(&path, &name, entry));
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    /// Create the file at `entry` with `mode` and `data`.
    pub fn file(&mut self, target: &Path, entry: &str, mode: u32, data: &[u8]) -> Result<()> {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let path = target.join(entry);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true).mode(mode);
        match pathfs::open_with(&options, &path) {
            Ok(mut file) => {
                file.write_all(data)
                    .map_err(|error| pathfs::named(&path, error))?;
                self.note(&path, entry, entry)
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                Err(self.collision(&path, entry, entry))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Create the link at `entry` to `destination`.
    pub fn link(
        &mut self,
        target: &Path,
        entry: &str,
        destination: &std::ffi::OsStr,
    ) -> Result<()> {
        let path = target.join(entry);
        match pathfs::symlink(destination, &path) {
            Ok(()) => self.note(&path, entry, entry),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                Err(self.collision(&path, entry, entry))
            }
            Err(error) => Err(error.into()),
        }
    }
}
