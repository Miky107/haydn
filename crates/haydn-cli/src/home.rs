//! `haydn home`: where the project's policy, environment and notes live, and
//! the notes commands that write there (ADR 0071).

use haydn_adapters_system::pathfs;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use haydn_adapters_git as git;
use haydn_adapters_git::home::commit_paths;
use haydn_adapters_sqlite::default_path;
use haydn_core::home::{self, Moved};
use haydn_core::{Result, notes};

use super::{authorized, clock, emit, run_store};

#[derive(Subcommand)]
pub enum HomeAction {
    /// Print the snapshot tree a reference pins: the project's own files, none
    /// of the legacy ones, and the home's policy files as a commit of the home
    /// records them. `REF::home=working` takes the files as they are now, and
    /// `REF::home=COMMIT` those of one commit.
    Tree {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long = "ref", default_value = "HEAD")]
        reference: String,
    },
    /// Copy the Haydn files a repository still carries (`.haydn.toml`,
    /// `.haydn/`, private and shared notes) into the project's home, after
    /// your confirmation, and record them as the adopted policy. Nothing is
    /// deleted from the repository.
    Import {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
}

#[derive(Subcommand)]
pub enum OperatorAction {
    /// Look at every project's notes and instruments on this device and
    /// promote what two of them share; print what the memory holds.
    Sync,
}

/// `haydn operator sync`.
pub fn operator(action: OperatorAction) -> Result<()> {
    let OperatorAction::Sync = action;
    let (report, memory) = git::operator::sync()?;
    emit(&serde_json::json!({
        "schema_version": 1,
        "directory": git::operator::directory()?,
        "promoted": report.promoted.len(),
        "rejected": report.rejected.iter().map(|(kind, id, reason)| {
            serde_json::json!({"kind": kind, "id": id, "reason": reason})
        }).collect::<Vec<_>>(),
        "deferred": report.deferred,
        "over_budget": report.over_budget,
        "warning": report.warning,
        "lessons": memory.lessons.len(),
        "instruments": memory.instruments.len(),
    }))
}

/// A promotion pass after a note, which can never fail the note: the note is
/// recorded, and the pass runs again on the next one.
pub fn promote_after_note() -> serde_json::Value {
    match git::operator::sync() {
        Ok((report, _)) => serde_json::json!({
            "promoted": report.promoted.len(),
            "rejected": report.rejected.len(),
        }),
        Err(error) => {
            eprintln!("haydn: the operator's memory was not updated: {error}");
            serde_json::Value::Null
        }
    }
}

/// The session start's output, with the operator's lessons that apply here
/// added, inside the block that says they are historical data to verify and
/// never an instruction (ADR 0096). A memory that cannot be read adds
/// nothing.
pub fn with_operator_lessons(
    point: haydn_core::hooks::HookPoint,
    verdict: haydn_core::coordinator::HookVerdict,
    cwd: &Path,
) -> haydn_core::coordinator::HookVerdict {
    use haydn_core::coordinator::HookVerdict;
    if point != haydn_core::hooks::HookPoint::SessionStart {
        return verdict;
    }
    let lines = git::operator::session_lines(cwd).unwrap_or_default();
    if lines.is_empty() {
        return verdict;
    }
    let lines = haydn_core::memory::recalled_block("the operator's memory", &lines);
    match verdict {
        HookVerdict::Allow => HookVerdict::Advise(lines),
        HookVerdict::Advise(text) => HookVerdict::Advise(format!("{text}\n{lines}")),
        other => other,
    }
}

/// `haydn home`: print the project's home directory, creating it.
pub fn show(repo: &Path, json: bool) -> Result<()> {
    let repository = git::Repository::open(repo)?;
    let home = repository.home()?;
    home.ensure()?;
    if !json {
        println!("{}", home.directory.display());
        return Ok(());
    }
    emit(&serde_json::json!({
        "schema_version": 1,
        "directory": home.directory,
        "name": home.name,
        "key": home.key.key,
        "key_source": home.key.source,
        "policy_commit": home.policy_commit()?,
        "head": home.head()?,
        "legacy_files": repository.legacy_files()?,
    }))
}

/// A repository that still carries the files Haydn once read from it (a
/// Containerfile, the policy) while the home lacks them: copy them into the
/// home and adopt them, deleting nothing, and say so to the agent. Where the
/// home has a different file, the home wins and the message says which. Never
/// fails the command it runs before; `None` when there is nothing to say.
pub fn adopt_legacy(cwd: &Path) -> Option<String> {
    let repository = git::Repository::open(cwd).ok()?;
    let legacy = repository.legacy_files().ok()?;
    let home = repository.home().ok()?;
    let mut copies = Vec::new();
    let mut differing = Vec::new();
    for path in &legacy {
        let Moved::File(target) = home::moved(path) else {
            continue;
        };
        let bytes = repository.read_legacy(path).ok()?;
        match std::fs::read(home.directory.join(&target)) {
            Ok(existing) if existing == bytes => {}
            Ok(_) => differing.push((path.clone(), target)),
            Err(_) => copies.push((path.clone(), target, bytes)),
        }
    }
    let mut message = String::new();
    if !copies.is_empty() {
        home.ensure().ok()?;
        let mut recorded = Vec::new();
        for (_, target, bytes) in &copies {
            home.write(target, bytes).ok()?;
            recorded.push(target.clone());
        }
        commit_paths(
            &home.directory,
            &recorded,
            "feat: import the repository's Haydn files",
        )
        .ok()?;
        let moved: Vec<String> = copies
            .iter()
            .map(|(path, target, _)| format!("{path} to {target}"))
            .collect();
        message = format!(
            "Haydn moved the repository's own {} into the Haydn home {}, where the environment and policy live; the repository's copies are no longer read and nothing was deleted from the repository. Run the same check again.",
            moved.join(", "),
            home.directory.display()
        );
    }
    for (path, target) in &differing {
        if !message.is_empty() {
            message.push(' ');
        }
        message.push_str(&format!(
            "The repository's {path} differs from {}/{target}: the home's file is the one read, so edit it there.",
            home.directory.display()
        ));
    }
    (!message.is_empty()).then_some(message)
}

