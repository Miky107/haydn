//! GitLab as the provider of a merge request's reviews and checks (ADR
//! 0040), read through the `glab` CLI, which owns the sign-in. Only GET
//! requests run, so this adapter cannot change a merge request.
//!
//! The merge request must live in the project the run's `origin` remote
//! names; groups may nest.

use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;

use haydn_core::coordinator::{
    AuthorKind, CheckState, ProviderApproval, ProviderCheck, ProviderError, ProviderFailure,
    ProviderReview, ProviderThread, ports::ProviderApprovals,
};

use crate::github::OriginRemote;
use crate::process::capture;

const DEADLINE: Duration = Duration::from_secs(60);
const ANSWER_LIMIT: usize = 8 << 20;
const DIAGNOSTIC_LIMIT: usize = 64 * 1024;
const OPENING_LIMIT: usize = 500;

type Outcome<T> = std::result::Result<T, ProviderError>;

pub struct GitLab {
    program: OsString,
    change: Option<String>,
    origin: Box<dyn OriginRemote>,
}

/// A project as its origin names it: host and full path, groups included.
#[derive(Debug, PartialEq, Eq)]
pub struct Project {
    pub host: String,
    pub path: String,
}

impl Project {
    /// `https://host/group/sub/name[.git]` and `[user@]host:group/name[.git]`.
    pub fn parse(url: &str) -> Option<Self> {
        let (host, path) = match url.split_once("://") {
            Some(("https" | "ssh", rest)) => {
                let (authority, path) = rest.split_once('/')?;
                let host = authority
                    .rsplit_once('@')
                    .map_or(authority, |(_, host)| host);
                (host.split_once(':').map_or(host, |(host, _)| host), path)
            }
            Some(_) => return None,
            None => {
                let (authority, path) = url
                    .split_once(':')
                    .filter(|(host, _)| !host.contains('/'))?;
                (
                    authority
                        .rsplit_once('@')
                        .map_or(authority, |(_, host)| host),
                    path,
                )
            }
        };
        let path = path.trim_end_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        let parts: Vec<&str> = path.split('/').collect();
        let valid = parts.len() >= 2
            && parts.iter().all(|part| {
                !part.is_empty()
                    && !matches!(*part, "." | "..")
                    && part.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_')
                    })
            });
        (valid
            && !host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'))
        .then(|| Self {
            host: host.to_ascii_lowercase(),
            path: path.to_owned(),
        })
    }

    fn encoded(&self) -> String {
        self.path.replace('/', "%2F")
    }
}

impl GitLab {
    pub fn new(change: Option<String>, origin: Box<dyn OriginRemote>) -> Self {
        Self {
            program: "glab".into(),
            change,
            origin,
        }
    }

    pub fn with_program(mut self, program: impl Into<OsString>) -> Self {
        self.program = program.into();
        self
    }

    fn resolve(&self, repository: &Path) -> Outcome<(Project, u64)> {
        let text = self.change.as_deref().ok_or_else(|| {
            ProviderError::new(
                ProviderFailure::ChangeNotNamed,
                "name the merge request with --change",
            )
        })?;
        let number = text
            .trim()
            .rsplit(['!', '/'])
            .next()
            .and_then(|number| number.parse::<u64>().ok())
            .filter(|number| *number > 0)
            .ok_or_else(|| {
                ProviderError::new(
                    ProviderFailure::ChangeNotNamed,
                    "--change must end in the merge request number",
                )
            })?;
        let url = self
            .origin
            .url(repository)
            .map_err(|error| {
                ProviderError::new(
                    ProviderFailure::Failed,
                    format!("the origin remote could not be read: {error}"),
                )
            })?
            .ok_or_else(|| {
                ProviderError::new(
                    ProviderFailure::RepositoryMismatch,
                    "the repository has no origin remote",
                )
            })?;
        let project = Project::parse(&url).ok_or_else(|| {
            ProviderError::new(
                ProviderFailure::RepositoryMismatch,
                "the origin remote is not a GitLab project URL",
            )
        })?;
        if text.contains('/') && !text.trim_start_matches("https://").contains(&project.path) {
            return Err(ProviderError::new(
                ProviderFailure::RepositoryMismatch,
                format!("{text} is not in {}", project.path),
            ));
        }
        Ok((project, number))
    }

