//! Git adapter: tree primitives for the repository port, read through the `git` executable.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::analysis::ports::SnapshotReader;

use crate::{
    Result,
    adapters::process,
    coordinator::ports::Refs,
    repository::{
        Change, EntryKind, RepositoryProvider, RepositoryView, TreeEntry, text_sources,
        validate_path,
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
    let mut command = Command::new(git_executable());
    command
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args);
    let result = process::capture(command, Duration::from_secs(8), limit, 64 * 1024)?;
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
