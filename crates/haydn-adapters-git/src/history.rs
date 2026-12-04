//! What Git says about a change against the default branch (ADR 0086): which
//! branches carry work, whether the default branch merged a change (by
//! reachability, by the same diff in one commit, or by the same tree), and
//! whether a later commit undid it (a `This reverts commit` line, or the same
//! diff applied backwards, compared by patch-id). Nothing here reads a model's
//! opinion, a transcript or the network.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use haydn_core::Result;
use haydn_core::repository::{BranchInfo, Lineage, LineageQuery, WorkingState};
use sha2::{Digest, Sha256};

use super::{git, git_unless, git_with, snapshot_working_tree};

/// The most branches listed, and commits of the default branch compared.
const BRANCHES: usize = 200;
const COMMITS: usize = 500;
/// The most commits of one change whose reverts are looked for.
const CHANGE: usize = 50;
const LOG_LIMIT: usize = 32 * 1024 * 1024;
const SMALL: usize = 64 * 1024;

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).trim().to_owned()
}

/// A full object name: 40 or 64 hexadecimal characters.
fn object(name: &str) -> bool {
    matches!(name.len(), 40 | 64) && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// A branch name that is safe to put after `refs/heads/`.
fn branch_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.chars().any(|c| c.is_control() || c == ' ')
        && !name.contains("..")
}

/// The commit a name resolves to, when it does.
fn commit_of(root: &Path, name: &str) -> Option<String> {
    let revision = format!("{name}^{{commit}}");
    let found = git_unless(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            &revision,
        ],
        SMALL,
        Some(1),
    )
    .ok()??;
    let found = text(found);
    object(&found).then_some(found)
}

/// The default branch's newest commit, from the local branch or, failing
/// that, the remote's.
fn default_tip(root: &Path, default: &str) -> Option<String> {
    if !branch_name(default) {
        return None;
    }
    commit_of(root, &format!("refs/heads/{default}"))
        .or_else(|| commit_of(root, &format!("refs/remotes/origin/{default}")))
}

fn count(root: &Path, range: &str) -> u32 {
    git(root, &["rev-list", "--count", range], SMALL)
        .ok()
        .and_then(|bytes| text(bytes).parse().ok())
        .unwrap_or(0)
}

/// The checkouts of the repository and the branch each has checked out.
fn checkouts(root: &Path) -> BTreeMap<String, PathBuf> {
    let mut found = BTreeMap::new();
    let Ok(listing) = git(root, &["worktree", "list", "--porcelain"], 1024 * 1024) else {
        return found;
    };
    let listing = String::from_utf8_lossy(&listing);
    let mut path: Option<PathBuf> = None;
    for line in listing.lines() {
        if let Some(rest) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(rest));
        } else if let Some(name) = line.strip_prefix("branch refs/heads/")
            && let Some(path) = &path
        {
            found.insert(name.to_owned(), path.clone());
        }
    }
    found
}

pub(super) fn branches(root: &Path, default: &str) -> Result<Vec<BranchInfo>> {
    let listing = git(
        root,
        &[
            "for-each-ref",
            "--format=%(refname:short)%09%(objectname)%09%(committerdate:unix)",
            "refs/heads",
        ],
        4 * 1024 * 1024,
    )?;
    let tip = default_tip(root, default);
    let checked_out = checkouts(root);
    let mut found = Vec::new();
    for line in String::from_utf8_lossy(&listing).lines() {
        let mut parts = line.split('\t');
        let (Some(name), Some(commit), Some(time)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if name == default || !object(commit) || found.len() == BRANCHES {
            continue;
        }
        let ahead = match &tip {
            Some(tip) => count(root, &format!("{tip}..{commit}")),
            None => count(root, commit),
        };
        found.push(BranchInfo {
            name: name.to_owned(),
            tip: commit.to_owned(),
            tip_ms: time.parse::<u64>().unwrap_or(0).saturating_mul(1000),
            ahead,
            checkout: checked_out.get(name).cloned(),
        });
    }
    Ok(found)
}

pub(super) fn working_state(root: &Path) -> Result<WorkingState> {
    Ok(WorkingState {
        head_tree: commit_of(root, "HEAD").and_then(|_| {
            git_unless(
                root,
                &["rev-parse", "--verify", "--quiet", "HEAD^{tree}"],
                SMALL,
                Some(1),
            )
            .ok()
            .flatten()
            .map(text)
        }),
        working_tree: snapshot_working_tree(root)?,
    })
}

/// The patch-id of each commit a `git log -p` listing holds, by commit.
fn patch_ids(root: &Path, listing: Vec<u8>) -> Vec<(String, String)> {
    let Ok(output) = git_with(
        root,
        &["patch-id", "--stable"],
        &[],
        Some(listing),
        SMALL * 16,
    ) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output)
        .lines()
        .filter_map(|line| {
            let (id, commit) = line.split_once(' ')?;
            Some((id.to_owned(), commit.trim().to_owned()))
        })
        .collect()
}

