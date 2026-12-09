//! `haydn hook`: the decision for one host hook event, read from the
//! active run's records alone. Without a store or an active run for the
//! session's directory, every event is allowed.

use std::path::Path;

use super::observe::{self, Observed, Observer};
use super::ports::RunnerOptions;
use super::shell::{commits_or_pushes, destructive};
use super::status::{Actor, handoff_advice, next_action};
use super::*;
use crate::gates::{GateClass, GateMode};
use crate::transfer::Ownership;

/// Compactions reported closer together than this count once: a host
/// compacts over several seconds, so a second report is the same event
/// reaching the hook twice.
const COMPACTION_DEBOUNCE_MS: u64 = 5_000;

/// A host hook event, reduced to what a decision needs.
pub enum HookEvent {
    /// The agent is about to stop; `active` when a stop hook already
    /// held it once in this turn. `delegated` is a delegated agent's stop,
    /// whose reply is a report to its caller, and `reply` is the reply
    /// text the host passed, which is read and never kept.
    Stop {
        active: bool,
        delegated: bool,
        reply: Option<String>,
    },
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
            Self::Stop { .. } => "stop",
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
    /// Hold the stop or deny the tool call, for this reason.
    Block(String),
    /// Let the event through and tell the agent this.
    Advise(String),
    /// Let a stop through, and say why: the next step is the user's.
    Release(String),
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
        if let Some(session) = observer.session
            && let Err(error) = super::follow::turn(store, clock, session, text)
        {
            eprintln!("haydn hook: could not record the run the user named: {error}");
        }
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
    if let (HookEvent::Observe(Observed::Edited(paths)), Some(session)) = (event, observer.session)
        && let Err(error) = super::follow::edited(store, repositories, clock, session, paths)
    {
        eprintln!("haydn hook: could not record where the session works: {error}");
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
            HookEvent::Stop {
                active,
                delegated,
                reply,
            },
            HookVerdict::Allow,
        ) if store.exists() => {
            let held = stop_hold(
                store,
                repositories,
                runner,
                observer,
                store_path,
                cwd,
                (*active, *delegated),
            )?;
            observe::observe(
                store,
                repositories,
                clock,
                cwd,
                &Observed::Stopped {
                    reply: reply.clone(),
                    hold: held.as_ref().map(|(hold, _)| Box::new(hold.clone())),
                    followed: held.and_then(|(_, followed)| followed),
                    delegated: *delegated,
                },
                observer,
            )
        }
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
            let mut reminders = if store.exists() {
                observe::start_reminders(store, repositories, clock, cwd, observer.session)?
            } else {
                Vec::new()
            };
            reminders.extend(super::hygiene::stale_note(
                store,
                repositories,
                clock,
                store_path,
                cwd,
                observer.session,
                *compacted,
            )?);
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

/// hook-rule: policy-edit, worktree, scope-edit, undelivered-commit, destructive-command, stop-hold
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
            && let Some(reason) = publication_block(records.as_ref(), repositories, cwd, command)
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
            .or_else(|| publication_block(records.as_ref(), repositories, cwd, command))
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
        // What holds a stop is judged by the detectors, so it speaks once.
        HookEvent::Stop { .. } => HookVerdict::Allow,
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

/// What a hold is about: the next action and each unmet requirement with the
/// reason it is unmet. A reason that changed is new information, so it is a
/// new hold.
pub(super) fn hold_key<'a>(next: &str, unmet: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let unmet: Vec<String> = unmet
        .map(|(requirement, reason)| format!("{requirement}:{reason}"))
        .collect();
    format!("{next}|{}", unmet.join(","))
}

/// What holds a stop in `cwd`, as the facts the detector judges, and the
/// checkout of the followed run it is judged in. The session's own stop is
/// held for the delivery gates of the run that its agent can act on, naming
/// the next action: the run bound to `cwd`, else the run the session follows
/// (it works one that `cwd` does not hold). A delegated agent's stop is a
/// report to its caller: only the nodes and slots whose lease it holds can
/// hold it, never the parent's gates.
fn stop_hold(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    runner: &dyn RunnerOptions,
    observer: &Observer<'_>,
    store_path: Option<&Path>,
    cwd: &Path,
    (active, delegated): (bool, bool),
) -> Result<Option<(crate::detect::Hold, Option<PathBuf>)>> {
    let records = store.read()?;
    let (run, followed) = match active_run(records.as_ref(), repositories, cwd)? {
        Some(run) => (run, None),
        None => match super::follow::followed(records.as_ref(), repositories, observer.session)? {
            Some(run) => {
                let at = run.checkout.as_ref().map(|bound| bound.path.clone());
                (run, at)
            }
            None => return Ok(None),
        },
    };
    Ok(held_run(
        records.as_ref(),
        runner,
        observer,
        store_path,
        run,
        (active, delegated),
    )?
    .map(|hold| (hold, followed)))
}

