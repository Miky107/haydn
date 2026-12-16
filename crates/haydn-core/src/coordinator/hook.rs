//! `haydn hook`: the decision for one host hook event, read from the
//! active run's records alone. Without a store or an active run for the
//! session's directory, every event is allowed.

use std::path::Path;

use super::observe::{self, Observed, Observer};
use super::ports::RunnerOptions;
use super::shell::{commits_or_pushes, destructive};
use super::status::handoff_advice;
use super::*;
use crate::gates::{GateClass, GateMode};
use crate::transfer::Ownership;

/// Compactions reported closer together than this count once: a host
/// compacts over several seconds, so a second report is the same event
/// reaching the hook twice.
const COMPACTION_DEBOUNCE_MS: u64 = 5_000;

/// A host hook event, reduced to what a decision needs.
pub enum HookEvent {
    /// The agent is about to stop, or a delegated agent is. Haydn never
    /// holds a stop: what is unmet is in `haydn report` and `haydn status`.
    Stop,
    /// Something to record and judge, not to enforce (ADR 0070).
    Observe(Observed),
    /// The user sent a message; the run keeps their last turn (ADR 0079).
    UserTurn(String),
    /// A tool is about to write these absolute paths.
    Edit { paths: Vec<PathBuf> },
    /// A tool is about to run this shell command.
    Shell { command: String },
    /// A session starts or resumes; `compacted` when the host has just
    /// compacted its context.
    /// `brief_cap` is the most whole entries the brief holds.
    SessionStart { compacted: bool, brief_cap: usize },
}

