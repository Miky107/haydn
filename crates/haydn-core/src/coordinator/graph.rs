//! The run graph in the coordinator (ADR 0077): the nodes a run holds, what
//! the run observed that satisfies their slots, and the transitions that
//! add, fire, finish, fail and retire them. The rules live in
//! [`crate::graph`]; this module reads the run and the journal into the
//! observations those rules take, and writes the result back under the
//! run's writer boundary.

use std::collections::BTreeSet;

use super::criteria::Criterion;
use super::ports::{Refs, SessionRecord};
use super::*;
use crate::detect::{EntryKind, Observation};
use crate::graph::{self, Halt, Limits, Node, Outcome, Progress, State};

/// What a refused graph transition names.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct GraphRefusal {
    pub run_id: String,
    pub node_id: String,
    pub decided_revision: String,
    pub reason: String,
    /// The slots or receipts that are not there yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

/// A graph transition that was applied.
#[derive(Deserialize, Serialize, JsonSchema)]
pub(super) struct GraphChange {
    pub run_id: String,
    /// The nodes the transition added or changed.
    pub nodes: Vec<String>,
    /// Where the first of them is now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<State>,
    pub decided_revision: String,
    /// Nodes the transition enabled.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub newly_enabled: Vec<String>,
}

/// Everything one answer reads from the run, taken once: the run, and the
/// journal entries that carry a tag.
pub(super) struct Seen<'a> {
    run: &'a Run,
    journal: Vec<(String, graph::Entry)>,
}

impl<'a> Seen<'a> {
    pub(super) fn gather(records: &dyn Records, run: &'a Run) -> Result<Self> {
        let mut journal = Vec::new();
        for record in records.session_events(None, Some(&run.id), None)? {
            if record.run_id.as_deref() != Some(run.id.as_str()) {
                continue;
            }
            if let Observation::Journal {
                entry,
                text,
                because,
                instead,
                tag: Some(tag),
                ..
            } = record.event.observation
            {
                journal.push((
                    tag,
                    graph::Entry {
                        kind: entry.as_str().to_owned(),
                        text,
                        because,
                        instead,
                    },
                ));
            }
        }
        Ok(Self { run, journal })
    }

    fn criterion_named(&self, id: &str) -> Option<&Criterion> {
        self.run
            .criteria
            .iter()
            .find(|criterion| criterion.id == id && criterion.dropped.is_none())
    }

    fn subject<'b>(&'b self, tree: Option<&'b str>) -> Option<&'b str> {
        tree.or_else(|| unmet::latest_subject(self.run))
    }
}

impl graph::Observations for Seen<'_> {
    fn criterion(&self, id: &str, tree: Option<&str>) -> Option<Outcome> {
        let criterion = self.criterion_named(id)?;
        let subject = self.subject(tree)?;
        match &criterion.proof {
            Proof::Attestation { .. } => criterion
                .attested
                .iter()
                .any(|attested| attested == subject)
                .then_some(Outcome::Passing),
            Proof::Check { verifier, case, .. } => self
                .run
                .attempts
                .iter()
                .rev()
                .filter(|attempt| {
                    !attempt.probe
                        && attempt.subject == subject
                        && (attempt.source == ".haydn.toml" || self.run.bindings.is_empty())
                })
                .find_map(|attempt| criteria::observed(attempt, verifier, case.as_deref()))
                .map(|passed| {
                    if passed {
                        Outcome::Passing
                    } else {
                        Outcome::Failing
                    }
                }),
            // A comparison or a repro is passing once Haydn's own evidence is
            // there; until then nothing was observed, so it is not failing.
            Proof::Comparison { .. } | Proof::Repro { .. } => {
                criteria::shortfall(self.run, criterion, Some(subject))
                    .is_none()
                    .then_some(Outcome::Passing)
            }
        }
    }

    fn criterion_met(&self, id: &str, tree: Option<&str>) -> bool {
        let (Some(criterion), Some(subject)) = (self.criterion_named(id), self.subject(tree))
        else {
            return false;
        };
        criteria::shortfall(self.run, criterion, Some(subject)).is_none()
    }

    fn entries(&self, tag: &str) -> Vec<graph::Entry> {
        self.journal
            .iter()
            .filter(|(found, _)| found == tag)
            .map(|(_, entry)| entry.clone())
            .collect()
    }

    fn approval(&self) -> bool {
        self.run
            .provider_approvals
            .last()
            .is_some_and(|record| !record.review.approvals.is_empty())
    }

    fn qualification_current(&self, verifier: &str) -> bool {
        report_gate::qualified(self.run, verifier)
    }

    fn review_recorded(&self, tree: Option<&str>) -> bool {
        let Some(subject) = self.subject(tree) else {
            return false;
        };
        self.run.evaluations.iter().any(|evaluation| {
            evaluation::reviewed(self.run, &evaluation.id)
                .is_some_and(|(reviewed, _)| reviewed == subject)
        })
    }

    fn integrated(&self, commit: &str) -> bool {
        self.run.assignments.iter().any(|assignment| {
            matches!(&assignment.state,
                assignments::AssignmentState::Integrated { commit: done, .. } if done == commit)
        })
    }
}

