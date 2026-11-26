//! Git adapter: tree primitives for the repository port, read through the `git` executable.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sha2::Digest;

use crate::analysis::ports::SnapshotReader;

use crate::{
    Result,
    adapters::process,
    coordinator::ports::Refs,
    repository::{
        Change, EntryKind, Listing, RepositoryProvider, RepositoryView, TreeEntry, Unresolved,
        UnresolvedReason::{self, *},
        text_sources, validate_path,
    },
};

const TREE_LIMIT: usize = 100_000;
const FILE_LIMIT: usize = 16 * 1024 * 1024;
const SNAPSHOT_LIMIT: usize = 128 * 1024 * 1024;

pub struct Repository {
    root: PathBuf,
}

pub struct GitRepositories;

impl Repository {
    pub fn open(path: &Path) -> Result<Self> {
        let path = fs::canonicalize(path)?;
        let root = git(&path, &["rev-parse", "--show-toplevel"], 64 * 1024)?;
        let root = String::from_utf8(root)?;
        Ok(Self {
            root: fs::canonicalize(root.trim_end_matches('\n'))?,
        })
    }
}

impl RepositoryProvider for GitRepositories {
    fn open(&self, path: &Path) -> Result<Box<dyn RepositoryView>> {
        Ok(Box::new(Repository::open(path)?))
    }
}

impl RepositoryView for Repository {
    fn root(&self) -> &Path {
        &self.root
    }

    fn tree(&self, reference: &str) -> Result<String> {
        if reference.is_empty() || reference.len() > 512 || reference.chars().any(char::is_control)
        {
            return Err("invalid Git reference".into());
        }
        let revision = format!("{reference}^{{tree}}");
        let output = git(
            &self.root,
            &["rev-parse", "--verify", "--end-of-options", &revision],
            4096,
        )?;
        let tree = String::from_utf8(output)?.trim().to_owned();
        validate_object(&tree)?;
        Ok(tree)
    }

    fn entries(&self, tree: &str) -> Result<Vec<TreeEntry>> {
        validate_object(tree)?;
        let output = git(
            &self.root,
            &["ls-tree", "-rz", "--full-tree", tree],
            16 * 1024 * 1024,
        )?;
        let mut entries = Vec::new();
        for record in output.split_terminator_bytes() {
            if entries.len() == TREE_LIMIT {
                return Err("snapshot has too many Git entries".into());
            }
            let (meta, path) = std::str::from_utf8(record)?
                .split_once('\t')
                .ok_or("invalid Git tree record")?;
            validate_path(path)?;
            let fields: Vec<_> = meta.split(' ').collect();
            let [mode, kind, object] = fields.as_slice() else {
                return Err("invalid Git tree metadata".into());
            };
            validate_object(object)?;
            let kind = match (*kind, *mode) {
                ("blob", "100644") => EntryKind::File,
                ("blob", "100755") => EntryKind::Executable,
                ("blob", "120000") => EntryKind::Symlink,
                _ => EntryKind::Other,
            };
            entries.push(TreeEntry {
                path: path.to_owned(),
                kind,
                object: (*object).to_owned(),
            });
        }
        Ok(entries)
    }

    fn blob(&self, object: &str, limit: usize) -> Result<Vec<u8>> {
        validate_object(object)?;
        git(&self.root, &["cat-file", "blob", object], limit)
    }

    fn check_ref_name(&self, reference: &str) -> Result<()> {
        git(&self.root, &["check-ref-format", reference], 4096)?;
        Ok(())
    }

    fn changes(&self, base: &str, candidate: &str) -> Result<Vec<Change>> {
        validate_object(base)?;
        validate_object(candidate)?;
        let output = git(
            &self.root,
            &[
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--name-status",
                "-z",
                base,
                candidate,
                "--",
            ],
            8 * 1024 * 1024,
        )?;
        let fields: Vec<_> = output.split_terminator_bytes().collect();
        let (pairs, remainder) = fields.as_chunks::<2>();
        if !remainder.is_empty() {
            return Err("invalid Git change record".into());
        }
        pairs
            .iter()
            .map(|pair| {
                Ok(Change {
                    status: std::str::from_utf8(pair[0])?.to_owned(),
                    path: std::str::from_utf8(pair[1])?.to_owned(),
                })
            })
            .collect()
    }

