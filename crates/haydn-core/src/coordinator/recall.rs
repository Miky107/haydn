//! `haydn recall` (ADR 0086): catching up on a project from its store and
//! from Git, as a brief whose thread status is computed, never judged.
//!
//! A thread is one run, or one branch that holds work no run records. Each
//! carries exactly one tag, decided by [`crate::recall::tag`] from facts this
//! module gathers: the run's state and receipts, its publish records and what
//! Git says about its branch. `continue` reports the same status for its own
//! run through [`thread_status`], so the two never disagree.
//!
//! Haydn reads the store and Git here and nothing else. It does not read a
//! transcript or a provider; what an agent learned there reaches recall only
//! as a finding with a source, and a finding taken from a transcript is
//! called an agent summary, unverified, until a record or a Git fact
//! confirms the same thing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::observe::facts as run_facts;
use super::ports::{RunnerOptions, SessionRecord};
use super::status::next_action;
use super::*;
use crate::detect::{EntryKind, Observation};
use crate::notes;
use crate::recall::{
    self as pure, Correction, Facts, Kept, Problem, ProblemKind, Tag, Topic, Window,
};
use crate::repository::{Lineage, LineageQuery, WorkingState};
use crate::transfer::Ownership;
use crate::worktree::Checkout;

const VERSION: u32 = 1;
/// The longest line a thread's description takes.
const WHAT: usize = 100;

/// What the caller asks for.
#[derive(Default)]
pub struct Options {
    /// Words to filter by.
    pub topic: Option<String>,
    /// How far back to look, such as `7d`; the default window when absent.
    pub since: Option<String>,
    /// Another project's key, when the user asked for it.
    pub project: Option<String>,
    /// Add each thread's detail.
    pub full: bool,
}

/// Where a thread's work happens.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ContextKey {
    pub worktree: Option<String>,
    pub branch: Option<String>,
}

/// A thread's status: what `recall` lists and `continue` reports.
#[derive(Clone, Serialize, schemars::JsonSchema)]
pub struct ThreadStatus {
    pub tag: Tag,
    /// The tag as the brief writes it.
    pub label: String,
    pub run: Option<String>,
    pub run_state: Option<RunStatus>,
    pub branch: Option<String>,
    /// The published change, as its record names it.
    pub change: Option<String>,
    /// The latest activity any record or commit shows, as an instant.
    pub last_activity: Option<String>,
    #[serde(skip)]
    pub last_activity_ms: u64,
    /// The thread in one line.
    pub line: String,
}

/// What recall needs to know about a thread besides its status.
struct Built {
    status: ThreadStatus,
    context: ContextKey,
    /// Everything a topic can match.
    text: String,
    paths: Vec<String>,
    detail: Detail,
    /// Git facts could not be read for this thread.
    git_unavailable: Option<String>,
}

/// The evidence behind a thread, shown with `--full`.
#[derive(Default, Serialize)]
struct Detail {
    /// Each fact the tag was computed from.
    facts: Vec<String>,
    criteria: Vec<CriterionLine>,
    journal: Vec<JournalLine>,
    receipts: ReceiptCounts,
    /// What each fired node and held slot has leased, as `continue` reads it
    /// (ADR 0097).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    leases: Vec<super::resume::LeaseLine>,
}

#[derive(Serialize)]
struct CriterionLine {
    id: String,
    statement: String,
    state: String,
}

#[derive(Serialize)]
struct JournalLine {
    kind: &'static str,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<&'static str>,
}

#[derive(Default, Serialize)]
struct ReceiptCounts {
    finished: usize,
    passing: usize,
    failed: usize,
}

/// The facts one run contributes before git is asked.
struct FromRun {
    branch: Option<String>,
    worktree: Option<PathBuf>,
    default_branch: String,
    published: Option<(String, Option<String>)>,
    passing: Vec<String>,
}

fn from_run(run: &Run) -> FromRun {
    let published = run
        .provider_approvals
        .last()
        .map(|record| {
            (
                record.review.change.clone(),
                Some(record.review.head.clone()),
            )
        })
        .or_else(|| {
            run.external_drafts
                .iter()
                .rev()
                .find(|draft| draft.target == TargetKind::PrComment && draft.publication.is_some())
                .map(|draft| (draft.target_ref.clone(), None))
        });
    let passing = run
        .attempts
        .iter()
        .filter(|attempt| {
            attempt.disposition == AttemptState::Finished
                && attempt.input.is_none()
                && !attempt.probe
                && attempt
                    .receipt
                    .as_ref()
                    .is_some_and(|receipt| receipt.outcome == Outcome::CommandSucceeded)
        })
        .map(|attempt| attempt.subject.clone())
        .collect();
    let checkout = run.checkout.as_ref();
    FromRun {
        branch: checkout.and_then(|bound| bound.branch.clone()),
        worktree: checkout.map(|bound| bound.path.clone()),
        default_branch: checkout
            .and_then(|bound| bound.default_branch.clone())
            .unwrap_or_else(|| "main".to_owned()),
        published,
        passing,
    }
}

