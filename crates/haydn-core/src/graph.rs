//! The run as a codelet graph (ADR 0077). Work is a set of nodes, each
//! waiting for events instead of for a coordinator to remember it: a node
//! fires when every input slot is satisfied and resources allow, and it is
//! done only when its required receipts exist.
//!
//! This module is pure. It reads a run's nodes and what the run observed
//! (through [`Observations`]) and answers: which nodes are enabled, which
//! may fire now, what a node still owes, how much work and span the plan
//! has, which nodes the declared rules prescribe, and what brief a node
//! gets. The coordinator reads the store, calls these functions and
//! applies the result; nothing here caches a count. Every answer is
//! recomputed from the nodes and the observations, in creation order, so
//! the same store gives the same answer.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The most nodes one run holds.
pub const MAX_NODES: usize = 200;
/// The most entries in any list a node declares.
pub const MAX_LIST: usize = 64;
/// The most estimate a node may declare, in the unit the model chooses.
pub const MAX_ESTIMATE: u32 = 10_000;
/// Concurrent fired nodes when the policy says nothing.
pub const DEFAULT_MAX_CONCURRENT: usize = 3;
/// Below this parallelism a plan is sequential, when the policy says nothing.
pub const DEFAULT_SEQUENTIAL_BELOW: f64 = 1.5;

/// The root policy's `[graph]` table.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GraphPolicy {
    /// The most nodes fired at once. Default 3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent: Option<u32>,
    /// A plan whose parallelism T1/T∞ is below this is sequential.
    /// Default 1.5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequential_below: Option<f64>,
    /// How long a fire or a slot lease lives without its owner's activity,
    /// as `90s`, `30m` or `2h`. Default 30m (ADR 0097).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_ttl: Option<String>,
}

impl GraphPolicy {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn max_concurrent(&self) -> usize {
        self.max_concurrent
            .map_or(DEFAULT_MAX_CONCURRENT, |limit| limit.clamp(1, 64) as usize)
    }

    /// The lease TTL in milliseconds.
    pub fn lease_ttl_ms(&self) -> u64 {
        self.lease_ttl
            .as_deref()
            .and_then(|text| crate::lease::parse_duration(text).ok())
            .unwrap_or(crate::lease::DEFAULT_TTL_MS)
    }

    pub fn sequential_below(&self) -> f64 {
        self.sequential_below.unwrap_or(DEFAULT_SEQUENTIAL_BELOW)
    }

    /// Why the table cannot be used, when it cannot.
    pub fn check(&self) -> std::result::Result<(), String> {
        if self
            .max_concurrent
            .is_some_and(|limit| !(1..=64).contains(&limit))
        {
            return Err("[graph] max_concurrent is 1 to 64".to_owned());
        }
        if self
            .sequential_below
            .is_some_and(|value| !value.is_finite() || !(1.0..=64.0).contains(&value))
        {
            return Err("[graph] sequential_below is a number from 1 to 64".to_owned());
        }
        if let Some(text) = &self.lease_ttl {
            crate::lease::parse_duration(text)
                .map_err(|why| format!("[graph] lease_ttl: {why}"))?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Research,
    Design,
    Implement,
    Check,
    Review,
    Interrogate,
    Integrate,
    Fix,
    Custom,
    /// A migration's first step: add the new interface beside the old.
    Expand,
    /// Move one consumer to the new interface.
    Migrate,
    /// Remove the old interface, once every consumer has moved.
    Contract,
    /// A question, asked of a ruling, a decision record or the operator.
    Decision,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Research => "research",
            Self::Design => "design",
            Self::Implement => "implement",
            Self::Check => "check",
            Self::Review => "review",
            Self::Interrogate => "interrogate",
            Self::Integrate => "integrate",
            Self::Fix => "fix",
            Self::Custom => "custom",
            Self::Expand => "expand",
            Self::Migrate => "migrate",
            Self::Contract => "contract",
            Self::Decision => "decision",
        }
    }

    /// The kinds whose work is a commit that makes criteria true.
    fn commits(self) -> bool {
        matches!(
            self,
            Self::Implement | Self::Fix | Self::Expand | Self::Migrate | Self::Contract
        )
    }

    /// The three steps of a migration.
    pub fn migrates(self) -> bool {
        matches!(self, Self::Expand | Self::Migrate | Self::Contract)
    }

    /// Nodes that build: fog hides them until the decisions they rest on
    /// are answered.
    pub fn builds(self) -> bool {
        matches!(
            self,
            Self::Implement
                | Self::Fix
                | Self::Check
                | Self::Integrate
                | Self::Custom
                | Self::Expand
                | Self::Migrate
                | Self::Contract
        )
    }
}

impl FromStr for Kind {
    type Err = String;

    fn from_str(word: &str) -> std::result::Result<Self, String> {
        Ok(match word {
            "research" => Self::Research,
            "design" => Self::Design,
            "implement" => Self::Implement,
            "check" => Self::Check,
            "review" => Self::Review,
            "interrogate" => Self::Interrogate,
            "integrate" => Self::Integrate,
            "fix" => Self::Fix,
            "custom" => Self::Custom,
            "expand" => Self::Expand,
            "migrate" => Self::Migrate,
            "contract" => Self::Contract,
            "decision" => Self::Decision,
            other => {
                return Err(format!(
                    "unknown node kind {other:?}: research, design, implement, check, review, interrogate, integrate, fix, custom, expand, migrate, contract or decision"
                ));
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Passing,
    Failing,
}

/// An event a node waits for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "slot", rename_all = "snake_case", deny_unknown_fields)]
pub enum Slot {
    /// The criterion has a passing or failing receipt on the tree, or on
    /// the current candidate when no tree is named.
    Criterion {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tree: Option<String>,
        outcome: Outcome,
    },
    /// Another node is done.
    NodeDone { node: String },
    /// A journal entry carrying the tag exists.
    Entry { tag: String },
    /// A provider review approved the change.
    Approval,
    /// The verifier's qualification is current.
    Qualification { verifier: String },
}

/// A receipt a node must leave to be done.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "receipt", rename_all = "snake_case", deny_unknown_fields)]
pub enum Output {
    /// The criterion is met on the node's own commit, or on the current
    /// candidate when it has none.
    Criterion { id: String },
    /// A journal entry carrying the tag exists.
    Entry { tag: String },
    /// An observed review is recorded for the node's tree.
    Review,
    /// The verifier's qualification is current.
    Qualification { verifier: String },
    /// The commit another node finished was integrated.
    Integrated { node: String },
}

/// A tag, as `log --tag` and the slots and outputs name it: 1 to 128
/// letters, digits and `. _ : -`.
pub fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 128
        && tag
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
}

impl FromStr for Slot {
    type Err = String;

    /// `criterion:ID:passing|failing`, `criterion:ID@TREE:passing|failing`,
    /// `node:ID`, `entry:TAG`, `approval` or `qualified:VERIFIER`.
    fn from_str(text: &str) -> std::result::Result<Self, String> {
        let bad = || {
            format!(
                "slot {text:?} is criterion:ID[@TREE]:passing|failing, node:ID, entry:TAG, approval or qualified:VERIFIER"
            )
        };
        let (head, rest) = text.split_once(':').unwrap_or((text, ""));
        match head {
            "approval" if rest.is_empty() => Ok(Self::Approval),
            "node" if valid_name(rest) => Ok(Self::NodeDone {
                node: rest.to_owned(),
            }),
            "entry" if valid_tag(rest) => Ok(Self::Entry {
                tag: rest.to_owned(),
            }),
            "qualified" if !rest.is_empty() => Ok(Self::Qualification {
                verifier: rest.to_owned(),
            }),
            "criterion" => {
                let (subject, outcome) = rest.rsplit_once(':').ok_or_else(bad)?;
                let outcome = match outcome {
                    "passing" => Outcome::Passing,
                    "failing" => Outcome::Failing,
                    _ => return Err(bad()),
                };
                let (id, tree) = match subject.split_once('@') {
                    Some((id, tree)) => (id, Some(tree.to_owned())),
                    None => (subject, None),
                };
                if !valid_name(id) || tree.as_deref().is_some_and(str::is_empty) {
                    return Err(bad());
                }
                Ok(Self::Criterion {
                    id: id.to_owned(),
                    tree,
                    outcome,
                })
            }
            _ => Err(bad()),
        }
    }
}

impl fmt::Display for Slot {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Criterion { id, tree, outcome } => {
                let outcome = match outcome {
                    Outcome::Passing => "passing",
                    Outcome::Failing => "failing",
                };
                match tree {
                    Some(tree) => write!(out, "criterion {id} {outcome} on {tree}"),
                    None => write!(out, "criterion {id} {outcome} on the current candidate"),
                }
            }
            Self::NodeDone { node } => write!(out, "node {node} is done"),
            Self::Entry { tag } => write!(out, "a journal entry tagged {tag}"),
            Self::Approval => write!(out, "a provider approval"),
            Self::Qualification { verifier } => {
                write!(out, "a current qualification of {verifier}")
            }
        }
    }
}

impl FromStr for Output {
    type Err = String;

    /// `criterion:ID`, `entry:TAG`, `review`, `qualified:VERIFIER` or
    /// `integrated:NODE`.
    fn from_str(text: &str) -> std::result::Result<Self, String> {
        let bad = || {
            format!(
                "output {text:?} is criterion:ID, entry:TAG, review, qualified:VERIFIER or integrated:NODE"
            )
        };
        let (head, rest) = text.split_once(':').unwrap_or((text, ""));
        match head {
            "review" if rest.is_empty() => Ok(Self::Review),
            "criterion" if valid_name(rest) => Ok(Self::Criterion {
                id: rest.to_owned(),
            }),
            "entry" if valid_tag(rest) => Ok(Self::Entry {
                tag: rest.to_owned(),
            }),
            "qualified" if !rest.is_empty() => Ok(Self::Qualification {
                verifier: rest.to_owned(),
            }),
            "integrated" if valid_name(rest) => Ok(Self::Integrated {
                node: rest.to_owned(),
            }),
            _ => Err(bad()),
        }
    }
}

impl fmt::Display for Output {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Criterion { id } => write!(out, "criterion {id} met"),
            Self::Entry { tag } => write!(out, "a journal entry tagged {tag}"),
            Self::Review => write!(out, "an observed review of the node's tree"),
            Self::Qualification { verifier } => {
                write!(out, "a current qualification of {verifier}")
            }
            Self::Integrated { node } => write!(out, "the commit of node {node} integrated"),
        }
    }
}

/// Where a node is in its life.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Progress {
    /// Not launched: dormant or enabled, as its slots say.
    Open,
    Fired {
        /// The agent the node was bound to when it launched.
        agent: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        family: Option<String>,
        /// What the agent holds while it works (ADR 0097). Absent on a node
        /// fired before leases existed, which then never expires.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lease: Option<crate::lease::Lease>,
    },
    /// Its required receipts were checked.
    Done {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
    },
    Failed {
        reason: String,
    },
    /// Withdrawn. A replacement carries its work on.
    Retired {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaced_by: Option<String>,
    },
}

/// What the node's state is for a reader: [`Progress`] with `Open` split
/// by the firing rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Dormant,
    Enabled,
    Fired,
    Done,
    Failed,
    Retired,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Node {
    pub id: String,
    pub kind: Kind,
    pub title: String,
    /// Nodes that must be done first, as the model declared.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    /// Further events the node waits for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slots: Vec<Slot>,
    /// Path globs the node reads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    /// Path globs the node writes. A writer needs a worktree of its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writes: Vec<String>,
    /// The model family the node must run on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    /// The size the model gave it, used only for work and span.
    pub estimate: u32,
    /// What it must leave to be done. Never lowered.
    pub outputs: Vec<Output>,
    /// The rule and the subject that created it; at most one node each.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// The node it replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    /// The migration an expand, migrate or contract node belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration: Option<String>,
    /// What a resolved decision was answered, and by whom.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Answer>,
    pub progress: Progress,
}

/// Who answered a decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Authority {
    /// The user's ruling, quoted by the host.
    Ruling,
    /// A decision record the run kept.
    Record,
    /// The operator, in the chat.
    Operator,
}

impl FromStr for Authority {
    type Err = String;