/// The patch-id of the whole diff from `from` to `to`.
fn diff_id(root: &Path, from: &str, to: &str) -> Option<String> {
    let diff = git(root, &["diff", "--binary", from, to], LOG_LIMIT).ok()?;
    if diff.is_empty() {
        return None;
    }
    let output = git_with(root, &["patch-id", "--stable"], &[], Some(diff), SMALL).ok()?;
    let output = text(output);
    output
        .split(' ')
        .next()
        .map(str::to_owned)
        .filter(|id| !id.is_empty())
}

/// Patch-ids of the commits in `range`, newest first, as the diffs they made
/// (`inverse` false) or the diffs that undo them.
fn log_ids(root: &Path, arguments: &[&str], inverse: bool) -> Vec<(String, String)> {
    let limit = COMMITS.to_string();
    let mut command = vec![
        "log",
        "-p",
        "--no-merges",
        "--format=commit %H",
        "-n",
        &limit,
    ];
    if inverse {
        command.push("-R");
    }
    command.extend_from_slice(arguments);
    match git(root, &command, LOG_LIMIT) {
        Ok(listing) => patch_ids(root, listing),
        Err(_) => Vec::new(),
    }
}

/// The commits of a change, and the commit its first one grew from. A
/// change the default branch has not merged is the commits beyond it; a
/// merged one is what its tip holds since the tree the work started from.
fn change_commits(
    root: &Path,
    query: &LineageQuery<'_>,
    tip: &str,
    base: &Option<String>,
) -> Vec<String> {
    let range = match base {
        Some(base) => format!("{base}..{tip}"),
        None => {
            let Some(started) = query.base_tree else {
                return Vec::new();
            };
            let limit = COMMITS.to_string();
            let Ok(walk) = git(
                root,
                &["log", "--first-parent", "--format=%H %T", "-n", &limit, tip],
                LOG_LIMIT,
            ) else {
                return Vec::new();
            };
            let walk = String::from_utf8_lossy(&walk).into_owned();
            let Some(origin) = walk.lines().find_map(|line| {
                let (commit, tree) = line.split_once(' ')?;
                (tree == started).then(|| commit.to_owned())
            }) else {
                return Vec::new();
            };
            format!("{origin}..{tip}")
        }
    };
    git(
        root,
        &[
            "rev-list",
            "--no-merges",
            "--reverse",
            "-n",
            &CHANGE.to_string(),
            &range,
        ],
        LOG_LIMIT,
    )
    .map(|bytes| text(bytes).lines().map(str::to_owned).collect())
    .unwrap_or_default()
}

