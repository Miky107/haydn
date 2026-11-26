//! Parallel work assignments and their guarded integration (ADR 0013,
//! ADR 0028). An assignment declares the paths and shared resources it
//! writes and the assignments whose results it consumes. Admission keeps
//! overlapping writes apart; integration moves the target ref only from
//! the commit it checked, under the run's writer boundary.

use super::*;

const MAX_ITEMS: usize = 64;

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub(super) struct WorkAssignment {
    pub id: String,
    /// The task revision the assignment was admitted under.
    pub task_revision: u32,
    pub target_ref: String,
    /// Repository paths the assignment may change.
    pub writes: Vec<String>,
    /// Shared mutable resources, such as fixtures or generated outputs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<String>,
    /// Assignments whose integrated results this one consumes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prerequisites: Vec<String>,
    /// Active assignments found to change the same paths after admission.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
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
}

#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct Overlap {
    pub assignment_id: String,
    pub paths: Vec<String>,
    pub resources: Vec<String>,
}

fn overlapping(left: &str, right: &str) -> bool {
    Path::new(left).starts_with(right) || Path::new(right).starts_with(left)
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

pub(super) fn admit(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    target_ref: String,
    writes: Vec<String>,
    resources: Vec<String>,
    prerequisites: Vec<String>,
) -> Result<Response> {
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
    if !overlaps.is_empty() || !pending_prerequisites.is_empty() {
        return Ok(Disposition::AssignmentNotAdmitted(AssignmentRefusal {
            run_id: run.id.clone(),
            decided_revision: run.revision.to_string(),
            overlaps,
            pending_prerequisites,
        })
        .into());
    }
    let assignment = WorkAssignment {
        id: context.ids.new_id(),
        task_revision: task::current(run),
        target_ref,
        writes,
        resources,
        prerequisites,
        conflicts: Vec::new(),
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