    fn from_str(word: &str) -> std::result::Result<Self, String> {
        match word {
            "ruling" => Ok(Self::Ruling),
            "record" => Ok(Self::Record),
            "operator" => Ok(Self::Operator),
            other => Err(format!(
                "unknown authority {other:?}: ruling, record or operator"
            )),
        }
    }
}

/// A decision's answer. An answer without an authority is a guess.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Answer {
    pub text: String,
    pub by: Authority,
    /// The ruling or record that gave it; none for the operator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

impl Node {
    fn needs_worktree(&self) -> bool {
        !self.writes.is_empty()
    }
}

/// What the run observed, as the firing rule and the receipts read it.
pub trait Observations {
    /// The latest passing or failing receipt of the criterion on the tree,
    /// or on the current candidate when `tree` is `None`.
    fn criterion(&self, id: &str, tree: Option<&str>) -> Option<Outcome>;
    /// The criterion is met on the tree, by every rule delivery applies,
    /// or on the current candidate when `tree` is `None`.
    fn criterion_met(&self, id: &str, tree: Option<&str>) -> bool;
    /// The run's journal entries carrying the tag, oldest first.
    fn entries(&self, tag: &str) -> Vec<Entry>;
    fn approval(&self) -> bool;
    fn qualification_current(&self, verifier: &str) -> bool;
    /// An observed review is recorded for the tree, or for the current
    /// candidate when `tree` is `None`.
    fn review_recorded(&self, tree: Option<&str>) -> bool;
    fn integrated(&self, commit: &str) -> bool;
}

/// A journal entry as a slot reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Entry {
    pub kind: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub because: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instead: Option<String>,
}

// ---------------------------------------------------------------------
// Paths

/// The leading components of a glob that name no wildcard, and whether a
/// wildcard follows.
fn literal(glob: &str) -> (Vec<&str>, bool) {
    let mut parts = Vec::new();
    for part in glob.split('/') {
        if part.contains(['*', '?', '[', '{']) {
            return (parts, true);
        }
        parts.push(part);
    }
    (parts, false)
}

/// Whether two path globs can name a common path. A path without a wildcard
/// names itself and everything under it; the answer errs toward overlap, so
/// a serialization never misses a conflict.
pub fn paths_overlap(left: &str, right: &str) -> bool {
    let (left, _) = literal(left);
    let (right, _) = literal(right);
    let shared = left.len().min(right.len());
    left[..shared] == right[..shared]
}

fn any_overlap(left: &[String], right: &[String]) -> Option<(String, String)> {
    left.iter().find_map(|mine| {
        right
            .iter()
            .find(|theirs| paths_overlap(mine, theirs))
            .map(|theirs| (mine.clone(), theirs.clone()))
    })
}

/// Why a path glob cannot be declared.
pub fn check_glob(glob: &str) -> std::result::Result<(), String> {
    if glob.is_empty()
        || glob.chars().count() > 200
        || glob.chars().any(char::is_control)
        || glob.starts_with('/')
        || glob
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
    {
        return Err(format!(
            "{glob:?} is not a repository-relative path glob of 1 to 200 characters"
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------
// Dependencies and the firing rule

/// Why one node waits for another.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "why", rename_all = "snake_case")]
pub enum Why {
    /// The model said `--after`, or named a node-done slot.
    Declared,
    /// It reads what the other writes.
    ReadAfterWrite { read: String, written: String },
    /// Both write overlapping paths; the earlier goes first.
    WriteAfterWrite { mine: String, theirs: String },
    /// A migration's order: migrate follows expand, contract follows both.
    Migration { migration: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Dependency {
    pub node: String,
    #[serde(flatten)]
    pub why: Why,
}

pub fn index_of(nodes: &[Node], id: &str) -> Option<usize> {
    nodes.iter().position(|node| node.id == id)
}

/// The node that answers for `id`: itself, or its replacement, following
/// the chain. `None` for a node retired without one.
fn resolve<'a>(nodes: &'a [Node], id: &str) -> Option<&'a Node> {
    let mut at = nodes.get(index_of(nodes, id)?)?;
    for _ in 0..=nodes.len() {
        match &at.progress {
            Progress::Retired {
                replaced_by: Some(next),
                ..
            } => at = nodes.get(index_of(nodes, next)?)?,
            Progress::Retired { .. } => return None,
            _ => return Some(at),
        }
    }
    None
}

fn is_done(nodes: &[Node], id: &str) -> bool {
    resolve(nodes, id).is_some_and(|node| matches!(node.progress, Progress::Done { .. }))
}

fn live(node: &Node) -> bool {
    !matches!(node.progress, Progress::Retired { .. })
}

/// What `nodes[at]` waits for on other nodes: the declared ones, the
/// readers' wait for earlier writers and the writers' wait for earlier
/// writers, in creation order. Retired nodes impose nothing.
pub fn dependencies(nodes: &[Node], at: usize) -> Vec<Dependency> {
    let node = &nodes[at];
    let mut found: Vec<Dependency> = Vec::new();
    let mut add = |dependency: Dependency| {
        if !found.iter().any(|seen| seen.node == dependency.node) {
            found.push(dependency);
        }
    };
    let declared = node
        .after
        .iter()
        .cloned()
        .chain(node.slots.iter().filter_map(|slot| match slot {
            Slot::NodeDone { node } => Some(node.clone()),
            _ => None,
        }));
    for id in declared {
        add(Dependency {
            node: id,
            why: Why::Declared,
        });
    }
    if let Some(migration) = node.migration.as_deref() {
        for other in nodes.iter().filter(|other| {
            live(other) && other.migration.as_deref() == Some(migration) && other.id != node.id
        }) {
            let before = match node.kind {
                Kind::Migrate => other.kind == Kind::Expand,
                Kind::Contract => matches!(other.kind, Kind::Expand | Kind::Migrate),
                _ => false,
            };
            if before {
                add(Dependency {
                    node: other.id.clone(),
                    why: Why::Migration {
                        migration: migration.to_owned(),
                    },
                });
            }
        }
    }
    for earlier in nodes[..at].iter().filter(|earlier| live(earlier)) {
        if let Some((read, written)) = any_overlap(&node.reads, &earlier.writes) {
            add(Dependency {
                node: earlier.id.clone(),
                why: Why::ReadAfterWrite { read, written },
            });
        } else if let Some((mine, theirs)) = any_overlap(&node.writes, &earlier.writes) {
            add(Dependency {
                node: earlier.id.clone(),
                why: Why::WriteAfterWrite { mine, theirs },
            });
        }
    }
    found
}

/// The dependency edges between live nodes, by index, once replacements
/// are followed.
fn predecessors(nodes: &[Node]) -> Vec<Vec<usize>> {
    (0..nodes.len())
        .map(|at| {
            if !live(&nodes[at]) {
                return Vec::new();
            }
            let mut found: Vec<usize> = dependencies(nodes, at)
                .into_iter()
                .filter_map(|dependency| resolve(nodes, &dependency.node))
                .filter_map(|node| index_of(nodes, &node.id))
                .filter(|&other| other != at)
                .collect();
            found.sort_unstable();
            found.dedup();
            found
        })
        .collect()
}

/// A topological order of the live nodes, or `None` when they wait for
/// each other.
fn order(nodes: &[Node]) -> Option<Vec<usize>> {
    let preds = predecessors(nodes);
    let mut waiting: Vec<usize> = preds.iter().map(Vec::len).collect();
    let mut ready: Vec<usize> = (0..nodes.len())
        .filter(|&at| live(&nodes[at]) && waiting[at] == 0)
        .collect();
    let mut sorted = Vec::new();
    while let Some(next) = ready.first().copied() {
        ready.remove(0);
        sorted.push(next);
        for (other, before) in preds.iter().enumerate() {
            if before.contains(&next) {
                waiting[other] -= 1;
                if waiting[other] == 0 {
                    ready.push(other);
                    ready.sort_unstable();
                }
            }
        }
    }
    (sorted.len() == nodes.iter().filter(|node| live(node)).count()).then_some(sorted)
}

/// The graph has no cycle.
pub fn acyclic(nodes: &[Node]) -> bool {
    order(nodes).is_some()
}

/// An input slot of a node, and why it is there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub slot: Slot,
    pub satisfied: bool,
    pub why: Option<Why>,
}

/// Every slot of `nodes[at]`: its declared ones and one node-done slot for
/// each node it waits for.
pub fn inputs(nodes: &[Node], at: usize, obs: &dyn Observations) -> Vec<Input> {
    let mut found: Vec<Input> = Vec::new();
    for dependency in dependencies(nodes, at) {
        found.push(Input {
            satisfied: is_done(nodes, &dependency.node),
            slot: Slot::NodeDone {
                node: dependency.node,
            },
            why: Some(dependency.why),
        });
    }
    for slot in &nodes[at].slots {
        if matches!(slot, Slot::NodeDone { .. }) {
            continue;
        }
        found.push(Input {
            satisfied: satisfied(slot, obs),
            slot: slot.clone(),
            why: None,
        });
    }
    found
}

fn satisfied(slot: &Slot, obs: &dyn Observations) -> bool {
    match slot {
        Slot::Criterion { id, tree, outcome } => {
            obs.criterion(id, tree.as_deref()) == Some(*outcome)
        }
        Slot::NodeDone { .. } => false,
        Slot::Entry { tag } => !obs.entries(tag).is_empty(),
        Slot::Approval => obs.approval(),
        Slot::Qualification { verifier } => obs.qualification_current(verifier),
    }
}

/// How many slots a node needs and how many are satisfied. It is computed
/// from the nodes and the observations each time; nothing stores it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Counter {
    pub needed: usize,
    pub satisfied: usize,
}

impl Counter {
    pub fn enabled(self) -> bool {
        self.satisfied == self.needed
    }
}

pub fn counters(nodes: &[Node], obs: &dyn Observations) -> Vec<Counter> {
    (0..nodes.len())
        .map(|at| {
            let slots = inputs(nodes, at, obs);
            Counter {
                needed: slots.len(),
                satisfied: slots.iter().filter(|input| input.satisfied).count(),
            }
        })
        .collect()
}

pub fn state(node: &Node, counter: Counter) -> State {
    match node.progress {
        Progress::Open if counter.enabled() => State::Enabled,
        Progress::Open => State::Dormant,
        Progress::Fired { .. } => State::Fired,
        Progress::Done { .. } => State::Done,
        Progress::Failed { .. } => State::Failed,
        Progress::Retired { .. } => State::Retired,
    }
}

/// The resources a launch draws on.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The most nodes fired at once.
    pub concurrent: usize,
    /// Why the run takes no new work, when it does not.
    pub halt: Option<Halt>,
}

/// Why a run launches nothing new.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Halt {
    /// A budget of the run is spent.
    Budget,
    /// The run is paused; `checkpoint continue` releases it, with the user's confirmation in the chat.
    Paused,
}

