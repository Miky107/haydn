//! `haydn reflect` (ADR 0088): candidates from the store, the agent's
//! verdicts, and writes to Haydn's home after the user approves each one.
//!
//! The decisions are `haydn_core::reflect`'s. This module reads the files
//! they need and writes the ones they plan, and writes nothing to the
//! repository or to an installed plugin.

use haydn_adapters_system::pathfs;
use std::path::{Path, PathBuf};

use clap::{Subcommand, ValueEnum};
use haydn_adapters_git as git;
use haydn_adapters_sqlite::SqliteRunStore;
use haydn_core::Result;
use haydn_core::coordinator::{self, ports::RunContext};
use haydn_core::notes::{self, Correction};
use haydn_core::reflect::{
    self, Candidate, Destination, Edit, Entry, Ledger, Mined, Proposal, State, Verdict,
};
use serde::Serialize;

use crate::authority::authorized_at;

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
    let elsewhere = git::operator::lessons_elsewhere(&home.key.key)?;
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
                    pathfs::read_to_string(&file)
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
        Some(Action::Apply) => apply(&scope, &home, &run, &ledger_path, ledger),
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
    match pathfs::read_to_string(path) {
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
    pathfs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(content.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

// ---------------------------------------------------------------------
// Apply

/// What approving one entry writes.
struct Plan {
    edits: Vec<(PathBuf, String)>,
    /// Where the proposal lands, for the person approving.
    shown: String,
    /// A rule for the run's table, which approving proposes.
    rule: Option<reflect::RuleProposal>,
    /// The lesson this approval makes the operator's memory consider.
    crosses: Option<String>,
}

fn plan(entry: &Entry, repo: &Path, home: &git::home::Home, run: &str) -> Result<Plan> {
    let candidate = &entry.candidate;
    let mut edits = Vec::new();
    let mut place = |edit: Edit| {
        let path = home.directory.join(&edit.path);
        edits.push((path.clone(), edit.content));
        path
    };
    let mut crosses = None;
    let mut rule = None;
    let shown = match candidate.destination {
        Destination::OperatorMemory => {
            let text = candidate
                .lesson
                .as_deref()
                .ok_or("this lesson's note cannot be read now, so it cannot be promoted")?;
            crosses = Some(haydn_core::operator::lesson_id(text));
            noted(
                repo,
                home,
                &candidate.id,
                text,
                &candidate.paths,
                &mut place,
            )?
            .display()
            .to_string()
        }
        Destination::Trigger => {
            let Proposal::Trigger { skill, query } = parse(entry)? else {
                return Err("the proposal is not a trigger".into());
            };
            place(Edit {
                path: format!("reflect/triggers/{}.patch.json", candidate.id),
                content: reflect::trigger_patch(&skill, &query)?,
            })
            .display()
            .to_string()
        }
        Destination::Prevent => {
            let Proposal::Rule(proposal) = parse(entry)? else {
                return Err("the proposal is not a rule".into());
            };
            let shown = format!("the rules of run {run}");
            rule = Some(proposal);
            shown
        }
        Destination::Playbook => {
            let Proposal::Playbook { document } = parse(entry)? else {
                return Err("the proposal is not a playbook change".into());
            };
            place(Edit {
                path: format!("playbooks/reflect-{}.md", candidate.id),
                content: document,
            })
            .display()
            .to_string()
        }
    };
    Ok(Plan {
        edits,
        shown,
        rule,
        crosses,
    })
}

/// The project's notes with `text` as a lesson, when they do not hold it
/// yet: what the operator's pass counts as this project having met it.
/// Returns the notes file's path.
fn noted(
    repo: &Path,
    home: &git::home::Home,
    id: &str,
    text: &str,
    source_loci: &[String],
    place: &mut impl FnMut(Edit) -> PathBuf,
) -> Result<PathBuf> {
    let existing = home.read(haydn_core::home::NOTES_FILE)?.unwrap_or_default();
    let wanted = haydn_core::operator::normalize(text);
    let held = notes::lessons(&existing)?
        .into_iter()
        .any(|held| haydn_core::operator::normalize(&held.text) == wanted);
    if held {
        return Ok(home.directory.join(haydn_core::home::NOTES_FILE));
    }
    let note = notes::NewNote {
        id: Some(format!("reflect-{id}")),
        kind: notes::Kind::Lesson,
        text: text.trim().to_owned(),
        locus: Vec::new(),
        checks: Vec::new(),
        supersedes: None,
        candidate: false,
        origin: None,
        applies_when: Vec::new(),
        source_loci: source_loci.to_vec(),
    };
    let view = git::Repository::open(repo)?;
    let stamp = notes::stamp(&view, notes::CHECKOUT, &[], crate::clock()?.now_ms())?;
    let allowance = notes::Allowance {
        limit: crate::memory::policy().project_budget_chars,
        over: false,
    };
    let added = notes::add(&existing, notes::NOTES, note, stamp, &allowance)?;
    Ok(place(Edit {
        path: haydn_core::home::NOTES_FILE.to_owned(),
        content: added.written,
    }))
}

/// The rule in the run's table of rules (ADR 0080), where the operator reads
/// it with `haydn rules list` and adopts it into the policy. A rule with no
/// check is written down at level doc until one enforces it.
fn propose(scope: &Scope<'_>, run: &str, rule: &reflect::RuleProposal) -> Result<String> {
    let response = coordinator::propose_rule(
        scope.context,
        run,
        rule.text.clone(),
        rule.level(),
        rule.check.clone(),
    )?;
    let value = serde_json::to_value(&response)?;
    match value.get("disposition").and_then(|found| found.as_str()) {
        Some("rule_recorded") => Ok(haydn_core::lessons::rule_id(&rule.text)),
        _ => Err(format!("the rule was not proposed: {value}").into()),
    }
}

/// The operator's pass over every project's notes, and where the lesson
/// `mine` stands: in the operator's memory, or refused, and why. A note
/// promotes when it is written, so the lesson may have crossed already.
fn crossed(mine: &str) -> Result<(Vec<String>, Vec<String>)> {
    let (_, memory) = git::operator::sync()?;
    let promoted = memory
        .lessons
        .iter()
        .filter(|lesson| lesson.id == mine)
        .map(|lesson| lesson.id.clone())
        .collect();
    let kept = memory
        .rejections
        .iter()
        .filter(|rejection| {
            rejection.kind == haydn_core::operator::Item::Lesson && rejection.id == mine
        })
        .map(|rejection| format!("{:?}", rejection.reason))
        .collect();
    Ok((promoted, kept))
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
    /// The rule proposed in the run's table, to adopt into the policy.
    #[serde(skip_serializing_if = "Option::is_none")]
    rule: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    promoted: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    kept_in_projects: Vec<String>,
}

fn apply(
    scope: &Scope<'_>,
    home: &git::home::Home,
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
    // Writing the home changes its snapshot: approvals bind to the project.
    authorized_at(
        scope.store,
        scope.context.clock,
        Some(run),
        git::project_working_tree,
        |operator| {
            if waiting.is_empty() {
                return Ok(());
            }
            operator.require_available()?;
            let mut asked = Vec::new();
            for entry in &waiting {
                let id = &entry.candidate.id;
                let plan = plan(entry, scope.repo, home, run)?;
                let words = reflect::confirmation(entry, &plan.shown);
                match operator.confirm(&words, "reflect") {
                    Ok(true) => {
                        let mut written = Vec::new();
                        for (path, content) in &plan.edits {
                            write_atomically(path, content)?;
                            written.push(path.display().to_string());
                        }
                        if written
                            .iter()
                            .any(|path| path.ends_with(haydn_core::home::NOTES_FILE))
                        {
                            home.record(
                                haydn_core::home::NOTES_FILE,
                                &format!("docs: note reflect-{id}"),
                            )?;
                        }
                        let rule = plan
                            .rule
                            .as_ref()
                            .map(|rule| propose(scope, run, rule))
                            .transpose()?;
                        let (promoted, kept) = match &plan.crosses {
                            Some(mine) => crossed(mine)?,
                            None => Default::default(),
                        };
                        ledger.settle(
                            id,
                            State::Applied {
                                at: plan.shown.clone(),
                            },
                        );
                        save(ledger_path, &ledger)?;
                        applied.push(Applied {
                            id: id.clone(),
                            destination: entry.candidate.destination.as_str(),
                            written,
                            rule,
                            promoted,
                            kept_in_projects: kept,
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
        },
    )?;
    emit(&serde_json::json!({
        "schema_version": 1,
        "run_id": run,
        "applied": applied,
        "declined": declined,
        "nothing_waiting": waiting.is_empty(),
    }))
}
