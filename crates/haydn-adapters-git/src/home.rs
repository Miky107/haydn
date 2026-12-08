//! A project's home: the Git repository Haydn manages beside the operator's
//! other state, and the composition of a run's snapshot from the project's
//! tree and that home (ADR 0071).
//!
//! The home is read in three ways. A snapshot of a reference takes the home
//! as its last commit recorded it, so a pinned policy never moves under a
//! run. A snapshot of the working copy takes the home's working files, so an
//! edit there is a proposal, as an edit to `.haydn.toml` in the checkout was.
//! `REF::home=COMMIT` pins one commit. All three write the composed tree into
//! the project's object store; no file in the project's checkout is touched.

use haydn_adapters_system::pathfs;
use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use haydn_adapters_system::config;
use haydn_core::{
    Result,
    home::{self, KeySource, Project, ProjectKey},
};

use super::{Repository, git, git_unless, git_with, validate_object};

/// `REF::home=working` composes the home's working files; `REF::home=COMMIT`
/// the files of that commit of the home; a plain `REF` the home's last commit.
pub const HOME_SELECTOR: &str = "::home=";
/// What a reference's home part names for the home's working files.
pub const WORKING: &str = "working";

const FILE_LIMIT: usize = 4 * 1024 * 1024;
const FILES_LIMIT: usize = 512;
const IDENTITY: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "Haydn"),
    ("GIT_AUTHOR_EMAIL", "haydn@localhost"),
    ("GIT_COMMITTER_NAME", "Haydn"),
    ("GIT_COMMITTER_EMAIL", "haydn@localhost"),
];

/// One file of a home, by its path in the home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeFile {
    pub path: String,
    pub bytes: Vec<u8>,
    pub executable: bool,
}

/// A project's home on this device. Naming one creates nothing.
#[derive(Debug, Clone)]
pub struct Home {
    pub directory: PathBuf,
    pub key: ProjectKey,
    pub name: String,
    root: PathBuf,
}

/// The homes this process found, one per repository root.
static HOMES: std::sync::Mutex<Vec<Home>> = std::sync::Mutex::new(Vec::new());

/// The home another clone of this project made, whatever it called itself.
fn sharing(repos: &Path, key: &ProjectKey) -> Option<PathBuf> {
    let suffix = format!("-{}", key.key);
    let mut found: Vec<PathBuf> = pathfs::read_dir(repos)
        .ok()?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(&suffix))
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    found.sort();
    found.into_iter().next()
}

impl Repository {
    /// The home of this repository's project, found once per process: the
    /// project key names it, and a process does not rewrite the history the
    /// key comes from.
    pub fn home(&self) -> Result<Home> {
        if let Some(home) = HOMES
            .lock()
            .ok()
            .and_then(|known| known.iter().find(|home| home.root == self.root).cloned())
        {
            return Ok(home);
        }
        let home = self.find_home()?;
        if let Ok(mut known) = HOMES.lock() {
            known.push(home.clone());
        }
        Ok(home)
    }

    fn find_home(&self) -> Result<Home> {
        let common = self.common_dir()?;
        let name = home::project_name(&common);
        let key = self.project_key(&common)?;
        let repos = config::data_dir()?.join("repos");
        let mut directory = repos.join(key.directory(&name));
        if key.source == KeySource::RootCommit && !directory.exists() {
            // A clone made under another name is the same project: the key
            // names it, and the name is only for people.
            if let Some(shared) = sharing(&repos, &key) {
                directory = shared;
            }
        }
        if key.source == KeySource::RootCommit && !directory.exists() {
            // The project had no commit, or no complete history, when its home
            // was made. Its home keeps its policy and notes under the new key.
            let earlier = ProjectKey::derive(&[], true, &common);
            let earlier = repos.join(earlier.directory(&name));
            if earlier.is_dir() {
                pathfs::rename(&earlier, &directory)?;
            }
        }
        Ok(Home {
            directory,
            key,
            name,
            root: self.root.clone(),
        })
    }

    pub(super) fn common_dir(&self) -> Result<PathBuf> {
        let common = git(&self.root, &["rev-parse", "--git-common-dir"], 64 * 1024)?;
        let common = String::from_utf8(common)?;
        Ok(pathfs::canonicalize(
            self.root.join(common.trim_end_matches('\n')),
        )?)
    }

    /// The root commit's hash identifies the project in every clone. The
    /// answer is kept beside the homes and checked against HEAD each time.
    fn project_key(&self, common: &Path) -> Result<ProjectKey> {
        let cache = config::data_dir()?
            .join("keys")
            .join(home::directory_digest(common));
        if let Ok(key) = pathfs::read_to_string(&cache) {
            let key = key.trim();
            // A rewritten history leaves the old root in the object store and
            // the cache; the key stands only while HEAD still descends from it.
            let current = validate_object(key).is_ok()
                && git_unless(
                    &self.root,
                    &["merge-base", "--is-ancestor", key, "HEAD"],
                    64,
                    Some(1),
                )
                .is_ok_and(|reached| reached.is_some());
            if current {
                return Ok(ProjectKey {
                    key: key.to_owned(),
                    source: KeySource::RootCommit,
                });
            }
        }
        let shallow = git(&self.root, &["rev-parse", "--is-shallow-repository"], 64)?;
        let complete = String::from_utf8(shallow)?.trim() == "false";
        let roots = git_unless(
            &self.root,
            &["rev-list", "--max-parents=0", "HEAD"],
            1024 * 1024,
            Some(128),
        )?
        .map(|output| {
            String::from_utf8(output).map(|text| text.lines().map(str::to_owned).collect())
        })
        .transpose()?
        .unwrap_or_else(Vec::new);
        let key = ProjectKey::derive(&roots, complete, common);
        if key.source == KeySource::RootCommit {
            // A home is a convenience; a data directory that cannot be written
            // costs only the time of walking again.
            if let Some(parent) = cache.parent() {
                let _ =
                    pathfs::create_dir_all(parent).and_then(|()| pathfs::write(&cache, &key.key));
            }
        }
        Ok(key)
    }

