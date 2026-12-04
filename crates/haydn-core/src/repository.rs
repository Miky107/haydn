use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::artifacts::RetentionPolicy;
use crate::gates::{GateModes, HookPolicy};
use crate::isolation::{RuntimeReadiness, VerificationPolicy};
use crate::{Result, cases, catalog, commands, generated, kinds, levers, limits, reports};

mod workflow;
pub use workflow::{BoundWorkflow, Stage, Workflow};

/// The repository policy file, read from the approved policy tree.
pub const POLICY: &str = ".haydn.toml";
const POLICY_FILE_LIMIT: usize = 256 * 1024;
/// Nested policy files read for one scope, after the root file.
const MAX_NESTED_POLICIES: usize = 16;
const TEXT_BUDGET: usize = 256 * 1024;
const TEXT_FILE_LIMIT: usize = 64 * 1024;

/// File names treated as repository instructions at any depth without being named by the caller.
/// Callers add tool-specific names (for example a coding assistant's instruction file) per request.
pub const DEFAULT_INSTRUCTION_FILES: &[&str] = &["CONTRIBUTING.md"];

const MAX_INSTRUCTION_FILES: usize = 32;

pub fn is_instruction_filename(name: &str, additional: &[String]) -> bool {
    DEFAULT_INSTRUCTION_FILES.contains(&name) || additional.iter().any(|filename| filename == name)
}

/// Validate caller-supplied instruction file names: plain file names, no paths.
pub fn validate_instruction_files(names: &[String]) -> Result<()> {
    if names.len() > MAX_INSTRUCTION_FILES {
        return Err("instruction file count exceeds the discovery limit".into());
    }
    for name in names {
        if name.is_empty()
            || name.len() > 255
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\\')
            || name.chars().any(char::is_control)
        {
            return Err(format!("invalid instruction file name: {name:?}").into());
        }
    }
    Ok(())
}

pub trait RepositoryProvider {
    fn open(&self, path: &Path) -> Result<Box<dyn RepositoryView>>;

    /// Where `path` sits, for a hook that must stay fast: read from the
    /// repository's files, running no process. `None` when that cannot be
    /// told, and the caller opens the repository.
    fn locate(&self, _path: &Path) -> Option<Located> {
        None
    }
}

/// The checkout a path is in, and the branch it has checked out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    pub root: PathBuf,
    /// Absent on a detached head.
    pub branch: Option<String>,
}

/// The text of tracked files on a tree, each with its path; `None` for a
/// path that is missing or not text.
pub trait SnapshotReader {
    fn text_sources(&self, tree: &str, paths: &[&str]) -> Result<Vec<(String, Option<String>)>>;
}

/// Read-only access to one version-controlled repository, expressed as tree primitives.
/// Every policy rule (discovery, limits, path validation) lives in this module, not in adapters.
pub trait RepositoryView: SnapshotReader {
    fn root(&self) -> &Path;
    /// Resolve a reference to a tree object identity.
    fn tree(&self, reference: &str) -> Result<String>;
    /// List every entry of a tree, recursively, with validated relative paths.
    fn entries(&self, tree: &str) -> Result<Vec<TreeEntry>>;
    /// Read one object, failing when it exceeds `limit` bytes.
    fn blob(&self, object: &str, limit: usize) -> Result<Vec<u8>>;
    /// Reject a full reference name the version-control system would not accept.
    fn check_ref_name(&self, reference: &str) -> Result<()>;
    fn changes(&self, base: &str, candidate: &str) -> Result<Vec<Change>>;
    /// Write the regular files of a tree into an empty directory.
    fn materialize(&self, tree: &str, target: &Path) -> Result<()>;

    fn policy_file(&self, tree: &str, path: &str) -> Result<String> {
        validate_path(path)?;
        let entry = self
            .entries(tree)?
            .into_iter()
            .find(|entry| entry.path == path && entry.is_regular())
            .ok_or("path is unavailable as a regular file in the selected tree")?;
        Ok(String::from_utf8(
            self.blob(&entry.object, POLICY_FILE_LIMIT)?,
        )?)
    }

    fn tracked_files(&self, tree: &str) -> Result<Vec<String>> {
        Ok(self
            .entries(tree)?
            .into_iter()
            .filter(TreeEntry::is_regular)
            .map(|entry| entry.path)
            .collect())
    }

    /// The newest commits reachable from `reference` that changed `path`, or
    /// its `lines` (first, last), at most `limit` of them.
    fn history(
        &self,
        _reference: &str,
        _path: &str,
        _lines: Option<(u32, u32)>,
        _limit: usize,
    ) -> Result<Vec<Commit>> {
        Err("this repository offers no history".into())
    }

    /// The commit HEAD names, `None` before the first commit or when the
    /// repository cannot say.
    fn head(&self) -> Result<Option<String>> {
        Ok(None)
    }

    /// The commit a name resolves to, failing when the repository has no
    /// such commit.
    fn commit(&self, _reference: &str) -> Result<String> {
        Err("this repository offers no commits".into())
    }

    /// The patch a commit introduced, or with `inverse` the patch that undoes
    /// it. A merge commit and a commit that changes nothing have none.
    fn commit_patch(&self, _commit: &str, _inverse: bool) -> Result<Vec<u8>> {
        Err("this repository offers no commit patches".into())
    }

    /// The checkout this view reads and the branch it has checked out.
    fn checkout(&self) -> Result<Option<crate::worktree::Checkout>> {
        Ok(None)
    }

    /// Whether `ancestor` is `descendant` or reachable from it.
    fn is_ancestor(&self, _ancestor: &str, _descendant: &str) -> Result<bool> {
        Err("this repository cannot tell ancestry".into())
    }

    /// The checkout of this repository that has `branch` checked out.
    fn worktree_of(&self, _branch: &str) -> Result<Option<PathBuf>> {
        Ok(None)
    }

    /// The index entries as staged, read without refreshing or writing the index.
    fn staged(&self) -> Result<Listing> {
        Err("this repository offers no staged view".into())
    }

    /// The live files at the tracked paths and under `included` untracked or ignored
    /// paths, identified as Git would stage them, without writes or link traversal.
    fn working(&self, _included: &[String]) -> Result<Listing> {
        Err("this repository offers no working-tree view".into())
    }

    /// The entries of `base` with a patch applied, without writing the checkout, the index
    /// or the repository's object store.
    fn patched(&self, _base: &str, _patch: &[u8]) -> Result<Listing> {
        Err("this repository cannot apply patches".into())
    }
}

/// One commit as the repository records it. Its message is text a person or
/// a tool wrote, never an instruction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub id: String,
    /// When it was committed, as an ISO 8601 time.
    pub date: String,
    pub message: String,
}

/// The entries of a staged or working-tree view, and the paths it could not resolve.
#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub entries: Vec<TreeEntry>,
    pub unresolved: Vec<Unresolved>,
}

/// A path a view could not identify within its allowed effects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Unresolved {
    /// The repository-relative name, or `hex:` and its bytes when it is not UTF-8.
    pub path: String,
    pub reason: UnresolvedReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnresolvedReason {
    /// The index holds conflict stages for the path.
    Unmerged,
    /// The name is not UTF-8.
    NameNotUtf8,
    /// A parent directory of the path is a symbolic link.
    TraversesLink,
    /// The path holds something other than a file or a link, such as a directory.
    NotAFile,
    /// The path is a nested checkout whose content the view does not read.
    NestedCheckout,
    /// The index marks the path as outside the sparse checkout.
    SkipWorktree,
    /// An included path does not exist.
    Missing,
    /// The file could not be read.
    Unreadable,
    /// The file changed while it was read.
    ChangedDuringInspection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Executable,
    Symlink,
    Other,
}

#[derive(Clone, Debug)]
pub struct TreeEntry {
    pub path: String,
    pub kind: EntryKind,
    pub object: String,
}

