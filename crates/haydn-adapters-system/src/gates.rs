//! Where a project's gate policy and approvals live (ADR 0093): Haydn's
//! home, beside the run store and outside every checkout, one directory per
//! repository. This is the one place that knows the layout; when the
//! project home of ADR 0071 lands it moves there and nothing else changes.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use haydn_core::Result;
use haydn_core::notes::private_directory;
use haydn_core::repository::{
    Change, Commit, Listing, Located, RepositoryProvider, RepositoryView, SnapshotReader, Step,
    TreeEntry,
};
use haydn_core::worktree::Checkout;

pub const POLICY: &str = "gates.toml";
pub const APPROVALS: &str = "gate-approvals.toml";

/// The directory holding the gate files of the repository whose common Git
/// directory is `common_dir`, under `root`.
pub fn directory(root: &Path, common_dir: &Path) -> PathBuf {
    root.join(private_directory(common_dir))
}

/// Replace `file` atomically, readable by its owner only.
pub fn write(file: &Path, text: &str) -> Result<()> {
    let parent = file.parent().ok_or("gate file has no directory")?;
    fs::create_dir_all(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(text.as_bytes())?;
    temporary.as_file().sync_all()?;
    temporary.persist(file)?;
    Ok(())
}

fn read(file: &Path) -> Result<Option<String>> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot read {}: {error}", file.display()).into()),
    }
}

/// Repositories whose views also read the gate files kept under `root`.
pub struct WithGates<P> {
    inner: P,
    root: PathBuf,
}

impl<P> WithGates<P> {
    pub fn new(inner: P, root: PathBuf) -> Self {
        Self { inner, root }
    }
}

impl<P: RepositoryProvider> RepositoryProvider for WithGates<P> {
    fn open(&self, path: &Path) -> Result<Box<dyn RepositoryView>> {
        Ok(Box::new(View {
            inner: self.inner.open(path)?,
            root: self.root.clone(),
        }))
    }

    fn locate(&self, path: &Path) -> Option<Located> {
        self.inner.locate(path)
    }
}

struct View {
    inner: Box<dyn RepositoryView>,
    root: PathBuf,
}

impl View {
    fn file(&self, name: &str) -> Result<Option<PathBuf>> {
        Ok(self
            .inner
            .checkout()?
            .map(|checkout| directory(&self.root, &checkout.common_dir).join(name)))
    }
}

impl SnapshotReader for View {
    fn text_sources(&self, tree: &str, paths: &[&str]) -> Result<Vec<(String, Option<String>)>> {
        self.inner.text_sources(tree, paths)
    }
}

impl RepositoryView for View {
    fn root(&self) -> &Path {
        self.inner.root()
    }
    fn tree(&self, reference: &str) -> Result<String> {
        self.inner.tree(reference)
    }
    fn entries(&self, tree: &str) -> Result<Vec<TreeEntry>> {
        self.inner.entries(tree)
    }
    fn blob(&self, object: &str, limit: usize) -> Result<Vec<u8>> {
        self.inner.blob(object, limit)
    }
    fn check_ref_name(&self, reference: &str) -> Result<()> {
        self.inner.check_ref_name(reference)
    }
    fn changes(&self, base: &str, candidate: &str) -> Result<Vec<Change>> {
        self.inner.changes(base, candidate)
    }
    fn materialize(&self, tree: &str, target: &Path) -> Result<()> {
        self.inner.materialize(tree, target)
    }
    fn policy_file(&self, tree: &str, path: &str) -> Result<String> {
        self.inner.policy_file(tree, path)
    }
    fn tracked_files(&self, tree: &str) -> Result<Vec<String>> {
        self.inner.tracked_files(tree)
    }
    fn history(
        &self,
        reference: &str,
        path: &str,
        lines: Option<(u32, u32)>,
        limit: usize,
    ) -> Result<Vec<Commit>> {
        self.inner.history(reference, path, lines, limit)
    }
    fn lineage(&self, reference: &str, limit: usize) -> Result<Vec<Step>> {
        self.inner.lineage(reference, limit)
    }
    fn head(&self) -> Result<Option<String>> {
        self.inner.head()
    }
    fn checkout(&self) -> Result<Option<Checkout>> {
        self.inner.checkout()
    }
    fn staged(&self) -> Result<Listing> {
        self.inner.staged()
    }
    fn working(&self, included: &[String]) -> Result<Listing> {
        self.inner.working(included)
    }
    fn patched(&self, base: &str, patch: &[u8]) -> Result<Listing> {
        self.inner.patched(base, patch)
    }
    fn gate_policy(&self) -> Result<Option<String>> {
        self.file(POLICY)?.map_or(Ok(None), |file| read(&file))
    }
    fn gate_approvals(&self) -> Result<Option<String>> {
        self.file(APPROVALS)?.map_or(Ok(None), |file| read(&file))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worktrees_of_one_repository_share_a_directory_and_clones_do_not() {
        let root = Path::new("/state/gates");
        let main = directory(root, Path::new("/work/app/.git"));
        assert_eq!(main, directory(root, Path::new("/work/app/.git")));
        assert_ne!(main, directory(root, Path::new("/elsewhere/app/.git")));
        assert!(main.starts_with(root));
    }

    #[test]
    fn a_missing_file_reads_as_none_and_a_written_one_as_its_text() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("nested").join(POLICY);
        assert_eq!(read(&file).unwrap(), None);
        write(&file, "a = 1\n").unwrap();
        assert_eq!(read(&file).unwrap().as_deref(), Some("a = 1\n"));
    }
}