    /// Every path of HEAD and of the checkout that Haydn once read from the
    /// repository.
    pub fn legacy_files(&self) -> Result<Vec<String>> {
        let listed = git(
            &self.root,
            &[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
            ],
            16 * 1024 * 1024,
        )?;
        let mut files: Vec<String> = listed
            .split(|byte| *byte == 0)
            .filter_map(|name| std::str::from_utf8(name).ok())
            .filter(|path| home::is_legacy(path) && self.root.join(path).is_file())
            .map(str::to_owned)
            .collect();
        files.sort();
        files.dedup();
        Ok(files)
    }

    /// The bytes of one legacy file as the checkout has it.
    pub fn read_legacy(&self, path: &str) -> Result<Vec<u8>> {
        if !home::is_legacy(path) {
            return Err(format!("{path} is not a file Haydn once read from a repository").into());
        }
        let file = self.root.join(path);
        if pathfs::metadata(&file)?.len() > FILE_LIMIT as u64 {
            return Err(format!("{path} is larger than 4 MiB").into());
        }
        Ok(pathfs::read(file)?)
    }

    /// The tree `tree` carries in a snapshot: its own files, none of the
    /// legacy ones, the home's files where the snapshot places them, and the
    /// commit of the home they came from (`none` without one) as the pin.
    fn compose(&self, tree: &str, files: &[HomeFile], commit: Option<&str>) -> Result<String> {
        let key = composition_key(&self.root, tree, files, commit);
        if let Some(written) = remembered_composition(&key) {
            return Ok(written);
        }
        let written = self.compose_uncached(tree, files, commit)?;
        remember_composition(key, &written);
        Ok(written)
    }

    fn compose_uncached(
        &self,
        tree: &str,
        files: &[HomeFile],
        commit: Option<&str>,
    ) -> Result<String> {
        let names = git(
            &self.root,
            &["ls-tree", "-rz", "--name-only", "--full-tree", tree],
            16 * 1024 * 1024,
        )?;
        let legacy: Vec<&[u8]> = names
            .split(|byte| *byte == 0)
            .filter(|name| std::str::from_utf8(name).is_ok_and(home::is_legacy))
            .collect();
        let scratch = tempfile::tempdir()?;
        let index = scratch.path().join("index");
        let environment = [("GIT_INDEX_FILE", index.as_os_str())];
        git_with(&self.root, &["read-tree", tree], &environment, None, 4096)?;
        if !legacy.is_empty() {
            let mut input = Vec::new();
            for name in legacy {
                input.extend_from_slice(name);
                input.push(0);
            }
            git_with(
                &self.root,
                &["update-index", "--force-remove", "-z", "--stdin"],
                &environment,
                Some(input),
                4096,
            )?;
        }
        let marker = HomeFile {
            path: String::new(),
            bytes: format!("{}\n", commit.unwrap_or("none")).into_bytes(),
            executable: false,
        };
        let placed: Vec<(String, &HomeFile)> = files
            .iter()
            .filter_map(|file| Some((home::placement(&file.path)?, file)))
            .chain([(home::MARKER.to_owned(), &marker)])
            .collect();
        let blobs = hash_blobs(
            &self.root,
            &placed
                .iter()
                .map(|(_, file)| file.bytes.as_slice())
                .collect::<Vec<_>>(),
        )?;
        let mut input = Vec::new();
        for ((path, file), blob) in placed.iter().zip(&blobs) {
            let mode = if file.executable { "100755" } else { "100644" };
            input.extend_from_slice(format!("{mode} {blob}\t{path}").as_bytes());
            input.push(0);
        }
        git_with(
            &self.root,
            &["update-index", "--add", "-z", "--index-info"],
            &environment,
            Some(input),
            4096,
        )?;
        let written = git_with(&self.root, &["write-tree"], &environment, None, 4096)?;
        let written = String::from_utf8(written)?.trim().to_owned();
        validate_object(&written)?;
        Ok(written)
    }

    /// Whether `tree` is a snapshot Haydn composed: the same tree comes back
    /// from its own project files and the home commit its marker names. A
    /// repository's own files cannot forge one.
    fn composed(&self, home: &Home, tree: &str) -> Result<bool> {
        let marker = format!("{tree}:{}", home::MARKER);
        let Some(pin) = git_unless(&self.root, &["cat-file", "blob", &marker], 4096, Some(128))?
        else {
            return Ok(false);
        };
        let pin = String::from_utf8(pin)?.trim().to_owned();
        let files = match pin.as_str() {
            "none" => Vec::new(),
            commit if validate_object(commit).is_ok() => match home.committed_files(commit) {
                Ok(files) => files,
                Err(_) => return Ok(false),
            },
            _ => return Ok(false),
        };
        let commit = (pin != "none").then_some(pin.as_str());
        Ok(self.compose(tree, &files, commit)? == tree)
    }