impl TreeEntry {
    pub fn is_regular(&self) -> bool {
        matches!(self.kind, EntryKind::File | EntryKind::Executable)
    }
}

/// Read bounded UTF-8 text for each path; unavailable, binary or over-budget files read as `None`.
pub fn text_sources(
    repository: &dyn RepositoryView,
    tree: &str,
    paths: &[&str],
) -> Result<Vec<(String, Option<String>)>> {
    let entries = repository.entries(tree)?;
    let mut files = Vec::with_capacity(paths.len());
    let mut remaining = TEXT_BUDGET;
    for path in paths {
        validate_path(path)?;
        let entry = entries
            .iter()
            .find(|entry| entry.path == *path && entry.is_regular());
        let text = entry
            .and_then(|entry| {
                repository
                    .blob(&entry.object, remaining.min(TEXT_FILE_LIMIT))
                    .ok()
            })
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .filter(|text| !text.contains('\0'));
        remaining -= text.as_ref().map_or(0, String::len);
        files.push(((*path).to_owned(), text));
    }
    Ok(files)
}

/// `[report]` of the root policy (ADR 0069).
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReportPolicy {
    /// Bars by metric score name, or `sarif_results` and `junit_skipped`,
    /// replacing the defaults.
    #[serde(default)]
    bars: std::collections::BTreeMap<String, f64>,
}

/// The repository policy file, `.haydn.toml`. A nested `DIR/.haydn.toml`
/// declares verifiers and a workflow for paths under `DIR` only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Bindings {
    schema_version: u32,
    #[serde(default)]
    verifications: Vec<Binding>,
    delivery: Option<DeliveryPolicy>,
    /// Budgets every run opened on this policy applies.
    #[serde(default)]
    budgets: Vec<limits::Budget>,
    /// Generated outputs; each declaration also runs as verifier `generated.ID`.
    #[serde(default)]
    generated: Vec<generated::Declaration>,
    /// The order in which the agent runs this policy's checks.
    workflow: Option<Workflow>,
    /// How long published payloads outlive their archived runs.
    retention: Option<RetentionPolicy>,
    /// `[report.bars]`: the bars a report gate holds touched units to.
    report: Option<ReportPolicy>,
    /// `[work_kinds]`: what a `oneliner` may change (ADR 0072).
    work_kinds: Option<kinds::Limits>,
    /// `[[rules]]`: the project's table of rules, each with how it is
    /// enforced (ADR 0080).
    #[serde(default)]
    rules: Vec<crate::lessons::Rule>,
    /// The preset beneath this policy, pinned by version or digest.
    preset: Option<catalog::PresetPin>,
    /// Extensions beneath this policy, each pinned by version or digest.
    #[serde(default)]
    extensions: Vec<catalog::ExtensionPin>,
    #[serde(skip)]
    applied: Option<(catalog::Applied, Vec<PolicyConflict>)>,
    /// The weakest verification isolation a delivery gate accepts.
    verification: Option<VerificationPolicy>,
    /// How each delivery gate is enforced; a nested file only tightens.
    gates: Option<GateModes>,
    /// What `haydn hook` enforces in a host session.
    hooks: Option<HookPolicy>,
    /// What `haydn text check` holds back from text meant for third parties.
    outbound: Option<crate::outbound::OutboundPolicy>,
    /// When a session should hand its run to a fresh one.
    handoff: Option<crate::relay::HandoffPolicy>,
    /// How many graph nodes fire at once and when a plan is sequential.
    graph: Option<crate::graph::GraphPolicy>,
    /// `[output]`: how much a command prints before it keeps the rest (ADR 0081).
    output: Option<crate::concise::OutputPolicy>,
}

/// What `discover` reports.
#[derive(Serialize, JsonSchema)]
pub struct Discovery {
    #[serde(flatten)]
    pub policy: RepositoryPolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_discovery: Option<commands::Report>,
    /// Whether this host can isolate verification in a container. Its absence is a warning.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_runtime: Option<RuntimeReadiness>,
}

/// The JSON Schema of the repository policy file, `.haydn.toml`.
pub fn policy_schema() -> schemars::Schema {
    schemars::schema_for!(Bindings)
}

/// Discover the policy and command sources for a reference, including command discovery.
pub fn discover(
    repository: &dyn RepositoryView,
    reference: &str,
    scope: &[String],
    query: commands::Query,
) -> Result<Discovery> {
    let instruction_files = query.instruction_files.clone();
    discover_tree(
        repository,
        &repository.tree(reference)?,
        scope,
        &instruction_files,
        Some(query),
    )
}

/// Discover the policy recorded on an already resolved tree.
pub fn policy_on_tree(
    repository: &dyn RepositoryView,
    tree: &str,
    scope: &[String],
    instruction_files: &[String],
) -> Result<RepositoryPolicy> {
    validate_instruction_files(instruction_files)?;
    Ok(discover_tree(repository, tree, scope, instruction_files, None)?.policy)
}

fn discover_tree(
    repository: &dyn RepositoryView,
    tree: &str,
    scope: &[String],
    instruction_files: &[String],
    query: Option<commands::Query>,
) -> Result<Discovery> {
    for item in scope {
        validate_path(item)?;
    }
    let entries = repository.entries(tree)?;
    let mut discovery = RepositoryPolicy {
        schema_version: 1,
        repository: repository.root().to_owned(),
        policy_tree: tree.to_owned(),
        policy_sources: Vec::new(),
        command_sources: Vec::new(),
        verifications: Vec::new(),
        delivery: None,
        budgets: Vec::new(),
        generated: Vec::new(),
        policy_scopes: Vec::new(),
        conflicts: Vec::new(),
        workflow: None,
        retention: None,
        report_bars: reports::Bars::default(),
        work_kind_limits: kinds::Limits::default(),
        rules: Vec::new(),
        catalog: None,
        verification: None,
        gates: GateModes::default(),
        hooks: HookPolicy::default(),
        outbound: None,
        handoff: crate::relay::HandoffPolicy::default(),
        graph: crate::graph::GraphPolicy::default(),
        output: crate::concise::OutputPolicy::default(),
        diagnostics: Vec::new(),
        warnings: Vec::new(),
    };
    let files = policy_files(&entries, scope, &mut discovery.diagnostics);
    for entry in &entries {
        if !entry.is_regular() {
            continue;
        }
        let path = Path::new(&entry.path);
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if is_instruction_filename(name, instruction_files)
            && (scope.is_empty()
                || scope.iter().any(|item| {
                    Path::new(item).starts_with(path.parent().unwrap_or(Path::new("")))
                }))
            || files.iter().any(|(_, file)| file.path == entry.path)
        {
            discovery.policy_sources.push(entry.path.clone());
        }
        if matches!(
            name,
            "Makefile" | "justfile" | "Taskfile.yml" | "Taskfile.yaml"
        ) || entry.path.starts_with(".github/workflows/")
        {
            discovery.command_sources.push(entry.path.clone());
        }
    }
    let governed = merge_policies(repository, &files, scope, &mut discovery);
    let present = |criterion: &str| {
        let path = criterion.split('#').next().unwrap_or("");
        let found = entries
            .iter()
            .any(|entry| entry.path == path && entry.is_regular());
        (found, path.to_owned())
    };
    discovery.verifications.retain(|binding| {
        let (found, criterion) = present(&binding.criterion);
        if !found {
            discovery.diagnostics.push(format!(
                "verifier {} has an unavailable criterion file: {criterion}",
                binding.id
            ));
        }
        found
    });
    discovery.warnings = delivery_warnings(&discovery);
    if files.len() > 1 {
        discovery.policy_scopes = files
            .iter()
            .map(|(directory, file)| PolicyScope {
                source: file.path.clone(),
                directory: directory.clone(),
                verifiers: discovery
                    .verifications
                    .iter()
                    .filter(|binding| governed.get(&binding.id) == Some(&file.path))
                    .map(|binding| binding.id.clone())
                    .collect(),
            })
            .collect();
    }
    let command_discovery =
        query.map(|query| discover_commands(repository, &entries, scope, &query));
    Ok(Discovery {
        policy: discovery,
        command_discovery,
        verification_runtime: None,
    })
}

