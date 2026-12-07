//! GitHub as the provider of a change's reviews and checks (ADR 0040), read
//! through the `gh` CLI. `gh` owns the sign-in: haydn passes no credential
//! and reads none. Only GET requests and one fixed GraphQL query run, so this
//! adapter cannot change a pull request.
//!
//! The pull request must live in the repository the run's `origin` remote
//! names. An agent can choose which pull request to name but not which
//! repository the review is read from.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;

use haydn_core::Result;
use haydn_core::coordinator::{
    AuthorKind, CheckState, ProviderApproval, ProviderCheck, ProviderError, ProviderFailure,
    ProviderReview, ProviderThread, ports::ProviderApprovals,
};

use crate::process::{Capture, capture};

const DEADLINE: Duration = Duration::from_secs(60);
const ANSWER_LIMIT: usize = 8 << 20;
const DIAGNOSTIC_LIMIT: usize = 64 * 1024;
const DETAIL_LIMIT: usize = 200;

/// Reviews that count come from people GitHub itself lets approve.
const APPROVERS: [&str; 3] = ["OWNER", "MEMBER", "COLLABORATOR"];

type Outcome<T> = std::result::Result<T, ProviderError>;

/// Where a repository's `origin` remote points.
pub trait OriginRemote {
    /// The configured URL, or `None` when there is no `origin`.
    fn url(&self, repository: &Path) -> Result<Option<String>>;
}

/// Reads one pull request's review state with `gh api`.
pub struct GitHub {
    program: OsString,
    change: Option<String>,
    origin: Box<dyn OriginRemote>,
}

impl GitHub {
    /// `change` names the pull request: `OWNER/REPO#N`, `#N`, `N` or its
    /// URL. The last two forms leave the repository to the origin remote.
    pub fn new(change: Option<String>, origin: Box<dyn OriginRemote>) -> Self {
        Self {
            program: "gh".into(),
            change,
            origin,
        }
    }

    /// Run another executable in place of `gh`.
    pub fn with_program(mut self, program: impl Into<OsString>) -> Self {
        self.program = program.into();
        self
    }

    fn resolve(&self, repository: &Path) -> Outcome<(Remote, u64)> {
        let text = self.change.as_deref().ok_or_else(|| {
            ProviderError::new(
                ProviderFailure::ChangeNotNamed,
                "name the pull request with --change",
            )
        })?;
        let named = Named::parse(text).ok_or_else(|| {
            ProviderError::new(
                ProviderFailure::ChangeNotNamed,
                "--change must be OWNER/REPO#N, #N, N or a pull request URL",
            )
        })?;
        let mismatch =
            |detail: &str| ProviderError::new(ProviderFailure::RepositoryMismatch, detail);
        let url = self
            .origin
            .url(repository)
            .map_err(|error| {
                ProviderError::new(
                    ProviderFailure::Failed,
                    format!("the origin remote could not be read: {error}"),
                )
            })?
            .ok_or_else(|| mismatch("the repository has no origin remote to read reviews from"))?;
        let remote = Remote::parse(&url)
            .ok_or_else(|| mismatch("the origin remote is not a GitHub repository URL"))?;
        if !named.within(&remote) {
            return Err(mismatch(&format!(
                "{text} is not in the repository the origin remote names, {}/{}",
                remote.owner, remote.name
            )));
        }
        Ok((remote, named.number))
    }

    fn api(&self, remote: &Remote, endpoint: &str, paginate: bool) -> Outcome<Vec<u8>> {
        let mut command = Command::new(&self.program);
        command
            .args(["api", "--method", "GET", "--hostname", &remote.host])
            .args(paginate.then_some("--paginate"))
            .arg(endpoint);
        self.answer(command)
    }

    fn answer(&self, mut command: Command) -> Outcome<Vec<u8>> {
        command
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1");
        let output = match capture(command, DEADLINE, ANSWER_LIMIT, DIAGNOSTIC_LIMIT) {
            Ok(output) => output,
            Err(error) => {
                return Err(match error.downcast_ref::<io::Error>() {
                    Some(cause) if cause.kind() == ErrorKind::NotFound => ProviderError::new(
                        ProviderFailure::ClientMissing,
                        "gh is not installed or not on PATH",
                    ),
                    _ => ProviderError::new(
                        ProviderFailure::Failed,
                        format!("gh did not run: {error}"),
                    ),
                });
            }
        };
        match failure(&output) {
            Some(error) => Err(error),
            None => Ok(output.stdout.bytes),
        }
    }
}

/// Review threads with the comment that opens each. Nothing in it writes.
const THREADS: &str = "query($owner:String!,$name:String!,$number:Int!){repository(owner:$owner,name:$name){pullRequest(number:$number){reviewThreads(first:100){nodes{isResolved path line comments(first:1){nodes{author{login __typename} body}}}}}}}";
const OPENING_LIMIT: usize = 500;

