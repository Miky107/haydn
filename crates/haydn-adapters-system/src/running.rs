//! Find the executable of a program that is running Haydn (ADR 0105).
//!
//! A host starts the commands and hooks of its agent as children, so its
//! executable is one of the ancestors of this process, whether or not its
//! directory is on `PATH`. Haydn asks the system rather than guess.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The executable named `name` that is the nearest ancestor of this process.
pub fn ancestor(name: &str) -> Option<PathBuf> {
    let mut pid = std::os::unix::process::parent_id();
    // Far deeper than any real chain; a loop in the table cannot hang a hook.
    for _ in 0..64 {
        if pid <= 1 {
            return None;
        }
        if let Some(path) = executable_of(pid).filter(|path| named(path, name)) {
            return Some(path);
        }
        pid = parent_of(pid)?;
    }
    None
}

/// An executable named `name` of any process the user is running, for when
/// nothing above this process is the program: an installer that runs outside
/// the host, while the host runs elsewhere.
pub fn running(name: &str) -> Option<PathBuf> {
    let listing = ps(&["-axo", "comm="])?;
    listing
        .lines()
        .map(|line| PathBuf::from(line.trim()))
        .find(|path| path.is_absolute() && named(path, name) && path.is_file())
}

/// `name` on `PATH`.
pub fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
}

/// The running host's executable: above this process first, then on `PATH`,
/// then any process of the user.
pub fn find(name: &str) -> Option<PathBuf> {
    ancestor(name)
        .or_else(|| on_path(name))
        .or_else(|| running(name))
}

fn named(path: &Path, name: &str) -> bool {
    path.file_name().is_some_and(|file| file == name)
}

/// The file a process runs: Linux names it in `/proc`, and `ps` gives the
/// path of the command on the other systems.
fn executable_of(pid: u32) -> Option<PathBuf> {
    crate::pathfs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .or_else(|| {
            let command = ps(&["-o", "comm=", "-p", &pid.to_string()])?;
            let path = PathBuf::from(command.trim());
            path.is_absolute().then_some(path)
        })
}

fn parent_of(pid: u32) -> Option<u32> {
    ps(&["-o", "ppid=", "-p", &pid.to_string()])?
        .trim()
        .parse()
        .ok()
}

fn ps(arguments: &[&str]) -> Option<String> {
    let output = Command::new("ps").args(arguments).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_named_by_its_final_component() {
        assert!(named(Path::new("/a b/bin/tool"), "tool"));
        assert!(!named(Path::new("/a b/bin/tool"), "bin"));
    }

    #[test]
    fn a_name_nothing_runs_is_not_found() {
        assert_eq!(ancestor("no-such-program-anywhere"), None);
        assert_eq!(running("no-such-program-anywhere"), None);
    }
}
