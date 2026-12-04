//! The one output layer at the CLI boundary (ADR 0081). Every command
//! prints through [`emit`] or [`text`]; this decides whether it prints its
//! concise result or the whole document, and keeps the whole document as an
//! artifact when it is larger than the budget.
//!
//! What a summary holds is declared per command in
//! `haydn_core::concise::SPECS`, not here. A command not listed there
//! prints as it always did.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use clap::ArgMatches;
use haydn_adapters_git as git;
use haydn_adapters_sqlite::{SqliteRunStore, default_path};
use haydn_adapters_system::artifacts::FsArtifactStore;
use haydn_core::Result;
use haydn_core::artifacts::{self, ArtifactRecord, ArtifactReference, OUTPUT_RUN, Role};
use haydn_core::concise::{self, OutputPolicy};
use haydn_core::coordinator::ports::{ArtifactStore, RunStore};
use haydn_core::reports::Bars;
use haydn_core::repository::{self, RepositoryProvider as _};
use serde::Serialize;
use serde_json::Value;

/// What the layer needs to know about this invocation.
struct Invocation {
    /// The command path, such as `status` or `artifact show`.
    command: String,
    /// `--full`: print the whole document.
    full: bool,
    /// The run store the command names, for keeping the whole document.
    store: Option<PathBuf>,
}

static INVOCATION: OnceLock<Invocation> = OnceLock::new();

/// Read the command path and `--store` from the parsed arguments.
pub fn configure(matches: &ArgMatches, full: bool) {
    let mut path = Vec::new();
    let mut leaf = matches;
    while let Some((name, sub)) = leaf.subcommand() {
        path.push(name.to_owned());
        leaf = sub;
    }
    let store = leaf.try_get_one::<PathBuf>("store").ok().flatten().cloned();
    let _ = INVOCATION.set(Invocation {
        command: path.join(" "),
        full,
        store,
    });
}

/// Whether this invocation prints the concise result.
fn concise_for() -> Option<&'static Invocation> {
    INVOCATION
        .get()
        .filter(|invocation| !invocation.full)
        .filter(|invocation| {
            concise::spec(&invocation.command).is_some()
                || concise::TEXT.contains(&invocation.command.as_str())
        })
}

/// Whether the invocation named the global `--full`.
pub fn full() -> bool {
    INVOCATION.get().is_some_and(|invocation| invocation.full)
}

/// Whether this invocation prints a concise result, so that a caller can
/// skip work only a summary uses.
pub fn summarizing() -> bool {
    concise_for().is_some()
}

/// What the committed policy says about output: the budget and the tail,
/// and the bars a metrics report is held to. Read once from the checkout's
/// `HEAD`; any failure leaves the defaults.
pub struct Policy {
    pub output: OutputPolicy,
    pub bars: Bars,
}

pub fn policy() -> &'static Policy {
    static POLICY: OnceLock<Policy> = OnceLock::new();
    POLICY.get_or_init(|| {
        let read = || -> Option<Policy> {
            let view = git::GitRepositories
                .open(&std::env::current_dir().ok()?)
                .ok()?;
            let tree = view.tree("HEAD").ok()?;
            let found = repository::policy_on_tree(view.as_ref(), &tree, &[], &[]).ok()?;
            Some(Policy {
                output: found.output,
                bars: found.report_bars,
            })
        };
        read().unwrap_or(Policy {
            output: OutputPolicy::default(),
            bars: Bars::default(),
        })
    })
}

/// Print one command output as a line of JSON: its summary unless `--full`.
pub fn emit(output: &impl Serialize) -> Result<()> {
    emit_with(output, None)
}