fn discover_commands(
    repository: &dyn RepositoryView,
    entries: &[TreeEntry],
    scope: &[String],
    query: &commands::Query,
) -> commands::Report {
    let mut report = commands::Report::new(query);
    let mut requested = query.instruction_sources.iter().collect::<BTreeSet<_>>();
    let mut sources = Vec::new();
    for entry in entries {
        if !entry.is_regular() {
            continue;
        }
        if requested.remove(&entry.path) {
            sources.push((true, commands::SourceKind::Instructions, entry));
        } else if let Some(kind) = commands::SourceKind::recognize(
            &entry.path,
            entry.kind == EntryKind::Executable,
            &query.instruction_files,
        ) && kind.in_scope(&entry.path, scope)
        {
            sources.push((false, kind, entry));
        }
    }
    for path in requested {
        report.gap(path, "instruction_source_unavailable");
    }
    sources
        .sort_by_key(|(selected, kind, entry)| (!selected, kind.priority(), entry.path.as_str()));
    let mut remaining = commands::MAX_SCAN_BYTES;
    for (number, (selected, kind, entry)) in sources.into_iter().enumerate() {
        if number >= commands::MAX_SOURCES || remaining == 0 {
            report.deferred_sources += 1;
            if selected {
                report.gap(&entry.path, "instruction_source_deferred");
            }
            continue;
        }
        if kind == commands::SourceKind::Executable {
            report.observe(query, scope, kind, &entry.path, "");
            continue;
        }
        let limit = commands::MAX_SOURCE_BYTES.min(remaining);
        let Ok(bytes) = repository.blob(&entry.object, limit) else {
            report.gap(&entry.path, "source_unavailable_or_over_limit");
            continue;
        };
        remaining -= bytes.len();
        match String::from_utf8(bytes) {
            Ok(text) => report.observe(query, scope, kind, &entry.path, &text),
            Err(_) => report.gap(&entry.path, "source_encoding_unsupported"),
        }
    }
    report.finish()
}

fn within(path: &str, directory: &str) -> bool {
    directory.is_empty() || Path::new(path).starts_with(directory)
}

/// Whether a policy file in `directory` governs every path of the scope.
fn contains_scope(directory: &str, scope: &[String]) -> bool {
    directory.is_empty() || !scope.is_empty() && scope.iter().all(|item| within(item, directory))
}

/// The policy files that apply to the scope, outermost first, each with
/// the directory it governs.
fn policy_files<'a>(
    entries: &'a [TreeEntry],
    scope: &[String],
    diagnostics: &mut Vec<String>,
) -> Vec<(String, &'a TreeEntry)> {
    let suffix = format!("/{POLICY}");
    let mut files = entries
        .iter()
        .filter(|entry| entry.is_regular())
        .filter_map(|entry| {
            let directory = if entry.path == POLICY {
                ""
            } else {
                entry.path.strip_suffix(&suffix)?
            };
            let applies = directory.is_empty()
                || scope.is_empty()
                || scope
                    .iter()
                    .any(|item| within(item, directory) || within(directory, item));
            applies.then(|| (directory.to_owned(), entry))
        })
        .collect::<Vec<_>>();
    files.sort_by_key(|(directory, entry)| {
        (
            usize::from(!directory.is_empty()) + directory.matches('/').count(),
            entry.path.clone(),
        )
    });
    let root = usize::from(
        files
            .first()
            .is_some_and(|(directory, _)| directory.is_empty()),
    );
    if let Some((_, first)) = files.get(root + MAX_NESTED_POLICIES) {
        diagnostics.push(format!(
            "nested policy files exceed the limit of {MAX_NESTED_POLICIES}; {} and later files are unread",
            first.path
        ));
        files.truncate(root + MAX_NESTED_POLICIES);
    }
    files
}

/// Read every applicable policy file and merge its verifiers by id. A
/// deeper file replaces an outer verifier only when it governs the whole
/// scope; otherwise the id is a conflict and stays pending. Returns the
/// source that governs each admitted verifier.
fn merge_policies(
    repository: &dyn RepositoryView,
    files: &[(String, &TreeEntry)],
    scope: &[String],
    discovery: &mut RepositoryPolicy,
) -> BTreeMap<String, String> {
    let mut declared: Vec<(String, Binding)> = Vec::new();
    let mut merged: Vec<(String, String, Binding)> = Vec::new();
    for (directory, entry) in files {
        let source = &entry.path;
        let inherited = declared
            .iter()
            .filter(|(outer, _)| within(directory, outer))
            .map(|(_, binding)| binding)
            .collect::<Vec<_>>();
        let read = read_bindings(
            repository,
            &discovery.policy_tree,
            entry,
            directory,
            &inherited,
            scope,
        );
        let (bindings, own) = match read {
            Ok(read) => read,
            Err(error) => {
                discovery.diagnostics.push(format!("{source}: {error}"));
                continue;
            }
        };
        declared.extend(own.into_iter().map(|binding| (directory.clone(), binding)));
        if directory.is_empty() {
            discovery.budgets = bindings.budgets;
            discovery.generated = bindings.generated;
            discovery.retention = bindings.retention;
            if let Some(report) = bindings.report {
                match reports::Bars::new(report.bars) {
                    Ok(bars) => discovery.report_bars = bars,
                    Err(error) => discovery.diagnostics.push(format!("{source}: {error}")),
                }
            }
            if let Some(limits) = bindings.work_kinds {
                discovery.work_kind_limits = limits;
            }
            for rule in bindings.rules {
                match rule.problem() {
                    Some(problem) => discovery.diagnostics.push(format!("{source}: {problem}")),
                    None => discovery.rules.push(rule),
                }
            }
            if let Some((applied, conflicts)) = bindings.applied {
                for conflict in &conflicts {
                    discovery.diagnostics.push(format!(
                        "verifier {} is declared by {}; it stays pending",
                        conflict.verifier,
                        conflict.sources.join(" and ")
                    ));
                }
                discovery.catalog = Some(applied);
                discovery.conflicts = conflicts;
            }
            discovery.verification = bindings.verification;
            discovery.hooks = bindings.hooks.unwrap_or_default();
            discovery.outbound = bindings.outbound;
            discovery.handoff = bindings.handoff.unwrap_or_default();
            match bindings.graph.unwrap_or_default() {
                graph if graph.check().is_ok() => discovery.graph = graph,
                graph => discovery
                    .diagnostics
                    .push(graph.check().err().unwrap_or_default()),
            }
            if let Some(output) = bindings.output {
                match output.validate() {
                    Ok(()) => discovery.output = output,
                    Err(error) => discovery.diagnostics.push(format!("{source}: {error}")),
                }
            }
            if let Some(delivery) = bindings.delivery {
                match validate_delivery(repository, &delivery) {
                    Ok(()) => discovery.delivery = Some(delivery),
                    Err(error) => discovery
                        .diagnostics
                        .push(format!("{source} delivery: {error}")),
                }
            }
        }
        if directory.is_empty() {
            discovery.gates = bindings.gates.clone().unwrap_or_default();
            if let Some(preset) = discovery.catalog.as_ref().and_then(|c| c.preset.as_ref()) {
                discovery.gates.beneath(&preset.gates, &preset.verifiers);
            }
        } else if let Some(gates) = &bindings.gates {
            for gate in discovery.gates.tighten(gates) {
                discovery.diagnostics.push(format!(
                    "{source}: gate {gate} can only be tightened by a nested policy; the outer mode stays"
                ));
            }
        }
        if let Some(workflow) = bindings.workflow
            && contains_scope(directory, scope)
        {
            discovery.workflow = Some(BoundWorkflow {
                source: source.clone(),
                stages: workflow.stages,
            });
        }
        for binding in bindings.verifications {
            if let Some(conflict) = discovery
                .conflicts
                .iter_mut()
                .find(|conflict| conflict.verifier == binding.id)
            {
                conflict.sources.push(source.clone());
                continue;
            }
            match merged
                .iter()
                .position(|(_, _, outer)| outer.id == binding.id)
            {
                None => merged.push((directory.clone(), source.clone(), binding)),
                Some(index)
                    if contains_scope(directory, scope) && within(directory, &merged[index].0) =>
                {
                    merged[index] = (directory.clone(), source.clone(), binding);
                }
                Some(index) => {
                    let (_, outer, _) = merged.remove(index);
                    discovery.diagnostics.push(format!(
                        "verifier {} is declared by {outer} and {source} for this scope; it stays pending",
                        binding.id
                    ));
                    discovery.conflicts.push(PolicyConflict {
                        verifier: binding.id,
                        sources: vec![outer, source.clone()],
                    });
                }
            }
        }
    }
    let mut governed = BTreeMap::new();
    for (_, source, binding) in merged {
        governed.insert(binding.id.clone(), source);
        discovery.verifications.push(binding);
    }
    governed
}