    /// The project's own part of `tree`: a snapshot without the home's files
    /// and its marker. A tree that is no snapshot is its project's already. It
    /// is the tree a commit has, for comparing a snapshot with history.
    pub(super) fn project_tree(&self, tree: &str) -> Result<String> {
        let marker = format!("{tree}:{}", home::MARKER);
        let Some(pin) = git_unless(&self.root, &["cat-file", "blob", &marker], 4096, Some(128))?
        else {
            return Ok(tree.to_owned());
        };
        let pin = String::from_utf8(pin)?.trim().to_owned();
        let mut paths = vec![home::MARKER.to_owned()];
        if validate_object(&pin).is_ok()
            && let Ok(files) = self.home()?.committed_files(&pin)
        {
            paths.extend(files.iter().filter_map(|file| home::placement(&file.path)));
        }
        let scratch = tempfile::tempdir()?;
        let index = scratch.path().join("index");
        let environment = [("GIT_INDEX_FILE", index.as_os_str())];
        git_with(&self.root, &["read-tree", tree], &environment, None, 4096)?;
        let mut input = Vec::new();
        for path in paths {
            input.extend_from_slice(path.as_bytes());
            input.push(0);
        }
        git_with(
            &self.root,
            &["update-index", "--force-remove", "-z", "--stdin"],
            &environment,
            Some(input),
            4096,
        )?;
        let written = git_with(&self.root, &["write-tree"], &environment, None, 4096)?;
        let written = String::from_utf8(written)?.trim().to_owned();
        validate_object(&written)?;
        Ok(written)
    }

    /// `tree`'s snapshot with the home part a reference names. A tree that is
    /// already a snapshot stays as it is.
    pub(super) fn snapshot(&self, tree: &str, home_part: Option<&str>) -> Result<String> {
        self.snapshot_in(&self.home()?, tree, home_part)
    }

    /// `subject` as a tree that carries the home's working files: the one
    /// environment and policy every check of a project is made in, whether it
    /// runs the working copy, a seeded fault or the run's base. A subject
    /// that names a home part itself (`REF::home=COMMIT`) keeps it.
    pub fn with_working_home(&self, subject: &str) -> Result<String> {
        use haydn_core::repository::RepositoryView as _;
        let tree = self.tree(subject)?;
        if split_reference(subject).1.is_some() {
            return Ok(tree);
        }
        self.rehome_in(&self.home()?, &tree)
    }

    fn rehome_in(&self, home: &Home, tree: &str) -> Result<String> {
        let project = self.project_tree(tree)?;
        self.snapshot_in(home, &project, Some(WORKING))
    }

    fn snapshot_in(&self, home: &Home, tree: &str, home_part: Option<&str>) -> Result<String> {
        if home_part.is_none() && self.composed(home, tree)? {
            return Ok(tree.to_owned());
        }
        let commit = match home_part {
            Some(WORKING) => home.working_commit()?,
            Some(commit) => Some(commit.to_owned()),
            None => home.policy_commit()?,
        };
        let files = match &commit {
            Some(commit) => home.committed_files(commit)?,
            None => Vec::new(),
        };
        self.compose(tree, &files, commit.as_deref())
    }
}

/// A reference and the home part it names, when it names one.
pub(super) fn split_reference(reference: &str) -> (&str, Option<&str>) {
    match reference.rsplit_once(HOME_SELECTOR) {
        Some((project, home)) => (project, Some(home)),
        None => (reference, None),
    }
}

impl Home {
    pub fn exists(&self) -> bool {
        self.directory.join(".git").exists()
    }

    /// Make the home a repository with a first commit, and record the
    /// project on this device. It changes nothing when the home exists.
    pub fn ensure(&self) -> Result<()> {
        if !self.exists() {
            init_repository(&self.directory)?;
            pathfs::write(self.directory.join(".gitignore"), "project.toml\n")?;
            commit_paths(
                &self.directory,
                &[".gitignore".to_owned()],
                "chore: start the project's home",
            )?;
        }
        let project = Project {
            name: self.name.clone(),
            key_source: self.key.source,
            root: self.root.display().to_string(),
        };
        let text = toml::to_string(&project)?;
        let file = self.directory.join(home::PROJECT_FILE);
        if pathfs::read_to_string(&file).ok().as_deref() != Some(text.as_str()) {
            pathfs::write(file, text)?;
        }
        Ok(())
    }

    /// The commit the home's HEAD names, when the home has commits.
    pub fn head(&self) -> Result<Option<String>> {
        if !self.exists() {
            return Ok(None);
        }
        head_commit(&self.directory)
    }

    /// The commit that last changed a file the snapshot carries: the policy a
    /// snapshot pins. Notes and the ratchet are recorded in the home too, and
    /// moving the pin for each would invalidate every receipt.
    pub fn policy_commit(&self) -> Result<Option<String>> {
        if self.head()?.is_none() {
            return Ok(None);
        }
        let mut arguments = vec!["rev-list", "-1", "HEAD", "--", "."];
        let excluded: Vec<String> = home::STATE_FILES
            .iter()
            .map(|name| format!(":(exclude){name}"))
            .collect();
        arguments.extend(excluded.iter().map(String::as_str));
        let output = git(&self.directory, &arguments, 4096)?;
        let commit = String::from_utf8(output)?.trim().to_owned();
        Ok((!commit.is_empty()).then_some(commit))
    }