/// [`emit`] with fields the summary adds that the whole document does not
/// have, such as the tail of a verifier's output.
pub fn emit_with(output: &impl Serialize, extra: Option<Value>) -> Result<()> {
    let mut bytes = serde_json::to_vec(output)?;
    if let Some(invocation) = concise_for()
        && let Some(spec) = concise::spec(&invocation.command)
        && let Some(summary) = summarize(spec, &bytes, extra, invocation)
    {
        bytes = serde_json::to_vec(&summary)?;
    }
    let bytes = served(bytes)?;
    let mut stdout = io::stdout().lock();
    stdout.write_all(&bytes)?;
    writeln!(stdout)?;
    Ok(())
}

/// What Haydn prints never holds a secret (ADR 0101): a JSON output with
/// one is read back, redacted in every string and written again.
fn served(bytes: Vec<u8>) -> Result<Vec<u8>> {
    let text = String::from_utf8_lossy(&bytes);
    if haydn_core::redact::secrets(&text).is_empty() && !text.contains("PRIVATE KEY") {
        return Ok(bytes);
    }
    let mut value: Value = serde_json::from_slice(&bytes)?;
    haydn_core::redact::scrub_value(&mut value);
    Ok(serde_json::to_vec(&value)?)
}

fn summarize(
    spec: &concise::Spec,
    bytes: &[u8],
    extra: Option<Value>,
    invocation: &Invocation,
) -> Option<Value> {
    let full: Value = serde_json::from_slice(bytes).ok()?;
    let mut summary = concise::summarize(spec, &full)?;
    if let (Some(Value::Object(extra)), Some(object)) = (extra, summary.as_object_mut()) {
        for (name, value) in extra {
            object.insert(name, value);
        }
    }
    if bytes.len() > policy().output.budget_bytes as usize {
        let digest = retain(invocation.store.as_deref(), bytes, "application/json");
        concise::attach_detail(&mut summary, digest.as_deref(), bytes.len());
    }
    Some(summary)
}

/// Print a text result: its concise form unless `--full`.
pub fn text(text: &str) -> Result<()> {
    let mut stdout = io::stdout().lock();
    let shown = concise_for()
        .filter(|invocation| concise::TEXT.contains(&invocation.command.as_str()))
        .and_then(|invocation| {
            let mut short = concise::summarize_text(text)?;
            if text.len() > policy().output.budget_bytes as usize {
                let digest = retain(
                    invocation.store.as_deref(),
                    text.as_bytes(),
                    "text/markdown",
                );
                match digest {
                    Some(digest) => short.push_str(&format!(
                        "detail: artifact {digest} ({} bytes)\n",
                        text.len()
                    )),
                    None => short.push_str(&format!("detail: {} bytes\n", text.len())),
                }
            }
            Some(short)
        });
    stdout.write_all(shown.as_deref().unwrap_or(text).as_bytes())?;
    Ok(())
}

/// Keep `bytes` in the run store's artifacts and return their digest, or
/// `None` when there is no store to keep them in. Keeping is a courtesy to
/// the reader: a failure never fails the command.
fn retain(store: Option<&Path>, bytes: &[u8], media_type: &str) -> Option<String> {
    if bytes.len() > artifacts::LIMIT {
        return None;
    }
    let records = SqliteRunStore::new(match store {
        Some(path) => path.to_path_buf(),
        None => default_path().ok()?,
    });
    if !records.exists() {
        return None;
    }
    let files = FsArtifactStore::beside(records.path()).ok()?;
    let digest = artifacts::digest(bytes);
    files.put(&digest, bytes).ok()?;
    let tx = records.begin().ok()?;
    tx.save_artifact(
        &ArtifactRecord {
            digest: digest.clone(),
            size: bytes.len() as u64,
            media_type: media_type.to_owned(),
            producer: "haydn".to_owned(),
            published_ms: crate::clock().ok()?.now_ms(),
        },
        &ArtifactReference {
            run_id: OUTPUT_RUN.to_owned(),
            role: Role::Output,
            attempt_id: None,
            preview_id: None,
            digest: digest.clone(),
        },
    )
    .ok()?;
    tx.commit().ok()?;
    Some(digest)
}