impl GitHub {
    /// Check runs and commit statuses of one commit.
    fn checks(&self, remote: &Remote, commit: &str) -> Outcome<Vec<ProviderCheck>> {
        if !commit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(ProviderError::new(
                ProviderFailure::Malformed,
                "gh returned a commit id that is not one",
            ));
        }
        let commits = format!("repos/{}/{}/commits/{commit}", remote.owner, remote.name);
        let runs = self.api(remote, &format!("{commits}/check-runs?per_page=100"), true)?;
        let status = self.api(remote, &format!("{commits}/status?per_page=100"), false)?;
        let mut checks = Vec::new();
        for page in serde_json::Deserializer::from_slice(&runs).into_iter::<CheckRuns>() {
            let page = page.map_err(|error| malformed("the check runs", error))?;
            checks.extend(page.check_runs.into_iter().map(CheckRun::observed));
        }
        let status: CombinedStatus =
            serde_json::from_slice(&status).map_err(|error| malformed("the statuses", error))?;
        checks.extend(status.statuses.into_iter().map(Status::observed));
        Ok(checks)
    }

    fn threads(&self, remote: &Remote, number: u64) -> Outcome<Vec<ProviderThread>> {
        let mut command = Command::new(&self.program);
        command
            .args(["api", "graphql", "--hostname", &remote.host])
            .arg("-f")
            .arg(format!("query={THREADS}"))
            .arg("-f")
            .arg(format!("owner={}", remote.owner))
            .arg("-f")
            .arg(format!("name={}", remote.name))
            .arg("-F")
            .arg(format!("number={number}"));
        let bytes = self.answer(command)?;
        let answer: ThreadAnswer = serde_json::from_slice(&bytes)
            .map_err(|error| malformed("the review threads", error))?;
        Ok(open_threads(answer))
    }
}

fn malformed(what: &str, error: serde_json::Error) -> ProviderError {
    ProviderError::new(
        ProviderFailure::Malformed,
        format!("gh returned {what} in an unexpected shape: {error}"),
    )
}

fn open_threads(answer: ThreadAnswer) -> Vec<ProviderThread> {
    answer
        .data
        .repository
        .pull_request
        .review_threads
        .nodes
        .into_iter()
        .filter(|thread| !thread.is_resolved)
        .map(|thread| {
            let first = thread.comments.nodes.into_iter().next();
            let (author, body) =
                first.map_or_else(Default::default, |comment| (comment.author, comment.body));
            let kind = match &author {
                Some(author) if author.is_bot() => AuthorKind::Bot,
                _ => AuthorKind::Human,
            };
            ProviderThread {
                path: thread.path,
                line: thread.line,
                author: author.map_or_else(|| "unknown".to_owned(), |author| author.login),
                author_kind: kind,
                opening: body.chars().take(OPENING_LIMIT).collect(),
            }
        })
        .collect()
}

#[derive(Deserialize)]
struct CheckRuns {
    check_runs: Vec<CheckRun>,
}

#[derive(Deserialize)]
struct CheckRun {
    name: String,
    status: String,
    conclusion: Option<String>,
    html_url: Option<String>,
    app: Option<App>,
}

#[derive(Deserialize)]
struct App {
    slug: String,
}

impl CheckRun {
    fn observed(self) -> ProviderCheck {
        let state = match (self.status.as_str(), self.conclusion.as_deref()) {
            ("completed", Some("success")) => CheckState::Passed,
            ("completed", Some("skipped" | "neutral")) => CheckState::Skipped,
            ("completed", _) => CheckState::Failed,
            _ => CheckState::Pending,
        };
        ProviderCheck {
            name: self.name,
            producer: self
                .app
                .map_or_else(|| "unknown".to_owned(), |app| app.slug),
            state,
            url: self.html_url,
        }
    }
}

#[derive(Deserialize)]
struct CombinedStatus {
    #[serde(default)]
    statuses: Vec<Status>,
}

/// A commit status; its producer is the status context's own name.
#[derive(Deserialize)]
struct Status {
    context: String,
    state: String,
    target_url: Option<String>,
}

impl Status {
    fn observed(self) -> ProviderCheck {
        let state = match self.state.as_str() {
            "success" => CheckState::Passed,
            "pending" => CheckState::Pending,
            _ => CheckState::Failed,
        };
        ProviderCheck {
            name: self.context,
            producer: "status".to_owned(),
            state,
            url: self.target_url,
        }
    }
}

#[derive(Deserialize)]
struct ThreadAnswer {
    data: ThreadData,
}

