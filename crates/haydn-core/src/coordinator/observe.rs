//! What a session's hooks observe, recorded and judged (ADR 0070): the
//! files an edit tool wrote, the skills loaded, the delegated agents launched and
//! the stops, filed under the run bound to the checkout or, without one,
//! under the session. The detectors in [`crate::detect`] decide from those
//! records and the run; this module gathers their input and keeps what
//! they said, so each speaks once.
//!
//! Recording never fails the host's tool call: the caller turns an error
//! into an allow. Records hold names and paths, never file content,
//! prompts or replies.

use std::path::Path;

use super::ports::{Clock, RunnerOptions, SessionRecord};
use super::session::{binds, binds_at};
use super::*;
use crate::detect::{
    self, Binding, CriterionFacts, Decision, Detector, EntryKind, Event, FailedAttempt,
    Observation, RulingSource, RunFacts, Situation, Verdict,
};
use crate::worktree::Checkout;

/// Unbound observations older than this are forgotten.
const RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// A decision logged this long before a session's first event still
/// counts for the session: a choice is often recorded before the first edit.
const LOOKBACK_MS: u64 = 60 * 60 * 1000;
/// Hook deliveries of one event closer together than this are one event
/// when the host names no identifier.
const WINDOW_MS: u64 = 2_000;

/// What the host and the machine tell a hook besides the event itself.
pub struct Observer<'a> {
    pub clock: &'a dyn Clock,
    /// The host's session identifier.
    pub session: Option<&'a str>,
    /// The host's identifier of this tool call, which makes a repeated
    /// delivery record once.
    pub call: Option<&'a str>,
    /// The tree of the working copy in a directory, when it can be taken.
    pub working_tree: &'a dyn Fn(&Path) -> Option<String>,
    /// The skills the plugin ships, when its location is known.
    pub shipped_skills: &'a dyn Fn() -> Option<Vec<String>>,
    /// The host reports the user's replies to `haydn hook`.
    pub answers: bool,
    /// The delegated agent a payload comes from, when it comes from one.
    pub agent: Option<&'a str>,
    /// The model the host says the session runs.
    pub model: Option<&'a str>,
    /// The runner the run's next step would use, which its next action names.
    pub runner: &'a dyn RunnerOptions,
    /// Where the run store is, when it is not the default one.
    pub store_path: Option<&'a Path>,
    /// The paths a directory's working copy holds unresolved conflicts in.
    pub conflicts: &'a dyn Fn(&Path) -> Vec<String>,
    /// The session's earlier text, when the host keeps a transcript.
    pub transcript: &'a dyn Fn() -> Option<String>,
    /// The host reports finished reads of files to `post-tool-use` (ADR 0094).
    pub reads: bool,
    /// What the edge reads and writes: Git, scanners and the ledger.
    pub egress: Option<&'a dyn crate::egress::Edge>,
}

/// A hook event that is recorded rather than enforced.
pub enum Observed {
    /// An edit tool wrote these absolute paths.
    Edited(Vec<PathBuf>),
    /// A skill was loaded.
    Skill(String),
    /// An agent is about to be delegated work.
    Delegate {
        subagent_type: Option<String>,
        description: String,
        /// The model the launch asks for, when it names one.
        model: Option<String>,
        /// What the launch tells the agent: read for packet hashes and the
        /// lint, scanned for secrets, never kept (ADR 0070, ADR 0101).
        prompt: Option<String>,
    },
    /// A read tool finished on these absolute paths. Only the paths that are
    /// agent text are kept (ADR 0094).
    Read(Vec<PathBuf>),
    /// The agent claims to be done. `delegated` is a delegated agent's stop,
    /// which is judged only for what `hold` says it owns and is never filed
    /// as the session's own stop.
    Stopped {
        reply: Option<String>,
        hold: Option<detect::Hold>,
        /// The checkout of the run the session follows, when `hold` is for a
        /// run no checkout of this directory binds: its tree is what the
        /// hold is judged on, so edits there hold the next stop again.
        followed: Option<PathBuf>,
        delegated: bool,
    },
}

/// The place a session works in, and the run it works under.
pub(super) struct Place {
    pub repo: Option<String>,
    /// The one open run bound to this checkout and branch.
    pub run: Option<Run>,
    /// Several open runs are bound here, so none is picked.
    pub ambiguous: bool,
}

/// Locate the session, or `None` when hooks are turned off for it. The
/// checkout is read from its files when the repository port can, so an edit
/// costs no Git process.
pub(super) fn place(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    cwd: &Path,
) -> Result<Option<Place>> {
    let located = repositories.locate(cwd);
    let opened = match located {
        Some(_) => None,
        None => repositories.open(cwd).ok(),
    };
    let root = match (&located, &opened) {
        (Some(located), _) => located.root.clone(),
        (None, Some(repository)) => repository.root().to_path_buf(),
        (None, None) => {
            return Ok(Some(Place {
                repo: None,
                run: None,
                ambiguous: false,
            }));
        }
    };
    let open: Vec<Run> = super::hook::eligible_runs(records)?
        .into_iter()
        .filter(|run| !unmet::delivered(run))
        .collect();
    // Without an open run there is nothing to bind, so the branch is not read.
    let here: Option<Checkout> = match (&located, open.is_empty()) {
        (None, false) => opened
            .as_ref()
            .and_then(|repository| repository.checkout().ok().flatten()),
        _ => None,
    };
    let mut bound: Vec<Run> = open
        .into_iter()
        .filter(|run| match (&located, &here) {
            (Some(located), _) => binds_at(run, &located.root, located.branch.as_deref()),
            (None, Some(here)) => binds(run, here),
            (None, None) => false,
        })
        .collect();
    if bound.iter().any(|run| !run.hooks.enabled) {
        return Ok(None);
    }
    let ambiguous = bound.len() > 1;
    Ok(Some(Place {
        repo: Some(root.to_string_lossy().into_owned()),
        run: (bound.len() == 1).then(|| bound.remove(0)),
        ambiguous,
    }))
}