    /// The files of `commit` of the home. A home that does not exist, or has
    /// no such commit while it is `HEAD`, has no files.
    pub fn committed_files(&self, commit: &str) -> Result<Vec<HomeFile>> {
        if !self.exists() {
            if commit == "HEAD" {
                return Ok(Vec::new());
            }
            return Err("the project has no home yet".into());
        }
        if commit != "HEAD" {
            validate_object(commit)?;
        }
        // A commit's id names its tree for good; HEAD is read each time.
        let known = (commit != "HEAD")
            .then(|| COMMIT_TREES.lock().ok())
            .flatten()
            .and_then(|known| {
                known
                    .iter()
                    .find(|(id, _)| id == commit)
                    .map(|(_, tree)| tree.clone())
            });
        if let Some(files) = known.as_deref().and_then(remembered_files) {
            return Ok(files);
        }
        let revision = format!("{commit}^{{tree}}");
        let Some(tree) = git_unless(
            &self.directory,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &revision,
            ],
            4096,
            Some(1),
        )?
        else {
            if commit == "HEAD" {
                return Ok(Vec::new());
            }
            return Err(format!("the home has no commit {commit}").into());
        };
        let tree = String::from_utf8(tree)?.trim().to_owned();
        if commit != "HEAD"
            && let Ok(mut known) = COMMIT_TREES.lock()
            && !known.iter().any(|(id, _)| id == commit)
        {
            known.push((commit.to_owned(), tree.clone()));
        }
        if let Some(files) = remembered_files(&tree) {
            return Ok(files);
        }
        let listed = git(
            &self.directory,
            &["ls-tree", "-rz", "--full-tree", &tree],
            4 * 1024 * 1024,
        )?;
        let mut entries = Vec::new();
        for record in listed.split(|byte| *byte == 0).filter(|r| !r.is_empty()) {
            let record = std::str::from_utf8(record)?;
            let (meta, path) = record.split_once('\t').ok_or("invalid home tree record")?;
            let fields: Vec<_> = meta.split(' ').collect();
            let [mode, "blob", object] = fields.as_slice() else {
                continue;
            };
            if !matches!(*mode, "100644" | "100755") {
                continue;
            }
            if entries.len() == FILES_LIMIT {
                return Err("the home has too many files".into());
            }
            validate_object(object)?;
            entries.push((path, *object, *mode == "100755"));
        }
        let objects: Vec<&str> = entries.iter().map(|(_, object, _)| *object).collect();
        let contents = read_blobs(&self.directory, &objects)?;
        let files: Vec<HomeFile> = entries
            .into_iter()
            .zip(contents)
            .map(|((path, _, executable), bytes)| HomeFile {
                path: path.to_owned(),
                bytes,
                executable,
            })
            .collect();
        remember_files(&tree, &files);
        Ok(files)
    }

    /// The files the home has on disk, committed or not.
    pub fn working_files(&self) -> Result<Vec<HomeFile>> {
        let mut files = Vec::new();
        if self.directory.is_dir() {
            walk(&self.directory, "", &mut files)?;
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(files)
    }

    /// The paths the snapshot carries, in the working files or the last commit.
    fn placed_paths(&self) -> Result<Vec<String>> {
        let mut paths: Vec<String> = self
            .working_files()?
            .into_iter()
            .map(|file| file.path)
            .chain(self.committed_files("HEAD")?.into_iter().map(|f| f.path))
            .filter(|path| home::placement(path).is_some())
            .collect();
        paths.sort();
        paths.dedup();
        Ok(paths)
    }

    /// A commit of the working policy files, for a snapshot to pin: the last
    /// commit when they match it, else a commit no ref names. Nothing is
    /// recorded as adopted. A home that does not exist has none.
    pub fn working_commit(&self) -> Result<Option<String>> {
        if !self.exists() {
            return Ok(None);
        }
        let head = self.head()?;
        let tree = stage(&self.directory, &self.placed_paths()?, head.as_deref())?;
        match &head {
            Some(head) if tree_of(&self.directory, head)? == tree => self.policy_commit(),
            _ => Ok(Some(commit_tree(
                &self.directory,
                &tree,
                head.as_deref(),
                "proposal: the policy files as they are",
                false,
            )?)),
        }
    }

    /// Record the working policy files as one commit: the adoption of what
    /// they now say. Files the snapshot does not carry, such as notes, are
    /// left as they are. Returns the commit, or `None` when nothing differs.
    pub fn adopt(&self, message: &str) -> Result<Option<String>> {
        self.ensure()?;
        commit_paths(&self.directory, &self.placed_paths()?, message)
    }

    /// Record one working file, such as the notes, as its own commit.
    pub fn record(&self, path: &str, message: &str) -> Result<Option<String>> {
        self.ensure()?;
        commit_paths(&self.directory, &[path.to_owned()], message)
    }

    /// Write one file of the home, creating its directories. The home is
    /// private to its operator.
    pub fn write(&self, path: &str, bytes: &[u8]) -> Result<()> {
        haydn_core::repository::validate_path(path)?;
        self.ensure()?;
        let file = self.directory.join(path);
        if let Some(parent) = file.parent() {
            pathfs::create_dir_all(parent)?;
        }
        pathfs::write(file, bytes)?;
        Ok(())
    }

    /// The text of one file of the home, when it exists.
    pub fn read(&self, path: &str) -> Result<Option<String>> {
        haydn_core::repository::validate_path(path)?;
        match pathfs::read(self.directory.join(path)) {
            Ok(bytes) if bytes.len() <= FILE_LIMIT => Ok(Some(String::from_utf8(bytes)?)),
            Ok(_) => Err(format!("{path} is larger than 4 MiB").into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

fn walk(base: &Path, relative: &str, files: &mut Vec<HomeFile>) -> Result<()> {
    for entry in pathfs::read_dir(base.join(relative))? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if relative.is_empty() && name == ".git" {
            continue;
        }
        let path = if relative.is_empty() {
            name.to_owned()
        } else {
            format!("{relative}/{name}")
        };
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(base, &path, files)?;
        } else if kind.is_file() {
            if files.len() == FILES_LIMIT {
                return Err("the home has too many files".into());
            }
            let metadata = entry.metadata()?;
            if metadata.len() > FILE_LIMIT as u64 {
                return Err(format!("{path} is larger than 4 MiB").into());
            }
            files.push(HomeFile {
                bytes: pathfs::read(entry.path())?,
                executable: metadata.permissions().mode() & 0o111 != 0,
                path,
            });
        }
    }
    Ok(())
}

/// Make `directory` a Git repository whose first branch is `main`.
pub fn init_repository(directory: &Path) -> Result<()> {
    pathfs::create_private_dir(directory, true)?;
    git(directory, &["init", "-q"], 4096)?;
    git(
        directory,
        &["symbolic-ref", "HEAD", "refs/heads/main"],
        4096,
    )?;
    Ok(())
}

fn head_commit(directory: &Path) -> Result<Option<String>> {
    Ok(git_unless(
        directory,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        4096,
        Some(1),
    )?
    .map(|output| String::from_utf8(output).map(|text| text.trim().to_owned()))
    .transpose()?)
}

/// The tree that `parent`'s tree becomes when exactly `paths` of the working
/// files of the repository at `directory` replace their entries; a path that
/// is gone is a removal. The objects are written to the repository and its
/// index and refs stay as they are.
fn stage(directory: &Path, paths: &[String], parent: Option<&str>) -> Result<String> {
    let scratch = tempfile::tempdir()?;
    let index = scratch.path().join("index");
    let environment: Vec<(&str, &OsStr)> = vec![("GIT_INDEX_FILE", index.as_os_str())];
    if let Some(parent) = parent {
        git_with(directory, &["read-tree", parent], &environment, None, 4096)?;
    }
    let mut present = Vec::new();
    let mut removed = Vec::new();
    for path in paths {
        haydn_core::repository::validate_path(path)?;
        let file = directory.join(path);
        if file.is_file() {
            let bytes = pathfs::read(&file)?;
            if bytes.len() > FILE_LIMIT {
                return Err(format!("{path} is larger than 4 MiB").into());
            }
            let mode = if pathfs::metadata(&file)?.permissions().mode() & 0o111 != 0 {
                "100755"
            } else {
                "100644"
            };
            present.push((path, mode, bytes));
        } else {
            removed.extend_from_slice(path.as_bytes());
            removed.push(0);
        }
    }
    let blobs = hash_blobs(
        directory,
        &present
            .iter()
            .map(|(_, _, bytes)| bytes.as_slice())
            .collect::<Vec<_>>(),
    )?;
    if !present.is_empty() {
        let mut input = Vec::new();
        for ((path, mode, _), blob) in present.iter().zip(&blobs) {
            input.extend_from_slice(format!("{mode} {blob}\t{path}").as_bytes());
            input.push(0);
        }
        git_with(
            directory,
            &["update-index", "--add", "-z", "--index-info"],
            &environment,
            Some(input),
            4096,
        )?;
    }
    if !removed.is_empty() {
        git_with(
            directory,
            &["update-index", "--force-remove", "-z", "--stdin"],
            &environment,
            Some(removed),
            4096,
        )?;
    }
    let tree = git_with(directory, &["write-tree"], &environment, None, 4096)?;
    let tree = String::from_utf8(tree)?.trim().to_owned();
    validate_object(&tree)?;
    Ok(tree)
}

/// Write each of `blobs` to the object store of the repository at
/// `directory` with one Git process, and return their ids in order. Hashed
/// as stored, with no filter, as `hash-object --stdin` hashes.
fn hash_blobs(directory: &Path, blobs: &[&[u8]]) -> Result<Vec<String>> {
    if blobs.is_empty() {
        return Ok(Vec::new());
    }
    let scratch = tempfile::tempdir()?;
    let mut paths = Vec::new();
    for (number, bytes) in blobs.iter().enumerate() {
        let path = scratch.path().join(number.to_string());
        pathfs::write(&path, bytes)?;
        paths.extend_from_slice(path.as_os_str().as_encoded_bytes());
        paths.push(b'\n');
    }
    let ids = git_with(
        directory,
        &["hash-object", "-w", "--no-filters", "--stdin-paths"],
        &[],
        Some(paths),
        80 * blobs.len() + 64,
    )?;
    let ids: Vec<String> = String::from_utf8(ids)?.lines().map(str::to_owned).collect();
    if ids.len() != blobs.len() {
        return Err(format!("git hashed {} of {} files", ids.len(), blobs.len()).into());
    }
    for id in &ids {
        validate_object(id)?;
    }
    Ok(ids)
}

/// The contents of each blob of `objects` in the repository at `directory`,
/// in order, read with one Git process. A blob over 4 MiB is refused.
fn read_blobs(directory: &Path, objects: &[&str]) -> Result<Vec<Vec<u8>>> {
    if objects.is_empty() {
        return Ok(Vec::new());
    }
    let mut input = Vec::new();
    for object in objects {
        input.extend_from_slice(object.as_bytes());
        input.push(b'\n');
    }
    let output = git_with(
        directory,
        &["cat-file", "--batch"],
        &[],
        Some(input),
        objects.len() * (FILE_LIMIT + 128),
    )?;
    let mut rest = output.as_slice();
    let mut contents = Vec::with_capacity(objects.len());
    for object in objects {
        let end = rest
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or("git cat-file ended early")?;
        let header = std::str::from_utf8(&rest[..end])?;
        let size = match header.split(' ').collect::<Vec<_>>().as_slice() {
            [id, "blob", size] if id == object => size.parse::<usize>()?,
            _ => return Err(format!("git cat-file could not read {object}: {header}").into()),
        };
        if size > FILE_LIMIT {
            return Err(format!("{object} is larger than 4 MiB").into());
        }
        let body = rest
            .get(end + 1..end + 1 + size)
            .ok_or("git cat-file ended early")?;
        contents.push(body.to_vec());
        rest = rest.get(end + 2 + size..).unwrap_or_default();
    }
    Ok(contents)
}

/// The snapshots this process composed, by what they were composed from: the
/// repository, the tree, the home commit and a digest of the home's files.
/// The same inputs write the same tree, so it is composed once.
static COMPOSED: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

fn composition_key(root: &Path, tree: &str, files: &[HomeFile], commit: Option<&str>) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for file in files {
        digest.update(file.path.as_bytes());
        digest.update([0, u8::from(file.executable)]);
        digest.update((file.bytes.len() as u64).to_be_bytes());
        digest.update(&file.bytes);
    }
    let files: String = digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!(
        "{}\0{tree}\0{}\0{files}",
        root.display(),
        commit.unwrap_or("none")
    )
}

fn remembered_composition(key: &str) -> Option<String> {
    let known = COMPOSED.lock().ok()?;
    known
        .iter()
        .find(|(known, _)| known == key)
        .map(|(_, tree)| tree.clone())
}

fn remember_composition(key: String, tree: &str) {
    if let Ok(mut known) = COMPOSED.lock()
        && !known.iter().any(|(known, _)| *known == key)
    {
        known.push((key, tree.to_owned()));
    }
}

/// The tree of each home commit this process resolved by its id.
static COMMIT_TREES: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

/// The files of home trees this process has read. A tree's id names its
/// content, so what was read once stands for as long as the process lives.
static TREE_FILES: std::sync::Mutex<Vec<(String, Vec<HomeFile>)>> =
    std::sync::Mutex::new(Vec::new());

fn remembered_files(tree: &str) -> Option<Vec<HomeFile>> {
    let known = TREE_FILES.lock().ok()?;
    known
        .iter()
        .find(|(id, _)| id == tree)
        .map(|(_, files)| files.clone())
}

fn remember_files(tree: &str, files: &[HomeFile]) {
    if let Ok(mut known) = TREE_FILES.lock()
        && !known.iter().any(|(id, _)| id == tree)
    {
        known.push((tree.to_owned(), files.to_vec()));
    }
}

fn tree_of(directory: &Path, commit: &str) -> Result<String> {
    let tree = git(
        directory,
        &["rev-parse", &format!("{commit}^{{tree}}")],
        4096,
    )?;
    Ok(String::from_utf8(tree)?.trim().to_owned())
}

/// A commit of `tree` on `parent`, with Haydn's own identity and no
/// signature: the repository is Haydn's, and the commit is its record. No
/// ref moves.
fn commit_tree(
    directory: &Path,
    tree: &str,
    parent: Option<&str>,
    message: &str,
    dated: bool,
) -> Result<String> {
    let mut environment: Vec<(&str, &OsStr)> = IDENTITY
        .iter()
        .map(|(name, value)| (*name, OsStr::new(*value)))
        .collect();
    if !dated {
        // The same files on the same parent are the same commit.
        environment.extend([
            ("GIT_AUTHOR_DATE", OsStr::new("@0 +0000")),
            ("GIT_COMMITTER_DATE", OsStr::new("@0 +0000")),
        ]);
    }
    let mut arguments = vec!["commit-tree", tree, "-m", message];
    if let Some(parent) = parent {
        arguments.extend(["-p", parent]);
    }
    let commit = git_with(directory, &arguments, &environment, None, 4096)?;
    let commit = String::from_utf8(commit)?.trim().to_owned();
    validate_object(&commit)?;
    Ok(commit)
}

/// Commit exactly `paths` of the working files of the Git repository at
/// `directory` onto its HEAD. Returns the commit, or `None` when the commit
/// would change nothing.
pub fn commit_paths(directory: &Path, paths: &[String], message: &str) -> Result<Option<String>> {
    let parent = head_commit(directory)?;
    let tree = stage(directory, paths, parent.as_deref())?;
    if let Some(parent) = &parent
        && tree_of(directory, parent)? == tree
    {
        return Ok(None);
    }
    let commit = commit_tree(directory, &tree, parent.as_deref(), message, true)?;
    let environment: Vec<(&str, &OsStr)> = IDENTITY
        .iter()
        .map(|(name, value)| (*name, OsStr::new(*value)))
        .collect();
    let mut update = vec!["update-ref", "-m", "haydn: record", "HEAD", commit.as_str()];
    if let Some(parent) = &parent {
        update.push(parent.as_str());
    }
    git_with(directory, &update, &environment, None, 4096)?;
    // Plumbing left the repository's own index behind; match it to HEAD so
    // `git status` in the home shows only what the operator has not recorded.
    git(directory, &["read-tree", "HEAD"], 4096)?;
    Ok(Some(commit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use haydn_core::repository::RepositoryView;
    use std::fs;

    fn write(directory: &Path, path: &str, text: &str) {
        let file = directory.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    #[test]
    fn one_process_hashes_and_reads_blobs_as_one_process_per_blob_does() {
        let scratch = tempfile::tempdir().unwrap();
        let directory = scratch.path();
        init_repository(directory).unwrap();
        // A filter the attributes choose must not change what is hashed.
        write(directory, ".gitattributes", "* text eol=crlf\n");
        let blobs: [&[u8]; 4] = [b"", b"line\nline\n", b"\0\xff\r\n binary", b"no newline"];
        let ids = hash_blobs(directory, &blobs).unwrap();
        for (blob, id) in blobs.iter().zip(&ids) {
            let alone = git_with(
                directory,
                &["hash-object", "-w", "--stdin"],
                &[],
                Some(blob.to_vec()),
                4096,
            )
            .unwrap();
            assert_eq!(String::from_utf8(alone).unwrap().trim(), id);
        }
        let objects: Vec<&str> = ids.iter().map(String::as_str).collect();
        assert_eq!(
            read_blobs(directory, &objects).unwrap(),
            blobs.map(<[u8]>::to_vec)
        );
        assert!(hash_blobs(directory, &[]).unwrap().is_empty());
        assert!(read_blobs(directory, &["0".repeat(40).as_str()]).is_err());
    }

    fn project(scratch: &Path) -> Repository {
        let root = scratch.join("project");
        init_repository(&root).unwrap();
        write(&root, "src/lib.rs", "pub fn a() {}\n");
        write(&root, ".haydn.toml", "schema_version = 1\n");
        write(&root, "web/.haydn.toml", "schema_version = 1\n");
        write(&root, ".haydn/Containerfile", "FROM scratch\n");
        let paths: Vec<String> = [
            "src/lib.rs",
            ".haydn.toml",
            "web/.haydn.toml",
            ".haydn/Containerfile",
        ]
        .map(str::to_owned)
        .into();
        commit_paths(&root, &paths, "first").unwrap().unwrap();
        Repository::open(&root).unwrap()
    }

    fn home_at(repository: &Repository, scratch: &Path) -> Home {
        Home {
            directory: scratch.join("home"),
            key: ProjectKey::derive(&[], true, scratch),
            name: "project".to_owned(),
            root: repository.root.clone(),
        }
    }

    fn names(repository: &Repository, tree: &str) -> Vec<String> {
        repository
            .entries(tree)
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect()
    }

    fn raw(repository: &Repository) -> String {
        let tree = git(&repository.root, &["rev-parse", "HEAD^{tree}"], 4096).unwrap();
        String::from_utf8(tree).unwrap().trim().to_owned()
    }

    #[test]
    fn a_snapshot_drops_what_the_repository_carries_and_places_the_home() {
        let scratch = tempfile::tempdir().unwrap();
        let repository = project(scratch.path());
        let home = home_at(&repository, scratch.path());
        assert_eq!(
            repository.legacy_files().unwrap(),
            [".haydn.toml", ".haydn/Containerfile", "web/.haydn.toml"]
        );
        let tree = raw(&repository);
        let bare = repository.snapshot_in(&home, &tree, None).unwrap();
        assert_eq!(names(&repository, &bare), [".haydn/home", "src/lib.rs"]);
        home.write("policy.toml", b"schema_version = 1\n").unwrap();
        home.write("Containerfile", b"FROM home\n").unwrap();
        home.write("scopes/web/policy.toml", b"schema_version = 1\n")
            .unwrap();
        home.write("notes.toml", b"").unwrap();
        let working = repository.snapshot_in(&home, &tree, Some(WORKING)).unwrap();
        assert_eq!(
            names(&repository, &working),
            [
                ".haydn.toml",
                ".haydn/Containerfile",
                ".haydn/home",
                "src/lib.rs",
                "web/.haydn.toml"
            ]
        );
        assert_eq!(
            repository.snapshot_in(&home, &tree, None).unwrap(),
            bare,
            "nothing is adopted until it is recorded"
        );
    }

    #[test]
    fn every_tree_of_a_project_takes_the_home_as_it_is_now() {
        let scratch = tempfile::tempdir().unwrap();
        let repository = project(scratch.path());
        let home = home_at(&repository, scratch.path());
        home.write("policy.toml", b"schema_version = 1\n").unwrap();
        home.write("Containerfile", b"FROM adopted\n").unwrap();
        home.adopt("adopt").unwrap();
        // The run pins its base while the home holds the adopted environment.
        let pinned = repository
            .snapshot_in(&home, &raw(&repository), None)
            .unwrap();
        // The agent then edits the environment in the home.
        home.write("Containerfile", b"FROM edited\n").unwrap();
        let working = repository
            .snapshot_in(&home, &raw(&repository), Some(WORKING))
            .unwrap();
        let environment = |tree: &str| {
            let entry = format!("{tree}:.haydn/Containerfile");
            String::from_utf8(git(&repository.root, &["cat-file", "blob", &entry], 4096).unwrap())
                .unwrap()
        };
        assert_eq!(environment(&pinned), "FROM adopted\n");
        assert_eq!(environment(&working), "FROM edited\n");
        // The base, a seeded fault and the working copy all run in one environment.
        let base = repository.rehome_in(&home, &pinned).unwrap();
        assert_eq!(environment(&base), "FROM edited\n");
        assert_eq!(
            base, working,
            "the same project files in the same home are one tree"
        );
        assert_eq!(repository.rehome_in(&home, &working).unwrap(), working);
    }

    #[test]
    fn a_snapshot_is_its_own_pin_and_cannot_be_forged() {
        let scratch = tempfile::tempdir().unwrap();
        let repository = project(scratch.path());
        let home = home_at(&repository, scratch.path());
        home.write("policy.toml", b"schema_version = 1\n").unwrap();
        let working = repository
            .snapshot_in(&home, &raw(&repository), Some(WORKING))
            .unwrap();
        // Feeding a snapshot back returns it, so ids survive a round trip.
        assert_eq!(
            repository.snapshot_in(&home, &working, None).unwrap(),
            working
        );
        // A repository that carries the marker and a policy of its own gets
        // neither: the policy is the home's.
        let forged = repository
            .compose(&working, &[], Some(&"a".repeat(40)))
            .unwrap();
        assert_ne!(
            repository.snapshot_in(&home, &forged, None).unwrap(),
            forged
        );
        let planted = {
            write(&repository.root, ".haydn/home", "none\n");
            commit_paths(
                &repository.root,
                &[".haydn/home".to_owned(), ".haydn.toml".to_owned()],
                "plant",
            )
            .unwrap();
            raw(&repository)
        };
        let seen = repository.snapshot_in(&home, &planted, None).unwrap();
        assert!(
            names(&repository, &seen)
                .iter()
                .all(|name| name != ".haydn.toml")
        );
    }

    #[test]
    fn adopting_records_the_policy_files_and_pins_them() {
        let scratch = tempfile::tempdir().unwrap();
        let repository = project(scratch.path());
        let home = home_at(&repository, scratch.path());
        let project_tree = raw(&repository);
        let tree_at =
            |part: Option<&str>| repository.snapshot_in(&home, &project_tree, part).unwrap();
        home.write("policy.toml", b"schema_version = 1\n").unwrap();
        home.write("notes.toml", b"[[note]]\n").unwrap();
        let adopted = home.adopt("feat: adopt").unwrap().expect("a commit");
        assert_eq!(home.head().unwrap().as_deref(), Some(adopted.as_str()));
        assert_eq!(
            home.policy_commit().unwrap().as_deref(),
            Some(adopted.as_str())
        );
        let files = home.committed_files("HEAD").unwrap();
        let paths: Vec<_> = files.iter().map(|file| file.path.as_str()).collect();
        assert!(paths.contains(&"policy.toml") && !paths.contains(&"notes.toml"));
        assert_eq!(home.adopt("again").unwrap(), None);
        // The pin names the commit: a later edit does not move it.
        let pinned = tree_at(Some(&adopted));
        home.write("policy.toml", b"schema_version = 1\n# edited\n")
            .unwrap();
        assert_eq!(tree_at(Some(&adopted)), pinned);
        assert_eq!(tree_at(None), pinned);
        assert_ne!(tree_at(Some(WORKING)), pinned);
        // A note is recorded on its own and leaves the pin alone.
        home.record("notes.toml", "docs: note").unwrap().unwrap();
        assert_ne!(home.head().unwrap().as_deref(), Some(adopted.as_str()));
        assert_eq!(tree_at(None), pinned);
        let status = git(&home.directory, &["status", "--porcelain"], 4096).unwrap();
        assert_eq!(
            String::from_utf8(status).unwrap().trim(),
            "M policy.toml",
            "the edit is still a proposal"
        );
        // A removal is adopted too.
        fs::remove_file(home.directory.join("policy.toml")).unwrap();
        home.adopt("remove").unwrap().unwrap();
        assert!(
            home.committed_files("HEAD")
                .unwrap()
                .iter()
                .all(|file| file.path != "policy.toml")
        );
    }

    #[test]
    fn a_home_that_does_not_exist_has_no_files_and_is_not_created_by_reading() {
        let scratch = tempfile::tempdir().unwrap();
        let repository = project(scratch.path());
        let home = home_at(&repository, scratch.path());
        assert!(home.committed_files("HEAD").unwrap().is_empty());
        assert!(home.working_files().unwrap().is_empty());
        assert_eq!(home.policy_commit().unwrap(), None);
        assert_eq!(home.working_commit().unwrap(), None);
        assert!(!home.directory.exists());
        assert!(home.committed_files(&"a".repeat(40)).is_err());
    }
}
