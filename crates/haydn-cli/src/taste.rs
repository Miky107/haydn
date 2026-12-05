//! `haydn quality` and `haydn taste` (ADR 0082): design signals from
//! history, and the taste standard with its per-project corpus.
//!
//! Nothing here is written inside a repository. The corpus, the judges'
//! calibrations and the promoted shapes live in Haydn's state directory,
//! keyed by project, and every path goes through [`directory`], so the home
//! move (`haydn home`, task/haydn-home) changes one function.

use haydn_adapters_system::pathfs;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use haydn_core::coupling::{self, Coupling};
use haydn_core::signals::Policy;
use haydn_core::taste::{
    self, Applicability, Calibrate, Calibration, CalibrationPackets, CalibrationResult,
    Calibrations, Corpus, Entry, Order, PairPacket, PairVerdict, Reference, Shown, Source,
    Standard, Verdict,
};

use super::*;

#[derive(Subcommand)]
pub(crate) enum QualityAction {
    /// Design signals of a change: co-change missed, new cross-module
    /// coupling, scatter, size crossings and scattered conditionals. They
    /// are findings; only a size crossing holds delivery, until a decision
    /// names the path.
    Signals {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        /// A reference whose history is read: the run's target by default.
        #[arg(long)]
        base: Option<String>,
        /// The candidate: the run's latest checked tree by default, else HEAD.
        #[arg(long)]
        candidate: Option<String>,
    },
    /// The files that usually change with one path, from the history.
    Coupling {
        path: String,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long = "ref", default_value = "HEAD")]
        reference: String,
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum TasteAction {
    /// The standard's principles and this project's corpus of decided pairs.
    List {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// An entry of the corpus, or a principle as it holds for the given paths
    /// and work kind: the standard, and the entries that override it there.
    Show {
        /// An entry id (`t-…`) or a principle id.
        id: String,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// A changed path the principle is read for. Repeat as needed.
        #[arg(long)]
        path: Vec<String>,
        /// The work kind the principle is read for.
        #[arg(long)]
        kind: Option<String>,
    },
    /// File a decided pair the hooks did not capture. A ruling or an
    /// operator correction links to the user's own words.
    Record {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        principle: String,
        /// COMMIT:PATH:LINE of the formulation before.
        #[arg(long)]
        before: String,
        /// COMMIT:PATH:LINE of the formulation after.
        #[arg(long)]
        after: String,
        #[arg(long, value_enum)]
        verdict: VerdictArg,
        #[arg(long)]
        reason: String,
        /// Where the decision came from. Required.
        #[arg(long, value_enum)]
        source: SourceArg,
        /// The instant of the user's ruling that decided it, as `continue`
        /// shows it: the run holds the words verbatim. Required for a ruling
        /// or a correction.
        #[arg(long)]
        words: Option<String>,
        /// The run that holds the ruling; the open run of this checkout when omitted.
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        store: Option<PathBuf>,
        /// A glob of the paths the entry applies to. Repeat as needed.
        #[arg(long)]
        applies: Vec<String>,
        /// A work kind the entry applies to. Repeat as needed.
        #[arg(long = "kind")]
        kinds: Vec<String>,
    },
    /// Prepare the corpus's pairs in both orders for a judge, then score
    /// the returned verdicts. Haydn never runs the model.
    Calibrate {
        /// The judge's model, as it names itself in `taste judge record`.
        #[arg(long)]
        judge: String,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// The returned verdicts as JSON (`-` for stdin): score them. Without
        /// it the packets to judge are printed.
        #[arg(long)]
        verdicts: Option<String>,
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
    },
    /// A judo arena's pairwise judgment.
    Judge {
        #[command(subcommand)]
        action: JudgeAction,
    },
    /// Promote the shapes that two or more projects on this device decided
    /// the same way into the operator's memory, paths and identifiers stripped.
    Promote,
}

#[derive(Subcommand)]
pub(crate) enum JudgeAction {
    /// The two changes in both orders with the rubric, for a judge. The
    /// judge sees the request, the criteria and the diffs, never the
    /// trajectory.
    Prepare {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        experiment: String,
    },
    /// Record the judge's verdicts, read as JSON from stdin.
    Record {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        experiment: String,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub(crate) enum VerdictArg {
    Accepted,
    Rejected,
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub(crate) enum SourceArg {
    JudoOutcome,
    Ruling,
    OperatorCorrection,
}

// ------------------------------------------------------------------ files

/// This project's directory of taste records: the `taste` directory of its
/// home, beside its policy and notes and outside every checkout. The one
/// function every reader and writer goes through.
pub(crate) fn directory(repo: &Path) -> Result<PathBuf> {
    Ok(git::Repository::open(repo)?.home()?.directory.join("taste"))
}

/// The operator's memory file for the shapes projects share.
fn promoted_file() -> Result<PathBuf> {
    Ok(git::operator::directory()?.join("taste.toml"))
}

/// The corpus of every project that has a home on this device.
fn corpora() -> Result<Vec<(String, Vec<Entry>)>> {
    let repos = haydn_adapters_system::config::data_dir()?.join("repos");
    let mut projects = Vec::new();
    if let Ok(listing) = pathfs::read_dir(&repos) {
        for project in listing.flatten() {
            let key = project.file_name().to_string_lossy().into_owned();
            if let Some(text) = read_text(&project.path().join("taste").join("corpus.toml"))? {
                projects.push((key, Corpus::parse(&text)?.entries));
            }
        }
    }
    projects.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(projects)
}

fn read_text(file: &Path) -> Result<Option<String>> {
    match pathfs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Write `text` beside `file` and move it into place, so a reader never
/// sees half a file.
fn write_text(file: &Path, text: &str) -> Result<()> {
    let parent = file.parent().ok_or("a taste file has a directory")?;
    pathfs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".{}.tmp", std::process::id()));
    pathfs::write(&temporary, text)?;
    pathfs::rename(&temporary, file)?;
    Ok(())
}

fn corpus(dir: &Path) -> Result<Corpus> {
    match read_text(&dir.join("corpus.toml"))? {
        Some(text) => Corpus::parse(&text),
        None => Ok(Corpus::default()),
    }
}

fn save_corpus(dir: &Path, corpus: &Corpus) -> Result<()> {
    write_text(&dir.join("corpus.toml"), &corpus.render()?)
}

fn calibrations(dir: &Path) -> Result<Calibrations> {
    match read_text(&dir.join("calibration.toml"))? {
        Some(text) => Calibrations::parse(&text),
        None => Ok(Calibrations::default()),
    }
}

/// The run bound to the checkout, when there is one: thresholds and
/// receipts come from it.
fn bound_run(
    store: Option<PathBuf>,
    run: Option<String>,
    here: &Path,
) -> Option<(SqliteRunStore, String)> {
    let records = run_store(store).ok()?;
    let context = run_context(&records).ok()?;
    let id = coordinator::current_run(context, here, run).ok()?;
    Some((records, id))
}

fn policy_of(bound: &Option<(SqliteRunStore, String)>) -> Policy {
    bound
        .as_ref()
        .and_then(|(records, id)| {
            let context = run_context(records).ok()?;
            coordinator::design_policy(context, id).ok()
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------- quality

pub(crate) fn quality(action: QualityAction) -> Result<()> {
    match action {
        QualityAction::Signals {
            repo,
            store,
            run,
            base,
            candidate,
        } => {
            let repo = repo.canonicalize()?;
            let bound = bound_run(store, run, &repo);
            if let Some((records, id)) = &bound {
                let signals = coordinator::signals_for_run(
                    run_context(records)?,
                    id,
                    candidate.as_deref(),
                    base.as_deref(),
                    candidate.as_deref(),
                )?;
                return emit(&signals);
            }
            let base = base.ok_or(
                "no run is open for this checkout: name the history to read with --base REF",
            )?;
            let view = git::GitRepositories.open(&repo)?;
            emit(&coordinator::signals_standalone(
                view.as_ref(),
                &base,
                candidate.as_deref().unwrap_or("HEAD"),
                &Policy::default(),
            )?)
        }
        QualityAction::Coupling {
            path,
            repo,
            reference,
            store,
            run,
        } => {
            let repo = repo.canonicalize()?;
            let policy = policy_of(&bound_run(store, run, &repo));
            let thresholds = policy.thresholds();
            let view = git::GitRepositories.open(&repo)?;
            repository::validate_path(&path)?;
            let history = view.commit_files(&reference, None, thresholds.window)?;
            let found = Coupling::from_history(&history, &thresholds);
            emit(&coupling::partners_of(
                &found,
                &path,
                &reference,
                &thresholds,
                50,
            ))
        }
    }
}

// ------------------------------------------------------------------ taste

/// `COMMIT:PATH:LINE`.
fn reference_of(text: &str, side: &str) -> Result<Reference> {
    let mut parts = text.splitn(2, ':');
    let commit = parts.next().unwrap_or_default();
    let rest = parts.next().ok_or_else(|| {
        format!("--{side} is COMMIT:PATH:LINE, with the commit, the file and the line of the formulation")
    })?;
    let (path, line) = rest
        .rsplit_once(':')
        .ok_or_else(|| format!("--{side} is COMMIT:PATH:LINE, with the line after the path"))?;
    let line: u32 = line
        .parse()
        .map_err(|_| format!("--{side}: `{line}` is no line number"))?;
    Ok(Reference {
        commit: commit.to_owned(),
        path: path.to_owned(),
        line,
        excerpt: None,
    })
}

/// A window of a file at a commit around `line`, or `None` when it is not
/// here.
fn window(view: &dyn RepositoryView, side: &Reference) -> Shown {
    const BEFORE: usize = 4;
    const LENGTH: usize = 40;
    let text = (|| -> Option<String> {
        let tree = view.tree(&side.commit).ok()?;
        let entry = view
            .entries(&tree)
            .ok()?
            .into_iter()
            .find(|entry| entry.path == side.path && entry.is_regular())?;
        let blob = String::from_utf8(view.blob(&entry.object, 1024 * 1024).ok()?).ok()?;
        let first = (side.line as usize).saturating_sub(1 + BEFORE);
        Some(
            blob.lines()
                .skip(first)
                .take(LENGTH)
                .collect::<Vec<_>>()
                .join("\n"),
        )
    })();
    Shown {
        reference: side.label(),
        text,
    }
}

fn principle_error(standard: &Standard, id: &str) -> Result<()> {
    if standard.principle(id).is_none() {
        return Err(format!(
            "`{id}` is no principle of the standard; the principles are {}",
            standard.ids()
        )
        .into());
    }
    Ok(())
}

pub(crate) fn taste(action: TasteAction) -> Result<()> {
    let here = std::env::current_dir()?;
    let standard = Standard::seeded()?;
    match action {
        TasteAction::List { repo } => {
            let dir = directory(&repo)?;
            let entries = corpus(&dir)?;
            emit(&serde_json::json!({
                "schema_version": 1,
                "standard": {
                    "version": standard.version,
                    "principles": standard.principles.iter().map(|principle| serde_json::json!({
                        "id": principle.id,
                        "name": principle.name,
                        "question": principle.question,
                        "proxy": principle.proxy,
                    })).collect::<Vec<_>>(),
                },
                "entries": entries.entries.iter().map(|entry| serde_json::json!({
                    "id": entry.id,
                    "principle": entry.principle,
                    "verdict": entry.verdict,
                    "source": entry.source.as_str(),
                    "applies": entry.applies,
                    "reason": entry.reason,
                    "standard_version": entry.standard_version,
                })).collect::<Vec<_>>(),
                "calibration": calibrations(&dir)?.judges,
            }))
        }
        TasteAction::Show {
            id,
            repo,
            path,
            kind,
        } => {
            let corpus = corpus(&directory(&repo)?)?;
            if let Some(entry) = corpus.get(&id) {
                return emit(entry);
            }
            principle_error(&standard, &id).map_err(|_| {
                format!("`{id}` is neither an entry of this project's corpus nor a principle of the standard")
            })?;
            let held = taste::effective(&standard, &corpus, &path, kind.as_deref());
            emit(&serde_json::json!({
                "schema_version": 1,
                "standard_version": standard.version,
                "paths": path,
                "kind": kind,
                "principle": held.into_iter().find(|principle| principle.id == id),
            }))
        }
        TasteAction::Record {
            repo,
            principle,
            before,
            after,
            verdict,
            reason,
            source,
            words,
            run,
            store,
            applies,
            kinds,
        } => {
            let view = git::GitRepositories.open(&repo)?;
            let words = match words {
                Some(at) => {
                    let (records, id) = bound_run(store, run, &repo.canonicalize()?).ok_or(
                        "no run is open for this checkout, so no ruling can be linked: name it with --run",
                    )?;
                    Some(coordinator::ruling_locator(
                        run_context(&records)?,
                        &id,
                        &at,
                    )?)
                }
                None => None,
            };
            let dir = directory(&repo)?;
            let (before, after) = (
                reference_of(&before, "before")?,
                reference_of(&after, "after")?,
            );
            for side in [&before, &after] {
                if view.tree(&side.commit).is_err() {
                    return Err(format!(
                        "commit {} is not in this repository; name the commit where the code can be read",
                        side.commit
                    )
                    .into());
                }
            }
            let entry = Entry::new(
                &standard,
                Entry {
                    id: String::new(),
                    principle,
                    before,
                    after,
                    verdict: match verdict {
                        VerdictArg::Accepted => Verdict::Accepted,
                        VerdictArg::Rejected => Verdict::Rejected,
                    },
                    reason,
                    applies: Applicability {
                        globs: applies,
                        kinds,
                    },
                    source: match source {
                        SourceArg::JudoOutcome => Source::JudoOutcome,
                        SourceArg::Ruling => Source::Ruling,
                        SourceArg::OperatorCorrection => Source::OperatorCorrection,
                    },
                    words,
                    standard_version: standard.version,
                },
            )?;
            let mut all = corpus(&dir)?;
            let id = entry.id.clone();
            let added = all.add(entry);
            if added {
                save_corpus(&dir, &all)?;
            }
            emit(&serde_json::json!({
                "schema_version": 1,
                "id": id,
                "recorded": added,
                "entries": all.entries.len(),
            }))
        }
        TasteAction::Calibrate {
            judge,
            repo,
            verdicts,
            store,
            run,
        } => {
            let repo = repo.canonicalize()?;
            let policy = policy_of(&bound_run(store, run, &repo));
            let view = git::GitRepositories.open(&repo)?;
            let dir = directory(&repo)?;
            let all = corpus(&dir)?;
            let Some(verdicts) = verdicts else {
                return emit(&Calibrate::Packets(packets(
                    view.as_ref(),
                    &standard,
                    &all,
                    &judge,
                    &policy,
                )));
            };
            let input = if verdicts == "-" {
                read_input()?
            } else {
                pathfs::read(&verdicts)?
            };
            haydn_core::strict_json::validate(&input)?;
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Returned {
                verdicts: Vec<PairVerdict>,
            }
            let returned: Returned = serde_json::from_slice(&input)?;
            for verdict in &returned.verdicts {
                if all.get(&verdict.entry).is_none() {
                    return Err(format!(
                        "`{}` is no entry of this project's corpus",
                        verdict.entry
                    )
                    .into());
                }
            }
            let refs: Vec<&Entry> = all.entries.iter().collect();
            let scored = taste::score(&refs, &returned.verdicts);
            let mut stored = calibrations(&dir)?;
            stored.record(Calibration {
                judge: judge.clone(),
                entries: scored.entries,
                agreed: scored.agreed,
                agreement: scored.agreement,
                standard_version: standard.version,
            });
            write_text(&dir.join("calibration.toml"), &stored.render()?)?;
            let standing = taste::standing(
                &judge,
                stored.get(&judge),
                policy.calibration_agreement,
                policy.calibration_min_entries,
            );
            emit(&Calibrate::Scored(CalibrationResult {
                schema_version: 1,
                scored,
                standing,
            }))
        }
        TasteAction::Judge { action } => match action {
            JudgeAction::Prepare {
                store,
                run,
                experiment,
            } => {
                let records = run_store(store)?;
                let context = run_context(&records)?;
                let run = coordinator::latest_run(context, &here, run)?;
                let all = corpus(&directory(&here)?)?;
                emit(&coordinator::judo_packet(
                    context,
                    &run,
                    &experiment,
                    &standard,
                    &all,
                )?)
            }
            JudgeAction::Record {
                store,
                run,
                experiment,
            } => {
                let records = run_store(store)?;
                let context = run_context(&records)?;
                let run = coordinator::current_run(context, &here, run)?;
                let input = read_input()?;
                haydn_core::strict_json::validate(&input)?;
                let returned: coordinator::PairwiseReturn = serde_json::from_slice(&input)?;
                principle_error(&standard, &returned.principle)?;
                let policy = coordinator::design_policy(context, &run)?;
                let stored = calibrations(&directory(&here)?)?;
                let standing = taste::standing(
                    &returned.model,
                    stored.get(&returned.model),
                    policy.calibration_agreement,
                    policy.calibration_min_entries,
                );
                emit(&coordinator::judge_pairwise(
                    context, &run, experiment, returned, standing,
                )?)
            }
        },
        TasteAction::Promote => {
            // The operator's memory: shapes with no path and no identifier.
            let promoted = taste::promotions(&corpora()?, 2);
            write_text(&promoted_file()?, &taste::render_promoted(&promoted)?)?;
            emit(&promoted)
        }
    }
}

/// Every corpus pair in both orders, without its verdict or reason.
fn packets(
    view: &dyn RepositoryView,
    standard: &Standard,
    corpus: &Corpus,
    judge: &str,
    policy: &Policy,
) -> CalibrationPackets {
    let mut packets = Vec::new();
    let mut unavailable = Vec::new();
    for entry in &corpus.entries {
        let before = window(view, &entry.before);
        let after = window(view, &entry.after);
        if before.text.is_none() || after.text.is_none() {
            unavailable.push(entry.id.clone());
            continue;
        }
        let question = standard
            .principle(&entry.principle)
            .map(|principle| principle.question.clone())
            .unwrap_or_default();
        for (order, first, second) in [(Order::Ab, &before, &after), (Order::Ba, &after, &before)] {
            packets.push(PairPacket {
                entry: entry.id.clone(),
                order,
                principle: entry.principle.clone(),
                question: question.clone(),
                first: first.clone(),
                second: second.clone(),
            });
        }
    }
    CalibrationPackets {
        schema_version: 1,
        judge: judge.to_owned(),
        standard_version: standard.version,
        entries: corpus.entries.len(),
        minimum_entries: policy.calibration_min_entries,
        instructions: "For each packet say which formulation a maintainer of this codebase would rather own, under the principle's question: `first`, `second` or `tie`. Return {\"verdicts\":[{\"entry\":\"ID\",\"order\":\"AB\",\"preferred\":\"first\"}]} with one verdict per packet, to `haydn taste calibrate --judge MODEL --verdicts -`. The orders show each pair both ways; do not try to tell which is which.".to_owned(),
        packets,
        unavailable,
    }
}

// -------------------------------------------------------------- the arena

/// After `arena decide`: a judo arena's outcome becomes a corpus entry.
/// Returns the entry id, or `None` when the arena is not a judo arena.
pub(crate) fn record_judo_outcome(
    context: RunContext<'_>,
    run: &str,
    experiment: &str,
    here: &Path,
) -> Result<Option<String>> {
    let Some(facts) = coordinator::judo_outcome(context, run, experiment)? else {
        return Ok(None);
    };
    let Some((path, line)) = facts.paths.first().cloned() else {
        return Ok(None);
    };
    let standard = Standard::seeded()?;
    let dir = directory(here)?;
    let changed: Vec<String> = facts.paths.iter().map(|(path, _)| path.clone()).collect();
    let entry = Entry::new(
        &standard,
        Entry {
            id: String::new(),
            principle: facts.principle,
            before: Reference {
                commit: facts.current_commit,
                path: path.clone(),
                line,
                excerpt: None,
            },
            after: Reference {
                commit: facts.alt_commit,
                path,
                line,
                excerpt: None,
            },
            verdict: if facts.adopted {
                Verdict::Accepted
            } else {
                Verdict::Rejected
            },
            reason: facts.reason,
            applies: Applicability {
                globs: taste::globs_for(&changed),
                kinds: facts.work_kind.into_iter().collect(),
            },
            source: Source::JudoOutcome,
            words: None,
            standard_version: standard.version,
        },
    )?;
    let id = entry.id.clone();
    let mut all = corpus(&dir)?;
    if all.add(entry) {
        save_corpus(&dir, &all)?;
    }
    Ok(Some(id))
}