fn limits(run: &Run) -> Limits {
    let halt = if control::admission_hold(run).is_some() {
        Some(Halt::Paused)
    } else if run.limits.exhausted(&run.attempts, "", 1).is_some() {
        Some(Halt::Budget)
    } else {
        None
    };
    Limits {
        concurrent: run.graph_policy.max_concurrent(),
        halt,
    }
}

fn enabled(run: &Run, seen: &Seen<'_>) -> BTreeSet<String> {
    let counts = graph::counters(&run.graph, seen);
    run.graph
        .iter()
        .zip(counts)
        .filter(|(node, count)| graph::state(node, *count) == State::Enabled)
        .map(|(node, _)| node.id.clone())
        .collect()
}

fn refused(run: &Run, node: &str, reason: impl Into<String>, missing: Vec<String>) -> Response {
    Disposition::GraphRefused(GraphRefusal {
        run_id: run.id.clone(),
        node_id: node.to_owned(),
        decided_revision: run.revision.to_string(),
        reason: reason.into(),
        missing,
    })
    .into()
}

fn changed(
    run: &Run,
    nodes: Vec<String>,
    state: Option<State>,
    before: &BTreeSet<String>,
    after: &BTreeSet<String>,
) -> Response {
    Disposition::GraphChanged(GraphChange {
        run_id: run.id.clone(),
        nodes,
        state,
        decided_revision: run.revision.to_string(),
        newly_enabled: after.difference(before).cloned().collect(),
    })
    .into()
}

/// The slots of a proposal that name a tree resolve to its identifier, so a
/// ref names the tree it named when the node was added.
fn resolve_trees(
    context: RunContext<'_>,
    run: &Run,
    mut proposal: graph::Proposal,
) -> Result<graph::Proposal> {
    if !proposal
        .slots
        .iter()
        .any(|slot| matches!(slot, graph::Slot::Criterion { tree: Some(_), .. }))
    {
        return Ok(proposal);
    }
    let view = context.repositories.open(&run.repository)?;
    for slot in &mut proposal.slots {
        if let graph::Slot::Criterion {
            tree: Some(tree), ..
        } = slot
        {
            *tree = view.tree(tree)?;
        }
    }
    Ok(proposal)
}

