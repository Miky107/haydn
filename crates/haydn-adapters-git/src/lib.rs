//! Git adapter: tree primitives for the repository port, read through the `git` executable.

use haydn_adapters_system::pathfs;
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sha2::Digest;

use haydn_adapters_system::github::OriginRemote;
use haydn_adapters_system::process;
use haydn_core::{
    Result,
    coordinator::ports::Refs,
    repository::{
        AtRisk, Change, Commit, EntryKind, Listing, Located, Places, RepositoryProvider,
        RepositoryView, SnapshotReader, Step, TreeEntry, Unresolved,
        UnresolvedReason::{self, *},
        text_sources, validate_path,
    },
    worktree::Checkout,
};

pub mod gates;
mod history;
pub mod home;
pub mod memory;
pub mod operator;
mod playbook_home;
pub mod pre_push;
mod snapshot;
mod working;

pub use playbook_home::PlaybookHomes;

const TREE_LIMIT: usize = 100_000;
const DEADLINE: Duration = Duration::from_secs(8);
const FILE_LIMIT: usize = 16 * 1024 * 1024;
const SNAPSHOT_LIMIT: usize = 128 * 1024 * 1024;

pub struct Repository {
    root: PathBuf,
    /// The tree of a ref, read once for the merges asked of it while this
    /// view lives: a ref that moves meanwhile is read as it was.
    trees: std::cell::RefCell<std::collections::BTreeMap<String, String>>,
    /// A project's repository takes its home into every tree it names. A
    /// catalog's cached clone is only read.
    project: bool,
}

/// The working-tree root of each directory this process opened.
static ROOTS: std::sync::Mutex<Vec<(PathBuf, PathBuf)>> = std::sync::Mutex::new(Vec::new());

pub struct GitRepositories;

impl Repository {
    pub fn open(path: &Path) -> Result<Self> {
        let path = pathfs::canonicalize(path)?;
        let known = ROOTS.lock().ok().and_then(|roots| {
            roots
                .iter()
                .find(|(directory, _)| *directory == path)
                .map(|(_, root)| root.clone())
        });
        let root = match known {
            Some(root) => root,
            None => {
                let root = git(&path, &["rev-parse", "--show-toplevel"], 64 * 1024)?;
                let root = pathfs::canonicalize(String::from_utf8(root)?.trim_end_matches('\n'))?;
                if let Ok(mut roots) = ROOTS.lock() {
                    roots.push((path, root.clone()));
                }
                root
            }
        };
        Ok(Self {
            root,
            project: true,
            trees: std::cell::RefCell::default(),
        })
    }
}

impl RepositoryProvider for GitRepositories {
    fn open(&self, path: &Path) -> Result<Box<dyn RepositoryView>> {
        Ok(Box::new(Repository::open(path)?))
    }

    fn locate(&self, path: &Path) -> Option<Located> {
        locate(path)
    }

    fn project_key(&self, common_dir: &Path) -> Option<String> {
        history::project_key(common_dir)
    }

    fn places(&self) -> Places {
        let mut temporary = vec![
            std::env::temp_dir(),
            PathBuf::from("/tmp"),
            PathBuf::from("/var/tmp"),
        ];
        temporary.extend(std::env::var_os("TMPDIR").map(PathBuf::from));
        Places {
            temporary,
            home: std::env::var_os("HOME").map(PathBuf::from),
        }
    }

    fn real_path(&self, path: &Path) -> PathBuf {
        let mut rest = Vec::new();
        let mut head = path;
        loop {
            if let Ok(found) = pathfs::canonicalize(head) {
                return rest
                    .iter()
                    .rev()
                    .fold(found, |built, name| built.join(name));
            }
            match (head.parent(), head.file_name()) {
                (Some(parent), Some(name)) => {
                    rest.push(name.to_owned());
                    head = parent;
                }
                _ => return path.to_path_buf(),
            }
        }
    }

    fn nearest_directory(&self, path: &Path) -> Option<PathBuf> {
        path.ancestors()
            .find(|directory| directory.is_dir())
            .map(Path::to_path_buf)
    }
}

/// The checkout holding `path` and its branch, read from `.git` and `HEAD`
/// without running Git. A layout this does not know, such as a reftable
/// repository, answers `None`.
fn locate(path: &Path) -> Option<Located> {
    let path = pathfs::canonicalize(path).ok()?;
    let (root, dot) = path.ancestors().find_map(|directory| {
        let dot = directory.join(".git");
        pathfs::symlink_metadata(&dot)
            .ok()
            .map(|_| (directory, dot))
    })?;
    let git_dir = if dot.is_dir() {
        dot
    } else {
        // A linked worktree or a submodule: `.git` is a file naming its directory.
        let text = pathfs::read_to_string(&dot).ok()?;
        let target = text.trim().strip_prefix("gitdir: ")?;
        root.join(target)
    };
    let head = pathfs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    let branch = match head.strip_prefix("ref: ") {
        Some(reference) => {
            let name = reference.strip_prefix("refs/heads/")?;
            // A reftable repository keeps this placeholder in HEAD.
            if name == ".invalid" {
                return None;
            }
            Some(name.to_owned())
        }
        None if head.len() >= 40 && head.bytes().all(|byte| byte.is_ascii_hexdigit()) => None,
        None => return None,
    };
    Some(Located {
        root: root.to_path_buf(),
        branch,
    })
}

impl RepositoryView for Repository {
    fn root(&self) -> &Path {
        &self.root
    }

    fn project_key(&self) -> Option<String> {
        let output = git(
            &self.root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            4096,
        )
        .ok()?;
        let common =
            pathfs::canonicalize(String::from_utf8(output).ok()?.trim_end_matches('\n')).ok()?;
        let digest = sha2::Sha256::digest(common.as_os_str().as_bytes());
        Some(format!(
            "p-{}",
            digest[..8]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        ))
    }

    fn tree(&self, reference: &str) -> Result<String> {
        if reference.is_empty() || reference.len() > 512 || reference.chars().any(char::is_control)
        {
            return Err("invalid Git reference".into());
        }
        let (project, home) = home::split_reference(reference);
        let revision = format!("{project}^{{tree}}");
        let output = git(
            &self.root,
            &["rev-parse", "--verify", "--end-of-options", &revision],
            4096,
        )?;
        let tree = String::from_utf8(output)?.trim().to_owned();
        validate_object(&tree)?;
        if !self.project {
            return Ok(tree);
        }
        self.snapshot(&tree, home)
    }