/// Why an enabled node is not ready.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum Held {
    /// As many nodes are fired as the policy allows.
    ConcurrencyLimit { limit: usize },
    /// The run takes no new work.
    Halted { because: Halt },
    /// A fired or earlier-ready node holds paths this one writes.
    PathLocked { by: String, path: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Waiting {
    pub node: String,
    #[serde(flatten)]
    pub held: Held,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Ready {
    /// The nodes to launch, critical path first, then creation order.
    pub ready: Vec<String>,
    /// Enabled nodes that resources hold back.
    pub held: Vec<Waiting>,
    pub fired: usize,
    pub limit: usize,
}

/// Per node, the longest remaining work from its start to the end of the
/// graph, itself included; and the longest path through the graph.
struct Spans {
    /// The remaining work the node starts, to the end of the longest path
    /// from it.
    through: Vec<u64>,
    /// The longest path ending at the node.
    until: Vec<u64>,
    total: u64,
    span: u64,
}

fn weight(node: &Node) -> u64 {
    match node.progress {
        Progress::Done { .. } | Progress::Retired { .. } => 0,
        _ => u64::from(node.estimate),
    }
}

fn spans(nodes: &[Node]) -> Option<Spans> {
    let sorted = order(nodes)?;
    let preds = predecessors(nodes);
    let mut until = vec![0u64; nodes.len()];
    for &at in &sorted {
        let before = preds[at].iter().map(|&p| until[p]).max().unwrap_or(0);
        until[at] = before + weight(&nodes[at]);
    }
    let mut through = vec![0u64; nodes.len()];
    for &at in sorted.iter().rev() {
        let after = (0..nodes.len())
            .filter(|&next| preds[next].contains(&at))
            .map(|next| through[next])
            .max()
            .unwrap_or(0);
        through[at] = weight(&nodes[at]) + after;
    }
    Some(Spans {
        total: nodes.iter().filter(|node| live(node)).map(weight).sum(),
        span: sorted.iter().map(|&at| until[at]).max().unwrap_or(0),
        through,
        until,
    })
}

/// The enabled, unfired nodes resources allow, critical path first and then
/// in creation order.
pub fn ready(nodes: &[Node], obs: &dyn Observations, limits: Limits) -> Ready {
    let counts = counters(nodes, obs);
    let fired: Vec<usize> = (0..nodes.len())
        .filter(|&at| matches!(nodes[at].progress, Progress::Fired { .. }))
        .collect();
    let tail = spans(nodes).map(|spans| spans.through);
    let mut enabled: Vec<usize> = (0..nodes.len())
        .filter(|&at| nodes[at].kind != Kind::Decision)
        .filter(|&at| state(&nodes[at], counts[at]) == State::Enabled)
        .collect();
    enabled.sort_by_key(|&at| {
        (
            std::cmp::Reverse(tail.as_ref().map_or(0, |tail| tail[at])),
            at,
        )
    });
    let mut chosen: Vec<usize> = Vec::new();
    let mut held = Vec::new();
    for at in enabled {
        let node = &nodes[at];
        let waiting = |held: Held| Waiting {
            node: node.id.clone(),
            held,
        };
        if let Some(because) = limits.halt {
            held.push(waiting(Held::Halted { because }));
            continue;
        }
        if fired.len() + chosen.len() >= limits.concurrent {
            held.push(waiting(Held::ConcurrencyLimit {
                limit: limits.concurrent,
            }));
            continue;
        }
        let lock = fired.iter().chain(chosen.iter()).find_map(|&other| {
            any_overlap(&node.writes, &nodes[other].writes)
                .map(|(path, _)| (nodes[other].id.clone(), path))
        });
        if let Some((by, path)) = lock {
            held.push(waiting(Held::PathLocked { by, path }));
            continue;
        }
        chosen.push(at);
    }
    Ready {
        ready: chosen.iter().map(|&at| nodes[at].id.clone()).collect(),
        held,
        fired: fired.len(),
        limit: limits.concurrent,
    }
}

// ---------------------------------------------------------------------
// Work and span

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Recommendation {
    /// Do the work in order in one session: fanning out costs more than
    /// the parallelism returns.
    Sequential,
    /// Launch ready nodes in parallel.
    FanOut,
}

#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct Plan {
    /// Live nodes in the plan, finished ones included, fog excluded.
    pub nodes: usize,
    /// Build nodes still to do whose decisions are answered.
    pub clear: usize,
    /// Build nodes still to do that wait, directly or through others, on an
    /// unanswered decision. They are not planned: no work, no span.
    pub fog: usize,
    /// Each node in fog and the decisions that hold it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub in_fog: Vec<Fog>,
    /// T1: the sum of the estimates of the work still to do.
    pub work: u64,
    /// T∞: the longest chain of estimates through that work.
    pub span: u64,
    /// T1 / T∞; 0 when nothing is left.
    pub parallelism: f64,
    /// A longest chain, first node to last.
    pub critical_path: Vec<String>,
    pub sequential_below: f64,
    pub recommendation: Recommendation,
}

/// Work, span and the recommendation: sequential when the parallelism is
/// below `sequential_below`. `None` when the nodes wait for each other.
pub fn plan(nodes: &[Node], sequential_below: f64) -> Option<Plan> {
    let in_fog = fog(nodes);
    let fogged: BTreeSet<&str> = in_fog.iter().map(|found| found.node.as_str()).collect();
    // A node in fog counts for nothing until its decisions are answered.
    let planned: Vec<Node> = nodes
        .iter()
        .map(|node| {
            let mut node = node.clone();
            if fogged.contains(node.id.as_str()) {
                node.estimate = 0;
            }
            node
        })
        .collect();
    let nodes = planned.as_slice();
    let clear = nodes
        .iter()
        .filter(|node| node.kind.builds() && open_work(node) && !fogged.contains(node.id.as_str()))
        .count();
    let spans = spans(nodes)?;
    let parallelism = if spans.span == 0 {
        0.0
    } else {
        spans.total as f64 / spans.span as f64
    };
    // Walk back from a node that ends the longest path.
    let preds = predecessors(nodes);
    let mut path = Vec::new();
    let mut at = (0..nodes.len())
        .filter(|&at| live(&nodes[at]) && weight(&nodes[at]) > 0)
        .find(|&at| spans.until[at] == spans.span);
    while let Some(current) = at {
        path.push(nodes[current].id.clone());
        at = preds[current]
            .iter()
            .copied()
            .filter(|&p| weight(&nodes[p]) > 0)
            .find(|&p| spans.until[p] + weight(&nodes[current]) == spans.until[current]);
    }
    path.reverse();
    Some(Plan {
        nodes: nodes
            .iter()
            .filter(|node| live(node) && !fogged.contains(node.id.as_str()))
            .count(),
        clear,
        fog: in_fog.len(),
        in_fog,
        work: spans.total,
        span: spans.span,
        parallelism,
        critical_path: path,
        sequential_below,
        recommendation: if parallelism < sequential_below {
            Recommendation::Sequential
        } else {
            Recommendation::FanOut
        },
    })
}

// ---------------------------------------------------------------------
// Decisions and fog

/// A build node and the unanswered decisions it waits on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Fog {
    pub node: String,
    /// The unanswered decisions among everything it waits on, in creation
    /// order.
    pub blocked_by: Vec<String>,
}

fn open_work(node: &Node) -> bool {
    matches!(node.progress, Progress::Open | Progress::Fired { .. })
}

fn unanswered(node: &Node) -> bool {
    node.kind == Kind::Decision && matches!(node.progress, Progress::Open | Progress::Fired { .. })
}

/// The build nodes still to do that depend, directly or through other
/// nodes, on a decision nobody answered. A retired decision asks nothing.
pub fn fog(nodes: &[Node]) -> Vec<Fog> {
    let preds = predecessors(nodes);
    let mut found = Vec::new();
    for at in 0..nodes.len() {
        let node = &nodes[at];
        if !live(node) || !node.kind.builds() || !open_work(node) {
            continue;
        }
        let mut seen = vec![false; nodes.len()];
        let mut stack = preds[at].clone();
        while let Some(next) = stack.pop() {
            if !std::mem::replace(&mut seen[next], true) {
                stack.extend(preds[next].iter().copied());
            }
        }
        let blocked_by: Vec<String> = (0..nodes.len())
            .filter(|&other| seen[other] && unanswered(&nodes[other]))
            .map(|other| nodes[other].id.clone())
            .collect();
        if !blocked_by.is_empty() {
            found.push(Fog {
                node: node.id.clone(),
                blocked_by,
            });
        }
    }
    found
}

/// The decisions to ask now: unanswered ones whose parents are answered.
/// They are asked one at a time, in creation order.
pub fn frontier(nodes: &[Node], obs: &dyn Observations) -> Vec<String> {
    let counts = counters(nodes, obs);
    (0..nodes.len())
        .filter(|&at| nodes[at].kind == Kind::Decision)
        .filter(|&at| state(&nodes[at], counts[at]) == State::Enabled)
        .map(|at| nodes[at].id.clone())
        .collect()
}

// ---------------------------------------------------------------------
// Adding, completing and replanning

/// What the model proposes for one node.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub kind: Kind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slots: Vec<Slot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub writes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    pub estimate: u32,
    /// Receipts it must leave; the kind's default when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<Output>,
    /// The node this one replaces. The old node retires, and what waited
    /// for it waits for this one, which owes at least its receipts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
    /// The rule and subject that prescribed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// The migration an expand, migrate or contract node belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration: Option<String>,
}

fn text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= limit
        && !value.chars().any(char::is_control)
}

fn list<T>(items: &[T], what: &str) -> std::result::Result<(), String> {
    if items.len() > MAX_LIST {
        return Err(format!("{what} exceed {MAX_LIST} entries"));
    }
    Ok(())
}

/// The receipts a kind owes when the proposal names none.
fn default_outputs(proposal: &Proposal, id: &str, nodes: &[Node]) -> Vec<Output> {
    match proposal.kind {
        Kind::Research | Kind::Design | Kind::Interrogate => {
            vec![Output::Entry { tag: id.to_owned() }]
        }
        Kind::Review => vec![Output::Review],
        Kind::Integrate => proposal
            .after
            .iter()
            .filter(|after| resolve(nodes, after).is_some_and(|node| node.kind.commits()))
            .map(|after| Output::Integrated {
                node: after.clone(),
            })
            .collect(),
        Kind::Implement
        | Kind::Fix
        | Kind::Check
        | Kind::Custom
        | Kind::Expand
        | Kind::Migrate
        | Kind::Contract
        | Kind::Decision => Vec::new(),
    }
}

/// The node `proposal` makes, or why it cannot be added. `nodes` is the
/// graph it joins; it is not changed.
pub fn node_from(nodes: &[Node], proposal: Proposal) -> std::result::Result<Node, String> {
    if nodes.len() >= MAX_NODES {
        return Err(format!("a run holds at most {MAX_NODES} nodes"));
    }
    let Proposal {
        id,
        kind,
        title,
        after,
        slots,
        reads,
        writes,
        family,
        estimate,
        outputs,
        replaces,
        origin,
        migration,
    } = proposal.clone();
    let id = match id {
        Some(id) if valid_name(&id) => id,
        Some(_) => return Err("a node identifier is 1 to 128 letters, digits and - _ .".to_owned()),
        None => (nodes.len() + 1..)
            .map(|number| format!("n{number}"))
            .find(|candidate| index_of(nodes, candidate).is_none())
            .unwrap_or_default(),
    };
    if index_of(nodes, &id).is_some() {
        return Err(format!("node {id} already exists"));
    }
    if !text(&title, 200) {
        return Err("a node title is 1 to 200 printable characters".to_owned());
    }
    match (kind.migrates(), &migration) {
        (true, Some(name)) if valid_name(name) => {}
        (true, _) => {
            return Err(format!(
                "a {} node belongs to a migration: add `--migration ID` (1 to 128 letters, digits and - _ .)",
                kind.as_str()
            ));
        }
        (false, Some(_)) => {
            return Err("`--migration` applies to expand, migrate and contract nodes".to_owned());
        }
        (false, None) => {}
    }
    if kind == Kind::Decision {
        if !reads.is_empty() || !writes.is_empty() || !slots.is_empty() || !outputs.is_empty() {
            return Err(
                "a decision asks a question: it reads, writes and owes nothing, and waits only for its parent (`--parent`)"
                    .to_owned(),
            );
        }
        if let Some(parent) = after.iter().find(|parent| {
            !index_of(nodes, parent).is_some_and(|at| nodes[at].kind == Kind::Decision)
        }) {
            return Err(format!(
                "a decision's parent is a decision, and {parent} is not"
            ));
        }
    }
    if !(1..=MAX_ESTIMATE).contains(&estimate) {
        return Err(format!("an estimate is a size from 1 to {MAX_ESTIMATE}"));
    }
    for (items, what) in [
        (reads.len(), "reads"),
        (writes.len(), "writes"),
        (after.len(), "after"),
        (slots.len(), "slots"),
        (outputs.len(), "outputs"),
    ] {
        if items > MAX_LIST {
            return Err(format!("{what} exceed {MAX_LIST} entries"));
        }
    }
    list(&after, "after")?;
    for glob in reads.iter().chain(&writes) {
        check_glob(glob)?;
    }
    if family.as_deref().is_some_and(|family| !valid_name(family)) {
        return Err("a model family is 1 to 128 letters, digits and - _ .".to_owned());
    }
    for slot in &slots {
        match slot {
            Slot::NodeDone { node } if index_of(nodes, node).is_none() => {
                return Err(format!("slot waits for node {node}, which does not exist"));
            }
            Slot::Criterion { id, .. } if !valid_name(id) => {
                return Err(
                    "a criterion identifier is 1 to 128 letters, digits and - _ .".to_owned(),
                );
            }
            _ => {}
        }
    }
    for earlier in &after {
        if index_of(nodes, earlier).is_none() {
            return Err(format!(
                "--after names node {earlier}, which does not exist"
            ));
        }
    }
    let mut outputs = if outputs.is_empty() {
        default_outputs(&proposal, &id, nodes)
    } else {
        outputs
    };
    if let Some(old) = &replaces {
        let Some(previous) = index_of(nodes, old).map(|at| &nodes[at]) else {
            return Err(format!("--replaces names node {old}, which does not exist"));
        };
        match previous.progress {
            Progress::Done { .. } => {
                return Err("a done node is not replaced".to_owned());
            }
            Progress::Retired { .. } => {
                return Err(format!("node {old} is already retired"));
            }
            _ => {}
        }
        // A replacement owes everything the node it replaces owed.
        for owed in &previous.outputs {
            if !outputs.contains(owed) {
                outputs.push(owed.clone());
            }
        }
    }
    for owed in &outputs {
        match owed {
            Output::Integrated { node } if index_of(nodes, node).is_none() => {
                return Err(format!("output names node {node}, which does not exist"));
            }
            Output::Criterion { id } if !valid_name(id) => {
                return Err(
                    "a criterion identifier is 1 to 128 letters, digits and - _ .".to_owned(),
                );
            }
            _ => {}
        }
    }
    if outputs.is_empty() && kind != Kind::Decision {
        return Err(match kind {
            Kind::Implement | Kind::Fix | Kind::Expand | Kind::Migrate | Kind::Contract => format!(
                "a {} node names the criteria it makes true: add `--criterion ID`",
                kind.as_str()
            ),
            Kind::Integrate => {
                "an integrate node follows the implement or fix nodes it lands: add `--after NODE`"
                    .to_owned()
            }
            _ => format!(
                "a {} node needs a receipt that shows it done: add `--output ...`",
                kind.as_str()
            ),
        });
    }
    let node = Node {
        id,
        kind,
        title,
        after,
        slots,
        reads,
        writes,
        family,
        estimate,
        outputs,
        origin,
        replaces,
        migration,
        answer: None,
        progress: Progress::Open,
    };
    let mut grown: Vec<Node> = nodes.to_vec();
    if let Some(old) = &node.replaces {
        let at = index_of(&grown, old).unwrap_or_default();
        grown[at].progress = Progress::Retired {
            reason: format!("replaced by {}", node.id),
            replaced_by: Some(node.id.clone()),
        };
    }
    grown.push(node.clone());
    if !acyclic(&grown) {
        return Err("the node would wait for itself through the nodes it replaces".to_owned());
    }
    Ok(node)
}