#[derive(Deserialize)]
struct ThreadData {
    repository: ThreadRepository,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadRepository {
    pull_request: ThreadPull,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadPull {
    review_threads: Nodes<Thread>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    is_resolved: bool,
    path: Option<String>,
    line: Option<u64>,
    comments: Nodes<Comment>,
}

#[derive(Deserialize)]
struct Commenter {
    login: String,
    /// GraphQL names the account's type: `User`, `Bot`, `Organization`.
    #[serde(default, rename = "__typename")]
    typename: Option<String>,
}

impl Commenter {
    fn is_bot(&self) -> bool {
        self.typename.as_deref() == Some("Bot") || self.login.ends_with("[bot]")
    }
}

#[derive(Deserialize)]
struct Comment {
    author: Option<Commenter>,
    #[serde(default)]
    body: String,
}

impl ProviderApprovals for GitHub {
    fn review(&self, repository: &Path) -> Outcome<ProviderReview> {
        let (remote, number) = self.resolve(repository)?;
        let pull = format!("repos/{}/{}/pulls/{number}", remote.owner, remote.name);
        // The pull request is read first. A push between the two reads
        // leaves approvals on commits other than the head, which do not count.
        let pull_bytes = self.api(&remote, &pull, false)?;
        let review_bytes = self.api(&remote, &format!("{pull}/reviews?per_page=100"), true)?;
        let malformed = |what: &str, error: serde_json::Error| {
            ProviderError::new(
                ProviderFailure::Malformed,
                format!("gh returned {what} in an unexpected shape: {error}"),
            )
        };
        let pull = serde_json::from_slice::<Pull>(&pull_bytes)
            .map_err(|error| malformed("the pull request", error))?;
        let reviews =
            review_pages(&review_bytes).map_err(|error| malformed("the reviews", error))?;
        let head = pull.head.sha.clone();
        let base = pull.base.as_ref().map(|base| base.sha.clone());
        let mut review = map(
            format!("{}/{}#{number}", remote.owner, remote.name),
            pull,
            &reviews,
        );
        review.checks = self.checks(&remote, &head)?;
        if let Some(base) = &base {
            review.base_checks = self.checks(&remote, base)?;
        }
        review.base = base;
        review.threads = self.threads(&remote, number)?;
        Ok(review)
    }
}

/// Why a finished `gh` call did not return an answer, if it did not.
fn failure(output: &Capture) -> Option<ProviderError> {
    let diagnostic = output.stderr.text();
    let said = |text: &str| diagnostic.contains(text);
    let (reason, detail) = match output.exit_code {
        _ if output.timed_out => (
            ProviderFailure::Failed,
            "gh did not answer within 60 seconds".to_owned(),
        ),
        Some(0) if output.stdout.truncated => (
            ProviderFailure::Failed,
            "gh answered with more than 8 MiB".to_owned(),
        ),
        Some(0) => return None,
        Some(4) => (
            ProviderFailure::Unauthenticated,
            "gh is not signed in: `gh auth login` signs it in, which only the user can do; leave this step undone and name it in your report".to_owned(),
        ),
        _ if said("HTTP 401") => (
            ProviderFailure::Unauthenticated,
            "GitHub refused gh's sign-in: `gh auth login` signs it in again, which only the user can do; leave this step undone and name it in your report".to_owned(),
        ),
        _ if said("HTTP 404") => (
            ProviderFailure::ChangeNotFound,
            "GitHub has no such pull request, or the signed-in account cannot see it".to_owned(),
        ),
        code => (
            ProviderFailure::Failed,
            format!(
                "gh api failed ({}): {}",
                exit(code),
                first_line(&diagnostic)
            ),
        ),
    };
    Some(ProviderError::new(reason, detail))
}

fn exit(code: Option<i32>) -> String {
    code.map_or_else(|| "no exit code".to_owned(), |code| format!("exit {code}"))
}

/// The first line of gh's own message, printable and short.
fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("no message")
        .chars()
        .filter(|character| !character.is_control())
        .take(DETAIL_LIMIT)
        .collect()
}

/// A repository as its origin names it.
#[derive(Debug, PartialEq, Eq)]
struct Remote {
    host: String,
    owner: String,
    name: String,
}

impl Remote {
    /// `https://[user@]host/owner/repo[.git]`, the `ssh://` and `git://`
    /// forms, and `[user@]host:owner/repo[.git]`. A path or a URL without
    /// an owner and a repository is not a GitHub repository.
    fn parse(url: &str) -> Option<Self> {
        let (authority, path) = match url.split_once("://") {
            Some(("https" | "ssh" | "git", rest)) => rest.split_once('/')?,
            Some(_) => return None,
            None => url
                .split_once(':')
                .filter(|(host, _)| !host.contains('/'))?,
        };
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        let host = host.split_once(':').map_or(host, |(host, _port)| host);
        let path = path.trim_end_matches('/');
        let (owner, name) = path.strip_suffix(".git").unwrap_or(path).split_once('/')?;
        (host_name(host) && slug_name(owner) && slug_name(name)).then(|| Self {
            host: host.to_ascii_lowercase(),
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }
}

fn host_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 253
        && !text.starts_with(['.', '-'])
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
}

/// An owner or repository name, safe to put in an API path.
fn slug_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 100
        && !matches!(text, "." | "..")
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

/// The pull request an agent named, with whatever repository it spelled out.
#[derive(Debug, PartialEq, Eq)]
struct Named {
    host: Option<String>,
    slug: Option<(String, String)>,
    number: u64,
}

impl Named {
    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Some(rest) = text.strip_prefix("https://") {
            let mut parts = rest.trim_end_matches('/').split('/');
            let (host, owner, name) = (parts.next()?, parts.next()?, parts.next()?);
            let (kind, number) = (parts.next()?, parts.next()?);
            if kind != "pull" || parts.next().is_some() || !host_name(host) {
                return None;
            }
            return Some(Self {
                host: Some(host.to_ascii_lowercase()),
                slug: Some(slug(owner, name)?),
                number: number_of(number)?,
            });
        }
        let (repository, number) = match text.rsplit_once('#') {
            Some(("", number)) => (None, number),
            Some((repository, number)) => (Some(repository), number),
            None => (None, text),
        };
        let slug = match repository {
            Some(repository) => {
                let (owner, name) = repository.split_once('/')?;
                Some(slug(owner, name)?)
            }
            None => None,
        };
        Some(Self {
            host: None,
            slug,
            number: number_of(number)?,
        })
    }