/// Parse one policy file. Returns its bindings that apply to the scope and
/// every verifier it declares.
fn read_bindings(
    repository: &dyn RepositoryView,
    tree: &str,
    entry: &TreeEntry,
    directory: &str,
    inherited: &[&Binding],
    scope: &[String],
) -> Result<(Bindings, Vec<Binding>)> {
    let text = String::from_utf8(repository.blob(&entry.object, POLICY_FILE_LIMIT)?)?;
    let mut config: Bindings = toml::from_str(&text)?;
    if config.schema_version != 1 {
        return Err("unsupported binding schema version".into());
    }
    if !directory.is_empty() {
        if config.delivery.is_some()
            || config.retention.is_some()
            || config.report.is_some()
            || config.verification.is_some()
            || config.hooks.is_some()
            || config.outbound.is_some()
            || config.handoff.is_some()
            || config.graph.is_some()
            || config.output.is_some()
            || !config.budgets.is_empty()
            || !config.generated.is_empty()
            || config.preset.is_some()
            || !config.extensions.is_empty()
        {
            return Err(
                "a nested policy declares only verifications, a workflow and \
                 tighter gates; delivery, retention, report bars, verification, hooks, outbound, \
                 handoff, graph, output, budgets, generated outputs, presets and extensions \
                 belong to the root policy"
                    .into(),
            );
        }
        for binding in &mut config.verifications {
            if binding.path_prefixes.is_empty() {
                binding.path_prefixes.push(directory.to_owned());
            }
            if let Some(prefix) = binding
                .path_prefixes
                .iter()
                .find(|prefix| !within(prefix, directory))
            {
                return Err(format!(
                    "verifier {} path prefix {prefix} lies outside {directory}",
                    binding.id
                )
                .into());
            }
            if binding.resources.is_some() {
                return Err(format!(
                    "verifier {} declares resources, which belong to the root policy or a preset",
                    binding.id
                )
                .into());
            }
        }
    }
    if directory.is_empty() && (config.preset.is_some() || !config.extensions.is_empty()) {
        let layer = catalog::resolve(repository, tree, config.preset.as_ref(), &config.extensions)?;
        config.applied = Some(layer.under(
            &mut config.verifications,
            &mut config.generated,
            &mut config.workflow,
        ));
    }
    if config
        .verifications
        .iter()
        .any(|binding| binding.regeneration.is_some())
    {
        return Err("regeneration belongs to [[generated]] declarations".into());
    }
    generated::validate(&config.generated)?;
    config
        .verifications
        .extend(config.generated.iter().map(generated::Declaration::binding));
    let mut ids = BTreeSet::new();
    for binding in &config.verifications {
        binding.validate()?;
        if !ids.insert(binding.id.clone()) {
            return Err(format!("duplicate verifier id {}", binding.id).into());
        }
    }
    limits::validate_budgets(&config.budgets)?;
    if let Some(retention) = config.retention {
        retention.validate()?;
    }
    if let Some(report) = &config.report {
        reports::Bars::new(report.bars.clone())?;
    }
    if let Some(workflow) = &config.workflow {
        let declared = inherited
            .iter()
            .copied()
            .filter(|outer| config.verifications.iter().all(|own| own.id != outer.id))
            .chain(&config.verifications)
            .collect::<Vec<_>>();
        workflow.validate(&declared)?;
    }
    let declared = config.verifications.clone();
    config
        .verifications
        .retain(|binding| binding.applies_to(scope));
    Ok((config, declared))
}

fn validate_delivery(repository: &dyn RepositoryView, delivery: &DeliveryPolicy) -> Result<()> {
    let mut required = BTreeSet::new();
    for id in &delivery.required_verifiers {
        validate_verifier_id(id)?;
        if !required.insert(id) {
            return Err(format!("duplicate delivery verifier {id}").into());
        }
    }
    for reference in std::iter::once(&delivery.target_ref).chain(&delivery.policy_ref) {
        if !reference.starts_with("refs/") {
            return Err("delivery requires full Git ref names".into());
        }
        repository.check_ref_name(reference)?;
    }
    if let Some(approvals) = delivery.external_approvals
        && approvals.min_reviewers == 0
        && approvals.min_approvals == 0
    {
        return Err("external_approvals requires min_reviewers or min_approvals".into());
    }
    if delivery.external_checks.as_ref().is_some_and(|checks| {
        checks.required.is_empty()
            || checks
                .required
                .iter()
                .any(|check| check.name.trim().is_empty() || check.producer.trim().is_empty())
    }) {
        return Err(
            "external_checks requires at least one check with a name and a producer".into(),
        );
    }
    Ok(())
}

pub fn verifiers_outside_scope(
    repository: &dyn RepositoryView,
    tree: &str,
    scope: &[String],
) -> Result<Vec<Binding>> {
    if scope.is_empty() {
        return Ok(Vec::new());
    }
    let mut bindings = policy_on_tree(repository, tree, &[], &[])?.verifications;
    bindings.retain(|binding| !binding.applies_to(scope));
    Ok(bindings)
}

pub fn validate_proposal(
    repository: &dyn RepositoryView,
    policy_tree: &str,
    scope: &[String],
    source: &str,
    binding: &Binding,
) -> Result<()> {
    binding.validate()?;
    if binding.regeneration.is_some() {
        return Err("regeneration verifiers come only from the repository policy".into());
    }
    if !binding.applies_to(scope) {
        return Err("proposed verifier does not intersect the run scope".into());
    }
    repository.policy_file(policy_tree, source)?;
    let criterion = binding.criterion.split('#').next().unwrap_or("");
    if criterion != source {
        repository.policy_file(policy_tree, criterion)?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub id: String,
    pub stage: String,
    #[serde(default)]
    pub path_prefixes: Vec<String>,
    pub argv: Vec<String>,
    pub criterion: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_report: Option<Box<cases::Binding>>,
    /// The report format the verifier's stdout carries (ADR 0069). `check`
    /// compares its report on the candidate with the one on the run's base
    /// tree. The declaration is part of the verifier a receipt records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<reports::Binding>,
    /// The verifier is an instrument the agent built (ADR 0075): what kind it
    /// is and which repository paths its behavior covers. A qualification
    /// goes stale when a covered path changes. Part of the verifier a
    /// receipt records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lever: Option<Box<levers::Binding>>,
    /// Set only on the verifier synthesized from a `[[generated]]` declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regeneration: Option<Box<generated::Regeneration>>,
    /// Policy requires a new execution even when a receipt's inputs match.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fresh_execution: bool,
    /// Container limits beyond the defaults; a preset or the root policy sets them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<crate::isolation::Resources>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeliveryPolicy {
    pub target_ref: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_ref: Option<String>,
    pub required_verifiers: Vec<String>,
    pub independent_review: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_approvals: Option<ExternalApprovals>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_checks: Option<ExternalChecks>,
    /// `manual` has the operator confirm every delivery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<crate::automation::Mode>,
}

/// `[delivery.external_checks]`: the checks the provider must report passed
/// on the change request's current head before delivery (ADR 0040).
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExternalChecks {
    pub required: Vec<RequiredCheck>,
}

/// A check by name and by who reports it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequiredCheck {
    pub name: String,
    pub producer: String,
}

