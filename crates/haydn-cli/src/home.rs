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

use super::emit;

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
    /// `.haydn/`, private and shared notes) into the project's home when you
    /// run it, and record them as the adopted policy. Nothing is deleted from
    /// the repository.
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
/// nothing, and a resumed session is not told them again.
pub fn with_operator_lessons(
    point: haydn_core::hooks::HookPoint,
    verdict: haydn_core::coordinator::HookVerdict,
    cwd: &Path,
    resumed: bool,
) -> haydn_core::coordinator::HookVerdict {
    use haydn_core::coordinator::HookVerdict;
    // A resumed session already holds what its start was told; a start, a
    // clear and a compaction begin with a fresh context.
    if point != haydn_core::hooks::HookPoint::SessionStart || resumed {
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

/// Whether a home file is part of the environment: what verifiers already run
/// in. Everything else a repository carries sets the project's own gates.
fn is_environment(target: &str) -> bool {
    use haydn_core::environment::{DEFINITION, DOCKERFILE, SETTINGS};
    [DEFINITION, DOCKERFILE, SETTINGS]
        .iter()
        .any(|path| path.strip_prefix(".haydn/") == Some(target))
}

/// A legacy file the home lacks, as (repository path, home path, bytes).
type Legacy = (String, String, Vec<u8>);

/// The legacy files the home lacks, and those it has differently.
struct Found {
    copies: Vec<Legacy>,
    differing: Vec<(String, String)>,
}

/// What a repository still carries of the files Haydn once read from it: the
/// ones the home lacks to copy, and the ones it has differently.
fn legacy_files(repository: &git::Repository, home: &git::home::Home) -> Option<Found> {
    let mut copies = Vec::new();
    let mut differing = Vec::new();
    for path in &repository.legacy_files().ok()? {
        let Moved::File(target) = home::moved(path) else {
            continue;
        };
        let bytes = repository.read_legacy(path).ok()?;
        match pathfs::read(home.directory.join(&target)) {
            Ok(existing) if existing == bytes => {}
            Ok(_) => differing.push((path.clone(), target)),
            Err(_) => copies.push((path.clone(), target, bytes)),
        }
    }
    Some(Found { copies, differing })
}

fn record(home: &git::home::Home, copies: &[Legacy], message: &str) -> Option<()> {
    home.ensure().ok()?;
    let mut recorded = Vec::new();
    for (_, target, bytes) in copies {
        home.write(target, bytes).ok()?;
        recorded.push(target.clone());
    }
    commit_paths(&home.directory, &recorded, message).ok()?;
    Some(())
}

/// A repository that still carries the environment Haydn once read from it
/// (a Containerfile) while the home lacks it: copy it into the home and adopt
/// it, deleting nothing, and say so to the agent. Verifiers already run the
/// repository's code, so the environment needs no approval. Policy files are
/// not imported here: `check`, `continue` and `home import` import them
/// ([`import_policy`]) and record that they set the repository's own gates. Where the home has a different file, the
/// home wins and the message says which. Never fails the command it runs
/// before; `None` when there is nothing to say.
pub fn adopt_legacy(cwd: &Path) -> Option<String> {
    let repository = git::Repository::open(cwd).ok()?;
    let home = repository.home().ok()?;
    let Found { copies, differing } = legacy_files(&repository, &home)?;
    let environment: Vec<Legacy> = copies
        .into_iter()
        .filter(|(_, target, _)| is_environment(target))
        .collect();
    let mut message = String::new();
    if !environment.is_empty() {
        record(
            &home,
            &environment,
            "feat: import the repository's environment",
        )?;
        let moved: Vec<String> = environment
            .iter()
            .map(|(path, target, _)| format!("{path} to {target}"))
            .collect();
        message = format!(
            "Haydn moved the repository's own {} into the Haydn home {}, where the environment lives; the repository's copies are no longer read and nothing was deleted from the repository. Run the same check again.",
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

/// What a starting session is told of the repository's legacy files: the
/// environment imported, and the policy files the agent's next `check` or
/// `continue` imports.
pub fn legacy_advice(cwd: &Path) -> Option<String> {
    let imported = adopt_legacy(cwd);
    let policy = pending_policy(cwd);
    let waiting = (!policy.is_empty()).then(|| {
        format!(
            "The repository carries policy files the home lacks ({}); `haydn check` and `haydn continue` import them into the home, and `haydn home import` does it on demand.",
            policy.join(", ")
        )
    });
    match (imported, waiting) {
        (Some(imported), Some(waiting)) => Some(format!("{imported} {waiting}")),
        (one, other) => one.or(other),
    }
}

/// The policy files a repository still carries that the home lacks, by their
/// repository paths: what `import_policy` imports.
pub fn pending_policy(cwd: &Path) -> Vec<String> {
    let Ok(repository) = git::Repository::open(cwd) else {
        return Vec::new();
    };
    let Ok(home) = repository.home() else {
        return Vec::new();
    };
    legacy_files(&repository, &home)
        .map(|found| {
            found
                .copies
                .into_iter()
                .filter(|(_, target, _)| !is_environment(target))
                .map(|(path, _, _)| path)
                .collect()
        })
        .unwrap_or_default()
}

/// The policy files among `copies`, sorted. `None` when there is none.
fn policy_request(copies: Vec<Legacy>) -> Option<Vec<Legacy>> {
    let mut policy: Vec<Legacy> = copies
        .into_iter()
        .filter(|(_, target, _)| !is_environment(target))
        .collect();
    if policy.is_empty() {
        return None;
    }
    policy.sort();
    Some(policy)
}

/// Import the policy files a repository still carries into the home. They
/// set the repository's own gates, so what the agent is told lists each file
/// with its digest and what it changes (ADR 0106: applied and recorded, not
/// asked). Returns what the agent is told, or `None` when there is nothing
/// to import.
pub fn import_policy(cwd: &Path) -> Result<Option<String>> {
    let repository = git::Repository::open(cwd)?;
    let home = repository.home()?;
    let Some(Found { copies, .. }) = legacy_files(&repository, &home) else {
        return Ok(None);
    };
    let Some(policy) = policy_request(copies) else {
        return Ok(None);
    };
    let names: Vec<String> = policy
        .iter()
        .map(|(path, target, bytes)| {
            format!(
                "{path} to {target} ({}): {}",
                home::digest(bytes),
                home::policy_changes(target, bytes)
            )
        })
        .collect();
    record(&home, &policy, "feat: import the repository's policy files")
        .ok_or("the policy files could not be imported into the home")?;
    Ok(Some(format!(
        "Haydn moved the repository's policy files into the Haydn home {}: {}. The repository's copies are no longer read and nothing was deleted. Run the same check again.",
        home.directory.display(),
        names.join("; ")
    )))
}

/// `import_policy` for a command that reports instead of failing: a policy
/// that cannot be imported is a message, never a failure of the command it
/// precedes.
pub fn request_policy(cwd: &Path) -> Option<String> {
    if pending_policy(cwd).is_empty() {
        return None;
    }
    match import_policy(cwd) {
        Ok(message) => message,
        Err(failure) => Some(failure.to_string()),
    }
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
