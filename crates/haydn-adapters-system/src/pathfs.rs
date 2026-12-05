//! The file system, with every error naming the path it concerns.
//!
//! `std::fs` reports "File exists (os error 17)" and nothing else, so a
//! failure deep in a launch reaches the agent as a message it cannot act on.
//! Every function here is the `std::fs` function of the same name; its error
//! keeps the kind of the original and reads `PATH: the original message`.
//! Nothing outside this module calls those `std::fs` functions: a test over
//! the sources holds that.

use std::fmt;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions, Permissions, ReadDir};
use std::io;
use std::path::Path;

/// An I/O error and the path (or paths) it concerns.
#[derive(Debug)]
pub struct PathError {
    paths: String,
    source: io::Error,
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.paths, self.source)
    }
}

impl std::error::Error for PathError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// `error`, naming `path`; its kind is unchanged.
pub fn named(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        PathError {
            paths: path.display().to_string(),
            source: error,
        },
    )
}

/// `error`, naming both ends of a move, copy or link.
fn named_both(from: &Path, to: &Path, error: io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        PathError {
            paths: format!("{} -> {}", from.display(), to.display()),
            source: error,
        },
    )
}

macro_rules! on_path {
    ($(#[$doc:meta])* $name:ident -> $out:ty = $call:path) => {
        $(#[$doc])*
        pub fn $name(path: impl AsRef<Path>) -> io::Result<$out> {
            let path = path.as_ref();
            $call(path).map_err(|error| named(path, error))
        }
    };
}

on_path!(read -> Vec<u8> = fs::read);
on_path!(read_to_string -> String = fs::read_to_string);
on_path!(create_dir -> () = fs::create_dir);
on_path!(create_dir_all -> () = fs::create_dir_all);
on_path!(remove_file -> () = fs::remove_file);
on_path!(remove_dir -> () = fs::remove_dir);
on_path!(remove_dir_all -> () = fs::remove_dir_all);
on_path!(canonicalize -> std::path::PathBuf = fs::canonicalize);
on_path!(metadata -> Metadata = fs::metadata);
on_path!(symlink_metadata -> Metadata = fs::symlink_metadata);
on_path!(read_dir -> ReadDir = fs::read_dir);
on_path!(read_link -> std::path::PathBuf = fs::read_link);
on_path!(
    /// `File::open`.
    open -> File = File::open
);
on_path!(
    /// `File::create`.
    create -> File = File::create
);

pub fn write(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    let path = path.as_ref();
    fs::write(path, contents).map_err(|error| named(path, error))
}

pub fn set_permissions(path: impl AsRef<Path>, permissions: Permissions) -> io::Result<()> {
    let path = path.as_ref();
    fs::set_permissions(path, permissions).map_err(|error| named(path, error))
}

pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    let (from, to) = (from.as_ref(), to.as_ref());
    fs::rename(from, to).map_err(|error| named_both(from, to, error))
}

pub fn copy(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<u64> {
    let (from, to) = (from.as_ref(), to.as_ref());
    fs::copy(from, to).map_err(|error| named_both(from, to, error))
}

pub fn hard_link(original: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
    let (original, link) = (original.as_ref(), link.as_ref());
    fs::hard_link(original, link).map_err(|error| named_both(original, link, error))
}

/// `std::os::unix::fs::symlink`.
pub fn symlink(original: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
    let (original, link) = (original.as_ref(), link.as_ref());
    std::os::unix::fs::symlink(original, link).map_err(|error| named_both(original, link, error))
}

/// `options.open(path)`.
pub fn open_with(options: &OpenOptions, path: impl AsRef<Path>) -> io::Result<File> {
    let path = path.as_ref();
    options.open(path).map_err(|error| named(path, error))
}

/// A directory only its owner may enter, with its parents when `parents`.
pub fn create_private_dir(path: impl AsRef<Path>, parents: bool) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let path = path.as_ref();
    DirBuilder::new()
        .recursive(parents)
        .mode(0o700)
        .create(path)
        .map_err(|error| named(path, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_names_its_path_and_keeps_its_kind() {
        let folder = tempfile::tempdir().unwrap();
        let missing = folder.path().join("a/b.txt");
        let error = read_to_string(&missing).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(
            error
                .to_string()
                .starts_with(&missing.display().to_string()),
            "{error}"
        );
        assert!(
            error.to_string().contains("No such file or directory"),
            "{error}"
        );

        fs::write(folder.path().join("x"), "").unwrap();
        let error = create_dir(folder.path().join("x")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert!(
            error.to_string().contains("/x: File exists (os error 17)"),
            "{error}"
        );
    }

    #[test]
    fn a_move_names_both_ends() {
        let folder = tempfile::tempdir().unwrap();
        let (from, to) = (folder.path().join("from"), folder.path().join("to"));
        let error = rename(&from, &to).unwrap_err();
        let text = error.to_string();
        assert!(
            text.contains(&from.display().to_string()) && text.contains(" -> "),
            "{text}"
        );
        assert!(text.contains(&to.display().to_string()), "{text}");
    }
}