pub(super) fn add(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    mut proposal: graph::Proposal,
) -> Result<Response> {
    // Only a rule prescribes with an origin; the model cannot claim one.
    proposal.origin = None;
    let proposal = resolve_trees(context, run, proposal)?;
    let outside: Vec<String> = proposal
        .writes
        .iter()
        .filter(|glob| !in_scope(&graph::literal_prefix(glob), &run.scope))
        .cloned()
        .collect();
    if !outside.is_empty() {
        return Ok(Disposition::Rejected(Rejection {
            reason: "a node writes outside the run scope".to_owned(),
            paths: Some(outside),
        })
        .into());
    }
    let unknown: Vec<&str> = proposal
        .slots
        .iter()
        .filter_map(|slot| match slot {
            graph::Slot::Criterion { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .chain(proposal.outputs.iter().filter_map(|owed| match owed {
            graph::Output::Criterion { id } => Some(id.as_str()),
            _ => None,
        }))
        .filter(|id| {
            !run.criteria
                .iter()
                .any(|c| c.id == *id && c.dropped.is_none())
        })
        .collect();
    if !unknown.is_empty() {
        return Ok(reject(format!(
            "the run has no open criterion {}: record it with `criterion add` first",
            unknown.join(", ")
        )));
    }
    let seen = Seen::gather(tx, run)?;
    let before = enabled(run, &seen);
    drop(seen);
    let node = match graph::node_from(&run.graph, proposal) {
        Ok(node) => node,
        Err(reason) => return Ok(reject(reason)),
    };
    let id = node.id.clone();
    push(run, node);
    record_run(tx, context.clock, run, "graph_node_added")?;
    let seen = Seen::gather(tx, run)?;
    let after = enabled(run, &seen);
    let state = node_state(run, &seen, &id);
    Ok(changed(run, vec![id], state, &before, &after))
}

/// Add a node, and retire the one it replaces.
fn push(run: &mut Run, node: Node) {
    if let Some(old) = &node.replaces
        && let Some(at) = graph::index_of(&run.graph, old)
    {
        run.graph[at].progress = Progress::Retired {
            reason: format!("replaced by {}", node.id),
            replaced_by: Some(node.id.clone()),
        };
    }
    run.graph.push(node);
}

fn node_state(run: &Run, seen: &Seen<'_>, id: &str) -> Option<State> {
    let at = graph::index_of(&run.graph, id)?;
    let counts = graph::counters(&run.graph, seen);
    Some(graph::state(&run.graph[at], counts[at]))
}

/// Add the nodes the rules prescribed, each one only while no node was
/// created for its event.
pub(super) fn prescribed(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    proposals: Vec<graph::Proposal>,
) -> Result<Response> {
    let seen = Seen::gather(tx, run)?;
    let before = enabled(run, &seen);
    drop(seen);
    let mut added = Vec::new();
    for proposal in proposals {
        let taken = proposal.origin.as_deref().is_some_and(|origin| {
            run.graph
                .iter()
                .any(|node| node.origin.as_deref() == Some(origin))
        });
        if taken {
            continue;
        }
        let Ok(node) = graph::node_from(&run.graph, proposal) else {
            continue;
        };
        added.push(node.id.clone());
        push(run, node);
    }
    if added.is_empty() {
        return Ok(refuse(
            Disposition::Unchanged,
            "no rule has anything to add",
        ));
    }
    record_run(tx, context.clock, run, "graph_nodes_prescribed")?;
    let seen = Seen::gather(tx, run)?;
    let after = enabled(run, &seen);
    Ok(changed(run, added, None, &before, &after))
}

fn text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= limit
        && !value.chars().any(char::is_control)
}

fn node_at(run: &Run, id: &str) -> std::result::Result<usize, Box<Response>> {
    graph::index_of(&run.graph, id).ok_or_else(|| Box::new(reject(format!("no node {id}"))))
}

/// Why a node is not enabled: its slots that are not satisfied.
fn unsatisfied(run: &Run, seen: &Seen<'_>, at: usize) -> Vec<String> {
    graph::inputs(&run.graph, at, seen)
        .into_iter()
        .filter(|input| !input.satisfied)
        .map(|input| input.slot.to_string())
        .collect()
}

/// Bind an enabled node to the agent that launches it.
pub(super) fn fire(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    node: &str,
    agent: &str,
    family: Option<String>,
) -> Result<Response> {
    let at = match node_at(run, node) {
        Ok(at) => at,
        Err(response) => return Ok(*response),
    };
    if !text(agent, 128) || family.as_deref().is_some_and(|family| !text(family, 128)) {
        return Ok(reject(
            "an agent and a family are 1 to 128 printable characters",
        ));
    }
    match &run.graph[at].progress {
        Progress::Open => {}
        Progress::Fired { agent, .. } => {
            return Ok(refused(
                run,
                node,
                format!("node {node} is already fired, by {agent}"),
                Vec::new(),
            ));
        }
        other => {
            let word = match other {
                Progress::Done { .. } => "done",
                Progress::Failed { .. } => "failed",
                _ => "retired",
            };
            return Ok(refused(
                run,
                node,
                format!("node {node} is {word}"),
                Vec::new(),
            ));
        }
    }
    if let Some(held) = control::admission_hold(run) {
        return Ok(held);
    }
    let seen = Seen::gather(tx, run)?;
    let missing = unsatisfied(run, &seen, at);
    if !missing.is_empty() {
        return Ok(refused(
            run,
            node,
            format!("node {node} is dormant: its input slots are not all satisfied"),
            missing,
        ));
    }
    let ready = graph::ready(&run.graph, &seen, limits(run));
    if !ready.ready.iter().any(|id| id == node) {
        let why = ready
            .held
            .iter()
            .find(|held| held.node == node)
            .map_or_else(
                || "resources do not allow it".to_owned(),
                |held| serde_json::to_string(&held.held).unwrap_or_default(),
            );
        return Ok(refused(
            run,
            node,
            format!("node {node} is enabled but held back: {why}"),
            Vec::new(),
        ));
    }
    if let Some(needed) = &run.graph[at].family
        && family.as_ref() != Some(needed)
    {
        return Ok(refused(
            run,
            node,
            format!("node {node} runs on model family {needed}: pass --family {needed}"),
            Vec::new(),
        ));
    }
    let before = enabled(run, &seen);
    drop(seen);
    run.graph[at].progress = Progress::Fired {
        agent: agent.to_owned(),
        family,
    };
    // The journal says which agent took the node.
    let (kind, title) = (run.graph[at].kind, run.graph[at].title.clone());
    let note = format!(
        "fired node {node} ({}: {title}) on agent {agent}",
        kind.as_str()
    );
    tx.save_session_event(&SessionRecord {
        key: format!("journal:note:{}:fired:{node}:{agent}", run.id),
        session: String::new(),
        run_id: Some(run.id.clone()),
        event: crate::detect::Event {
            observation: Observation::Journal {
                entry: EntryKind::Note,
                text: note.chars().take(500).collect(),
                because: None,
                instead: None,
                tag: Some(format!("fired:{node}")),
                attached: crate::detect::Attached::default(),
            },
            repo: None,
            tree: None,
            at_ms: context.clock.now_ms(),
        },
    })?;
    record_run(tx, context.clock, run, "graph_node_fired")?;
    let seen = Seen::gather(tx, run)?;
    let after = enabled(run, &seen);
    Ok(changed(
        run,
        vec![node.to_owned()],
        Some(State::Fired),
        &before,
        &after,
    ))
}

/// Finish a node once its receipts exist. A worker's word never counts.
pub(super) fn done(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    node: &str,
    commit: Option<String>,
) -> Result<Response> {
    let at = match node_at(run, node) {
        Ok(at) => at,
        Err(response) => return Ok(*response),
    };
    let seen = Seen::gather(tx, run)?;
    match &run.graph[at].progress {
        Progress::Fired { .. } => {}
        Progress::Open => {
            let missing = unsatisfied(run, &seen, at);
            if !missing.is_empty() {
                return Ok(refused(
                    run,
                    node,
                    format!("node {node} is dormant: its input slots are not all satisfied"),
                    missing,
                ));
            }
        }
        Progress::Done { .. } => {
            return Ok(refuse(
                Disposition::Unchanged,
                format!("node {node} is already done"),
            ));
        }
        Progress::Failed { .. } | Progress::Retired { .. } => {
            return Ok(refused(
                run,
                node,
                format!("node {node} is failed or retired, so it cannot be done"),
                Vec::new(),
            ));
        }
    }
    if commit.is_none() && graph::needs_commit(&run.graph[at]) {
        return Ok(refused(
            run,
            node,
            format!(
                "node {node} is done on its own commit: add `--commit COMMIT` to say which one"
            ),
            Vec::new(),
        ));
    }
    let tree = match &commit {
        Some(commit) => Some(context.repositories.open(&run.repository)?.tree(commit)?),
        None => None,
    };
    let missing: Vec<String> = graph::missing_outputs(&run.graph, at, tree.as_deref(), &seen)
        .into_iter()
        .map(|missing| missing.receipt)
        .collect();
    if !missing.is_empty() {
        return Ok(refused(
            run,
            node,
            format!("node {node} is not done: its receipts are missing"),
            missing,
        ));
    }
    let before = enabled(run, &seen);
    drop(seen);
    run.graph[at].progress = Progress::Done { commit };
    record_run(tx, context.clock, run, "graph_node_done")?;
    let seen = Seen::gather(tx, run)?;
    let after = enabled(run, &seen);
    Ok(changed(
        run,
        vec![node.to_owned()],
        Some(State::Done),
        &before,
        &after,
    ))
}

/// Record that a node could not do its work, which frees what it held and
/// leaves the model to replan.
pub(super) fn fail(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    node: &str,
    reason: String,
) -> Result<Response> {
    let at = match node_at(run, node) {
        Ok(at) => at,
        Err(response) => return Ok(*response),
    };
    if !text(&reason, 500) {
        return Ok(reject("a failure reason is 1 to 500 printable characters"));
    }
    if !matches!(
        run.graph[at].progress,
        Progress::Open | Progress::Fired { .. }
    ) {
        return Ok(refused(
            run,
            node,
            format!("node {node} is done, failed or retired already"),
            Vec::new(),
        ));
    }
    run.graph[at].progress = Progress::Failed { reason };
    record_run(tx, context.clock, run, "graph_node_failed")?;
    let seen = Seen::gather(tx, run)?;
    let now = enabled(run, &seen);
    Ok(changed(
        run,
        vec![node.to_owned()],
        Some(State::Failed),
        &now,
        &now,
    ))
}

/// Withdraw a node nothing waits for.
pub(super) fn retire(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    node: &str,
    reason: String,
) -> Result<Response> {
    let at = match node_at(run, node) {
        Ok(at) => at,
        Err(response) => return Ok(*response),
    };
    if !text(&reason, 500) {
        return Ok(reject(
            "a retirement reason is 1 to 500 printable characters",
        ));
    }
    if matches!(
        run.graph[at].progress,
        Progress::Done { .. } | Progress::Retired { .. }
    ) {
        return Ok(refused(
            run,
            node,
            format!("node {node} is done or retired already"),
            Vec::new(),
        ));
    }
    let waiting = graph::dependents(&run.graph, node);
    if !waiting.is_empty() {
        return Ok(refused(
            run,
            node,
            format!(
                "node {node} cannot be retired while others wait for it; replace it with `graph add --replaces {node}`, which owes at least the same receipts"
            ),
            waiting,
        ));
    }
    let seen = Seen::gather(tx, run)?;
    let before = enabled(run, &seen);
    drop(seen);
    run.graph[at].progress = Progress::Retired {
        reason,
        replaced_by: None,
    };
    record_run(tx, context.clock, run, "graph_node_retired")?;
    let seen = Seen::gather(tx, run)?;
    let after = enabled(run, &seen);
    Ok(changed(
        run,
        vec![node.to_owned()],
        Some(State::Retired),
        &before,
        &after,
    ))
}

// ---------------------------------------------------------------------
// What the rules answer

fn triggers(records: &dyn Records, run: &Run, seen: &Seen<'_>) -> Result<graph::Triggers> {
    let mut found = graph::Triggers::default();
    for (tag, entry) in &seen.journal {
        let Some(criterion) = tag.strip_prefix("intent:") else {
            continue;
        };
        if entry.kind == EntryKind::Finding.as_str() && seen.criterion_named(criterion).is_some() {
            found.intent_findings.push(graph::IntentFinding {
                tag: tag.clone(),
                criterion: criterion.to_owned(),
            });
        }
    }
    found.intent_findings.dedup();
    // A criterion's checks, oldest first, as the run clock numbers them.
    let integrated_at = run
        .assignments
        .iter()
        .filter_map(|assignment| match &assignment.state {
            assignments::AssignmentState::Integrated { attempts, .. } => Some(*attempts),
            _ => None,
        })
        .min();
    if let Some(since) = integrated_at {
        for criterion in run.criteria.iter().filter(|c| c.dropped.is_none()) {
            let Proof::Check { verifier, case, .. } = &criterion.proof else {
                continue;
            };
            let results: Vec<(usize, &Attempt, bool)> = run
                .attempts
                .iter()
                .enumerate()
                .filter(|(_, attempt)| !attempt.probe)
                .filter_map(|(ordinal, attempt)| {
                    criteria::observed(attempt, verifier, case.as_deref())
                        .map(|passed| (ordinal, attempt, passed))
                })
                .collect();
            // The trailing run of failures started after the integration, and
            // something passed before it: the criterion turned red.
            let streak = results
                .iter()
                .rev()
                .take_while(|(_, _, passed)| !passed)
                .count();
            if streak == 0 || streak == results.len() {
                continue;
            }
            let (ordinal, attempt, _) = results[results.len() - streak];
            if ordinal as u32 >= since {
                found.red_after_integrate.push(graph::RedCriterion {
                    criterion: criterion.id.clone(),
                    attempt: attempt.id.clone(),
                });
            }
        }
    }
    for (verifier, identity) in report_gate::stale(run) {
        found
            .stale_qualifications
            .push(graph::StaleQualification { verifier, identity });
    }
    let edit_clocks: Vec<u32> = records
        .session_events(None, Some(&run.id), None)?
        .into_iter()
        .filter(|record| record.run_id.as_deref() == Some(run.id.as_str()))
        .filter_map(|record| match record.event.observation {
            Observation::Edit { attempts, .. } => attempts,
            _ => None,
        })
        .collect();
    let facts = observe::facts(run, run.baseline.clone())?;
    found.repeated_failures = graph::repeated_failures(&facts.criteria, &edit_clocks);
    Ok(found)
}

/// Create the nodes the rules prescribe for what the run shows now.
/// Returns the identifiers of the ones it added.
pub fn prescribe(context: RunContext<'_>, run_id: &str) -> Result<Vec<String>> {
    let proposals = {
        let records = context.store.read()?;
        let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
        let seen = Seen::gather(records.as_ref(), &run)?;
        let found = triggers(records.as_ref(), &run, &seen)?;
        graph::prescribe(&graph::RULES, &found, &run.graph, &run.scope)
    };
    if proposals.is_empty() {
        return Ok(Vec::new());
    }
    let response =
        super::porcelain::submit_now(context, run_id, Input::GraphPrescribe { nodes: proposals })?;
    Ok(match response.disposition {
        Disposition::GraphChanged(change) => change.nodes,
        _ => Vec::new(),
    })
}

// ---------------------------------------------------------------------
// Reading the graph

#[derive(Serialize)]
pub struct NodeView {
    pub id: String,
    pub kind: graph::Kind,
    pub title: String,
    pub state: State,
    /// Slots satisfied out of slots needed.
    pub slots: graph::Counter,
    /// The slots not satisfied yet.
    pub waiting_for: Vec<String>,
    pub depends_on: Vec<graph::Dependency>,
    pub estimate: u32,
    pub reads: Vec<String>,
    pub writes: Vec<String>,
    pub must_leave: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

#[derive(Serialize)]
pub struct GraphView {
    pub run_id: String,
    pub revision: String,
    pub nodes: Vec<NodeView>,
}

fn load(context: RunContext<'_>, run_id: &str) -> Result<Run> {
    let records = context.store.read()?;
    Ok(load_run(records.as_ref(), run_id)?.ok_or("unknown run")?)
}

/// Every node, where it is, and what it waits for.
pub fn show(context: RunContext<'_>, run_id: &str) -> Result<GraphView> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let seen = Seen::gather(records.as_ref(), &run)?;
    let counts = graph::counters(&run.graph, &seen);
    let nodes = run
        .graph
        .iter()
        .enumerate()
        .map(|(at, node)| {
            let (agent, commit, reason) = match &node.progress {
                Progress::Fired { agent, .. } => (Some(agent.clone()), None, None),
                Progress::Done { commit } => (None, commit.clone(), None),
                Progress::Failed { reason } | Progress::Retired { reason, .. } => {
                    (None, None, Some(reason.clone()))
                }
                Progress::Open => (None, None, None),
            };
            NodeView {
                id: node.id.clone(),
                kind: node.kind,
                title: node.title.clone(),
                state: graph::state(node, counts[at]),
                slots: counts[at],
                waiting_for: unsatisfied(&run, &seen, at),
                depends_on: graph::dependencies(&run.graph, at),
                estimate: node.estimate,
                reads: node.reads.clone(),
                writes: node.writes.clone(),
                must_leave: node.outputs.iter().map(ToString::to_string).collect(),
                agent,
                commit,
                reason,
                origin: node.origin.clone(),
            }
        })
        .collect();
    Ok(GraphView {
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        nodes,
    })
}

#[derive(Serialize)]
pub struct ReadyNode {
    pub id: String,
    pub kind: graph::Kind,
    pub title: String,
    pub estimate: u32,
    pub needs: graph::Needs,
    pub reads: Vec<String>,
    pub writes: Vec<String>,
}

#[derive(Serialize)]
pub struct NextReport {
    pub run_id: String,
    pub revision: String,
    /// Nodes the rules just created.
    pub prescribed: Vec<String>,
    /// Launch these, in this order: the critical path first, then creation
    /// order.
    pub ready: Vec<ReadyNode>,
    /// Enabled nodes that resources hold back.
    pub held: Vec<graph::Waiting>,
    pub fired: usize,
    pub limit: usize,
    /// Nodes that wait for a failed or retired one nothing replaced.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub stuck: std::collections::BTreeMap<String, BTreeSet<String>>,
}

/// The nodes to launch now. The rules run first, so a red criterion or a
/// stale qualification has its node before the answer is computed.
pub fn next(context: RunContext<'_>, run_id: &str) -> Result<NextReport> {
    let prescribed = prescribe(context, run_id)?;
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let seen = Seen::gather(records.as_ref(), &run)?;
    let found = graph::ready(&run.graph, &seen, limits(&run));
    let ready = found
        .ready
        .iter()
        .filter_map(|id| run.graph.iter().find(|node| &node.id == id))
        .map(|node| ReadyNode {
            id: node.id.clone(),
            kind: node.kind,
            title: node.title.clone(),
            estimate: node.estimate,
            needs: graph::needs(node),
            reads: node.reads.clone(),
            writes: node.writes.clone(),
        })
        .collect();
    Ok(NextReport {
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        prescribed,
        ready,
        held: found.held,
        fired: found.fired,
        limit: found.limit,
        stuck: graph::blocked_by_failure(&run.graph),
    })
}

#[derive(Serialize)]
pub struct PlanReport {
    pub run_id: String,
    pub revision: String,
    #[serde(flatten)]
    pub plan: graph::Plan,
}

/// Work, span and whether fanning out is worth it.
pub fn plan(context: RunContext<'_>, run_id: &str) -> Result<PlanReport> {
    let run = load(context, run_id)?;
    let plan = graph::plan(&run.graph, run.graph_policy.sequential_below())
        .ok_or("the nodes wait for each other; remove the cycle")?;
    Ok(PlanReport {
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        plan,
    })
}

/// The brief of one node, from its slots alone.
pub fn packet(context: RunContext<'_>, run_id: &str, node: &str) -> Result<graph::Packet> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let at = graph::index_of(&run.graph, node).ok_or_else(|| format!("no node {node}"))?;
    let seen = Seen::gather(records.as_ref(), &run)?;
    let request = graph::Observations::entries(&seen, "request")
        .into_iter()
        .next()
        .map(|entry| entry.text)
        .or_else(|| {
            run.task_revisions
                .first()
                .and_then(|revision| revision.initial_outcome().map(str::to_owned))
        });
    let task = graph::Task {
        request,
        criteria: run
            .criteria
            .iter()
            .filter(|criterion| criterion.dropped.is_none())
            .map(|criterion| (criterion.id.clone(), criterion.statement.clone()))
            .collect(),
    };
    Ok(graph::packet(&run.graph, at, &task, &seen))
}

// ---------------------------------------------------------------------
// Transitions from the command line

pub fn add_node(
    context: RunContext<'_>,
    run_id: &str,
    proposal: graph::Proposal,
) -> Result<Response> {
    super::porcelain::submit_now(context, run_id, Input::GraphAdd { node: proposal })
}

pub fn fire_node(
    context: RunContext<'_>,
    run_id: &str,
    node: String,
    agent: String,
    family: Option<String>,
) -> Result<Response> {
    super::porcelain::submit_now(
        context,
        run_id,
        Input::GraphFire {
            node,
            agent,
            family,
        },
    )
}

/// Finish a node. `commit` is resolved to the commit it names before it is
/// recorded, so it matches the one `integrate` lands.
pub fn finish_node(
    context: RunContext<'_>,
    refs: &dyn Refs,
    run_id: &str,
    node: String,
    commit: Option<String>,
) -> Result<Response> {
    let commit = match commit {
        Some(name) => {
            let repository = load(context, run_id)?.repository;
            Some(
                refs.commit(&repository, &name)?
                    .ok_or_else(|| format!("{name} names no commit"))?,
            )
        }
        None => None,
    };
    super::porcelain::submit_now(context, run_id, Input::GraphDone { node, commit })
}

pub fn fail_node(
    context: RunContext<'_>,
    run_id: &str,
    node: String,
    reason: String,
) -> Result<Response> {
    super::porcelain::submit_now(context, run_id, Input::GraphFail { node, reason })
}

pub fn retire_node(
    context: RunContext<'_>,
    run_id: &str,
    node: String,
    reason: String,
) -> Result<Response> {
    super::porcelain::submit_now(context, run_id, Input::GraphRetire { node, reason })
}

/// The nodes a hook may name: enabled, unfired, and allowed by resources.
pub(super) fn ready_ids(records: &dyn Records, run: &Run) -> Result<Vec<String>> {
    if run.graph.is_empty() {
        return Ok(Vec::new());
    }
    let seen = Seen::gather(records, run)?;
    Ok(graph::ready(&run.graph, &seen, limits(run)).ready)
}