    fn materialize(&self, tree: &str, target: &Path) -> Result<()> {
        let mut total = 0;
        for entry in self.entries(tree)? {
            if !entry.is_regular() {
                return Err(format!("unsupported snapshot entry {}", entry.path).into());
            }
            let data = self.blob(&entry.object, FILE_LIMIT)?;
            total += data.len();
            if total > SNAPSHOT_LIMIT {
                return Err("snapshot exceeds 128 MiB".into());
            }
            let destination = target.join(&entry.path);
            fs::create_dir_all(destination.parent().ok_or("snapshot path has no parent")?)?;
            let mode = if entry.kind == EntryKind::Executable {
                0o755
            } else {
                0o644
            };
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(mode)
                .open(destination)?
                .write_all(&data)?;
        }
        Ok(())
    }

    fn staged(&self) -> Result<Listing> {
        let output = git(&self.root, &INDEX_LISTING, 16 * 1024 * 1024)?;
        index_listing(&index_records(&output)?)
    }

    fn working(&self, included: &[String]) -> Result<Listing> {
        let format = git(&self.root, &["rev-parse", "--show-object-format"], 64)?;
        let sha256 = match format.trim_ascii() {
            b"sha1" => false,
            b"sha256" => true,
            _ => return Err("unsupported Git object format".into()),
        };
        let output = git(&self.root, &INDEX_LISTING, 16 * 1024 * 1024)?;
        let mut listing = Listing::default();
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
                _ => match inspect(&self.root, &path, sha256) {
                    Inspection::Absent => continue,
                    Inspection::Found(kind, object) => {
                        listing.entries.push(TreeEntry { path, kind, object });
                        continue;
                    }
                    Inspection::Unresolved(reason) => reason,
                },
            };
            unresolved(&mut listing, path, reason);
        }
        for path in included.iter().collect::<BTreeSet<_>>() {
            validate_path(path)?;
            if tracked.contains(path) {
                continue;
            }
            match inspect(&self.root, path, sha256) {
                Inspection::Absent => unresolved(&mut listing, path.clone(), Missing),
                Inspection::Found(kind, object) => listing.entries.push(TreeEntry {
                    path: path.clone(),
                    kind,
                    object,
                }),
                Inspection::Unresolved(reason) => unresolved(&mut listing, path.clone(), reason),
            }
        }
        listing.entries.sort_by(|a, b| a.path.cmp(&b.path));
        listing.unresolved.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(listing)
    }

    fn patched(&self, base: &str, patch: &[u8]) -> Result<Listing> {
        validate_object(base)?;
        let objects = git(
            &self.root,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "objects",
            ],
            4096,
        )?;
        let objects = String::from_utf8(objects)?;
        // A scratch index and object directory take every write; the repository's own
        // objects are only read, as alternates.
        let scratch = tempfile::tempdir()?;
        let index = scratch.path().join("index");
        let written = scratch.path().join("objects");
        fs::create_dir(&written)?;
        let environment = [
            ("GIT_INDEX_FILE", index.as_os_str()),
            ("GIT_OBJECT_DIRECTORY", written.as_os_str()),
            (
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                OsStr::new(objects.trim_end_matches('\n')),
            ),
        ];
        git_with(&self.root, &["read-tree", base], &environment, None, 4096)?;
        git_with(
            &self.root,
            &["apply", "--cached", "--whitespace=nowarn", "-"],
            &environment,
            Some(patch.to_vec()),
            64 * 1024,
        )?;
        let output = git_with(
            &self.root,
            &INDEX_LISTING,
            &environment,
            None,
            16 * 1024 * 1024,
        )?;
        index_listing(&index_records(&output)?)
    }
}

const INDEX_LISTING: [&str; 4] = ["ls-files", "--stage", "-v", "-z"];

struct IndexRecord {
    tag: u8,
    mode: String,
    object: String,
    stage: u8,
    name: Vec<u8>,
}