/// What holds a stop for `run`.
fn held_run(
    records: &dyn Records,
    runner: &dyn RunnerOptions,
    observer: &Observer<'_>,
    store_path: Option<&Path>,
    run: Run,
    (active, delegated): (bool, bool),
) -> Result<Option<crate::detect::Hold>> {
    use crate::detect::{Acts, Hold};
    // A stop a hook already held in this turn is not held again.
    if active || !run.hooks.enabled || !run.hooks.stop {
        return Ok(None);
    }
    // A waiver that ends is judged now, as delivery and the report judge it.
    run.as_of_ms.set(Some(observer.clock.now_ms()));
    let id = run.id.clone();
    if delegated {
        let Some(agent) = observer.agent else {
            return Ok(None);
        };
        let held = super::graph::held_by(&run, agent);
        if held.is_empty() {
            return Ok(None);
        }
        let steps: Vec<String> = held
            .iter()
            .map(|subject| match subject.split_once(':') {
                Some(("slot", target)) => format!("`haydn graph slot release {target} --agent {agent}`"),
                Some((_, node)) => format!("`haydn graph done {node} --agent {agent}` (it names the receipts it lacks) or `haydn graph fail {node} REASON --agent {agent}`"),
                None => subject.clone(),
            })
            .collect();
        return Ok(Some(Hold {
            told: "A helper agent stopped before finishing the part of the work it took on."
                .to_owned(),
            summary: format!("{} held by {agent}", held.join(", ")),
            step: steps.join("; "),
            reason: format!(
                "haydn run {id}: you hold {} and have not finished with it. Settle each before you report: {}; or say in your report why it stays held.",
                held.join(", "),
                steps.join("; "),
            ),
            next: format!("{agent}:{}", held.join(",")),
            run: id,
            acts: Acts::Agent,
            guidance: Vec::new(),
        }));
    }
    let holding = unmet::holding(&run);
    if holding.is_empty() {
        return Ok(None);
    }
    let ownership = Ownership::from_records(&records.transfers(&id)?);
    let next = next_action(records, &run, &ownership, runner, store_path)?;
    let commands = next.commands();
    if commands.is_empty() {
        return Ok(None);
    }
    let mut issues = holding
        .iter()
        .take(3)
        .map(|unmet| {
            let name = unmet.requirement.strip_prefix("criterion:").unwrap_or(&unmet.requirement);
            match unmet.reason.as_str() {
                "receipt_missing" => format!("`{name}` has not run on this candidate"),
                "criterion_unverified" => format!("`{name}` has no passing verification on this candidate"),
                "environment_cause" => format!("`{name}` could not be verified because of the runner environment"),
                "bugfix_not_red_to_green" => "the bugfix still needs a failing check on the baseline and a passing check on the candidate".to_owned(),
                reason => format!("`{name}`: {}", reason.replace('_', " ")),
            }
        })
        .collect::<Vec<_>>();
    if holding.len() > issues.len() {
        issues.push(format!("{} more", holding.len() - issues.len()));
    }
    let summary = format!("unmet delivery gates: {}", issues.join("; "));
    let told = told(holding.iter().map(|unmet| unmet.reason.as_str()));
    let key = hold_key(
        &super::autonomy::describe(&next),
        holding
            .iter()
            .map(|unmet| (unmet.requirement.as_str(), unmet.reason.as_str())),
    );
    let Some(command) = commands
        .iter()
        .find(|command| matches!(command.actor, Actor::Agent))
    else {
        // No command an agent can run: nothing for a hold to name.
        return Ok(None);
    };
    let step = match &next {
        NextAction::SelectVerifier { verifiers, .. } => match verifiers.as_slice() {
            [verifier] => format!("run `haydn check {verifier}`"),
            [] => match super::criteria::verifiers(&run).first() {
                // The criteria name a verifier no policy declares.
                Some(named) => super::criteria::undeclared(&run, named, true)
                    .unwrap_or_else(|| format!("run `haydn check {named}`")),
                None => {
                    "identify or bind the verifier that can prove the pending criterion".to_owned()
                }
            },
            _ => "use the run status to select the verifier for the pending criterion".to_owned(),
        },
        NextAction::InterpretReceipt { attempt_id, .. } => {
            let verifier = run
                .attempts
                .iter()
                .find(|attempt| attempt.id == *attempt_id)
                .map(|attempt| format!(" for `{}`", attempt.binding.id))
                .unwrap_or_default();
            format!(
                "read the failed receipt{verifier}. Resolve the runner or prerequisite failure before retrying; change the candidate only when the receipt points to it"
            )
        }
        _ => {
            let stdin = if command.stdin.is_some() {
                " with its request on stdin"
            } else {
                ""
            };
            format!("`{}`{stdin}", command.argv.join(" "))
        }
    };
    let acts = if super::continuation::repeated_now(records, &run)? {
        Acts::Waits
    } else {
        Acts::Agent
    };
    // A run that declares a launch deadline shows the agent its clock: the
    // real elapsed time against the limit, which still enforces itself.
    let clock =
        run.limits
            .clock(observer.clock.now_ms())
            .map_or_else(String::new, |(elapsed, limit)| {
                if elapsed >= limit {
                    format!(" Time: elapsed {elapsed}s of {limit}s; new checks no longer launch.")
                } else {
                    format!(
                        " Time: elapsed {elapsed}s / {limit}s before new checks stop launching."
                    )
                }
            });
    Ok(Some(Hold {
        reason: format!(
            "haydn run {id} has {summary}. Next action: {step}; `haydn status --run {id}` shows it in full.{clock}"
        ),
        guidance: super::guidance::due_at_stop(records, &run)?,
        run: id,
        next: key,
        summary,
        step,
        told,
        acts,
    }))
}