    fn same_project(&self, left: &str, right: &str) -> Result<bool> {
        if left == right {
            return Ok(true);
        }
        if !self.project {
            return Ok(false);
        }
        Ok(self.project_tree(left)? == self.project_tree(right)?)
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

    fn history(
        &self,
        reference: &str,
        path: &str,
        lines: Option<(u32, u32)>,
        limit: usize,
    ) -> Result<Vec<Commit>> {
        validate_path(path)?;
        if reference.is_empty() || reference.starts_with('-') || reference.len() > 512 {
            return Err("invalid Git reference".into());
        }
        let revision = format!("{reference}^{{commit}}");
        let commit = git(
            &self.root,
            &["rev-parse", "--verify", "--end-of-options", &revision],
            4096,
        )?;
        let commit = String::from_utf8(commit)?.trim().to_owned();
        validate_object(&commit)?;
        let count = format!("--max-count={limit}");
        let mut arguments = vec![
            "log",
            "-z",
            "--no-show-signature",
            "--no-ext-diff",
            "--no-textconv",
            "--format=%H%x1f%cI%x1f%B",
            &count,
        ];
        let range = lines.map(|(first, last)| format!("-L{first},{last}:{path}"));
        match &range {
            Some(range) => arguments.extend(["--no-patch", range, &commit]),
            None => arguments.extend([commit.as_str(), "--", path]),
        }
        let output = git(&self.root, &arguments, 4 * 1024 * 1024)?;
        output
            .split(|byte| *byte == 0)
            .filter(|record| !record.is_empty())
            .map(|record| {
                let record = String::from_utf8_lossy(record);
                let mut fields = record.trim_start_matches('\n').splitn(3, '\u{1f}');
                let (Some(id), Some(date), Some(message)) =
                    (fields.next(), fields.next(), fields.next())
                else {
                    return Err("invalid Git log record".into());
                };
                validate_object(id)?;
                Ok(Commit {
                    id: id.to_owned(),
                    date: date.to_owned(),
                    message: message.trim_end().to_owned(),
                })
            })
            .collect()
    }

    fn commit(&self, reference: &str) -> Result<String> {
        if reference.is_empty() || reference.starts_with('-') || reference.len() > 512 {
            return Err("invalid Git reference".into());
        }
        let revision = format!("{reference}^{{commit}}");
        let output = git(
            &self.root,
            &["rev-parse", "--verify", "--end-of-options", &revision],
            4096,
        )?;
        let commit = String::from_utf8(output)?.trim().to_owned();
        validate_object(&commit)?;
        Ok(commit)
    }

    fn commit_patch(&self, commit: &str, inverse: bool, pathspecs: &[String]) -> Result<Vec<u8>> {
        validate_object(commit)?;
        if let Some(bad) = pathspecs
            .iter()
            .find(|spec| spec.is_empty() || spec.chars().any(char::is_control))
        {
            return Err(format!("{bad:?} is not a pathspec").into());
        }
        let parents = git(
            &self.root,
            &["rev-list", "--parents", "-n", "1", commit],
            4096,
        )?;
        if String::from_utf8(parents)?.split_whitespace().count() > 2 {
            return Err(format!("{commit} is a merge commit, which has no single patch").into());
        }
        let mut arguments = vec![
            "diff-tree",
            "--root",
            "--no-commit-id",
            "-p",
            "--binary",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
        ];
        if inverse {
            arguments.push("-R");
        }
        arguments.push(commit);
        if !pathspecs.is_empty() {
            arguments.push("--");
            arguments.extend(pathspecs.iter().map(String::as_str));
        }
        let patch = git(&self.root, &arguments, FILE_LIMIT)?;
        if patch.is_empty() {
            return Err(if pathspecs.is_empty() {
                format!("{commit} changes no files")
            } else {
                format!(
                    "the pathspec selected nothing: {commit} changes no file it names ({})",
                    pathspecs.join(" ")
                )
            }
            .into());
        }
        Ok(patch)
    }

    fn commit_files(
        &self,
        reference: &str,
        exclude: Option<&str>,
        limit: usize,
    ) -> Result<Vec<haydn_core::coupling::CommitFiles>> {
        let resolve = |name: &str| -> Result<String> {
            if name.is_empty() || name.starts_with('-') || name.len() > 512 {
                return Err("invalid Git reference".into());
            }
            let revision = format!("{name}^{{commit}}");
            let id = git(
                &self.root,
                &["rev-parse", "--verify", "--end-of-options", &revision],
                4096,
            )?;
            let id = String::from_utf8(id)?.trim().to_owned();
            validate_object(&id)?;
            Ok(id)
        };
        let tip = resolve(reference)?;
        let range = match exclude {
            Some(base) => format!("{}..{tip}", resolve(base)?),
            None => tip,
        };
        let count = format!("--max-count={limit}");
        let output = git(
            &self.root,
            &[
                "log",
                "-z",
                "--no-merges",
                "--name-only",
                "--no-renames",
                "--no-show-signature",
                "--no-ext-diff",
                "--no-textconv",
                "--format=%x1e%H%x1f%B%x1f",
                &count,
                &range,
                "--",
            ],
            32 * 1024 * 1024,
        )?;
        let text = String::from_utf8_lossy(&output);
        let mut commits = Vec::new();
        for record in text.split('\u{1e}').filter(|record| !record.is_empty()) {
            let (id, rest) = record
                .split_once('\u{1f}')
                .ok_or("invalid Git log record")?;
            validate_object(id)?;
            let (message, files) = rest.rsplit_once('\u{1f}').ok_or("invalid Git log record")?;
            commits.push(haydn_core::coupling::CommitFiles {
                id: id.to_owned(),
                message: message.trim_end().to_owned(),
                files: files
                    .split('\0')
                    // Git ends the format with a newline before the names.
                    .map(|file| file.trim_start_matches('\n'))
                    .filter(|file| !file.is_empty())
                    .map(str::to_owned)
                    .collect(),
            });
        }
        Ok(commits)
    }

    fn recent_steps(&self, reference: &str, limit: usize) -> Result<Vec<Step>> {
        if reference.is_empty() || reference.starts_with('-') || reference.len() > 512 {
            return Err("invalid Git reference".into());
        }
        let revision = format!("{reference}^{{commit}}");
        let commit = git(
            &self.root,
            &["rev-parse", "--verify", "--end-of-options", &revision],
            4096,
        )?;
        let commit = String::from_utf8(commit)?.trim().to_owned();
        validate_object(&commit)?;
        // One more than asked for: the last commit's parent tree is the next one's tree.
        let count = format!("--max-count={}", limit + 1);
        let output = git(
            &self.root,
            &[
                "log",
                "-z",
                "--first-parent",
                "--no-show-signature",
                "--no-ext-diff",
                "--no-textconv",
                "--format=%H%x1f%T%x1f%B",
                &count,
                &commit,
            ],
            8 * 1024 * 1024,
        )?;
        let mut records = Vec::new();
        for record in output.split(|byte| *byte == 0).filter(|r| !r.is_empty()) {
            let record = String::from_utf8_lossy(record);
            let mut fields = record.trim_start_matches('\n').splitn(3, '\u{1f}');
            let (Some(id), Some(tree), Some(message)) =
                (fields.next(), fields.next(), fields.next())
            else {
                return Err("invalid Git log record".into());
            };
            validate_object(id)?;
            validate_object(tree)?;
            records.push((
                id.to_owned(),
                tree.to_owned(),
                message.trim_end().to_owned(),
            ));
        }
        let empty = git(
            &self.root,
            &["hash-object", "-t", "tree", "/dev/null"],
            4096,
        )?;
        let empty = String::from_utf8(empty)?.trim().to_owned();
        let mut steps = Vec::new();
        for (index, (id, tree, message)) in records.iter().enumerate() {
            if steps.len() == limit {
                break;
            }
            let parent_tree = match records.get(index + 1) {
                Some((_, parent, _)) => parent.clone(),
                None => {
                    // The log stopped here: a root commit, or the limit.
                    let parent = format!("{id}^1^{{tree}}");
                    match git_unless(
                        &self.root,
                        &["rev-parse", "--verify", "-q", "--end-of-options", &parent],
                        4096,
                        Some(1),
                    )? {
                        Some(bytes) => String::from_utf8(bytes)?.trim().to_owned(),
                        None => empty.clone(),
                    }
                }
            };
            steps.push(Step {
                id: id.clone(),
                tree: tree.clone(),
                parent_tree,
                message: message.clone(),
            });
        }
        Ok(steps)
    }

    fn gate_policy(&self) -> Result<Option<String>> {
        self.carry_over_gates()?;
        self.home()?.read(gates::POLICY_FILE)
    }

    fn gate_rules(&self) -> Result<Vec<haydn_core::lessons::Rule>> {
        self.carry_over_gates()?;
        gates::rules(self.home()?.read(haydn_core::home::POLICY_FILE)?.as_deref())
    }

    fn gate_approvals(&self) -> Result<Option<String>> {
        self.carry_over_gates()?;
        self.home()?.read(gates::APPROVALS_FILE)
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
        let mut links = Vec::new();
        let mut placed = snapshot::Placed::default();
        for entry in self.entries(tree)? {
            if entry.kind == EntryKind::Symlink {
                links.push(entry);
                continue;
            }
            if !entry.is_regular() {
                return Err(format!("unsupported snapshot entry {}", entry.path).into());
            }
            let data = self.blob(&entry.object, FILE_LIMIT)?;
            total += data.len();
            if total > SNAPSHOT_LIMIT {
                return Err("snapshot exceeds 128 MiB".into());
            }
            let mode = if entry.kind == EntryKind::Executable {
                0o755
            } else {
                0o644
            };
            placed.directories(target, &entry.path)?;
            placed.file(target, &entry.path, mode, &data)?;
        }
        // Links come last, so no file above is written through one. Each keeps
        // the target Git records, as a checkout would; the verifier sees the
        // snapshot read-only, and a link out of it resolves in the verifier's
        // own filesystem.
        for entry in links {
            let data = self.blob(&entry.object, FILE_LIMIT)?;
            total += data.len();
            if total > SNAPSHOT_LIMIT {
                return Err("snapshot exceeds 128 MiB".into());
            }
            placed.directories(target, &entry.path)?;
            placed.link(target, &entry.path, std::ffi::OsStr::from_bytes(&data))?;
        }
        Ok(())
    }

    fn branches(&self, default: &str) -> Result<Vec<haydn_core::repository::BranchInfo>> {
        history::branches(&self.root, default)
    }

    fn lineage(
        &self,
        query: &haydn_core::repository::LineageQuery<'_>,
    ) -> Result<haydn_core::repository::Lineage> {
        // The query names snapshots; a commit has its project's tree.
        let verified = query
            .verified
            .iter()
            .map(|tree| self.project_tree(tree).unwrap_or_else(|_| tree.clone()))
            .collect::<Vec<_>>();
        let base = query
            .base_tree
            .map(|tree| self.project_tree(tree).unwrap_or_else(|_| tree.to_owned()));
        history::lineage(
            &self.root,
            &haydn_core::repository::LineageQuery {
                verified: &verified,
                base_tree: base.as_deref(),
                ..query.clone()
            },
        )
    }

    fn working_state(&self) -> Result<haydn_core::repository::WorkingState> {
        let mut state = history::working_state(&self.root)?;
        // Both sides are snapshots, as the trees of a run are.
        if state.head_tree.is_some() {
            state.head_tree = self.tree("HEAD").ok();
        }
        Ok(state)
    }

    fn head(&self) -> Result<Option<String>> {
        let Some(output) = git_unless(
            &self.root,
            &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
            4096,
            Some(1),
        )?
        else {
            return Ok(None);
        };
        let commit = String::from_utf8(output)?.trim().to_owned();
        validate_object(&commit)?;
        Ok(Some(commit))
    }

    fn checkout(&self) -> Result<Option<Checkout>> {
        let line = |bytes: Vec<u8>| -> Result<String> {
            Ok(String::from_utf8(bytes)?.trim_end_matches('\n').to_owned())
        };
        let common = line(git(
            &self.root,
            &["rev-parse", "--git-common-dir"],
            64 * 1024,
        )?)?;
        let common_dir = pathfs::canonicalize(self.root.join(common))?;
        let symbolic = |reference: &str| -> Result<Option<String>> {
            git_unless(
                &self.root,
                &["symbolic-ref", "-q", "--short", reference],
                64 * 1024,
                Some(1),
            )?
            .map(line)
            .transpose()
        };
        let branch = symbolic("HEAD")?;
        let mut default_branch = symbolic("refs/remotes/origin/HEAD")?
            .map(|name| name.trim_start_matches("origin/").to_owned());
        if default_branch.is_none() {
            for candidate in ["main", "master"] {
                let reference = format!("refs/heads/{candidate}");
                let found = git_unless(
                    &self.root,
                    &["show-ref", "--verify", "-q", &reference],
                    1024,
                    Some(1),
                )?;
                if found.is_some() {
                    default_branch = Some(candidate.to_owned());
                    break;
                }
            }
        }
        let head = git_unless(
            &self.root,
            &["rev-parse", "-q", "--verify", "HEAD^{commit}"],
            1024,
            Some(1),
        )?
        .map(line)
        .transpose()?;
        Ok(Some(Checkout {
            path: self.root.clone(),
            branch,
            default_branch,
            common_dir,
            head,
        }))
    }

    fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool> {
        let valid = |name: &str| {
            !name.is_empty()
                && name.len() <= 512
                && !name.starts_with('-')
                && !name.chars().any(char::is_control)
        };
        if !valid(ancestor) || !valid(descendant) {
            return Err("not a commit name".into());
        }
        Ok(git_unless(
            &self.root,
            &["merge-base", "--is-ancestor", ancestor, descendant],
            1024,
            Some(1),
        )?
        .is_some())
    }

    fn merges_to_nothing(&self, default: &str, branch: &str) -> Result<bool> {
        let valid = |name: &str| {
            !name.is_empty()
                && name.len() <= 512
                && !name.starts_with('-')
                && !name.chars().any(char::is_control)
        };
        if !valid(default) || !valid(branch) {
            return Err("not a commit name".into());
        }
        // The merge is computed in memory: its tree is the default branch's
        // own when the branch adds nothing. Exit status 1 is a conflict.
        let Some(merged) = git_unless(
            &self.root,
            &[
                "merge-tree",
                "--write-tree",
                "--no-messages",
                default,
                branch,
            ],
            4096,
            Some(1),
        )?
        else {
            return Ok(false);
        };
        let merged = String::from_utf8(merged)?;
        let known = self.trees.borrow().get(default).cloned();
        let tree = match known {
            Some(tree) => tree,
            None => {
                let tree = git(
                    &self.root,
                    &["rev-parse", "--verify", &format!("{default}^{{tree}}")],
                    4096,
                )?;
                let tree = String::from_utf8(tree)?.trim().to_owned();
                self.trees
                    .borrow_mut()
                    .insert(default.to_owned(), tree.clone());
                tree
            }
        };
        Ok(merged.lines().next() == Some(tree.as_str()))
    }

    fn merged_into(&self, default: &str) -> Result<std::collections::BTreeSet<String>> {
        if default.is_empty()
            || default.len() > 512
            || default.starts_with('-')
            || default.chars().any(char::is_control)
        {
            return Err("not a commit name".into());
        }
        let merged = git(
            &self.root,
            &[
                "for-each-ref",
                &format!("--merged={default}"),
                "--format=%(refname)",
                "refs/heads",
                "refs/remotes",
            ],
            16 * 1024 * 1024,
        )?;
        Ok(String::from_utf8(merged)?
            .lines()
            .map(str::to_owned)
            .collect())
    }

    fn worktree_of(&self, branch: &str) -> Result<Option<PathBuf>> {
        let listing = git(&self.root, &["worktree", "list", "--porcelain"], 1 << 20)?;
        let wanted = format!("branch refs/heads/{branch}");
        let mut path = None;
        for line in String::from_utf8(listing)?.lines() {
            if let Some(found) = line.strip_prefix("worktree ") {
                path = Some(PathBuf::from(found));
            } else if line == wanted {
                return Ok(path);
            }
        }
        Ok(None)
    }

    fn facts(&self, trees: bool) -> Result<haydn_core::hygiene::GitFacts> {
        let mut facts = haydn_core::hygiene::GitFacts::default();
        let refs = git(
            &self.root,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/heads",
                "refs/remotes",
            ],
            16 * 1024 * 1024,
        )?;
        for line in String::from_utf8(refs)?.lines() {
            let (name, commit) = line.split_once(' ').unwrap_or((line, ""));
            if let Some(branch) = name.strip_prefix("refs/heads/") {
                facts.branches.insert(branch.to_owned());
            } else if let Some(remote) = name.strip_prefix("refs/remotes/")
                && !remote.ends_with("/HEAD")
            {
                facts.remote_branches.insert(remote.to_owned());
            } else {
                continue;
            }
            facts.tips.insert(name.to_owned(), commit.to_owned());
        }
        let listing = git(&self.root, &["worktree", "list", "--porcelain"], 1 << 20)?;
        let mut path: Option<PathBuf> = None;
        for line in String::from_utf8(listing)?.lines().chain(Some("")) {
            if let Some(found) = line.strip_prefix("worktree ") {
                path = Some(PathBuf::from(found));
            } else if let Some(branch) = line.strip_prefix("branch refs/heads/") {
                facts.checked_out.insert(branch.to_owned());
            } else if line.is_empty() {
                facts.worktrees.extend(path.take());
            } else if line == "prunable" || line.starts_with("prunable ") {
                path = None;
            }
        }
        if trees {
            let listing = git(
                &self.root,
                &["log", "--all", "--format=%T"],
                256 * 1024 * 1024,
            )?;
            facts.trees = Some(
                String::from_utf8(listing)?
                    .lines()
                    .map(str::to_owned)
                    .collect(),
            );
        }
        Ok(facts)
    }

