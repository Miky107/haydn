//! What Haydn itself leaves on the machine, and how it removes it unasked.
//!
//! Things grow here without anyone deciding to keep them: the executables of
//! older releases in the data home, the project keys cached beside them, and the
//! scratch directories and execution records a killed command never removed.
//! Each rule removes only what Haydn made and what nothing in use needs, and
//! never anything a host owns (the plugins a host caches are not Haydn's).

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use haydn_core::Result;

use crate::pathfs;

/// How often the daily pass runs.
pub const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// The most the daily pass may take before it stops.
pub const BUDGET: Duration = Duration::from_secs(20);
/// A scratch checkout nothing has touched for this long belongs to a killed command.
const SCRATCH_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// An execution record untouched for this long is past every deadline a verifier may declare.
const EXECUTION_AGE: Duration = Duration::from_secs(2 * 24 * 60 * 60);
/// A cached project key not rewritten for this long is derived again from git on its next use.
const KEY_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Where the version that last started is written.
const RUNNING: &str = ".running-version";

/// `MAJOR.MINOR.PATCH` and nothing else: the only names a release directory has.
pub fn semver(name: &str) -> Option<(u64, u64, u64)> {
    let mut parts = name.split('.');
    let mut next = || {
        let part = parts.next()?;
        (!part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| part.parse().ok())
            .flatten()
    };
    let version = (next()?, next()?, next()?);
    parts.next().is_none().then_some(version)
}

/// The release directories to remove: every one but `running`, those in
/// `protected` (a link or an executable still points there) and the newest of the
/// rest, the previous release.
pub fn stale_versions(names: &[String], running: &str, protected: &[String]) -> Vec<String> {
    let mut others: Vec<(&String, (u64, u64, u64))> = names
        .iter()
        .filter(|name| name.as_str() != running)
        .filter_map(|name| semver(name).map(|version| (name, version)))
        .collect();
    others.sort_by_key(|(_, version)| *version);
    let previous = others.last().map(|(name, _)| (*name).clone());
    others
        .into_iter()
        .map(|(name, _)| name.clone())
        .filter(|name| Some(name) != previous.as_ref() && !protected.contains(name))
        .collect()
}

/// The release a path inside `data` belongs to: `data/VERSION/...`.
fn release_of(data: &Path, path: &Path) -> Option<String> {
    let rest = path.strip_prefix(data).ok()?;
    let name = rest.components().next()?.as_os_str().to_str()?;
    semver(name).map(|_| name.to_owned())
}

/// Remove the executables of older releases from `data`, once per new version.
///
/// Returns the names removed; nothing when this version has already started
/// here. The running version, the one `link` points at, the one the executable
/// itself lives in and the previous release stay.
pub fn prune_versions(
    data: &Path,
    running: &str,
    link: Option<&Path>,
    executable: Option<&Path>,
) -> Result<Vec<String>> {
    if !data.is_dir() {
        return Ok(Vec::new());
    }
    let marker = data.join(RUNNING);
    if pathfs::read_to_string(&marker).is_ok_and(|seen| seen.trim() == running) {
        return Ok(Vec::new());
    }
    let mut protected = Vec::new();
    for path in [
        link.and_then(|link| pathfs::read_link(link).ok()),
        executable.map(Path::to_owned),
    ]
    .into_iter()
    .flatten()
    {
        protected.extend(release_of(data, &path));
    }
    let names: Vec<String> = pathfs::read_dir(data)?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    let mut removed = Vec::new();
    for name in stale_versions(&names, running, &protected) {
        if pathfs::remove_dir_all(data.join(&name)).is_ok() {
            removed.push(name);
        }
    }
    pathfs::write(&marker, running)?;
    Ok(removed)
}

/// Remove the cached project keys (`keys/*`) not rewritten for 30 days. A key is
/// the root commit of a repository, kept so git is not asked each time; one that
/// is wanted again is read from git again. Returns how many went.
pub fn prune_keys(data: &Path, now: SystemTime) -> usize {
    let Ok(entries) = pathfs::read_dir(data.join("keys")) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_file())
                && entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .ok()
                    .and_then(|modified| now.duration_since(modified).ok())
                    .is_some_and(|age| age >= KEY_AGE)
        })
        .filter(|entry| pathfs::remove_file(entry.path()).is_ok())
        .count()
}

/// Whether the daily pass is due, judged by `stamp`'s last change.
pub fn due(stamp: &Path, now: SystemTime) -> bool {
    let Ok(modified) = pathfs::metadata(stamp).and_then(|metadata| metadata.modified()) else {
        return true;
    };
    match now.duration_since(modified) {
        Ok(age) => age >= INTERVAL,
        // A stamp a little ahead of the clock is the filesystem's rounding; one a day
        // ahead is a clock that was set back.
        Err(ahead) => ahead.duration() >= INTERVAL,
    }
}

/// Record that the daily pass starts now. `false` when another process holds the
/// day already, so two concurrent commands start one pass.
pub fn claim(stamp: &Path, now: SystemTime) -> bool {
    if !due(stamp, now) {
        return false;
    }
    if let Some(parent) = stamp.parent()
        && pathfs::create_dir_all(parent).is_err()
    {
        return false;
    }
    pathfs::write(stamp, b"").is_ok()
}