    fn api(&self, project: &Project, endpoint: &str) -> Outcome<Vec<u8>> {
        let mut command = Command::new(&self.program);
        command
            .args([
                "api",
                "--method",
                "GET",
                "--hostname",
                &project.host,
                "--paginate",
            ])
            .arg(endpoint)
            .env("GLAB_NO_PROMPT", "1")
            .env("NO_PROMPT", "1");
        let output =
            capture(command, DEADLINE, ANSWER_LIMIT, DIAGNOSTIC_LIMIT).map_err(|error| {
                match error.downcast_ref::<io::Error>() {
                    Some(cause) if cause.kind() == ErrorKind::NotFound => ProviderError::new(
                        ProviderFailure::ClientMissing,
                        "glab is not installed or not on PATH",
                    ),
                    _ => ProviderError::new(
                        ProviderFailure::Failed,
                        format!("glab did not run: {error}"),
                    ),
                }
            })?;
        let diagnostic = output.stderr.text();
        match output.exit_code {
            _ if output.timed_out => Err(ProviderError::new(
                ProviderFailure::Failed,
                "glab did not answer within 60 seconds",
            )),
            Some(0) => Ok(output.stdout.bytes),
            _ if diagnostic.contains("401") => Err(ProviderError::new(
                ProviderFailure::Unauthenticated,
                "GitLab refused glab's sign-in; run glab auth login",
            )),
            _ if diagnostic.contains("404") => Err(ProviderError::new(
                ProviderFailure::ChangeNotFound,
                "GitLab has no such merge request, or the signed-in account cannot see it",
            )),
            code => Err(ProviderError::new(
                ProviderFailure::Failed,
                format!(
                    "glab api failed ({}): {}",
                    code.map_or_else(|| "no exit code".to_owned(), |code| format!("exit {code}")),
                    diagnostic
                        .lines()
                        .next()
                        .unwrap_or("no message")
                        .chars()
                        .take(200)
                        .collect::<String>()
                ),
            )),
        }
    }
}

fn malformed(what: &str, error: serde_json::Error) -> ProviderError {
    ProviderError::new(
        ProviderFailure::Malformed,
        format!("glab returned {what} in an unexpected shape: {error}"),
    )
}

/// `glab api --paginate` prints each page's array one after another.
fn pages<T: for<'de> Deserialize<'de>>(
    bytes: &[u8],
) -> std::result::Result<Vec<T>, serde_json::Error> {
    let mut items = Vec::new();
    for page in serde_json::Deserializer::from_slice(bytes).into_iter::<Vec<T>>() {
        items.extend(page?);
    }
    Ok(items)
}

