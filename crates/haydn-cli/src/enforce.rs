//! Enforcement that does not depend on a host's hooks (ADR 0105): the git
//! `pre-push` hook Haydn installs by itself and runs, and what the commands
//! know about whether the host's hooks fire.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use haydn_adapters_git::pre_push::{self, Depth};
use haydn_adapters_system::pathfs;
use haydn_core::egress::PushSpec;
use haydn_core::enforcement::GitHook;

/// Where `haydn hook` is called from: a host's hook point, or git.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Host(haydn_core::hooks::HookPoint),
    GitPrePush,
}

impl std::str::FromStr for Target {
    type Err = String;

    fn from_str(name: &str) -> std::result::Result<Self, String> {
        match name {
            "git-pre-push" => Ok(Self::GitPrePush),
            other => other.parse().map(Self::Host),
        }
    }
}

/// The state of the git hook for the checkout of `directory`, installing or
/// repairing it first. Anything that goes wrong leaves the command it
/// belongs to alone: a hook Haydn cannot write is shown, not fatal.
pub fn git_hook(directory: &Path, depth: Depth) -> Option<GitHook> {
    pre_push::ensure(directory, &std::env::current_exe().ok()?, depth)
}

/// Where a hook binary older than the store leaves its mark, next to the store.
fn skew_marker(store: &Path) -> PathBuf {
    store.with_file_name("hook-skew")
}

/// A hook that could not read the store because a newer release wrote it
/// allows the event, and leaves this mark for the commands that can.
pub fn mark_skew(store: &Path, now_ms: u64) {
    let newer = haydn_adapters_sqlite::status(store)
        .is_ok_and(|status| status.compatibility == haydn_core::store::Compatibility::Newer);
    if newer {
        let _ = pathfs::write(skew_marker(store), now_ms.to_string());
    }
}

/// When a hook binary older than the store last failed to read it.
pub fn skew_ms(store: &Path) -> Option<u64> {
    pathfs::read_to_string(skew_marker(store))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// `git push` reported by git's `pre-push` hook: the remote's name and URL
/// as arguments, and a line per ref on standard input.
pub fn spec_of(arguments: &[String], input: &str) -> PushSpec {
    let zero = |sha: &str| sha.bytes().all(|byte| byte == b'0');
    let mut spec = PushSpec {
        remote: arguments.first().cloned(),
        ..PushSpec::default()
    };
    for line in input.lines() {
        let mut words = line.split_whitespace();
        let (Some(_local_ref), Some(local), Some(remote_ref)) =
            (words.next(), words.next(), words.next())
        else {
            continue;
        };
        // A deletion sends nothing.
        if !zero(local) {
            spec.refspecs.push(format!("{local}:{remote_ref}"));
        }
    }
    spec
}

/// What the hook prints when it holds a push, for the agent that pushed.
pub fn held(reason: &str) -> String {
    format!("{reason}\nThe push was not made. Fix what is named above and push again.")
}

/// Read all of standard input for the git hook.
pub fn read_stdin() -> String {
    let mut text = String::new();
    let _ = std::io::stdin().lock().read_to_string(&mut text);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_reports_one_line_per_ref_and_a_deletion_sends_nothing() {
        let a = "a".repeat(40);
        let zero = "0".repeat(40);
        let input = format!(
            "refs/heads/topic {a} refs/heads/topic {zero}\n(delete) {zero} refs/heads/old {a}\n"
        );
        let spec = spec_of(&["origin".to_owned(), "url".to_owned()], &input);
        assert_eq!(spec.remote.as_deref(), Some("origin"));
        assert_eq!(spec.refspecs, [format!("{a}:refs/heads/topic")]);
    }

    #[test]
    fn the_hook_target_reads_git_and_every_host_point() {
        assert_eq!("git-pre-push".parse(), Ok(Target::GitPrePush));
        assert!(matches!("stop".parse(), Ok(Target::Host(_))));
        assert!("nope".parse::<Target>().is_err());
    }
}