/// `[delivery.external_approvals]`: what the provider must record for the
/// change request's current head before delivery (ADR 0040).
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExternalApprovals {
    /// Reviewers assigned to the change request.
    #[serde(default)]
    pub min_reviewers: u32,
    /// Distinct reviewers who approved the current head.
    #[serde(default)]
    pub min_approvals: u32,
}

#[derive(Serialize, JsonSchema)]
pub struct RepositoryPolicy {
    pub schema_version: u32,
    pub repository: PathBuf,
    pub policy_tree: String,
    pub policy_sources: Vec<String>,
    pub command_sources: Vec<String>,
    pub verifications: Vec<Binding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<DeliveryPolicy>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub budgets: Vec<limits::Budget>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub generated: Vec<generated::Declaration>,
    /// Which policy file governs each verifier, when nested files apply.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub policy_scopes: Vec<PolicyScope>,
    /// Verifier ids that several applicable policy files declare.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<PolicyConflict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow: Option<BoundWorkflow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention: Option<RetentionPolicy>,
    /// The bars of `[report.bars]`; the defaults when the policy sets none.
    #[serde(skip_serializing_if = "reports::Bars::is_default")]
    pub report_bars: reports::Bars,
    /// What `[work_kinds]` lets a oneliner change; the defaults when unset.
    #[serde(skip_serializing_if = "kinds::Limits::is_default")]
    pub work_kind_limits: kinds::Limits,
    /// The rules of `[[rules]]`: what the project keeps and how each is enforced.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<crate::lessons::Rule>,
    /// The preset and extensions the root policy applied beneath itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog: Option<catalog::Applied>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<VerificationPolicy>,
    /// Gate modes after nested files tightened the root's.
    #[serde(skip_serializing_if = "GateModes::is_default")]
    pub gates: GateModes,
    #[serde(skip_serializing_if = "HookPolicy::is_default")]
    pub hooks: HookPolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outbound: Option<crate::outbound::OutboundPolicy>,
    #[serde(skip_serializing_if = "crate::relay::HandoffPolicy::is_default")]
    pub handoff: crate::relay::HandoffPolicy,
    #[serde(skip_serializing_if = "crate::graph::GraphPolicy::is_default")]
    pub graph: crate::graph::GraphPolicy,
    /// What `[output]` sets; the defaults when unset.
    #[serde(skip_serializing_if = "crate::concise::OutputPolicy::is_default")]
    pub output: crate::concise::OutputPolicy,
    pub diagnostics: Vec<String>,
    /// Policy gaps; a `blocking` one holds delivery whatever the verifiers report.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<PolicyWarning>,
}

/// A policy gap discover can name before any run reaches delivery.
#[derive(Clone, Debug, Serialize, PartialEq, Eq, JsonSchema)]
pub struct PolicyWarning {
    /// The gap, such as `verifier_inputs_unavailable`.
    pub code: String,
    pub verifier: String,
    pub severity: WarningSeverity,
    /// The policy change that clears it.
    pub fix: String,
}

/// Whether a policy warning holds delivery.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WarningSeverity {
    /// Delivery reports the code as unmet whatever the verifier reports.
    Blocking,
    /// Delivery proceeds; the policy records less than it could.
    Info,
}

fn delivery_warnings(policy: &RepositoryPolicy) -> Vec<PolicyWarning> {
    use crate::gates::{GateClass, GateMode};
    let Some(delivery) = &policy.delivery else {
        return Vec::new();
    };
    let warning = |code: &str, verifier: &str, severity, fix: String| PolicyWarning {
        code: code.into(),
        verifier: verifier.into(),
        severity,
        fix,
    };
    policy
        .verifications
        .iter()
        .filter(|binding| delivery.required_verifiers.contains(&binding.id))
        .filter(|binding| {
            policy
                .gates
                .requirement(GateClass::Verification, &binding.id)
                == GateMode::Error
        })
        .filter_map(|binding| match &binding.case_report {
            None => Some(warning(
                "case_report_unconfigured",
                &binding.id,
                WarningSeverity::Info,
                format!(
                    "a clean exit satisfies delivery; declare [verifications.case_report] \
                     with verifier_inputs for {} to require named cases",
                    binding.id
                ),
            )),
            Some(report) if report.verifier_inputs.is_empty() => Some(warning(
                "verifier_inputs_unavailable",
                &binding.id,
                WarningSeverity::Blocking,
                format!(
                    "list verifier_inputs in [verifications.case_report] for {}",
                    binding.id
                ),
            )),
            Some(_) => None,
        })
        .collect()
}

/// One applicable policy file, the directory it governs and the verifiers
/// it supplies to the scope.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub struct PolicyScope {
    pub source: String,
    pub directory: String,
    pub verifiers: Vec<String>,
}

/// A verifier id that no single policy file governs for the whole scope.
/// It stays pending until the policy or the scope resolves it.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub struct PolicyConflict {
    pub verifier: String,
    pub sources: Vec<String>,
}

/// One path a change between two trees touches, with Git's status letter.
#[derive(Clone, Serialize, JsonSchema)]
pub struct Change {
    pub status: String,
    pub path: String,
}

impl Binding {
    pub fn covers_path(&self, path: &str) -> bool {
        self.path_prefixes.is_empty()
            || self
                .path_prefixes
                .iter()
                .any(|prefix| Path::new(path).starts_with(prefix))
    }

    pub fn applies_to(&self, scope: &[String]) -> bool {
        scope.is_empty()
            || self.path_prefixes.is_empty()
            || self.path_prefixes.iter().any(|prefix| {
                scope.iter().any(|path| {
                    Path::new(path).starts_with(prefix) || Path::new(prefix).starts_with(path)
                })
            })
    }

    pub fn validate(&self) -> Result<()> {
        if [
            self.case_report.is_some(),
            self.report.is_some(),
            self.regeneration.is_some(),
        ]
        .into_iter()
        .filter(|present| *present)
        .count()
            > 1
        {
            return Err(format!(
                "verifier {} declares more than one of case_report, report and regeneration, \
                 but its stdout carries one report: keep one in [[verifications]] of {POLICY}",
                self.id
            )
            .into());
        }
        if let Some(report) = &self.case_report {
            report.validate()?;
            for input in report
                .verifier_inputs
                .iter()
                .chain(report.case_inputs.values().flatten())
            {
                validate_path(input)?;
            }
        }
        if let Some(lever) = &self.lever {
            lever.validate(&self.id)?;
        }
        if let Some(report) = &self.report {
            let mut seen = BTreeSet::new();
            for input in &report.inputs {
                validate_path(input)?;
                if !seen.insert(input) {
                    return Err(format!(
                        "verifier {} lists report input {input} twice; remove one in {POLICY}",
                        self.id
                    )
                    .into());
                }
            }
        }
        validate_verifier_id(&self.id)?;
        if !matches!(self.stage.as_str(), "reproduce" | "verify") {
            return Err("unsupported verification stage".into());
        }
        for path in &self.path_prefixes {
            validate_path(path)?;
        }
        if self.argv.first().is_none_or(|program| program.is_empty())
            || self.argv.len() > 128
            || self
                .argv
                .iter()
                .any(|arg| arg.len() > 8192 || arg.contains('\0'))
        {
            return Err("invalid verifier argument vector".into());
        }
        let path = self.criterion.split('#').next().unwrap_or("");
        validate_path(path)?;
        if let Some(resources) = &self.resources {
            resources.validate()?;
        }
        Ok(())
    }
}

