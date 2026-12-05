//! The working-tree view: live files identified by `git hash-object`, so clean filters,
//! line-ending conversion and the core file-mode and symlink settings give Git's
//! identities.

use haydn_adapters_system::pathfs;
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{
    INDEX_LISTING, NulRecords, TREE_LIMIT, blob_identity, hex_name, index_records, run, unresolved,
};
use haydn_core::{
    Result,
    repository::{
        EntryKind, Listing, TreeEntry,
        UnresolvedReason::{self, *},
        validate_path,
    },
};

const HASH_DEADLINE: Duration = Duration::from_secs(120);

/// The live repository settings that decide how Git would stage a file.
struct Settings {
    root: PathBuf,
    environment: Vec<(&'static str, OsString)>,
    sha256: bool,
    file_mode: bool,
    symlinks: bool,
}

/// A regular file waiting for Git's identity, with its metadata before hashing.
struct Pending {
    path: String,
    kind: EntryKind,
    file: PathBuf,
    before: fs::Metadata,
}

pub(super) fn working(root: &Path, included: &[String]) -> Result<Listing> {
    let settings = Settings::read(root)?;
    let output = settings.git(&INDEX_LISTING, None, 16 * 1024 * 1024)?;
    let mut listing = Listing::default();
    let mut pending = Vec::new();
    let mut tracked = BTreeSet::new();
    for record in index_records(&output)? {
        let path = match String::from_utf8(record.name) {
            Ok(path) => path,
            Err(error) => {
                unresolved(&mut listing, hex_name(error.as_bytes()), NameNotUtf8);
                continue;
            }
        };
        validate_path(&path)?;
        tracked.insert(path.clone());
        let reason = match (record.stage, record.tag, record.mode.as_str()) {
            (stage, _, _) if stage != b'0' => Unmerged,
            (_, b'S' | b's', _) => SkipWorktree,
            (_, _, "160000") => NestedCheckout,
            (_, _, mode) => {
                let staged = super::entry_kind(mode);
                match settings.probe(&path, Some(staged), &mut listing, &mut pending) {
                    None | Some(Missing) => continue,
                    Some(reason) => reason,
                }
            }
        };
        unresolved(&mut listing, path, reason);
    }

    let mut untracked = BTreeSet::new();
    for path in included {
        validate_path(path)?;
        if tracked.contains(path) {
            continue;
        }
        match locate(root, path) {
            Located::Found(_, metadata) if metadata.is_dir() => {
                settings.expand(path, &mut untracked, &mut listing)?;
            }
            _ => {
                untracked.insert(path.clone());
            }
        }
        if untracked.len() > TREE_LIMIT {
            return Err("included paths exceed the entry limit".into());
        }
    }
    for path in untracked.difference(&tracked) {
        if let Some(reason) = settings.probe(path, None, &mut listing, &mut pending) {
            unresolved(&mut listing, path.clone(), reason);
        }
    }

    settings.identify(pending, &mut listing)?;
    listing.entries.sort_by(|a, b| a.path.cmp(&b.path));
    listing.unresolved.sort_by(|a, b| a.path.cmp(&b.path));
    listing.unresolved.dedup_by(|a, b| a.path == b.path);
    Ok(listing)
}

impl Settings {
    fn read(root: &Path) -> Result<Self> {
        // Global configuration names filters and line-ending settings, so the view reads
        // it as Git would; every other Git call stays independent of the user's config.
        let environment = ["HOME", "XDG_CONFIG_HOME"]
            .into_iter()
            .filter_map(|name| Some((name, std::env::var_os(name)?)))
            .chain([("GIT_LITERAL_PATHSPECS", OsString::from("1"))])
            .collect();
        let mut settings = Self {
            root: root.to_path_buf(),
            environment,
            sha256: false,
            file_mode: true,
            symlinks: true,
        };
        settings.sha256 = match settings
            .git(&["rev-parse", "--show-object-format"], None, 64)?
            .trim_ascii()
        {
            b"sha1" => false,
            b"sha256" => true,
            _ => return Err("unsupported Git object format".into()),
        };
        settings.file_mode = settings.flag("core.fileMode")?;
        settings.symlinks = settings.flag("core.symlinks")?;
        Ok(settings)
    }

    fn git(&self, args: &[&str], input: Option<Vec<u8>>, limit: usize) -> Result<Vec<u8>> {
        let environment: Vec<(&str, &OsStr)> = self
            .environment
            .iter()
            .map(|(name, value)| (*name, value.as_os_str()))
            .collect();
        let deadline = if input.is_some() {
            HASH_DEADLINE
        } else {
            super::DEADLINE
        };
        Ok(run(&self.root, args, &environment, input, limit, None, deadline)?.unwrap_or_default())
    }

    fn flag(&self, key: &str) -> Result<bool> {
        let args = ["config", "--type=bool", "--default=true", "--get", key];
        match self.git(&args, None, 64)?.trim_ascii() {
            b"true" => Ok(true),
            b"false" => Ok(false),
            _ => Err(format!("unreadable Git setting {key}").into()),
        }
    }

