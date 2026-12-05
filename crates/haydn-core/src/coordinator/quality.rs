//! Test strength across runs (ADR 0099): the mutation history of a project,
//! its sticky survivors and their triage, the adapter shell's application
//! check, and rejected attempts kept as git bundles.
//!
//! Mutation results and resolutions are records of the project in the run
//! store, under the project's key, so a survivor stays open in the next run.
//! Bundles are artifacts of the run, so the store's retention applies.

use std::collections::BTreeMap;

use super::ports::{ArtifactStore, SessionRecord};
use super::*;
use crate::detect::EntryKind as Entry_;
use crate::detect::{Event, Observation};
use crate::quality::{self, Bundle, Decision, Mutation, Resolved, Standing, Survivor, standing};
use crate::reports::lines;

/// The run's `[mutants]` and `[quality]` policy.
pub fn policy(context: RunContext<'_>, run_id: &str) -> Result<quality::Policy> {
    let records = context.store.read()?;
    Ok(load_run(records.as_ref(), run_id)?
        .ok_or("unknown run")?
        .quality)
}

/// The verifier and examples of an open criterion that carries examples.
pub fn criterion_examples(
    context: RunContext<'_>,
    run_id: &str,
    criterion: &str,
) -> Result<Option<(String, quality::Examples)>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    Ok(run
        .criteria
        .iter()
        .filter(|found| found.id == criterion && found.dropped.is_none())
        .find_map(|found| match &found.proof {
            Proof::Check {
                verifier,
                examples: Some(examples),
                ..
            } => Some((verifier.clone(), examples.clone())),
            _ => None,
        }))
}

/// The verifier name under which the operator waives a survivor, as for a
/// report verifier's debt.
pub const WAIVER_VERIFIER: &str = "mutants";

/// An open survivor as `mutants`, `report` and delivery list it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OpenSurvivor {
    pub id: String,
    pub path: String,
    /// The lines of its region on the candidate.
    pub region: Option<(u32, u32)>,
    pub operator: String,
    pub before: String,
    pub after: String,
    pub first_run: String,
    /// How many `mutants` results it survived.
    pub seen: usize,
    /// The operator excused it for this run.
    pub waived: bool,
    /// How to resolve it, in one line.
    pub resolve: String,
}

/// What a project's survivors stand at on one candidate.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct Survey {
    /// Open survivors whose region meets the lines the change touches.
    pub open_in_change: Vec<OpenSurvivor>,
    /// Open survivors of the project elsewhere.
    pub open_elsewhere: usize,
    /// Survivors this call closed.
    pub resolved: Vec<Resolved>,
}

enum Stored {
    Mutation(Mutation),
    Resolved(Resolved),
}

fn stored(records: &dyn Records, project: &str) -> Result<Vec<Stored>> {
    Ok(records
        .session_events(None, None, Some(project))?
        .into_iter()
        .filter_map(|record| match record.event.observation {
            Observation::Mutation { result } => Some(Stored::Mutation(result)),
            Observation::SurvivorResolved { resolved } => Some(Stored::Resolved(resolved)),
            _ => None,
        })
        .collect())
}

fn entries(history: &[Stored]) -> Vec<quality::Entry<'_>> {
    history
        .iter()
        .map(|item| match item {
            Stored::Mutation(result) => quality::Entry::Mutation(result),
            Stored::Resolved(resolved) => quality::Entry::Resolved(resolved),
        })
        .collect()
}

/// The decisions the run's journal holds.
fn decisions(records: &dyn Records, run: &str) -> Result<Vec<(String, Option<String>)>> {
    Ok(records
        .session_events(None, Some(run), None)?
        .into_iter()
        .filter(|record| record.run_id.as_deref() == Some(run))
        .filter_map(|record| match record.event.observation {
            Observation::Journal {
                entry: Entry_::Decision,
                text,
                because,
                ..
            } => Some((text, because)),
            _ => None,
        })
        .collect())
}