pub fn validate_verifier_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    {
        return Err("invalid verifier id".into());
    }
    Ok(())
}

pub fn validate_path(path: &str) -> Result<()> {
    if path.is_empty()
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
    {
        return Err(format!("invalid repository-relative path {path:?}").into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// An in-memory tree: path -> (kind, content). Object ids are the paths themselves.
    struct Tree(BTreeMap<&'static str, (EntryKind, &'static str)>);

    impl SnapshotReader for Tree {
        fn text_sources(
            &self,
            tree: &str,
            paths: &[&str],
        ) -> Result<Vec<(String, Option<String>)>> {
            text_sources(self, tree, paths)
        }
    }

    impl RepositoryView for Tree {
        fn root(&self) -> &Path {
            Path::new("/repository")
        }
        fn tree(&self, _: &str) -> Result<String> {
            Ok("tree".into())
        }
        fn entries(&self, _: &str) -> Result<Vec<TreeEntry>> {
            Ok(self
                .0
                .iter()
                .map(|(path, (kind, _))| TreeEntry {
                    path: (*path).into(),
                    kind: *kind,
                    object: (*path).into(),
                })
                .collect())
        }
        fn blob(&self, object: &str, limit: usize) -> Result<Vec<u8>> {
            let content = self.0.get(object).ok_or("missing object")?.1;
            if content.len() > limit {
                return Err("object exceeds limit".into());
            }
            Ok(content.as_bytes().to_vec())
        }
        fn check_ref_name(&self, reference: &str) -> Result<()> {
            if reference.contains("..") {
                return Err("invalid reference".into());
            }
            Ok(())
        }
        fn changes(&self, _: &str, _: &str) -> Result<Vec<Change>> {
            unreachable!()
        }
        fn materialize(&self, _: &str, _: &Path) -> Result<()> {
            unreachable!()
        }
    }

    const POLICY_TEXT: &str = r#"
schema_version = 1

[[verifications]]
id = "unit"
stage = "verify"
argv = ["make", "test"]
criterion = "CONTRIBUTING.md#tests"

[[verifications]]
id = "lint"
stage = "verify"
argv = ["make", "lint"]
criterion = "docs/missing.md"

[delivery]
target_ref = "refs/heads/main"
required_verifiers = ["unit"]
independent_review = false
"#;

    fn tree() -> Tree {
        Tree(BTreeMap::from([
            (POLICY, (EntryKind::File, POLICY_TEXT)),
            (
                "CONTRIBUTING.md",
                (EntryKind::File, "# Tests\nRun make test.\n"),
            ),
            ("Makefile", (EntryKind::File, "test:\n\tcargo test\n")),
            ("docs/missing.md", (EntryKind::Symlink, "CONTRIBUTING.md")),
            ("scripts/check", (EntryKind::Executable, "#!/bin/sh\n")),
        ]))
    }

    #[test]
    fn discovery_reads_policy_from_tree_primitives() {
        let policy = policy_on_tree(&tree(), "tree", &[], &[]).unwrap();
        assert_eq!(policy.repository, Path::new("/repository"));
        assert_eq!(policy.policy_tree, "tree");
        assert_eq!(policy.policy_sources, [".haydn.toml", "CONTRIBUTING.md"]);
        assert_eq!(policy.command_sources, ["Makefile"]);
        let ids: Vec<_> = policy.verifications.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["unit"], "a symlinked criterion is not a regular file");
        assert_eq!(
            policy.diagnostics,
            ["verifier lint has an unavailable criterion file: docs/missing.md"]
        );
        assert_eq!(policy.delivery.unwrap().target_ref, "refs/heads/main");
    }

    #[test]
    fn a_required_verifier_without_a_case_report_is_noted_as_information() {
        let policy = policy_on_tree(&tree(), "tree", &[], &[]).unwrap();
        assert_eq!(policy.warnings.len(), 1);
        assert_eq!(policy.warnings[0].code, "case_report_unconfigured");
        assert_eq!(policy.warnings[0].severity, WarningSeverity::Info);
        assert_eq!(policy.warnings[0].verifier, "unit");
        assert!(
            policy.warnings[0]
                .fix
                .contains("[verifications.case_report]")
        );
        let mut tree = tree();
        let text = format!("{POLICY_TEXT}\n[gates]\nverification = \"warning\"\n");
        tree.0
            .insert(POLICY, (EntryKind::File, Box::leak(text.into_boxed_str())));
        let policy = policy_on_tree(&tree, "tree", &[], &[]).unwrap();
        assert!(
            policy.warnings.is_empty(),
            "a warning gate already waives it"
        );
    }

    #[test]
    fn delivery_with_an_invalid_ref_is_reported_not_accepted() {
        let mut tree = tree();
        let text = POLICY_TEXT.replace("refs/heads/main", "refs/heads/a..b");
        tree.0
            .insert(POLICY, (EntryKind::File, Box::leak(text.into_boxed_str())));
        let policy = policy_on_tree(&tree, "tree", &[], &[]).unwrap();
        assert!(policy.delivery.is_none());
        assert_eq!(policy.diagnostics.len(), 2);
    }

    #[test]
    fn retention_belongs_to_the_root_policy_within_its_range() {
        let with = |days: &str| {
            let mut tree = tree();
            let text = format!("{POLICY_TEXT}\n[retention]\nartifact_days = {days}\n");
            tree.0
                .insert(POLICY, (EntryKind::File, Box::leak(text.into_boxed_str())));
            policy_on_tree(&tree, "tree", &[], &[]).unwrap()
        };
        assert_eq!(with("7").retention.unwrap().ms(), 7 * 24 * 60 * 60 * 1000);
        for refused in ["0", "3651"] {
            let policy = with(refused);
            assert!(policy.retention.is_none());
            assert!(policy.diagnostics[0].contains("artifact_days must be 1 to 3650"));
        }
        let nested = nested(&[(
            "a/.haydn.toml",
            "schema_version = 1\n[retention]\nartifact_days = 7\n",
        )]);
        let policy = policy_on_tree(&nested, "tree", &[], &[]).unwrap();
        assert!(policy.retention.is_none());
        assert!(policy.diagnostics[0].contains("retention"));
    }

    #[test]
    fn verification_isolation_belongs_to_the_root_policy() {
        let mut tree = tree();
        let text = format!("{POLICY_TEXT}\n[verification]\nisolation = \"container\"\n");
        tree.0
            .insert(POLICY, (EntryKind::File, Box::leak(text.into_boxed_str())));
        let policy = policy_on_tree(&tree, "tree", &[], &[]).unwrap();
        assert_eq!(
            policy.verification.unwrap().isolation,
            crate::isolation::Isolation::Container
        );
        let nested = nested(&[(
            "a/.haydn.toml",
            "schema_version = 1\n[verification]\nisolation = \"process\"\n",
        )]);
        let policy = policy_on_tree(&nested, "tree", &[], &[]).unwrap();
        assert!(policy.verification.is_none());
        assert!(policy.diagnostics[0].contains("verification"));
    }

    #[test]
    fn resources_belong_to_the_root_policy_within_the_maxima() {
        let root = |memory: u32| {
            let mut tree = tree();
            let text = format!(
                "schema_version = 1\n[[verifications]]\nid = \"unit\"\nstage = \"verify\"\n\
                 argv = [\"make\"]\ncriterion = \"CONTRIBUTING.md\"\n\
                 [verifications.resources]\nmemory_mib = {memory}\n"
            );
            tree.0
                .insert(POLICY, (EntryKind::File, Box::leak(text.into_boxed_str())));
            policy_on_tree(&tree, "tree", &[], &[]).unwrap()
        };
        let policy = root(2048);
        assert_eq!(
            policy.verifications[0].resources.unwrap().memory_mib,
            Some(2048)
        );
        let policy = root(999_999);
        assert!(policy.verifications.is_empty());
        assert!(
            policy.diagnostics.iter().any(|d| d.contains("memory_mib")),
            "{:?}",
            policy.diagnostics
        );
        let nested = nested(&[(
            "a/.haydn.toml",
            "schema_version = 1\n[[verifications]]\nid = \"deep\"\nstage = \"verify\"\n\
             argv = [\"make\"]\ncriterion = \"CONTRIBUTING.md\"\n\
             [verifications.resources]\nprocesses = 512\n",
        )]);
        let policy = policy_on_tree(&nested, "tree", &[], &[]).unwrap();
        assert!(policy.verifications.iter().all(|b| b.id != "deep"));
        assert!(
            policy.diagnostics.iter().any(|d| d.contains("resources")),
            "{:?}",
            policy.diagnostics
        );
    }

    #[test]
    fn the_root_sets_gate_modes_and_nested_files_only_tighten_them() {
        use crate::gates::GateMode as Mode;
        let root = format!(
            "{ROOT_WITH_WORKFLOW}\n[gates]\nscope = \"off\"\nfindings = \"warning\"\n\
             [hooks]\nscope_edits = true\n"
        );
        let mut tree = nested(&[
            (
                "a/.haydn.toml",
                "schema_version = 1\n[gates]\nscope = \"warning\"\nreview = \"off\"\n",
            ),
            (
                "b/.haydn.toml",
                "schema_version = 1\n[hooks]\nstop = false\n",
            ),
        ]);
        tree.0
            .insert(POLICY, (EntryKind::File, Box::leak(root.into_boxed_str())));
        let outside = policy_on_tree(&tree, "tree", &scope(&["c"]), &[]).unwrap();
        assert_eq!(outside.gates.scope, Some(Mode::Off));
        assert_eq!(outside.gates.findings, Some(Mode::Warning));
        assert!(outside.hooks.scope_edits && outside.hooks.stop);
        let inside = policy_on_tree(&tree, "tree", &scope(&["a/src"]), &[]).unwrap();
        assert_eq!(inside.gates.scope, Some(Mode::Warning));
        assert_eq!(inside.gates.findings, Some(Mode::Warning));
        assert_eq!(
            inside.gates.mode(crate::gates::GateClass::Review),
            Mode::Error
        );
        assert!(inside.diagnostics[0].contains("gate review can only be tightened"));
        let hooks = policy_on_tree(&tree, "tree", &scope(&["b"]), &[]).unwrap();
        assert!(hooks.hooks.stop);
        assert!(hooks.diagnostics[0].contains("hooks"));
    }

    #[test]
    fn policy_files_and_text_sources_skip_non_regular_entries() {
        let tree = tree();
        assert!(tree.policy_file("tree", "docs/missing.md").is_err());
        assert_eq!(tree.tracked_files("tree").unwrap().len(), 4);
        let texts = text_sources(&tree, "tree", &["Makefile", "docs/missing.md"]).unwrap();
        assert!(texts[0].1.is_some());
        assert!(texts[1].1.is_none());
    }

    const ROOT_WITH_WORKFLOW: &str = r#"
schema_version = 1

[[verifications]]
id = "unit"
stage = "verify"
argv = ["make", "test"]
criterion = "CONTRIBUTING.md"

[workflow]
stages = [{ stage = "verify", checks = ["unit"] }]
"#;

    const NESTED_UNIT: &str = r#"
schema_version = 1

[[verifications]]
id = "unit"
stage = "verify"
argv = ["cargo", "test"]
criterion = "CONTRIBUTING.md"

[[verifications]]
id = "repro"
stage = "reproduce"
argv = ["cargo", "run", "--example", "repro"]
criterion = "CONTRIBUTING.md"

[workflow]
stages = [
  { stage = "reproduce", checks = ["repro"] },
  { stage = "verify", checks = ["unit"] },
]
"#;

    fn nested(files: &[(&'static str, &'static str)]) -> Tree {
        let mut tree = Tree(BTreeMap::from([
            (POLICY, (EntryKind::File, ROOT_WITH_WORKFLOW)),
            ("CONTRIBUTING.md", (EntryKind::File, "# Tests\n")),
        ]));
        for (path, text) in files {
            tree.0.insert(path, (EntryKind::File, text));
        }
        tree
    }

    fn scope(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn a_nested_policy_that_contains_the_scope_replaces_outer_verifiers() {
        let tree = nested(&[("crates/a/.haydn.toml", NESTED_UNIT)]);
        let policy = policy_on_tree(&tree, "tree", &scope(&["crates/a/src"]), &[]).unwrap();
        assert!(policy.diagnostics.is_empty(), "{:?}", policy.diagnostics);
        let unit = &policy.verifications[0];
        assert_eq!(unit.argv, ["cargo", "test"]);
        assert_eq!(unit.path_prefixes, ["crates/a"]);
        assert_eq!(policy.policy_scopes.len(), 2);
        assert_eq!(policy.policy_scopes[1].verifiers, ["unit", "repro"]);
        let workflow = policy.workflow.unwrap();
        assert_eq!(workflow.source, "crates/a/.haydn.toml");
        let checks = workflow.checks().collect::<Vec<_>>();
        assert_eq!(checks, [("reproduce", "repro"), ("verify", "unit")]);

        let outside = policy_on_tree(&tree, "tree", &scope(&["src"]), &[]).unwrap();
        assert!(
            outside.policy_scopes.is_empty(),
            "the nested file does not apply"
        );
        assert_eq!(outside.verifications[0].argv, ["make", "test"]);
        assert_eq!(outside.workflow.unwrap().source, POLICY);
    }

    #[test]
    fn a_verifier_two_policies_govern_for_one_scope_stays_pending() {
        let tree = nested(&[("crates/a/.haydn.toml", NESTED_UNIT)]);
        let policy = policy_on_tree(&tree, "tree", &scope(&["crates/a", "src"]), &[]).unwrap();
        let ids = policy
            .verifications
            .iter()
            .map(|b| b.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["repro"]);
        assert_eq!(policy.conflicts.len(), 1);
        assert_eq!(policy.conflicts[0].verifier, "unit");
        assert_eq!(
            policy.conflicts[0].sources,
            [".haydn.toml", "crates/a/.haydn.toml"]
        );
        assert_eq!(policy.workflow.unwrap().source, POLICY);
        assert!(policy.diagnostics[0].contains("stays pending"));
    }

    #[test]
    fn a_nested_policy_declares_only_scoped_verifiers_and_a_workflow() {
        let delivery = "schema_version = 1\n[delivery]\ntarget_ref = \"refs/heads/main\"\n\
            required_verifiers = []\nindependent_review = false\n";
        let outside = "schema_version = 1\n[[verifications]]\nid = \"x\"\n\
            stage = \"verify\"\npath_prefixes = [\"src\"]\nargv = [\"true\"]\n\
            criterion = \"CONTRIBUTING.md\"\n";
        let unknown = "schema_version = 1\n[workflow]\n\
            stages = [{ stage = \"verify\", checks = [\"missing\"] }]\n";
        let inherited = "schema_version = 1\n[workflow]\n\
            stages = [{ stage = \"verify\", checks = [\"unit\"] }]\n";
        let tree = nested(&[
            ("a/.haydn.toml", delivery),
            ("b/.haydn.toml", outside),
            ("c/.haydn.toml", unknown),
            ("d/.haydn.toml", inherited),
        ]);
        let policy = policy_on_tree(&tree, "tree", &[], &[]).unwrap();
        assert_eq!(policy.diagnostics.len(), 3, "{:?}", policy.diagnostics);
        assert!(policy.diagnostics[0].starts_with("a/.haydn.toml: a nested policy"));
        assert!(policy.diagnostics[1].contains("lies outside b"));
        assert!(policy.diagnostics[2].contains("missing is not a declared verify"));
        let within_d = policy_on_tree(&tree, "tree", &scope(&["d/x"]), &[]).unwrap();
        assert_eq!(within_d.workflow.unwrap().source, "d/.haydn.toml");
    }

    #[test]
    fn workflow_stages_follow_the_shared_order() {
        let text = ROOT_WITH_WORKFLOW.replace(
            "stages = [{ stage = \"verify\", checks = [\"unit\"] }]",
            "stages = [{ stage = \"verify\", checks = [\"unit\"] }, \
             { stage = \"reproduce\", checks = [\"unit\"] }]",
        );
        let mut tree = nested(&[]);
        tree.0
            .insert(POLICY, (EntryKind::File, Box::leak(text.into_boxed_str())));
        let policy = policy_on_tree(&tree, "tree", &[], &[]).unwrap();
        assert!(policy.verifications.is_empty());
        assert!(policy.diagnostics[0].contains("shared order"));
    }

    const ROOT_WITH_PRESET: &str = r#"
schema_version = 1
preset = { name = "rust-cli", version = "1.0.0" }
extensions = [
  { id = "review", version = "0.1.0", catalog = "catalog" },
  { id = "audit", version = "0.1.0", catalog = "catalog" },
]

[[verifications]]
id = "test"
stage = "verify"
argv = ["make", "test"]
criterion = "Cargo.toml"
"#;

    const TEAM_INDEX: &str = r#"
schema_version = 1
name = "team"
extensions = [
  { name = "review", version = "0.1.0", path = "review" },
  { name = "audit", version = "0.1.0", path = "audit" },
]
"#;

    fn extension(id: &str, verifier: &str) -> &'static str {
        let text = format!(
            "schema_version = 1\nid = \"{id}\"\nversion = \"0.1.0\"\n\n\
             [[verifications]]\nid = \"{verifier}\"\nstage = \"verify\"\n\
             argv = [\"make\", \"{verifier}\"]\ncriterion = \"Cargo.toml\"\n"
        );
        Box::leak(text.into_boxed_str())
    }

    fn layered(root: String, audit: &'static str) -> Tree {
        Tree(BTreeMap::from([
            (
                POLICY,
                (EntryKind::File, &*Box::leak(root.into_boxed_str())),
            ),
            ("Cargo.toml", (EntryKind::File, "[package]\n")),
            ("catalog/catalog.toml", (EntryKind::File, TEAM_INDEX)),
            (
                "catalog/review/extension.toml",
                (EntryKind::File, extension("review", "review-lint")),
            ),
            ("catalog/audit/extension.toml", (EntryKind::File, audit)),
        ]))
    }

    fn ids(policy: &RepositoryPolicy) -> Vec<&str> {
        let mut ids = policy
            .verifications
            .iter()
            .map(|binding| binding.id.as_str())
            .collect::<Vec<_>>();
        ids.sort();
        ids
    }

    #[test]
    fn a_preset_and_extensions_lie_beneath_the_root_policy() {
        let tree = layered(ROOT_WITH_PRESET.into(), extension("audit", "audit"));
        let policy = policy_on_tree(&tree, "tree", &[], &[]).unwrap();
        assert!(policy.diagnostics.is_empty(), "{:?}", policy.diagnostics);
        assert_eq!(
            ids(&policy),
            ["audit", "clippy", "fmt", "review-lint", "test"]
        );
        let test = policy.verifications.iter().find(|b| b.id == "test");
        assert_eq!(test.unwrap().argv, ["make", "test"]);
        assert_eq!(policy.workflow.unwrap().stages[0].checks.len(), 3);
        let applied = policy.catalog.unwrap();
        let preset = applied.preset.unwrap();
        assert_eq!(preset.catalog, catalog::Origin::Builtin);
        assert_eq!(preset.verifiers, ["fmt", "clippy"]);
        assert_eq!(preset.gates.len(), 3);
        assert_eq!(applied.extensions[1].path, "catalog/audit");
    }

    #[test]
    fn preset_gates_apply_beneath_the_root_gates() {
        use crate::gates::{GateClass::Verification, GateMode};
        let tree = layered(ROOT_WITH_PRESET.into(), extension("audit", "audit"));
        let gates = policy_on_tree(&tree, "tree", &[], &[]).unwrap().gates;
        assert_eq!(gates.requirement(Verification, "fmt"), GateMode::Warning);
        assert_eq!(gates.requirement(Verification, "clippy"), GateMode::Error);
        // The root policy declares `test` itself, so the preset's gate for
        // it does not apply.
        assert_eq!(gates.verifiers.len(), 2);
        let root = format!(
            "{ROOT_WITH_PRESET}\n[gates]\nverification = \"off\"\n\
             [[gates.verifiers]]\nverifier = \"fmt\"\nmode = \"error\"\n"
        );
        let tree = layered(root, extension("audit", "audit"));
        let gates = policy_on_tree(&tree, "tree", &[], &[]).unwrap().gates;
        assert_eq!(gates.requirement(Verification, "fmt"), GateMode::Error);
        assert_eq!(gates.requirement(Verification, "clippy"), GateMode::Error);
        assert_eq!(gates.requirement(Verification, "test"), GateMode::Off);
    }

    #[test]
    fn extensions_that_share_a_verifier_id_leave_it_pending() {
        let tree = layered(ROOT_WITH_PRESET.into(), extension("audit", "review-lint"));
        let policy = policy_on_tree(&tree, "tree", &[], &[]).unwrap();
        assert_eq!(ids(&policy), ["clippy", "fmt", "test"]);
        assert_eq!(policy.conflicts[0].verifier, "review-lint");
        assert_eq!(
            policy.conflicts[0].sources,
            [
                "catalog/review/extension.toml",
                "catalog/audit/extension.toml"
            ]
        );
        assert!(policy.diagnostics[0].contains("stays pending"));
        let resolved = format!(
            "{ROOT_WITH_PRESET}\n[[verifications]]\nid = \"review-lint\"\n\
             stage = \"verify\"\nargv = [\"true\"]\ncriterion = \"Cargo.toml\"\n"
        );
        let tree = layered(resolved, extension("audit", "review-lint"));
        let policy = policy_on_tree(&tree, "tree", &[], &[]).unwrap();
        assert!(policy.conflicts.is_empty());
        assert!(policy.catalog.unwrap().extensions[0].verifiers.is_empty());
    }

    #[test]
    fn pins_must_match_the_catalog() {
        let digest = format!("sha256:{}", "0".repeat(64));
        let wrong = ROOT_WITH_PRESET.replace(
            "version = \"1.0.0\" }",
            &format!("version = \"1.0.0\", digest = \"{digest}\" }}"),
        );
        let policy = policy_on_tree(
            &layered(wrong, extension("audit", "audit")),
            "tree",
            &[],
            &[],
        )
        .unwrap();
        assert!(policy.verifications.is_empty());
        assert!(policy.diagnostics[0].contains("preset rust-cli"));
        let unpinned = ROOT_WITH_PRESET.replace(", version = \"1.0.0\" }", " }");
        let policy = policy_on_tree(
            &layered(unpinned, extension("audit", "audit")),
            "tree",
            &[],
            &[],
        )
        .unwrap();
        assert!(policy.diagnostics[0].contains("version or digest"));
    }

    #[test]
    fn a_nested_policy_cannot_pin_a_preset() {
        let tree = nested(&[(
            "crates/a/.haydn.toml",
            "schema_version = 1\npreset = { name = \"go-module\", version = \"1.0.0\" }\n",
        )]);
        let policy = policy_on_tree(&tree, "tree", &[], &[]).unwrap();
        assert!(policy.diagnostics[0].contains("presets and extensions"));
    }
}
