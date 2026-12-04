//! `haydn reflect` (ADR 0088): candidates from the store, the agent's
//! verdicts, and writes to Haydn's home after the user approves each one.
//!
//! The decisions are `haydn_core::reflect`'s. This module reads the files
//! they need and writes the ones they plan, and writes nothing to the
//! repository or to an installed plugin.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use clap::{Subcommand, ValueEnum};
use haydn_adapters_git as git;
use haydn_adapters_sqlite::SqliteRunStore;
use haydn_core::Result;
use haydn_core::coordinator::{self, ports::RunContext};
use haydn_core::notes::Correction;
use haydn_core::reflect::{
    self, Candidate, Destination, Edit, Entry, Ledger, Mined, Proposal, Root, Sightings, State,
    Verdict,
};
use serde::Serialize;

use crate::authority::authorized;

#[derive(Subcommand)]
pub enum Action {
    /// Keep a candidate an agent mined from a transcript. It is labelled
    /// unverified: the store holds nothing that backs it.
    Add {
        #[arg(long, value_enum)]
        kind: MinedKind,
        /// `transcript:SESSION_ID`.
        #[arg(long)]
        source: String,
        /// A path the lesson or the failure is about. Repeat as needed.
        #[arg(long)]
        path: Vec<String>,
        /// The skill that should have fired, for `--kind skill`.
        #[arg(long)]
        skill: Option<String>,
        /// What the transcript showed.
        text: String,
    },
    /// Keep the agent's call on one candidate.
    Record {
        /// The candidate's id, as `haydn reflect` prints it.
        id: String,
        #[arg(long, value_enum)]
        verdict: Choice,
        /// Why: for accept, why it will still hold in six months.
        #[arg(long)]
        reason: String,
        /// The proposal a destination takes; only with accept.
        #[arg(long)]
        proposal: Option<PathBuf>,
    },
    /// Present what was accepted, rejected and backlogged, then write each
    /// accepted proposal to Haydn's home once the user approves it.
    Apply,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum MinedKind {
    Correction,
    Skill,
    Failure,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Choice {
    Accept,
    Reject,
    Backlog,
}

/// What the command is about: the store, the checkout and the run.
pub struct Scope<'a> {
    pub store: &'a SqliteRunStore,
    pub context: RunContext<'a>,
    pub repo: &'a Path,
    pub run: Option<String>,
    /// The corrections the checkout's notes hold.
    pub notes: Vec<Correction>,
}

pub fn run(scope: Scope<'_>, action: Option<Action>) -> Result<()> {
    let here = scope.repo.canonicalize()?;
    let run = coordinator::latest_run(scope.context, &here, scope.run.clone())?;
    let home = git::Repository::open(&here)?.home()?;
    let others = other_projects(&home)?;
    let elsewhere = others
        .iter()
        .flat_map(|project| {
            project
                .lesson
                .iter()
                .map(|seen| haydn_core::operator::normalize(&seen.text))
        })
        .collect::<BTreeSet<_>>();
    let ledger_path = ledger_path(scope.store, &run)?;
    let mut ledger = load(&ledger_path, &run)?;
    let extract = |notes: Vec<Correction>| -> Result<Vec<Candidate>> {
        let facts = coordinator::reflect_facts(scope.context, &run, notes, elsewhere.clone())?;
        Ok(reflect::extract(&facts))
    };
    match action {
        None => {
            let all = ledger.candidates(extract(scope.notes)?);
            emit(&View::of(&run, &all, &ledger))
        }
        Some(Action::Add {
            kind,
            source,
            path,
            skill,
            text,
        }) => {
            let found = reflect::mined(
                match kind {
                    MinedKind::Correction => Mined::Correction,
                    MinedKind::Skill => Mined::Skill,
                    MinedKind::Failure => Mined::Failure,
                },
                &text,
                &source,
                &path,
                skill.as_deref(),
                &elsewhere,
            )?;
            let summary = serde_json::json!({
                "schema_version": 1,
                "run_id": run,
                "added": found.id,
                "unverified": true,
                "destination": found.destination.as_str(),
            });
            ledger.add_transcript(found);
            save(&ledger_path, &ledger)?;
            emit(&summary)
        }
        Some(Action::Record {
            id,
            verdict,
            reason,
            proposal,
        }) => {
            let all = ledger.candidates(extract(scope.notes)?);
            let candidate = all
                .iter()
                .find(|candidate| candidate.id == id)
                .ok_or_else(|| {
                    format!("{id} is not a candidate of run {run}; list them with `haydn reflect`")
                })?;
            let proposal = proposal
                .map(|file| {
                    fs::read_to_string(&file)
                        .map_err(|error| format!("{}: {error}", file.display()))
                })
                .transpose()?;
            let verdict = match verdict {
                Choice::Accept => Verdict::Accept,
                Choice::Reject => Verdict::Reject,
                Choice::Backlog => Verdict::Backlog,
            };
            ledger.record(candidate, verdict, &reason, proposal.as_deref())?;
            save(&ledger_path, &ledger)?;
            emit(&serde_json::json!({
                "schema_version": 1,
                "run_id": run,
                "candidate": id,
                "verdict": verdict.as_str(),
                "destination": candidate.destination.as_str(),
                "written": false,
            }))
        }
        Some(Action::Apply) => apply(&scope, &home, &others, &run, &ledger_path, ledger),
    }
}

/// One candidate as `haydn reflect` prints it, with the agent's call.
#[derive(Serialize)]
struct Shown<'a> {
    #[serde(flatten)]
    candidate: &'a Candidate,
    #[serde(skip_serializing_if = "Option::is_none")]
    verdict: Option<Verdict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    applied: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    declined: Option<bool>,
}

