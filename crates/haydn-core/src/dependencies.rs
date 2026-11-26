use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use haydn_analysis::{source::SourceLines, syntax_protocol::Span};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    Result,
    provider_report::{self, Provider, valid_tag},
    repository::{Binding, Change, RepositoryView, validate_path},
};

pub const MAX_RULES: usize = 32;

#[derive(
    Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    DeclaredImport,
    ResolvedImport,
    ConfiguredDependency,
    ResolvedCall,
    Ordering,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    configuration: String,
    query: String,
    relation: Relation,
}

impl Scope {
    fn valid(&self) -> bool {
        valid_tag(&self.configuration) && valid_tag(&self.query)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Reach {
    Direct,
    Transitive,
}

#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub verifier: String,
    pub criterion: String,
    scope: Scope,
    from: String,
    to: String,
    reach: Reach,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    except_edges: Vec<[String; 2]>,
    /// Further configurations of the same query and relation that the rule
    /// covers through reported transitions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    transition_configurations: Vec<String>,
}

impl Rule {
    pub fn validate(&self) -> Result<()> {
        if ![&self.id, &self.verifier, &self.from, &self.to]
            .into_iter()
            .all(|tag| valid_tag(tag))
            || !self.scope.valid()
            || self.scope.relation == Relation::Ordering
            || self.from == self.to
        {
            return Err("invalid dependency rule identity, relation or endpoints".into());
        }
        validate_path(self.criterion.split('#').next().unwrap_or(""))?;
        if self
            .except_edges
            .iter()
            .any(|pair| !pair.iter().all(|id| valid_tag(id)))
        {
            return Err("invalid dependency exception endpoints".into());
        }
        let configurations: BTreeSet<_> = self.transition_configurations.iter().collect();
        if configurations.len() != self.transition_configurations.len()
            || configurations.contains(&self.scope.configuration)
            || configurations.iter().any(|tag| !valid_tag(tag))
            || (!configurations.is_empty() && matches!(self.reach, Reach::Direct))
        {
            return Err("invalid dependency transition configurations".into());
        }
        Ok(())
    }

