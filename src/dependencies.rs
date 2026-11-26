use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

use crate::{source::SourceLines, syntax_protocol::Span};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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
enum Relation {
    DeclaredImport,
    ResolvedImport,
    ConfiguredDependency,
    ResolvedCall,
    Ordering,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Scope {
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
enum Reach {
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
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireReport {
    schema_version: u32,
    provider: Provider,
    graphs: Vec<Graph>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Graph {
    scope: Scope,
    coverage: Coverage,
    vertices: Vec<Vertex>,
    edges: Vec<Edge>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Coverage {
    Partial,
    Complete,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Vertex {
    id: String,
    #[serde(default)]
    sources: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Edge {
    from: String,
    to: String,
    path: String,
    span: Span,
}

pub struct Report {
    graphs: BTreeMap<Scope, Graph>,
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
        let paths: Vec<_> = evidence.iter().map(String::as_str).collect();
        let sources: BTreeMap<_, _> = repo.text_sources(tree, &paths)?.into_iter().collect();
        let locations: BTreeMap<_, _> = sources
            .iter()
            .map(|(path, text)| (path, SourceLines::from_text(text.as_deref())))
            .collect();
        if graphs
            .values()
            .flat_map(|graph| &graph.edges)
            .any(|edge| locations[&edge.path].slice(edge.span).is_none())
        {
            return Err(
                "dependency evidence span is unavailable or outside the recorded source".into(),
            );
        }
        Ok(Self { graphs })
    }
}

pub fn compare(
    before: &Report,
    after: &Report,
    changes: &[Change],
    rules: &[&Rule],
    cases: &[VerificationCase<'_>],
    full: bool,
) -> Value {
    let scopes: BTreeSet<_> = before.graphs.keys().chain(after.graphs.keys()).collect();
    let graphs = scopes.into_iter().map(|scope| {
        let old = before.graphs.get(scope);
        let new = after.graphs.get(scope);
        let old_edges = edge_index(old);
        let new_edges = edge_index(new);
        let mut result = json!({
            "scope": scope,
            "before_coverage": old.map(|graph| graph.coverage),
            "after_coverage": new.map(|graph| graph.coverage),
            "observed_only_before": old_edges.iter().filter(|(edge, _)| !new_edges.contains_key(edge)).map(|(_, edge)| edge).collect::<Vec<_>>(),
            "observed_only_after": new_edges.iter().filter(|(edge, _)| !old_edges.contains_key(edge)).map(|(_, edge)| edge).collect::<Vec<_>>(),
            "impact": impact(old, new, &old_edges, &new_edges, changes, cases),
        });
        if full {
            result["before"] = json!(old);
            result["after"] = json!(new);
        }
        result
    }).collect::<Vec<_>>();
    let rules = rules
        .iter()
        .map(|rule| {
            let old = rule_result(before.graphs.get(&rule.scope), rule);
            let new = rule_result(after.graphs.get(&rule.scope), rule);
            let disposition = match (&old, &new) {
                (Finding::Violation { .. }, Finding::Violation { .. }) => "existing",
                (Finding::Clear, Finding::Violation { .. }) => "introduced",
                (_, Finding::Violation { .. }) => "introduction_unresolved",
                (Finding::Violation { .. }, Finding::Clear) => "resolved",
                (_, Finding::Clear) => "clear_within_reported_scope",
                _ => "unresolved",
            };
            json!({"rule": rule, "disposition": disposition, "before": old, "after": new})
        })
        .collect::<Vec<_>>();
    json!({"graphs": graphs, "rules": rules})
}

type EdgeIndex<'a> = BTreeMap<(&'a str, &'a str), &'a Edge>;

fn edge_index(graph: Option<&Graph>) -> EdgeIndex<'_> {
    graph
        .into_iter()
        .flat_map(|graph| &graph.edges)
        .map(|edge| ((edge.from.as_str(), edge.to.as_str()), edge))
        .collect()
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Finding<'a> {
    Violation { path: Vec<&'a Edge> },
    Clear,
    Unresolved { reason: &'static str },
}

fn rule_result<'a>(graph: Option<&'a Graph>, rule: &Rule) -> Finding<'a> {
    let Some(graph) = graph else {
        return Finding::Unresolved {
            reason: "graph_scope_missing",
        };
    };
    if !graph.vertices.iter().any(|vertex| vertex.id == rule.from)
        || !graph.vertices.iter().any(|vertex| vertex.id == rule.to)
    {
        return Finding::Unresolved {
            reason: "rule_endpoint_uncovered",
        };
    }
    let mut forward = BTreeMap::<&str, Vec<&Edge>>::new();
    let exceptions: BTreeSet<_> = rule
        .except_edges
        .iter()
        .map(|pair| (pair[0].as_str(), pair[1].as_str()))
        .collect();
    for edge in &graph.edges {
        if !exceptions.contains(&(edge.from.as_str(), edge.to.as_str())) {
            forward.entry(&edge.from).or_default().push(edge);
        }
    }
    let mut queue = VecDeque::from([rule.from.as_str()]);
    let mut predecessor = BTreeMap::<&str, &Edge>::new();
    while let Some(from) = queue.pop_front() {
        for edge in forward.get(from).into_iter().flatten() {
            if edge.to == rule.from || predecessor.contains_key(edge.to.as_str()) {
                continue;
            }
            predecessor.insert(&edge.to, edge);
            if edge.to == rule.to {
                let mut path = vec![*edge];
                while let Some(previous) =
                    predecessor.get(path.last().map_or("", |edge| &edge.from))
                {
                    path.push(previous);
                }
                path.reverse();
                return Finding::Violation { path };
            }
            if matches!(rule.reach, Reach::Transitive) {
                queue.push_back(&edge.to);
            }
        }
    }
    if graph.coverage == Coverage::Complete {
        Finding::Clear
    } else {
        Finding::Unresolved {
            reason: "partial_graph_coverage",
        }
    }
}

#[derive(Clone, Copy, Serialize)]
struct Consumer<'a> {
    root: &'a str,
    distance: usize,
    via: &'a Edge,
    basis: &'static str,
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

#[derive(Serialize)]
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
) -> Value {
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
            let selected = select_cases(configuration, old_sources, new_sources, cases);
            json!({
                "vertex": id, "before": previous, "after": current,
                "case_selection": {
                    "status": if selected.is_empty() { "unmapped" } else { "candidates_found" },
                    "candidates": selected
                },
            })
        })
        .collect::<Vec<_>>();
    json!({"before_roots": old_roots, "after_roots": new_roots, "consumers": consumers})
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
) -> Vec<Value> {
    cases.iter().filter_map(|case| {
        let profile = match case.configurations {
            Some(profiles) if profiles.iter().any(|profile| Some(profile.as_str()) == configuration) => "declared_match",
            Some(_) => return None,
            None => "configuration_unconfirmed",
        };
        let old = matched_sources(old_sources, case);
        let new = matched_sources(new_sources, case);
        if old.is_empty() && new.is_empty() {
            return None;
        }
        Some(json!({
            "verifier": case.verifier.id, "criterion": case.verifier.criterion, "case": case.name,
            "run_binding": if case.bound_to_run { "bound" } else { "outside_scope" },
            "profile_match": profile, "declared_inputs": case.inputs,
            "matched_sources": {"before": old, "after": new},
            "execution": {"before": case.before, "after": case.after},
        }))
    }).collect()
}

fn matched_sources<'a>(sources: Option<&'a [String]>, case: &VerificationCase<'_>) -> Vec<&'a str> {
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
        .map(String::as_str)
        .collect()
}

fn consumers<'a>(
    graph: Option<&'a Graph>,
    other_edges: &EdgeIndex<'_>,
    complete_pair: bool,
    changes: &[Change],
    excluded: &str,
) -> (Vec<&'a str>, BTreeMap<&'a str, Consumer<'a>>) {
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
        .map(|root| (*root, *root, 0, "changed_vertex_source"))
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
            "changed_edge_source"
        } else if complete_pair && !changes.is_empty() {
            "complete_graph_delta"
        } else {
            continue;
        };
        let consumer = Consumer {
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
                let found = Consumer {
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
