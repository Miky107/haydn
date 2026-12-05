//! Haydn's git `pre-push` hook (ADR 0105): the egress scan at the boundary
//! every harness and every person pushes through. Haydn installs it by itself
//! in the repository's common git directory, which linked worktrees share,
//! chains an existing `pre-push`, and never touches identity, signing or any
//! other configuration.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use haydn_adapters_system::pathfs;
use haydn_core::Result;
use haydn_core::enforcement::GitHook;

/// The second line of the hook: its owner and its format.
const MARKER: &str = "# haydn-pre-push 1";
/// Where an existing `pre-push` goes, and keeps running from.
const CHAINED: &str = "pre-push.before-haydn";

/// The hook script for `executable`.
fn script(executable: &Path) -> String {
    let quoted = executable.to_string_lossy().replace('\'', "'\\''");
    format!(
        r#"#!/bin/sh
{MARKER}: scans what a push sends for secrets. Haydn keeps this file current; edit {CHAINED} to change what runs before it.
haydn='{quoted}'
before="$(dirname "$0")/{CHAINED}"
input="$(mktemp)" || exit 1
trap 'rm -f "$input"' EXIT
cat > "$input"
if [ -x "$before" ]; then
    "$before" "$@" < "$input" || exit $?
fi
if [ ! -x "$haydn" ]; then
    haydn="$(command -v haydn || true)"
fi
if [ -z "$haydn" ]; then
    echo "haydn: the executable this pre-push hook runs is gone, so this push was not scanned for secrets. Run any haydn command from this repository; it installs the hook again." >&2
    exit 0
fi
"$haydn" hook git-pre-push "$@" < "$input"
"#
    )
}

/// The common git directory of the checkout `directory` is in, found from
/// its files so a hook costs no Git process.
fn common_dir(directory: &Path) -> Option<PathBuf> {
    let directory = pathfs::canonicalize(directory).ok()?;
    let (root, dot) = directory.ancestors().find_map(|candidate| {
        let dot = candidate.join(".git");
        pathfs::symlink_metadata(&dot)
            .ok()
            .map(|_| (candidate, dot))
    })?;
    if dot.is_dir() {
        return Some(dot);
    }
    // A linked worktree or a submodule: `.git` names its own directory, and
    // `commondir` names the one the worktrees share.
    let text = pathfs::read_to_string(&dot).ok()?;
    let own = root.join(text.trim().strip_prefix("gitdir: ")?);
    match pathfs::read_to_string(own.join("commondir")) {
        Ok(common) => pathfs::canonicalize(own.join(common.trim())).ok(),
        Err(_) => Some(own),
    }
}

/// What `core.hooksPath` says for the checkout, when it says anything.
fn hooks_path(directory: &Path) -> Option<GitHook> {
    let output = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(["config", "--get", "core.hooksPath"])
        .output()
        .ok()?;
    let configured = String::from_utf8(output.stdout).ok()?;
    let configured = configured.trim();
    if configured.is_empty() {
        return None;
    }
    let toplevel = Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|text| PathBuf::from(text.trim()))?;
    let toplevel = pathfs::canonicalize(toplevel).ok()?;
    let expanded = match configured.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest),
        None => PathBuf::from(configured),
    };
    let absolute = if expanded.is_absolute() {
        expanded
    } else {
        toplevel.join(expanded)
    };
    let resolved = pathfs::canonicalize(&absolute).unwrap_or(absolute);
    Some(GitHook::HooksPath {
        path: configured.to_owned(),
        in_repository: resolved.starts_with(&toplevel),
    })
}

/// How far a call looks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    /// Only whether the hook file is Haydn's and current: no Git process.
    /// What every host hook asks.
    Quick,
    /// Also whether git runs hooks from somewhere else.
    Full,
}

/// The state of the hook for the checkout `directory` is in, installing or
/// repairing it when it can. `None` outside a repository.
pub fn ensure(directory: &Path, executable: &Path, depth: Depth) -> Option<GitHook> {
    let common = common_dir(directory)?;
    let wanted = script(executable);
    let hook = common.join("hooks/pre-push");
    if pathfs::read_to_string(&hook).is_ok_and(|text| text == wanted) && depth == Depth::Quick {
        return Some(GitHook::Installed);
    }
    if let Some(elsewhere) = hooks_path(directory) {
        return Some(elsewhere);
    }
    if pathfs::read_to_string(&hook).is_ok_and(|text| text == wanted) {
        return Some(GitHook::Installed);
    }
    Some(match install(&common, &wanted) {
        Ok(()) => GitHook::Installed,
        Err(error) => GitHook::NotInstalled {
            reason: error.to_string(),
        },
    })
}

fn install(common: &Path, wanted: &str) -> Result<()> {
    let hooks = common.join("hooks");
    pathfs::create_dir_all(&hooks)?;
    let hook = hooks.join("pre-push");
    let chained = hooks.join(CHAINED);
    // A `pre-push` that is not Haydn's keeps running, from where it is moved.
    let current = pathfs::read_to_string(&hook);
    let foreign = pathfs::symlink_metadata(&hook).is_ok()
        && !current.as_ref().is_ok_and(|text| {
            text.lines()
                .nth(1)
                .is_some_and(|line| line.starts_with(MARKER))
        });
    if foreign {
        if pathfs::symlink_metadata(&chained).is_ok() {
            return Err(format!(
                "{} and {} both exist; keep one",
                hook.display(),
                chained.display()
            )
            .into());
        }
        pathfs::rename(&hook, &chained)?;
    }
    let staged = tempfile::NamedTempFile::new_in(&hooks)?;
    pathfs::write(staged.path(), wanted)?;
    pathfs::set_permissions(staged.path(), fs::Permissions::from_mode(0o755))?;
    staged.persist(&hook).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(directory: &Path, arguments: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(directory)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(arguments)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .status()
            .unwrap();
        assert!(status.success(), "{arguments:?}");
    }

    #[test]
    fn the_script_quotes_the_executable_path() {
        let text = script(Path::new("/a b/it's/haydn"));
        assert!(text.contains(r"haydn='/a b/it'\''s/haydn'"), "{text}");
        assert_eq!(
            text.lines().nth(1).unwrap().split(':').next().unwrap(),
            MARKER
        );
    }

    #[test]
    fn a_worktree_shares_the_common_directorys_hook() {
        let folder = tempfile::tempdir().unwrap();
        let repo = folder.path().join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "x"]);
        let linked = folder.path().join("linked");
        git(&repo, &["worktree", "add", "-q", linked.to_str().unwrap()]);
        assert_eq!(common_dir(&linked), common_dir(&repo));
        let state = ensure(&linked, Path::new("/bin/haydn"), Depth::Full);
        assert_eq!(state, Some(GitHook::Installed));
        assert!(repo.join(".git/hooks/pre-push").is_file());
    }
}