pub(super) fn lineage(root: &Path, query: &LineageQuery<'_>) -> Result<Lineage> {
    let mut out = Lineage {
        default_tip: default_tip(root, query.default),
        ..Lineage::default()
    };
    out.tip = query
        .branch
        .filter(|name| branch_name(name))
        .and_then(|name| commit_of(root, &format!("refs/heads/{name}")))
        .or_else(|| {
            query
                .head
                .filter(|head| object(head))
                .and_then(|head| commit_of(root, head))
        });
    if let Some(tip) = &out.tip {
        out.tip_ms = git(root, &["log", "-1", "--format=%ct", tip], SMALL)
            .ok()
            .and_then(|bytes| text(bytes).parse::<u64>().ok())
            .map(|seconds| seconds.saturating_mul(1000));
    }
    let Some(default_tip) = out.default_tip.clone() else {
        return Ok(out);
    };
    // A tree on the default branch that a passing receipt verified, unless the
    // work changed nothing from where it started.
    let limit = COMMITS.to_string();
    if let Ok(walk) = git(
        root,
        &["log", "--format=%H %T", "-n", &limit, &default_tip],
        LOG_LIMIT,
    ) {
        let walk = String::from_utf8_lossy(&walk).into_owned();
        out.tree_on_default = walk.lines().find_map(|line| {
            let (commit, tree) = line.split_once(' ')?;
            (query.base_tree != Some(tree) && query.verified.iter().any(|seen| seen == tree))
                .then(|| commit.to_owned())
        });
    }
    let Some(tip) = out.tip.clone() else {
        return Ok(out);
    };
    out.reachable = git_unless(
        root,
        &["merge-base", "--is-ancestor", &tip, &default_tip],
        SMALL,
        Some(1),
    )?
    .is_some();
    out.ahead = count(root, &format!("{default_tip}..{tip}"));
    let base = if out.reachable {
        None
    } else {
        git_unless(root, &["merge-base", &default_tip, &tip], SMALL, Some(1))
            .ok()
            .flatten()
            .map(text)
            .filter(|base| object(base))
    };
    if !out.reachable
        && let Some(base) = &base
    {
        // The whole change as one diff, found as one commit of the default branch.
        if let Some(whole) = diff_id(root, base, &tip) {
            let range = format!("{base}..{default_tip}");
            out.squashed_into = log_ids(root, &[&range], false)
                .into_iter()
                .find_map(|(id, commit)| (id == whole).then_some(commit));
        }
        out.changed = git(root, &["diff", "--name-only", base, &tip], 4 * 1024 * 1024)
            .map(|bytes| text(bytes).lines().take(200).map(str::to_owned).collect())
            .unwrap_or_default();
    }
    // A change the default branch took in can only have been undone since.
    if !(out.reachable || out.squashed_into.is_some()) {
        return Ok(out);
    }
    let commits = if out.squashed_into.is_some() {
        Vec::new()
    } else {
        change_commits(root, query, &tip, &base)
    };
    let after = if out.reachable {
        format!("{tip}..{default_tip}")
    } else {
        format!("{}..{default_tip}", base.as_deref().unwrap_or(&tip))
    };
    out.reverted_by = reverted_by(root, &commits, &tip, base.as_deref(), &after);
    Ok(out)
}