impl ProviderApprovals for GitLab {
    fn review(&self, repository: &Path) -> Outcome<ProviderReview> {
        let (project, number) = self.resolve(repository)?;
        let base = format!("projects/{}/merge_requests/{number}", project.encoded());
        let request: MergeRequest = serde_json::from_slice(&self.api(&project, &base)?)
            .map_err(|error| malformed("the merge request", error))?;
        let approvals: Approvals =
            serde_json::from_slice(&self.api(&project, &format!("{base}/approvals"))?)
                .map_err(|error| malformed("the approvals", error))?;
        let discussions: Vec<Discussion> =
            pages(&self.api(&project, &format!("{base}/discussions"))?)
                .map_err(|error| malformed("the discussions", error))?;
        let statuses = |sha: &str| -> Outcome<Vec<ProviderCheck>> {
            if !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(ProviderError::new(
                    ProviderFailure::Malformed,
                    "glab returned a commit id that is not one",
                ));
            }
            let endpoint = format!(
                "projects/{}/repository/commits/{sha}/statuses",
                project.encoded()
            );
            let statuses: Vec<Status> = pages(&self.api(&project, &endpoint)?)
                .map_err(|error| malformed("the commit statuses", error))?;
            Ok(statuses.into_iter().map(Status::observed).collect())
        };
        let checks = statuses(&request.sha)?;
        let base_sha = request.diff_refs.as_ref().map(|refs| refs.base_sha.clone());
        let base_checks = match &base_sha {
            Some(sha) => statuses(sha)?,
            None => Vec::new(),
        };
        Ok(map(
            project,
            number,
            request,
            approvals,
            discussions,
            checks,
            base_checks,
            base_sha,
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn map(
    project: Project,
    number: u64,
    request: MergeRequest,
    approvals: Approvals,
    discussions: Vec<Discussion>,
    checks: Vec<ProviderCheck>,
    base_checks: Vec<ProviderCheck>,
    base: Option<String>,
) -> ProviderReview {
    // GitLab resets approvals when new commits arrive, so those it still
    // lists are on the current head.
    let approvals = approvals
        .approved_by
        .into_iter()
        .map(|entry| ProviderApproval {
            reviewer: entry.user.username,
            commit: request.sha.clone(),
        })
        .collect();
    let threads = discussions
        .into_iter()
        .filter_map(|discussion| {
            let first = discussion.notes.into_iter().next()?;
            (first.resolvable && !first.resolved).then(|| ProviderThread {
                path: first
                    .position
                    .as_ref()
                    .and_then(|position| position.new_path.clone()),
                line: first
                    .position
                    .as_ref()
                    .and_then(|position| position.new_line),
                author: first
                    .author
                    .map_or_else(|| "unknown".to_owned(), |author| author.username),
                author_kind: AuthorKind::Human,
                opening: first.body.chars().take(OPENING_LIMIT).collect(),
            })
        })
        .collect();
    ProviderReview {
        change: format!("{}!{number}", project.path),
        head: request.sha,
        reviewers: request
            .reviewers
            .into_iter()
            .map(|user| user.username)
            .collect(),
        approvals,
        base,
        head_ref: request.source_branch,
        base_ref: request.target_branch,
        draft: request.draft,
        mergeable: request.detailed_merge_status,
        checks,
        base_checks,
        threads,
    }
}

#[derive(Deserialize)]
struct MergeRequest {
    sha: String,
    #[serde(default)]
    draft: bool,
    detailed_merge_status: Option<String>,
    diff_refs: Option<DiffRefs>,
    #[serde(default)]
    reviewers: Vec<User>,
    source_branch: Option<String>,
    target_branch: Option<String>,
}

#[derive(Deserialize)]
struct DiffRefs {
    base_sha: String,
}

#[derive(Deserialize)]
struct User {
    username: String,
}

#[derive(Deserialize)]
struct Approvals {
    #[serde(default)]
    approved_by: Vec<Approver>,
}

#[derive(Deserialize)]
struct Approver {
    user: User,
}

#[derive(Deserialize)]
struct Discussion {
    #[serde(default)]
    notes: Vec<Note>,
}

#[derive(Deserialize)]
struct Note {
    #[serde(default)]
    body: String,
    author: Option<User>,
    #[serde(default)]
    resolvable: bool,
    #[serde(default)]
    resolved: bool,
    position: Option<Position>,
}

#[derive(Deserialize)]
struct Position {
    new_path: Option<String>,
    new_line: Option<u64>,
}

#[derive(Deserialize)]
struct Status {
    name: String,
    status: String,
    target_url: Option<String>,
}

impl Status {
    fn observed(self) -> ProviderCheck {
        let state = match self.status.as_str() {
            "success" => CheckState::Passed,
            "skipped" | "manual" => CheckState::Skipped,
            "pending"
            | "running"
            | "created"
            | "waiting_for_resource"
            | "preparing"
            | "scheduled" => CheckState::Pending,
            _ => CheckState::Failed,
        };
        ProviderCheck {
            name: self.name,
            producer: "gitlab-ci".to_owned(),
            state,
            url: self.target_url,
        }
    }
}

/// Whether `url` names a GitLab project: a host whose name says so, or one
/// `glab` is configured for.
pub fn hosts_project(url: &str) -> bool {
    Project::parse(url).is_some_and(|project| project.host.contains("gitlab"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_groups_are_part_of_the_project() {
        let project = Project::parse("git@gitlab.example.com:group/sub/app.git").unwrap();
        assert_eq!(
            (project.host.as_str(), project.path.as_str()),
            ("gitlab.example.com", "group/sub/app")
        );
        assert_eq!(project.encoded(), "group%2Fsub%2Fapp");
        assert!(Project::parse("https://gitlab.com/solo").is_none());
        assert!(Project::parse("https://gitlab.com/a/../b").is_none());
    }

    #[test]
    fn a_merge_request_maps_to_the_provider_review() {
        let request: MergeRequest = serde_json::from_str(
            r#"{"sha":"aa11","draft":true,"detailed_merge_status":"ci_still_running",
                "diff_refs":{"base_sha":"bb22"},"reviewers":[{"username":"ana"}]}"#,
        )
        .unwrap();
        let approvals: Approvals =
            serde_json::from_str(r#"{"approved_by":[{"user":{"username":"bo"}}]}"#).unwrap();
        let discussions: Vec<Discussion> = pages(
            br#"[{"notes":[{"body":"why?","author":{"username":"ana"},"resolvable":true,"resolved":false,
                 "position":{"new_path":"a.rb","new_line":3}}]},
               {"notes":[{"body":"ok","resolvable":true,"resolved":true}]}]
               [{"notes":[{"body":"general","resolvable":false}]}]"#,
        )
        .unwrap();
        let statuses: Vec<Status> = serde_json::from_str(
            r#"[{"name":"test","status":"failed"},{"name":"lint","status":"running"}]"#,
        )
        .unwrap();
        let checks = statuses.into_iter().map(Status::observed).collect();
        let review = map(
            Project::parse("https://gitlab.com/g/app.git").unwrap(),
            7,
            request,
            approvals,
            discussions,
            checks,
            Vec::new(),
            Some("bb22".into()),
        );
        assert_eq!(review.change, "g/app!7");
        assert_eq!(review.approvals[0].commit, "aa11");
        assert_eq!(review.threads.len(), 1);
        assert_eq!(review.threads[0].line, Some(3));
        let states: Vec<_> = review.checks.iter().map(|check| check.state).collect();
        assert_eq!(states, [CheckState::Failed, CheckState::Pending]);
    }

    struct Origin(&'static str);

    impl OriginRemote for Origin {
        fn url(&self, _: &Path) -> haydn_core::Result<Option<String>> {
            Ok(Some(self.0.to_owned()))
        }
    }

    #[test]
    fn a_merge_request_is_read_with_get_requests_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let script = format!(
            r#"#!/bin/sh
[ "$1" = ready ] && exit 0
echo "$*" >> '{log}'
case "$*" in
*/merge_requests/7/approvals) echo '{{"approved_by":[]}}' ;;
*/merge_requests/7/discussions) echo '[]' ;;
*/statuses) echo '[{{"name":"test","status":"success"}}]' ;;
*/merge_requests/7) echo '{{"sha":"aa11","diff_refs":{{"base_sha":"bb22"}}}}' ;;
*) exit 1 ;;
esac
"#,
            log = log.display()
        );
        let program = dir.path().join("glab");
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A test thread that forks while the script is still open for
        // writing makes the first exec fail as busy; wait that out.
        for _ in 0..200 {
            match Command::new(&program).arg("ready").output() {
                Err(error) if error.raw_os_error() == Some(26) => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                _ => break,
            }
        }
        let review = GitLab::new(
            Some("!7".into()),
            Box::new(Origin("git@gitlab.com:g/sub/app.git")),
        )
        .with_program(&program)
        .review(Path::new("/repo"))
        .unwrap();
        assert_eq!(
            (review.head.as_str(), review.base.as_deref()),
            ("aa11", Some("bb22"))
        );
        assert_eq!(review.checks[0].state, CheckState::Passed);
        let calls = std::fs::read_to_string(log).unwrap();
        assert_eq!(calls.lines().count(), 5);
        for call in calls.lines() {
            assert!(
                call.starts_with(
                    "api --method GET --hostname gitlab.com --paginate projects/g%2Fsub%2Fapp/"
                ),
                "{call}"
            );
        }
    }
}
