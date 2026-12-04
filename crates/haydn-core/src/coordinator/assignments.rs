//! Parallel work assignments and their guarded integration (ADR 0013,
//! ADR 0028). An assignment declares the paths and shared resources it
//! writes and the assignments whose results it consumes. Admission keeps
//! overlapping writes apart; integration moves the target ref only from
//! the commit it checked, under the run's writer boundary.

use super::experiments::ArmRef;
use super::ports::Refs;
use super::*;

const MAX_ITEMS: usize = 64;

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct WorkAssignment {
    pub id: String,
    /// The task revision the assignment was admitted under.
    pub task_revision: u32,
    pub target_ref: String,
    /// The branch the assignment is worked on, usually in its own worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_branch: Option<String>,
    /// Repository paths the assignment may change.
    pub writes: Vec<String>,
    /// Path globs the assignment reads. It waits for active assignments
    /// that write them (ADR 0077).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    /// Shared mutable resources, such as fixtures or generated outputs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<String>,
    /// Assignments whose integrated results this one consumes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prerequisites: Vec<String>,
    /// Active assignments found to change the same paths after admission.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
    /// The arena arm this assignment competes as (ADR 0073).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arm: Option<ArmRef>,
    pub state: AssignmentState,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(super) enum AssignmentState {
    Active,
    Integrated {
        commit: String,
        /// The target commit the swap replaced; `None` when the target
        /// already named the commit.
        previous: Option<String>,
        /// How many attempts the run held when it integrated: the run's
        /// own clock, which orders integrations against checks.
        #[serde(default)]
        attempts: u32,
    },
    /// A retired assignment cannot integrate.
    Retired {
        reason: String,
    },
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct AssignmentDecision {
    pub run_id: String,
    pub assignment_id: String,
    pub task_revision: u32,
    pub decided_revision: String,
}

/// Why an assignment waits: it overlaps active work or consumes a result
/// that is not yet integrated.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct AssignmentRefusal {
    pub run_id: String,
    pub decided_revision: String,
    pub overlaps: Vec<Overlap>,
    pub pending_prerequisites: Vec<String>,
    /// Active assignments that write what this one reads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_writers: Vec<Overlap>,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct Overlap {
    pub assignment_id: String,
    pub paths: Vec<String>,
    pub resources: Vec<String>,
}

fn overlapping(left: &str, right: &str) -> bool {
    crate::graph::paths_overlap(left, right)
}

fn validate_list(items: &[String], what: &str) -> std::result::Result<(), String> {
    if items.len() > MAX_ITEMS {
        return Err(format!("{what} exceed {MAX_ITEMS} entries"));
    }
    if items
        .iter()
        .any(|item| item.trim().is_empty() || item.chars().count() > 200)
    {
        return Err(format!("{what} must contain 1 to 200 characters each"));
    }
    Ok(())
}

/// The work one assignment asks to be admitted for.
pub(super) struct Slice {
    pub target_ref: String,
    pub writes: Vec<String>,
    pub reads: Vec<String>,
    pub resources: Vec<String>,
    pub prerequisites: Vec<String>,
    pub work_branch: Option<String>,
    /// Arms of one arena may overlap each other: only the chosen one integrates.
    pub arm: Option<ArmRef>,
}

pub(super) fn admit(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    slice: Slice,
) -> Result<Response> {
    let Slice {
        target_ref,
        writes,
        reads,
        resources,
        prerequisites,
        work_branch,
        arm,
    } = slice;
    if let Some(held) = control::admission_hold(run) {
        return Ok(held);
    }
    if run.assignments.len() >= MAX_ITEMS * 4 {
        return Ok(reject("assignment count exceeds the limit"));
    }
    if writes.is_empty() {
        return Ok(reject("an assignment declares the paths it writes"));
    }
    for check in [
        validate_list(&writes, "writes"),
        validate_list(&reads, "reads"),
        validate_list(&resources, "resources"),
        validate_list(&prerequisites, "prerequisites"),
    ] {
        if let Err(error) = check {
            return Ok(reject(error));
        }
    }
    for path in &writes {
        crate::repository::validate_path(path)?;
    }
    for glob in &reads {
        if let Err(error) = crate::graph::check_glob(glob) {
            return Ok(reject(error));
        }
    }
    let outside: Vec<_> = writes
        .iter()
        .filter(|path| !in_scope(path, &run.scope))
        .cloned()
        .collect();
    if !outside.is_empty() {
        return Ok(Disposition::Rejected(Rejection {
            reason: "assignment writes outside the run scope".to_owned(),
            paths: Some(outside),
        })
        .into());
    }
    if !target_ref.starts_with("refs/") {
        return Ok(reject("the target is a full ref name under refs/"));
    }
    let repository = context.repositories.open(&run.repository)?;
    repository.check_ref_name(&target_ref)?;
    repository.tree(&target_ref)?;
    if let Some(branch) = &work_branch {
        repository.check_ref_name(&format!("refs/heads/{branch}"))?;
        let bound = run.checkout.as_ref();
        let reserved = bound.is_some_and(|bound| {
            [&bound.branch, &bound.default_branch]
                .into_iter()
                .any(|own| own.as_deref() == Some(branch.as_str()))
        });
        if reserved || active_on(run, branch).is_some() {
            return Ok(reject(
                "the work branch is the run's, the default or another active assignment's",
            ));
        }
    }
    if let Some(arm) = &arm {
        if work_branch.is_none() {
            return Ok(reject(
                "an arena arm is worked on its own branch and worktree",
            ));
        }
        if let Some(why) = experiments::arm_admission(run, arm) {
            return Ok(reject(why));
        }
    }
    let mut pending_prerequisites = Vec::new();
    for id in &prerequisites {
        match run
            .assignments
            .iter()
            .find(|assignment| &assignment.id == id)
        {
            None => return Ok(reject(format!("prerequisite {id} does not exist"))),
            Some(assignment) => match assignment.state {
                AssignmentState::Integrated { .. } => {}
                AssignmentState::Active => pending_prerequisites.push(id.clone()),
                AssignmentState::Retired { .. } => {
                    return Ok(reject(format!("prerequisite {id} was retired")));
                }
            },
        }
    }
    let overlaps: Vec<_> = run
        .assignments
        .iter()
        .filter(|other| other.state == AssignmentState::Active)
        .filter(|other| {
            !matches!((&other.arm, &arm), (Some(theirs), Some(ours))
                if theirs.experiment_id == ours.experiment_id)
        })
        .filter_map(|other| {
            let paths: Vec<_> = writes
                .iter()
                .filter(|path| other.writes.iter().any(|theirs| overlapping(path, theirs)))
                .cloned()
                .collect();
            let shared: Vec<_> = resources
                .iter()
                .filter(|resource| other.resources.contains(resource))
                .cloned()
                .collect();
            (!paths.is_empty() || !shared.is_empty()).then(|| Overlap {
                assignment_id: other.id.clone(),
                paths,
                resources: shared,
            })
        })
        .collect();
    // Reading what active work still writes would read a tree that is about
    // to change: wait for it to integrate, as a prerequisite would.
    let pending_writers: Vec<_> = run
        .assignments
        .iter()
        .filter(|other| other.state == AssignmentState::Active)
        .filter_map(|other| {
            let paths: Vec<_> = reads
                .iter()
                .filter(|path| other.writes.iter().any(|theirs| overlapping(path, theirs)))
                .cloned()
                .collect();
            (!paths.is_empty()).then(|| Overlap {
                assignment_id: other.id.clone(),
                paths,
                resources: Vec::new(),
            })
        })
        .collect();
    if !overlaps.is_empty() || !pending_prerequisites.is_empty() || !pending_writers.is_empty() {
        return Ok(Disposition::AssignmentNotAdmitted(AssignmentRefusal {
            run_id: run.id.clone(),
            decided_revision: run.revision.to_string(),
            overlaps,
            pending_prerequisites,
            pending_writers,
        })
        .into());
    }
    let assignment = WorkAssignment {
        id: context.ids.new_id(),
        task_revision: task::current(run),
        target_ref,
        work_branch,
        writes,
        reads,
        resources,
        prerequisites,
        conflicts: Vec::new(),
        arm,
        state: AssignmentState::Active,
    };
    let decision = |run: &Run| AssignmentDecision {
        run_id: run.id.clone(),
        assignment_id: assignment.id.clone(),
        task_revision: assignment.task_revision,
        decided_revision: run.revision.to_string(),
    };
    run.assignments.push(assignment.clone());
    record_run(tx, context.clock, run, "assignment_admitted")?;
    Ok(Disposition::AssignmentAdmitted(decision(run)).into())
}

/// The active assignment worked on `branch`.
pub(super) fn active_on<'a>(run: &'a Run, branch: &str) -> Option<&'a WorkAssignment> {
    run.assignments.iter().find(|assignment| {
        assignment.state == AssignmentState::Active
            && assignment.work_branch.as_deref() == Some(branch)
    })
}