/// Parse `ls-files --stage -v -z` records: `TAG MODE OBJECT STAGE\tNAME`.
fn index_records(output: &[u8]) -> Result<Vec<IndexRecord>> {
    let mut records = Vec::new();
    for record in output.split_terminator_bytes() {
        if records.len() == TREE_LIMIT {
            return Err("index has too many Git entries".into());
        }
        let tab = record
            .iter()
            .position(|byte| *byte == b'\t')
            .ok_or("invalid Git index record")?;
        let meta = std::str::from_utf8(&record[..tab])?;
        let fields: Vec<_> = meta.split(' ').collect();
        let [tag, mode, object, stage] = fields.as_slice() else {
            return Err("invalid Git index metadata".into());
        };
        validate_object(object)?;
        let ([tag], [stage]) = (tag.as_bytes(), stage.as_bytes()) else {
            return Err("invalid Git index metadata".into());
        };
        records.push(IndexRecord {
            tag: *tag,
            mode: (*mode).to_owned(),
            object: (*object).to_owned(),
            stage: *stage,
            name: record[tab + 1..].to_vec(),
        });
    }
    Ok(records)
}

fn index_listing(records: &[IndexRecord]) -> Result<Listing> {
    let mut listing = Listing::default();
    for record in records {
        let Ok(path) = std::str::from_utf8(&record.name) else {
            unresolved(&mut listing, hex_name(&record.name), NameNotUtf8);
            continue;
        };
        validate_path(path)?;
        if record.stage != b'0' {
            unresolved(&mut listing, path.to_owned(), Unmerged);
            continue;
        }
        let kind = match record.mode.as_str() {
            "100644" => EntryKind::File,
            "100755" => EntryKind::Executable,
            "120000" => EntryKind::Symlink,
            _ => EntryKind::Other,
        };
        listing.entries.push(TreeEntry {
            path: path.to_owned(),
            kind,
            object: record.object.clone(),
        });
    }
    Ok(listing)
}

fn unresolved(listing: &mut Listing, path: String, reason: UnresolvedReason) {
    // Conflict stages of one path arrive together.
    if listing
        .unresolved
        .last()
        .is_some_and(|last| last.path == path)
    {
        return;
    }
    listing.unresolved.push(Unresolved { path, reason });
}

fn hex_name(name: &[u8]) -> String {
    let hex: String = name.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("hex:{hex}")
}

enum Inspection {
    Absent,
    Found(EntryKind, String),
    Unresolved(UnresolvedReason),
}

/// Identify the live file at `path` as Git would store it, without following links or
/// running filters.
fn inspect(root: &Path, path: &str, sha256: bool) -> Inspection {
    let mut current = root.to_path_buf();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        current.push(part);
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                return Inspection::Absent;
            }
            Err(_) => return Inspection::Unresolved(Unreadable),
        };
        if parts.peek().is_none() {
            return identify(&current, &metadata, sha256);
        }
        if metadata.file_type().is_symlink() {
            return Inspection::Unresolved(TraversesLink);
        }
        if !metadata.is_dir() {
            return Inspection::Absent;
        }
    }
    Inspection::Absent
}

fn identify(path: &Path, before: &fs::Metadata, sha256: bool) -> Inspection {
    let identified = if before.file_type().is_symlink() {
        fs::read_link(path).and_then(|target| {
            let target = target.into_os_string().into_vec();
            let length = target.len() as u64;
            blob_identity(&mut target.as_slice(), length, sha256)
                .map(|object| (EntryKind::Symlink, object))
        })
    } else if before.is_file() {
        let kind = if before.mode() & 0o100 != 0 {
            EntryKind::Executable
        } else {
            EntryKind::File
        };
        OpenOptions::new()
            .read(true)
            .open(path)
            .and_then(|mut file| blob_identity(&mut file, before.len(), sha256))
            .map(|object| (kind, object))
    } else {
        return Inspection::Unresolved(NotAFile);
    };
    let Ok((kind, object)) = identified else {
        return Inspection::Unresolved(Unreadable);
    };
    match fs::symlink_metadata(path) {
        Ok(after)
            if after.ino() == before.ino()
                && after.len() == before.len()
                && after.mtime() == before.mtime()
                && after.mtime_nsec() == before.mtime_nsec()
                && after.ctime() == before.ctime()
                && after.ctime_nsec() == before.ctime_nsec() =>
        {
            Inspection::Found(kind, object)
        }
        _ => Inspection::Unresolved(ChangedDuringInspection),
    }
}

