//! Whether a host's hooks fire (ADR 0105). Every hook invocation files one
//! observation per session and checkout; a command that sees an open run in
//! the checkout and no hook since the run opened says the run is held by
//! commands alone.

use std::path::Path;

use super::ports::{Clock, RunStore, SessionRecord};
use super::*;
use crate::detect::{Event, Observation};
use crate::enforcement::{Enforcement, Sightings, judge};

/// The root of the checkout `cwd` is in, as hooks name it.
fn checkout_root(repositories: &dyn RepositoryProvider, cwd: &Path) -> Option<PathBuf> {
    repositories
        .locate(cwd)
        .map(|located| located.root)
        .or_else(|| {
            repositories
                .open(cwd)
                .ok()
                .map(|view| view.root().to_path_buf())
        })
}

/// A run was opened: the time hooks are expected after.
pub(super) fn file_opened(tx: &dyn Transaction, run: &Run, root: &Path, now: u64) -> Result<()> {
    tx.save_session_event(&SessionRecord {
        key: format!("run-opened:{}", run.id),
        session: String::new(),
        run_id: Some(run.id.clone()),
        event: Event {
            observation: Observation::RunOpened,
            repo: Some(root.to_string_lossy().into_owned()),
            tree: None,
            at_ms: now,
        },
    })?;
    Ok(())
}

/// A host hook ran in `cwd`'s checkout: the latest one per session replaces
/// the one before. A store that does not exist yet has no run to judge.
pub(super) fn file_seen(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    cwd: &Path,
    session: Option<&str>,
    event: &str,
) -> Result<()> {
    if !store.exists() {
        return Ok(());
    }
    let Some(root) = checkout_root(repositories, cwd) else {
        return Ok(());
    };
    let tx = store.begin()?;
    tx.replace_session_event(&SessionRecord {
        key: format!("hook:{}", session.unwrap_or("-")),
        session: String::new(),
        run_id: None,
        event: Event {
            observation: Observation::HookSeen {
                event: event.to_owned(),
            },
            repo: Some(root.to_string_lossy().into_owned()),
            tree: None,
            at_ms: clock.now_ms(),
        },
    })?;
    tx.commit()
}

/// Whether hooks are firing for `run`, from what hooks and the run filed.
/// `skew_ms` is when a hook binary older than the store last failed to read
/// it, which the hook itself cannot file in a store it cannot open.
pub fn enforcement(
    context: RunContext<'_>,
    run_id: &str,
    skew_ms: Option<u64>,
) -> Result<Option<Enforcement>> {
    let records = context.store.read()?;
    let Some(run) = load_run(records.as_ref(), run_id)? else {
        return Ok(None);
    };
    let run = &run;
    if unmet::delivered(run) || !run.hooks.enabled {
        return Ok(None);
    }
    let root = run
        .checkout
        .as_ref()
        .map_or_else(|| run.repository.clone(), |checkout| checkout.path.clone());
    let repo = checkout_root(context.repositories, &root)
        .unwrap_or(root)
        .to_string_lossy()
        .into_owned();
    let mut seen = Sightings {
        skew_ms,
        ..Sightings::default()
    };
    for record in records.session_events(None, Some(&run.id), Some(&repo))? {
        match record.event.observation {
            Observation::HookSeen { .. } if record.event.repo.as_deref() == Some(repo.as_str()) => {
                seen.hook_seen_ms = seen.hook_seen_ms.max(Some(record.event.at_ms));
            }
            Observation::RunOpened if record.run_id.as_deref() == Some(run.id.as_str()) => {
                seen.run_opened_ms = Some(record.event.at_ms);
            }
            _ => {}
        }
    }
    Ok(judge(seen))
}