/// The assignment `here` is working: a checkout other than the run's, on the
/// work branch of an active assignment.
pub(super) fn worked_in<'a>(
    run: &'a Run,
    here: &crate::worktree::Checkout,
) -> Option<&'a WorkAssignment> {
    let bound = run.checkout.as_ref()?;
    if !bound.sibling_of(here) {
        return None;
    }
    active_on(run, here.branch.as_deref()?)
}

pub(super) fn retire(
    clock: &dyn Clock,
    tx: &dyn Transaction,
    run: &mut Run,
    assignment_id: &str,
    reason: String,
) -> Result<Response> {
    if reason.trim().is_empty() || reason.chars().count() > 500 {
        return Ok(reject("a retirement reason has 1 to 500 characters"));
    }
    let Some(assignment) = run
        .assignments
        .iter_mut()
        .find(|assignment| assignment.id == assignment_id)
    else {
        return Ok(refuse(Disposition::Pending, "assignment does not exist"));
    };
    match &assignment.state {
        AssignmentState::Active => {}
        AssignmentState::Retired { .. } => {
            return Ok(refuse(
                Disposition::Unchanged,
                "assignment is already retired",
            ));
        }
        AssignmentState::Integrated { .. } => {
            return Ok(refuse(
                Disposition::Conflict,
                "an integrated assignment cannot be retired",
            ));
        }
    }
    assignment.state = AssignmentState::Retired { reason };
    let task_revision = assignment.task_revision;
    record_run(tx, clock, run, "assignment_retired")?;
    Ok(Disposition::AssignmentRetired(AssignmentDecision {
        run_id: run.id.clone(),
        assignment_id: assignment_id.to_owned(),
        task_revision,
        decided_revision: run.revision.to_string(),
    })
    .into())
}
#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct Integration {
    pub run_id: String,
    pub assignment_id: String,
    pub target_ref: String,
    pub previous: Option<String>,
    pub commit: String,
    pub decided_revision: String,
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct IntegrationRefusal {
    pub run_id: String,
    pub assignment_id: String,
    pub decided_revision: String,
    pub blocker: Blocker,
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Blocker {
    /// The assignment belongs to an earlier task revision.
    RevisionHeld {
        task_revision: u32,
        current_revision: u32,
    },
    /// Active assignments change the same paths.
    Conflict {
        assignment_ids: Vec<String>,
        paths: Vec<String>,
    },
    /// The target moved past what the commit builds on; reconcile the
    /// work against the new target.
    TargetMoved { target_commit: String },
    /// A worktree has the target checked out; moving it would strand
    /// that worktree's files.
    TargetCheckedOut,
    /// The commit changes paths the assignment or the run scope does not
    /// cover.
    OutsideWrites { paths: Vec<String> },
    /// The assignment is an arena arm and the arena has not chosen it.
    ArenaUndecided { experiment_id: String },
    /// Another agent holds the integration slot of the target (ADR 0097).
    SlotHeld {
        target: String,
        owner: String,
        /// `live`, `lease expired, in grace` or `orphaned: reclaimable`.
        state: String,
    },
    /// The run has several integrators, so this one takes the slot first.
    SlotRequired { target: String },
    /// The commit's tree has yet to meet the acceptance criteria: open
    /// findings, a pending task decision, or a required verifier or review.
    CriteriaUnmet {
        subject: String,
        blockers: Vec<delivery::DeliveryBlocker>,
    },
}

/// Move the assignment's target ref to `commit` when the commit builds on
/// the target, changes only the assignment's writes, meets the acceptance
/// criteria, and no hold, newer task revision or conflicting active
/// assignment stands in the way.
pub fn integrate(
    context: RunContext<'_>,
    refs: &dyn Refs,
    run_id: &str,
    assignment_id: &str,
    commit: &str,
    request_id: &str,
    agent: Option<&str>,
) -> Result<Response> {
    validate_id(request_id)?;
    validate_id(assignment_id)?;
    let payload = serde_json::to_string(&Request::Integrate {
        schema_version: 1,
        run_id: run_id.to_owned(),
        request_id: request_id.to_owned(),
        assignment_id: assignment_id.to_owned(),
        commit: commit.to_owned(),
        agent: agent.map(str::to_owned),
        if_revision: context.if_revision.map(str::to_owned),
    })?;
    let tx = context.store.begin()?;
    if let Some(result) = replay(tx.as_ref(), request_id, &payload)? {
        return Ok(result);
    }
    let mut run = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    if context
        .if_revision
        .is_some_and(|seen| seen != run.revision.to_string())
    {
        // Nothing is written, not even the request, so a retry may name the new revision.
        return Ok(refuse(
            Disposition::Stale,
            "the run is no longer at the revision named by --if-revision",
        ));
    }
    let result = guarded(
        context,
        refs,
        tx.as_ref(),
        &mut run,
        assignment_id,
        commit,
        agent,
    )?;
    record_request(tx.as_ref(), request_id, &payload, &result)?;
    tx.commit()?;
    Ok(result)
}

fn blocked(run: &Run, assignment_id: &str, blocker: Blocker) -> Response {
    Disposition::IntegrationBlocked(IntegrationRefusal {
        run_id: run.id.clone(),
        assignment_id: assignment_id.to_owned(),
        decided_revision: run.revision.to_string(),
        blocker,
    })
    .into()
}

fn guarded(
    context: RunContext<'_>,
    refs: &dyn Refs,
    tx: &dyn Transaction,
    run: &mut Run,
    assignment_id: &str,
    commit: &str,
    agent: Option<&str>,
) -> Result<Response> {
    let Some(index) = run
        .assignments
        .iter()
        .position(|assignment| assignment.id == assignment_id)
    else {
        return Ok(reject("assignment does not exist"));
    };
    let assignment = run.assignments[index].clone();
    let repository = run.repository.clone();
    let resolved = refs.commit(&repository, commit)?;
    match &assignment.state {
        AssignmentState::Active => {}
        AssignmentState::Retired { .. } => {
            return Ok(refuse(
                Disposition::Conflict,
                "a retired assignment cannot integrate",
            ));
        }
        AssignmentState::Integrated { commit: done, .. } => {
            return Ok(if resolved.as_deref() == Some(done.as_str()) {
                refuse(
                    Disposition::Unchanged,
                    "the assignment integrated this commit",
                )
            } else {
                refuse(
                    Disposition::Conflict,
                    "the assignment integrated another commit",
                )
            });
        }
    }
    let current_revision = task::current(run);
    if assignment.task_revision < current_revision {
        let blocker = Blocker::RevisionHeld {
            task_revision: assignment.task_revision,
            current_revision,
        };
        return Ok(blocked(run, assignment_id, blocker));
    }
    if let Some(arm) = &assignment.arm
        && !experiments::chose(run, arm)
    {
        let blocker = Blocker::ArenaUndecided {
            experiment_id: arm.experiment_id.clone(),
        };
        return Ok(blocked(run, assignment_id, blocker));
    }
    if let Some(blocker) = super::graph::slot_gate(context, tx, run, &assignment.target_ref, agent)?
    {
        return Ok(blocked(run, assignment_id, blocker));
    }
    let conflicting = active_conflicts(run, &assignment);
    if !conflicting.is_empty() {
        let blocker = Blocker::Conflict {
            assignment_ids: conflicting,
            paths: Vec::new(),
        };
        return Ok(blocked(run, assignment_id, blocker));
    }
    let Some(new) = resolved else {
        return Ok(reject("the commit does not exist"));
    };
    let Some(old) = refs.commit(&repository, &assignment.target_ref)? else {
        return Ok(reject("the target ref does not exist"));
    };
    if refs.checked_out(&repository, &assignment.target_ref)? {
        return Ok(blocked(run, assignment_id, Blocker::TargetCheckedOut));
    }
    let view = context.repositories.open(&repository)?;
    let tree = view.tree(&new)?;
    if let Some(held) =
        control::transition_hold(tx, context.clock, run, Transition::Integration, &tree)?
    {
        return Ok(held);
    }
    if old != new {
        if !refs.is_ancestor(&repository, &old, &new)? {
            let blocker = Blocker::TargetMoved { target_commit: old };
            return Ok(blocked(run, assignment_id, blocker));
        }
        let outside: Vec<String> = view
            .changes(&view.tree(&old)?, &tree)?
            .into_iter()
            .map(|change| change.path)
            .filter(|path| {
                !in_scope(path, &run.scope)
                    || !assignment
                        .writes
                        .iter()
                        .any(|write| Path::new(path).starts_with(write))
            })
            .collect();
        if !outside.is_empty() {
            return conflict_or_outside(context.clock, tx, run, index, outside);
        }
    }
    let unmet = delivery::unmet_criteria(view.as_ref(), run, &tree)?;
    if !unmet.is_empty() {
        let blocker = Blocker::CriteriaUnmet {
            subject: tree,
            blockers: unmet,
        };
        return Ok(blocked(run, assignment_id, blocker));
    }
    let previous = if old == new {
        None
    } else {
        if !refs.compare_and_swap(&repository, &assignment.target_ref, &new, &old)? {
            let target_commit = refs
                .commit(&repository, &assignment.target_ref)?
                .unwrap_or_default();
            let blocker = Blocker::TargetMoved { target_commit };
            return Ok(blocked(run, assignment_id, blocker));
        }
        Some(old)
    };
    run.assignments[index].state = AssignmentState::Integrated {
        commit: new.clone(),
        previous: previous.clone(),
        attempts: u32::try_from(run.attempts.len()).unwrap_or(u32::MAX),
    };
    if let Some(agent) = agent {
        super::graph::note_integrator(run, agent);
    }
    record_run(tx, context.clock, run, "assignment_integrated")?;
    Ok(Disposition::Integrated(Integration {
        run_id: run.id.clone(),
        assignment_id: assignment_id.to_owned(),
        target_ref: assignment.target_ref,
        previous,
        commit: new,
        decided_revision: run.revision.to_string(),
    })
    .into())
}

/// The active assignments recorded as conflicting with `assignment`.
fn active_conflicts(run: &Run, assignment: &WorkAssignment) -> Vec<String> {
    assignment
        .conflicts
        .iter()
        .filter(|id| {
            run.assignments
                .iter()
                .any(|other| &other.id == *id && other.state == AssignmentState::Active)
        })
        .cloned()
        .collect()
}

/// Changes outside the assignment's writes: a conflict, recorded on both
/// sides, where they reach another active assignment's writes.
fn conflict_or_outside(
    clock: &dyn Clock,
    tx: &dyn Transaction,
    run: &mut Run,
    index: usize,
    outside: Vec<String>,
) -> Result<Response> {
    let id = run.assignments[index].id.clone();
    let mut paths = Vec::new();
    let mut others = Vec::new();
    for other in run
        .assignments
        .iter()
        .filter(|other| other.id != id && other.state == AssignmentState::Active)
    {
        let shared: Vec<_> = outside
            .iter()
            .filter(|path| other.writes.iter().any(|write| overlapping(path, write)))
            .cloned()
            .collect();
        if !shared.is_empty() {
            others.push(other.id.clone());
            paths.extend(shared);
        }
    }
    if others.is_empty() {
        return Ok(blocked(run, &id, Blocker::OutsideWrites { paths: outside }));
    }
    for assignment in &mut run.assignments {
        let added = if assignment.id == id {
            others.clone()
        } else if others.contains(&assignment.id) {
            vec![id.clone()]
        } else {
            continue;
        };
        for conflict in added {
            if !assignment.conflicts.contains(&conflict) {
                assignment.conflicts.push(conflict);
            }
        }
    }
    record_run(tx, clock, run, "assignment_conflict_recorded")?;
    paths.sort();
    paths.dedup();
    let blocker = Blocker::Conflict {
        assignment_ids: others,
        paths,
    };
    Ok(blocked(run, &id, blocker))
}

/// Integration checkpoints holding an integration until the operator
/// continues them.
pub(super) fn held_integrations(run: &Run) -> Vec<String> {
    run.checkpoints
        .iter()
        .filter(|hold| hold.transition == Transition::Integration && hold.state == State::Held)
        .map(|hold| hold.id.clone())
        .collect()
}

/// The first active assignment that cannot integrate as it stands: it
/// belongs to an earlier task revision, or it conflicts with active work.
pub(super) fn stuck(run: &Run) -> Option<(&WorkAssignment, Vec<String>)> {
    let current = task::current(run);
    run.assignments
        .iter()
        .filter(|assignment| assignment.state == AssignmentState::Active)
        .find_map(|assignment| {
            let conflicts = active_conflicts(run, assignment);
            (assignment.task_revision < current || !conflicts.is_empty())
                .then_some((assignment, conflicts))
        })
}
