//! The run graph in the coordinator (ADR 0077): the nodes a run holds, what
//! the run observed that satisfies their slots, and the transitions that
//! add, fire, finish, fail and retire them. The rules live in
//! [`crate::graph`]; this module reads the run and the journal into the
//! observations those rules take, and writes the result back under the
//! run's writer boundary.

use std::collections::{BTreeMap, BTreeSet};

use super::criteria::Criterion;
use super::opening::{Asked, opening, proved};
use super::ports::{Refs, SessionRecord};
use super::*;
use crate::detect::{EntryKind, Observation};
use crate::graph::{self, Halt, Limits, Node, Outcome, Progress, State};
use crate::lease::{self, Activity, Claim, Lease, Lock, Reading};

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
    /// What a reclaim took back, and where the previous owner left its work.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recovered: Vec<Recovery>,
    /// The integration slot a transition took or released.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
}

/// What a reclaim records of the owner it took a node or slot from.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Recovery {
    /// `node:ID` or `slot:TARGET`.
    pub subject: String,
    pub previous_owner: String,
    pub lease: Reading,
    /// What the owner last did in the run, and when.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event: Option<LastEvent>,
    /// The worktree it worked in. Reclaim deletes nothing: start from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// The commit HEAD names in that worktree, when it can be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_head: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct LastEvent {
    pub at_ms: u64,
    pub via: String,
}

/// Everything one answer reads from the run, taken once: the run, and the
/// journal entries that carry a tag.
pub(super) struct Seen<'a> {
    run: &'a Run,
    journal: Vec<(String, graph::Entry)>,
    /// When each lease's owner was active (ADR 0097).
    activity: Activity,
    /// The latest activity of each owner on each subject: when, how, where.
    last: BTreeMap<(String, String), (u64, String, Option<String>)>,
}