/// The commit that undoes the change: the whole diff backwards, or a
/// commit for each of the change's commits, by message or by diff.
fn reverted_by(
    root: &Path,
    commits: &[String],
    tip: &str,
    base: Option<&str>,
    after: &str,
) -> Option<String> {
    let later = log_ids(root, &[after], false);
    if later.is_empty() {
        return None;
    }
    // The whole change undone at once, which also covers a squashed one.
    let origin = base
        .map(str::to_owned)
        .or_else(|| commits.first().map(|first| format!("{first}^")));
    if let Some(origin) = origin
        && let Some(whole) = diff_id(root, tip, &origin)
        && let Some((_, commit)) = later.iter().find(|(id, _)| *id == whole)
    {
        return Some(commit.clone());
    }
    if commits.is_empty() {
        return None;
    }
    let messages = git(
        root,
        &[
            "log",
            "--no-merges",
            "--format=%H%x1f%B%x1e",
            "-n",
            &COMMITS.to_string(),
            after,
        ],
        LOG_LIMIT,
    )
    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    .unwrap_or_default();
    let mut by_message: BTreeMap<&str, &str> = BTreeMap::new();
    for record in messages.split('\u{1e}') {
        let Some((commit, body)) = record.trim().split_once('\u{1f}') else {
            continue;
        };
        for line in body.lines() {
            if let Some(rest) = line.trim().strip_prefix("This reverts commit ") {
                let target = rest.trim_end_matches('.');
                by_message.entry(target).or_insert(commit);
            }
        }
    }
    // The diff of each commit, backwards, by the commits that made it.
    let arguments: Vec<&str> = std::iter::once("--no-walk=unsorted")
        .chain(commits.iter().map(String::as_str))
        .collect();
    let inverse = log_ids(root, &arguments, true);
    let mut undone_by = None;
    for commit in commits {
        let by_diff = inverse
            .iter()
            .find(|(_, own)| own == commit)
            .and_then(|(id, _)| later.iter().find(|(seen, _)| seen == id))
            .map(|(_, reverting)| reverting.as_str());
        // A commit with no diff has nothing to undo.
        let has_diff = inverse.iter().any(|(_, own)| own == commit);
        let reverting = by_message.get(commit.as_str()).copied().or(by_diff);
        match (reverting, has_diff) {
            (Some(reverting), _) => undone_by = undone_by.or(Some(reverting.to_owned())),
            (None, true) => return None,
            (None, false) => {}
        }
    }
    undone_by
}