/// Hash `length` bytes as a Git blob; any other length read means the file changed.
fn blob_identity(reader: &mut dyn Read, length: u64, sha256: bool) -> std::io::Result<String> {
    fn hashed<D: Digest + Write>(reader: &mut dyn Read, length: u64) -> std::io::Result<String> {
        let mut hasher = D::new();
        Digest::update(&mut hasher, format!("blob {length}\0").as_bytes());
        let read = std::io::copy(&mut reader.take(length + 1), &mut hasher)?;
        if read != length {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        Ok(hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect())
    }
    if sha256 {
        hashed::<sha2::Sha256>(reader, length)
    } else {
        hashed::<sha1::Sha1>(reader, length)
    }
}

/// Moves integration refs with `git update-ref`'s compare-and-swap.
pub struct GitRefs;

impl GitRefs {
    fn root(repository: &Path) -> Result<PathBuf> {
        Ok(Repository::open(repository)?.root)
    }
}

impl Refs for GitRefs {
    fn commit(&self, repository: &Path, revision: &str) -> Result<Option<String>> {
        if revision.is_empty() || revision.len() > 512 || revision.chars().any(char::is_control) {
            return Err("invalid Git revision".into());
        }
        let peeled = format!("{revision}^{{commit}}");
        let args = [
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &peeled,
        ];
        let Some(output) = git_unless(&Self::root(repository)?, &args, 4096, Some(1))? else {
            return Ok(None);
        };
        let commit = String::from_utf8(output)?.trim().to_owned();
        validate_object(&commit)?;
        Ok(Some(commit))
    }

    fn is_ancestor(&self, repository: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
        validate_object(ancestor)?;
        validate_object(descendant)?;
        let args = ["merge-base", "--is-ancestor", ancestor, descendant];
        Ok(git_unless(&Self::root(repository)?, &args, 4096, Some(1))?.is_some())
    }

    fn checked_out(&self, repository: &Path, reference: &str) -> Result<bool> {
        let output = git(
            &Self::root(repository)?,
            &["worktree", "list", "--porcelain", "-z"],
            1024 * 1024,
        )?;
        let line = format!("branch {reference}");
        Ok(output
            .split_terminator_bytes()
            .any(|field| field == line.as_bytes()))
    }

    fn compare_and_swap(
        &self,
        repository: &Path,
        reference: &str,
        new: &str,
        old: &str,
    ) -> Result<bool> {
        validate_object(new)?;
        validate_object(old)?;
        let root = Self::root(repository)?;
        git(&root, &["check-ref-format", reference], 4096)?;
        let args = [
            "update-ref",
            "--no-deref",
            "-m",
            "haydn integrate",
            reference,
            new,
            old,
        ];
        match git(&root, &args, 4096) {
            Ok(_) => Ok(true),
            // A failed swap is a lost race only when the ref no longer names `old`.
            Err(error) => match self.commit(&root, reference)? {
                Some(current) if current == old => Err(error),
                _ => Ok(false),
            },
        }
    }
}

impl SnapshotReader for Repository {
    fn text_sources(&self, tree: &str, paths: &[&str]) -> Result<Vec<(String, Option<String>)>> {
        text_sources(self, tree, paths)
    }
}

fn validate_object(object: &str) -> Result<()> {
    if !matches!(object.len(), 40 | 64) || !object.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("invalid Git object identity".into());
    }
    Ok(())
}

fn git_executable() -> &'static Path {
    #[cfg(target_os = "macos")]
    {
        use std::sync::OnceLock;

        static SELECTED_GIT: OnceLock<Option<PathBuf>> = OnceLock::new();
        // The system Git shim repeats xcrun lookup when the host cannot write its cache.
        if let Some(path) = SELECTED_GIT.get_or_init(|| {
            let mut command = Command::new("/usr/bin/xcrun");
            command.current_dir("/").env_clear().args(["--find", "git"]);
            let result = process::capture(command, Duration::from_secs(8), 4096, 4096).ok()?;
            if result.timed_out || result.exit_code != Some(0) || result.stdout.truncated {
                return None;
            }
            let output = String::from_utf8(result.stdout.bytes).ok()?;
            let path = Path::new(output.trim_end_matches('\n'));
            (path.is_absolute() && path.is_file()).then(|| path.to_path_buf())
        }) {
            return path;
        }
    }
    Path::new("/usr/bin/git")
}