#[derive(Serialize)]
struct View<'a> {
    schema_version: u32,
    run_id: &'a str,
    candidates: Vec<Shown<'a>>,
}

impl<'a> View<'a> {
    fn of(run: &'a str, all: &'a [Candidate], ledger: &'a Ledger) -> Self {
        Self {
            schema_version: 1,
            run_id: run,
            candidates: all
                .iter()
                .map(|candidate| {
                    let entry = ledger.entry(&candidate.id);
                    Shown {
                        candidate,
                        verdict: entry.map(|entry| entry.verdict),
                        reason: entry.map(|entry| entry.reason.as_str()),
                        applied: entry.and_then(|entry| match &entry.state {
                            State::Applied { at } => Some(at.as_str()),
                            _ => None,
                        }),
                        declined: entry
                            .filter(|entry| entry.state == State::Declined)
                            .map(|_| true),
                    }
                })
                .collect(),
        }
    }
}

fn emit(value: &impl Serialize) -> Result<()> {
    use std::io::Write as _;
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, value)?;
    writeln!(stdout)?;
    Ok(())
}

// ---------------------------------------------------------------------
// The ledger, in Haydn's state beside the run store

fn ledger_path(store: &SqliteRunStore, run: &str) -> Result<PathBuf> {
    if run.is_empty() || !run.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err("a run id is letters, digits and `-`".into());
    }
    let directory = store
        .path()
        .parent()
        .ok_or("the run store has no directory")?;
    Ok(directory.join("reflect").join(format!("{run}.json")))
}

fn load(path: &Path, run: &str) -> Result<Ledger> {
    match fs::read_to_string(path) {
        Ok(text) => {
            Ok(serde_json::from_str(&text)
                .map_err(|error| format!("{}: {error}", path.display()))?)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Ledger::new(run)),
        Err(error) => Err(error.into()),
    }
}

fn save(path: &Path, ledger: &Ledger) -> Result<()> {
    write_atomically(path, &(serde_json::to_string_pretty(ledger)? + "\n"))
}