/// The project key: the smallest root commit of the repository, the same in
/// every clone. A repository without commits or with a shallow history has a
/// key that names its directory instead.
pub(super) fn project_key(common_dir: &Path) -> Option<String> {
    let directory = |common_dir: &Path| {
        let digest = Sha256::digest(common_dir.as_os_str().as_encoded_bytes());
        let digest: String = digest[..8]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        format!("dir-{digest}")
    };
    if common_dir.join("shallow").exists() {
        return Some(directory(common_dir));
    }
    let roots = git(
        common_dir,
        &["rev-list", "--max-parents=0", "--all"],
        4 * 1024 * 1024,
    )
    .ok()?;
    let roots = text(roots);
    Some(
        roots
            .lines()
            .filter(|root| object(root))
            .min()
            .map_or_else(|| directory(common_dir), str::to_owned),
    )
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use haydn_core::repository::{LineageQuery, RepositoryProvider, RepositoryView};

    use super::super::GitRepositories;
    use super::project_key;

    /// A scratch repository. Commits are made with plumbing, as the
    /// repository's other fixtures do, so no hook of the machine runs.
    struct Scratch {
        _folder: tempfile::TempDir,
        root: std::path::PathBuf,
    }

    impl Scratch {
        fn new() -> Self {
            let folder = tempfile::tempdir().unwrap();
            let root = fs::canonicalize(folder.path()).unwrap().join("repo");
            fs::create_dir(&root).unwrap();
            let scratch = Self {
                _folder: folder,
                root,
            };
            scratch.git(&["init", "-q", "-b", "main"]);
            scratch.write("README", "one\n");
            scratch.commit("start");
            scratch
        }

        fn git(&self, args: &[&str]) -> String {
            let output = Command::new("git")
                .arg("-C")
                .arg(&self.root)
                .env("GIT_AUTHOR_NAME", "Fixture")
                .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
                .env("GIT_COMMITTER_NAME", "Fixture")
                .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}: {output:?}");
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        }

        fn write(&self, name: &str, text: &str) {
            fs::write(self.root.join(name), text).unwrap();
        }

        /// A commit of the index on the checked-out branch, with `parents`
        /// beyond HEAD.
        fn commit_with(&self, message: &str, others: &[&str]) -> String {
            self.git(&["add", "-A"]);
            let tree = self.git(&["write-tree"]);
            let head = Command::new("git")
                .arg("-C")
                .arg(&self.root)
                .args(["rev-parse", "--verify", "--quiet", "HEAD"])
                .output()
                .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
                .unwrap();
            let mut args = vec!["commit-tree", tree.as_str(), "-m", message];
            if !head.is_empty() {
                args.extend(["-p", head.as_str()]);
            }
            for other in others {
                args.extend(["-p", other]);
            }
            let commit = self.git(&args);
            self.git(&["reset", "-q", "--hard", &commit]);
            commit
        }

        fn commit(&self, message: &str) -> String {
            self.commit_with(message, &[])
        }

        fn view(&self) -> Box<dyn RepositoryView> {
            GitRepositories.open(&self.root).unwrap()
        }

        fn lineage(&self, branch: Option<&str>) -> haydn_core::repository::Lineage {
            self.view()
                .lineage(&LineageQuery {
                    default: "main",
                    branch,
                    ..LineageQuery::default()
                })
                .unwrap()
        }

        /// The default branch takes in `branch` with a merge commit.
        fn merge(&self, branch: &str) {
            let tip = self.git(&["rev-parse", branch]);
            self.git(&["switch", "-q", "main"]);
            self.git(&["read-tree", "-m", "-u", &tip]);
            self.commit_with(&format!("merge {branch}"), &[&tip]);
        }

        fn fast_forward(&self, branch: &str) {
            self.git(&["switch", "-q", "main"]);
            self.git(&["merge", "-q", "--ff-only", branch]);
        }
    }

    #[test]
    fn a_branch_with_commits_is_ahead_and_not_merged() {
        let repo = Scratch::new();
        repo.git(&["switch", "-q", "-c", "work"]);
        repo.write("a", "a\n");
        let tip = repo.commit("add a");
        repo.git(&["switch", "-q", "main"]);
        let lineage = repo.lineage(Some("work"));
        assert_eq!(lineage.tip.as_deref(), Some(tip.as_str()));
        assert_eq!((lineage.ahead, lineage.reachable), (1, false));
        assert!(lineage.squashed_into.is_none() && lineage.reverted_by.is_none());
        assert_eq!(lineage.changed, ["a"]);
        let listed = repo.view().branches("main").unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!((listed[0].name.as_str(), listed[0].ahead), ("work", 1));
    }

    #[test]
    fn a_branch_the_default_took_in_is_reachable() {
        let repo = Scratch::new();
        repo.git(&["switch", "-q", "-c", "work"]);
        repo.write("a", "a\n");
        repo.commit("add a");
        repo.git(&["switch", "-q", "main"]);
        repo.merge("work");
        let lineage = repo.lineage(Some("work"));
        assert!(lineage.reachable && lineage.ahead == 0);
        assert!(lineage.reverted_by.is_none());
    }

    #[test]
    fn a_squashed_change_is_found_by_its_whole_diff() {
        let repo = Scratch::new();
        repo.git(&["switch", "-q", "-c", "work"]);
        repo.write("a", "a\n");
        repo.commit("add a");
        repo.write("b", "b\n");
        repo.commit("add b");
        repo.git(&["switch", "-q", "main"]);
        repo.write("unrelated", "x\n");
        repo.commit("unrelated");
        repo.git(&["merge", "-q", "--squash", "work"]);
        let squash = repo.commit("work (#1)");
        let lineage = repo.lineage(Some("work"));
        assert!(!lineage.reachable);
        assert_eq!(lineage.squashed_into, Some(squash));
    }

    #[test]
    fn a_revert_is_found_by_its_message_and_by_its_inverse_patch() {
        // The message names the reverted commit.
        let repo = Scratch::new();
        repo.git(&["switch", "-q", "-c", "work"]);
        repo.write("a", "a\n");
        repo.commit("add a");
        repo.git(&["switch", "-q", "main"]);
        repo.merge("work");
        let base_tree = {
            let first = repo.git(&["rev-list", "--max-parents=0", "HEAD"]);
            repo.git(&["rev-parse", &format!("{first}^{{tree}}")])
        };
        let merged = repo.git(&["rev-parse", "HEAD"]);
        repo.git(&["revert", "--no-commit", "-m", "1", &merged]);
        repo.commit(&format!("Revert merge\n\nThis reverts commit {merged}."));
        let lineage = repo
            .view()
            .lineage(&LineageQuery {
                default: "main",
                branch: Some("work"),
                base_tree: Some(&base_tree),
                ..LineageQuery::default()
            })
            .unwrap();
        assert!(lineage.reachable);
        assert!(lineage.reverted_by.is_some(), "{lineage:?}");

        // A hand-written undo, with no message to say so, is the diff backwards.
        let repo = Scratch::new();
        repo.git(&["switch", "-q", "-c", "work"]);
        repo.write("a", "a\n");
        let change = repo.commit("add a");
        repo.git(&["switch", "-q", "main"]);
        repo.fast_forward("work");
        let start_tree = repo.git(&["rev-parse", &format!("{change}^^{{tree}}")]);
        fs::remove_file(repo.root.join("a")).unwrap();
        let undo = repo.commit("take a out again");
        let lineage = repo
            .view()
            .lineage(&LineageQuery {
                default: "main",
                branch: Some("work"),
                base_tree: Some(&start_tree),
                ..LineageQuery::default()
            })
            .unwrap();
        assert_eq!(lineage.reverted_by, Some(undo));
    }

    #[test]
    fn a_change_with_a_commit_nothing_undid_is_not_reverted() {
        let repo = Scratch::new();
        let start_tree = repo.git(&["rev-parse", "HEAD^{tree}"]);
        repo.git(&["switch", "-q", "-c", "work"]);
        repo.write("a", "a\n");
        repo.commit("add a");
        repo.write("b", "b\n");
        let second = repo.commit("add b");
        repo.git(&["switch", "-q", "main"]);
        repo.fast_forward("work");
        // Only the second commit is undone: the change stands.
        repo.git(&["revert", "--no-commit", &second]);
        repo.commit(&format!("Revert b\n\nThis reverts commit {second}."));
        let lineage = repo
            .view()
            .lineage(&LineageQuery {
                default: "main",
                branch: Some("work"),
                base_tree: Some(&start_tree),
                ..LineageQuery::default()
            })
            .unwrap();
        assert!(lineage.reachable);
        assert!(lineage.reverted_by.is_none(), "{lineage:?}");
    }

    #[test]
    fn a_verified_tree_on_the_default_branch_names_its_commit_once_the_branch_is_gone() {
        let repo = Scratch::new();
        let start_tree = repo.git(&["rev-parse", "HEAD^{tree}"]);
        repo.write("a", "a\n");
        let landed = repo.commit("add a");
        let verified = repo.git(&["rev-parse", "HEAD^{tree}"]);
        let query = |trees: &[String]| {
            let trees = trees.to_vec();
            repo.view()
                .lineage(&LineageQuery {
                    default: "main",
                    branch: Some("gone"),
                    verified: &trees,
                    base_tree: Some(&start_tree),
                    ..LineageQuery::default()
                })
                .unwrap()
        };
        assert_eq!(query(&[verified]).tree_on_default, Some(landed));
        // Work that changed nothing is not merged work.
        assert_eq!(
            query(std::slice::from_ref(&start_tree)).tree_on_default,
            None
        );
    }

    #[test]
    fn the_working_state_tells_uncommitted_work_from_committed() {
        let repo = Scratch::new();
        let state = repo.view().working_state().unwrap();
        assert!(!state.dirty());
        repo.write("new", "n\n");
        let state = repo.view().working_state().unwrap();
        assert!(state.dirty());
        assert_ne!(
            state.head_tree.as_deref(),
            Some(state.working_tree.as_str())
        );
    }

    #[test]
    fn the_project_key_is_the_smallest_root_commit() {
        let repo = Scratch::new();
        let root = repo.git(&["rev-list", "--max-parents=0", "HEAD"]);
        let common = repo.root.join(".git");
        assert_eq!(project_key(&common), Some(root));
        assert_eq!(GitRepositories.project_key(&common), project_key(&common));
    }
}