    /// Add the untracked files under `directory`, honouring ignore rules unless the
    /// directory itself is ignored, in which case naming it overrides them.
    fn expand(
        &self,
        directory: &str,
        untracked: &mut BTreeSet<String>,
        listing: &mut Listing,
    ) -> Result<()> {
        let marker = format!("{directory}/");
        let ignored = self.git(
            &[
                "ls-files",
                "-z",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
                "--",
                directory,
            ],
            None,
            16 * 1024 * 1024,
        )?;
        let ignored = ignored
            .split_terminator_bytes()
            .any(|name| name == marker.as_bytes());
        let mut args = vec!["ls-files", "-z", "--others"];
        if !ignored {
            args.push("--exclude-standard");
        }
        args.extend(["--", directory]);
        for name in self
            .git(&args, None, 64 * 1024 * 1024)?
            .split_terminator_bytes()
        {
            let Ok(name) = std::str::from_utf8(name) else {
                unresolved(listing, hex_name(name), NameNotUtf8);
                continue;
            };
            match name.strip_suffix('/') {
                Some(nested) => unresolved(listing, nested.to_owned(), NestedCheckout),
                None => {
                    validate_path(name)?;
                    untracked.insert(name.to_owned());
                }
            }
            if untracked.len() > TREE_LIMIT {
                return Err("included paths exceed the entry limit".into());
            }
        }
        Ok(())
    }

    /// Record a link's identity now and queue a regular file for Git; `None` means the
    /// path was recorded or queued, `Some(Missing)` that nothing is there.
    fn probe(
        &self,
        path: &str,
        staged: Option<EntryKind>,
        listing: &mut Listing,
        pending: &mut Vec<Pending>,
    ) -> Option<UnresolvedReason> {
        let (file, before) = match locate(&self.root, path) {
            Located::Absent => return Some(Missing),
            Located::Unresolved(reason) => return Some(reason),
            Located::Found(file, metadata) => (file, metadata),
        };
        if before.file_type().is_symlink() {
            let Ok(target) = pathfs::read_link(&file) else {
                return Some(Unreadable);
            };
            let target = target.into_os_string().into_vec();
            let length = target.len() as u64;
            let object = blob_identity(&mut target.as_slice(), length, self.sha256).ok();
            let Some(object) = object.filter(|_| unchanged(&file, &before)) else {
                return Some(ChangedDuringInspection);
            };
            listing.entries.push(TreeEntry {
                path: path.to_owned(),
                kind: EntryKind::Symlink,
                object,
            });
            return None;
        }
        if !before.is_file() {
            return Some(NotAFile);
        }
        let live = if before.mode() & 0o100 != 0 {
            EntryKind::Executable
        } else {
            EntryKind::File
        };
        // As Git's `ce_mode_from_stat`: without trusted links a regular file keeps a
        // staged link's mode, and without a trusted executable bit it keeps the staged
        // mode or is a plain file.
        let kind = match staged {
            Some(EntryKind::Symlink) if !self.symlinks => EntryKind::Symlink,
            Some(kind @ (EntryKind::File | EntryKind::Executable)) if !self.file_mode => kind,
            None if !self.file_mode => EntryKind::File,
            _ => live,
        };
        pending.push(Pending {
            path: path.to_owned(),
            kind,
            file,
            before,
        });
        None
    }

    /// Hash the queued files as Git would stage them, each at its own path so attributes
    /// apply, and keep only those unchanged while hashed.
    fn identify(&self, pending: Vec<Pending>, listing: &mut Listing) -> Result<()> {
        if pending.is_empty() {
            return Ok(());
        }
        let mut input = Vec::new();
        for item in &pending {
            // `--stdin-paths` unquotes a line that starts with a quote.
            if item.path.starts_with('"') {
                let escaped = item.path.replace('\\', "\\\\").replace('"', "\\\"");
                input.extend_from_slice(format!("\"{escaped}\"").as_bytes());
            } else {
                input.extend_from_slice(item.path.as_bytes());
            }
            input.push(b'\n');
        }
        let width = if self.sha256 { 65 } else { 41 };
        let output = self.git(
            &["hash-object", "--stdin-paths"],
            Some(input),
            width * pending.len(),
        )?;
        let objects: Vec<_> = std::str::from_utf8(&output)?.lines().collect();
        if objects.len() != pending.len() {
            return Err("Git hashed a different number of paths".into());
        }
        for (item, object) in pending.into_iter().zip(objects) {
            super::validate_object(object)?;
            if unchanged(&item.file, &item.before) {
                listing.entries.push(TreeEntry {
                    path: item.path,
                    kind: item.kind,
                    object: object.to_owned(),
                });
            } else {
                unresolved(listing, item.path, ChangedDuringInspection);
            }
        }
        Ok(())
    }
}

enum Located {
    Absent,
    Found(PathBuf, fs::Metadata),
    Unresolved(UnresolvedReason),
}

/// Find `path` under `root` without following a link in any parent directory.
fn locate(root: &Path, path: &str) -> Located {
    let mut current = root.to_path_buf();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        current.push(part);
        let metadata = match pathfs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                return Located::Absent;
            }
            Err(_) => return Located::Unresolved(Unreadable),
        };
        if parts.peek().is_none() {
            return Located::Found(current, metadata);
        }
        if metadata.file_type().is_symlink() {
            return Located::Unresolved(TraversesLink);
        }
        if !metadata.is_dir() {
            return Located::Absent;
        }
    }
    Located::Absent
}

fn unchanged(path: &Path, before: &fs::Metadata) -> bool {
    pathfs::symlink_metadata(path).is_ok_and(|after| {
        after.ino() == before.ino()
            && after.len() == before.len()
            && after.mtime() == before.mtime()
            && after.mtime_nsec() == before.mtime_nsec()
            && after.ctime() == before.ctime()
            && after.ctime_nsec() == before.ctime_nsec()
    })
}