    fn covers(&self, scope: &Scope) -> bool {
        scope.query == self.scope.query
            && scope.relation == self.scope.relation
            && (scope.configuration == self.scope.configuration
                || self
                    .transition_configurations
                    .contains(&scope.configuration))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireReport {
    schema_version: u32,
    provider: Provider,
    graphs: Vec<Graph>,
    #[serde(default)]
    transitions: Vec<Transition>,
}

#[derive(Clone, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    scope: Scope,
    vertex: String,
}

/// A reported change of configuration between two vertices of one relation.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Transition {
    from: Endpoint,
    to: Endpoint,
    path: String,
    span: Span,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Graph {
    scope: Scope,
    coverage: Coverage,
    vertices: Vec<Vertex>,
    edges: Vec<Edge>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Coverage {
    Partial,
    Complete,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Vertex {
    id: String,
    #[serde(default)]
    sources: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    from: String,
    to: String,
    path: String,
    span: Span,
}

pub struct Report {
    graphs: BTreeMap<Scope, Graph>,
    transitions: Vec<Transition>,
}

impl Report {
    pub fn read(
        binding: &provider_report::Binding,
        stdout: &str,
        repo: &dyn RepositoryView,
        tree: &str,
    ) -> Result<Self> {
        let parsed: WireReport = serde_json::from_str(stdout)?;
        if parsed.schema_version != binding.schema_version || parsed.provider != binding.provider {
            return Err("dependency method, version or configuration differs from the recorded specification".into());
        }
        let tracked = repo
            .tracked_files(tree)?
            .into_iter()
            .collect::<BTreeSet<_>>();
        let mut evidence = BTreeSet::new();
        let mut graphs = BTreeMap::new();
        for mut graph in parsed.graphs {
            graph.vertices.sort_by(|left, right| left.id.cmp(&right.id));
            graph.edges.sort_by(|left, right| {
                (left.from.as_str(), left.to.as_str())
                    .cmp(&(right.from.as_str(), right.to.as_str()))
            });
            let vertices = graph
                .vertices
                .iter()
                .map(|vertex| vertex.id.as_str())
                .collect::<BTreeSet<_>>();
            if !graph.scope.valid() || vertices.len() != graph.vertices.len() {
                return Err("invalid dependency scope or duplicate vertex".into());
            }
            for vertex in &graph.vertices {
                if !valid_tag(&vertex.id)
                    || vertex.sources.iter().any(|path| !tracked.contains(path))
                {
                    return Err("invalid dependency vertex or source path".into());
                }
            }
            let mut keys = BTreeSet::new();
            for edge in &graph.edges {
                if !vertices.contains(edge.from.as_str())
                    || !vertices.contains(edge.to.as_str())
                    || !tracked.contains(&edge.path)
                    || !keys.insert((edge.from.as_str(), edge.to.as_str()))
                {
                    return Err(
                        "invalid dependency endpoints, source path or duplicate edge".into(),
                    );
                }
                evidence.insert(edge.path.clone());
            }
            if graphs.insert(graph.scope.clone(), graph).is_some() {
                return Err("duplicate dependency graph scope".into());
            }
        }
        let mut transitions = parsed.transitions;
        transitions.sort_by(|left, right| (&left.from, &left.to).cmp(&(&right.from, &right.to)));
        let has = |endpoint: &Endpoint| {
            graphs.get(&endpoint.scope).map(|graph: &Graph| {
                graph
                    .vertices
                    .iter()
                    .any(|vertex| vertex.id == endpoint.vertex)
            })
        };
        let mut keys = BTreeSet::new();
        for transition in &transitions {
            let (from, to) = (&transition.from, &transition.to);
            if from.scope.relation != to.scope.relation
                || from.scope.configuration == to.scope.configuration
                || !to.scope.valid()
                || !valid_tag(&to.vertex)
                || has(from) != Some(true)
                || has(to) == Some(false)
                || !tracked.contains(&transition.path)
                || !keys.insert((from, to))
            {
                return Err(
                    "invalid dependency transition endpoints, source path or duplicate".into(),
                );
            }
            evidence.insert(transition.path.clone());
        }
        let paths: Vec<_> = evidence.iter().map(String::as_str).collect();
        let sources: BTreeMap<_, _> = repo.text_sources(tree, &paths)?.into_iter().collect();
        let locations: BTreeMap<_, _> = sources
            .iter()
            .map(|(path, text)| (path, SourceLines::from_text(text.as_deref())))
            .collect();
        if graphs
            .values()
            .flat_map(|graph| &graph.edges)
            .map(|edge| (&edge.path, edge.span))
            .chain(transitions.iter().map(|item| (&item.path, item.span)))
            .any(|(path, span)| locations[path].slice(span).is_none())
        {
            return Err(
                "dependency evidence span is unavailable or outside the recorded source".into(),
            );
        }
        Ok(Self {
            graphs,
            transitions,
        })
    }
}

pub fn compare(
    before: &Report,
    after: &Report,
    changes: &[Change],
    rules: &[&Rule],
    cases: &[VerificationCase<'_>],
    full: bool,
) -> Comparison {
    let scopes: BTreeSet<_> = before.graphs.keys().chain(after.graphs.keys()).collect();
    let graphs = scopes
        .into_iter()
        .map(|scope| {
            let old = before.graphs.get(scope);
            let new = after.graphs.get(scope);
            let old_edges = edge_index(old);
            let new_edges = edge_index(new);
            let only = |left: &EdgeIndex<'_>, right: &EdgeIndex<'_>| {
                left.iter()
                    .filter(|(edge, _)| !right.contains_key(edge))
                    .map(|(_, edge)| (*edge).clone())
                    .collect()
            };
            GraphComparison {
                scope: scope.clone(),
                before_coverage: old.map(|graph| graph.coverage),
                after_coverage: new.map(|graph| graph.coverage),
                observed_only_before: only(&old_edges, &new_edges),
                observed_only_after: only(&new_edges, &old_edges),
                impact: impact(old, new, &old_edges, &new_edges, changes, cases),
                graphs: full.then(|| GraphPair {
                    before: old.cloned(),
                    after: new.cloned(),
                }),
            }
        })
        .collect();
    let rules = rules
        .iter()
        .map(|rule| {
            let old = rule_result(before, rule);
            let new = rule_result(after, rule);
            let disposition = match (&old, &new) {
                (Finding::Violation { .. }, Finding::Violation { .. }) => RuleDisposition::Existing,
                (Finding::Clear, Finding::Violation { .. }) => RuleDisposition::Introduced,
                (_, Finding::Violation { .. }) => RuleDisposition::IntroductionUnresolved,
                (Finding::Violation { .. }, Finding::Clear) => RuleDisposition::Resolved,
                (_, Finding::Clear) => RuleDisposition::ClearWithinReportedScope,
                _ => RuleDisposition::Unresolved,
            };
            RuleComparison {
                rule: (*rule).clone(),
                disposition,
                before: old,
                after: new,
            }
        })
        .collect();
    Comparison {
        graphs,
        rules,
        transitions_only_before: only_transitions(before, after),
        transitions_only_after: only_transitions(after, before),
    }
}

fn only_transitions(left: &Report, right: &Report) -> Vec<Transition> {
    let present: BTreeSet<_> = right
        .transitions
        .iter()
        .map(|item| (&item.from, &item.to))
        .collect();
    left.transitions
        .iter()
        .filter(|item| !present.contains(&(&item.from, &item.to)))
        .cloned()
        .collect()
}

/// What `dependencies` reports for one run: each dependency verifier's
/// comparison of its baseline and candidate graphs.
#[derive(Serialize, JsonSchema)]
pub struct Evidence {
    pub schema_version: u32,
    pub run_id: String,
    pub revision: String,
    pub policy_tree: String,
    pub repository: PathBuf,
    pub baseline: String,
    pub candidate: String,
    pub disposition: EvidenceDisposition,
    pub reports: Vec<VerifierReport>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceDisposition {
    DependencyEvidenceObserved,
    DependencyEvidencePending,
}

#[derive(Serialize, JsonSchema)]
pub struct VerifierReport {
    pub verifier: String,
    pub provider: Provider,
    pub proposal_source: Option<String>,
    pub before_attempt_id: Option<String>,
    pub after_attempt_id: Option<String>,
    #[serde(flatten)]
    pub outcome: ReportOutcome,
}

#[derive(Serialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ReportOutcome {
    Compared {
        comparison: Comparison,
    },
    ReceiptUnavailable {
        reason: String,
        pending_rules: Vec<Rule>,
    },
}

#[derive(Serialize, JsonSchema)]
pub struct Comparison {
    graphs: Vec<GraphComparison>,
    rules: Vec<RuleComparison>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    transitions_only_before: Vec<Transition>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    transitions_only_after: Vec<Transition>,
}

#[derive(Serialize, JsonSchema)]
struct GraphComparison {
    scope: Scope,
    before_coverage: Option<Coverage>,
    after_coverage: Option<Coverage>,
    observed_only_before: Vec<Edge>,
    observed_only_after: Vec<Edge>,
    impact: Impact,
    /// Present only with `--full`.
    #[serde(flatten)]
    graphs: Option<GraphPair>,
}

#[derive(Serialize, JsonSchema)]
struct GraphPair {
    before: Option<Graph>,
    after: Option<Graph>,
}

#[derive(Serialize, JsonSchema)]
struct RuleComparison {
    rule: Rule,
    disposition: RuleDisposition,
    before: Finding,
    after: Finding,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum RuleDisposition {
    Existing,
    Introduced,
    IntroductionUnresolved,
    Resolved,
    ClearWithinReportedScope,
    Unresolved,
}

type EdgeIndex<'a> = BTreeMap<(&'a str, &'a str), &'a Edge>;

fn edge_index(graph: Option<&Graph>) -> EdgeIndex<'_> {
    graph
        .into_iter()
        .flat_map(|graph| &graph.edges)
        .map(|edge| ((edge.from.as_str(), edge.to.as_str()), edge))
        .collect()
}

#[derive(Serialize, JsonSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Finding {
    Violation {
        path: Vec<Edge>,
        /// Transitions the path crosses; `at` counts the edges before each.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        crossings: Vec<Crossing>,
    },
    Clear,
    Unresolved {
        reason: Unresolved,
    },
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Unresolved {
    GraphScopeMissing,
    RuleEndpointUncovered,
    PartialGraphCoverage,
    TransitionScopeMissing,
}

#[derive(Serialize, JsonSchema)]
struct Crossing {
    at: usize,
    transition: Transition,
}

#[derive(Clone, Copy)]
enum Step<'a> {
    Edge(&'a Edge),
    Cross(&'a Transition),
}

type Node<'a> = (&'a Scope, &'a str);

fn rule_result(report: &Report, rule: &Rule) -> Finding {
    let unresolved = |reason| Finding::Unresolved { reason };
    let Some(graph) = report.graphs.get(&rule.scope) else {
        return unresolved(Unresolved::GraphScopeMissing);
    };
    let has = |graph: &Graph, id: &str| graph.vertices.iter().any(|vertex| vertex.id == id);
    let covered: Vec<_> = report
        .graphs
        .iter()
        .filter(|(scope, _)| rule.covers(scope))
        .collect();
    if !has(graph, &rule.from) || !covered.iter().any(|(_, graph)| has(graph, &rule.to)) {
        return unresolved(Unresolved::RuleEndpointUncovered);
    }
    let exceptions: BTreeSet<_> = rule
        .except_edges
        .iter()
        .map(|pair| (pair[0].as_str(), pair[1].as_str()))
        .collect();
    let mut forward = BTreeMap::<Node<'_>, Vec<(Node<'_>, Step<'_>)>>::new();
    for (scope, graph) in &covered {
        for edge in &graph.edges {
            if !exceptions.contains(&(edge.from.as_str(), edge.to.as_str())) {
                forward
                    .entry((scope, &edge.from))
                    .or_default()
                    .push(((scope, &edge.to), Step::Edge(edge)));
            }
        }
    }
    let transitive = matches!(rule.reach, Reach::Transitive);
    for transition in &report.transitions {
        let (from, to) = (&transition.from, &transition.to);
        if transitive && rule.covers(&from.scope) && rule.covers(&to.scope) {
            forward
                .entry((&from.scope, &from.vertex))
                .or_default()
                .push(((&to.scope, &to.vertex), Step::Cross(transition)));
        }
    }
    let start: Node<'_> = (&rule.scope, &rule.from);
    let mut queue = VecDeque::from([start]);
    let mut previous = BTreeMap::<Node<'_>, (Node<'_>, Step<'_>)>::new();
    let mut entered = BTreeSet::from([&rule.scope]);
    let mut missing = false;
    while let Some(node) = queue.pop_front() {
        for &(target, step) in forward.get(&node).into_iter().flatten() {
            if !report.graphs.contains_key(target.0) {
                missing = true;
                continue;
            }
            if target == start || previous.contains_key(&target) {
                continue;
            }
            previous.insert(target, (node, step));
            entered.insert(target.0);
            if target.1 == rule.to {
                return violation(&previous, target);
            }
            if transitive {
                queue.push_back(target);
            }
        }
    }
    if missing {
        unresolved(Unresolved::TransitionScopeMissing)
    } else if entered
        .iter()
        .all(|scope| report.graphs[*scope].coverage == Coverage::Complete)
    {
        Finding::Clear
    } else {
        unresolved(Unresolved::PartialGraphCoverage)
    }
}

fn violation<'a>(previous: &BTreeMap<Node<'a>, (Node<'a>, Step<'a>)>, target: Node<'a>) -> Finding {
    let mut steps = Vec::new();
    let mut node = target;
    while let Some(&(before, step)) = previous.get(&node) {
        steps.push(step);
        node = before;
    }
    steps.reverse();
    let mut path = Vec::new();
    let mut crossings = Vec::new();
    for step in steps {
        match step {
            Step::Edge(edge) => path.push(edge.clone()),
            Step::Cross(transition) => crossings.push(Crossing {
                at: path.len(),
                transition: transition.clone(),
            }),
        }
    }
    Finding::Violation { path, crossings }
}

#[derive(Clone, Copy)]
struct Reached<'a> {
    root: &'a str,
    distance: usize,
    via: &'a Edge,
    basis: Basis,
}

#[derive(Clone, Copy, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Basis {
    ChangedVertexSource,
    ChangedEdgeSource,
    CompleteGraphDelta,
}

/// How a consumer reaches a changed vertex on one side.
#[derive(Serialize, JsonSchema)]
struct Consumer {
    root: String,
    distance: usize,
    via: Edge,
    basis: Basis,
}

impl From<&Reached<'_>> for Consumer {
    fn from(reached: &Reached<'_>) -> Self {
        Self {
            root: reached.root.to_owned(),
            distance: reached.distance,
            via: reached.via.clone(),
            basis: reached.basis,
        }
    }
}

#[derive(Serialize, JsonSchema)]
struct Impact {
    before_roots: Vec<String>,
    after_roots: Vec<String>,
    consumers: Vec<ConsumerChange>,
}

#[derive(Serialize, JsonSchema)]
struct ConsumerChange {
    vertex: String,
    before: Option<Consumer>,
    after: Option<Consumer>,
    case_selection: CaseSelection,
}

#[derive(Serialize, JsonSchema)]
struct CaseSelection {
    status: SelectionStatus,
    candidates: Vec<CaseCandidate>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum SelectionStatus {
    Unmapped,
    CandidatesFound,
}

#[derive(Serialize, JsonSchema)]
struct CaseCandidate {
    verifier: String,
    criterion: String,
    case: String,
    run_binding: RunBinding,
    profile_match: ProfileMatch,
    declared_inputs: Vec<String>,
    matched_sources: Sides<Vec<String>>,
    execution: Sides<CaseStatus>,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum RunBinding {
    Bound,
    OutsideScope,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ProfileMatch {
    DeclaredMatch,
    ConfigurationUnconfirmed,
}

#[derive(Serialize, JsonSchema)]
struct Sides<T> {
    before: T,
    after: T,
}

/// A verification case's execution state on one side.
#[derive(Serialize, JsonSchema)]
struct CaseStatus {
    status: String,
    attempt_id: Option<String>,
}

impl From<&CaseExecution<'_>> for CaseStatus {
    fn from(execution: &CaseExecution<'_>) -> Self {
        Self {
            status: execution.status.to_owned(),
            attempt_id: execution.attempt_id.map(str::to_owned),
        }
    }
}

pub struct VerificationCase<'a> {
    pub verifier: &'a Binding,
    pub bound_to_run: bool,
    pub name: &'a str,
    pub inputs: &'a [String],
    pub configurations: Option<&'a [String]>,
    pub before: CaseExecution<'a>,
    pub after: CaseExecution<'a>,
}

pub struct CaseExecution<'a> {
    pub status: &'a str,
    pub attempt_id: Option<&'a str>,
}

fn impact(
    before: Option<&Graph>,
    after: Option<&Graph>,
    old_edges: &EdgeIndex<'_>,
    new_edges: &EdgeIndex<'_>,
    changes: &[Change],
    cases: &[VerificationCase<'_>],
) -> Impact {
    let complete_pair = [before, after]
        .into_iter()
        .all(|side| side.is_some_and(|graph| graph.coverage == Coverage::Complete));
    let (old_roots, old) = consumers(before, new_edges, complete_pair, changes, "A");
    let (new_roots, new) = consumers(after, old_edges, complete_pair, changes, "D");
    let old_vertices = vertex_index(before);
    let new_vertices = vertex_index(after);
    let configuration = before
        .or(after)
        .map(|graph| graph.scope.configuration.as_str());
    let ids: BTreeSet<_> = old.keys().chain(new.keys()).collect();
    let consumers = ids
        .into_iter()
        .map(|id| {
            let previous = old.get(id);
            let current = new.get(id);
            let old_sources = previous.map(|_| old_vertices[id]);
            let new_sources = current.map(|_| new_vertices[id]);
            let candidates = select_cases(configuration, old_sources, new_sources, cases);
            ConsumerChange {
                vertex: (*id).to_owned(),
                before: previous.map(Consumer::from),
                after: current.map(Consumer::from),
                case_selection: CaseSelection {
                    status: if candidates.is_empty() {
                        SelectionStatus::Unmapped
                    } else {
                        SelectionStatus::CandidatesFound
                    },
                    candidates,
                },
            }
        })
        .collect();
    let owned = |roots: Vec<&str>| roots.into_iter().map(str::to_owned).collect();
    Impact {
        before_roots: owned(old_roots),
        after_roots: owned(new_roots),
        consumers,
    }
}

fn vertex_index(graph: Option<&Graph>) -> BTreeMap<&str, &[String]> {
    graph
        .into_iter()
        .flat_map(|graph| &graph.vertices)
        .map(|vertex| (vertex.id.as_str(), vertex.sources.as_slice()))
        .collect()
}

fn select_cases(
    configuration: Option<&str>,
    old_sources: Option<&[String]>,
    new_sources: Option<&[String]>,
    cases: &[VerificationCase<'_>],
) -> Vec<CaseCandidate> {
    cases
        .iter()
        .filter_map(|case| {
            let profile = match case.configurations {
                Some(profiles)
                    if profiles
                        .iter()
                        .any(|profile| Some(profile.as_str()) == configuration) =>
                {
                    ProfileMatch::DeclaredMatch
                }
                Some(_) => return None,
                None => ProfileMatch::ConfigurationUnconfirmed,
            };
            let old = matched_sources(old_sources, case);
            let new = matched_sources(new_sources, case);
            if old.is_empty() && new.is_empty() {
                return None;
            }
            Some(CaseCandidate {
                verifier: case.verifier.id.clone(),
                criterion: case.verifier.criterion.clone(),
                case: case.name.to_owned(),
                run_binding: if case.bound_to_run {
                    RunBinding::Bound
                } else {
                    RunBinding::OutsideScope
                },
                profile_match: profile,
                declared_inputs: case.inputs.to_vec(),
                matched_sources: Sides {
                    before: old,
                    after: new,
                },
                execution: Sides {
                    before: (&case.before).into(),
                    after: (&case.after).into(),
                },
            })
        })
        .collect()
}

fn matched_sources(sources: Option<&[String]>, case: &VerificationCase<'_>) -> Vec<String> {
    sources
        .into_iter()
        .flatten()
        .filter(|source| {
            case.verifier.covers_path(source)
                && case
                    .inputs
                    .iter()
                    .any(|input| Path::new(source).starts_with(input))
        })
        .cloned()
        .collect()
}

fn consumers<'a>(
    graph: Option<&'a Graph>,
    other_edges: &EdgeIndex<'_>,
    complete_pair: bool,
    changes: &[Change],
    excluded: &str,
) -> (Vec<&'a str>, BTreeMap<&'a str, Reached<'a>>) {
    let Some(graph) = graph.filter(|graph| {
        !matches!(
            graph.scope.relation,
            Relation::Ordering | Relation::DeclaredImport
        )
    }) else {
        return (Vec::new(), BTreeMap::new());
    };
    let relevant: BTreeSet<_> = changes
        .iter()
        .filter(|change| change.status != excluded)
        .map(|change| change.path.as_str())
        .collect();
    let roots: Vec<_> = graph
        .vertices
        .iter()
        .filter(|vertex| {
            vertex
                .sources
                .iter()
                .any(|path| relevant.contains(path.as_str()))
        })
        .map(|vertex| vertex.id.as_str())
        .collect();
    let mut seen: BTreeSet<_> = roots.iter().copied().collect();
    let mut queue: VecDeque<_> = roots
        .iter()
        .map(|root| (*root, *root, 0, Basis::ChangedVertexSource))
        .collect();
    let mut incoming = BTreeMap::<&str, Vec<&Edge>>::new();
    let mut result = BTreeMap::new();
    for edge in &graph.edges {
        incoming.entry(&edge.to).or_default().push(edge);
        if other_edges.contains_key(&(edge.from.as_str(), edge.to.as_str()))
            || result.contains_key(edge.from.as_str())
        {
            continue;
        }
        let basis = if relevant.contains(edge.path.as_str()) {
            Basis::ChangedEdgeSource
        } else if complete_pair && !changes.is_empty() {
            Basis::CompleteGraphDelta
        } else {
            continue;
        };
        let consumer = Reached {
            root: &edge.to,
            distance: 1,
            via: edge,
            basis,
        };
        result.insert(edge.from.as_str(), consumer);
        if seen.insert(edge.from.as_str()) {
            queue.push_back((&edge.from, &edge.to, 1, basis));
        }
    }
    while let Some((id, root, distance, basis)) = queue.pop_front() {
        for edge in incoming.get(id).into_iter().flatten() {
            if seen.insert(edge.from.as_str()) {
                let found = Reached {
                    root,
                    distance: distance + 1,
                    via: edge,
                    basis,
                };
                result.insert(edge.from.as_str(), found);
                queue.push_back((&edge.from, root, found.distance, basis));
            }
        }
    }
    (roots, result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPAN: &str = r#""span":{"start_byte":0,"end_byte":1,"start_line":1,"end_line":1}"#;

    fn scope(configuration: &str) -> String {
        format!(
            r#"{{"configuration":"{configuration}","query":"all","relation":"configured_dependency"}}"#
        )
    }

    fn graph(
        configuration: &str,
        coverage: &str,
        vertices: &[&str],
        edges: &[(&str, &str)],
    ) -> String {
        let vertices: Vec<_> = vertices
            .iter()
            .map(|id| format!(r#"{{"id":"{id}"}}"#))
            .collect();
        let edges: Vec<_> = edges
            .iter()
            .map(|(from, to)| format!(r#"{{"from":"{from}","to":"{to}","path":"BUILD",{SPAN}}}"#))
            .collect();
        format!(
            r#"{{"scope":{},"coverage":"{coverage}","vertices":[{}],"edges":[{}]}}"#,
            scope(configuration),
            vertices.join(","),
            edges.join(",")
        )
    }

    fn crossing(from: (&str, &str), to: (&str, &str)) -> String {
        format!(
            r#"{{"from":{{"scope":{},"vertex":"{}"}},"to":{{"scope":{},"vertex":"{}"}},"path":"BUILD",{SPAN}}}"#,
            scope(from.0),
            from.1,
            scope(to.0),
            to.1
        )
    }

    fn report(graphs: &[String], transitions: &[String]) -> Report {
        let text = format!(
            r#"{{"schema_version":1,"provider":{{"name":"p","version":"1","method":"m","configuration":"c"}},"graphs":[{}],"transitions":[{}]}}"#,
            graphs.join(","),
            transitions.join(",")
        );
        let wire: WireReport = serde_json::from_str(&text).unwrap();
        Report {
            graphs: wire
                .graphs
                .into_iter()
                .map(|graph| (graph.scope.clone(), graph))
                .collect(),
            transitions: wire.transitions,
        }
    }

    fn rule(configurations: &[&str]) -> Rule {
        let rule: Rule = serde_json::from_str(&format!(
            r#"{{"id":"r","verifier":"v","criterion":"README.md","scope":{},"from":"app","to":"db","reach":"transitive","transition_configurations":{}}}"#,
            scope("target"),
            serde_json::to_string(configurations).unwrap()
        ))
        .unwrap();
        rule.validate().unwrap();
        rule
    }

    fn status(finding: &Finding) -> String {
        serde_json::to_string(finding).unwrap()
    }

    #[test]
    fn a_covered_transition_joins_configurations_and_is_recorded() {
        let target = graph(
            "target",
            "complete",
            &["app", "tool", "db"],
            &[("app", "tool")],
        );
        let exec = graph("exec", "complete", &["tool", "db"], &[("tool", "db")]);
        let cross = crossing(("target", "tool"), ("exec", "tool"));
        let joined = report(
            &[target.clone(), exec.clone()],
            std::slice::from_ref(&cross),
        );
        let Finding::Violation { path, crossings } = rule_result(&joined, &rule(&["exec"])) else {
            panic!("expected a violation");
        };
        assert_eq!(path.len(), 2);
        assert_eq!((crossings.len(), crossings[0].at), (1, 1));
        assert!(status(&rule_result(&joined, &rule(&[]))).contains("\"clear\""));
        let apart = report(&[target, exec], &[]);
        assert!(status(&rule_result(&apart, &rule(&["exec"]))).contains("\"clear\""));
    }

    #[test]
    fn clearance_needs_every_entered_scope_and_target_present() {
        let target = graph(
            "target",
            "complete",
            &["app", "tool", "db"],
            &[("app", "tool")],
        );
        let partial = graph("exec", "partial", &["tool"], &[]);
        let cross = crossing(("target", "tool"), ("exec", "tool"));
        let entered = report(&[target.clone(), partial], std::slice::from_ref(&cross));
        assert!(
            status(&rule_result(&entered, &rule(&["exec"]))).contains("partial_graph_coverage")
        );
        let absent = report(&[target], &[cross]);
        assert!(
            status(&rule_result(&absent, &rule(&["exec"]))).contains("transition_scope_missing")
        );
        assert!(status(&rule_result(&absent, &rule(&[]))).contains("\"clear\""));
    }

    #[test]
    fn transition_configurations_need_transitive_reach_and_distinct_tags() {
        let invalid = |reach: &str, configurations: &str| {
            let rule: Rule = serde_json::from_str(&format!(
                r#"{{"id":"r","verifier":"v","criterion":"README.md","scope":{},"from":"app","to":"db","reach":"{reach}","transition_configurations":{configurations}}}"#,
                scope("target")
            ))
            .unwrap();
            rule.validate().is_err()
        };
        assert!(invalid("direct", r#"["exec"]"#));
        assert!(invalid("transitive", r#"["target"]"#));
        assert!(invalid("transitive", r#"["exec","exec"]"#));
        assert!(!invalid("transitive", r#"["exec"]"#));
    }
}