/// What a finished node still owes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Missing {
    pub receipt: String,
}

/// The receipts of `nodes[at]` that do not exist yet. `tree` is the tree of
/// the node's own commit, or `None` for the current candidate.
pub fn missing_outputs(
    nodes: &[Node],
    at: usize,
    tree: Option<&str>,
    obs: &dyn Observations,
) -> Vec<Missing> {
    nodes[at]
        .outputs
        .iter()
        .filter(|owed| !match owed {
            Output::Criterion { id } => obs.criterion_met(id, tree),
            Output::Entry { tag } => !obs.entries(tag).is_empty(),
            Output::Review => obs.review_recorded(tree),
            Output::Qualification { verifier } => obs.qualification_current(verifier),
            Output::Integrated { node } => resolve(nodes, node)
                .and_then(|node| match &node.progress {
                    Progress::Done { commit } => commit.as_deref(),
                    _ => None,
                })
                .is_some_and(|commit| obs.integrated(commit)),
        })
        .map(|owed| Missing {
            receipt: match (owed, tree) {
                (Output::Criterion { .. }, Some(tree)) => format!("{owed} on tree {tree}"),
                _ => owed.to_string(),
            },
        })
        .collect()
}

/// Whether finishing the node takes its own commit.
pub fn needs_commit(node: &Node) -> bool {
    node.kind.commits()
        && node
            .outputs
            .iter()
            .any(|owed| matches!(owed, Output::Criterion { .. }))
}

/// The live nodes that name `id` themselves, by `--after` or a node-done
/// slot. A reader's inferred wait for a writer is not one: a retired writer
/// imposes nothing.
pub fn dependents(nodes: &[Node], id: &str) -> Vec<String> {
    (0..nodes.len())
        .filter(|&at| live(&nodes[at]))
        .filter(|&at| {
            dependencies(nodes, at).iter().any(|dependency| {
                dependency.node == id
                    && matches!(dependency.why, Why::Declared | Why::Migration { .. })
            })
        })
        .map(|at| nodes[at].id.clone())
        .collect()
}

/// The leading directory of a glob that names no wildcard: what the run's
/// scope must cover.
pub fn literal_prefix(glob: &str) -> String {
    literal(glob).0.join("/")
}

// ---------------------------------------------------------------------
// Prescription rules

/// What the run shows that a rule can answer. The coordinator reads these
/// from the run; the rules below turn them into nodes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Triggers {
    /// Findings that break the intent a criterion states.
    pub intent_findings: Vec<IntentFinding>,
    /// Criteria whose latest check failed after work was integrated.
    pub red_after_integrate: Vec<RedCriterion>,
    /// Qualifications a changed verifier or environment made stale.
    pub stale_qualifications: Vec<StaleQualification>,
    /// Criteria that failed twice with edits between the failures.
    pub repeated_failures: Vec<RepeatedFailure>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntentFinding {
    /// The journal tag the finding was written under.
    pub tag: String,
    pub criterion: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedCriterion {
    pub criterion: String,
    /// The failed attempt that made it red.
    pub attempt: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaleQualification {
    pub verifier: String,
    /// What the verifier and environment are now.
    pub identity: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepeatedFailure {
    pub criterion: String,
    pub first: String,
    pub second: String,
}

/// The first two failures of a criterion with an edit between them, from
/// the run's attempt clock: a failure is its position among the attempts,
/// and an edit is the number of attempts the run held when it happened.
/// Returns one pair per criterion.
pub fn repeated_failures(
    criteria: &[crate::detect::CriterionFacts],
    edit_clocks: &[u32],
) -> Vec<RepeatedFailure> {
    criteria
        .iter()
        .filter_map(|criterion| {
            criterion.failed.windows(2).find_map(|pair| {
                let [first, second] = pair else { return None };
                edit_clocks
                    .iter()
                    .any(|&clock| clock > first.ordinal && clock <= second.ordinal)
                    .then(|| RepeatedFailure {
                        criterion: criterion.id.clone(),
                        first: first.id.clone(),
                        second: second.id.clone(),
                    })
            })
        })
        .collect()
}

/// An event a rule answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    InterrogateFindingBreaksIntent,
    CriterionRedAfterIntegrate,
    QualificationStale,
    CriterionFailedTwice,
}

/// A slot of a prescribed node, filled from the event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SlotTemplate {
    /// The finding's journal entry.
    FindingEntry,
    /// The event's criterion failing on the current candidate.
    CriterionFailing,
}

/// A receipt of a prescribed node, filled from the event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputTemplate {
    /// The event's criterion met.
    CriterionGreen,
    /// The event's verifier qualified again.
    Requalified,
    /// A journal entry tagged with the node's own identifier.
    OwnEntry,
}

/// The node a rule creates. `{criterion}` and `{verifier}` in the title
/// are replaced by the event's.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
pub struct Template {
    pub kind: Kind,
    pub title: &'static str,
    pub slots: &'static [SlotTemplate],
    pub outputs: &'static [OutputTemplate],
    pub estimate: u32,
    /// The node writes what the run's scope covers.
    pub writes: bool,
}

/// An event that creates a node, declared as data.
#[derive(Clone, Copy, Debug, Serialize, JsonSchema)]
pub struct Rule {
    pub id: &'static str,
    pub when: Trigger,
    pub then: Template,
}

/// The rules every run starts with (ADR 0077).
pub const RULES: [Rule; 4] = [
    Rule {
        id: "finding_breaks_intent",
        when: Trigger::InterrogateFindingBreaksIntent,
        then: Template {
            kind: Kind::Fix,
            title: "Fix the finding that breaks {criterion}",
            slots: &[SlotTemplate::FindingEntry],
            outputs: &[OutputTemplate::CriterionGreen],
            estimate: 2,
            writes: true,
        },
    },
    Rule {
        id: "criterion_red_after_integrate",
        when: Trigger::CriterionRedAfterIntegrate,
        then: Template {
            kind: Kind::Fix,
            title: "Fix {criterion}, red after integrate",
            slots: &[SlotTemplate::CriterionFailing],
            outputs: &[OutputTemplate::CriterionGreen],
            estimate: 2,
            writes: true,
        },
    },
    Rule {
        id: "qualification_stale",
        when: Trigger::QualificationStale,
        then: Template {
            kind: Kind::Check,
            title: "Requalify {verifier}",
            slots: &[],
            outputs: &[OutputTemplate::Requalified],
            estimate: 1,
            writes: false,
        },
    },
    Rule {
        id: "criterion_failed_twice",
        when: Trigger::CriterionFailedTwice,
        then: Template {
            kind: Kind::Research,
            title: "Attack the premise: why {criterion} keeps failing",
            slots: &[],
            outputs: &[OutputTemplate::OwnEntry],
            estimate: 2,
            writes: false,
        },
    },
];

/// One event as a rule sees it: the subject that makes it unique and the
/// words that fill its template.
struct Event<'a> {
    key: String,
    criterion: Option<&'a str>,
    verifier: Option<&'a str>,
    tag: Option<&'a str>,
}

fn events<'a>(trigger: Trigger, found: &'a Triggers) -> Vec<Event<'a>> {
    match trigger {
        Trigger::InterrogateFindingBreaksIntent => found
            .intent_findings
            .iter()
            .map(|finding| Event {
                key: finding.tag.clone(),
                criterion: Some(&finding.criterion),
                verifier: None,
                tag: Some(&finding.tag),
            })
            .collect(),
        Trigger::CriterionRedAfterIntegrate => found
            .red_after_integrate
            .iter()
            .map(|red| Event {
                key: format!("{}:{}", red.criterion, red.attempt),
                criterion: Some(&red.criterion),
                verifier: None,
                tag: None,
            })
            .collect(),
        Trigger::QualificationStale => found
            .stale_qualifications
            .iter()
            .map(|stale| Event {
                key: format!("{}:{}", stale.verifier, stale.identity),
                criterion: None,
                verifier: Some(&stale.verifier),
                tag: None,
            })
            .collect(),
        Trigger::CriterionFailedTwice => found
            .repeated_failures
            .iter()
            .map(|repeat| Event {
                key: format!("{}:{}:{}", repeat.criterion, repeat.first, repeat.second),
                criterion: Some(&repeat.criterion),
                verifier: None,
                tag: None,
            })
            .collect(),
    }
}

/// The nodes `rules` prescribe for what `found` shows, one for each event
/// no node was created for yet, in rule order and then event order. `scope`
/// is what a prescribed writer writes.
pub fn prescribe(
    rules: &[Rule],
    found: &Triggers,
    nodes: &[Node],
    scope: &[String],
) -> Vec<Proposal> {
    let mut made: Vec<Proposal> = Vec::new();
    let taken = |origin: &str, made: &[Proposal]| {
        nodes
            .iter()
            .any(|node| node.origin.as_deref() == Some(origin))
            || made
                .iter()
                .any(|node| node.origin.as_deref() == Some(origin))
    };
    for rule in rules {
        for event in events(rule.when, found) {
            let origin = format!("{}:{}", rule.id, event.key);
            if taken(&origin, &made) {
                continue;
            }
            let template = &rule.then;
            let criterion = event.criterion.unwrap_or_default();
            let verifier = event.verifier.unwrap_or_default();
            let mut slots = Vec::new();
            for slot in template.slots {
                slots.push(match slot {
                    SlotTemplate::FindingEntry => Slot::Entry {
                        tag: event.tag.unwrap_or_default().to_owned(),
                    },
                    SlotTemplate::CriterionFailing => Slot::Criterion {
                        id: criterion.to_owned(),
                        tree: None,
                        outcome: Outcome::Failing,
                    },
                });
            }
            let id = (nodes.len() + made.len() + 1..)
                .map(|number| format!("n{number}"))
                .find(|candidate| {
                    index_of(nodes, candidate).is_none()
                        && made
                            .iter()
                            .all(|node| node.id.as_deref() != Some(candidate))
                })
                .unwrap_or_default();
            let outputs = template
                .outputs
                .iter()
                .map(|owed| match owed {
                    OutputTemplate::CriterionGreen => Output::Criterion {
                        id: criterion.to_owned(),
                    },
                    OutputTemplate::Requalified => Output::Qualification {
                        verifier: verifier.to_owned(),
                    },
                    OutputTemplate::OwnEntry => Output::Entry { tag: id.clone() },
                })
                .collect();
            let span = if scope.is_empty() {
                vec!["**".to_owned()]
            } else {
                scope
                    .iter()
                    .map(|path| path.trim_end_matches('/').to_owned())
                    .collect()
            };
            made.push(Proposal {
                id: Some(id),
                kind: template.kind,
                title: template
                    .title
                    .replace("{criterion}", criterion)
                    .replace("{verifier}", verifier),
                after: Vec::new(),
                slots,
                reads: if template.writes {
                    Vec::new()
                } else {
                    span.clone()
                },
                writes: if template.writes { span } else { Vec::new() },
                family: None,
                estimate: template.estimate,
                outputs,
                replaces: None,
                origin: Some(origin),
                migration: None,
            });
        }
    }
    made
}