/// What holds delivery, in the person's words: how many checks have not
/// passed, and why, with no identifier, command or internal name.
fn told<'a>(reasons: impl Iterator<Item = &'a str>) -> String {
    let (mut unpassed, mut environment, mut bugfix, mut other) = (0, 0, false, 0);
    for reason in reasons {
        match reason {
            "receipt_missing" | "criterion_unverified" => unpassed += 1,
            "environment_cause" => environment += 1,
            "bugfix_not_red_to_green" => bugfix = true,
            _ => other += 1,
        }
    }
    let count = |n: usize, one: &str, many: &str| {
        if n == 1 {
            format!("1 {one}")
        } else {
            format!("{n} {many}")
        }
    };
    let mut parts = Vec::new();
    if unpassed > 0 {
        parts.push(format!(
            "{} not passed on the latest version",
            count(unpassed, "check has", "checks have")
        ));
    }
    if environment > 0 {
        parts.push(format!(
            "{} not run because the test environment failed",
            count(environment, "check could", "checks could")
        ));
    }
    if bugfix {
        parts.push("the fix is not yet shown to fail before it and pass after it".to_owned());
    }
    if other > 0 {
        parts.push(format!(
            "{} not met",
            count(other, "other requirement is", "other requirements are")
        ));
    }
    format!("The work is not ready to deliver: {}.", parts.join("; "))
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

/// Deny a publication the run bound to the checkout it acts in has not
/// admitted. Where it acts is read from the line (`cd DIR`, `git -C DIR`)
/// and the run is the one that checkout binds, however the session's own
/// directory is bound; a checkout or repository no run binds is not gated.
/// A directory Haydn cannot read leaves the session's own directory in charge.
fn publication_block(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    cwd: &Path,
    command: &str,
) -> Option<String> {
    let placed = super::shell::publications(command);
    if placed.is_empty() {
        return None;
    }
    let mut scratch = super::guard::Scratch::of(repositories);
    scratch.literals = super::shell::literal_variables(command);
    placed.into_iter().find_map(|placed| {
        let place = super::guard::acts_in(repositories, cwd, &placed.directories, &scratch)
            .unwrap_or_else(|| cwd.to_path_buf());
        let here = checkout_of(repositories, &place)?;
        let owner = active_run(records, repositories, &place).ok()??;
        if !(owner.hooks.enabled && owner.hooks.publish_admission) || !session::binds(&owner, &here)
        {
            return None;
        }
        super::publish::denial(&owner, &here, &placed.publication)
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