/// The facts of Git for a thread, or why they are missing.
struct Git {
    lineage: Lineage,
    working: Option<WorkingState>,
    unavailable: Option<String>,
}

fn git(
    repositories: &dyn RepositoryProvider,
    own: &FromRun,
    baseline: Option<&str>,
    repository: &Path,
) -> Git {
    let none = |reason: String| Git {
        lineage: Lineage::default(),
        working: None,
        unavailable: Some(reason),
    };
    let checkout_path = own
        .worktree
        .as_ref()
        .filter(|path| path.is_dir())
        .map_or(repository, PathBuf::as_path);
    let view = match repositories.open(checkout_path) {
        Ok(view) => view,
        Err(error) => return none(format!("{}: {error}", checkout_path.display())),
    };
    // A run opened on the default branch has no branch of its own to read.
    let branch = own
        .branch
        .as_deref()
        .filter(|name| *name != own.default_branch);
    let base_tree = baseline.and_then(|reference| view.tree(reference).ok());
    let head = own.published.as_ref().and_then(|(_, head)| head.as_deref());
    let query = LineageQuery {
        default: &own.default_branch,
        branch,
        head,
        verified: &own.passing,
        base_tree: base_tree.as_deref(),
    };
    let mut lineage = match view.lineage(&query) {
        Ok(lineage) => lineage,
        Err(error) => return none(error.to_string()),
    };
    // A branch that Git says is reachable holds merged work only when the
    // work changed the tree it started from.
    if lineage.reachable
        && let (Some(tip), Some(base)) = (&lineage.tip, &base_tree)
        && view.tree(tip).ok().as_ref() == Some(base)
    {
        lineage.reachable = false;
        lineage.reverted_by = None;
    }
    // The working copy belongs to the run only while its branch is checked out.
    let working = match own.branch.as_deref() {
        Some(name)
            if view
                .checkout()
                .ok()
                .flatten()
                .is_some_and(|here| here.branch.as_deref() == Some(name)) =>
        {
            view.working_state().ok()
        }
        _ => None,
    };
    Git {
        lineage,
        working,
        unavailable: None,
    }
}

fn merged(lineage: &Lineage) -> bool {
    lineage.reachable || lineage.squashed_into.is_some() || lineage.tree_on_default.is_some()
}