impl HookEvent {
    /// The word the observation of this event is filed under.
    fn name(&self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Observe(_) => "tool",
            Self::UserTurn(_) => "prompt",
            Self::Edit { .. } | Self::Shell { .. } => "pre-tool",
            Self::SessionStart { .. } => "session-start",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum HookVerdict {
    Allow,
    /// Deny the tool call, for this reason.
    Block(String),
    /// Let the event through and tell the agent this.
    Advise(String),
}

/// The decision for `event`: the run's own enforcement first, then, where
/// that allows, the detectors over what the session recorded. What a send
/// with findings tells the agent is added to whatever else the hook says.
/// hook-rule: egress
pub fn hook(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    runner: &dyn RunnerOptions,
    store_path: Option<&Path>,
    cwd: &Path,
    event: &HookEvent,
    observer: &Observer<'_>,
) -> Result<HookVerdict> {
    let mut sent = None;
    let verdict = decide(
        store,
        repositories,
        runner,
        store_path,
        cwd,
        event,
        observer,
        &mut sent,
    )?;
    Ok(match (sent, verdict) {
        (Some(note), HookVerdict::Allow) => HookVerdict::Advise(note),
        (Some(note), HookVerdict::Advise(more)) => HookVerdict::Advise(format!("{note}\n{more}")),
        (_, verdict) => verdict,
    })
}

/// `hook`, with the note a send past scanner findings leaves in `sent`.
#[allow(clippy::too_many_arguments)]
fn decide(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    runner: &dyn RunnerOptions,
    store_path: Option<&Path>,
    cwd: &Path,
    event: &HookEvent,
    observer: &Observer<'_>,
    sent: &mut Option<String>,
) -> Result<HookVerdict> {
    let clock = observer.clock;
    // A hook that ran is how the commands know the host's hooks fire at all
    // (ADR 0105); filing it never changes what the hook decides.
    if let Err(error) = super::enforcement::file_seen(
        store,
        repositories,
        clock,
        cwd,
        observer.session,
        event.name(),
    ) {
        eprintln!("haydn hook: could not record that a hook ran: {error}");
    }
    if let HookEvent::UserTurn(text) = event {
        super::rulings::capture(store, repositories, clock, cwd, text)?;
        return Ok(HookVerdict::Allow);
    }
    // A stop is never held: it is allowed once the hook is known to have run.
    if matches!(event, HookEvent::Stop) {
        return Ok(HookVerdict::Allow);
    }
    // No secret leaves through a path the hook sees; each send is recorded.
    match super::egress::gate(store, repositories, observer, cwd, event)? {
        Some(HookVerdict::Advise(note)) => *sent = Some(note),
        Some(verdict) => return Ok(verdict),
        None => {}
    }
    if let HookEvent::Shell { command } = event
        && store.exists()
    {
        observe::shell_activity(store, repositories, clock, cwd, observer, command)?;
    }
    if let HookEvent::Observe(observed) = event {
        return observe::observe(store, repositories, clock, cwd, observed, observer);
    }
    let verdict = enforce(
        store,
        repositories,
        runner,
        observer,
        store_path,
        cwd,
        event,
    )?;
    match (event, verdict) {
        (
            HookEvent::SessionStart {
                brief_cap,
                compacted,
                ..
            },
            verdict,
        ) => {
            if observer.reads {
                super::agent_text::announce_reads(
                    store,
                    repositories,
                    clock,
                    cwd,
                    observer.session,
                )?;
            }
            // A session start alone makes no store; one that exists keeps the model.
            // A host that reports the user's replies opens the store here; any
            // other leaves a session start alone without one.
            if let (Some(model), Some(session)) = (observer.model, observer.session)
                && store.exists()
            {
                observe::record_model(store, repositories, clock, cwd, session, model)?;
            }
            // What the session was already told is not told again (ADR 0081).
            let verdict = match verdict {
                HookVerdict::Advise(said) => {
                    let fresh = observe::fresh_advice(
                        store,
                        repositories,
                        clock,
                        cwd,
                        observer.session,
                        *compacted,
                        said.lines().map(str::to_owned).collect(),
                    )?;
                    if fresh.is_empty() {
                        HookVerdict::Allow
                    } else {
                        HookVerdict::Advise(fresh.join("\n"))
                    }
                }
                other => other,
            };
            let reminders: Vec<String> = super::hygiene::stale_note(
                store,
                repositories,
                clock,
                store_path,
                cwd,
                observer.session,
                *compacted,
            )?
            .into_iter()
            .collect();
            Ok(match (verdict, reminders.is_empty()) {
                (verdict, true) => verdict,
                (HookVerdict::Advise(said), false) => {
                    let mut all = vec![said];
                    all.extend(reminders);
                    HookVerdict::Advise(brief(&all, *brief_cap))
                }
                (_, false) => HookVerdict::Advise(brief(&reminders, *brief_cap)),
            })
        }
        (_, verdict) => Ok(verdict),
    }
}

/// hook-rule: policy-edit, worktree, scope-edit, undelivered-commit, destructive-command
fn enforce(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    runner: &dyn RunnerOptions,
    observer: &Observer<'_>,
    store_path: Option<&Path>,
    cwd: &Path,
    event: &HookEvent,
) -> Result<HookVerdict> {
    let clock = observer.clock;
    if let HookEvent::SessionStart {
        compacted,
        brief_cap,
    } = event
    {
        return session_start(
            store,
            repositories,
            runner,
            observer,
            store_path,
            cwd,
            (*compacted, *brief_cap),
        );
    }
    if let HookEvent::Edit { paths } = event
        && let Some(path) = paths.iter().find(|path| crate::home::is_policy_path(path))
        && !(store.exists() && active_run(store.read()?.as_ref(), repositories, cwd)?.is_some())
    {
        // A project's policy changes only as a proposal of a run, adopted
        // with `revise-policy` (ADR 0071).
        return Ok(HookVerdict::Block(format!(
            "haydn: {} is a project's policy. An edit to it is a proposal for a run: `haydn start` first, then adopt it with `haydn revise-policy --adopt-home`.",
            path.display()
        )));
    }
    // The guard for commands that destroy work needs no run (ADR 0095).
    let alone = || guard_alone(repositories, cwd, event);
    if !store.exists() {
        return Ok(alone());
    }
    let records = store.read()?;
    let Some(run) = active_run(records.as_ref(), repositories, cwd)? else {
        if let HookEvent::Shell { command } = event
            && let Some(reason) = decision_block(records.as_ref(), repositories, cwd, command)
        {
            return Ok(HookVerdict::Block(reason));
        }
        let sibling = bound_elsewhere(records.as_ref(), repositories, cwd)?;
        return Ok(sibling
            .and_then(|run| worktree_block(repositories, &run, cwd, event))
            .map_or_else(alone, HookVerdict::Block));
    };
    if !run.hooks.enabled {
        return Ok(HookVerdict::Allow);
    }
    // A waiver that ends is judged now, as delivery and the report judge it.
    run.as_of_ms.set(Some(clock.now_ms()));
    if let Some(reason) = worktree_block(repositories, &run, cwd, event) {
        return Ok(HookVerdict::Block(reason));
    }
    let id = &run.id;
    if let HookEvent::Shell { command } = event {
        if run.hooks.destructive_commands
            && let Some(reason) = never(Some(id), command)
        {
            return Ok(HookVerdict::Block(reason));
        }
        if let Some(reason) = shell_block(repositories, &run, cwd, command)
            .or_else(|| decision_block(records.as_ref(), repositories, cwd, command))
        {
            return Ok(HookVerdict::Block(reason));
        }
        let denied = if !run.hooks.destructive_commands {
            None
        } else if let Some(finding) = super::guard::assess(repositories, cwd, command) {
            if run_is_unattended(records.as_ref(), &run) {
                record_refusal(store, observer, &run, &finding)?;
            }
            Some(super::guard::verdict(&finding, Some(id)))
        } else {
            super::shell::consequential(command).map(|(what, why)| {
                HookVerdict::Block(format!("haydn run {id}: {what}. {why} {OUTWARD}"))
            })
        };
        if let Some(verdict) = denied {
            return Ok(verdict);
        }
        // The project's denials cannot be read: any command may be one.
        if run.hooks.destructive_commands
            && let Some(error) = &run.hooks.unreadable
        {
            return Ok(HookVerdict::Block(format!(
                "haydn run {id}: the project's `[hooks]` policy does not parse ({error}), so what it denies is unknown. Fix the policy file, then run the command again."
            )));
        }
    }
    Ok(match event {
        HookEvent::Edit { paths } if run.hooks.scope_edits => {
            let outside: Vec<_> = paths
                .iter()
                .filter_map(|path| path.strip_prefix(&run.repository).ok())
                .map(|path| path.to_string_lossy().into_owned())
                .filter(|path| !scope::in_scope(path, &run.scope))
                .collect();
            if outside.is_empty() {
                return Ok(HookVerdict::Allow);
            }
            HookVerdict::Block(format!(
                "haydn run {id} admits only {} and this edit writes {}. Keep the change in scope, or run `haydn revise-scope --run {id}`.",
                run.scope.join(", "),
                outside.join(", ")
            ))
        }
        HookEvent::Shell { command }
            if run.hooks.undelivered_commits
                && commits_in_run(repositories, &run, cwd, command)
                && !unmet::delivered(&run) =>
        {
            HookVerdict::Block(format!(
                "haydn run {id} has no local delivery recorded for its latest candidate. Meet the delivery gates and record it with `haydn deliver --run {id}` before committing or pushing."
            ))
        }
        _ => HookVerdict::Allow,
    })
}

/// The parse error of the open run's `[hooks]` policy for `cwd`, if it has
/// one; the host's stderr says it once at a session start.
pub fn unreadable_hooks(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    cwd: &Path,
) -> Result<Option<String>> {
    if !store.exists() {
        return Ok(None);
    }
    let records = store.read()?;
    Ok(active_run(records.as_ref(), repositories, cwd)?
        .filter(|run| run.hooks.enabled)
        .and_then(|run| run.hooks.unreadable))
}

/// Whether the run's user has handed it over and left: the latest mode
/// ruling Haydn copied from the user's words is tagged unattended (ADR 0089).
/// The one place the guard reads it.
fn run_is_unattended(records: &dyn Records, run: &Run) -> bool {
    let Ok(sessions) = records.session_events(None, Some(&run.id), None) else {
        return false;
    };
    let events: Vec<crate::detect::Event> = sessions
        .into_iter()
        .filter(|record| record.run_id.as_deref() == Some(run.id.as_str()))
        .map(|record| record.event)
        .collect();
    crate::autonomy::unattended(&events).is_some()
}

/// The guard for a session no run governs: it asks about what would be
/// destroyed, or what reaches beyond the checkout, and says nothing about
/// the rest.
/// hook-rule: destructive-command
fn guard_alone(
    repositories: &dyn RepositoryProvider,
    cwd: &Path,
    event: &HookEvent,
) -> HookVerdict {
    let HookEvent::Shell { command } = event else {
        return HookVerdict::Allow;
    };
    if let Some(reason) = never(None, command) {
        return HookVerdict::Block(reason);
    }
    super::guard::assess(repositories, cwd, command).map_or_else(
        || {
            super::shell::consequential(command).map_or(HookVerdict::Allow, |(what, why)| {
                HookVerdict::Block(format!("{what}. {why} {OUTWARD}"))
            })
        },
        |finding| super::guard::verdict(&finding, None),
    )
}

/// What the agent does with a command that reaches beyond the checkout.
const OUTWARD: &str = "It reaches beyond this checkout: leave it out, and say in your report what it would do and why it remains.";

/// A command that discards work whatever the tree holds: a forced push, a
/// removal of the checkout or the home directory (ADR 0095).
fn never(run: Option<&str>, command: &str) -> Option<String> {
    let (what, instead) = destructive(command)?;
    let prefix = run.map_or_else(String::new, |id| format!("haydn run {id}: "));
    Some(format!(
        "{prefix}{what} can lose work. {instead} If it is still needed, say in your report what it would lose and why."
    ))
}

/// Keep in the run's trail that an unattended run was refused.
fn record_refusal(
    store: &dyn RunStore,
    observer: &Observer<'_>,
    run: &Run,
    finding: &super::guard::Finding,
) -> Result<()> {
    let now = observer.clock.now_ms();
    let session = observer
        .session
        .map_or_else(|| format!("run:{}", run.id), str::to_owned);
    let tx = store.begin()?;
    tx.save_session_event(&super::ports::SessionRecord {
        key: format!(
            "guard:{}",
            observer.call.map_or_else(|| now.to_string(), str::to_owned)
        ),
        session,
        run_id: Some(run.id.clone()),
        event: crate::detect::Event {
            observation: crate::detect::Observation::Guard {
                what: finding.what.to_owned(),
                lost: finding.lost.clone(),
                instead: finding.instead.clone(),
            },
            repo: Some(run.repository.to_string_lossy().into_owned()),
            tree: None,
            at_ms: now,
        },
    })?;
    tx.commit()?;
    Ok(())
}

/// Deny a command the project forbids, in the checkout and branch `run` is
/// bound to. Elsewhere the run says nothing.
fn shell_block(
    repositories: &dyn RepositoryProvider,
    run: &Run,
    cwd: &Path,
    command: &str,
) -> Option<String> {
    if run.hooks.deny_commands.is_empty() {
        return None;
    }
    let here = checkout_of(repositories, cwd)?;
    if !session::binds(run, &here) {
        return None;
    }
    run.hooks
        .deny_commands
        .iter()
        .find(|denied| super::shell::starts_with(command, &denied.command))
        .map(|denied| {
            format!(
                "haydn run {}: this repository does not let an agent run `{}`. {}",
                run.id, denied.command, denied.reason
            )
        })
}

/// Deny what only the user decides about a change request: marking it ready,
/// merging, closing or reopening it. Where it acts is read from the line
/// (`cd DIR`) and the run is the one that checkout binds, however the
/// session's own directory is bound; a checkout or repository no run binds is
/// not gated. A directory Haydn cannot read leaves the session's own directory
/// in charge. Publishing the branch and opening a change request need no
/// admission.
fn decision_block(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    cwd: &Path,
    command: &str,
) -> Option<String> {
    let decisions = super::shell::user_decisions(command);
    if decisions.is_empty() {
        return None;
    }
    let mut scratch = super::guard::Scratch::of(repositories);
    scratch.literals = super::shell::literal_variables(command);
    decisions.into_iter().find_map(|directories| {
        let place = super::guard::acts_in(repositories, cwd, &directories, &scratch)
            .unwrap_or_else(|| cwd.to_path_buf());
        let here = checkout_of(repositories, &place)?;
        let owner = active_run(records, repositories, &place).ok()??;
        if !(owner.hooks.enabled && owner.hooks.publish_admission) || !session::binds(&owner, &here)
        {
            return None;
        }
        Some(format!(
            "haydn run {}: marking ready, merging, closing and reopening are the user's decisions, not yours: leave the change as it is and say in your report that the user does them.",
            owner.id
        ))
    })
}

/// A session starts: record a compaction against the active run, then say
/// which work is open here and whether that run asks for a handoff.
fn session_start(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    runner: &dyn RunnerOptions,
    observer: &Observer<'_>,
    store_path: Option<&Path>,
    cwd: &Path,
    (compacted, brief_cap): (bool, usize),
) -> Result<HookVerdict> {
    let mut messages = Vec::new();
    if !store.exists() {
        messages.extend(session::advice(
            None,
            repositories,
            runner,
            store_path,
            cwd,
        )?);
    } else {
        // A run whose branch and checkout are gone is retired before the
        // open runs are counted, and the agent hears of it here.
        messages.extend(super::hygiene::retire_ended(
            store,
            repositories,
            observer.clock,
            observer.archival,
            cwd,
        )?);
        let active =
            active_run(store.read()?.as_ref(), repositories, cwd)?.filter(|run| run.hooks.enabled);
        if let Some(run) = active.as_ref().filter(|_| compacted) {
            let now = observer.clock.now_ms();
            let tx = store.begin()?;
            let repeated = tx
                .last_compaction_ms(&run.id)?
                .is_some_and(|last| now.saturating_sub(last) < COMPACTION_DEBOUNCE_MS);
            if !repeated {
                tx.save_compaction(&run.id, now)?;
            }
            tx.commit()?;
        }
        let records = store.read()?;
        messages.extend(session::advice(
            Some(records.as_ref()),
            repositories,
            runner,
            store_path,
            cwd,
        )?);
        if let Some(error) = active
            .as_ref()
            .filter(|_| !compacted)
            .and_then(|run| run.hooks.unreadable.as_ref())
        {
            messages.push(format!(
                "The project's `[hooks]` policy does not parse ({error}). Its denials are unknown, so Haydn denies every shell command until the policy file is fixed; fix it, or say in your report that it blocks the work."
            ));
        }
        if let Some(run) = &active {
            messages.extend(
                handoff_advice(records.as_ref(), run, store_path)?
                    .map(|advice| advice.message(&run.id)),
            );
        }
    }
    let changed = (observer.playbooks)(cwd);
    if !changed.is_empty() {
        messages.push(format!(
            "This project changes the playbooks {}. When you follow one of them, run `haydn playbook show STEM` and follow what it prints.",
            changed.join(", ")
        ));
    }
    Ok(if messages.is_empty() {
        HookVerdict::Allow
    } else {
        HookVerdict::Advise(brief(&messages, brief_cap))
    })
}

/// A session's brief, at most `cap` whole entries (ADR 0096): the rest are
/// counted and named by the command that shows them.
fn brief(entries: &[String], cap: usize) -> String {
    crate::memory::elide(entries, cap, "haydn status").text
}

/// Deny an edit or a commit made outside the checkout and branch an
/// undelivered run is bound to, when its `worktree` gate is `error`.
/// Paths outside every checkout of the run's repository are left alone.
fn worktree_block(
    repositories: &dyn RepositoryProvider,
    run: &Run,
    cwd: &Path,
    event: &HookEvent,
) -> Option<String> {
    let bound = run.checkout.as_ref()?;
    if !run.hooks.enabled
        || run.gates.mode(GateClass::Worktree) != GateMode::Error
        || unmet::delivered(run)
    {
        return None;
    }
    let mut places: Vec<PathBuf> = match event {
        HookEvent::Edit { paths } => paths
            .iter()
            .filter_map(|path| path.parent())
            .map(Path::to_path_buf)
            .collect(),
        HookEvent::Shell { command } => committed_in(repositories, cwd, command),
        _ => return None,
    };
    if places.is_empty() {
        return None;
    }
    places.dedup();
    let edited = match event {
        HookEvent::Edit { paths } => paths.as_slice(),
        _ => &[],
    };
    let mut outside = Vec::new();
    let issues: Vec<_> = places
        .into_iter()
        .filter_map(|place| checkout_of(repositories, &place))
        .filter(|now| now.common_dir == bound.common_dir)
        .filter(|now| {
            // An assignment's worktree may write what the assignment declares.
            let Some(assignment) = super::assignments::worked_in(run, now) else {
                return true;
            };
            outside.extend(
                edited
                    .iter()
                    .filter_map(|path| path.strip_prefix(&now.path).ok())
                    .map(|path| path.to_string_lossy().into_owned())
                    .filter(|path| !scope::in_scope(path, &assignment.writes)),
            );
            false
        })
        .flat_map(|now| crate::worktree::assess(bound, Some(&now)))
        .collect();
    if !outside.is_empty() {
        return Some(format!(
            "haydn run {}: this worktree's assignment does not write {}. Keep to its writes, or retire it and assign the work again.",
            run.id,
            outside.join(", ")
        ));
    }
    let first = issues.first()?;
    let branch = bound.branch.as_deref().unwrap_or("a detached head");
    Some(format!(
        "haydn run {} is bound to {} on {branch}: {}. {} Or relax `[gates] worktree` to `warning` with `haydn revise-policy`.",
        run.id,
        bound.path.display(),
        issues
            .iter()
            .map(|issue| issue.detail.as_str())
            .collect::<Vec<_>>()
            .join("; "),
        crate::gates::hint(first.reason.as_str()),
    ))
}

/// The directory each `git commit` or `git push` in `command` acts in, read
/// from the line (`cd DIR`, `git -C DIR`); one Haydn cannot read leaves the
/// session's own directory in charge.
fn committed_in(repositories: &dyn RepositoryProvider, cwd: &Path, command: &str) -> Vec<PathBuf> {
    let placed = commits_or_pushes(command);
    if placed.is_empty() {
        return Vec::new();
    }
    let mut scratch = super::guard::Scratch::of(repositories);
    scratch.literals = super::shell::literal_variables(command);
    placed
        .iter()
        .map(|moved| {
            super::guard::acts_in(repositories, cwd, moved, &scratch)
                .unwrap_or_else(|| cwd.to_path_buf())
        })
        .collect()
}

/// Whether `command` commits or pushes in the checkout `run` is bound to. A
/// run that recorded no checkout is judged by any commit or push, as before.
fn commits_in_run(
    repositories: &dyn RepositoryProvider,
    run: &Run,
    cwd: &Path,
    command: &str,
) -> bool {
    committed_in(repositories, cwd, command)
        .iter()
        .any(|place| {
            run.checkout.is_none()
                || checkout_of(repositories, place).is_some_and(|here| session::binds(run, &here))
        })
}

/// The checkout holding `place`, from its nearest directory that opens.
fn checkout_of(
    repositories: &dyn RepositoryProvider,
    place: &Path,
) -> Option<crate::worktree::Checkout> {
    place.ancestors().find_map(|directory| {
        repositories
            .open(directory)
            .and_then(|repository| repository.checkout())
            .ok()
            .flatten()
    })
}

/// An undelivered run that `cwd`'s checkout is not bound to but has left: one
/// bound to another checkout of the repository, or opened in this very
/// checkout on a branch it does not have checked out now (the default branch
/// among them), unless its work already landed. No run binds `cwd` here, so
/// the run holds no stop and records nothing; only the `worktree` gate reads
/// it, to deny edits and commits made away from where the run lives.
fn bound_elsewhere(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    cwd: &Path,
) -> Result<Option<Run>> {
    let mut runs = eligible_runs(records)?
        .into_iter()
        .filter(|run| run.checkout.is_some() && !unmet::delivered(run))
        .peekable();
    if runs.peek().is_none() {
        return Ok(None);
    }
    let Some(here) = checkout_of(repositories, cwd) else {
        return Ok(None);
    };
    Ok(runs.find(|run| {
        run.checkout.as_ref().is_some_and(|bound| {
            bound.sibling_of(&here)
                || (bound.path == here.path && !super::hygiene::has_landed(repositories, bound))
        })
    }))
}

/// Runs neither archived, cancelled nor transferred away.
pub(super) fn eligible_runs(records: &dyn Records) -> Result<Vec<Run>> {
    let mut runs = Vec::new();
    for (id, state) in records.runs()? {
        let run: Run = serde_json::from_str(&state)
            .map_err(|error| format!("run {id} has an unreadable record: {error}"))?;
        if records.archive(&id)?.is_some()
            || run.cancelled.is_some()
            || matches!(
                Ownership::from_records(&records.transfers(&id)?),
                Ownership::Transferred { .. }
            )
        {
            continue;
        }
        runs.push(run);
    }
    Ok(runs)
}

/// The run a hook in `cwd` belongs to: the one open run bound to the
/// checkout and branch `cwd` is in, by the rule the commands use
/// ([`super::context::hold_over`]); a run that landed binds nothing. A run
/// opened before checkouts were recorded has only its repository, which
/// holds `cwd` by path: the innermost such one, preferring one without a
/// delivery for its latest candidate. Failing both, the run last delivered
/// in this checkout and branch. Archived, cancelled and transferred runs take
/// no part.
pub(super) fn active_run(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    cwd: &Path,
) -> Result<Option<Run>> {
    let runs = eligible_runs(records)?;
    let mut finished = None;
    if runs.iter().any(|run| run.checkout.is_some())
        && let Ok(repository) = repositories.open(cwd)
        && let Ok(Some(here)) = repository.checkout()
    {
        let held = super::context::hold_over(records, repository.as_ref(), here, &runs)?;
        // A slice's worktree works part of a run; the run's gates are its
        // checkout's to meet, not the slice's.
        let own: Vec<&str> = held
            .bound
            .iter()
            .filter(|(_, why)| *why != super::context::Why::Slice)
            .map(|(id, _)| id.as_str())
            .collect();
        if let [id] = own.as_slice() {
            return Ok(runs.into_iter().find(|run| run.id == *id));
        }
        finished = held.finished;
    }
    let rank = |run: &Run| (run.repository.components().count(), !unmet::delivered(run));
    let mut best: Option<&Run> = None;
    for run in runs.iter().filter(|run| run.checkout.is_none()) {
        if cwd.starts_with(&run.repository)
            && best.as_ref().is_none_or(|best| rank(run) >= rank(best))
        {
            best = Some(run);
        }
    }
    let chosen = best.map(|run| run.id.clone()).or(finished);
    Ok(chosen.and_then(|id| runs.into_iter().find(|run| run.id == id)))
}

/// The run a hook in `cwd` belongs to and the digest of the request it was
/// opened for: a hash, never the request itself. `None` without a store or
/// a run, and never an error, because memory must not break the agent.
pub fn bound_request(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    cwd: &Path,
) -> Option<(String, Option<String>)> {
    if !store.exists() {
        return None;
    }
    let records = store.read().ok()?;
    let run = active_run(records.as_ref(), repositories, cwd).ok()??;
    // The request is what the first task revision recorded, else what a
    // oneliner said it changes; a run with neither has no request to hash.
    let digest = run
        .task_revisions
        .first()
        .map(|first| {
            first
                .initial_outcome()
                .unwrap_or_else(|| first.outcome_text())
        })
        .or(run.description.as_deref())
        .map(crate::memory::task_digest);
    Some((run.id, digest))
}