/// Remove what a killed command left in the state directory: scratch checkouts
/// (`.tmp*`, with their `.input` files) and execution records, each past its age.
/// Returns the paths removed.
pub fn sweep_scratch(state: &Path, now: SystemTime) -> Vec<PathBuf> {
    let mut removed = Vec::new();
    let old = |path: &Path, age: Duration| {
        pathfs::symlink_metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|elapsed| elapsed >= age)
    };
    let mut take = |path: PathBuf| {
        let gone = if path.is_dir() {
            pathfs::remove_dir_all(&path)
        } else {
            pathfs::remove_file(&path)
        };
        if gone.is_ok() {
            removed.push(path);
        }
    };
    if let Ok(entries) = pathfs::read_dir(state) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(".tmp") && old(&entry.path(), SCRATCH_AGE) {
                take(entry.path());
            }
        }
    }
    if let Ok(entries) = pathfs::read_dir(state.join("executions")) {
        for entry in entries.flatten() {
            if old(&entry.path(), EXECUTION_AGE) {
                take(entry.path());
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn only_three_numbers_are_a_release() {
        assert_eq!(semver("0.8.11"), Some((0, 8, 11)));
        for other in [
            "0.8",
            "0.8.11.1",
            "keys",
            ".0.8.11.123",
            "0.8.x",
            "",
            "0..1",
        ] {
            assert_eq!(semver(other), None, "{other}");
        }
    }

    #[test]
    fn the_running_and_the_previous_release_stay_and_older_ones_go() {
        let all = names(&["0.8.6", "0.8.8", "0.8.9", "0.8.10", "0.8.11"]);
        assert_eq!(
            stale_versions(&all, "0.8.11", &[]),
            names(&["0.8.6", "0.8.8", "0.8.9"])
        );
    }

    #[test]
    fn a_release_something_points_at_is_never_removed() {
        let all = names(&["0.8.6", "0.8.9", "0.8.10", "0.8.11"]);
        assert_eq!(
            stale_versions(&all, "0.8.11", &names(&["0.8.6"])),
            names(&["0.8.9"])
        );
    }

    #[test]
    fn the_running_release_is_kept_even_when_it_is_the_oldest() {
        let all = names(&["0.8.6", "0.8.9", "0.8.10"]);
        let stale = stale_versions(&all, "0.8.6", &[]);
        assert_eq!(stale, names(&["0.8.9"]));
        assert!(!stale.contains(&"0.8.6".to_owned()));
    }

    #[test]
    fn a_new_version_prunes_once_and_never_the_executable_in_use() -> Result<()> {
        let data = tempfile::tempdir()?;
        for name in ["0.8.6", "0.8.8", "0.8.10", "0.8.11"] {
            fs::create_dir_all(data.path().join(name).join("bin"))?;
        }
        fs::create_dir(data.path().join("keys"))?;
        let linked = data.path().join("link");
        std::os::unix::fs::symlink(data.path().join("0.8.6/bin/haydn"), &linked)?;
        let removed = prune_versions(data.path(), "0.8.11", Some(&linked), None)?;
        assert_eq!(removed, ["0.8.8"]);
        assert!(data.path().join("0.8.6").is_dir(), "the link points there");
        assert!(data.path().join("0.8.10").is_dir(), "the previous release");
        assert!(data.path().join("0.8.11").is_dir(), "the running release");
        assert!(data.path().join("keys").is_dir(), "not a release");
        // The version has started here: the next start does nothing.
        fs::create_dir(data.path().join("0.8.9"))?;
        assert!(prune_versions(data.path(), "0.8.11", Some(&linked), None)?.is_empty());
        assert!(data.path().join("0.8.9").is_dir());
        Ok(())
    }

    #[test]
    fn a_project_key_not_rewritten_for_a_month_goes() -> Result<()> {
        let data = tempfile::tempdir()?;
        fs::create_dir(data.path().join("keys"))?;
        for (name, days) in [("old", 40), ("recent", 2)] {
            let path = data.path().join("keys").join(name);
            fs::write(&path, "abc")?;
            let when = SystemTime::now() - Duration::from_secs(days * 24 * 3600);
            fs::File::options()
                .write(true)
                .open(&path)?
                .set_modified(when)?;
        }
        assert_eq!(prune_keys(data.path(), SystemTime::now()), 1);
        assert!(!data.path().join("keys/old").exists());
        assert!(data.path().join("keys/recent").exists());
        Ok(())
    }

    #[test]
    fn the_daily_pass_is_claimed_once_a_day() -> Result<()> {
        let state = tempfile::tempdir()?;
        let stamp = state.path().join("housekeeping");
        let now = SystemTime::now();
        assert!(claim(&stamp, now));
        assert!(
            !claim(&stamp, now),
            "a second command the same day does not start another"
        );
        assert!(claim(
            &stamp,
            SystemTime::now() + INTERVAL + Duration::from_secs(1)
        ));
        Ok(())
    }

    #[test]
    fn a_killed_commands_scratch_goes_after_a_day_and_a_live_one_stays() -> Result<()> {
        let state = tempfile::tempdir()?;
        fs::create_dir(state.path().join(".tmpOLD"))?;
        fs::create_dir(state.path().join(".tmpNEW"))?;
        fs::create_dir_all(state.path().join("executions/old-one"))?;
        fs::create_dir_all(state.path().join("executions/new-one"))?;
        fs::write(state.path().join("runs.sqlite3"), "")?;
        let ancient = SystemTime::now() - 3 * EXECUTION_AGE;
        for old in [".tmpOLD", "executions/old-one"] {
            fs::File::open(state.path().join(old))?.set_modified(ancient)?;
        }
        let removed = sweep_scratch(state.path(), SystemTime::now());
        assert_eq!(removed.len(), 2);
        assert!(state.path().join(".tmpNEW").is_dir());
        assert!(state.path().join("executions/new-one").is_dir());
        assert!(
            state.path().join("runs.sqlite3").is_file(),
            "the store is never swept"
        );
        Ok(())
    }
}