fn git(root: &Path, args: &[&str], limit: usize) -> Result<Vec<u8>> {
    Ok(git_unless(root, args, limit, None)?.unwrap_or_default())
}

/// Run Git, reading exit status `negative` as a `None` answer.
fn git_unless(
    root: &Path,
    args: &[&str],
    limit: usize,
    negative: Option<i32>,
) -> Result<Option<Vec<u8>>> {
    run(root, args, &[], None, limit, negative)
}

fn git_with(
    root: &Path,
    args: &[&str],
    environment: &[(&str, &OsStr)],
    input: Option<Vec<u8>>,
    limit: usize,
) -> Result<Vec<u8>> {
    Ok(run(root, args, environment, input, limit, None)?.unwrap_or_default())
}

fn run(
    root: &Path,
    args: &[&str],
    environment: &[(&str, &OsStr)],
    input: Option<Vec<u8>>,
    limit: usize,
    negative: Option<i32>,
) -> Result<Option<Vec<u8>>> {
    let mut command = Command::new(git_executable());
    command
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .envs(environment.iter().copied())
        .args(args);
    let deadline = Duration::from_secs(8);
    let result = match input {
        Some(bytes) => process::capture_with_bytes(command, bytes, deadline, limit, 64 * 1024)?,
        None => process::capture(command, deadline, limit, 64 * 1024)?,
    };
    let reason = match result.exit_code {
        _ if result.timed_out => "deadline exceeded".to_owned(),
        _ if result.stdout.truncated || result.stderr.truncated => {
            "output limit exceeded".to_owned()
        }
        None => "process terminated without an exit code".to_owned(),
        Some(0) => return Ok(Some(result.stdout.bytes)),
        code if code == negative => return Ok(None),
        Some(code) => format!("exit {code}"),
    };
    let detail = result.stderr.text();
    if detail.trim().is_empty() {
        Err(format!("Git {} unavailable ({reason})", args[0]).into())
    } else {
        Err(format!("Git {} unavailable ({reason}): {}", args[0], detail.trim()).into())
    }
}

trait NulRecords {
    fn split_terminator_bytes(&self) -> impl Iterator<Item = &[u8]>;
}

impl NulRecords for [u8] {
    fn split_terminator_bytes(&self) -> impl Iterator<Item = &[u8]> {
        self.strip_suffix(&[0])
            .unwrap_or(self)
            .split(|byte| *byte == 0)
            .filter(|record| !record.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_identity_matches_git() {
        let empty = blob_identity(&mut b"".as_slice(), 0, false).unwrap();
        assert_eq!(empty, "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
        let text = blob_identity(&mut b"hello\n".as_slice(), 6, false).unwrap();
        assert_eq!(text, "ce013625030ba8dba906f756967f9e9ca394464a");
        assert!(blob_identity(&mut b"hello\n".as_slice(), 5, false).is_err());
        let wide = blob_identity(&mut b"".as_slice(), 0, true).unwrap();
        assert_eq!(
            wide,
            "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813"
        );
    }

    #[test]
    fn index_records_keep_tags_stages_and_raw_names() {
        let object = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
        let mut bytes = format!(
            "H 100644 {object} 0\tsrc/a\0S 100644 {object} 0\tsrc/b\0\
             H 100644 {object} 1\tc\0H 100644 {object} 2\tc\0H 100644 {object} 0\tbad"
        )
        .into_bytes();
        bytes.extend_from_slice(b"\xff\0");
        let records = index_records(&bytes).unwrap();
        assert_eq!(records[1].tag, b'S');
        let listing = index_listing(&records).unwrap();
        assert_eq!(listing.entries.len(), 2);
        assert_eq!(
            listing.unresolved,
            [
                Unresolved {
                    path: "c".into(),
                    reason: Unmerged
                },
                Unresolved {
                    path: "hex:626164ff".into(),
                    reason: NameNotUtf8
                },
            ]
        );
    }
}