    /// Whether the name leaves the pull request in `remote`.
    fn within(&self, remote: &Remote) -> bool {
        self.host.as_ref().is_none_or(|host| *host == remote.host)
            && self.slug.as_ref().is_none_or(|(owner, name)| {
                owner.eq_ignore_ascii_case(&remote.owner) && name.eq_ignore_ascii_case(&remote.name)
            })
    }
}

fn slug(owner: &str, name: &str) -> Option<(String, String)> {
    (slug_name(owner) && slug_name(name)).then(|| (owner.to_owned(), name.to_owned()))
}

fn number_of(text: &str) -> Option<u64> {
    if text.is_empty() || text.len() > 10 || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok().filter(|number| *number > 0)
}

/// The parts of a pull request the review state needs.
#[derive(Deserialize)]
struct Pull {
    head: Head,
    #[serde(default)]
    requested_reviewers: Vec<Login>,
    #[serde(default)]
    requested_teams: Vec<Team>,
    base: Option<Head>,
    #[serde(default)]
    draft: bool,
    mergeable_state: Option<String>,
}

#[derive(Deserialize)]
struct Head {
    sha: String,
    /// The branch's name.
    #[serde(default, rename = "ref")]
    name: Option<String>,
}

#[derive(Deserialize)]
struct Login {
    login: String,
}

#[derive(Deserialize)]
struct Team {
    slug: String,
}

#[derive(Deserialize)]
struct Review {
    id: u64,
    /// Absent when the account was deleted.
    user: Option<Login>,
    state: String,
    commit_id: Option<String>,
    /// Absent while the review is a pending draft.
    submitted_at: Option<String>,
    author_association: Option<String>,
}

/// `gh api --paginate` prints each page's array one after another.
fn review_pages(bytes: &[u8]) -> std::result::Result<Vec<Review>, serde_json::Error> {
    let mut reviews = Vec::new();
    for page in serde_json::Deserializer::from_slice(bytes).into_iter::<Vec<Review>>() {
        reviews.extend(page?);
    }
    Ok(reviews)
}

/// A review that settles the reviewer's standing, as GitHub reads them: a
/// later comment leaves an approval in place, while a later approval,
/// request for changes or dismissal replaces it.
fn decisive(review: &Review) -> bool {
    matches!(
        review.state.as_str(),
        "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED"
    ) && review
        .author_association
        .as_deref()
        .is_some_and(|association| APPROVERS.contains(&association))
}

/// Assigned reviewers include those who have already reviewed, since
/// GitHub stops listing a reviewer as requested once they do.
fn map(change: String, pull: Pull, reviews: &[Review]) -> ProviderReview {
    let mut settled: Vec<&Review> = reviews
        .iter()
        .filter(|review| decisive(review) && review.user.is_some())
        .collect();
    settled.sort_by_key(|review| (review.submitted_at.as_deref().unwrap_or(""), review.id));
    let standing: BTreeMap<&str, &Review> = settled
        .into_iter()
        .filter_map(|review| Some((review.user.as_ref()?.login.as_str(), review)))
        .collect();
    let approvals = standing
        .iter()
        .filter(|(_, review)| review.state == "APPROVED")
        .filter_map(|(login, review)| {
            Some(ProviderApproval {
                reviewer: (*login).to_owned(),
                commit: review.commit_id.clone()?,
            })
        })
        .collect();
    let reviewers: BTreeSet<String> = pull
        .requested_reviewers
        .into_iter()
        .map(|reviewer| reviewer.login)
        .chain(
            pull.requested_teams
                .into_iter()
                .map(|team| format!("team:{}", team.slug)),
        )
        .chain(standing.keys().map(|login| (*login).to_owned()))
        .collect();
    ProviderReview {
        base: None,
        head_ref: pull.head.name.clone(),
        base_ref: pull.base.as_ref().and_then(|base| base.name.clone()),
        draft: pull.draft,
        mergeable: pull.mergeable_state.clone(),
        checks: Vec::new(),
        base_checks: Vec::new(),
        threads: Vec::new(),
        change,
        head: pull.head.sha,
        reviewers: reviewers.into_iter().collect(),
        approvals,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use super::*;

    const HEAD: &str = "1111111111111111111111111111111111111111";
    const OLD: &str = "2222222222222222222222222222222222222222";

    fn remote(url: &str) -> Option<(String, String, String)> {
        Remote::parse(url).map(|remote| (remote.host, remote.owner, remote.name))
    }

    fn origin(host: &str, owner: &str, name: &str) -> Option<(String, String, String)> {
        Some((host.to_owned(), owner.to_owned(), name.to_owned()))
    }

    #[test]
    fn an_origin_names_its_host_owner_and_repository() {
        let github = origin("github.com", "cli", "cli");
        for url in [
            "https://github.com/cli/cli",
            "https://github.com/cli/cli.git",
            "https://github.com/cli/cli/",
            "https://someone:secret@github.com/cli/cli.git",
            "https://GitHub.com:443/cli/cli.git",
            "ssh://git@github.com/cli/cli.git",
            "ssh://git@github.com:22/cli/cli.git",
            "git://github.com/cli/cli.git",
            "git@github.com:cli/cli.git",
            "github.com:cli/cli",
        ] {
            assert_eq!(remote(url), github, "{url}");
        }
        assert_eq!(
            remote("git@git.corp.example:team/app.v2.git"),
            origin("git.corp.example", "team", "app.v2")
        );
        for url in [
            "",
            "/srv/git/repo.git",
            "../repo",
            "file:///srv/git/repo.git",
            "http://github.com/cli/cli",
            "https://github.com/cli",
            "https://github.com/cli/cli/extra",
            "https://github.com/../cli",
            "https://github.com/cli/c li",
            "https://-evil.example/cli/cli",
            "https:///cli/cli",
        ] {
            assert_eq!(remote(url), None, "{url}");
        }
    }

    fn named(text: &str) -> Option<(Option<String>, Option<String>, u64)> {
        Named::parse(text).map(|named| {
            let slug = named.slug.map(|(owner, name)| format!("{owner}/{name}"));
            (named.host, slug, named.number)
        })
    }

    #[test]
    fn a_change_is_named_by_number_slug_or_url() {
        let slug = Some("cli/cli".to_owned());
        assert_eq!(named("12"), Some((None, None, 12)));
        assert_eq!(named("#12"), Some((None, None, 12)));
        assert_eq!(named("cli/cli#12"), Some((None, slug.clone(), 12)));
        assert_eq!(
            named("https://github.com/cli/cli/pull/12/"),
            Some((Some("github.com".to_owned()), slug, 12))
        );
        for text in [
            "",
            "0",
            "-1",
            "12345678901",
            "cli#12",
            "cli/cli",
            "cli/cli#",
            "cli/cli#1x",
            "a/b/c#1",
            "../etc#1",
            "https://github.com/cli/cli/issues/12",
            "https://github.com/cli/cli/pull/12/files",
            "http://github.com/cli/cli/pull/12",
        ] {
            assert_eq!(named(text), None, "{text}");
        }
    }

    #[test]
    fn a_name_must_stay_in_the_origin_repository() {
        let remote = Remote::parse("git@github.com:Cli/cli.git").unwrap();
        for (text, within) in [
            ("12", true),
            ("cli/CLI#12", true),
            ("https://github.com/cli/cli/pull/12", true),
            ("other/cli#12", false),
            ("cli/other#12", false),
            ("https://github.example/cli/cli/pull/12", false),
        ] {
            assert_eq!(
                Named::parse(text).unwrap().within(&remote),
                within,
                "{text}"
            );
        }
    }

    fn review(id: u64, login: &str, state: &str, commit: &str, at: &str, who: &str) -> Review {
        Review {
            id,
            user: Some(Login {
                login: login.to_owned(),
            }),
            state: state.to_owned(),
            commit_id: Some(commit.to_owned()),
            submitted_at: (!at.is_empty()).then(|| at.to_owned()),
            author_association: Some(who.to_owned()),
        }
    }

    fn pull(requested: &[&str], teams: &[&str]) -> Pull {
        Pull {
            head: Head {
                sha: HEAD.into(),
                name: None,
            },
            requested_reviewers: requested
                .iter()
                .map(|login| Login {
                    login: (*login).to_owned(),
                })
                .collect(),
            base: None,
            draft: false,
            mergeable_state: None,
            requested_teams: teams
                .iter()
                .map(|slug| Team {
                    slug: (*slug).to_owned(),
                })
                .collect(),
        }
    }

    fn approved(review: &ProviderReview) -> Vec<(&str, &str)> {
        review
            .approvals
            .iter()
            .map(|approval| (approval.reviewer.as_str(), approval.commit.as_str()))
            .collect()
    }

    #[test]
    fn the_latest_decisive_review_of_each_reviewer_stands() {
        let reviews = [
            review(1, "ana", "APPROVED", OLD, "2026-01-01T10:00:00Z", "MEMBER"),
            review(
                2,
                "ana",
                "CHANGES_REQUESTED",
                HEAD,
                "2026-01-01T11:00:00Z",
                "MEMBER",
            ),
            review(
                3,
                "bo",
                "CHANGES_REQUESTED",
                OLD,
                "2026-01-01T10:00:00Z",
                "OWNER",
            ),
            review(4, "bo", "APPROVED", HEAD, "2026-01-01T12:00:00Z", "OWNER"),
            review(5, "bo", "COMMENTED", HEAD, "2026-01-01T13:00:00Z", "OWNER"),
            review(
                6,
                "cy",
                "APPROVED",
                OLD,
                "2026-01-01T10:00:00Z",
                "COLLABORATOR",
            ),
            review(
                7,
                "cy",
                "DISMISSED",
                OLD,
                "2026-01-01T11:00:00Z",
                "COLLABORATOR",
            ),
            review(
                8,
                "di",
                "APPROVED",
                HEAD,
                "2026-01-01T10:00:00Z",
                "COLLABORATOR",
            ),
        ];
        let review = map("o/r#1".into(), pull(&[], &[]), &reviews);
        assert_eq!(review.head, HEAD);
        assert_eq!(approved(&review), [("bo", HEAD), ("di", HEAD)]);
        assert_eq!(review.reviewers, ["ana", "bo", "cy", "di"]);
    }

    #[test]
    fn a_review_submitted_later_wins_whatever_its_id() {
        let reviews = [
            review(9, "ana", "APPROVED", HEAD, "2026-01-01T10:00:00Z", "MEMBER"),
            review(
                3,
                "ana",
                "CHANGES_REQUESTED",
                HEAD,
                "2026-01-01T11:00:00Z",
                "MEMBER",
            ),
        ];
        let review = map("o/r#1".into(), pull(&[], &[]), &reviews);
        assert!(review.approvals.is_empty());
    }

    #[test]
    fn approvals_on_older_commits_are_kept_for_the_core_to_discount() {
        let reviews = [review(
            1,
            "ana",
            "APPROVED",
            OLD,
            "2026-01-01T10:00:00Z",
            "MEMBER",
        )];
        let review = map("o/r#1".into(), pull(&[], &[]), &reviews);
        assert_eq!(approved(&review), [("ana", OLD)]);
    }

    #[test]
    fn only_people_who_may_approve_are_heard() {
        let reviews = [
            review(
                1,
                "stranger",
                "APPROVED",
                HEAD,
                "2026-01-01T10:00:00Z",
                "NONE",
            ),
            review(
                2,
                "fan",
                "APPROVED",
                HEAD,
                "2026-01-01T10:00:00Z",
                "CONTRIBUTOR",
            ),
            Review {
                author_association: None,
                ..review(3, "old", "APPROVED", HEAD, "2026-01-01T10:00:00Z", "")
            },
            Review {
                user: None,
                ..review(4, "", "APPROVED", HEAD, "2026-01-01T10:00:00Z", "MEMBER")
            },
            review(5, "draft", "APPROVED", HEAD, "", "MEMBER"),
        ];
        let review = map("o/r#1".into(), pull(&[], &[]), &reviews);
        assert_eq!(approved(&review), [("draft", HEAD)]);
        assert_eq!(review.reviewers, ["draft"]);
    }

    #[test]
    fn requested_reviewers_and_teams_are_assigned_once() {
        let reviews = [review(
            1,
            "ana",
            "APPROVED",
            HEAD,
            "2026-01-01T10:00:00Z",
            "MEMBER",
        )];
        let review = map("o/r#1".into(), pull(&["ana", "bo"], &["core"]), &reviews);
        assert_eq!(review.reviewers, ["ana", "bo", "team:core"]);
    }

    #[test]
    fn pages_of_reviews_read_as_one_list() {
        let page = |id: u64| {
            format!(
                r#"[{{"id":{id},"user":{{"login":"u{id}","id":1}},"state":"APPROVED",
                "commit_id":"{HEAD}","submitted_at":"2026-01-01T10:00:00Z",
                "author_association":"MEMBER","body":"ok"}}]"#
            )
        };
        let bytes = format!("{}{}\n{}", page(1), page(2), "[]");
        let reviews = review_pages(bytes.as_bytes()).unwrap();
        assert_eq!(
            reviews.iter().map(|review| review.id).collect::<Vec<_>>(),
            [1, 2]
        );
        assert!(review_pages(b"{\"message\":\"x\"}").is_err());
    }

    fn finished(code: Option<i32>, stderr: &str) -> Capture {
        Capture {
            exit_code: code,
            timed_out: false,
            stdout: crate::process::Output::default(),
            stderr: crate::process::Output {
                bytes: stderr.as_bytes().to_vec(),
                truncated: false,
            },
        }
    }

    fn reason(code: Option<i32>, stderr: &str) -> Option<ProviderFailure> {
        failure(&finished(code, stderr)).map(|error| error.reason)
    }

    #[test]
    fn gh_failures_are_told_apart() {
        assert_eq!(reason(Some(0), ""), None);
        assert_eq!(
            reason(
                Some(4),
                "To get started with GitHub CLI, run: gh auth login"
            ),
            Some(ProviderFailure::Unauthenticated)
        );
        assert_eq!(
            reason(Some(1), "gh: Bad credentials (HTTP 401)"),
            Some(ProviderFailure::Unauthenticated)
        );
        assert_eq!(
            reason(Some(1), "gh: Not Found (HTTP 404)"),
            Some(ProviderFailure::ChangeNotFound)
        );
        let other = failure(&finished(
            Some(1),
            "\ngh: API rate limit exceeded (HTTP 403)\n",
        ));
        let other = other.unwrap();
        assert_eq!(other.reason, ProviderFailure::Failed);
        assert!(other.detail.contains("rate limit"), "{}", other.detail);
        let mut slow = finished(None, "");
        slow.timed_out = true;
        assert_eq!(
            failure(&slow).map(|error| error.reason),
            Some(ProviderFailure::Failed)
        );
        let mut long = finished(Some(0), "");
        long.stdout.truncated = true;
        assert_eq!(
            failure(&long).map(|error| error.reason),
            Some(ProviderFailure::Failed)
        );
    }

    struct Origin(Option<&'static str>);

    impl OriginRemote for Origin {
        fn url(&self, _: &Path) -> Result<Option<String>> {
            Ok(self.0.map(str::to_owned))
        }
    }

    fn github(change: Option<&str>, origin: Option<&'static str>) -> GitHub {
        GitHub::new(change.map(str::to_owned), Box::new(Origin(origin)))
    }

    fn refusal(github: &GitHub) -> ProviderFailure {
        github.review(Path::new("/repo")).unwrap_err().reason
    }

    #[test]
    fn a_change_that_cannot_be_tied_to_the_origin_never_reaches_gh() {
        let origin = Some("git@github.com:cli/cli.git");
        let guarded = |change, origin| github(change, origin).with_program("/nonexistent/gh");
        assert_eq!(
            refusal(&guarded(None, origin)),
            ProviderFailure::ChangeNotNamed
        );
        assert_eq!(
            refusal(&guarded(Some("soon"), origin)),
            ProviderFailure::ChangeNotNamed
        );
        for (change, origin) in [
            ("other/repo#1", origin),
            ("1", None),
            ("1", Some("/srv/git/repo.git")),
        ] {
            assert_eq!(
                refusal(&guarded(Some(change), origin)),
                ProviderFailure::RepositoryMismatch,
                "{change} {origin:?}"
            );
        }
        // Past those checks the only failure left is the missing client.
        assert_eq!(
            refusal(&guarded(Some("cli/cli#1"), origin)),
            ProviderFailure::ClientMissing
        );
    }

    fn stub(dir: &Path, script: &str) -> PathBuf {
        let path = dir.join("gh");
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        // A test thread that forks while the script is still open for
        // writing makes the first exec fail as busy; wait that out.
        for _ in 0..200 {
            match Command::new(&path).arg("ready").output() {
                Err(error) if error.raw_os_error() == Some(26) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                _ => break,
            }
        }
        path
    }

    #[test]
    fn a_pull_request_is_read_with_get_requests_only() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("calls");
        let script = format!(
            r#"#!/bin/sh
[ "$1" = ready ] && exit 0
echo "$*" >> '{log}'
case "$*" in
*/pulls/12/reviews*) echo '[{{"id":1,"user":{{"login":"ana"}},"state":"APPROVED","commit_id":"{HEAD}","submitted_at":"2026-01-01T10:00:00Z","author_association":"MEMBER"}}]' ;;
*/pulls/12) echo '{{"head":{{"sha":"{HEAD}"}},"requested_reviewers":[{{"login":"bo"}}],"requested_teams":[]}}' ;;
*/check-runs*) echo '{{"check_runs":[]}}' ;;
*/status\?*) echo '{{"statuses":[]}}' ;;
"api graphql "*) echo '{{"data":{{"repository":{{"pullRequest":{{"reviewThreads":{{"nodes":[]}}}}}}}}}}' ;;
*) echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
esac
"#,
            log = log.display()
        );
        let program = stub(dir.path(), &script);
        let github =
            github(Some("#12"), Some("https://github.example/cli/cli.git")).with_program(program);
        let review = github.review(Path::new("/repo")).unwrap();
        assert_eq!(review.change, "cli/cli#12");
        assert_eq!(review.reviewers, ["ana", "bo"]);
        assert_eq!(approved(&review), [("ana", HEAD)]);
        let calls = fs::read_to_string(log).unwrap();
        assert_eq!(calls.lines().count(), 5);
        for call in calls.lines() {
            // The one GraphQL call carries the fixed query, which writes nothing.
            let reads = call.starts_with("api --method GET --hostname github.example ")
                || call.starts_with(&format!(
                    "api graphql --hostname github.example -f query={THREADS}"
                ));
            assert!(reads, "{call}");
        }
        assert!(THREADS.starts_with("query(") && !THREADS.contains("mutation"));
    }

    #[test]
    fn checks_and_open_threads_are_read_as_the_provider_reports_them() {
        let runs: CheckRuns = serde_json::from_str(
            r#"{"check_runs":[
              {"name":"test","status":"completed","conclusion":"success","app":{"slug":"actions"}},
              {"name":"lint","status":"completed","conclusion":"cancelled","app":{"slug":"actions"}},
              {"name":"docs","status":"completed","conclusion":"neutral"},
              {"name":"e2e","status":"in_progress","conclusion":null}]}"#,
        )
        .unwrap();
        let states: Vec<_> = runs
            .check_runs
            .into_iter()
            .map(CheckRun::observed)
            .map(|check| (check.name, check.state))
            .collect();
        assert_eq!(
            states,
            [
                ("test".to_owned(), CheckState::Passed),
                ("lint".to_owned(), CheckState::Failed),
                ("docs".to_owned(), CheckState::Skipped),
                ("e2e".to_owned(), CheckState::Pending),
            ]
        );
        let answer: ThreadAnswer = serde_json::from_str(
            r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[
              {"isResolved":true,"path":"a","line":1,"comments":{"nodes":[]}},
              {"isResolved":false,"path":"b","line":2,
               "comments":{"nodes":[{"author":{"login":"ana"},"body":"why?"}]}}]}}}}}"#,
        )
        .unwrap();
        let open = open_threads(answer);
        assert_eq!(open.len(), 1);
        assert_eq!(
            (open[0].author.as_str(), open[0].opening.as_str()),
            ("ana", "why?")
        );
    }

    #[test]
    fn a_bot_is_told_from_a_person_by_the_account_type() {
        let answer: ThreadAnswer = serde_json::from_str(
            r#"{"data":{"repository":{"pullRequest":{"reviewThreads":{"nodes":[
              {"isResolved":false,"path":"a","line":1,
               "comments":{"nodes":[{"author":{"login":"linter","__typename":"Bot"},"body":"x"}]}},
              {"isResolved":false,"path":"b","line":2,
               "comments":{"nodes":[{"author":{"login":"ci[bot]"},"body":"y"}]}},
              {"isResolved":false,"path":"c","line":3,
               "comments":{"nodes":[{"author":{"login":"ana","__typename":"User"},"body":"z"}]}}]}}}}}"#,
        )
        .unwrap();
        let kinds: Vec<_> = open_threads(answer)
            .into_iter()
            .map(|thread| thread.author_kind)
            .collect();
        assert_eq!(kinds, [AuthorKind::Bot, AuthorKind::Bot, AuthorKind::Human]);
    }
}