// ---------------------------------------------------------------------
// Packets

/// The run-level words every packet opens with.
#[derive(Clone, Debug, Default)]
pub struct Task {
    /// What was first asked for.
    pub request: Option<String>,
    /// Criterion identifiers and their statements.
    pub criteria: Vec<(String, String)>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Packet {
    pub node: String,
    pub kind: Kind,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    pub criteria: Vec<CriterionLine>,
    /// What the node was given: each input slot, and what satisfied it.
    pub inputs: Vec<Given>,
    /// What the node may read and must confine its writes to.
    pub access: Access,
    /// The receipts that make it done.
    pub must_leave: Vec<String>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct CriterionLine {
    pub id: String,
    pub statement: String,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Access {
    pub reads: Vec<String>,
    pub writes: Vec<String>,
}

#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct Given {
    pub slot: String,
    pub satisfied: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<Why>,
    /// Journal entries the slot names, or the finished node's entries.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<Entry>,
    /// The receipt a criterion slot rests on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt: Option<Outcome>,
    /// The commit a finished node left.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

/// The brief of `nodes[at]`, from its slots alone: the run's request and
/// criteria, the receipts and entries on its input slots, and its access
/// declaration. It holds no other node's trajectory and no journal entry
/// beyond the ones its slots name.
pub fn packet(nodes: &[Node], at: usize, task: &Task, obs: &dyn Observations) -> Packet {
    let node = &nodes[at];
    let inputs = inputs(nodes, at, obs)
        .into_iter()
        .map(|input| {
            let slot = input.slot.to_string();
            let mut given = Given {
                slot,
                satisfied: input.satisfied,
                why: input.why,
                entries: Vec::new(),
                receipt: None,
                commit: None,
            };
            match &input.slot {
                Slot::Entry { tag } => given.entries = obs.entries(tag),
                Slot::Criterion { id, tree, .. } => {
                    given.receipt = obs.criterion(id, tree.as_deref());
                }
                Slot::NodeDone { node } => {
                    // Only what the node left: its commit and the entries its
                    // receipts name, never how it got there.
                    if let Some(done) = resolve(nodes, node) {
                        if let Progress::Done { commit } = &done.progress {
                            given.commit.clone_from(commit);
                        }
                        for owed in &done.outputs {
                            if let Output::Entry { tag } = owed {
                                given.entries.extend(obs.entries(tag));
                            }
                        }
                    }
                }
                Slot::Approval | Slot::Qualification { .. } => {}
            }
            given
        })
        .collect();
    Packet {
        node: node.id.clone(),
        kind: node.kind,
        title: node.title.clone(),
        request: task.request.clone(),
        criteria: task
            .criteria
            .iter()
            .map(|(id, statement)| CriterionLine {
                id: id.clone(),
                statement: statement.clone(),
            })
            .collect(),
        inputs,
        access: Access {
            reads: node.reads.clone(),
            writes: node.writes.clone(),
        },
        must_leave: node.outputs.iter().map(ToString::to_string).collect(),
    }
}

/// What a node needs to launch, for `graph next` to say.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Needs {
    pub agent: u32,
    pub worktree: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
}

pub fn needs(node: &Node) -> Needs {
    Needs {
        agent: 1,
        worktree: u32::from(node.needs_worktree()),
        family: node.family.clone(),
    }
}

/// Node identifiers a replanning may no longer wait on: the failed ones
/// nothing replaced.
pub fn blocked_by_failure(nodes: &[Node]) -> BTreeMap<String, BTreeSet<String>> {
    let mut blocked: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for at in 0..nodes.len() {
        if !live(&nodes[at]) || !matches!(nodes[at].progress, Progress::Open) {
            continue;
        }
        for dependency in dependencies(nodes, at) {
            let stuck = match resolve(nodes, &dependency.node) {
                None => true,
                Some(node) => matches!(node.progress, Progress::Failed { .. }),
            };
            if stuck {
                blocked
                    .entry(nodes[at].id.clone())
                    .or_default()
                    .insert(dependency.node);
            }
        }
    }
    blocked
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;
    use crate::detect::{CriterionFacts, FailedAttempt};

    /// What a run observed, as a test sets it.
    #[derive(Default)]
    struct Seen {
        criteria: BTreeMap<(String, Option<String>), Outcome>,
        met: BTreeSet<String>,
        entries: BTreeMap<String, Vec<Entry>>,
        approved: bool,
        qualified: BTreeSet<String>,
        reviewed: bool,
        integrated: BTreeSet<String>,
        asked: RefCell<u32>,
    }

    impl Observations for Seen {
        fn criterion(&self, id: &str, tree: Option<&str>) -> Option<Outcome> {
            *self.asked.borrow_mut() += 1;
            self.criteria
                .get(&(id.to_owned(), tree.map(str::to_owned)))
                .copied()
        }
        fn criterion_met(&self, id: &str, _: Option<&str>) -> bool {
            self.met.contains(id)
        }
        fn entries(&self, tag: &str) -> Vec<Entry> {
            self.entries.get(tag).cloned().unwrap_or_default()
        }
        fn approval(&self) -> bool {
            self.approved
        }
        fn qualification_current(&self, verifier: &str) -> bool {
            self.qualified.contains(verifier)
        }
        fn review_recorded(&self, _: Option<&str>) -> bool {
            self.reviewed
        }
        fn integrated(&self, commit: &str) -> bool {
            self.integrated.contains(commit)
        }
    }

    fn entry(text: &str) -> Entry {
        Entry {
            kind: "finding".to_owned(),
            text: text.to_owned(),
            because: None,
            instead: None,
        }
    }

    fn proposal(id: &str, kind: Kind) -> Proposal {
        Proposal {
            id: Some(id.to_owned()),
            kind,
            title: format!("{id} title"),
            after: Vec::new(),
            slots: Vec::new(),
            reads: Vec::new(),
            writes: Vec::new(),
            family: None,
            estimate: 1,
            outputs: vec![Output::Criterion { id: "C".to_owned() }],
            replaces: None,
            origin: None,
            migration: None,
        }
    }

    fn add(nodes: &mut Vec<Node>, proposal: Proposal) {
        let node = node_from(nodes, proposal).expect("a valid node");
        if let Some(old) = &node.replaces {
            let at = index_of(nodes, old).unwrap();
            nodes[at].progress = Progress::Retired {
                reason: "replaced".to_owned(),
                replaced_by: Some(node.id.clone()),
            };
        }
        nodes.push(node);
    }

    fn set(nodes: &mut [Node], id: &str, progress: Progress) {
        let at = index_of(nodes, id).unwrap();
        nodes[at].progress = progress;
    }

    fn done(commit: &str) -> Progress {
        Progress::Done {
            commit: Some(commit.to_owned()),
        }
    }

    fn open() -> Limits {
        Limits {
            concurrent: 3,
            halt: None,
        }
    }

    fn states(nodes: &[Node], seen: &Seen) -> Vec<(String, State)> {
        let counts = counters(nodes, seen);
        nodes
            .iter()
            .zip(counts)
            .map(|(node, count)| (node.id.clone(), state(node, count)))
            .collect()
    }

    fn state_of(nodes: &[Node], seen: &Seen, id: &str) -> State {
        states(nodes, seen)
            .into_iter()
            .find(|(node, _)| node == id)
            .unwrap()
            .1
    }

    #[test]
    fn a_node_with_no_slots_is_enabled() {
        let mut nodes = Vec::new();
        add(&mut nodes, proposal("a", Kind::Implement));
        assert_eq!(state_of(&nodes, &Seen::default(), "a"), State::Enabled);
    }

    #[test]
    fn a_node_is_enabled_only_when_every_slot_is_satisfied() {
        let mut nodes = Vec::new();
        let mut waiting = proposal("a", Kind::Implement);
        waiting.slots = vec![
            Slot::Entry {
                tag: "design".to_owned(),
            },
            Slot::Criterion {
                id: "C".to_owned(),
                tree: None,
                outcome: Outcome::Failing,
            },
            Slot::Approval,
            Slot::Qualification {
                verifier: "v".to_owned(),
            },
        ];
        add(&mut nodes, waiting);
        let mut seen = Seen::default();
        assert_eq!(state_of(&nodes, &seen, "a"), State::Dormant);
        assert_eq!(
            counters(&nodes, &seen)[0],
            Counter {
                needed: 4,
                satisfied: 0
            }
        );
        seen.entries
            .insert("design".to_owned(), vec![entry("use a queue")]);
        seen.criteria
            .insert(("C".to_owned(), None), Outcome::Failing);
        seen.approved = true;
        // Three of four: still dormant.
        assert_eq!(state_of(&nodes, &seen, "a"), State::Dormant);
        assert_eq!(
            counters(&nodes, &seen)[0],
            Counter {
                needed: 4,
                satisfied: 3
            }
        );
        seen.qualified.insert("v".to_owned());
        assert_eq!(state_of(&nodes, &seen, "a"), State::Enabled);
    }

    #[test]
    fn a_criterion_slot_wants_the_outcome_it_names() {
        let mut nodes = Vec::new();
        let mut waiting = proposal("a", Kind::Fix);
        waiting.slots = vec![Slot::Criterion {
            id: "C".to_owned(),
            tree: Some("T".to_owned()),
            outcome: Outcome::Passing,
        }];
        add(&mut nodes, waiting);
        let mut seen = Seen::default();
        seen.criteria
            .insert(("C".to_owned(), Some("T".to_owned())), Outcome::Failing);
        assert_eq!(state_of(&nodes, &seen, "a"), State::Dormant);
        // The same criterion on another tree says nothing.
        seen.criteria.clear();
        seen.criteria
            .insert(("C".to_owned(), Some("U".to_owned())), Outcome::Passing);
        assert_eq!(state_of(&nodes, &seen, "a"), State::Dormant);
        seen.criteria
            .insert(("C".to_owned(), Some("T".to_owned())), Outcome::Passing);
        assert_eq!(state_of(&nodes, &seen, "a"), State::Enabled);
    }

    #[test]
    fn a_node_waits_for_the_nodes_it_follows_and_the_count_is_recomputed() {
        let mut nodes = Vec::new();
        add(&mut nodes, proposal("a", Kind::Implement));
        let mut later = proposal("b", Kind::Implement);
        later.after = vec!["a".to_owned()];
        add(&mut nodes, later);
        let seen = Seen::default();
        assert_eq!(state_of(&nodes, &seen, "b"), State::Dormant);
        set(
            &mut nodes,
            "a",
            Progress::Fired {
                agent: "x".to_owned(),
                family: None,
                lease: None,
            },
        );
        assert_eq!(state_of(&nodes, &seen, "b"), State::Dormant);
        set(&mut nodes, "a", done("c1"));
        assert_eq!(state_of(&nodes, &seen, "b"), State::Enabled);
        // Nothing is cached: undoing the fact undoes the state.
        set(
            &mut nodes,
            "a",
            Progress::Failed {
                reason: "no".to_owned(),
            },
        );
        assert_eq!(state_of(&nodes, &seen, "b"), State::Dormant);
    }

    #[test]
    fn a_fired_node_stays_fired_when_its_slots_change() {
        let mut nodes = Vec::new();
        let mut node = proposal("a", Kind::Fix);
        node.slots = vec![Slot::Criterion {
            id: "C".to_owned(),
            tree: None,
            outcome: Outcome::Failing,
        }];
        add(&mut nodes, node);
        let mut seen = Seen::default();
        seen.criteria
            .insert(("C".to_owned(), None), Outcome::Failing);
        assert_eq!(state_of(&nodes, &seen, "a"), State::Enabled);
        set(
            &mut nodes,
            "a",
            Progress::Fired {
                agent: "x".to_owned(),
                family: None,
                lease: None,
            },
        );
        seen.criteria
            .insert(("C".to_owned(), None), Outcome::Passing);
        assert_eq!(state_of(&nodes, &seen, "a"), State::Fired);
    }

    #[test]
    fn the_concurrency_limit_holds_a_node_back() {
        let mut nodes = Vec::new();
        for id in ["a", "b", "c"] {
            add(&mut nodes, proposal(id, Kind::Research));
        }
        set(
            &mut nodes,
            "a",
            Progress::Fired {
                agent: "x".to_owned(),
                family: None,
                lease: None,
            },
        );
        let seen = Seen::default();
        let limits = Limits {
            concurrent: 2,
            halt: None,
        };
        let found = ready(&nodes, &seen, limits);
        assert_eq!(found.ready, ["b"]);
        assert_eq!(
            found.held,
            [Waiting {
                node: "c".to_owned(),
                held: Held::ConcurrencyLimit { limit: 2 }
            }]
        );
        assert_eq!((found.fired, found.limit), (1, 2));
        let found = ready(&nodes, &seen, open());
        assert_eq!(found.ready, ["b", "c"]);
        assert!(found.held.is_empty());
    }

    #[test]
    fn a_spent_budget_holds_every_node_back() {
        let mut nodes = Vec::new();
        add(&mut nodes, proposal("a", Kind::Research));
        let found = ready(
            &nodes,
            &Seen::default(),
            Limits {
                concurrent: 3,
                halt: Some(Halt::Budget),
            },
        );
        assert!(found.ready.is_empty());
        assert_eq!(
            found.held[0].held,
            Held::Halted {
                because: Halt::Budget
            }
        );
    }

    #[test]
    fn a_reader_depends_on_the_earlier_writer_of_what_it_reads() {
        let mut nodes = Vec::new();
        let mut writer = proposal("w", Kind::Implement);
        writer.writes = vec!["src/lib".to_owned()];
        add(&mut nodes, writer);
        let mut reader = proposal("r", Kind::Review);
        reader.reads = vec!["src/lib/mod.rs".to_owned()];
        add(&mut nodes, reader);
        let found = dependencies(&nodes, 1);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].node, "w");
        assert!(matches!(found[0].why, Why::ReadAfterWrite { .. }));
        let seen = Seen::default();
        assert_eq!(state_of(&nodes, &seen, "r"), State::Dormant);
        set(&mut nodes, "w", done("c"));
        assert_eq!(state_of(&nodes, &seen, "r"), State::Enabled);
    }