    fn staged(&self) -> Result<Listing> {
        let output = git(&self.root, &INDEX_LISTING, 16 * 1024 * 1024)?;
        index_listing(&index_records(&output)?)
    }

    fn working(&self, included: &[String]) -> Result<Listing> {
        working::working(&self.root, included)
    }

    fn work_at_risk(&self, risk: &AtRisk) -> Result<Option<String>> {
        let specs = |paths: &[String]| -> Vec<String> {
            paths.iter().map(|path| format!(":(top){path}")).collect()
        };
        let listed = |head: &[&str], paths: &[String]| -> Result<Vec<u8>> {
            let mut args: Vec<String> = head.iter().map(|word| (*word).to_owned()).collect();
            args.push("--".into());
            args.extend(if paths.is_empty() {
                vec![":(top)".to_owned()]
            } else {
                specs(paths)
            });
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            git(&self.root, &args, 4 * 1024 * 1024)
        };
        let revision = |name: &str| -> Result<bool> {
            Ok(git_unless(
                &self.root,
                &["rev-parse", "--verify", "--quiet", name],
                4096,
                Some(1),
            )?
            .is_some())
        };
        let ahead = |args: &[&str]| -> Result<bool> {
            Ok(!git(&self.root, args, 4096)?
                .iter()
                .all(u8::is_ascii_whitespace))
        };
        Ok(match risk {
            AtRisk::Uncommitted { paths } => {
                let status = listed(
                    &["status", "--porcelain=v1", "-z", "--untracked-files=no"],
                    paths,
                )?;
                let count = status.split_terminator_bytes().count();
                (count > 0).then(|| {
                    format!(
                        "{count} tracked file{} with uncommitted changes",
                        if count == 1 { "" } else { "s" }
                    )
                })
            }
            AtRisk::Untracked { paths, ignored } => {
                let mut head = vec!["ls-files", "-z", "--others"];
                if !ignored {
                    head.push("--exclude-standard");
                }
                let found = listed(&head, paths)?;
                let count = found.split_terminator_bytes().count();
                (count > 0).then(|| {
                    format!(
                        "{count} untracked file{} no commit holds",
                        if count == 1 { "" } else { "s" }
                    )
                })
            }
            AtRisk::Stash => revision("refs/stash")?.then(|| "stashed changes".to_owned()),
            AtRisk::Unmerged { branch } => {
                let name = format!("refs/heads/{branch}");
                (branch_is_plain(branch)
                    && revision(&name)?
                    && ahead(&[
                        "rev-list",
                        "-n1",
                        &name,
                        "--not",
                        &format!("--exclude={branch}"),
                        "--branches",
                        "--remotes",
                        "--tags",
                        "HEAD",
                    ])?)
                .then(|| format!("commits on {branch} that no other branch, tag or remote has"))
            }
            AtRisk::Rewound { target } => {
                if !branch_is_plain(target) {
                    return Err("an unusual reset target".into());
                }
                // A revision that names nothing makes Git refuse the reset itself.
                let found = git_unless(
                    &self.root,
                    &[
                        "rev-parse",
                        "--verify",
                        "--quiet",
                        &format!("{target}^{{commit}}"),
                    ],
                    4096,
                    Some(1),
                )?;
                if found.is_none() {
                    return Ok(None);
                }
                let current = git_unless(
                    &self.root,
                    &["symbolic-ref", "--quiet", "HEAD"],
                    4096,
                    Some(1),
                )?
                .map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned());
                // `--exclude` names a branch without its `refs/heads/` prefix.
                let exclude = current
                    .as_deref()
                    .and_then(|name| name.strip_prefix("refs/heads/"))
                    .map(|name| format!("--exclude={name}"));
                let mut args = vec!["rev-list", "-n1", "HEAD", "--not", target.as_str()];
                args.extend(exclude.as_deref());
                args.extend(["--branches", "--remotes", "--tags"]);
                ahead(&args)?.then(|| format!("commits that only HEAD reaches, not {target}"))
            }
        })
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
        pathfs::create_dir(&written)?;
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
        listing.entries.push(TreeEntry {
            path: path.to_owned(),
            kind: entry_kind(&record.mode),
            object: record.object.clone(),
        });
    }
    Ok(listing)
}