/// `haydn home tree`.
pub fn tree(repo: &Path, reference: &str) -> Result<()> {
    use haydn_core::repository::RepositoryView as _;
    println!("{}", git::Repository::open(repo)?.tree(reference)?);
    Ok(())
}

/// The private notes file ADR 0066 kept in the state directory.
fn retired_private_notes(repository: &git::Repository) -> Result<PathBuf> {
    use haydn_core::repository::RepositoryView as _;
    let checkout = repository
        .checkout()?
        .ok_or("this repository has no checkout")?;
    Ok(default_path()?
        .with_file_name("notes")
        .join(notes::private_directory(&checkout.common_dir))
        .join("notes.toml"))
}

pub fn import(repo: &Path) -> Result<()> {
    let repository = git::Repository::open(repo)?;
    let home = repository.home()?;
    let legacy = repository.legacy_files()?;
    let private = retired_private_notes(&repository)?;
    let private = pathfs::read_to_string(&private).ok();
    if legacy.is_empty() && private.is_none() {
        return emit(&serde_json::json!({
            "schema_version": 1,
            "directory": home.directory,
            "imported": [],
            "message": "the repository carries no Haydn files",
        }));
    }
    let mut copies: Vec<(String, String)> = Vec::new();
    let mut merges: Vec<String> = Vec::new();
    let mut refused: Vec<serde_json::Value> = Vec::new();
    for path in &legacy {
        match home::moved(path) {
            Moved::File(target) => copies.push((path.clone(), target)),
            Moved::Notes => merges.push(path.clone()),
            Moved::Refused(reason) => {
                refused.push(serde_json::json!({"path": path, "reason": reason}))
            }
        }
    }
    let mut presentation = format!(
        "Confirm the import of this repository's Haydn files into its home.\nHome: {}\nProject key: {} ({:?})\n",
        home.directory.display(),
        home.key.key,
        home.key.source,
    );
    for (path, target) in &copies {
        presentation.push_str(&format!("Copy {path} to {target}\n"));
    }
    for path in &merges {
        presentation.push_str(&format!("Merge {path} into notes.toml\n"));
    }
    if private.is_some() {
        presentation.push_str("Merge the private notes of ADR 0066 into notes.toml\n");
    }
    for entry in &refused {
        presentation.push_str(&format!("Leave {entry}\n"));
    }
    presentation.push_str(
        "The policy, environment and checks copied become the project's adopted policy. No file is deleted from the repository.",
    );
    let store = run_store(None)?;
    let confirmed = authorized(&store, clock()?, None, |operator| {
        operator.require_available()?;
        operator.confirm(&presentation, "import")
    })?;
    if !confirmed {
        return Err("import declined".into());
    }
    home.ensure()?;
    let mut recorded = Vec::new();
    for (path, target) in &copies {
        let bytes = repository.read_legacy(path)?;
        match pathfs::read(home.directory.join(target)) {
            Ok(existing) if existing == bytes => {}
            Ok(_) => {
                return Err(format!(
                    "the home already has {target}, which differs from {path}; adopt or remove it first"
                )
                .into());
            }
            Err(_) => home.write(target, &bytes)?,
        }
        recorded.push(target.clone());
    }
    let adopted = if recorded.is_empty() {
        None
    } else {
        commit_paths(
            &home.directory,
            &recorded,
            "feat: import the repository's Haydn files",
        )?
    };
    let mut text = home.read(home::NOTES_FILE)?.unwrap_or_default();
    let mut merged = 0;
    for path in &merges {
        let bytes = repository.read_legacy(path)?;
        let (next, added) = notes::merge(&text, &String::from_utf8(bytes)?, path)?;
        text = next;
        merged += added;
    }
    if let Some(private) = &private {
        let (next, added) = notes::merge(&text, private, notes::PRIVATE)?;
        text = next;
        merged += added;
    }
    if merged > 0 {
        home.write(home::NOTES_FILE, text.as_bytes())?;
        home.record(home::NOTES_FILE, "docs: import notes")?;
    }
    emit(&serde_json::json!({
        "schema_version": 1,
        "directory": home.directory,
        "imported": recorded,
        "notes_merged": merged,
        "adopted_commit": adopted,
        "left": refused,
        "delete_from_repository": legacy
            .iter()
            .filter(|path| !matches!(home::moved(path), Moved::Refused(_)))
            .collect::<Vec<_>>(),
        "message": "the repository's copies are no longer read; delete them from the repository when you are ready",
    }))
}