    #[test]
    fn readers_of_the_same_paths_run_in_parallel() {
        let mut nodes = Vec::new();
        let mut writer = proposal("w", Kind::Implement);
        writer.writes = vec!["src".to_owned()];
        add(&mut nodes, writer);
        set(&mut nodes, "w", done("c"));
        for id in ["r1", "r2", "r3"] {
            let mut reader = proposal(id, Kind::Review);
            reader.reads = vec!["src/**".to_owned()];
            add(&mut nodes, reader);
        }
        for at in 1..4 {
            // Each depends on the writer and on no other reader.
            assert_eq!(
                dependencies(&nodes, at)
                    .iter()
                    .map(|d| d.node.as_str())
                    .collect::<Vec<_>>(),
                ["w"]
            );
        }
        let found = ready(&nodes, &Seen::default(), open());
        assert_eq!(found.ready, ["r1", "r2", "r3"]);
    }

    #[test]
    fn writers_of_overlapping_paths_are_serialized_in_creation_order() {
        let mut nodes = Vec::new();
        for (id, path) in [("a", "src/api"), ("b", "src/api/v2"), ("c", "docs")] {
            let mut writer = proposal(id, Kind::Implement);
            writer.writes = vec![path.to_owned()];
            add(&mut nodes, writer);
        }
        assert!(dependencies(&nodes, 0).is_empty());
        let found = dependencies(&nodes, 1);
        assert_eq!(found[0].node, "a");
        assert!(matches!(found[0].why, Why::WriteAfterWrite { .. }));
        // The third writes elsewhere and waits for nobody.
        assert!(dependencies(&nodes, 2).is_empty());
        let found = ready(&nodes, &Seen::default(), open());
        assert_eq!(found.ready, ["a", "c"]);
    }

    #[test]
    fn a_retired_writer_imposes_nothing() {
        let mut nodes = Vec::new();
        let mut writer = proposal("a", Kind::Implement);
        writer.writes = vec!["src".to_owned()];
        add(&mut nodes, writer);
        let mut reader = proposal("b", Kind::Review);
        reader.reads = vec!["src".to_owned()];
        add(&mut nodes, reader);
        set(
            &mut nodes,
            "a",
            Progress::Retired {
                reason: "no longer needed".to_owned(),
                replaced_by: None,
            },
        );
        assert!(dependencies(&nodes, 1).is_empty());
        assert_eq!(state_of(&nodes, &Seen::default(), "b"), State::Enabled);
    }

    #[test]
    fn globs_overlap_when_their_literal_prefixes_do() {
        assert!(paths_overlap("src", "src/lib.rs"));
        assert!(paths_overlap("src/lib.rs", "src"));
        assert!(paths_overlap("src/**", "src/a/b.rs"));
        assert!(paths_overlap("src/*.rs", "src/lib.rs"));
        assert!(paths_overlap("**/*.rs", "anything/at/all"));
        assert!(!paths_overlap("src", "docs"));
        assert!(!paths_overlap("src/a", "src/b"));
        assert!(!paths_overlap("src/a/*.rs", "src/b/*.rs"));
        // Sharing a name prefix is not sharing a directory.
        assert!(!paths_overlap("src", "srcs"));
    }

    #[test]
    fn globs_with_traversal_or_empty_parts_are_refused() {
        for bad in [
            "",
            "/etc",
            "a/../b",
            "a//b",
            "./a",
            ".git/config",
            "a/\u{7}",
        ] {
            assert!(check_glob(bad).is_err(), "{bad:?}");
        }
        assert!(check_glob("crates/*/src/**").is_ok());
    }

    #[test]
    fn critical_path_nodes_come_first_then_creation_order() {
        // a(1) -> long(5) ; side(1) ; both start enabled except long.
        let mut nodes = Vec::new();
        add(&mut nodes, proposal("side", Kind::Research));
        let mut head = proposal("head", Kind::Research);
        head.estimate = 1;
        add(&mut nodes, head);
        let mut long = proposal("long", Kind::Implement);
        long.estimate = 5;
        long.after = vec!["head".to_owned()];
        add(&mut nodes, long);
        add(&mut nodes, proposal("other", Kind::Research));
        let found = ready(&nodes, &Seen::default(), open());
        // `head` starts the 6-long chain; `side` and `other` are 1 each.
        // The limit is 3, so `other` is held back by the limit, not `side`.
        assert_eq!(found.ready, ["head", "side", "other"]);
        let limits = Limits {
            concurrent: 2,
            halt: None,
        };
        let found = ready(&nodes, &Seen::default(), limits);
        assert_eq!(found.ready, ["head", "side"]);
        assert_eq!(found.held[0].node, "other");
    }

    #[test]
    fn a_path_lock_holds_back_a_writer_of_the_same_paths() {
        // Inference orders overlapping writers, so a lock only binds when a
        // node was fired out of order: `a` is created second, depends on
        // `b`, and was fired anyway.
        let mut nodes = Vec::new();
        let mut early = proposal("b", Kind::Implement);
        early.writes = vec!["src/x".to_owned()];
        add(&mut nodes, early);
        let mut late = proposal("a", Kind::Implement);
        late.writes = vec!["src".to_owned()];
        add(&mut nodes, late);
        set(
            &mut nodes,
            "a",
            Progress::Fired {
                agent: "x".to_owned(),
                family: None,
                lease: None,
            },
        );
        let found = ready(&nodes, &Seen::default(), open());
        assert!(found.ready.is_empty());
        assert_eq!(
            found.held,
            [Waiting {
                node: "b".to_owned(),
                held: Held::PathLocked {
                    by: "a".to_owned(),
                    path: "src/x".to_owned()
                },
            }]
        );
    }

    #[test]
    fn a_chain_has_parallelism_one_and_the_plan_is_sequential() {
        let mut nodes = Vec::new();
        add(&mut nodes, proposal("a", Kind::Research));
        for (id, before) in [("b", "a"), ("c", "b"), ("d", "c")] {
            let mut next = proposal(id, Kind::Implement);
            next.after = vec![before.to_owned()];
            add(&mut nodes, next);
        }
        let found = plan(&nodes, 1.5).unwrap();
        assert_eq!((found.work, found.span), (4, 4));
        assert_eq!(found.parallelism, 1.0);
        assert_eq!(found.recommendation, Recommendation::Sequential);
        assert_eq!(found.critical_path, ["a", "b", "c", "d"]);
    }

    #[test]
    fn independent_nodes_have_parallelism_and_the_plan_fans_out() {
        let mut nodes = Vec::new();
        for id in ["a", "b", "c"] {
            let mut node = proposal(id, Kind::Implement);
            node.estimate = 4;
            add(&mut nodes, node);
        }
        let mut join = proposal("j", Kind::Integrate);
        join.after = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        join.estimate = 2;
        join.outputs = vec![Output::Review];
        add(&mut nodes, join);
        let found = plan(&nodes, 1.5).unwrap();
        assert_eq!(found.work, 14);
        assert_eq!(found.span, 6);
        assert!((found.parallelism - 14.0 / 6.0).abs() < 1e-9);
        assert_eq!(found.recommendation, Recommendation::FanOut);
        assert_eq!(found.critical_path.len(), 2);
        assert_eq!(found.critical_path[1], "j");
    }

    #[test]
    fn the_threshold_is_a_policy_value() {
        let mut nodes = Vec::new();
        add(&mut nodes, proposal("a", Kind::Research));
        add(&mut nodes, proposal("b", Kind::Research));
        add(&mut nodes, proposal("c", Kind::Research));
        // work 3, span 1 -> 3.0
        assert_eq!(
            plan(&nodes, 3.0).unwrap().recommendation,
            Recommendation::FanOut
        );
        assert_eq!(
            plan(&nodes, 3.5).unwrap().recommendation,
            Recommendation::Sequential
        );
    }

    #[test]
    fn done_and_retired_work_leaves_the_plan() {
        let mut nodes = Vec::new();
        add(&mut nodes, proposal("a", Kind::Research));
        add(&mut nodes, proposal("b", Kind::Research));
        set(&mut nodes, "a", done("c"));
        let found = plan(&nodes, 1.5).unwrap();
        assert_eq!((found.work, found.span), (1, 1));
        let empty = plan(&[], 1.5).unwrap();
        assert_eq!((empty.work, empty.span, empty.parallelism), (0, 0, 0.0));
        assert_eq!(empty.recommendation, Recommendation::Sequential);
    }

    #[test]
    fn a_done_check_needs_every_receipt() {
        let mut nodes = Vec::new();
        let mut node = proposal("a", Kind::Implement);
        node.outputs = vec![
            Output::Criterion {
                id: "C1".to_owned(),
            },
            Output::Criterion {
                id: "C2".to_owned(),
            },
            Output::Entry {
                tag: "notes".to_owned(),
            },
        ];
        add(&mut nodes, node);
        let mut seen = Seen::default();
        assert_eq!(missing_outputs(&nodes, 0, Some("T"), &seen).len(), 3);
        seen.met.insert("C1".to_owned());
        let missing = missing_outputs(&nodes, 0, Some("T"), &seen);
        assert_eq!(missing.len(), 2);
        assert!(missing[0].receipt.contains("C2") && missing[0].receipt.contains("tree T"));
        seen.met.insert("C2".to_owned());
        seen.entries.insert("notes".to_owned(), vec![entry("n")]);
        assert!(missing_outputs(&nodes, 0, Some("T"), &seen).is_empty());
    }