/// The agents a `graph fire --agent ID` bound to `session`.
fn bound_agents(records: &dyn Records, session: &str, run: &str) -> Result<Vec<String>> {
    let mut agents = Vec::new();
    for record in records.session_events(Some(session), Some(run), None)? {
        if record.session != session {
            continue;
        }
        if let Observation::Bound { agent } = record.event.observation
            && !agents.contains(&agent)
        {
            agents.push(agent);
        }
    }
    Ok(agents)
}

/// Renew the leases the event's agent holds: the agent it names, else every
/// agent the session is bound to. One that names an agent never renews
/// another's, and an agent's renewal never extends anyone else's lease.
pub(super) fn renew_session(
    tx: &dyn Transaction,
    run: &Run,
    session: &str,
    named: Option<&str>,
    via: &str,
    repo: Option<&str>,
    now: u64,
) -> Result<()> {
    if run.graph.is_empty() && run.locks.is_empty() {
        return Ok(());
    }
    let agents = match named {
        Some(agent) => vec![agent.to_owned()],
        None => bound_agents(tx, session, &run.id)?,
    };
    for agent in agents {
        super::graph::renew_for(tx, run, &agent, via, repo, now)?;
    }
    Ok(())
}

/// A shell command about to run: bind the agents it fires nodes for to the
/// session, then renew what the session's agents hold. Both ride on the
/// event the host already sent, so no process of Haydn's runs on a timer.
pub(super) fn shell_activity(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    cwd: &Path,
    observer: &Observer<'_>,
    command: &str,
) -> Result<()> {
    let Some(session) = observer.session else {
        return Ok(());
    };
    let now = clock.now_ms();
    let tx = store.begin()?;
    let Some(place) = place(tx.as_ref(), repositories, cwd)? else {
        return Ok(());
    };
    let Some(run) = place.run.as_ref() else {
        return Ok(());
    };
    for agent in super::shell::fired_agents(command) {
        tx.save_session_event(&SessionRecord {
            key: format!("bound:{agent}"),
            session: session.to_owned(),
            run_id: Some(run.id.clone()),
            event: Event {
                observation: Observation::Bound {
                    agent: agent.clone(),
                },
                repo: place.repo.clone(),
                tree: None,
                at_ms: now,
            },
        })?;
    }
    renew_session(
        tx.as_ref(),
        run,
        session,
        observer.agent,
        "shell",
        place.repo.as_deref(),
        now,
    )?;
    tx.commit()?;
    Ok(())
}