impl<'a> Seen<'a> {
    pub(super) fn gather(records: &dyn Records, run: &'a Run) -> Result<Self> {
        let mut journal = Vec::new();
        let mut activity = Activity::default();
        let mut last = BTreeMap::new();
        for record in records.session_events(None, Some(&run.id), None)? {
            if record.run_id.as_deref() != Some(run.id.as_str()) {
                continue;
            }
            if let Observation::Heartbeat {
                subject,
                owner,
                via,
            } = &record.event.observation
            {
                let at = record.event.at_ms;
                activity.note(subject, owner, at);
                let newer = last
                    .get(&(subject.clone(), owner.clone()))
                    .is_none_or(|(before, ..): &(u64, String, Option<String>)| at >= *before);
                if newer {
                    last.insert(
                        (subject.clone(), owner.clone()),
                        (at, via.clone(), record.event.repo.clone()),
                    );
                }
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
        Ok(Self {
            run,
            journal,
            activity,
            last,
        })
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
            // A comparison, a repro or a property is passing once Haydn's own
            // evidence is there; until then nothing was observed, so it is not
            // failing.
            Proof::Comparison { .. }
            | Proof::Repro { .. }
            | Proof::Property { .. }
            | Proof::Counterexample { .. } => {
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
        recovered: Vec::new(),
        slot: None,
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
    grant: Grant,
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
        Progress::Fired {
            agent: holder,
            lease,
            ..
        } => {
            let seen = Seen::gather(tx, run)?;
            return Ok(refire(
                context,
                run,
                &seen,
                node,
                holder,
                lease.as_ref(),
                agent,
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
    if run.graph[at].kind == graph::Kind::Decision {
        return Ok(refused(
            run,
            node,
            format!("node {node} is a decision: ask it and answer it with `graph decide`"),
            Vec::new(),
        ));
    }
    if let Some(found) = graph::fog(&run.graph)
        .into_iter()
        .find(|found| found.node == node)
    {
        return Ok(refused(
            run,
            node,
            format!(
                "node {node} is in fog: decision {} is not answered yet; ask it and answer it with `graph decide`",
                found.blocked_by.join(", ")
            ),
            found.blocked_by,
        ));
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
    let ttl_ms = grant
        .ttl_ms
        .unwrap_or_else(|| run.graph_policy.lease_ttl_ms());
    run.graph[at].progress = Progress::Fired {
        agent: agent.to_owned(),
        family,
        lease: Some(Lease::new(
            agent,
            context.clock.now_ms(),
            ttl_ms,
            grant.worktree,
        )),
    };
    if run.graph[at].kind == graph::Kind::Integrate {
        note_integrator(run, agent);
    }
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
                hypothesis: None,
                source: None,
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
    agent: Option<String>,
) -> Result<Response> {
    let at = match node_at(run, node) {
        Ok(at) => at,
        Err(response) => return Ok(*response),
    };
    if run.graph[at].kind == graph::Kind::Decision {
        return Ok(refused(
            run,
            node,
            format!("node {node} is a decision: it is done when answered, with `graph decide`"),
            Vec::new(),
        ));
    }
    let seen = Seen::gather(tx, run)?;
    match &run.graph[at].progress {
        Progress::Fired { .. } => {
            if let Some(held) = fenced(context, run, &seen, node, "done", agent.as_deref()) {
                return Ok(held);
            }
        }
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

/// Answer the decision at the frontier. Its parents are answered, and the
/// answer says who gave it: a ruling, a decision record or the operator.
pub(super) fn decide(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    node: &str,
    answer: graph::Answer,
) -> Result<Response> {
    let at = match node_at(run, node) {
        Ok(at) => at,
        Err(response) => return Ok(*response),
    };
    if run.graph[at].kind != graph::Kind::Decision {
        return Ok(refused(
            run,
            node,
            format!("node {node} is not a decision"),
            Vec::new(),
        ));
    }
    if !text(&answer.text, 1000)
        || answer
            .reference
            .as_deref()
            .is_some_and(|text_| !text(text_, 128))
    {
        return Ok(reject(
            "an answer is 1 to 1000 printable characters, and its reference 1 to 128",
        ));
    }
    if answer.by != graph::Authority::Operator && answer.reference.is_none() {
        return Ok(reject(
            "a ruling or a decision record gives the answer: name it with `--ref ID`",
        ));
    }
    if !matches!(run.graph[at].progress, Progress::Open) {
        return Ok(refused(
            run,
            node,
            format!("decision {node} is already answered, failed or retired"),
            Vec::new(),
        ));
    }
    let seen = Seen::gather(tx, run)?;
    let missing = unsatisfied(run, &seen, at);
    if !missing.is_empty() {
        return Ok(refused(
            run,
            node,
            format!("decision {node} is not at the frontier: its parent is not answered"),
            missing,
        ));
    }
    let before = enabled(run, &seen);
    drop(seen);
    run.graph[at].answer = Some(answer);
    run.graph[at].progress = Progress::Done { commit: None };
    record_run(tx, context.clock, run, "graph_decision_answered")?;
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
    agent: Option<String>,
) -> Result<Response> {
    let at = match node_at(run, node) {
        Ok(at) => at,
        Err(response) => return Ok(*response),
    };
    if !text(&reason, 500) {
        return Ok(reject("a failure reason is 1 to 500 printable characters"));
    }
    if let Some(held) = fenced(
        context,
        run,
        &Seen::gather(tx, run)?,
        node,
        "failure",
        agent.as_deref(),
    ) {
        return Ok(held);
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
    agent: Option<String>,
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
    if let Some(held) = fenced(
        context,
        run,
        &Seen::gather(tx, run)?,
        node,
        "retirement",
        agent.as_deref(),
    ) {
        return Ok(held);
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
// Leases (ADR 0097)

/// What a fire asks of its lease.
#[derive(Default)]
pub(super) struct Grant {
    pub ttl_ms: Option<u64>,
    pub worktree: Option<String>,
}

pub(super) fn note_integrator(run: &mut Run, agent: &str) {
    if !run.integrators.iter().any(|known| known == agent) {
        run.integrators.push(agent.to_owned());
    }
}

fn node_subject(node: &str) -> String {
    format!("node:{node}")
}

fn slot_subject(target: &str) -> String {
    format!("slot:{target}")
}

/// The slot's say on an integration into `target` by `agent`. The holder
/// integrates. With no holder, a run of one integrator takes the slot for the
/// duration of the integration; a run of several asks the agent to take it
/// first. Another agent's lease blocks, whatever its standing.
pub(super) fn slot_gate(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &Run,
    target: &str,
    agent: Option<&str>,
) -> Result<Option<super::assignments::Blocker>> {
    use super::assignments::Blocker;
    if let Some(lock) = run.locks.iter().find(|lock| lock.target == target) {
        if agent.is_some_and(|agent| lock.lease.owned_by(agent)) {
            return Ok(None);
        }
        let seen = Seen::gather(tx, run)?;
        let reading =
            seen.activity
                .read(&slot_subject(target), &lock.lease, context.clock.now_ms());
        return Ok(Some(Blocker::SlotHeld {
            target: target.to_owned(),
            owner: reading.owner,
            state: reading.label,
        }));
    }
    let others = run
        .integrators
        .iter()
        .filter(|known| Some(known.as_str()) != agent)
        .count();
    Ok((others > 0).then(|| Blocker::SlotRequired {
        target: target.to_owned(),
    }))
}

/// Fire on a node that is fired already: the same owner changes nothing, and
/// no other agent steals it, live, in grace or orphaned.
fn refire(
    context: RunContext<'_>,
    run: &Run,
    seen: &Seen<'_>,
    node: &str,
    holder: &str,
    lease: Option<&Lease>,
    agent: &str,
) -> Response {
    let Some(lease) = lease else {
        return if holder == agent {
            refuse(
                Disposition::Unchanged,
                format!("node {node} is already fired by {agent}"),
            )
        } else {
            refused(
                run,
                node,
                format!("node {node} is already fired, by {holder}"),
                Vec::new(),
            )
        };
    };
    let reading = seen
        .activity
        .read(&node_subject(node), lease, context.clock.now_ms());
    match lease::claim(&reading, agent) {
        Claim::NoOp => refuse(
            Disposition::Unchanged,
            format!("node {node} is already fired by {agent}; its lease is unchanged"),
        ),
        Claim::Held(reading) => refused(
            run,
            node,
            format!(
                "node {node} is already fired, by {holder}: {} (expires at {}); only an orphaned node can be reclaimed",
                reading.label, reading.expires_at_ms
            ),
            Vec::new(),
        ),
        Claim::Orphaned(reading) => refused(
            run,
            node,
            format!(
                "node {node} is already fired, by {holder}: {}; take it with `graph reclaim {node}`, then fire it",
                reading.label
            ),
            Vec::new(),
        ),
    }
}

/// Past grace the way forward is `reclaim`.
fn reclaim_hint(reading: &Reading, command: &str) -> String {
    if lease::reclaimable(reading) {
        format!("; take it with `{command}`")
    } else {
        String::new()
    }
}

/// The anti-steal fence: `done`, a failure or a retirement of a node whose
/// lease is live or in grace is refused unless `--agent` names its owner.
fn fenced(
    context: RunContext<'_>,
    run: &Run,
    seen: &Seen<'_>,
    node: &str,
    what: &str,
    agent: Option<&str>,
) -> Option<Response> {
    let Some(Progress::Fired {
        lease: Some(lease), ..
    }) = graph::index_of(&run.graph, node).map(|at| &run.graph[at].progress)
    else {
        return None;
    };
    let reading = seen
        .activity
        .read(&node_subject(node), lease, context.clock.now_ms());
    lease::fence(&reading, agent).err().map(|fenced| {
        refused(
            run,
            node,
            format!(
                "node {node} is held by {} ({}), so {what} by {} is refused{}",
                fenced.owner,
                reading.label,
                fenced.agent,
                reclaim_hint(&reading, &format!("graph reclaim {node}"))
            ),
            Vec::new(),
        )
    })
}

fn last_event(
    seen: &Seen<'_>,
    subject: &str,
    lease: &Lease,
) -> Option<(LastEvent, Option<String>)> {
    seen.last
        .get(&(subject.to_owned(), lease.owner.clone()))
        .map(|(at_ms, via, repo)| {
            (
                LastEvent {
                    at_ms: *at_ms,
                    via: via.clone(),
                },
                repo.clone(),
            )
        })
}

/// What reclaiming `lease` takes back: the previous owner, its last event,
/// its worktree and that worktree's HEAD. Reads only.
fn recovery(
    context: RunContext<'_>,
    seen: &Seen<'_>,
    subject: &str,
    lease: &Lease,
    reading: Reading,
) -> Recovery {
    let last = last_event(seen, subject, lease);
    let worktree = lease
        .worktree
        .clone()
        .or_else(|| last.as_ref().and_then(|(_, repo)| repo.clone()));
    let worktree_head = worktree.as_deref().and_then(|path| {
        context
            .repositories
            .open(std::path::Path::new(path))
            .ok()?
            .head()
            .ok()?
    });
    Recovery {
        subject: subject.to_owned(),
        previous_owner: lease.owner.clone(),
        lease: reading,
        last_event: last.map(|(event, _)| event),
        worktree,
        worktree_head,
    }
}

/// Every lease the run holds that is orphaned, with what a reclaim would
/// record.
fn orphans(context: RunContext<'_>, run: &Run, seen: &Seen<'_>) -> Vec<Recovery> {
    let now = context.clock.now_ms();
    let mut found = Vec::new();
    for node in &run.graph {
        if let Progress::Fired {
            lease: Some(lease), ..
        } = &node.progress
        {
            let subject = node_subject(&node.id);
            let reading = seen.activity.read(&subject, lease, now);
            if lease::reclaimable(&reading) {
                found.push(recovery(context, seen, &subject, lease, reading));
            }
        }
    }
    for lock in &run.locks {
        let subject = slot_subject(&lock.target);
        let reading = seen.activity.read(&subject, &lock.lease, now);
        if lease::reclaimable(&reading) {
            found.push(recovery(context, seen, &subject, &lock.lease, reading));
        }
    }
    found
}

/// Whether an agent holds a lease on the run that is not orphaned: a fired
/// node or an integration slot, live or still in its grace. Only a lease
/// past its grace is nobody's.
pub(super) fn leased(records: &dyn Records, run: &Run, now: u64) -> Result<bool> {
    if run.locks.is_empty()
        && !run
            .graph
            .iter()
            .any(|node| matches!(node.progress, Progress::Fired { lease: Some(_), .. }))
    {
        return Ok(false);
    }
    let seen = Seen::gather(records, run)?;
    let held = |subject: &str, lease: &crate::lease::Lease| {
        !lease::reclaimable(&seen.activity.read(subject, lease, now))
    };
    Ok(run.graph.iter().any(|node| match &node.progress {
        Progress::Fired {
            lease: Some(lease), ..
        } => held(&node_subject(&node.id), lease),
        _ => false,
    }) || run
        .locks
        .iter()
        .any(|lock| held(&slot_subject(&lock.target), &lock.lease)))
}

fn describe(recovery: &Recovery) -> String {
    let last = recovery.last_event.as_ref().map_or_else(
        || "no event since the grant".to_owned(),
        |event| format!("{} at {}", event.via, event.at_ms),
    );
    format!(
        "reclaimed {} from {} ({}); last event: {last}; worktree: {} (HEAD {})",
        recovery.subject,
        recovery.previous_owner,
        recovery.lease.label,
        recovery.worktree.as_deref().unwrap_or("unknown"),
        recovery.worktree_head.as_deref().unwrap_or("unknown"),
    )
}

/// Return an orphaned node (or slot, as `slot:TARGET`) to the run, or every
/// orphaned one. A lease that is live or in grace is refused. Nothing the
/// previous owner left on disk is touched.
pub(super) fn reclaim(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    subject: Option<&str>,
) -> Result<Response> {
    let seen = Seen::gather(tx, run)?;
    let all = orphans(context, run, &seen);
    let now = context.clock.now_ms();
    let chosen: Vec<Recovery> = match subject {
        None => all,
        Some(name) => {
            let wanted = if name.starts_with("slot:") || name.starts_with("node:") {
                name.to_owned()
            } else {
                node_subject(name)
            };
            if let Some(found) = all.into_iter().find(|found| found.subject == wanted) {
                vec![found]
            } else {
                let bare = wanted.split_once(':').map_or("", |(_, rest)| rest);
                let reason = if let Some(lock) = run
                    .locks
                    .iter()
                    .find(|lock| slot_subject(&lock.target) == wanted)
                {
                    let reading = seen.activity.read(&wanted, &lock.lease, now);
                    format!(
                        "{wanted} is held by {}: {}; it is reclaimable after {}",
                        lock.lease.owner, reading.label, reading.reclaimable_after_ms
                    )
                } else {
                    match run
                        .graph
                        .iter()
                        .find(|node| node.id == bare)
                        .map(|n| &n.progress)
                    {
                        Some(Progress::Fired {
                            lease: Some(lease), ..
                        }) => {
                            let reading = seen.activity.read(&wanted, lease, now);
                            format!(
                                "{wanted} is held by {}: {}; it is reclaimable after {}",
                                lease.owner, reading.label, reading.reclaimable_after_ms
                            )
                        }
                        Some(Progress::Fired { agent, .. }) => format!(
                            "{wanted} was fired by {agent} before leases existed, so it never expires"
                        ),
                        Some(_) => format!("{wanted} is not fired: nothing to reclaim"),
                        None => format!("no node or slot {wanted}"),
                    }
                };
                return Ok(refused(run, bare, reason, Vec::new()));
            }
        }
    };
    if chosen.is_empty() {
        return Ok(refuse(
            Disposition::Unchanged,
            "no node or slot is orphaned: nothing to reclaim",
        ));
    }
    let before = enabled(run, &seen);
    drop(seen);
    let mut nodes = Vec::new();
    for found in &chosen {
        match found.subject.split_once(':') {
            Some(("node", id)) => {
                if let Some(at) = graph::index_of(&run.graph, id) {
                    run.graph[at].progress = Progress::Open;
                    nodes.push(id.to_owned());
                }
            }
            Some(("slot", target)) => run.locks.retain(|lock| lock.target != target),
            _ => {}
        }
        let owner = &found.previous_owner;
        tx.save_session_event(&SessionRecord {
            key: format!(
                "journal:note:{}:reclaimed:{}:{owner}:{now}",
                run.id, found.subject
            ),
            session: String::new(),
            run_id: Some(run.id.clone()),
            event: crate::detect::Event {
                observation: Observation::Journal {
                    entry: EntryKind::Note,
                    text: describe(found).chars().take(500).collect(),
                    because: None,
                    instead: None,
                    tag: Some(format!("reclaimed:{}", found.subject.replace("node:", ""))),
                    attached: crate::detect::Attached::default(),
                    hypothesis: None,
                    source: None,
                },
                repo: None,
                tree: None,
                at_ms: now,
            },
        })?;
    }
    record_run(tx, context.clock, run, "graph_lease_reclaimed")?;
    let seen = Seen::gather(tx, run)?;
    let after = enabled(run, &seen);
    let mut response = changed(run, nodes, Some(State::Enabled), &before, &after);
    if let Disposition::GraphChanged(change) = &mut response.disposition {
        change.recovered = chosen;
    }
    Ok(response)
}

/// Take the integration slot of `target`. The same holder asking again
/// changes nothing; another agent's lease, live or in grace, refuses; an
/// orphaned one waits for `reclaim`.
pub(super) fn slot_take(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    target: &str,
    agent: &str,
    ttl_ms: Option<u64>,
) -> Result<Response> {
    if !text(agent, 128) || !text(target, 256) {
        return Ok(reject(
            "an agent and a target are 1 to 256 printable characters",
        ));
    }
    let now = context.clock.now_ms();
    if let Some(lock) = run.locks.iter().find(|lock| lock.target == target) {
        let seen = Seen::gather(tx, run)?;
        let reading = seen.activity.read(&slot_subject(target), &lock.lease, now);
        let owner = lock.lease.owner.clone();
        return Ok(match lease::claim(&reading, agent) {
            Claim::NoOp => refuse(
                Disposition::Unchanged,
                format!("{agent} holds the slot of {target} already"),
            ),
            Claim::Held(reading) => refused(
                run,
                target,
                format!(
                    "the slot of {target} is held by {owner}: {} (expires at {})",
                    reading.label, reading.expires_at_ms
                ),
                Vec::new(),
            ),
            Claim::Orphaned(reading) => refused(
                run,
                target,
                format!(
                    "the slot of {target} is held by {owner}: {}; take it with `graph reclaim slot:{target}`, then take it",
                    reading.label
                ),
                Vec::new(),
            ),
        });
    }
    let ttl = ttl_ms.unwrap_or_else(|| run.graph_policy.lease_ttl_ms());
    run.locks.push(Lock {
        target: target.to_owned(),
        lease: Lease::new(agent, now, ttl, None),
    });
    note_integrator(run, agent);
    record_run(tx, context.clock, run, "graph_slot_taken")?;
    let mut response = changed(run, Vec::new(), None, &BTreeSet::new(), &BTreeSet::new());
    if let Disposition::GraphChanged(change) = &mut response.disposition {
        change.slot = Some(target.to_owned());
    }
    Ok(response)
}

/// Release the slot of `target`. A named agent that does not hold it is
/// refused.
pub(super) fn slot_release(
    context: RunContext<'_>,
    tx: &dyn Transaction,
    run: &mut Run,
    target: &str,
    agent: Option<String>,
) -> Result<Response> {
    let Some(lock) = run.locks.iter().find(|lock| lock.target == target) else {
        return Ok(refuse(
            Disposition::Unchanged,
            format!("the slot of {target} is not held"),
        ));
    };
    let seen = Seen::gather(tx, run)?;
    let reading = seen
        .activity
        .read(&slot_subject(target), &lock.lease, context.clock.now_ms());
    if let Err(fenced) = lease::fence(&reading, agent.as_deref()) {
        return Ok(refused(
            run,
            target,
            format!(
                "the slot of {target} is held by {} ({}), so a release by {} is refused{}",
                fenced.owner,
                reading.label,
                fenced.agent,
                reclaim_hint(&reading, &format!("graph reclaim slot:{target}"))
            ),
            Vec::new(),
        ));
    }
    run.locks.retain(|lock| lock.target != target);
    record_run(tx, context.clock, run, "graph_slot_released")?;
    let mut response = changed(run, Vec::new(), None, &BTreeSet::new(), &BTreeSet::new());
    if let Disposition::GraphChanged(change) = &mut response.disposition {
        change.slot = Some(target.to_owned());
    }
    Ok(response)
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
    /// The lease of a fired node, read at the clock now (ADR 0097).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease: Option<Reading>,
    /// The attempt's commits, kept as a git bundle when it failed or was
    /// retired (ADR 0099).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle: Option<crate::quality::Bundle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub migration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<graph::Answer>,
    /// The unanswered decisions this node waits on; it is `in fog`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub in_fog: Vec<String>,
}

/// One integration slot and its lease.
#[derive(Serialize)]
pub struct SlotView {
    pub target: String,
    pub lease: Reading,
}

#[derive(Serialize)]
pub struct GraphView {
    pub run_id: String,
    pub revision: String,
    pub nodes: Vec<NodeView>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub slots: Vec<SlotView>,
}

/// A lease that is no longer live.
#[derive(Serialize)]
pub struct Lapsed {
    /// `node:ID` or `slot:TARGET`.
    pub subject: String,
    pub owner: String,
    pub standing: lease::Standing,
    /// `lease expired, in grace` or `orphaned: reclaimable`.
    pub label: String,
    pub reclaimable_after_ms: u64,
}

fn lapsed(context: RunContext<'_>, run: &Run, seen: &Seen<'_>) -> Vec<Lapsed> {
    let now = context.clock.now_ms();
    let mut found = Vec::new();
    let mut push = |subject: String, lease: &Lease| {
        let reading = seen.activity.read(&subject, lease, now);
        if reading.standing != lease::Standing::Live {
            found.push(Lapsed {
                subject,
                owner: reading.owner.clone(),
                standing: reading.standing,
                label: reading.label,
                reclaimable_after_ms: reading.reclaimable_after_ms,
            });
        }
    };
    for node in &run.graph {
        if let Progress::Fired {
            lease: Some(lease), ..
        } = &node.progress
        {
            push(node_subject(&node.id), lease);
        }
    }
    for lock in &run.locks {
        push(slot_subject(&lock.target), &lock.lease);
    }
    found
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
    let now = context.clock.now_ms();
    let counts = graph::counters(&run.graph, &seen);
    let fogged = graph::fog(&run.graph);
    let nodes = run
        .graph
        .iter()
        .enumerate()
        .map(|(at, node)| {
            let lease = match &node.progress {
                Progress::Fired {
                    lease: Some(lease), ..
                } => Some(seen.activity.read(&node_subject(&node.id), lease, now)),
                _ => None,
            };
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
                lease,
                bundle: run
                    .bundles
                    .iter()
                    .find(|bundle| bundle.subject == format!("node:{}", node.id))
                    .cloned(),
                migration: node.migration.clone(),
                answer: node.answer.clone(),
                in_fog: fogged
                    .iter()
                    .find(|found| found.node == node.id)
                    .map(|found| found.blocked_by.clone())
                    .unwrap_or_default(),
            }
        })
        .collect();
    let slots = run
        .locks
        .iter()
        .map(|lock| SlotView {
            target: lock.target.clone(),
            lease: seen
                .activity
                .read(&slot_subject(&lock.target), &lock.lease, now),
        })
        .collect();
    Ok(GraphView {
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        nodes,
        slots,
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

/// A question to ask now.
#[derive(Serialize)]
pub struct Question {
    pub id: String,
    pub question: String,
    /// The decision it follows, already answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

#[derive(Serialize)]
pub struct NextReport {
    pub run_id: String,
    pub revision: String,
    /// The decisions to ask, one at a time: their parents are answered.
    pub decisions: Vec<Question>,
    /// Nodes the rules just created.
    pub prescribed: Vec<String>,
    /// Launch these, in this order: the critical path first, then creation
    /// order.
    pub ready: Vec<ReadyNode>,
    /// Enabled nodes that resources hold back.
    pub held: Vec<graph::Waiting>,
    pub fired: usize,
    pub limit: usize,
    /// Leases that are no longer live: in grace, or orphaned and reclaimable
    /// with `graph reclaim` (ADR 0097).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub leases: Vec<Lapsed>,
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
    let decisions = graph::frontier(&run.graph, &seen)
        .iter()
        .filter_map(|id| run.graph.iter().find(|node| &node.id == id))
        .map(|node| Question {
            id: node.id.clone(),
            question: node.title.clone(),
            parent: node.after.first().cloned(),
        })
        .collect();
    Ok(NextReport {
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        decisions,
        prescribed,
        ready,
        held: found.held,
        fired: found.fired,
        limit: found.limit,
        leases: lapsed(context, &run, &seen),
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
    let entry = graph::Observations::entries(&seen, "request")
        .into_iter()
        .next()
        .map(|entry| entry.text);
    let opened = opening(&run, entry, Asked::First);
    let task = graph::Task {
        criteria: proved(&opened),
        request: opened.request,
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

/// What the owner of a fired node says about its lease.
#[derive(Default)]
pub struct Lending {
    pub ttl: Option<String>,
    pub worktree: Option<String>,
}

pub fn fire_node(
    context: RunContext<'_>,
    run_id: &str,
    node: String,
    agent: String,
    family: Option<String>,
    lending: Lending,
) -> Result<Response> {
    let ttl_ms = lending
        .ttl
        .as_deref()
        .map(lease::parse_duration)
        .transpose()?;
    super::porcelain::submit_now(
        context,
        run_id,
        Input::GraphFire {
            node,
            agent,
            family,
            ttl_ms,
            worktree: lending.worktree,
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
    agent: Option<String>,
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
    super::porcelain::submit_now(
        context,
        run_id,
        Input::GraphDone {
            node,
            commit,
            agent,
        },
    )
}

pub fn decide_node(
    context: RunContext<'_>,
    run_id: &str,
    node: String,
    answer: graph::Answer,
) -> Result<Response> {
    super::porcelain::submit_now(context, run_id, Input::GraphDecide { node, answer })
}

pub fn fail_node(
    context: RunContext<'_>,
    run_id: &str,
    node: String,
    reason: String,
    agent: Option<String>,
) -> Result<Response> {
    super::porcelain::submit_now(
        context,
        run_id,
        Input::GraphFail {
            node,
            reason,
            agent,
        },
    )
}

pub fn retire_node(
    context: RunContext<'_>,
    run_id: &str,
    node: String,
    reason: String,
    agent: Option<String>,
) -> Result<Response> {
    super::porcelain::submit_now(
        context,
        run_id,
        Input::GraphRetire {
            node,
            reason,
            agent,
        },
    )
}

/// Reclaim one orphaned node or slot (`slot:TARGET`), or every one.
pub fn reclaim_orphans(
    context: RunContext<'_>,
    run_id: &str,
    subject: Option<String>,
) -> Result<Response> {
    super::porcelain::submit_now(context, run_id, Input::GraphReclaim { node: subject })
}

/// What `graph reclaim --dry-run` reports; it changes nothing.
#[derive(Serialize)]
pub struct ReclaimPlan {
    pub run_id: String,
    pub revision: String,
    pub dry_run: bool,
    pub would_reclaim: Vec<Recovery>,
    /// Leases that are not orphaned yet, and so are refused.
    pub not_reclaimable: Vec<Lapsed>,
}

pub fn reclaim_plan(
    context: RunContext<'_>,
    run_id: &str,
    subject: Option<&str>,
) -> Result<ReclaimPlan> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let seen = Seen::gather(records.as_ref(), &run)?;
    let wanted = subject.map(|name| {
        if name.contains(':') {
            name.to_owned()
        } else {
            node_subject(name)
        }
    });
    let matches = |found: &str| wanted.as_deref().is_none_or(|wanted| wanted == found);
    let would_reclaim = orphans(context, &run, &seen)
        .into_iter()
        .filter(|found| matches(&found.subject))
        .collect();
    let not_reclaimable = lapsed(context, &run, &seen)
        .into_iter()
        .filter(|found| matches(&found.subject) && found.standing != lease::Standing::Orphaned)
        .collect();
    Ok(ReclaimPlan {
        run_id: run.id.clone(),
        revision: run.revision.to_string(),
        dry_run: true,
        would_reclaim,
        not_reclaimable,
    })
}

pub fn take_slot(
    context: RunContext<'_>,
    run_id: &str,
    target: String,
    agent: String,
    ttl: Option<String>,
) -> Result<Response> {
    let ttl_ms = ttl.as_deref().map(lease::parse_duration).transpose()?;
    super::porcelain::submit_now(
        context,
        run_id,
        Input::SlotTake {
            target,
            agent,
            ttl_ms,
        },
    )
}

pub fn release_slot(
    context: RunContext<'_>,
    run_id: &str,
    target: String,
    agent: Option<String>,
) -> Result<Response> {
    super::porcelain::submit_now(context, run_id, Input::SlotRelease { target, agent })
}

/// Every slot the run holds and the integrators it has recorded.
#[derive(Serialize)]
pub struct SlotsReport {
    pub run_id: String,
    pub revision: String,
    pub slots: Vec<SlotView>,
    pub integrators: Vec<String>,
}

pub fn show_slots(context: RunContext<'_>, run_id: &str) -> Result<SlotsReport> {
    let view = show(context, run_id)?;
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    Ok(SlotsReport {
        run_id: view.run_id,
        revision: view.revision,
        slots: view.slots,
        integrators: run.integrators,
    })
}

/// The lease of a fired node, read at the clock now; `None` when the node is
/// not fired or was fired before leases existed. The one reading `recall` and
/// `continue` display.
pub fn node_lease_state(
    context: RunContext<'_>,
    run_id: &str,
    node: &str,
) -> Result<Option<Reading>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let seen = Seen::gather(records.as_ref(), &run)?;
    Ok(run
        .graph
        .iter()
        .find(|found| found.id == node)
        .and_then(|found| match &found.progress {
            Progress::Fired {
                lease: Some(lease), ..
            } => Some(
                seen.activity
                    .read(&node_subject(&found.id), lease, context.clock.now_ms()),
            ),
            _ => None,
        }))
}

/// `graph heartbeat NODE --agent ID`: the owner renews its lease. Another
/// agent's heartbeat is refused. It records an activity event, not a new run
/// revision.
pub fn heartbeat(
    context: RunContext<'_>,
    run_id: &str,
    node: &str,
    agent: &str,
) -> Result<Reading> {
    let tx = context.store.begin()?;
    let run = load_run(tx.as_ref(), run_id)?.ok_or("unknown run")?;
    let lease = match run
        .graph
        .iter()
        .find(|found| found.id == node)
        .map(|found| &found.progress)
    {
        Some(Progress::Fired {
            lease: Some(lease), ..
        }) => lease.clone(),
        Some(Progress::Fired { .. }) => {
            return Err(format!("node {node} was fired before leases existed").into());
        }
        Some(_) => return Err(format!("node {node} is not fired").into()),
        None => return Err(format!("no node {node}").into()),
    };
    if !lease.owned_by(agent) {
        return Err(format!(
            "node {node} is held by {}: {agent} cannot renew it",
            lease.owner
        )
        .into());
    }
    let now = context.clock.now_ms();
    file_heartbeat(
        tx.as_ref(),
        &run.id,
        &node_subject(node),
        agent,
        "heartbeat",
        None,
        now,
    )?;
    let seen = Seen::gather(tx.as_ref(), &run)?;
    let reading = seen.activity.read(&node_subject(node), &lease, now);
    tx.commit()?;
    Ok(reading)
}

fn file_heartbeat(
    tx: &dyn Transaction,
    run: &str,
    subject: &str,
    owner: &str,
    via: &str,
    repo: Option<&str>,
    now: u64,
) -> Result<()> {
    tx.save_session_event(&SessionRecord {
        key: format!("lease:{subject}:{owner}:{}", now / HEARTBEAT_WINDOW_MS),
        session: String::new(),
        run_id: Some(run.to_owned()),
        event: crate::detect::Event {
            observation: Observation::Heartbeat {
                subject: subject.to_owned(),
                owner: owner.to_owned(),
                via: via.to_owned(),
            },
            repo: repo.map(str::to_owned),
            tree: None,
            at_ms: now,
        },
    })?;
    Ok(())
}

/// Events within this window of a recorded renewal record none: a lease is
/// renewed to the window's resolution, never past what the events show.
const HEARTBEAT_WINDOW_MS: u64 = 1_000;

/// The subjects (`node:ID`, `slot:TARGET`) whose lease `agent` holds in the
/// run: its fired nodes and its slots.
pub(super) fn held_by(run: &Run, agent: &str) -> Vec<String> {
    let mut subjects = Vec::new();
    for node in &run.graph {
        if let Progress::Fired {
            lease: Some(lease), ..
        } = &node.progress
            && lease.owned_by(agent)
        {
            subjects.push(node_subject(&node.id));
        }
    }
    for lock in &run.locks {
        if lock.lease.owned_by(agent) {
            subjects.push(slot_subject(&lock.target));
        }
    }
    subjects
}

/// A hook event attributed to `agent` renews every lease the agent holds in
/// the run: its fired nodes and its slots. Another agent's lease is never
/// touched. Returns how many it renewed.
pub(super) fn renew_for(
    tx: &dyn Transaction,
    run: &Run,
    agent: &str,
    via: &str,
    repo: Option<&str>,
    now: u64,
) -> Result<usize> {
    let subjects = held_by(run, agent);
    for subject in &subjects {
        file_heartbeat(tx, &run.id, subject, agent, via, repo, now)?;
    }
    Ok(subjects.len())
}

/// The nodes a hook may name: enabled, unfired, and allowed by resources.
pub(super) fn ready_ids(records: &dyn Records, run: &Run) -> Result<Vec<String>> {
    if run.graph.is_empty() {
        return Ok(Vec::new());
    }
    let seen = Seen::gather(records, run)?;
    Ok(graph::ready(&run.graph, &seen, limits(run)).ready)
}