fn entry_kind(mode: &str) -> EntryKind {
    match mode {
        "100644" => EntryKind::File,
        "100755" => EntryKind::Executable,
        "120000" => EntryKind::Symlink,
        _ => EntryKind::Other,
    }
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

/// Reads a repository's `origin` URL from its own configuration.
pub struct GitOrigin;

impl OriginRemote for GitOrigin {
    fn url(&self, repository: &Path) -> Result<Option<String>> {
        let root = Repository::open(repository)?.root;
        let args = ["config", "--get", "remote.origin.url"];
        git_unless(&root, &args, 4096, Some(1))?
            .map(|output| Ok(String::from_utf8(output)?.trim().to_owned()))
            .transpose()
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

/// The snapshot of the working copy as it stands: tracked changes and untracked
/// files that are not ignored, and the project's home. A scratch index takes the writes, so the
/// repository's index and checkout stay as they are.
pub fn snapshot_working_tree(directory: &Path) -> Result<String> {
    let tree = project_working_tree(directory)?;
    // The snapshot carries the project's home as it stands, so an edit there
    // is a proposal beside the candidate's own changes.
    Repository::open(directory)?.snapshot(&tree, Some(home::WORKING))
}

/// The project's own working copy as a tree, without its home: what an
/// approval binds to when the command writes the home itself.
pub fn project_working_tree(directory: &Path) -> Result<String> {
    let root = git(directory, &["rev-parse", "--show-toplevel"], 4096)?;
    let root = PathBuf::from(String::from_utf8(root)?.trim_end_matches('\n'));
    let scratch = tempfile::tempdir()?;
    let index = scratch.path().join("index");
    let home = std::env::var_os("HOME").unwrap_or_default();
    // HOME lets the user's own ignore rules apply.
    let environment = [
        ("GIT_INDEX_FILE", index.as_os_str()),
        ("HOME", home.as_os_str()),
    ];
    git_with(&root, &["read-tree", "HEAD"], &environment, None, 4096)?;
    git_with(&root, &["add", "--all"], &environment, None, 64 * 1024)?;
    let tree = git_with(&root, &["write-tree"], &environment, None, 4096)?;
    Ok(String::from_utf8(tree)?.trim().to_owned())
}

/// The paths holding unresolved conflicts in the checkout at `directory`:
/// a merge, a rebase or a cherry-pick that stopped for the user.
pub fn unmerged_paths(directory: &Path) -> Result<Vec<String>> {
    let root = git(directory, &["rev-parse", "--show-toplevel"], 4096)?;
    let root = PathBuf::from(String::from_utf8(root)?.trim_end_matches('\n'));
    let listed = git(
        &root,
        &["diff", "--name-only", "--diff-filter=U", "-z"],
        64 * 1024,
    )?;
    let mut paths: Vec<String> = listed
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect();
    paths.dedup();
    Ok(paths)
}

/// Whether the repository at `directory` ignores `path`, by its own ignore
/// files and the user's, as `git add -A` would. A tracked path is not
/// ignored.
pub fn ignores(directory: &Path, path: &str) -> Result<bool> {
    validate_path(path)?;
    // HOME and XDG_CONFIG_HOME let the user's own ignore rules apply.
    let environment: Vec<(&str, OsString)> = ["HOME", "XDG_CONFIG_HOME"]
        .into_iter()
        .filter_map(|name| Some((name, std::env::var_os(name)?)))
        .collect();
    let environment: Vec<(&str, &OsStr)> = environment
        .iter()
        .map(|(name, value)| (*name, value.as_os_str()))
        .collect();
    let answer = run(
        directory,
        &["check-ignore", "-q", "--", path],
        &environment,
        None,
        4096,
        Some(1),
        DEADLINE,
    )?;
    Ok(answer.is_some())
}

/// `tree` with the file at `path` replaced by `bytes`, keeping its mode, or
/// added when the tree lacks it. The
/// objects are written to the repository; its index and checkout stay as
/// they are.
pub fn variant_tree(directory: &Path, tree: &str, path: &str, bytes: &[u8]) -> Result<String> {
    validate_object(tree)?;
    validate_path(path)?;
    let root = git(directory, &["rev-parse", "--show-toplevel"], 4096)?;
    let root = PathBuf::from(String::from_utf8(root)?.trim_end_matches('\n'));
    let listed = git(&root, &["ls-tree", "-z", tree, "--", path], 4096)?;
    let listed = String::from_utf8(listed)?;
    // A new file is added as a regular file.
    let mode = match listed.split(' ').next().filter(|mode| !mode.is_empty()) {
        None => "100644".to_owned(),
        Some(mode @ ("100644" | "100755")) => mode.to_owned(),
        Some(_) => return Err("the path is not a regular file in the tree".into()),
    };
    let blob = git_with(
        &root,
        &["hash-object", "-w", "--stdin"],
        &[],
        Some(bytes.to_vec()),
        4096,
    )?;
    let blob = String::from_utf8(blob)?.trim().to_owned();
    validate_object(&blob)?;
    let scratch = tempfile::tempdir()?;
    let index = scratch.path().join("index");
    let environment = [("GIT_INDEX_FILE", index.as_os_str())];
    git_with(&root, &["read-tree", tree], &environment, None, 4096)?;
    let entry = format!("{mode},{blob},{path}");
    git_with(
        &root,
        &["update-index", "--add", "--cacheinfo", &entry],
        &environment,
        None,
        4096,
    )?;
    let written = git_with(&root, &["write-tree"], &environment, None, 4096)?;
    Ok(String::from_utf8(written)?.trim().to_owned())
}

/// The tree `tree` becomes when `patch` (a unified diff) is applied, built in
/// a scratch index: neither the working copy nor the real index is touched.
pub fn patched_tree(directory: &Path, tree: &str, patch: &[u8]) -> Result<String> {
    validate_object(tree)?;
    let root = git(directory, &["rev-parse", "--show-toplevel"], 4096)?;
    let root = PathBuf::from(String::from_utf8(root)?.trim_end_matches('\n'));
    let scratch = tempfile::tempdir()?;
    let index = scratch.path().join("index");
    let environment = [("GIT_INDEX_FILE", index.as_os_str())];
    git_with(&root, &["read-tree", tree], &environment, None, 4096)?;
    git_with(
        &root,
        &["apply", "--cached", "--whitespace=nowarn", "-"],
        &environment,
        Some(patch.to_vec()),
        4096,
    )
    .map_err(|error| format!("the patch does not apply to the candidate tree: {error}"))?;
    let written = git_with(&root, &["write-tree"], &environment, None, 4096)?;
    Ok(String::from_utf8(written)?.trim().to_owned())
}

/// The commit `revision` names.
pub fn commit_of(directory: &Path, revision: &str) -> Result<String> {
    if revision.is_empty() || revision.starts_with('-') || revision.chars().any(char::is_control) {
        return Err("invalid Git revision".into());
    }
    let spec = format!("{revision}^{{commit}}");
    let output = git(
        directory,
        &["rev-parse", "--verify", "--end-of-options", &spec],
        4096,
    )?;
    let commit = String::from_utf8(output)?.trim().to_owned();
    validate_object(&commit)?;
    Ok(commit)
}

/// The best common ancestor of two commits.
pub fn merge_base(directory: &Path, left: &str, right: &str) -> Result<String> {
    let (left, right) = (commit_of(directory, left)?, commit_of(directory, right)?);
    let output = git(directory, &["merge-base", &left, &right], 4096)?;
    let commit = String::from_utf8(output)?.trim().to_owned();
    validate_object(&commit)?;
    Ok(commit)
}

/// The commits after `base` up to `head` as a git bundle whose `HEAD` is
/// `head`, so `git fetch BUNDLE HEAD:BRANCH` restores them. A scratch
/// repository that borrows the repository's objects holds the head; the
/// repository's refs, index and objects stay as they are.
pub fn create_bundle(directory: &Path, base: &str, head: &str) -> Result<Vec<u8>> {
    let (base, head) = (commit_of(directory, base)?, commit_of(directory, head)?);
    let objects = git(
        directory,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ],
        4096,
    )?;
    let objects = String::from_utf8(objects)?
        .trim_end_matches('\n')
        .to_owned();
    let scratch = tempfile::tempdir()?;
    let bare = scratch.path().join("scratch.git");
    let bare_text = bare.to_str().ok_or("scratch path must be UTF-8")?;
    git(
        scratch.path(),
        &["init", "--bare", "--quiet", bare_text],
        4096,
    )?;
    pathfs::write(bare.join("objects/info/alternates"), format!("{objects}\n"))?;
    git(
        scratch.path(),
        &[
            "--git-dir",
            bare_text,
            "update-ref",
            "--no-deref",
            "HEAD",
            &head,
        ],
        4096,
    )?;
    let out = scratch.path().join("attempt.bundle");
    let out_text = out.to_str().ok_or("scratch path must be UTF-8")?;
    let range = format!("{base}..HEAD");
    git(
        scratch.path(),
        &[
            "--git-dir",
            bare_text,
            "bundle",
            "create",
            "--quiet",
            out_text,
            &range,
        ],
        4096,
    )
    .map_err(|error| format!("git could not bundle {range}: {error}"))?;
    Ok(pathfs::read(out)?)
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
    run(root, args, &[], None, limit, negative, DEADLINE)
}

fn git_with(
    root: &Path,
    args: &[&str],
    environment: &[(&str, &OsStr)],
    input: Option<Vec<u8>>,
    limit: usize,
) -> Result<Vec<u8>> {
    Ok(run(root, args, environment, input, limit, None, DEADLINE)?.unwrap_or_default())
}

fn run(
    root: &Path,
    args: &[&str],
    environment: &[(&str, &OsStr)],
    input: Option<Vec<u8>>,
    limit: usize,
    negative: Option<i32>,
    deadline: Duration,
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
    // Only a trace written to a file reaches Git, so the tests can count the
    // processes Haydn starts; `GIT_TRACE=1` would fill the captured stderr.
    if let Some(trace) = std::env::var_os("GIT_TRACE").filter(|path| Path::new(path).is_absolute())
    {
        command.env("GIT_TRACE", trace);
    }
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

/// A branch name or revision that cannot pass for an option or hold a control.
fn branch_is_plain(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-') && !name.chars().any(char::is_control)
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
    use std::fs;

    fn sh(root: &Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    /// A repository whose tree holds `names`, each a file with its own text,
    /// written as raw bytes so no checkout normalizes them; the tree's ID.
    fn tree_of(root: &Path, names: &[&str]) -> String {
        use std::io::Write as _;
        sh(root, &["init", "-q", "-b", "main"]);
        let index = root.join(".git/scratch-index");
        let git = |args: &[&str], input: &[u8]| {
            let mut child = Command::new("git")
                .current_dir(root)
                .args(args)
                .env("GIT_INDEX_FILE", &index)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_SYSTEM", "/dev/null")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(input).unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success(), "git {args:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        let mut listing = Vec::new();
        for name in names {
            let blob = git(&["hash-object", "-w", "--stdin"], name.as_bytes());
            writeln!(listing, "100644 {blob}\t{name}").unwrap();
        }
        git(&["update-index", "--add", "--index-info"], &listing);
        git(&["write-tree"], b"")
    }

    #[test]
    fn a_commit_patch_is_limited_by_git_pathspecs_and_says_when_they_select_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(folder.path()).unwrap();
        sh(&root, &["init", "-q", "-b", "main"]);
        fs::create_dir(root.join("checks")).unwrap();
        fs::write(root.join("a.txt"), "one\n").unwrap();
        sh(&root, &["add", "."]);
        sh(&root, &["commit", "-q", "-m", "base"]);
        fs::write(root.join("a.txt"), "two\n").unwrap();
        fs::write(root.join("checks/t.txt"), "new\n").unwrap();
        sh(&root, &["add", "."]);
        sh(&root, &["commit", "-q", "-m", "fix"]);
        let repository = Repository::open(&root).unwrap();
        let fix = repository.commit("HEAD").unwrap();
        let text = |pathspecs: &[&str], inverse| {
            let specs: Vec<String> = pathspecs.iter().map(|spec| (*spec).to_owned()).collect();
            repository
                .commit_patch(&fix, inverse, &specs)
                .map(|bytes| String::from_utf8(bytes).unwrap())
        };
        let whole = text(&[], true).unwrap();
        assert!(whole.contains("a/a.txt") && whole.contains("checks/t.txt"));
        let code = text(&[":(exclude)checks/"], true).unwrap();
        assert!(
            code.contains("a/a.txt") && !code.contains("checks/t.txt"),
            "{code}"
        );
        let only = text(&["checks"], false).unwrap();
        assert!(
            only.contains("checks/t.txt") && !only.contains("a.txt"),
            "{only}"
        );
        let nothing = text(&["missing/"], true).unwrap_err().to_string();
        assert!(
            nothing.contains("the pathspec selected nothing"),
            "{nothing}"
        );
        assert!(text(&[""], true).is_err());
    }

    #[test]
    fn names_one_file_system_entry_cannot_hold_are_refused_naming_both() {
        // PROD L643: `ETH Zürich.svg` as NFC and as NFD is two names in Git and one on APFS,
        // and the launch failed with "File exists (os error 17)" and no path.
        let (nfc, nfd) = ("ETH Z\u{fc}rich.svg", "ETH Zu\u{308}rich.svg");
        for (names, reason) in [
            ([nfc, nfd], "Unicode normalization"),
            (["docs/Readme.md", "docs/README.md"], "letter case"),
            (["Docs/a.md", "docs/b.md"], "letter case"),
        ] {
            let folder = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(folder.path()).unwrap();
            let tree = tree_of(&root, &names);
            let target = tempfile::tempdir().unwrap();
            match Repository::open(&root)
                .unwrap()
                .materialize(&tree, target.path())
            {
                // A file system that keeps both spellings holds both.
                Ok(()) => {
                    let found = walk(target.path());
                    assert_eq!(found.len(), 2, "{names:?}: {found:?}");
                }
                Err(error) => {
                    let text = error.to_string();
                    for name in names {
                        let leaf = name.rsplit('/').next().unwrap();
                        assert!(
                            text.contains(leaf),
                            "{names:?}: the error names {leaf}: {text}"
                        );
                    }
                    assert!(text.contains(reason), "{names:?}: {text}");
                    assert!(text.contains("same file"), "{text}");
                }
            }
        }
    }

    fn walk(directory: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                found.extend(walk(&path));
            } else {
                found.push(path);
            }
        }
        found
    }

    /// Write `text` to `name` and commit it.
    fn commit_file(root: &Path, name: &str, text: &str) {
        fs::write(root.join(name), text).unwrap();
        sh(root, &["add", "."]);
        sh(root, &["commit", "-q", "-m", name]);
    }

    #[test]
    fn a_squash_or_rebase_merged_branch_merges_to_nothing_and_unmerged_work_does_not() {
        let folder = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(folder.path()).unwrap();
        sh(&root, &["init", "-q", "-b", "main"]);
        commit_file(&root, "a.txt", "1\n2\n3\n");
        // Two commits on `squashed` and on `rebased`, and one on `wip`.
        for branch in ["squashed", "rebased", "wip"] {
            sh(&root, &["switch", "-q", "-c", branch, "main"]);
            commit_file(&root, &format!("{branch}.txt"), "x\n");
            if branch != "wip" {
                commit_file(&root, &format!("{branch}-more.txt"), "y\n");
            }
        }
        sh(&root, &["switch", "-q", "main"]);
        sh(&root, &["merge", "--squash", "squashed"]);
        sh(&root, &["commit", "-q", "-m", "squash squashed"]);
        sh(&root, &["cherry-pick", "rebased~1", "rebased"]);
        commit_file(&root, "later.txt", "main moved on\n");
        let view = Repository::open(&root).unwrap();
        for branch in ["squashed", "rebased"] {
            assert!(
                !view.is_ancestor(branch, "main").unwrap(),
                "{branch} is not an ancestor: its commits were rewritten"
            );
            assert!(
                view.merges_to_nothing("main", branch).unwrap(),
                "{branch} is already in main"
            );
        }
        assert!(!view.merges_to_nothing("main", "wip").unwrap());
        // The default branch rewrote what the branch changed: a merge conflicts.
        sh(&root, &["switch", "-q", "-c", "clash", "main~1"]);
        commit_file(&root, "a.txt", "1\nbranch\n3\n");
        sh(&root, &["switch", "-q", "main"]);
        commit_file(&root, "a.txt", "1\nmain\n3\n");
        // A view keeps the tree of a ref it was asked about: main moved, so look again.
        let view = Repository::open(&root).unwrap();
        assert!(!view.merges_to_nothing("main", "clash").unwrap());
        // A branch main already contains adds nothing.
        assert!(view.merges_to_nothing("main", "main~1").unwrap());
        // One question lists every branch main already holds, and the facts carry their tips.
        let merged = view.merged_into("refs/heads/main").unwrap();
        assert!(merged.contains("refs/heads/main"));
        for unmerged in ["wip", "squashed", "rebased", "clash"] {
            assert!(
                !merged.contains(&format!("refs/heads/{unmerged}")),
                "{unmerged}"
            );
        }
        let tips = view.facts(false).unwrap().tips;
        assert_eq!(tips["refs/heads/wip"], view.commit("wip").unwrap());
        assert_eq!(tips.len(), 5, "{tips:?}");
        // A name that is no commit is never contained.
        assert!(
            !view
                .merges_to_nothing("main", "no-such-branch")
                .unwrap_or(false)
        );
    }

    #[test]
    fn what_a_command_would_discard_is_read_from_the_checkout() {
        let folder = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(folder.path()).unwrap();
        sh(&root, &["init", "-q", "-b", "main"]);
        fs::write(root.join(".gitignore"), "out/\n").unwrap();
        fs::write(root.join("a.txt"), "1\n").unwrap();
        sh(&root, &["add", "."]);
        sh(&root, &["commit", "-q", "-m", "one"]);
        let view = Repository::open(&root).unwrap();
        let risk = |risk: AtRisk| view.work_at_risk(&risk).unwrap();
        let nothing = |paths: &[&str]| paths.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>();
        assert!(risk(AtRisk::Uncommitted { paths: vec![] }).is_none());
        assert!(
            risk(AtRisk::Untracked {
                paths: vec![],
                ignored: true
            })
            .is_none()
        );
        assert!(risk(AtRisk::Stash).is_none());
        assert!(
            risk(AtRisk::Rewound {
                target: "HEAD".into()
            })
            .is_none()
        );
        // An edit, an untracked file and an ignored one.
        fs::write(root.join("a.txt"), "2\n").unwrap();
        fs::write(root.join("new.txt"), "x\n").unwrap();
        fs::create_dir(root.join("out")).unwrap();
        fs::write(root.join("out/o"), "x\n").unwrap();
        assert!(risk(AtRisk::Uncommitted { paths: vec![] }).is_some());
        assert!(
            risk(AtRisk::Uncommitted {
                paths: nothing(&["other"])
            })
            .is_none()
        );
        assert!(
            risk(AtRisk::Untracked {
                paths: nothing(&["new.txt"]),
                ignored: false
            })
            .is_some()
        );
        assert!(
            risk(AtRisk::Untracked {
                paths: nothing(&["out"]),
                ignored: false
            })
            .is_none()
        );
        assert!(
            risk(AtRisk::Untracked {
                paths: nothing(&["out"]),
                ignored: true
            })
            .is_some()
        );
        // Commits only the branch has, and the stash.
        sh(&root, &["stash", "push", "-q", "-u"]);
        assert!(risk(AtRisk::Stash).is_some());
        sh(&root, &["switch", "-q", "-c", "topic"]);
        fs::write(root.join("b.txt"), "b\n").unwrap();
        sh(&root, &["add", "."]);
        sh(&root, &["commit", "-q", "-m", "two"]);
        sh(&root, &["switch", "-q", "main"]);
        assert!(
            risk(AtRisk::Unmerged {
                branch: "topic".into()
            })
            .is_some()
        );
        assert!(
            risk(AtRisk::Unmerged {
                branch: "absent".into()
            })
            .is_none()
        );
        sh(&root, &["branch", "backup", "topic"]);
        assert!(
            risk(AtRisk::Unmerged {
                branch: "topic".into()
            })
            .is_none()
        );
        sh(&root, &["merge", "-q", "--ff-only", "topic"]);
        assert!(
            risk(AtRisk::Rewound {
                target: "HEAD~1".into()
            })
            .is_none(),
            "backup keeps it"
        );
        sh(&root, &["branch", "-D", "backup"]);
        sh(&root, &["branch", "-D", "topic"]);
        assert!(
            risk(AtRisk::Rewound {
                target: "HEAD~1".into()
            })
            .is_some()
        );
        assert!(
            view.work_at_risk(&AtRisk::Rewound {
                target: "--all".into()
            })
            .is_err()
        );
        assert!(
            risk(AtRisk::Rewound {
                target: "no-such-revision".into()
            })
            .is_none()
        );
    }

    #[test]
    fn a_checkout_and_its_branch_are_read_without_running_git() {
        let folder = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(folder.path()).unwrap();
        let git_dir = root.join("main/.git");
        fs::create_dir_all(git_dir.join("worktrees/linked")).unwrap();
        fs::create_dir_all(root.join("main/src/deep")).unwrap();
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/task/x\n").unwrap();
        let found = locate(&root.join("main/src/deep")).unwrap();
        assert_eq!(found.root, root.join("main"));
        assert_eq!(found.branch.as_deref(), Some("task/x"));
        // A linked worktree names its own directory in a `.git` file.
        fs::create_dir_all(root.join("linked/src")).unwrap();
        fs::write(
            root.join("linked/.git"),
            format!("gitdir: {}\n", git_dir.join("worktrees/linked").display()),
        )
        .unwrap();
        fs::write(
            git_dir.join("worktrees/linked/HEAD"),
            "ref: refs/heads/other\n",
        )
        .unwrap();
        assert_eq!(
            locate(&root.join("linked/src")).unwrap().branch.as_deref(),
            Some("other")
        );
        // A detached head has no branch; a layout this does not know is not guessed.
        fs::write(git_dir.join("HEAD"), format!("{}\n", "a".repeat(40))).unwrap();
        assert_eq!(locate(&root.join("main")).unwrap().branch, None);
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/.invalid\n").unwrap();
        assert!(locate(&root.join("main")).is_none());
        fs::write(git_dir.join("HEAD"), "garbage").unwrap();
        assert!(locate(&root.join("main")).is_none());
        assert!(locate(&root.join("missing")).is_none());
    }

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
    fn a_variant_adds_a_new_file_and_replaces_an_existing_one() {
        let scratch = tempfile::tempdir().unwrap();
        let repo = scratch.path();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        fs::write(repo.join("kept.txt"), "kept\n").unwrap();
        git(&["add", "-A"]);
        let tree = git(&["write-tree"]);
        let added = variant_tree(repo, &tree, "tests/new.sh", b"false\n").unwrap();
        let replaced = variant_tree(repo, &added, "kept.txt", b"changed\n").unwrap();
        let show = |tree: &str, path: &str| git(&["show", &format!("{tree}:{path}")]);
        assert_eq!(show(&added, "tests/new.sh"), "false");
        assert_eq!(show(&replaced, "kept.txt"), "changed");
        assert_eq!(show(&replaced, "tests/new.sh"), "false");
        assert_eq!(
            show(&tree, "kept.txt"),
            "kept",
            "the original tree is untouched"
        );
    }

    #[test]
    fn a_snapshot_keeps_symbolic_links_as_links_without_following_them() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let scratch = tempfile::tempdir().unwrap();
        let repo = scratch.path().join("repo");
        fs::create_dir_all(repo.join("scripts")).unwrap();
        fs::create_dir_all(repo.join("skills/plan/scripts")).unwrap();
        fs::write(repo.join("scripts/haydn"), "#!/bin/sh\n").unwrap();
        fs::set_permissions(
            repo.join("scripts/haydn"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            "../../../scripts/haydn",
            repo.join("skills/plan/scripts/haydn"),
        )
        .unwrap();
        // A link out of the tree is kept as written, as Git checks it out.
        std::os::unix::fs::symlink("/etc/hosts", repo.join("outside")).unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        let tree = git(&["write-tree"]);
        let view = GitRepositories.open(&repo).unwrap();
        let target = scratch.path().join("snapshot");
        fs::create_dir(&target).unwrap();
        view.materialize(&tree, &target).unwrap();

        let linked = target.join("skills/plan/scripts/haydn");
        assert!(fs::symlink_metadata(&linked).unwrap().is_symlink());
        assert_eq!(
            fs::read_link(&linked).unwrap(),
            Path::new("../../../scripts/haydn")
        );
        assert_eq!(fs::read_to_string(&linked).unwrap(), "#!/bin/sh\n");
        let mode = fs::metadata(target.join("scripts/haydn")).unwrap().mode();
        assert_eq!(mode & 0o777, 0o755);
        assert_eq!(
            fs::read_link(target.join("outside")).unwrap(),
            Path::new("/etc/hosts")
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