/// A run's facts as the detectors read them.
pub(super) fn facts(run: &Run, baseline: String) -> Result<RunFacts> {
    let mut criteria = Vec::new();
    for state in criteria::states(run) {
        let value = serde_json::to_value(&state)?;
        let state = value["state"].as_str().unwrap_or_default();
        if state == "dropped" {
            continue;
        }
        let id = value["id"].as_str().unwrap_or_default().to_owned();
        let proof = &value["proof"];
        let failed = match proof["kind"].as_str() {
            Some("check") => {
                let verifier = proof["verifier"].as_str().unwrap_or_default();
                let case = proof["case"].as_str();
                run.attempts
                    .iter()
                    .enumerate()
                    .filter(|(_, attempt)| failed_check(attempt, verifier, case))
                    .map(|(ordinal, attempt)| FailedAttempt {
                        ordinal: ordinal as u32,
                        id: attempt.id.clone(),
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        criteria.push(CriterionFacts {
            id,
            met: state == "met",
            failed,
        });
    }
    let latest = unmet::latest_subject(run);
    Ok(RunFacts {
        id: run.id.clone(),
        baseline,
        criteria,
        evaluated: run
            .evaluations
            .iter()
            .any(|evaluation| Some(evaluation.subject.as_str()) == latest),
        ready: Vec::new(),
        kind: run.kind,
        autonomy: Box::default(),
    })
}

/// Whether a finished attempt reported the criterion's check as failed,
/// the way `criteria` reads an attempt (a probe or a kept-input replay
/// says nothing about the change).
fn failed_check(attempt: &Attempt, verifier: &str, case: Option<&str>) -> bool {
    if attempt.binding.id != verifier
        || attempt.disposition != AttemptState::Finished
        || attempt.input.is_some()
        || attempt.probe
    {
        return false;
    }
    let Some(receipt) = attempt.receipt.as_ref() else {
        return false;
    };
    match case {
        None => receipt.outcome == Outcome::CommandFailed,
        Some(name) => receipt
            .exit()
            .and_then(|exit| exit.case_report.as_ref())
            .and_then(|report| report.cases.iter().find(|found| found.name == name))
            .is_some_and(|found| found.disposition == crate::cases::CaseState::Failed),
    }
}

/// Where one hook's observations are filed.
struct Filing<'a> {
    tx: &'a dyn Transaction,
    session: &'a str,
    run: Option<&'a Run>,
    repo: Option<&'a str>,
    tree: Option<&'a str>,
    at_ms: u64,
}

impl Filing<'_> {
    fn file(&self, key: String, observation: Observation) -> Result<()> {
        self.tx.save_session_event(&SessionRecord {
            key,
            session: self.session.to_owned(),
            run_id: self.run.map(|run| run.id.clone()),
            event: Event {
                observation,
                repo: self.repo.map(str::to_owned),
                tree: self.tree.map(str::to_owned),
                at_ms: self.at_ms,
            },
        })?;
        Ok(())
    }
}

/// The events of this session, with its run's reports, and the decisions
/// logged since the session began: a decision an earlier session logged is
/// not this session's.
fn session_events(
    records: &dyn Records,
    session: &str,
    run: Option<&str>,
    repo: Option<&str>,
) -> Result<Vec<Event>> {
    let all = records.session_events(Some(session), run, repo)?;
    let since = all
        .iter()
        .filter(|record| record.session == session)
        .map(|record| record.event.at_ms)
        .min()
        .unwrap_or(u64::MAX);
    Ok(all
        .into_iter()
        .filter(|record| {
            record.session == session
                || !matches!(
                    record.event.observation,
                    Observation::Journal {
                        entry: EntryKind::Decision,
                        ..
                    } | Observation::Correction { .. }
                        | Observation::Recall
                )
                || record.event.at_ms.saturating_add(LOOKBACK_MS) >= since
        })
        .map(|record| record.event)
        .collect())
}

/// Record `observed` and say what a detector has to say about it.
/// hook-rule: advice
pub(super) fn observe(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    cwd: &Path,
    observed: &Observed,
    observer: &Observer<'_>,
) -> Result<HookVerdict> {
    if let Observed::Read(paths) = observed {
        super::agent_text::record_read(
            store,
            repositories,
            clock,
            cwd,
            paths,
            observer.session,
            observer.call,
        )?;
        return Ok(HookVerdict::Allow);
    }
    let now = clock.now_ms();
    let tx = store.begin()?;
    let Some(place) = place(tx.as_ref(), repositories, cwd)? else {
        return Ok(HookVerdict::Allow);
    };
    let session = observer.session.map_or_else(
        || format!("cwd:{}", place.repo.as_deref().unwrap_or_default()),
        str::to_owned,
    );
    let run = place.run.as_ref();
    let repo = place.repo.as_deref();
    let call = |kind: &str, subject: &str| match observer.call {
        Some(call) => format!("{kind}:{call}"),
        None => format!("{kind}:{subject}:{}", now / WINDOW_MS),
    };
    let tree = match observed {
        Observed::Stopped { followed, .. } => {
            (observer.working_tree)(followed.as_deref().unwrap_or(cwd))
        }
        _ => None,
    };
    // A delegated agent's report is its caller's to read: it leaves no stop, and
    // only what the agent itself holds can hold it.
    if let Observed::Stopped {
        hold,
        delegated: true,
        ..
    } = observed
    {
        let situation = Situation {
            repo: place.repo.clone(),
            tree,
            binding: Binding::None,
        };
        let events = session_events(tx.as_ref(), &session, run.map(|run| run.id.as_str()), repo)?;
        let Some(verdict) = hold
            .as_ref()
            .map(|hold| detect::delivery_hold(&situation, &events, hold))
        else {
            return Ok(HookVerdict::Allow);
        };
        let filing = Filing {
            tx: tx.as_ref(),
            session: &session,
            run,
            repo,
            tree: situation.tree.as_deref(),
            at_ms: now,
        };
        let spoken = speak(&filing, vec![verdict], observed)?;
        tx.commit()?;
        return Ok(spoken);
    }
    let observation = match observed {
        Observed::Edited(paths) => {
            let root = repo.map(Path::new);
            let relative: Vec<String> = paths
                .iter()
                .filter_map(|path| path.strip_prefix(root?).ok())
                .map(|path| path.to_string_lossy().into_owned())
                .collect();
            if relative.is_empty() {
                return Ok(HookVerdict::Allow);
            }
            let key = call("edit", &relative.join(","));
            (
                key,
                Observation::Edit {
                    paths: relative,
                    attempts: run.map(|run| run.attempts.len() as u32),
                    agent: observer.agent.map(str::to_owned),
                },
            )
        }
        Observed::Skill(name) => (
            call("skill", name),
            Observation::Skill { name: name.clone() },
        ),
        Observed::Delegate {
            subagent_type,
            model,
            prompt,
            ..
        } => (
            call("agent", subagent_type.as_deref().unwrap_or_default()),
            Observation::Agent {
                subagent_type: subagent_type.clone(),
                model: model.clone(),
                call: observer.call.map(str::to_owned),
                packet_hashes: prompt
                    .as_deref()
                    .map(crate::protocol::hashes_in)
                    .unwrap_or_default(),
                prompt_reported: prompt.is_some(),
            },
        ),
        Observed::Stopped { .. } => (
            format!("stop:{}", tree.as_deref().unwrap_or_default()),
            Observation::Stop,
        ),
        // Handled above: a read is recorded only for agent text and never judged.
        Observed::Read(_) => return Ok(HookVerdict::Allow),
    };
    let (key, observation) = observation;
    let filing = Filing {
        tx: tx.as_ref(),
        session: &session,
        run,
        repo,
        tree: tree.as_deref(),
        at_ms: now,
    };
    let via = observation.kind();
    filing.file(key, observation)?;
    // The owner's activity renews the leases it holds (ADR 0097).
    if let Some(run) = run {
        renew_session(tx.as_ref(), run, &session, observer.agent, via, repo, now)?;
    }
    tx.prune_session_events(now.saturating_sub(RETENTION_MS))?;

    let events = session_events(tx.as_ref(), &session, run.map(|run| run.id.as_str()), repo)?;
    // The run's starting tree is only a stop's question, and costs a Git process.
    let baseline = match (&place.run, observed) {
        (Some(run), Observed::Stopped { .. }) => repositories
            .open(cwd)
            .and_then(|repository| repository.tree(&run.baseline))
            .unwrap_or_else(|_| run.baseline.clone()),
        _ => String::new(),
    };
    let situation = Situation {
        repo: place.repo.clone(),
        tree: tree.clone(),
        binding: match &place.run {
            Some(run) => {
                let mut bound = facts(run, baseline)?;
                // An edit says what is ready; a stop in unattended work says
                // where the run goes next, which can be a ready node.
                let stopping = matches!(observed, Observed::Stopped { .. })
                    && crate::autonomy::unattended(&events).is_some();
                if matches!(observed, Observed::Edited(_)) || stopping {
                    bound.ready = super::graph::ready_ids(tx.as_ref(), run)?;
                }
                bound.autonomy = Box::new(super::autonomy::facts(
                    tx.as_ref(),
                    run,
                    observer,
                    &bound.ready,
                    stopping,
                    cwd,
                )?);
                Binding::Bound(bound)
            }
            None if place.ambiguous => Binding::Ambiguous,
            None => Binding::None,
        },
    };
    let mut verdicts = match observed {
        Observed::Edited(paths) => {
            let mut verdicts = detect::after_edit(&situation, &events);
            if let Some(repo) = repo {
                let globs = super::agent_text::declared_globs(repositories, cwd);
                let edited: Vec<String> = paths
                    .iter()
                    .filter_map(|path| path.strip_prefix(repo).ok())
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect();
                verdicts.extend(detect::agent_text_edited(
                    &situation, &events, &globs, &edited,
                ));
            }
            verdicts
        }
        Observed::Delegate {
            subagent_type,
            description,
            model,
            prompt,
        } => vec![detect::generic_delegate(
            &situation,
            &events,
            subagent_type.as_deref(),
            description,
            &detect::Launch {
                model: model.as_deref(),
                prompt: prompt.as_deref().unwrap_or_default(),
            },
            &mut || (observer.transcript)(),
        )],
        // A run whose policy does not hold stops holds none here either.
        Observed::Stopped { .. } if place.run.as_ref().is_some_and(|run| !run.hooks.stop) => {
            Vec::new()
        }
        Observed::Stopped { reply, hold, .. } => {
            let shipped = (observer.shipped_skills)();
            detect::at_stop(
                &situation,
                &events,
                reply.as_deref(),
                shipped.as_deref(),
                hold.as_ref(),
            )
        }
        Observed::Skill(_) | Observed::Read(_) => Vec::new(),
    };
    // What a stop could not say is said at the next hook that reaches the model.
    if !matches!(observed, Observed::Stopped { .. }) {
        verdicts.extend(detect::pending_reminders(&events));
    }
    verdicts.retain(|verdict| !verdict.allows() || verdict.scope.starts_with("delivered:"));
    // Long work is framed once in the chat, where the agent reads it and
    // keeps working; a stop could not say it, so it is not told there.
    let framed = match (&place.run, observed) {
        (_, Observed::Stopped { .. }) | (None, _) => None,
        (Some(run), _) => super::resume::framing_once(tx.as_ref(), run, now)?,
    };
    if verdicts.is_empty() {
        tx.commit()?;
        return Ok(framed.map_or(HookVerdict::Allow, HookVerdict::Advise));
    }

    // The detectors read a policy that turns hooks off: a repository
    // without a run says so in its committed policy.
    if place.run.is_none() && !hooks_enabled(repositories, cwd) {
        return Ok(HookVerdict::Allow);
    }
    let spoken = speak(&filing, verdicts, observed)?;
    tx.commit()?;
    Ok(match (spoken, framed) {
        (HookVerdict::Allow | HookVerdict::Release(_), Some(framed)) => HookVerdict::Advise(framed),
        (HookVerdict::Advise(said), Some(framed)) => {
            HookVerdict::Advise(format!("{said}\n{framed}"))
        }
        (spoken, _) => spoken,
    })
}

/// File what each detector said, so it speaks once, and fold the verdicts
/// into the hook's: a block first, then advice, then a release.
/// hook-rule: advice
fn speak(
    filing: &Filing<'_>,
    mut verdicts: Vec<Verdict>,
    observed: &Observed,
) -> Result<HookVerdict> {
    // A stop that is held says nothing of why it would pass: that is said at
    // the stop that does pass.
    if verdicts
        .iter()
        .any(|verdict| matches!(verdict.decision, Decision::BlockOnce(_)))
    {
        verdicts.retain(|verdict| !matches!(verdict.decision, Decision::Release(_)));
    }
    let mut blocks = Vec::new();
    let mut injects = Vec::new();
    let mut releases = Vec::new();
    for verdict in verdicts {
        // Only advice meant to repeat, as a lint of each delegation is, has no
        // scope; a hold without one would hold at every stop.
        let scope = match (verdict.scope.is_empty(), &verdict.decision) {
            (true, Decision::Inject(_)) => None,
            (true, _) => Some("session".to_owned()),
            (false, _) => Some(verdict.scope.clone()),
        };
        if let Some(scope) = scope {
            filing.file(
                format!("decision:{}:{scope}", detector_name(verdict.detector)),
                Observation::Decision {
                    detector: verdict.detector,
                    scope,
                },
            )?;
        }
        match verdict.decision {
            Decision::BlockOnce(text) => blocks.push(text),
            Decision::Release(text) => releases.push(text),
            Decision::Inject(text) if !matches!(observed, Observed::Stopped { .. }) => {
                injects.push(text);
            }
            Decision::Inject(_) | Decision::Allow => {}
        }
    }
    Ok(if !blocks.is_empty() {
        HookVerdict::Block(blocks.join("\n"))
    } else if !injects.is_empty() {
        HookVerdict::Advise(injects.join("\n"))
    } else if !releases.is_empty() {
        // A stop that passes, with what the user is waited for.
        HookVerdict::Release(releases.join("\n"))
    } else {
        HookVerdict::Allow
    })
}

fn detector_name(detector: Detector) -> String {
    serde_json::to_value(detector)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The committed policy of the checkout in `cwd` leaves hooks on, or says
/// nothing.
fn hooks_enabled(repositories: &dyn RepositoryProvider, cwd: &Path) -> bool {
    let Ok(repository) = repositories.open(cwd) else {
        return true;
    };
    let Ok(tree) = repository.tree("HEAD") else {
        return true;
    };
    crate::repository::policy_on_tree(repository.as_ref(), &tree, &[], &[])
        .map_or(true, |policy| policy.hooks.enabled)
}

/// What `haydn report` produced: record the tree it was produced for.
pub fn record_report(
    context: RunContext<'_>,
    run: &str,
    repo: Option<&str>,
    tree: Option<&str>,
) -> Result<()> {
    let tx = context.store.begin()?;
    let now = context.clock.now_ms();
    tx.save_session_event(&SessionRecord {
        key: format!("report:{now}"),
        session: String::new(),
        run_id: Some(run.to_owned()),
        event: Event {
            observation: Observation::Report,
            repo: repo.map(str::to_owned),
            tree: tree.map(str::to_owned),
            at_ms: now,
        },
    })?;
    tx.commit()
}

/// `haydn recall` ran in `repo`: the agent looked at the project's whole
/// record. It is filed under the run bound there, when one is, and under
/// the checkout, and the detector for "there is no record" reads it.
pub fn record_recall(context: RunContext<'_>, run: Option<&str>, repo: Option<&str>) -> Result<()> {
    if !context.store.exists() {
        return Ok(());
    }
    let tx = context.store.begin()?;
    let now = context.clock.now_ms();
    tx.save_session_event(&SessionRecord {
        key: format!("recall:{now}"),
        session: String::new(),
        run_id: run.map(str::to_owned),
        event: Event {
            observation: Observation::Recall,
            repo: repo.map(str::to_owned),
            tree: None,
            at_ms: now,
        },
    })?;
    tx.commit()
}

/// One entry of the run journal.
pub struct LogEntry {
    pub kind: EntryKind,
    /// The entry; a ruling has none, because its words are the user's.
    pub text: Option<String>,
    /// Why, for a decision.
    pub because: Option<String>,
    /// The alternative a decision did not take.
    pub instead: Option<String>,
    /// A label the run graph's slots and receipts name (ADR 0077).
    pub tag: Option<String>,
    /// The criterion a hypothesis expects to move.
    pub criterion: Option<String>,
    /// The hypothesis a decision keeps.
    pub hypothesis: Option<String>,
    /// Quote the user's last turn as a ruling.
    pub quote_last_user_turn: bool,
    /// Where a finding came from; a finding needs one (ADR 0080). A
    /// transcript source is `transcript:SESSION_ID`.
    pub source: Option<String>,
    /// The agent writing it: its entry renews the leases it holds (ADR 0097).
    pub agent: Option<String>,
}

/// Where an entry was filed.
#[derive(Debug, Serialize)]
pub struct Logged {
    pub recorded: bool,
    pub kind: &'static str,
    /// `run` when a run is bound, else `checkout`.
    pub filed_under: &'static str,
    pub run_id: Option<String>,
    /// The identifier a hypothesis was given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The user's words a ruling quotes, as recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quoted: Option<String>,
}

fn clean(text: &str, limit: usize) -> Option<String> {
    let text = text.trim();
    (!text.is_empty() && text.chars().count() <= limit && !text.chars().any(char::is_control))
        .then(|| text.to_owned())
}

/// Write `entry` to the journal of the run bound to `directory` or named,
/// else to the checkout's, where the session's stop detector reads it.
///
/// Haydn attaches the evidence of the moment itself: the working tree
/// (`working_tree` takes it), the commit at HEAD and the latest check on
/// that tree with its result. Nothing in `entry` can set any of it.
pub fn record_log(
    context: RunContext<'_>,
    directory: &Path,
    named: Option<String>,
    entry: LogEntry,
    working_tree: &dyn Fn(&Path) -> Option<String>,
) -> Result<Logged> {
    const LIMIT: &str = "an entry, its reason and its alternative each take 1 to 500 characters, without control characters";
    let kind = entry.kind;
    let optional = |value: Option<&str>| -> Result<Option<String>> {
        value
            .map(|value| clean(value, 500).ok_or(LIMIT))
            .transpose()
            .map_err(Into::into)
    };
    let because = optional(entry.because.as_deref())?;
    let instead = optional(entry.instead.as_deref())?;
    let tag = match entry.tag {
        Some(tag) if crate::graph::valid_tag(&tag) => Some(tag),
        Some(_) => {
            return Err("a tag is 1 to 128 letters, digits and . _ : -".into());
        }
        None => None,
    };
    let criterion = optional(entry.criterion.as_deref())?;
    let hypothesis = optional(entry.hypothesis.as_deref())?;
    if kind == EntryKind::Ruling {
        if entry.text.is_some() || !entry.quote_last_user_turn {
            return Err("a ruling is the user's own words: use `--kind ruling --quote-last-user-turn` without text, and Haydn copies the user's last turn from the hook record".into());
        }
    } else if entry.quote_last_user_turn {
        return Err("`--quote-last-user-turn` applies to `--kind ruling`".into());
    }
    let text = match (&entry.text, kind) {
        (_, EntryKind::Ruling) => None,
        (Some(text), _) => Some(clean(text, 500).ok_or(LIMIT)?),
        (None, _) => return Err("an entry needs its text".into()),
    };
    if kind == EntryKind::Decision && because.is_none() {
        return Err("a decision needs its reason: add `--because \"why\"`".into());
    }
    if !matches!(kind, EntryKind::Decision) && (because.is_some() || instead.is_some()) {
        return Err("`--because` and `--instead` apply to `--kind decision`".into());
    }
    if kind != EntryKind::Decision && hypothesis.is_some() {
        return Err("`--hypothesis` applies to `--kind decision`".into());
    }
    if kind != EntryKind::Hypothesis && criterion.is_some() {
        return Err("`--criterion` applies to `--kind hypothesis`".into());
    }
    let repository = context.repositories.open(directory).ok();
    let source = match (entry.kind, entry.source.as_deref()) {
        (EntryKind::Finding, None) => {
            return Err(format!(
                "a finding needs its source: add `--source SRC`, where SRC is {}",
                crate::research::SHAPES
            )
            .into());
        }
        (EntryKind::Finding, Some(source)) => Some(match &repository {
            Some(repository) => crate::research::check(repository.as_ref(), source)?,
            None => match crate::research::parse(source)? {
                crate::research::Source::Commit(_) | crate::research::Source::Line { .. } => {
                    return Err(format!(
                        "the source {source:?} names this repository, which could not be opened here"
                    )
                    .into());
                }
                _ => source.to_owned(),
            },
        }),
        (_, Some(_)) => return Err("`--source` applies to `--kind finding`".into()),
        (_, None) => None,
    };
    let repo = repository
        .as_ref()
        .map(|repository| repository.root().to_string_lossy().into_owned());
    let run = match named {
        Some(run) => Some(run),
        None if context.store.exists() => {
            super::porcelain::current_run(context, directory, None).ok()
        }
        None => None,
    };
    let needs_run = matches!(kind, EntryKind::Hypothesis | EntryKind::Ruling)
        || (kind == EntryKind::Decision && hypothesis.is_some());
    if needs_run && run.is_none() {
        return Err("a hypothesis, a ruling and a decision that keeps a hypothesis belong to a run; open one with `start`".into());
    }
    let tx = context.store.begin()?;
    let mut loaded = None;
    if let Some(id) = &run {
        loaded = Some(load_run(tx.as_ref(), id)?.ok_or("unknown run")?);
    }
    let tree = repository
        .as_ref()
        .and_then(|repository| working_tree(repository.root()));
    let commit = repository
        .as_ref()
        .and_then(|repository| repository.head().ok().flatten());
    let attached = super::trail::attach(loaded.as_ref(), commit, tree.as_deref());
    let now = context.clock.now_ms();
    let mut id = None;
    let mut quoted = None;
    let (key, observation) = match kind {
        EntryKind::Hypothesis => {
            let run = loaded.as_ref().expect("a run is required above");
            if let Some(name) = &criterion
                && super::criteria::check_of(run, name).is_none()
            {
                return Err(format!(
                    "{name} is not an open criterion with a check; add it with `criterion add`"
                )
                .into());
            }
            if tree.is_none() {
                return Err(
                    "the working tree could not be read, so the hypothesis has no starting point"
                        .into(),
                );
            }
            let (held, _) = super::hypotheses::recorded(tx.as_ref(), &run.id)?;
            let name = format!("H{}", held.len() + 1);
            id = Some(name.clone());
            (
                format!("hypothesis:{name}"),
                Observation::Hypothesis {
                    id: name,
                    text: text.clone().unwrap_or_default(),
                    criterion,
                    attempts: Some(u32::try_from(run.attempts.len()).unwrap_or(u32::MAX)),
                },
            )
        }
        EntryKind::Ruling => {
            let run = loaded.as_ref().expect("a run is required above");
            let (text, at_ms) = super::rulings::last_turn(tx.as_ref(), &run.id)?;
            quoted = Some(text.clone());
            (
                format!("ruling:{}:{}", at_ms, tag.as_deref().unwrap_or_default()),
                Observation::Ruling {
                    text,
                    source: RulingSource::Marked,
                    asked: None,
                    tag,
                },
            )
        }
        _ => {
            if let (Some(name), Some(run)) = (&hypothesis, &loaded) {
                let (held, _) = super::hypotheses::recorded(tx.as_ref(), &run.id)?;
                if !held.iter().any(|known| &known.id == name) {
                    return Err(format!("the run has no hypothesis {name}").into());
                }
            }
            let text = text.clone().unwrap_or_default();
            (
                format!(
                    "journal:{}:{}:{}:{text}:{}",
                    kind.as_str(),
                    run.as_deref().or(repo.as_deref()).unwrap_or_default(),
                    tag.as_deref().unwrap_or_default(),
                    source.as_deref().unwrap_or_default()
                ),
                Observation::Journal {
                    entry: kind,
                    text,
                    because,
                    instead,
                    source,
                    attached,
                    tag,
                    hypothesis,
                },
            )
        }
    };
    let renewing = repo.clone();
    tx.save_session_event(&SessionRecord {
        key,
        session: String::new(),
        run_id: run.clone(),
        event: Event {
            observation,
            repo,
            tree,
            at_ms: now,
        },
    })?;
    // A decision that names the property of a counterexample criterion
    // waiting for one retires it (ADR 0087).
    if let (Some(id), EntryKind::Decision) = (&run, entry.kind)
        && let Some(mut state) = super::load_run(tx.as_ref(), id)?
    {
        let now = context.clock.now_ms();
        let found = [super::properties::Decision {
            text: entry.text.clone().unwrap_or_default(),
            because: entry.because.clone(),
            at_ms: now,
        }];
        if super::properties::decide(&mut state, &found) > 0 {
            record_run(
                tx.as_ref(),
                context.clock,
                &mut state,
                "counterexample_decided",
            )?;
        }
    }
    if let (Some(agent), Some(held)) = (entry.agent.as_deref(), loaded.as_ref()) {
        super::graph::renew_for(
            tx.as_ref(),
            held,
            agent,
            "journal",
            renewing.as_deref(),
            now,
        )?;
    }
    tx.commit()?;
    Ok(Logged {
        recorded: true,
        kind: kind.as_str(),
        filed_under: if run.is_some() { "run" } else { "checkout" },
        run_id: run,
        id,
        quoted,
    })
}

/// What the store says, which can confirm a summary taken from a transcript:
/// the findings with another source and the user's rulings.
fn confirming(events: &[SessionRecord]) -> Vec<String> {
    events
        .iter()
        .filter_map(|record| match &record.event.observation {
            Observation::Journal {
                entry: EntryKind::Finding,
                text,
                source: Some(source),
                ..
            } if crate::recall::transcript_session(source).is_none() => Some(text.clone()),
            Observation::Ruling { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// A summary an agent took from a transcript is never presented as a fact:
/// its line says so until a record or a commit confirms it.
fn summary_label(
    source: Option<&str>,
    text: &str,
    store: &[String],
    names_a_commit: &dyn Fn(&str) -> bool,
) -> String {
    source
        .filter(|source| crate::recall::transcript_session(source).is_some())
        .filter(|_| !crate::recall::confirmed(text, store, names_a_commit))
        .map_or_else(String::new, |source| {
            format!(" ({}; {source})", crate::recall::UNVERIFIED)
        })
}

/// The report's sections for a run's journal, empty when it has no
/// entries: decisions made without asking, with their reason and the
/// alternative not taken, then notes and findings.
pub(super) fn journal(
    records: &dyn Records,
    run: &str,
    repository: Option<&dyn RepositoryView>,
) -> Result<String> {
    use std::fmt::Write as _;
    let (mut decided, mut others) = (String::new(), String::new());
    let events = records.session_events(None, Some(run), None)?;
    let store = confirming(&events);
    let names_a_commit = |word: &str| repository.is_some_and(|view| view.commit(word).is_ok());
    for record in events {
        let Observation::Journal {
            entry: kind,
            text,
            because,
            instead,
            hypothesis,
            source,
            ..
        } = record.event.observation
        else {
            continue;
        };
        if record.run_id.as_deref() != Some(run) {
            continue;
        }
        if kind == EntryKind::Decision {
            let because = because.unwrap_or_default();
            let instead =
                instead.map_or_else(String::new, |other| format!(" Instead of: {other}."));
            let keeps = hypothesis.map_or_else(String::new, |id| format!(" Keeps {id}."));
            writeln!(
                decided,
                "- {text} — because {}.{instead}{keeps}",
                because.trim_end_matches('.')
            )?;
        } else if kind == EntryKind::Finding && source.is_some() {
            // Listed under "Researched", ahead of what improved.
        } else {
            let label = summary_label(source.as_deref(), &text, &store, &names_a_commit);
            writeln!(others, "- {}: {text}{label}", kind.as_str())?;
        }
    }
    let mut out = String::new();
    if !decided.is_empty() {
        write!(out, "\n## Decided without asking\n\n{decided}")?;
    }
    if !others.is_empty() {
        write!(out, "\n## Journal\n\n{others}")?;
    }
    let approved = super::chat_approval::used_for(records, run)?;
    if !approved.is_empty() {
        write!(out, "\n## Approved in chat\n\n")?;
        for request in approved {
            writeln!(out, "- {} (request {})", request.headline(), request.id)?;
        }
    }
    Ok(out)
}

/// A finding with the source it names.
pub(super) struct Researched {
    pub text: String,
    pub source: String,
    pub at_ms: u64,
}

/// The findings with a source that belong to the run: those logged under it
/// and those logged at its checkout, which research before the run opened
/// leaves there. Oldest first.
pub(super) fn researched(records: &dyn Records, run: &Run) -> Result<Vec<Researched>> {
    let mut found = Vec::new();
    let repository = run.repository.to_string_lossy();
    for record in records.session_events(None, Some(&run.id), Some(&repository))? {
        if record.run_id.as_deref().is_some_and(|id| id != run.id) {
            continue;
        }
        if let Observation::Journal {
            entry: EntryKind::Finding,
            text,
            source: Some(source),
            ..
        } = record.event.observation
        {
            found.push(Researched {
                text,
                source,
                at_ms: record.event.at_ms,
            });
        }
    }
    Ok(found)
}

/// The report's "Researched" section: what was found before acting, and
/// where it came from. Empty when nothing was recorded.
pub(super) fn researched_text(
    records: &dyn Records,
    run: &Run,
    repository: Option<&dyn RepositoryView>,
) -> Result<String> {
    use std::fmt::Write as _;
    let found = researched(records, run)?;
    if found.is_empty() {
        return Ok(String::new());
    }
    let store = confirming(&records.session_events(None, Some(&run.id), None)?);
    let names_a_commit = |word: &str| repository.is_some_and(|view| view.commit(word).is_ok());
    let mut out = String::from("## Researched\n\n");
    for finding in found {
        // A transcript's source is the label already; the line adds what it is.
        let shown = match summary_label(
            Some(&finding.source),
            &finding.text,
            &store,
            &names_a_commit,
        ) {
            label if label.is_empty() => format!("{} — {}", finding.text, finding.source),
            _ => format!(
                "{} — {}; {}",
                finding.text,
                finding.source,
                crate::recall::UNVERIFIED
            ),
        };
        writeln!(out, "- {shown}")?;
    }
    out.push('\n');
    Ok(out)
}

/// What a starting session is told that it was not already told in this
/// session (ADR 0081). A message is kept once said, so a session that
/// resumes or restarts is not given the same words twice. A session the
/// host has just compacted lost them from its context, so it hears them
/// again. Without a session identifier nothing is known, so nothing is held back.
pub(super) fn fresh_advice(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    cwd: &Path,
    session: Option<&str>,
    compacted: bool,
    messages: Vec<String>,
) -> Result<Vec<String>> {
    let Some(session) = session.filter(|_| !messages.is_empty() && store.exists()) else {
        return Ok(messages);
    };
    let repo = repositories
        .open(cwd)
        .ok()
        .map(|repository| repository.root().to_string_lossy().into_owned());
    let tx = store.begin()?;
    let events = session_events(tx.as_ref(), session, None, repo.as_deref())?;
    let filing = Filing {
        tx: tx.as_ref(),
        session,
        run: None,
        repo: repo.as_deref(),
        tree: None,
        at_ms: clock.now_ms(),
    };
    let mut fresh = Vec::new();
    for message in messages {
        if !compacted && detect::already_told(&events, &message) {
            continue;
        }
        let scope = detect::advice_scope(&message);
        filing.file(
            format!(
                "decision:{}:{scope}",
                detector_name(Detector::SessionAdvice)
            ),
            Observation::Decision {
                detector: Detector::SessionAdvice,
                scope,
            },
        )?;
        fresh.push(message);
    }
    tx.commit()?;
    Ok(fresh)
}

/// What a starting session still owes: reminders a stop left behind, each
/// delivered once.
pub(super) fn start_reminders(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    cwd: &Path,
    session: Option<&str>,
) -> Result<Vec<String>> {
    let Some(session) = session else {
        return Ok(Vec::new());
    };
    let repo = repositories
        .open(cwd)
        .ok()
        .map(|repository| repository.root().to_string_lossy().into_owned());
    let pending = |records: &dyn Records| -> Result<Vec<Verdict>> {
        Ok(detect::pending_reminders(&session_events(
            records,
            session,
            None,
            repo.as_deref(),
        )?))
    };
    if pending(store.read()?.as_ref())?.is_empty() {
        return Ok(Vec::new());
    }
    let tx = store.begin()?;
    let filing = Filing {
        tx: tx.as_ref(),
        session,
        run: None,
        repo: repo.as_deref(),
        tree: None,
        at_ms: clock.now_ms(),
    };
    let mut said = Vec::new();
    for verdict in pending(tx.as_ref())? {
        filing.file(
            format!(
                "decision:{}:{}",
                detector_name(verdict.detector),
                verdict.scope
            ),
            Observation::Decision {
                detector: verdict.detector,
                scope: verdict.scope.clone(),
            },
        )?;
        if let Decision::Inject(text) = verdict.decision {
            said.push(text);
        }
    }
    tx.commit()?;
    Ok(said)
}

/// An announcement of reported replies stays good this long.
const ANSWERS_MS: u64 = 7 * 24 * 60 * 60 * 1000;

/// Record that a host session in `cwd`'s checkout reports the user's
/// replies, so a command run there can ask for an approval in the chat.
pub(super) fn announce_answers(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    cwd: &Path,
    session: Option<&str>,
) -> Result<()> {
    let Some(root) = repositories
        .locate(cwd)
        .map(|located| located.root)
        .or_else(|| {
            repositories
                .open(cwd)
                .ok()
                .map(|view| view.root().to_path_buf())
        })
    else {
        return Ok(());
    };
    let now = clock.now_ms();
    let tx = store.begin()?;
    tx.save_session_event(&SessionRecord {
        key: format!("answers:{}", session.unwrap_or("-")),
        session: String::new(),
        run_id: None,
        event: Event {
            observation: Observation::Answers,
            repo: Some(root.to_string_lossy().into_owned()),
            tree: None,
            at_ms: now,
        },
    })?;
    tx.commit()
}

/// Whether a host announced, recently, that sessions in `cwd`'s checkout
/// report the user's replies.
pub fn answers_reported(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    cwd: &Path,
) -> bool {
    let Some(root) = repositories
        .locate(cwd)
        .map(|located| located.root)
        .or_else(|| {
            repositories
                .open(cwd)
                .ok()
                .map(|view| view.root().to_path_buf())
        })
    else {
        return false;
    };
    let repo = root.to_string_lossy().into_owned();
    let now = clock.now_ms();
    records
        .session_events(None, None, Some(&repo))
        .is_ok_and(|events| {
            events.iter().any(|record| {
                matches!(record.event.observation, Observation::Answers)
                    && record.event.at_ms.saturating_add(ANSWERS_MS) > now
            })
        })
}

/// Record the model a session runs, which tells model families apart for
/// an independent review. Recorded once per session and model.
pub(super) fn record_model(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    cwd: &Path,
    session: &str,
    model: &str,
) -> Result<()> {
    let model: String = model
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    if model.is_empty() {
        return Ok(());
    }
    let repo = repositories
        .locate(cwd)
        .map(|located| located.root)
        .or_else(|| {
            repositories
                .open(cwd)
                .ok()
                .map(|view| view.root().to_path_buf())
        })
        .map(|root| root.to_string_lossy().into_owned());
    let tx = store.begin()?;
    tx.save_session_event(&SessionRecord {
        key: format!("model:{model}"),
        session: session.to_owned(),
        run_id: None,
        event: Event {
            observation: Observation::Model { model },
            repo,
            tree: None,
            at_ms: clock.now_ms(),
        },
    })?;
    tx.commit()
}