    #[test]
    fn review_and_interrogate_are_done_by_their_recorded_verdicts() {
        let mut nodes = Vec::new();
        let mut review = proposal("r", Kind::Review);
        review.outputs = Vec::new();
        add(&mut nodes, review);
        let mut interrogate = proposal("i", Kind::Interrogate);
        interrogate.outputs = Vec::new();
        add(&mut nodes, interrogate);
        assert_eq!(nodes[0].outputs, [Output::Review]);
        assert_eq!(
            nodes[1].outputs,
            [Output::Entry {
                tag: "i".to_owned()
            }]
        );
        let mut seen = Seen::default();
        assert_eq!(missing_outputs(&nodes, 0, None, &seen).len(), 1);
        assert_eq!(missing_outputs(&nodes, 1, None, &seen).len(), 1);
        seen.reviewed = true;
        seen.entries
            .insert("i".to_owned(), vec![entry("no break found")]);
        assert!(missing_outputs(&nodes, 0, None, &seen).is_empty());
        assert!(missing_outputs(&nodes, 1, None, &seen).is_empty());
    }

    #[test]
    fn an_integrate_node_owes_the_integration_of_each_commit_it_lands() {
        let mut nodes = Vec::new();
        add(&mut nodes, proposal("a", Kind::Implement));
        let mut land = proposal("land", Kind::Integrate);
        land.after = vec!["a".to_owned()];
        land.outputs = Vec::new();
        add(&mut nodes, land);
        assert_eq!(
            nodes[1].outputs,
            [Output::Integrated {
                node: "a".to_owned()
            }]
        );
        set(&mut nodes, "a", done("c1"));
        let mut seen = Seen::default();
        assert_eq!(missing_outputs(&nodes, 1, None, &seen).len(), 1);
        seen.integrated.insert("c1".to_owned());
        assert!(missing_outputs(&nodes, 1, None, &seen).is_empty());
    }

    #[test]
    fn an_implement_node_names_its_criteria_and_needs_its_commit() {
        let mut bare = proposal("a", Kind::Implement);
        bare.outputs = Vec::new();
        let refused = node_from(&[], bare).unwrap_err();
        assert!(refused.contains("--criterion"));
        let node = node_from(&[], proposal("a", Kind::Implement)).unwrap();
        assert!(needs_commit(&node));
        let research = node_from(&[], proposal("r", Kind::Research)).unwrap();
        assert!(!needs_commit(&research));
    }

    #[test]
    fn a_replacement_owes_what_the_node_it_replaces_owed() {
        let mut nodes = Vec::new();
        let mut old = proposal("a", Kind::Implement);
        old.outputs = vec![Output::Criterion {
            id: "C1".to_owned(),
        }];
        add(&mut nodes, old);
        let mut next = proposal("b", Kind::Implement);
        next.outputs = vec![Output::Criterion {
            id: "C2".to_owned(),
        }];
        next.replaces = Some("a".to_owned());
        add(&mut nodes, next);
        assert!(nodes[1].outputs.contains(&Output::Criterion {
            id: "C1".to_owned()
        }));
        assert!(nodes[1].outputs.contains(&Output::Criterion {
            id: "C2".to_owned()
        }));
        assert!(matches!(nodes[0].progress, Progress::Retired { .. }));
    }

    #[test]
    fn what_waited_for_a_replaced_node_waits_for_its_replacement() {
        let mut nodes = Vec::new();
        add(&mut nodes, proposal("a", Kind::Implement));
        let mut after = proposal("z", Kind::Review);
        after.after = vec!["a".to_owned()];
        add(&mut nodes, after);
        set(
            &mut nodes,
            "a",
            Progress::Failed {
                reason: "no".to_owned(),
            },
        );
        let seen = Seen::default();
        assert!(blocked_by_failure(&nodes).contains_key("z"));
        let mut next = proposal("b", Kind::Implement);
        next.replaces = Some("a".to_owned());
        set(&mut nodes, "a", Progress::Open);
        add(&mut nodes, next);
        assert_eq!(state_of(&nodes, &seen, "z"), State::Dormant);
        assert!(blocked_by_failure(&nodes).is_empty());
        set(&mut nodes, "b", done("c"));
        assert_eq!(state_of(&nodes, &seen, "z"), State::Enabled);
    }

    #[test]
    fn a_done_node_is_not_replaced() {
        let mut nodes = Vec::new();
        add(&mut nodes, proposal("a", Kind::Implement));
        set(&mut nodes, "a", done("c"));
        let mut next = proposal("b", Kind::Implement);
        next.replaces = Some("a".to_owned());
        assert!(node_from(&nodes, next).unwrap_err().contains("done"));
    }

    #[test]
    fn a_replacement_may_not_wait_for_what_waits_for_the_node_it_replaces() {
        let mut nodes = Vec::new();
        add(&mut nodes, proposal("a", Kind::Implement));
        let mut waits = proposal("d", Kind::Review);
        waits.after = vec!["a".to_owned()];
        add(&mut nodes, waits);
        let mut cycle = proposal("b", Kind::Implement);
        cycle.replaces = Some("a".to_owned());
        cycle.after = vec!["d".to_owned()];
        assert!(
            node_from(&nodes, cycle)
                .unwrap_err()
                .contains("wait for itself")
        );
    }

    #[test]
    fn bad_proposals_are_refused_with_the_reason() {
        let nodes = vec![node_from(&[], proposal("a", Kind::Implement)).unwrap()];
        let mut cases: Vec<(Proposal, &str)> = Vec::new();
        let mut duplicate = proposal("a", Kind::Implement);
        duplicate.title = "again".to_owned();
        cases.push((duplicate, "already exists"));
        let mut ghost = proposal("b", Kind::Implement);
        ghost.after = vec!["nope".to_owned()];
        cases.push((ghost, "does not exist"));
        let mut zero = proposal("c", Kind::Implement);
        zero.estimate = 0;
        cases.push((zero, "estimate"));
        let mut glob = proposal("d", Kind::Implement);
        glob.writes = vec!["../outside".to_owned()];
        cases.push((glob, "glob"));
        let mut untitled = proposal("e", Kind::Implement);
        untitled.title = "  ".to_owned();
        cases.push((untitled, "title"));
        let mut named = proposal("bad id", Kind::Implement);
        named.id = Some("bad id".to_owned());
        cases.push((named, "identifier"));
        for (case, reason) in cases {
            let refused = node_from(&nodes, case).unwrap_err();
            assert!(refused.contains(reason), "{refused}");
        }
    }

    #[test]
    fn generated_identifiers_skip_taken_ones() {
        let mut taken = proposal("x", Kind::Implement);
        taken.id = Some("n2".to_owned());
        let nodes = vec![node_from(&[], taken).unwrap()];
        let mut fresh = proposal("x", Kind::Implement);
        fresh.id = None;
        // One node exists, so the next number is 2, which is taken.
        assert_eq!(node_from(&nodes, fresh).unwrap().id, "n3");
    }

    #[test]
    fn slots_and_outputs_read_and_print_as_text() {
        for text in [
            "criterion:C1:failing",
            "criterion:C1@abc123:passing",
            "node:n1",
            "entry:intent:C1",
            "approval",
            "qualified:cargo-test",
        ] {
            let slot: Slot = text.parse().unwrap();
            assert!(!slot.to_string().is_empty());
        }
        assert_eq!(
            "criterion:C1@T:passing".parse::<Slot>().unwrap(),
            Slot::Criterion {
                id: "C1".to_owned(),
                tree: Some("T".to_owned()),
                outcome: Outcome::Passing,
            }
        );
        for bad in [
            "criterion:C1",
            "criterion:C1:green",
            "entry:a b",
            "node:",
            "wat",
        ] {
            assert!(bad.parse::<Slot>().is_err(), "{bad}");
        }
        for text in [
            "criterion:C1",
            "entry:t",
            "review",
            "qualified:v",
            "integrated:n1",
        ] {
            assert!(text.parse::<Output>().is_ok(), "{text}");
        }
        assert!("integrated:".parse::<Output>().is_err());
    }

    fn found() -> Triggers {
        Triggers {
            intent_findings: vec![IntentFinding {
                tag: "intent:C1".to_owned(),
                criterion: "C1".to_owned(),
            }],
            red_after_integrate: vec![RedCriterion {
                criterion: "C2".to_owned(),
                attempt: "a7".to_owned(),
            }],
            stale_qualifications: vec![StaleQualification {
                verifier: "lint".to_owned(),
                identity: "v2".to_owned(),
            }],
            repeated_failures: vec![RepeatedFailure {
                criterion: "C3".to_owned(),
                first: "a1".to_owned(),
                second: "a4".to_owned(),
            }],
        }
    }

    #[test]
    fn the_rules_create_one_node_for_each_event() {
        let made = prescribe(&RULES, &found(), &[], &["crates".to_owned()]);
        assert_eq!(made.len(), 4);
        let by = |kind| made.iter().filter(|node| node.kind == kind).count();
        assert_eq!(
            (by(Kind::Fix), by(Kind::Check), by(Kind::Research)),
            (2, 1, 1)
        );
        let finding = &made[0];
        assert_eq!(
            finding.slots,
            [Slot::Entry {
                tag: "intent:C1".to_owned()
            }]
        );
        assert_eq!(
            finding.outputs,
            [Output::Criterion {
                id: "C1".to_owned()
            }]
        );
        assert_eq!(finding.writes, ["crates"]);
        let red = &made[1];
        assert_eq!(
            red.slots,
            [Slot::Criterion {
                id: "C2".to_owned(),
                tree: None,
                outcome: Outcome::Failing
            }]
        );
        assert_eq!(
            red.outputs,
            [Output::Criterion {
                id: "C2".to_owned()
            }]
        );
        let requalify = &made[2];
        assert_eq!(
            requalify.outputs,
            [Output::Qualification {
                verifier: "lint".to_owned()
            }]
        );
        assert!(requalify.writes.is_empty() && requalify.title.contains("lint"));
        let premise = &made[3];
        assert_eq!(premise.kind, Kind::Research);
        assert!(premise.title.contains("C3") && premise.title.contains("premise"));
        assert_eq!(
            premise.outputs,
            [Output::Entry {
                tag: premise.id.clone().unwrap()
            }]
        );
        // Every prescription can be added as it stands.
        let mut nodes: Vec<Node> = Vec::new();
        for proposal in made {
            let node = node_from(&nodes, proposal).unwrap();
            nodes.push(node);
        }
        assert_eq!(nodes.len(), 4);
    }

    #[test]
    fn a_prescribed_writer_without_a_scope_writes_everything() {
        let made = prescribe(&RULES, &found(), &[], &[]);
        assert_eq!(made[0].writes, ["**"]);
        assert!(check_glob("**").is_ok());
    }

    #[test]
    fn an_event_prescribes_once() {
        let mut nodes: Vec<Node> = Vec::new();
        for proposal in prescribe(&RULES, &found(), &nodes, &[]) {
            let node = node_from(&nodes, proposal).unwrap();
            nodes.push(node);
        }
        assert!(prescribe(&RULES, &found(), &nodes, &[]).is_empty());
        // Even when the node it made was retired or finished.
        for node in &mut nodes {
            node.progress = Progress::Retired {
                reason: "r".to_owned(),
                replaced_by: None,
            };
        }
        assert!(prescribe(&RULES, &found(), &nodes, &[]).is_empty());
        // A new event prescribes a new node, with an unused identifier.
        let mut more = found();
        more.red_after_integrate.push(RedCriterion {
            criterion: "C2".to_owned(),
            attempt: "a9".to_owned(),
        });
        let made = prescribe(&RULES, &more, &nodes, &[]);
        assert_eq!(made.len(), 1);
        assert!(index_of(&nodes, made[0].id.as_deref().unwrap()).is_none());
    }

    #[test]
    fn no_event_prescribes_nothing() {
        assert!(prescribe(&RULES, &Triggers::default(), &[], &[]).is_empty());
    }