/// The candidate's files, read when asked.
struct Candidate<'a> {
    view: &'a dyn RepositoryView,
    files: BTreeMap<String, String>,
}

impl<'a> Candidate<'a> {
    fn new(view: &'a dyn RepositoryView, tree: &str) -> Result<Self> {
        let files = view
            .entries(tree)?
            .into_iter()
            .filter(|entry| entry.is_regular())
            .map(|entry| (entry.path, entry.object))
            .collect();
        Ok(Self { view, files })
    }

    fn region(&self, survivor: &Survivor) -> Option<(u32, u32)> {
        let object = self.files.get(&survivor.path)?;
        let bytes = self.view.blob(object, 1024 * 1024).ok()?;
        let text = String::from_utf8(bytes).ok()?;
        quality::locate(&text, &survivor.anchor, survivor.anchor_lines)
    }
}

struct Evaluated {
    standings: Vec<Standing>,
    resolved: Vec<Resolved>,
}

/// Fold the project's history (and `extra`, a result not yet kept), close
/// what a decision of this run declares equivalent and what the candidate
/// deleted, and say what stands.
fn evaluate(
    records: &dyn Records,
    project: &str,
    run: &str,
    candidate: &Candidate<'_>,
    extra: Option<&Mutation>,
) -> Result<Evaluated> {
    let mut history = stored(records, project)?;
    // Survivors this result kills close by the mutation itself; they are
    // named in the outcome, never stored a second time.
    let killed: Vec<Resolved> = extra
        .map(|extra| {
            standing(&entries(&history))
                .into_iter()
                .filter(|held| held.resolved.is_none() && extra.killed.contains(&held.survivor.id))
                .map(|held| Resolved {
                    id: held.survivor.id,
                    how: quality::Resolution::Killed,
                    run: extra.run.clone(),
                    reason: None,
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some(extra) = extra {
        history.push(Stored::Mutation(extra.clone()));
    }
    let open: Vec<Survivor> = standing(&entries(&history))
        .into_iter()
        .filter(|held| held.resolved.is_none())
        .map(|held| held.survivor)
        .collect();
    let held = decisions(records, run)?;
    let named: Vec<Decision<'_>> = held
        .iter()
        .map(|(text, because)| Decision {
            text,
            because: because.as_deref(),
            run,
        })
        .collect();
    let mut resolved = quality::equivalents(&open.iter().collect::<Vec<_>>(), &named);
    let still: Vec<&Survivor> = open
        .iter()
        .filter(|survivor| resolved.iter().all(|done| done.id != survivor.id))
        .collect();
    resolved.extend(quality::deleted(&still, run, |survivor| {
        candidate.region(survivor).is_some()
    }));
    for item in &resolved {
        history.push(Stored::Resolved(item.clone()));
    }
    resolved.extend(killed);
    Ok(Evaluated {
        standings: standing(&entries(&history)),
        resolved,
    })
}

fn survey_of(
    evaluated: Evaluated,
    run: &Run,
    candidate: &Candidate<'_>,
    changed: &lines::Changed,
) -> Survey {
    let mut survey = Survey {
        resolved: evaluated.resolved,
        ..Survey::default()
    };
    for held in evaluated
        .standings
        .into_iter()
        .filter(|held| held.resolved.is_none())
    {
        let region = candidate.region(&held.survivor);
        let touches = region.is_some_and(|(from, to)| {
            changed
                .get(&held.survivor.path)
                .is_some_and(|ranges| lines::intersects(ranges, from, to))
        });
        if !touches {
            survey.open_elsewhere += 1;
            continue;
        }
        let waived = run
            .report_waivers
            .iter()
            .any(|waiver| waiver.verifier == WAIVER_VERIFIER && waiver.debt == held.survivor.id);
        survey.open_in_change.push(OpenSurvivor {
            resolve: format!(
                "add a case that fails on {} → {}, or `haydn log --kind decision \"{} cannot be told apart\" --because WHY`, or delete the dead code",
                held.survivor.before, held.survivor.after, held.survivor.id
            ),
            id: held.survivor.id,
            path: held.survivor.path,
            region,
            operator: held.survivor.operator,
            before: held.survivor.before,
            after: held.survivor.after,
            first_run: held.first_run,
            seen: held.seen,
            waived,
        });
    }
    survey
}

/// Keep a `mutants` result for the run and its project, close what it
/// killed, what a decision declared equivalent and what was deleted, and say
/// which survivors stand. `None` when the repository has no project key.
pub fn record_mutation(
    context: RunContext<'_>,
    run_id: &str,
    base: &str,
    candidate: &str,
    result: Mutation,
) -> Result<Option<Survey>> {
    let tx = context.store.begin()?;
    let run = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    let view = repository_for_run(context.repositories, &run)?;
    let Some(project) = view.project_key() else {
        return Ok(None);
    };
    let candidate = view.tree(candidate)?;
    let candidate = candidate.as_str();
    let base = view.tree(base)?;
    let base = base.as_str();
    let files = Candidate::new(view.as_ref(), candidate)?;
    let evaluated = evaluate(tx.as_ref(), &project, run_id, &files, Some(&result))?;
    let now = context.clock.now_ms();
    let held = stored(tx.as_ref(), &project)?.len();
    let save = |key: String, observation: Observation| -> Result<()> {
        tx.save_session_event(&SessionRecord {
            key,
            session: String::new(),
            run_id: None,
            event: Event {
                observation,
                repo: Some(project.clone()),
                tree: Some(candidate.to_owned()),
                at_ms: now,
            },
        })?;
        Ok(())
    };
    save(
        format!("mutation:{run_id}:{held}"),
        Observation::Mutation { result },
    )?;
    for (at, resolved) in evaluated.resolved.iter().enumerate() {
        save(
            format!(
                "resolved:{}:{}:{held}:{at}",
                resolved.id,
                resolved.how.as_str()
            ),
            Observation::SurvivorResolved {
                resolved: resolved.clone(),
            },
        )?;
    }
    let changed = lines::between(view.as_ref(), base, candidate)?;
    let survey = survey_of(evaluated, &run, &files, &changed);
    tx.commit()?;
    Ok(Some(survey))
}

/// The open survivors of the run's project that touch `subject`, without
/// recording anything.
pub(super) fn survey(
    records: &dyn Records,
    view: &dyn RepositoryView,
    run: &Run,
    subject: &str,
) -> Result<Option<Survey>> {
    let Some(project) = view.project_key() else {
        return Ok(None);
    };
    let files = Candidate::new(view, subject)?;
    let evaluated = evaluate(records, &project, &run.id, &files, None)?;
    let changed = lines::between(view, &run.baseline, subject)?;
    Ok(Some(survey_of(evaluated, run, &files, &changed)))
}

/// Whether a criterion of the run is proved by an application check: a
/// verifier that runs the real artifact as a driver lever does.
pub(super) fn has_application_check(run: &Run) -> bool {
    run.criteria
        .iter()
        .filter(|criterion| criterion.dropped.is_none())
        .filter_map(|criterion| match &criterion.proof {
            Proof::Check { verifier, .. } => Some(verifier.as_str()),
            _ => None,
        })
        .any(|verifier| {
            run.bindings.iter().any(|binding| {
                binding.id == verifier
                    && binding
                        .lever
                        .as_ref()
                        .is_some_and(|lever| lever.kind == crate::levers::Kind::Driver)
            })
        })
}

/// What delivery adds: the open survivors in the change, and the blockers
/// the run's policy turns them and the adapter shell into.
pub(super) struct Findings {
    pub survivors: Vec<OpenSurvivor>,
    /// (requirement, reason, hint)
    pub blockers: Vec<(String, &'static str, String)>,
}

pub(super) const ADAPTER_UNCHECKED: &str = "adapter_unchecked";
pub(super) const SURVIVORS_OPEN: &str = "mutation_survivors_open";

pub(super) fn delivery(
    records: &dyn Records,
    view: &dyn RepositoryView,
    run: &Run,
    subject: &str,
) -> Result<Findings> {
    let mut found = Findings {
        survivors: Vec::new(),
        blockers: Vec::new(),
    };
    if !run.quality.adapters.is_empty() {
        let changed: Vec<String> = view
            .changes(&run.baseline, subject)?
            .into_iter()
            .map(|change| change.path)
            .collect();
        let gap = quality::adapter_gap(
            &run.quality,
            changed.iter().map(String::as_str),
            has_application_check(run),
        );
        if !gap.is_empty() {
            found.blockers.push((
                "application_check".to_owned(),
                ADAPTER_UNCHECKED,
                format!(
                    "the change touches adapter paths ({}) and no criterion of the run is proved by an application check; add a criterion whose verifier declares `lever = {{ kind = \"driver\", ... }}` and runs the real artifact",
                    gap.join(", ")
                ),
            ));
        }
    }
    if let Some(survey) = survey(records, view, run, subject)? {
        let owed = survey
            .open_in_change
            .iter()
            .filter(|held| !held.waived)
            .count();
        if let Some(allowed) = run.report_bars.survivors()
            && owed > allowed
        {
            found.blockers.push((
                "survivors".to_owned(),
                SURVIVORS_OPEN,
                format!(
                    "{owed} open mutation survivors touch the change (the bar allows {allowed}): {}; add a case, declare each equivalent with `haydn log --kind decision`, delete the dead code, or run `haydn criterion waive --verifier {WAIVER_VERIFIER} --debt ID --reason WHY`, which the user confirms in the chat",
                    survey
                        .open_in_change
                        .iter()
                        .filter(|held| !held.waived)
                        .map(|held| held.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
        found.survivors = survey.open_in_change;
    }
    Ok(found)
}

/// The open survivors that touch `subject`, for `haydn report`; empty when
/// none do.
pub(super) fn report_text(
    records: &dyn Records,
    view: &dyn RepositoryView,
    run: &Run,
    subject: &str,
) -> String {
    let Ok(Some(survey)) = survey(records, view, run, subject) else {
        return String::new();
    };
    if survey.open_in_change.is_empty() {
        return String::new();
    }
    let mut text = String::from("## Open mutation survivors\n\n");
    for held in &survey.open_in_change {
        text.push_str(&format!(
            "- `{}` {}: `{}` → `{}` ({}, survived {} result{}{})\n",
            held.id,
            held.path,
            held.before,
            held.after,
            held.operator,
            held.seen,
            if held.seen == 1 { "" } else { "s" },
            if held.waived { ", waived" } else { "" }
        ));
    }
    text.push_str("\nResolve each: add a case, declare it equivalent with `haydn log --kind decision`, or delete the dead code.\n\n");
    text
}

/// An open survivor of the run's project as a debt the operator may waive.
pub(super) fn survivor_debt(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    run: &Run,
    id: &str,
) -> Result<Option<crate::reports::Debt>> {
    Ok(
        open_survivor(records, repositories, run, id)?.map(|survivor| crate::reports::Debt {
            id: survivor.id,
            unit: survivor.path,
            detail: format!("{} → {}", survivor.before, survivor.after),
            value: "open".to_owned(),
        }),
    )
}

fn open_survivor(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    run: &Run,
    id: &str,
) -> Result<Option<Survivor>> {
    let view = repository_for_run(repositories, run)?;
    let Some(project) = view.project_key() else {
        return Ok(None);
    };
    let history = stored(records, &project)?;
    Ok(standing(&entries(&history))
        .into_iter()
        .find(|held| held.resolved.is_none() && held.survivor.id == id)
        .map(|held| held.survivor))
}

// ---------------------------------------------------------------------
// Rejected attempts

/// An attempt Haydn rejected whose commits are not bundled yet.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Rejection {
    pub subject: String,
    pub branch: String,
    pub target_ref: String,
    pub reason: String,
}

/// Assignments that were retired, and every arena arm that lost, with a
/// work branch and no bundle yet.
pub fn unbundled(context: RunContext<'_>, run_id: &str) -> Result<Vec<Rejection>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    Ok(run
        .assignments
        .iter()
        .filter_map(|assignment| {
            let assignments::AssignmentState::Retired { reason } = &assignment.state else {
                return None;
            };
            let subject = match &assignment.arm {
                Some(arm) => format!("arm:{}/{}", arm.experiment_id, arm.arm),
                None => format!("assignment:{}", assignment.id),
            };
            let branch = assignment.work_branch.clone()?;
            run.bundles
                .iter()
                .all(|bundle| bundle.subject != subject)
                .then(|| Rejection {
                    subject,
                    branch,
                    target_ref: assignment.target_ref.clone(),
                    reason: reason.clone(),
                })
        })
        .collect())
}

/// The reason a graph node ended, for its bundle.
pub fn node_end(context: RunContext<'_>, run_id: &str, node: &str) -> Result<Option<String>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    Ok(run
        .graph
        .iter()
        .find(|found| found.id == node)
        .and_then(|found| match &found.progress {
            crate::graph::Progress::Failed { reason }
            | crate::graph::Progress::Retired { reason, .. } => Some(reason.clone()),
            _ => None,
        }))
}

/// The delivery target of the run, the base of its rejected attempts.
pub fn target_of(context: RunContext<'_>, run_id: &str) -> Result<Option<String>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    Ok(run.delivery_policy.map(|policy| policy.target_ref))
}

/// What a bundle holds: the attempt it saves and why it was rejected.
#[derive(Clone, Copy)]
pub struct Rejected<'a> {
    /// `node:ID`, `assignment:ID` or `arm:ARENA/ARM`.
    pub subject: &'a str,
    pub base: &'a str,
    pub head: &'a str,
    pub reason: &'a str,
}

/// Keep a rejected attempt's bundle in the store and link it from the run.
/// The bytes are an artifact of the run, so the store's retention applies.
pub fn link_bundle(
    context: RunContext<'_>,
    artifacts: &dyn ArtifactStore,
    run_id: &str,
    rejected: &Rejected<'_>,
    bytes: &[u8],
) -> Result<Bundle> {
    let Rejected {
        subject,
        base,
        head,
        reason,
    } = *rejected;
    const LIMIT: usize = 256 * 1024 * 1024;
    if bytes.len() > LIMIT {
        return Err("the bundle is larger than 256 MiB".into());
    }
    let digest = crate::artifacts::digest(bytes);
    let tx = context.store.begin()?;
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    if let Some(known) = run
        .bundles
        .iter()
        .find(|bundle| bundle.subject == subject && bundle.head == head)
    {
        return Ok(known.clone());
    }
    let now = context.clock.now_ms();
    artifacts.put(&digest, bytes)?;
    tx.save_artifact(
        &crate::artifacts::ArtifactRecord {
            digest: digest.clone(),
            size: u64::try_from(bytes.len())?,
            media_type: "application/x-git-bundle".to_owned(),
            producer: "haydn".to_owned(),
            published_ms: now,
        },
        &crate::artifacts::ArtifactReference {
            run_id: run_id.to_owned(),
            role: crate::artifacts::Role::Bundle,
            attempt_id: Some(subject.to_owned()),
            preview_id: None,
            digest: digest.clone(),
        },
    )?;
    let bundle = Bundle {
        subject: subject.to_owned(),
        digest,
        size: u64::try_from(bytes.len())?,
        base: base.to_owned(),
        head: head.to_owned(),
        reason: reason.chars().take(500).collect(),
        created_ms: now,
    };
    run.bundles.push(bundle.clone());
    record_run(tx.as_ref(), context.clock, &mut run, "attempt_bundled")?;
    tx.commit()?;
    Ok(bundle)
}

/// A run's bundles, oldest first.
pub fn bundles(context: RunContext<'_>, run_id: &str) -> Result<Vec<Bundle>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    Ok(run.bundles)
}