fn write_atomically(path: &Path, content: &str) -> Result<()> {
    use std::io::Write as _;
    let directory = path.parent().ok_or("a file has a directory")?;
    fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(content.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

// ---------------------------------------------------------------------
// The lessons other projects kept: the bridge to the operator's memory

/// Every project's reflected lessons on this device other than this one's,
/// read from `repos/*/reflect/lessons.toml`. Bridged from `task/haydn-home`,
/// whose promotion reads each project's notes.
fn other_projects(home: &git::home::Home) -> Result<Vec<Sightings>> {
    let mut found = Vec::new();
    let Ok(listing) = fs::read_dir(home.directory.parent().map(Path::to_path_buf).unwrap_or_default()) else {
        return Ok(found);
    };
    for entry in listing.flatten() {
        if entry.path() == home.directory {
            continue;
        }
        if let Ok(text) = fs::read_to_string(entry.path().join("reflect").join("lessons.toml"))
            && let Ok(project) = Sightings::parse(&text)
            && project.key != home.key.key
        {
            found.push(project);
        }
    }
    found.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(found)
}

/// The operator's memory, outside every project.
fn operator_directory() -> Result<PathBuf> {
    git::operator::directory()
}

fn read_optional(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

// ---------------------------------------------------------------------
// Apply

/// What approving one entry writes.
struct Plan {
    edits: Vec<(PathBuf, String)>,
    /// The file the proposal itself lands in, for the person approving.
    shown: PathBuf,
    promoted: Vec<String>,
    refused: Vec<(String, &'static str)>,
}

fn plan(entry: &Entry, home: &git::home::Home, others: &[Sightings]) -> Result<Plan> {
    let candidate = &entry.candidate;
    let operator = operator_directory()?;
    let base = |root: Root| match root {
        Root::Home => home.directory.clone(),
        Root::Operator => operator.clone(),
    };
    let mut edits = Vec::new();
    let mut place = |edit: Edit| {
        let path = base(edit.root).join(&edit.path);
        edits.push((path.clone(), edit.content));
        path
    };
    let (mut promoted, mut refused) = (Vec::new(), Vec::new());
    let shown = match candidate.destination {
        Destination::OperatorMemory => {
            let text = candidate
                .lesson
                .as_deref()
                .ok_or("this lesson's note cannot be read now, so it cannot be promoted")?;
            let lessons = sighted(home, text, &mut place)?;
            let mut projects = others.to_vec();
            projects.push(lessons.1);
            let promotion = reflect::promote(
                &projects,
                read_optional(&operator_directory()?.join("lessons.toml"))?.as_deref(),
                read_optional(&operator_directory()?.join("counters.toml"))?.as_deref(),
            )?;
            if !promotion.promoted.is_empty() {
                place(Edit {
                    root: Root::Operator,
                    path: "lessons.toml".to_owned(),
                    content: promotion.lessons,
                });
                place(Edit {
                    root: Root::Operator,
                    path: "counters.toml".to_owned(),
                    content: promotion.counters,
                });
            }
            let mine = haydn_core::operator::lesson_id(text);
            promoted = promotion
                .promoted
                .into_iter()
                .filter(|id| *id == mine)
                .collect();
            refused = promotion
                .refused
                .into_iter()
                .filter(|found| found.id == mine)
                .map(|found| (found.id, found.reason))
                .collect();
            if promoted.is_empty() {
                lessons.0
            } else {
                operator_directory()?.join("lessons.toml")
            }
        }
        Destination::Trigger => {
            let Proposal::Trigger { skill, query } = parse(entry)? else {
                return Err("the proposal is not a trigger".into());
            };
            place(Edit {
                root: Root::Home,
                path: format!("reflect/triggers/{}.patch.json", candidate.id),
                content: reflect::trigger_patch(&skill, &query)?,
            })
        }
        Destination::Prevent => {
            let Proposal::Rule(rule) = parse(entry)? else {
                return Err("the proposal is not a rule".into());
            };
            let file = home.directory.join("reflect").join("rules.toml");
            let content =
                reflect::add_rule(read_optional(&file)?.as_deref(), &candidate.id, &rule)?;
            place(Edit {
                root: Root::Home,
                path: "reflect/rules.toml".to_owned(),
                content,
            })
        }
        Destination::Playbook => {
            let Proposal::Playbook { document } = parse(entry)? else {
                return Err("the proposal is not a playbook change".into());
            };
            let shown = place(Edit {
                root: Root::Home,
                path: format!("playbooks/reflect-{}.md", candidate.id),
                content: document,
            });
            if let Some(text) = candidate
                .lesson
                .as_deref()
                .filter(|_| candidate.paths.is_empty())
            {
                sighted(home, text, &mut place)?;
            }
            shown
        }
    };
    Ok(Plan {
        edits,
        shown,
        promoted,
        refused,
    })
}

/// This project's lessons file with `text` added: the edit, where it goes
/// and what the project now holds.
fn sighted(
    home: &git::home::Home,
    text: &str,
    place: &mut impl FnMut(Edit) -> PathBuf,
) -> Result<(PathBuf, Sightings)> {
    let file = home.directory.join("reflect").join("lessons.toml");
    let held = match read_optional(&file)? {
        Some(text) => Sightings::parse(&text)?,
        None => Sightings::default(),
    };
    let project = Sightings {
        name: home.name.clone(),
        key: home.key.key.clone(),
        lesson: held.lesson,
    }
    .with(text);
    let path = place(Edit {
        root: Root::Home,
        path: "reflect/lessons.toml".to_owned(),
        content: project.render()?,
    });
    Ok((path, project))
}

fn parse(entry: &Entry) -> Result<Proposal> {
    let text = entry
        .proposal
        .as_deref()
        .ok_or("an accepted proposal of this destination has its text")?;
    Proposal::parse(&entry.candidate, text)
}

#[derive(Serialize)]
struct Applied {
    id: String,
    destination: &'static str,
    written: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    promoted: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    kept_in_projects: Vec<String>,
}

fn apply(
    scope: &Scope<'_>,
    home: &git::home::Home,
    others: &[Sightings],
    run: &str,
    ledger_path: &Path,
    mut ledger: Ledger,
) -> Result<()> {
    if ledger.entries.is_empty() {
        return Err(
            "nothing was judged: record a verdict for each candidate with `haydn reflect record`"
                .into(),
        );
    }
    eprintln!("{}", reflect::presentation(&ledger));
    let waiting: Vec<Entry> = ledger.pending().cloned().collect();
    let mut applied = Vec::new();
    let mut declined = Vec::new();
    authorized(scope.store, scope.context.clock, Some(run), |operator| {
        if waiting.is_empty() {
            return Ok(());
        }
        operator.require_available()?;
        let mut asked = Vec::new();
        for entry in &waiting {
            let id = &entry.candidate.id;
            let plan = plan(entry, home, others)?;
            let words = reflect::confirmation(entry, &plan.shown.display().to_string());
            match operator.confirm(&words, "reflect") {
                Ok(true) => {
                    let mut written = Vec::new();
                    for (path, content) in &plan.edits {
                        write_atomically(path, content)?;
                        written.push(path.display().to_string());
                    }
                    ledger.settle(
                        id,
                        State::Applied {
                            at: plan.shown.display().to_string(),
                        },
                    );
                    save(ledger_path, &ledger)?;
                    applied.push(Applied {
                        id: id.clone(),
                        destination: entry.candidate.destination.as_str(),
                        written,
                        promoted: plan.promoted,
                        kept_in_projects: plan
                            .refused
                            .iter()
                            .map(|(_, reason)| (*reason).to_owned())
                            .collect(),
                    });
                }
                Ok(false) => {
                    ledger.settle(id, State::Declined);
                    save(ledger_path, &ledger)?;
                    declined.push(id.clone());
                }
                // A chat that has not been answered yet: ask for the rest
                // too, so the user answers every question once.
                Err(error) => asked.push(error.to_string()),
            }
        }
        if asked.is_empty() {
            Ok(())
        } else {
            Err(asked.join("\n\n").into())
        }
    })?;
    emit(&serde_json::json!({
        "schema_version": 1,
        "run_id": run,
        "applied": applied,
        "declined": declined,
        "nothing_waiting": waiting.is_empty(),
    }))
}