    fn failures(id: &str, ordinals: &[u32]) -> CriterionFacts {
        CriterionFacts {
            id: id.to_owned(),
            met: false,
            failed: ordinals
                .iter()
                .map(|&ordinal| FailedAttempt {
                    ordinal,
                    id: format!("a{ordinal}"),
                })
                .collect(),
        }
    }

    #[test]
    fn the_second_failure_with_an_edit_between_is_a_repeat() {
        let criteria = [failures("C", &[1, 4])];
        // An edit when the run held 2 attempts sits between them.
        let found = repeated_failures(&criteria, &[2]);
        assert_eq!(
            found,
            [RepeatedFailure {
                criterion: "C".to_owned(),
                first: "a1".to_owned(),
                second: "a4".to_owned()
            }]
        );
    }

    #[test]
    fn failures_without_an_edit_between_are_not_a_repeat() {
        let criteria = [failures("C", &[1, 4])];
        assert!(repeated_failures(&criteria, &[]).is_empty());
        // Before the first failure or after the second.
        assert!(repeated_failures(&criteria, &[1, 5]).is_empty());
        // One failure is not two.
        assert!(repeated_failures(&[failures("C", &[1])], &[1]).is_empty());
        // Edit exactly when the second attempt began counts: the run held
        // that many attempts when it happened.
        assert_eq!(repeated_failures(&criteria, &[4]).len(), 1);
    }

    #[test]
    fn only_the_first_repeat_of_a_criterion_is_reported() {
        let criteria = [failures("C", &[1, 3, 6])];
        let found = repeated_failures(&criteria, &[2, 5]);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].first.as_str(), found[0].second.as_str()),
            ("a1", "a3")
        );
    }

    #[test]
    fn a_packet_holds_the_slots_the_request_and_the_access_and_nothing_else() {
        let mut nodes = Vec::new();
        let mut research = proposal("research", Kind::Research);
        research.outputs = Vec::new();
        add(&mut nodes, research);
        let mut other = proposal("other", Kind::Implement);
        other.title = "another node's secret trajectory".to_owned();
        add(&mut nodes, other);
        let mut work = proposal("work", Kind::Implement);
        work.after = vec!["research".to_owned()];
        work.slots = vec![Slot::Entry {
            tag: "decision:queue".to_owned(),
        }];
        work.reads = vec!["src".to_owned()];
        work.writes = vec!["src/queue".to_owned()];
        add(&mut nodes, work);
        set(&mut nodes, "research", done("c0"));
        let mut seen = Seen::default();
        seen.entries.insert(
            "research".to_owned(),
            vec![entry("the queue must be bounded")],
        );
        seen.entries.insert(
            "decision:queue".to_owned(),
            vec![entry("use a ring buffer")],
        );
        seen.entries.insert(
            "unrelated".to_owned(),
            vec![entry("the journal holds more than the slots name")],
        );
        let task = Task {
            request: Some("add a bounded queue".to_owned()),
            criteria: vec![("C1".to_owned(), "the queue drops the oldest".to_owned())],
        };
        let given = packet(&nodes, 2, &task, &seen);
        let json = serde_json::to_string(&given).unwrap();
        assert!(json.contains("add a bounded queue"));
        assert!(json.contains("the queue drops the oldest"));
        assert!(json.contains("the queue must be bounded"), "{json}");
        assert!(json.contains("use a ring buffer"));
        assert!(json.contains("src/queue"));
        assert!(json.contains("c0"));
        assert!(!json.contains("secret trajectory"));
        assert!(!json.contains("another node"));
        assert!(!json.contains("holds more than the slots name"));
        assert_eq!(given.inputs.len(), 2);
        assert_eq!(given.access.writes, ["src/queue"]);
    }

    #[test]
    fn the_graph_is_a_dag_by_construction_and_a_cycle_is_detected() {
        let mut nodes = Vec::new();
        add(&mut nodes, proposal("a", Kind::Implement));
        let mut b = proposal("b", Kind::Implement);
        b.after = vec!["a".to_owned()];
        add(&mut nodes, b);
        assert!(acyclic(&nodes));
        nodes[0].after = vec!["b".to_owned()];
        assert!(!acyclic(&nodes));
        assert!(plan(&nodes, 1.5).is_none());
    }

    #[test]
    fn the_policy_table_has_defaults_and_bounds() {
        let policy = GraphPolicy::default();
        assert_eq!(policy.max_concurrent(), 3);
        assert_eq!(policy.sequential_below(), 1.5);
        assert!(policy.is_default() && policy.check().is_ok());
        let tuned = GraphPolicy {
            max_concurrent: Some(5),
            sequential_below: Some(2.0),
            lease_ttl: None,
        };
        assert_eq!((tuned.max_concurrent(), tuned.sequential_below()), (5, 2.0));
        for bad in [
            GraphPolicy {
                max_concurrent: Some(0),
                sequential_below: None,
                lease_ttl: None,
            },
            GraphPolicy {
                max_concurrent: Some(65),
                sequential_below: None,
                lease_ttl: None,
            },
            GraphPolicy {
                max_concurrent: None,
                sequential_below: Some(0.5),
                lease_ttl: None,
            },
            GraphPolicy {
                max_concurrent: None,
                sequential_below: Some(f64::NAN),
                lease_ttl: None,
            },
            GraphPolicy {
                max_concurrent: None,
                sequential_below: None,
                lease_ttl: Some("soon".to_owned()),
            },
        ] {
            assert!(bad.check().is_err());
        }
    }

    #[test]
    fn the_same_store_gives_the_same_answer() {
        let mut nodes = Vec::new();
        for id in ["a", "b", "c", "d"] {
            let mut node = proposal(id, Kind::Implement);
            node.writes = vec![format!("src/{id}")];
            add(&mut nodes, node);
        }
        let seen = Seen::default();
        assert_eq!(ready(&nodes, &seen, open()), ready(&nodes, &seen, open()));
        assert_eq!(counters(&nodes, &seen), counters(&nodes, &seen));
    }

    fn migration_node(id: &str, kind: Kind, migration: &str) -> Proposal {
        let mut node = proposal(id, kind);
        node.migration = Some(migration.to_owned());
        node
    }

    #[test]
    fn a_contract_waits_for_every_migrate_of_its_migration() {
        let mut nodes = Vec::new();
        add(&mut nodes, migration_node("expand", Kind::Expand, "m1"));
        add(&mut nodes, migration_node("move-a", Kind::Migrate, "m1"));
        add(&mut nodes, migration_node("move-b", Kind::Migrate, "m1"));
        add(&mut nodes, migration_node("other", Kind::Migrate, "m2"));
        add(&mut nodes, migration_node("contract", Kind::Contract, "m1"));
        let seen = Seen::default();
        // The migrate nodes wait for the expand; the contract for all of them.
        assert_eq!(state_of(&nodes, &seen, "move-a"), State::Dormant);
        set(&mut nodes, "expand", done("c0"));
        assert_eq!(state_of(&nodes, &seen, "move-a"), State::Enabled);
        assert_eq!(state_of(&nodes, &seen, "other"), State::Enabled);
        set(&mut nodes, "move-a", done("c1"));
        assert_eq!(state_of(&nodes, &seen, "contract"), State::Dormant);
        // `other` belongs to another migration and never held it.
        set(&mut nodes, "move-b", done("c2"));
        assert_eq!(state_of(&nodes, &seen, "contract"), State::Enabled);
    }

    #[test]
    fn a_migrate_that_is_retired_cannot_unblock_the_contract() {
        let mut nodes = Vec::new();
        add(&mut nodes, migration_node("move", Kind::Migrate, "m1"));
        add(&mut nodes, migration_node("contract", Kind::Contract, "m1"));
        assert_eq!(dependents(&nodes, "move"), vec!["contract".to_owned()]);
    }

    #[test]
    fn a_migration_step_names_its_migration_and_no_other_node_does() {
        let nodes = Vec::new();
        assert!(node_from(&nodes, proposal("c", Kind::Contract)).is_err());
        let mut stray = proposal("i", Kind::Implement);
        stray.migration = Some("m".to_owned());
        assert!(node_from(&nodes, stray).is_err());
        assert!(node_from(&nodes, migration_node("e", Kind::Expand, "m")).is_ok());
    }

    fn decision(id: &str, parent: Option<&str>) -> Proposal {
        let mut node = proposal(id, Kind::Decision);
        node.outputs = Vec::new();
        node.after = parent.map(str::to_owned).into_iter().collect();
        node
    }

    fn answer(nodes: &mut [Node], id: &str) {
        let at = index_of(nodes, id).unwrap();
        nodes[at].answer = Some(Answer {
            text: "yes".to_owned(),
            by: Authority::Operator,
            reference: None,
        });
        nodes[at].progress = Progress::Done { commit: None };
    }

    #[test]
    fn only_the_frontier_of_decisions_is_asked() {
        let mut nodes = Vec::new();
        add(&mut nodes, decision("d1", None));
        add(&mut nodes, decision("d2", Some("d1")));
        add(&mut nodes, decision("d3", Some("d1")));
        add(&mut nodes, decision("d4", Some("d2")));
        let seen = Seen::default();
        assert_eq!(frontier(&nodes, &seen), vec!["d1"]);
        answer(&mut nodes, "d1");
        assert_eq!(frontier(&nodes, &seen), vec!["d2", "d3"]);
        answer(&mut nodes, "d2");
        assert_eq!(frontier(&nodes, &seen), vec!["d3", "d4"]);
        // A decision is asked, never launched.
        assert!(ready(&nodes, &seen, open()).ready.is_empty());
    }

    #[test]
    fn a_decision_asks_and_owes_nothing_and_hangs_under_a_decision() {
        let mut nodes = Vec::new();
        add(&mut nodes, proposal("work", Kind::Implement));
        let mut bad = decision("d", None);
        bad.writes = vec!["src".to_owned()];
        assert!(node_from(&nodes, bad).is_err());
        assert!(node_from(&nodes, decision("d", Some("work"))).is_err());
    }

    #[test]
    fn fog_runs_from_an_open_decision_through_everything_that_waits() {
        let mut nodes = Vec::new();
        add(&mut nodes, decision("d1", None));
        add(&mut nodes, decision("d2", Some("d1")));
        let mut direct = proposal("direct", Kind::Implement);
        direct.after = vec!["d2".to_owned()];
        add(&mut nodes, direct);
        let mut through = proposal("through", Kind::Implement);
        through.after = vec!["direct".to_owned()];
        add(&mut nodes, through);
        add(&mut nodes, proposal("clear", Kind::Implement));
        let mut design = proposal("design", Kind::Design);
        design.after = vec!["d1".to_owned()];
        add(&mut nodes, design);
        let found = fog(&nodes);
        let names: Vec<&str> = found.iter().map(|found| found.node.as_str()).collect();
        assert_eq!(names, vec!["direct", "through"]);
        assert_eq!(found[1].blocked_by, vec!["d1", "d2"]);
        // Answering the root leaves the child decision holding them.
        answer(&mut nodes, "d1");
        assert_eq!(fog(&nodes)[0].blocked_by, vec!["d2"]);
        answer(&mut nodes, "d2");
        assert!(fog(&nodes).is_empty());
    }

    #[test]
    fn the_plan_counts_clear_and_fog_and_plans_no_fog() {
        let mut nodes = Vec::new();
        add(&mut nodes, decision("d", None));
        let mut foggy = proposal("foggy", Kind::Implement);
        foggy.after = vec!["d".to_owned()];
        foggy.estimate = 50;
        add(&mut nodes, foggy);
        let mut sunny = proposal("sunny", Kind::Implement);
        sunny.estimate = 3;
        add(&mut nodes, sunny);
        let planned = plan(&nodes, 1.5).unwrap();
        assert_eq!((planned.clear, planned.fog), (1, 1));
        assert_eq!(planned.in_fog[0].blocked_by, vec!["d"]);
        // 1 for the decision and 3 for the clear node: the 50 is not planned.
        assert_eq!(planned.work, 4);
        assert!(!planned.critical_path.contains(&"foggy".to_owned()));
        answer(&mut nodes, "d");
        let cleared = plan(&nodes, 1.5).unwrap();
        assert_eq!((cleared.clear, cleared.fog), (2, 0));
        assert_eq!(cleared.work, 53);
    }
}
