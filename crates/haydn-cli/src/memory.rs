//! Memory at the edges (ADR 0096): the files the served log, the bindings
//! and the once-per-session markers live in, the join of what was served
//! with what git recorded after, and the hook's moment-of-relevance
//! injection. Everything here lives in Haydn's state directory, never in a
//! repository, and nothing here may break the agent.

use std::io::Write;
use std::path::{Path, PathBuf};

use haydn_adapters_git as git;
pub use haydn_adapters_git::memory::{directory, notes_text, outcomes, policy, read};
use haydn_core::Result;
use haydn_core::memory::{self, Binding, Served};
use haydn_core::notes;
use haydn_core::repository::RepositoryView;

fn write(file: &Path, text: &str) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let parent = file.parent().ok_or("memory file has no directory")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let temporary = file.with_extension(format!("tmp{}", std::process::id()));
    std::fs::File::create(&temporary)?.write_all(text.as_bytes())?;
    std::fs::rename(&temporary, file)?;
    Ok(())
}

/// The facts a served event carries.
pub struct Moment<'a> {
    pub surface: &'a str,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub task: Option<String>,
    pub now_ms: u64,
}

/// Append a served event for each note to the log, once each.
pub fn serve(view: &git::Repository, ids: &[String], moment: &Moment<'_>) -> Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    let file = directory(view)?.join("served.jsonl");
    let mut text = read(&file);
    for id in ids {
        text = memory::append_log(
            &text,
            &Served {
                note: id.clone(),
                at: haydn_core::coordinator::timestamp(moment.now_ms),
                surface: moment.surface.to_owned(),
                branch: moment.branch.clone(),
                head: moment.head.clone(),
                task_sha256: moment.task.clone(),
            },
            memory::LOG_LIMIT,
        );
    }
    write(&file, &text)
}

/// Bind a run to an outside reference once: the id comes from
/// `source:run:kind:ref`, so a hook that fires twice records one binding.
pub fn bind(view: &git::Repository, binding: &Binding) -> Result<bool> {
    let file = directory(view)?.join("bindings.jsonl");
    let before = read(&file);
    let after = memory::append_binding(&before, binding);
    if after == before {
        return Ok(false);
    }
    write(&file, &after)?;
    Ok(true)
}

/// Whether `key` was already shown in `session`; marks it when not.
fn first_time(view: &git::Repository, session: &str, key: &str) -> Result<bool> {
    let name = memory::task_digest(session);
    let file = directory(view)?.join("shown").join(&name[..24]);
    let seen = read(&file);
    if seen.lines().any(|line| line == key) {
        return Ok(false);
    }
    write(&file, &format!("{seen}{key}\n"))?;
    Ok(true)
}

fn session_key(session: Option<&str>) -> String {
    match session {
        Some(session) if !session.is_empty() => session.to_owned(),
        _ => format!("parent-{}", std::os::unix::process::parent_id()),
    }
}

fn branch_and_head(view: &git::Repository) -> (Option<String>, Option<String>) {
    let branch = view
        .checkout()
        .ok()
        .flatten()
        .and_then(|checkout| checkout.branch);
    (branch, view.head().ok().flatten())
}

/// What an edit of `files` (absolute paths) is told: the notes, gotchas and
/// dead ends about each file, once per file per session. `None` is silence.
pub fn before_edit(
    view: &git::Repository,
    files: &[PathBuf],
    session: Option<&str>,
    task: Option<String>,
    now_ms: u64,
) -> Result<Option<String>> {
    let policy = policy();
    let text = notes_text(view)?;
    let judged = notes::judged(view, notes::CHECKOUT, text.as_deref(), now_ms, &policy)?;
    let session = session_key(session);
    let mut parts = Vec::new();
    let mut served = Vec::new();
    for file in files {
        let Ok(relative) = file.strip_prefix(view.root()) else {
            continue;
        };
        let relative = relative.to_string_lossy().into_owned();
        let selected = notes::for_file(&judged, &relative, policy.notes_per_file);
        if selected.shown.is_empty() || !first_time(view, &session, &format!("file:{relative}"))? {
            continue;
        }
        served.extend(selected.shown.iter().map(|note| note.id().to_owned()));
        parts.push(notes::injection(
            &selected,
            &format!("Notes about {relative} (a dated observation; check it against the code):"),
            &format!("haydn notes --path {relative}"),
        ));
    }
    if parts.is_empty() {
        return Ok(None);
    }
    let (branch, head) = branch_and_head(view);
    serve(
        view,
        &served,
        &Moment {
            surface: "edit",
            branch,
            head,
            task,
            now_ms,
        },
    )?;
    Ok(Some(parts.join("\n")))
}

/// What a failed `check VERIFIER` is told: the gotchas recorded for that
/// verifier, once per verifier per session.
pub fn after_failed_check(
    view: &git::Repository,
    command: &str,
    response: &str,
    session: Option<&str>,
    task: Option<String>,
    now_ms: u64,
) -> Result<Option<String>> {
    let Some(verifier) = failed_verifier(command, response) else {
        return Ok(None);
    };
    let policy = policy();
    let text = notes_text(view)?;
    let judged = notes::judged(view, notes::CHECKOUT, text.as_deref(), now_ms, &policy)?;
    let selected = notes::for_check(&judged, &verifier, policy.notes_per_file);
    if selected.shown.is_empty()
        || !first_time(view, &session_key(session), &format!("check:{verifier}"))?
    {
        return Ok(None);
    }
    let text = notes::injection(
        &selected,
        &format!(
            "`{verifier}` failed. Notes recorded for it (a dated observation; check it against the code):"
        ),
        &format!("haydn notes --query {verifier}"),
    );
    let (branch, head) = branch_and_head(view);
    let ids: Vec<String> = selected
        .shown
        .iter()
        .map(|note| note.id().to_owned())
        .collect();
    serve(
        view,
        &ids,
        &Moment {
            surface: "check",
            branch,
            head,
            task,
            now_ms,
        },
    )?;
    Ok(Some(text))
}

/// The verifier a shell command checked, when its output says it failed.
fn failed_verifier(command: &str, response: &str) -> Option<String> {
    let mut words = command.split_whitespace();
    words.find(|word| *word == "check" || word.ends_with("/haydn check"))?;
    let verifier = words
        .find(|word| !word.starts_with('-') && *word != "." && !word.contains('/'))?
        .trim_matches(['"', '\'']);
    let compact: String = response.chars().filter(|c| !c.is_whitespace()).collect();
    ["command_failed", "deadline_exceeded"]
        .iter()
        .any(|outcome| compact.contains(&format!("\"outcome\":\"{outcome}\"")))
        .then(|| verifier.to_owned())
}

#[cfg(test)]
mod tests {
    use super::failed_verifier;

    #[test]
    fn only_a_failed_check_names_its_verifier() {
        let failed = r#"{"outcome": "command_failed"}"#;
        assert_eq!(
            failed_verifier("scripts/haydn check unit", failed).as_deref(),
            Some("unit")
        );
        assert_eq!(
            failed_verifier("haydn check --repo . lint", failed).as_deref(),
            Some("lint")
        );
        assert_eq!(
            failed_verifier("haydn check unit", r#"{"outcome":"command_succeeded"}"#),
            None
        );
        assert_eq!(failed_verifier("cargo test", failed), None);
    }
}
