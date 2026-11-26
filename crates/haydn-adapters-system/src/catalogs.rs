//! Read a catalog from a local directory.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use haydn_core::Result;
use haydn_core::catalog::{FILE_LIMIT, Snapshot};

const MAX_DEPTH: usize = 16;

/// The regular files under ROOT, with ROOT canonicalized. Symbolic links,
/// special files and `.git` are left out, so the snapshot holds only what
/// the directory itself contains.
pub fn directory(root: &Path) -> Result<(PathBuf, Snapshot)> {
    let root = fs::canonicalize(root)?;
    if !fs::metadata(&root)?.is_dir() {
        return Err(format!("{} is not a directory", root.display()).into());
    }
    let mut snapshot = Snapshot::default();
    walk(&root, "", 0, &mut snapshot)?;
    Ok((root, snapshot))
}

fn walk(directory: &Path, prefix: &str, depth: usize, snapshot: &mut Snapshot) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err("catalog directory is nested too deeply".into());
    }
    let mut names = fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<std::io::Result<Vec<_>>>()?;
    names.sort();
    for name in names {
        let Some(name) = name.to_str() else {
            return Err("catalog directory holds a name that is not UTF-8".into());
        };
        if depth == 0 && name == ".git" {
            continue;
        }
        let path = directory.join(name);
        let relative = format!("{prefix}{name}");
        let kind = fs::symlink_metadata(&path)?.file_type();
        if kind.is_dir() {
            walk(&path, &format!("{relative}/"), depth + 1, snapshot)?;
        } else if kind.is_file() {
            let mut bytes = Vec::new();
            File::open(&path)?
                .take(FILE_LIMIT as u64 + 1)
                .read_to_end(&mut bytes)?;
            snapshot.insert(&relative, bytes)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use haydn_core::catalog::{Catalog, Origin};

    #[test]
    fn a_directory_catalog_reads_regular_files_only() {
        let root = tempfile::tempdir().unwrap();
        let write = |path: &str, text: &str| {
            let path = root.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write(
            "catalog.toml",
            "schema_version = 1\nname = \"local\"\n\
             [[presets]]\nname = \"base\"\nversion = \"1.0.0\"\npath = \"base.toml\"\n",
        );
        write(
            "base.toml",
            "schema_version = 1\nname = \"base\"\nversion = \"1.0.0\"\n",
        );
        write(".git/HEAD", "ref: refs/heads/main\n");
        std::os::unix::fs::symlink("/etc/hosts", root.path().join("hosts")).unwrap();
        let (path, snapshot) = directory(root.path()).unwrap();
        let catalog = Catalog::open(
            Origin::Directory {
                path: path.display().to_string(),
            },
            snapshot,
        )
        .unwrap();
        let digest = || {
            let (_, snapshot) = directory(root.path()).unwrap();
            Catalog::open(Origin::Builtin, snapshot).unwrap().digest()
        };
        fs::remove_file(root.path().join("hosts")).unwrap();
        fs::remove_dir_all(root.path().join(".git")).unwrap();
        assert_eq!(catalog.digest(), digest());
        write("notes.txt", "changed\n");
        assert_ne!(catalog.digest(), digest());
        assert!(catalog.preset("base", Some("1.0.0"), None).is_ok());
        assert!(directory(&root.path().join("base.toml")).is_err());
    }
}
