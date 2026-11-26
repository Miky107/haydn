//! GitHub as the provider of approvals (ADR 0040), read through the `gh`
//! CLI. `gh` owns the sign-in: haydn passes no credential and reads none.
//! Only GET requests run, so this adapter cannot change a pull request.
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
    ProviderApproval, ProviderError, ProviderFailure, ProviderReview, ports::ProviderApprovals,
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
            .arg(endpoint)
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
        Ok(map(
            format!("{}/{}#{number}", remote.owner, remote.name),
            pull,
            &reviews,
        ))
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
            "gh is not signed in; run gh auth login".to_owned(),
        ),
        _ if said("HTTP 401") => (
            ProviderFailure::Unauthenticated,
            "GitHub refused gh's sign-in; run gh auth login".to_owned(),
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
}

#[derive(Deserialize)]
struct Head {
    sha: String,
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
        change,
        head: pull.head.sha,
        reviewers: reviewers.into_iter().collect(),
        approvals,
    }
}