fn short(text: &str, limit: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= limit {
        flat
    } else {
        let cut: String = flat.chars().take(limit.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

fn describe(run: &Run, branch: Option<&str>) -> String {
    let words = run
        .description
        .clone()
        .or_else(|| {
            criteria::states(run)
                .first()
                .and_then(|state| serde_json::to_value(state).ok())
                .and_then(|value| value["statement"].as_str().map(str::to_owned))
        })
        .or_else(|| branch.map(str::to_owned))
        .unwrap_or_else(|| "a run with no description".to_owned());
    short(&words, WHAT)
}

fn thread_line(
    tag_label: &str,
    what: &str,
    run: Option<(&str, RunStatus)>,
    activity: &str,
) -> String {
    match run {
        Some((id, state)) => {
            let state = serde_json::to_value(state)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default();
            format!(
                "{tag_label} {what} (run {}, {state}, last active {activity})",
                id.chars().take(8).collect::<String>()
            )
        }
        None => format!("{tag_label} {what} (no run, last active {activity})"),
    }
}

/// One run as a thread.
fn build_run(
    context: RunContext<'_>,
    records: &dyn Records,
    run: &Run,
    events: &[SessionRecord],
) -> Result<Built> {
    let own = from_run(run);
    let ownership = Ownership::from_records(&records.transfers(&run.id)?);
    let state = RunStatus::of(run, &ownership, records.archive(&run.id)?.is_some());
    let found = git(
        context.repositories,
        &own,
        Some(&run.baseline),
        &run.repository,
    );
    let working = found.working.as_ref();
    let facts = Facts {
        reverted: found.lineage.reverted_by.is_some(),
        merged: merged(&found.lineage),
        published: own.published.is_some(),
        ahead: found.lineage.ahead,
        dirty: working.is_some_and(WorkingState::dirty),
        verified_working_tree: working
            .is_some_and(|state| own.passing.contains(&state.working_tree)),
    };
    let tag = pure::tag(&facts);
    let change = own.published.as_ref().map(|(change, _)| change.clone());
    let label = pure::label(tag, change.as_deref(), own.branch.as_deref());
    // The latest thing any record or commit shows. A commit only counts as
    // activity while the work it holds is not yet on the default branch.
    let mut last = run
        .lease
        .as_ref()
        .map(|lease| lease.renewed_at_ms())
        .unwrap_or_default();
    for record in events {
        last = last.max(record.event.at_ms);
    }
    if found.lineage.ahead > 0 {
        last = last.max(found.lineage.tip_ms.unwrap_or_default());
    }
    let activity = pure::instant(last);
    let what = describe(run, own.branch.as_deref());
    let line = thread_line(&label, &what, Some((&run.id, state)), &activity);

    let mut detail = Detail {
        leases: super::resume::leases(context, run)?,
        ..Detail::default()
    };
    for state in criteria::states(run) {
        let value = serde_json::to_value(&state)?;
        detail.criteria.push(CriterionLine {
            id: value["id"].as_str().unwrap_or_default().to_owned(),
            statement: value["statement"].as_str().unwrap_or_default().to_owned(),
            state: value["state"].as_str().unwrap_or_default().to_owned(),
        });
    }
    let finished: Vec<&Attempt> = run
        .attempts
        .iter()
        .filter(|attempt| {
            attempt.disposition == AttemptState::Finished && attempt.receipt.is_some()
        })
        .collect();
    detail.receipts = ReceiptCounts {
        finished: finished.len(),
        passing: own.passing.len(),
        failed: finished
            .iter()
            .filter(|attempt| {
                attempt
                    .receipt
                    .as_ref()
                    .is_some_and(|receipt| receipt.outcome == Outcome::CommandFailed)
            })
            .count(),
    };
    let default = &own.default_branch;
    if let Some(tip) = &found.lineage.tip {
        detail.facts.push(format!(
            "git: the branch's head is {}, {} commit(s) beyond {default}",
            short_id(tip),
            found.lineage.ahead
        ));
    }
    if let Some(commit) = &found.lineage.squashed_into {
        detail.facts.push(format!(
            "git: {default} holds the whole diff in commit {}",
            short_id(commit)
        ));
    }
    if found.lineage.reachable {
        detail
            .facts
            .push(format!("git: the head is reachable from {default}"));
    }
    if let Some(commit) = &found.lineage.tree_on_default {
        detail.facts.push(format!(
            "git: commit {} on {default} has the tree a passing receipt verified",
            short_id(commit)
        ));
    }
    if let Some(commit) = &found.lineage.reverted_by {
        detail.facts.push(format!(
            "git: commit {} on {default} reverts the change",
            short_id(commit)
        ));
    }
    if let Some((change, _)) = &own.published {
        detail.facts.push(format!("publish record: {change}"));
    }
    if let Some(working) = working {
        detail.facts.push(format!(
            "working copy: {}; {} passing receipt(s) in all, {} on it",
            if working.dirty() {
                "has uncommitted changes"
            } else {
                "matches HEAD"
            },
            own.passing.len(),
            own.passing
                .iter()
                .filter(|tree| **tree == working.working_tree)
                .count()
        ));
    }
    if let Some(reason) = &found.unavailable {
        detail.facts.push(format!("git unavailable: {reason}"));
    }

    // What a topic can match: the words the run kept and the paths it touched.
    let mut text = format!("{what} {}", own.branch.as_deref().unwrap_or_default());
    let mut paths: Vec<String> = run.scope.clone();
    paths.extend(found.lineage.changed.iter().cloned());
    for revision in &run.task_revisions {
        text.push(' ');
        text.push_str(revision.outcome_text());
    }
    for line in &detail.criteria {
        text.push(' ');
        text.push_str(&line.statement);
    }
    for record in events {
        match &record.event.observation {
            Observation::Edit { paths: edited, .. } => paths.extend(edited.iter().cloned()),
            Observation::Journal {
                entry,
                text: said,
                because,
                source,
                ..
            } => {
                text.push(' ');
                text.push_str(said);
                if let Some(because) = because {
                    text.push(' ');
                    text.push_str(because);
                }
                detail.journal.push(JournalLine {
                    kind: entry.as_str(),
                    text: said.clone(),
                    source: source.clone(),
                    status: None,
                });
            }
            _ => {}
        }
    }
    Ok(Built {
        status: ThreadStatus {
            tag,
            label,
            run: Some(run.id.clone()),
            run_state: Some(state),
            branch: own.branch.clone(),
            change,
            last_activity: Some(activity),
            last_activity_ms: last,
            line,
        },
        context: ContextKey {
            worktree: own.worktree.map(|path| path.display().to_string()),
            branch: own.branch,
        },
        text,
        paths,
        detail,
        git_unavailable: found.unavailable,
    })
}

fn short_id(commit: &str) -> String {
    commit.chars().take(10).collect()
}

/// A branch no run records, as a thread.
fn build_branch(
    repositories: &dyn RepositoryProvider,
    default: &str,
    branch: &crate::repository::BranchInfo,
) -> Built {
    let view = branch
        .checkout
        .as_ref()
        .and_then(|path| repositories.open(path).ok());
    let working = view.as_ref().and_then(|view| view.working_state().ok());
    let facts = Facts {
        ahead: branch.ahead,
        dirty: working.as_ref().is_some_and(WorkingState::dirty),
        ..Facts::default()
    };
    let tag = pure::tag(&facts);
    let label = pure::label(tag, None, Some(&branch.name));
    let activity = pure::instant(branch.tip_ms);
    let line = thread_line(&label, &branch.name, None, &activity);
    let mut detail = Detail::default();
    detail.facts.push(format!(
        "git: the branch's head is {}, {} commit(s) beyond {default}; no run records it",
        short_id(&branch.tip),
        branch.ahead
    ));
    Built {
        status: ThreadStatus {
            tag,
            label,
            run: None,
            run_state: None,
            branch: Some(branch.name.clone()),
            change: None,
            last_activity: Some(activity),
            last_activity_ms: branch.tip_ms,
            line,
        },
        context: ContextKey {
            worktree: branch
                .checkout
                .as_ref()
                .map(|path| path.display().to_string()),
            branch: Some(branch.name.clone()),
        },
        text: branch.name.clone(),
        paths: Vec::new(),
        detail,
        git_unavailable: None,
    }
}

/// The status of the thread a run is, the same one `recall` lists. It is the
/// one function that decides a thread's tag, so `continue` and `recall`
/// agree.
pub fn thread_status(context: RunContext<'_>, run_id: &str) -> Result<ThreadStatus> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let events = records.run_events(run_id)?;
    Ok(build_run(context, records.as_ref(), &run, &events)?.status)
}

// ---- the report ----

#[derive(Serialize)]
pub struct Recall {
    schema_version: u32,
    scope: Scope,
    /// At most five bullets.
    capsule: Vec<String>,
    contexts: Vec<ContextGroup>,
    /// At most five, the most frequent first.
    problems: Vec<Problem>,
    /// The user's own words, verbatim.
    rulings: Vec<RulingLine>,
    /// What agents took from transcripts, and whether a record confirms it.
    agent_summaries: Vec<SummaryLine>,
    next_move: NextMove,
    left_out: LeftOut,
    searched: Searched,
    #[serde(skip_serializing_if = "Option::is_none")]
    notes: Option<Vec<NoteLine>>,
}

#[derive(Serialize)]
struct Scope {
    /// What was looked at, in one sentence.
    statement: String,
    project: String,
    /// Another project, named with `--project`.
    other_project: bool,
    since: String,
    until: String,
    window: String,
    topic: Option<String>,
    here: ContextKey,
}

#[derive(Serialize)]
struct ContextGroup {
    worktree: Option<String>,
    branch: Option<String>,
    /// This is the context the command ran in.
    here: bool,
    threads: Vec<ThreadOut>,
}

#[derive(Serialize)]
struct ThreadOut {
    #[serde(flatten)]
    status: ThreadStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<Detail>,
}

#[derive(Serialize)]
struct RulingLine {
    at: String,
    run: Option<String>,
    source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    asked: Option<String>,
    /// The user's words, as they said them.
    text: String,
}

#[derive(Serialize)]
struct SummaryLine {
    at: String,
    run: Option<String>,
    source: String,
    text: String,
    /// `agent summary, unverified`, or what confirmed it.
    status: String,
}

#[derive(Serialize)]
struct NextMove {
    /// Which thread the move is for, and why that one.
    thread: Option<String>,
    why: String,
    /// The action `continue` would give for it.
    action: Option<serde_json::Value>,
    command: Option<Vec<String>>,
}

#[derive(Default, Serialize)]
struct LeftOut {
    /// Runs of other projects in this store.
    other_projects: usize,
    /// Threads with no activity in the window.
    outside_window: usize,
    /// What the topic left out.
    topic: Option<TopicLeftOut>,
}

#[derive(Serialize)]
struct TopicLeftOut {
    threads: usize,
    journal_entries: usize,
    notes: usize,
    criteria: usize,
}

#[derive(Serialize)]
struct Searched {
    runs: usize,
    journal_entries: usize,
    /// Notes carry no date, so the window does not apply to them.
    notes: usize,
    receipts: usize,
    publish_records: usize,
    git: GitSearched,
}

#[derive(Serialize)]
struct GitSearched {
    default_branch: String,
    worktrees: usize,
    branches: usize,
    /// Threads whose Git facts could not be read.
    unavailable: usize,
}

#[derive(Serialize)]
struct NoteLine {
    id: String,
    kind: Option<&'static str>,
    text: String,
    paths: Vec<String>,
}

fn note_kind(kind: Option<notes::Kind>) -> Option<&'static str> {
    kind.map(|kind| match kind {
        notes::Kind::Decision => "decision",
        notes::Kind::Trap => "trap",
        notes::Kind::Correction => "correction",
        notes::Kind::Lesson => "lesson",
        notes::Kind::Convention => "convention",
        notes::Kind::Preference => "preference",
        notes::Kind::DeadEnd => "dead-end",
    })
}

/// What a thread's run shows besides its status.
struct Scanned {
    run: String,
    problems: Vec<Problem>,
}

fn scan_run(run: &Run, events: &[SessionRecord], records: &dyn Records) -> Result<Scanned> {
    let mut problems = Vec::new();
    let clocks: Vec<u32> = events
        .iter()
        .filter_map(|record| match &record.event.observation {
            Observation::Edit {
                attempts: Some(attempts),
                ..
            } => Some(*attempts),
            _ => None,
        })
        .collect();
    let facts = run_facts(run, String::new())?;
    for criterion in facts.criteria {
        let failed: Vec<u32> = criterion
            .failed
            .iter()
            .map(|attempt| attempt.ordinal)
            .collect();
        let count = pure::failures_with_edits_between(&failed, &clocks);
        if count > 1 {
            problems.push(Problem {
                kind: ProblemKind::FailedTwice,
                count,
                text: format!(
                    "the check for criterion {} failed {count} times with edits between",
                    criterion.id
                ),
                runs: vec![run.id.clone()],
            });
        }
    }
    for (found, unresolved) in findings::open_findings(run) {
        problems.push(Problem {
            kind: ProblemKind::OpenFinding,
            count: 1,
            text: format!(
                "finding {} in {}: {}{}",
                found.id,
                found.finding.path(),
                found.finding.title(),
                if unresolved { " (unresolved)" } else { "" }
            ),
            runs: vec![run.id.clone()],
        });
    }
    // The hypotheses the run's own record leaves unsettled: the states
    // delivery waits for, as `continue` reports them.
    for view in super::hypotheses::views(records, run, None, None)?
        .into_iter()
        .filter(|view| view.state.unresolved())
    {
        problems.push(Problem {
            kind: ProblemKind::UnresolvedHypothesis,
            count: 1,
            text: format!(
                "hypothesis {} \"{}\": {}",
                view.id,
                view.text,
                view.detail.as_deref().unwrap_or("no receipt after it yet")
            ),
            runs: vec![run.id.clone()],
        });
    }
    Ok(Scanned {
        run: run.id.clone(),
        problems,
    })
}

/// The project a run belongs to: the key of the object store its checkout
/// uses.
fn project_of(
    repositories: &dyn RepositoryProvider,
    run: &Run,
    keys: &mut BTreeMap<PathBuf, String>,
) -> String {
    let common = run
        .checkout
        .as_ref()
        .map(|bound| bound.common_dir.clone())
        .or_else(|| {
            repositories
                .open(&run.repository)
                .ok()?
                .checkout()
                .ok()
                .flatten()
                .map(|here| here.common_dir)
        });
    match common {
        Some(common) => key_of(repositories, &common, keys),
        None => format!("dir-{}", run.repository.display()),
    }
}

fn key_of(
    repositories: &dyn RepositoryProvider,
    common: &Path,
    keys: &mut BTreeMap<PathBuf, String>,
) -> String {
    keys.entry(common.to_path_buf())
        .or_insert_with(|| {
            repositories
                .project_key(common)
                .unwrap_or_else(|| format!("dir-{}", common.display()))
        })
        .clone()
}

/// What recall needs the caller to read: the notes of the repository at a
/// path, unfiltered. They live in files outside the repository's trees.
pub struct Inputs<'a> {
    pub notes: &'a dyn Fn(&Path) -> Result<Vec<notes::Entry>>,
}

/// A ruling as read from the store: time, run, how it was given, the question, the words.
type RawRuling = (
    u64,
    Option<String>,
    crate::detect::RulingSource,
    Option<String>,
    String,
);

/// Catch up on a project: its threads and their tags, the problems that
/// recur, the user's rulings, what was searched and the next move.
pub fn recall(
    context: RunContext<'_>,
    runner: &dyn RunnerOptions,
    store_path: Option<&Path>,
    here: &Path,
    options: &Options,
    inputs: Inputs<'_>,
) -> Result<Recall> {
    let now = context.clock.now_ms();
    let span = pure::duration(options.since.as_deref().unwrap_or(pure::DEFAULT_WINDOW))?;
    let window = Window::ending(now, span);
    let topic = Topic::new(options.topic.as_deref());
    let view = context.repositories.open(here)?;
    let here_checkout: Checkout = view
        .checkout()?
        .ok_or("this directory is not a checkout of a repository")?;
    let mut keys = BTreeMap::new();
    let own_key = key_of(context.repositories, &here_checkout.common_dir, &mut keys);
    let wanted = options.project.clone().unwrap_or_else(|| own_key.clone());
    let other_project = wanted != own_key;
    let here_key = ContextKey {
        worktree: Some(here_checkout.path.display().to_string()),
        branch: here_checkout.branch.clone(),
    };

    // The store: every run of this project, and a count of the rest.
    let records = if context.store.exists() {
        Some(context.store.read()?)
    } else {
        None
    };
    let mut runs: Vec<(Run, Vec<SessionRecord>)> = Vec::new();
    let mut elsewhere = 0usize;
    if let Some(records) = &records {
        for (id, state) in records.runs()? {
            let run: Run = serde_json::from_str(&state)
                .map_err(|error| format!("run {id} has an unreadable record: {error}"))?;
            if project_of(context.repositories, &run, &mut keys) == wanted {
                let events = records.run_events(&id)?;
                runs.push((run, events));
            } else {
                elsewhere += 1;
            }
        }
    }
    // The repository whose Git is read: here, or a checkout of the named project.
    let repository_path: PathBuf = if other_project {
        runs.iter()
            .find_map(|(run, _)| {
                let path = run
                    .checkout
                    .as_ref()
                    .map_or_else(|| run.repository.clone(), |bound| bound.path.clone());
                path.is_dir().then_some(path)
            })
            .ok_or_else(|| {
                format!("no run of project {wanted} is in this store, so it cannot be read here")
            })?
    } else {
        here.to_path_buf()
    };
    let repository = context.repositories.open(&repository_path)?;
    let repo_checkout = repository
        .checkout()?
        .unwrap_or_else(|| here_checkout.clone());
    let project_notes = (inputs.notes)(&repository_path)?;
    let default = repo_checkout
        .default_branch
        .clone()
        .unwrap_or_else(|| "main".to_owned());

    // Threads: every run, then each branch no run records that carries work.
    let mut built: Vec<Built> = Vec::new();
    let mut scanned: Vec<Scanned> = Vec::new();
    let mut rulings: Vec<RawRuling> = Vec::new();
    let mut summaries: Vec<(u64, Option<String>, String, String)> = Vec::new();
    let mut journal_seen = 0usize;
    let mut receipts = 0usize;
    let mut publish_records = 0usize;
    let mut run_branches: BTreeSet<String> = BTreeSet::new();
    for (run, events) in &runs {
        let Some(records) = &records else { continue };
        let thread = build_run(context, records.as_ref(), run, events)?;
        receipts += run
            .attempts
            .iter()
            .filter(|attempt| attempt.receipt.is_some())
            .count();
        publish_records += run.provider_approvals.len()
            + run
                .external_drafts
                .iter()
                .filter(|draft| draft.publication.is_some())
                .count();
        if let Some(branch) = &thread.status.branch {
            run_branches.insert(branch.clone());
        }
        built.push(thread);
        scanned.push(scan_run(run, events, records.as_ref())?);
    }
    let branches = repository.branches(&default).unwrap_or_default();
    let listed_branches = branches.len();
    for branch in &branches {
        if branch.ahead > 0 && !run_branches.contains(&branch.name) {
            built.push(build_branch(context.repositories, &default, branch));
        }
    }
    let git_unavailable = built
        .iter()
        .filter(|thread| thread.git_unavailable.is_some())
        .count();

    // Journal entries, rulings and transcript summaries: the runs' and the checkout's.
    let mut checkouts: BTreeSet<String> = built
        .iter()
        .filter_map(|thread| thread.context.worktree.clone())
        .collect();
    checkouts.insert(repo_checkout.path.display().to_string());
    let mut sources: Vec<(Option<String>, Vec<SessionRecord>)> = runs
        .iter()
        .map(|(run, events)| (Some(run.id.clone()), events.clone()))
        .collect();
    if let Some(records) = &records {
        for checkout in &checkouts {
            let unbound: Vec<SessionRecord> = records
                .session_events(None, None, Some(checkout))?
                .into_iter()
                .filter(|record| record.run_id.is_none())
                .collect();
            sources.push((None, unbound));
        }
    }
    // Store records that could confirm a summary: other findings, rulings, criteria.
    let mut store_texts: Vec<String> = Vec::new();
    for (_, events) in &sources {
        for record in events {
            match &record.event.observation {
                Observation::Journal {
                    entry: EntryKind::Finding,
                    text,
                    source,
                    ..
                } if source
                    .as_deref()
                    .is_none_or(|source| pure::transcript_session(source).is_none()) =>
                {
                    store_texts.push(text.clone());
                }
                Observation::Ruling { text, .. } => store_texts.push(text.clone()),
                _ => {}
            }
        }
    }
    for thread in &built {
        for line in &thread.detail.criteria {
            store_texts.push(line.statement.clone());
        }
    }
    let mut topic_journal = Kept::default();
    for (run, events) in &sources {
        for record in events {
            if !window.holds(record.event.at_ms) {
                continue;
            }
            match &record.event.observation {
                Observation::Journal {
                    entry,
                    text,
                    because,
                    source,
                    ..
                } => {
                    journal_seen += 1;
                    let said = format!("{text} {}", because.as_deref().unwrap_or_default());
                    let keep = topic.matches(&said, &[]);
                    topic_journal.add(keep);
                    if keep
                        && *entry == EntryKind::Finding
                        && let Some(source) = source
                        && pure::transcript_session(source).is_some()
                    {
                        summaries.push((
                            record.event.at_ms,
                            run.clone(),
                            source.clone(),
                            text.clone(),
                        ));
                    }
                }
                Observation::Ruling {
                    text,
                    source,
                    asked,
                    ..
                } if topic.matches(text, &[]) => {
                    rulings.push((
                        record.event.at_ms,
                        run.clone(),
                        *source,
                        asked.clone(),
                        text.clone(),
                    ));
                }
                _ => {}
            }
        }
    }
    let names_a_commit = |word: &str| repository.commit(word).is_ok();
    let summary_lines: Vec<SummaryLine> = summaries
        .into_iter()
        .map(|(at, run, source, text)| {
            let status = if pure::confirmed(&text, &store_texts, &names_a_commit) {
                "confirmed by a store record or a commit".to_owned()
            } else {
                pure::UNVERIFIED.to_owned()
            };
            SummaryLine {
                at: pure::instant(at),
                run,
                source,
                text,
                status,
            }
        })
        .collect();
    let mut ruling_lines: Vec<RulingLine> = {
        rulings.sort_by_key(|ruling| ruling.0);
        rulings
            .into_iter()
            .map(|(at, run, source, asked, text)| RulingLine {
                at: pure::instant(at),
                run,
                source: source.as_str(),
                asked,
                text,
            })
            .collect()
    };
    ruling_lines.dedup_by(|a, b| a.at == b.at && a.text == b.text && a.run == b.run);

    // The window, then the topic. What each leaves out is counted.
    let (inside, outside): (Vec<Built>, Vec<Built>) = built
        .into_iter()
        .partition(|thread| window.holds(thread.status.last_activity_ms));
    let mut topic_threads = Kept::default();
    let mut topic_criteria = Kept::default();
    let mut shown: Vec<Built> = Vec::new();
    for thread in inside {
        if !topic.is_empty() {
            for line in &thread.detail.criteria {
                topic_criteria.add(topic.matches(&line.statement, &[]));
            }
        }
        let keep = topic.matches(&thread.text, &thread.paths);
        topic_threads.add(keep);
        if keep {
            shown.push(thread);
        }
    }
    let in_scope_runs: BTreeSet<&str> = shown
        .iter()
        .filter_map(|thread| thread.status.run.as_deref())
        .collect();

    // Problems: only those of threads in scope, plus the project's corrections.
    let mut problems: Vec<Problem> = Vec::new();
    for scan in &scanned {
        if in_scope_runs.contains(scan.run.as_str()) {
            problems.extend(scan.problems.iter().cloned());
        }
    }
    for thread in &shown {
        if thread.status.tag == Tag::Reverted {
            problems.push(Problem {
                kind: ProblemKind::RevertedFix,
                count: 1,
                text: format!(
                    "a fix was reverted: {}",
                    thread.status.line.split(" (run").next().unwrap_or_default()
                ),
                runs: thread.status.run.clone().into_iter().collect(),
            });
        }
    }
    let mut topic_notes = Kept::default();
    let mut kept_notes: Vec<&notes::Entry> = Vec::new();
    for note in &project_notes {
        let keep = topic.matches(&format!("{} {}", note.id, note.text), &note.locus);
        topic_notes.add(keep);
        if keep {
            kept_notes.push(note);
        }
    }
    let corrections: Vec<Correction> = kept_notes
        .iter()
        .filter(|note| note.kind == Some(notes::Kind::Correction))
        .map(|note| Correction {
            id: note.id.clone(),
            text: note.text.clone(),
            paths: note.locus.clone(),
        })
        .collect();
    problems.extend(pure::repeated_corrections(&corrections));
    let problems = pure::rank(problems);

    // The next move: the action `continue` gives for this context's run, else
    // the most recently active thread's.
    let next_move = next_move(
        context,
        runner,
        store_path,
        here,
        &shown,
        records.as_deref(),
    )?;

    // Group by context, this one first, then the most recently active.
    let mut groups: BTreeMap<ContextKey, Vec<Built>> = BTreeMap::new();
    for thread in shown {
        groups
            .entry(thread.context.clone())
            .or_default()
            .push(thread);
    }
    let mut groups: Vec<(ContextKey, Vec<Built>)> = groups.into_iter().collect();
    for (_, threads) in &mut groups {
        threads.sort_by(|a, b| {
            b.status
                .last_activity_ms
                .cmp(&a.status.last_activity_ms)
                .then_with(|| a.status.line.cmp(&b.status.line))
        });
    }
    groups.sort_by(|(a, left), (b, right)| {
        let is_here = |key: &ContextKey| key.worktree == here_key.worktree;
        is_here(b)
            .cmp(&is_here(a))
            .then_with(|| {
                let latest = |threads: &Vec<Built>| {
                    threads
                        .iter()
                        .map(|thread| thread.status.last_activity_ms)
                        .max()
                };
                latest(right).cmp(&latest(left))
            })
            .then_with(|| a.cmp(b))
    });
    let mut counts: BTreeMap<Tag, usize> = BTreeMap::new();
    let mut contexts = Vec::new();
    let mut thread_total = 0usize;
    for (key, threads) in groups {
        let here_group = key.worktree == here_key.worktree;
        let mut out = Vec::new();
        for thread in threads {
            thread_total += 1;
            *counts.entry(thread.status.tag).or_default() += 1;
            out.push(ThreadOut {
                detail: options.full.then_some(thread.detail),
                status: thread.status,
            });
        }
        contexts.push(ContextGroup {
            worktree: key.worktree,
            branch: key.branch,
            here: here_group,
            threads: out,
        });
    }

    let window_text = options
        .since
        .clone()
        .unwrap_or_else(|| pure::DEFAULT_WINDOW.to_owned());
    let topic_text = (!topic.is_empty()).then(|| topic.words().join(" "));
    let scope = Scope {
        statement: format!(
            "{} (every worktree and branch it has), the last {window_text}, {}",
            if other_project {
                format!("project {wanted}, which the user named")
            } else {
                format!("this project ({})", short_id(&wanted))
            },
            match &topic_text {
                Some(words) => format!("topic: {words}"),
                None => "no topic".to_owned(),
            }
        ),
        project: wanted.clone(),
        other_project,
        since: pure::instant(window.since_ms),
        until: pure::instant(window.until_ms),
        window: window_text,
        topic: topic_text.clone(),
        here: here_key.clone(),
    };
    let left_out = LeftOut {
        other_projects: elsewhere,
        outside_window: outside.len(),
        topic: (!topic.is_empty()).then_some(TopicLeftOut {
            threads: topic_threads.left_out,
            journal_entries: topic_journal.left_out,
            notes: topic_notes.left_out,
            criteria: topic_criteria.left_out,
        }),
    };
    let searched = Searched {
        runs: runs.len(),
        journal_entries: journal_seen,
        notes: project_notes.len(),
        receipts,
        publish_records,
        git: GitSearched {
            default_branch: default,
            worktrees: checkouts.len(),
            branches: listed_branches,
            unavailable: git_unavailable,
        },
    };
    let capsule = capsule(
        &scope,
        thread_total,
        &counts,
        &problems,
        &ruling_lines,
        &next_move,
    );
    Ok(Recall {
        schema_version: VERSION,
        scope,
        capsule,
        contexts,
        problems,
        rulings: ruling_lines,
        agent_summaries: summary_lines,
        next_move,
        left_out,
        searched,
        notes: options.full.then(|| {
            kept_notes
                .iter()
                .map(|note| NoteLine {
                    id: note.id.clone(),
                    kind: note_kind(note.kind),
                    text: note.text.clone(),
                    paths: note.locus.clone(),
                })
                .collect()
        }),
    })
}

/// At most five bullets, each computed from the rest of the document.
fn capsule(
    scope: &Scope,
    threads: usize,
    counts: &BTreeMap<Tag, usize>,
    problems: &[Problem],
    rulings: &[RulingLine],
    next: &NextMove,
) -> Vec<String> {
    let mut bullets = vec![format!("Scope: {}", scope.statement)];
    let tags: Vec<String> = counts
        .iter()
        .map(|(tag, count)| format!("{count} {}", tag.plural()))
        .collect();
    bullets.push(if threads == 0 {
        "No thread in this scope has a record.".to_owned()
    } else {
        format!("{threads} thread(s): {}.", tags.join(", "))
    });
    if let Some(problem) = problems.first() {
        bullets.push(format!(
            "Most frequent problem (×{}): {}",
            problem.count, problem.text
        ));
    }
    if let Some(ruling) = rulings.last() {
        bullets.push(format!(
            "{} ruling(s) in the user's words; the latest is from {}.",
            rulings.len(),
            ruling.at
        ));
    }
    bullets.push(format!(
        "Next: {}",
        next.command
            .as_ref()
            .map_or_else(|| next.why.clone(), |argv| argv.join(" "))
    ));
    bullets.truncate(pure::CAPSULE);
    bullets
}

fn next_move(
    context: RunContext<'_>,
    runner: &dyn RunnerOptions,
    store_path: Option<&Path>,
    here: &Path,
    shown: &[Built],
    records: Option<&(dyn Records + '_)>,
) -> Result<NextMove> {
    let none = |why: &str| NextMove {
        thread: None,
        why: why.to_owned(),
        action: None,
        command: None,
    };
    let Some(records) = records else {
        return Ok(none("the store holds no run, so there is no next action"));
    };
    // This context's run first, then the most recently active run overall,
    // preferring work that is not already merged or reverted.
    let bound = super::porcelain::latest_run(context, here, None).ok();
    let (run, why) = match bound {
        Some(id) => (id, "the run of this context".to_owned()),
        None => {
            let mut candidates: Vec<&Built> = shown
                .iter()
                .filter(|thread| thread.status.run.is_some())
                .collect();
            candidates.sort_by_key(|thread| std::cmp::Reverse(thread.status.last_activity_ms));
            let open = candidates
                .iter()
                .find(|thread| !matches!(thread.status.tag, Tag::Merged | Tag::Reverted));
            match open.or(candidates.first()) {
                Some(thread) => (
                    thread.status.run.clone().unwrap_or_default(),
                    "this context has no run; the most recently active thread's run".to_owned(),
                ),
                None => {
                    return Ok(none(
                        "no thread in scope has a run, so there is no next action",
                    ));
                }
            }
        }
    };
    let Some(loaded) = load_run(records, &run)? else {
        return Ok(none("the run is not recorded in this store"));
    };
    let ownership = Ownership::from_records(&records.transfers(&run)?);
    let action = next_action(records, &loaded, &ownership, runner, store_path)?;
    let command = action
        .commands()
        .first()
        .map(|invocation| invocation.argv.clone());
    Ok(NextMove {
        thread: Some(run),
        why,
        action: Some(serde_json::to_value(&action)?),
        command,
    })
}
