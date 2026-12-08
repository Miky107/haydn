use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::artifacts::RetentionPolicy;
use crate::gates::{GateModes, HookPolicy};
use crate::isolation::{RuntimeReadiness, VerificationPolicy};
use crate::{Result, cases, commands, generated, kinds, levers, limits, reports};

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

    /// The key of the project whose objects live in `common_dir`: the same in
    /// every clone (ADR 0071, ADR 0086). `None` when it cannot be told.
    fn project_key(&self, _common_dir: &Path) -> Option<String> {
        None
    }

    /// The host's temporary directories and its home directory.
    fn places(&self) -> Places {
        Places::default()
    }

    /// `path` with the links of its existing part followed.
    fn real_path(&self, path: &Path) -> PathBuf {
        path.to_path_buf()
    }

    /// The nearest directory that exists at or above `path`.
    fn nearest_directory(&self, path: &Path) -> Option<PathBuf> {
        Some(path.to_path_buf())
    }
}

/// Places of the host a guard reads: where scratch work goes and what `~`
/// means.
#[derive(Clone, Debug, Default)]
pub struct Places {
    pub temporary: Vec<PathBuf>,
    pub home: Option<PathBuf>,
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
    /// Whether two trees hold the same project files, whatever home each was
    /// composed with.
    fn same_project(&self, left: &str, right: &str) -> Result<bool> {
        Ok(left == right)
    }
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

    /// The newest commits on the first-parent line of `reference`, newest
    /// first, each with the tree it leaves and the tree of its first parent.
    fn recent_steps(&self, _reference: &str, _limit: usize) -> Result<Vec<Step>> {
        Err("this repository offers no history".into())
    }

    /// The project's gate classes and directions (ADR 0093), kept in Haydn's home, as text.
    fn gate_policy(&self) -> Result<Option<String>> {
        Ok(None)
    }

    /// The rules of the project's table that match gate lines (ADR 0093),
    /// from the policy Haydn's home keeps.
    fn gate_rules(&self) -> Result<Vec<crate::lessons::Rule>> {
        Ok(Vec::new())
    }

    /// The approvals of gate changes (ADR 0093), kept in Haydn's home, as text.
    fn gate_approvals(&self) -> Result<Option<String>> {
        Ok(None)
    }

    /// One key for the project, equal in every worktree of it, under which
    /// records that outlive a run are kept. `None` when the repository
    /// cannot say. Bridge for the project key of ADR 0071: one function.
    fn project_key(&self) -> Option<String> {
        None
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
    /// it, limited to the files `pathspecs` select in Git's own syntax (all
    /// of them when none are given). A merge commit and a commit that
    /// changes no selected file have none.
    fn commit_patch(
        &self,
        _commit: &str,
        _inverse: bool,
        _pathspecs: &[String],
    ) -> Result<Vec<u8>> {
        Err("this repository offers no commit patches".into())
    }

    /// The files each non-merge commit reachable from `reference` changed,
    /// newest first, at most `limit` of them, leaving out the commits
    /// reachable from `exclude`. Renames count as a delete and an add.
    fn commit_files(
        &self,
        _reference: &str,
        _exclude: Option<&str>,
        _limit: usize,
    ) -> Result<Vec<crate::coupling::CommitFiles>> {
        Err("this repository offers no history".into())
    }

    /// The checkout this view reads and the branch it has checked out.
    fn checkout(&self) -> Result<Option<crate::worktree::Checkout>> {
        Ok(None)
    }

    /// Whether `ancestor` is `descendant` or reachable from it.
    fn is_ancestor(&self, _ancestor: &str, _descendant: &str) -> Result<bool> {
        Err("this repository cannot tell ancestry".into())
    }

    /// Whether merging `branch` into `default` would add nothing: `default`
    /// already holds every change of `branch`, as it does after a squash or
    /// a rebase merge, though none of the branch's commits is among its
    /// ancestors. A merge that conflicts adds something.
    fn merges_to_nothing(&self, _default: &str, _branch: &str) -> Result<bool> {
        Err("this repository cannot tell what a merge would add".into())
    }

    /// The branches, as full ref names, whose tips are ancestors of `default`
    /// (a full ref name): the answer to `is_ancestor` for every branch at once.
    fn merged_into(&self, _default: &str) -> Result<BTreeSet<String>> {
        Err("this repository cannot list the branches it holds".into())
    }

    /// The checkout of this repository that has `branch` checked out.
    fn worktree_of(&self, _branch: &str) -> Result<Option<PathBuf>> {
        Ok(None)
    }

    /// What git holds: branches, worktrees and, when `trees` asks, the
    /// tree of every commit a ref reaches.
    fn facts(&self, _trees: bool) -> Result<crate::hygiene::GitFacts> {
        Err("this repository cannot report its refs and worktrees".into())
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

    /// The local branches other than `default`, each with its newest commit and
    /// how many commits it holds that `default` does not (ADR 0086).
    fn branches(&self, _default: &str) -> Result<Vec<BranchInfo>> {
        Err("this repository offers no branch listing".into())
    }

    /// What Git says about one change against `default`: where it stands
    /// and whether `default` merged or reverted it (ADR 0086).
    fn lineage(&self, _query: &LineageQuery<'_>) -> Result<Lineage> {
        Err("this repository offers no lineage".into())
    }

    /// The tree of HEAD and the tree of the working copy as it stands, without
    /// touching the index or the checkout.
    fn working_state(&self) -> Result<WorkingState> {
        Err("this repository offers no working-tree state".into())
    }

    /// What `risk` would destroy in this checkout, in words, or `None` when
    /// nothing would be lost. Read with plumbing and without writes.
    fn work_at_risk(&self, _risk: &AtRisk) -> Result<Option<String>> {
        Err("this repository cannot say what a command would discard".into())
    }
}

/// A local branch as `branches` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchInfo {
    pub name: String,
    pub tip: String,
    /// When the tip was committed, in Unix epoch milliseconds.
    pub tip_ms: u64,
    /// Commits reachable from the branch and not from the default branch.
    pub ahead: u32,
    /// The checkout that has the branch checked out, when one does.
    pub checkout: Option<PathBuf>,
}

/// What a change is asked about: its branch or published head, the trees
/// its receipts verified, and the tree its run started from.
#[derive(Clone, Debug, Default)]
pub struct LineageQuery<'a> {
    /// The default branch's name.
    pub default: &'a str,
    /// The change's local branch, when it has one.
    pub branch: Option<&'a str>,
    /// The head a provider reported for the change, which names the work
    /// once its branch is gone.
    pub head: Option<&'a str>,
    /// The trees passing receipts verified.
    pub verified: &'a [String],
    /// The tree the work started from.
    pub base_tree: Option<&'a str>,
}

/// What Git says about a change against the default branch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lineage {
    /// The commit the change's branch or published head names.
    pub tip: Option<String>,
    pub tip_ms: Option<u64>,
    /// The default branch's newest commit.
    pub default_tip: Option<String>,
    /// Commits of the change that `default` does not hold.
    pub ahead: u32,
    /// The tip is reachable from the default branch.
    pub reachable: bool,
    /// A commit of the default branch introduced the change's whole diff:
    /// the change was squashed or rebased into it.
    pub squashed_into: Option<String>,
    /// A commit of the default branch has exactly the tree a passing receipt verified.
    pub tree_on_default: Option<String>,
    /// A later commit on the default branch undoes the change.
    pub reverted_by: Option<String>,
    /// Files the change's commits touch, when it is still ahead.
    pub changed: Vec<String>,
}

/// The tree of HEAD and the tree of the working copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkingState {
    pub head_tree: Option<String>,
    pub working_tree: String,
}

impl WorkingState {
    /// The working copy holds changes that no commit has.
    pub fn dirty(&self) -> bool {
        self.head_tree.as_deref() != Some(self.working_tree.as_str())
    }
}

/// Work a command may destroy, asked of the checkout before it runs. Paths
/// are relative to the checkout's root; none means the whole checkout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AtRisk {
    /// Edits to tracked files, staged or not.
    Uncommitted { paths: Vec<String> },
    /// Files Git does not track, and the ignored ones when `ignored`.
    Untracked { paths: Vec<String>, ignored: bool },
    /// Entries in the stash.
    Stash,
    /// Commits of the branch that no other ref reaches.
    Unmerged { branch: String },
    /// Commits of HEAD that no other ref and no `target` reach.
    Rewound { target: String },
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

/// One commit on a first-parent line: what it changed and what it said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub id: String,
    pub tree: String,
    /// The first parent's tree; the empty tree for a root commit.
    pub parent_tree: String,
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
    /// `[mutants]`: how many sites make a mutation result strong evidence.
    mutants: Option<crate::quality::MutantsTable>,
    /// `[quality]`: the adapter shell exempt from the mutation and coverage bars.
    quality: Option<crate::quality::QualityTable>,
    /// `[work_kinds]`: what a `oneliner` may change (ADR 0072).
    work_kinds: Option<kinds::Limits>,
    /// `[design]`: the thresholds of the design signals and the taste judge (ADR 0082).
    design: Option<crate::signals::Policy>,
    /// `[agent_text]`: the globs of the project's agent-facing text (ADR 0094).
    agent_text: Option<crate::agent_text::Declaration>,
    /// `[[rules]]`: the project's table of rules, each with how it is
    /// enforced (ADR 0080).
    #[serde(default)]
    rules: Vec<crate::lessons::Rule>,
    /// Removed pins (ADR 0084), read only to say what replaces them.
    #[serde(default)]
    #[schemars(skip)]
    preset: Option<toml::Value>,
    #[serde(default)]
    #[schemars(skip)]
    extensions: Option<toml::Value>,
    /// `[playbooks]`: the gate-backed playbook steps the operator let a
    /// project playbook replace (ADR 0084).
    playbooks: Option<crate::playbook::Policy>,
    /// The weakest verification isolation a delivery gate accepts.
    verification: Option<VerificationPolicy>,
    /// How each delivery gate is enforced; a nested file only tightens.
    gates: Option<GateModes>,
    /// What `haydn hook` enforces in a host session.
    hooks: Option<HookPolicy>,
    /// What `haydn text check` holds back from text meant for third parties.
    outbound: Option<crate::outbound::OutboundPolicy>,
    /// `[egress]`: what the hook's edge adds to its built-in scan (ADR 0101).
    egress: Option<crate::egress::EgressPolicy>,
    /// `[redact]`: patterns added to the built-in secret shapes (ADR 0101).
    redact: Option<crate::redact::RedactPolicy>,
    /// When a session should hand its run to a fresh one.
    handoff: Option<crate::relay::HandoffPolicy>,
    /// How many graph nodes fire at once and when a plan is sequential.
    graph: Option<crate::graph::GraphPolicy>,
    /// `[output]`: how much a command prints before it keeps the rest (ADR 0081).
    output: Option<crate::concise::OutputPolicy>,
    /// `[architecture]`: the levels the dependency rule judges (ADR 0100).
    architecture: Option<crate::architecture::Architecture>,
    /// `[latency]`: the thresholds and pins of the verifier tiers (ADR 0102).
    latency: Option<crate::latency::LatencyPolicy>,
    /// `[reduce]`: the replay budget of `keep-input --reduce` (ADR 0102).
    reduce: Option<crate::reduce::ReducePolicy>,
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
        quality: crate::quality::Policy::default(),
        work_kind_limits: kinds::Limits::default(),
        rules: Vec::new(),
        playbooks: crate::playbook::Policy::default(),
        design: crate::signals::Policy::default(),
        agent_text: Vec::new(),
        verification: None,
        gates: GateModes::default(),
        hooks: HookPolicy::default(),
        outbound: None,
        handoff: crate::relay::HandoffPolicy::default(),
        graph: crate::graph::GraphPolicy::default(),
        output: crate::concise::OutputPolicy::default(),
        architecture: crate::architecture::Architecture::default(),
        latency: crate::latency::LatencyPolicy::default(),
        reduce: crate::reduce::ReducePolicy::default(),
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
        let read = read_bindings(repository, entry, directory, &inherited, scope);
        let (bindings, own) = match read {
            Ok(read) => read,
            Err(error) => {
                discovery.diagnostics.push(format!("{source}: {error}"));
                // A root file that names its hooks and cannot be read leaves
                // the project's denials unknown, which is not "none".
                let names_hooks = directory.is_empty()
                    && repository
                        .blob(&entry.object, POLICY_FILE_LIMIT)
                        .map_or(true, |bytes| {
                            String::from_utf8_lossy(&bytes).contains("hooks")
                        });
                if names_hooks {
                    discovery.hooks.unreadable = Some(format!("{source}: {error}"));
                }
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
            if let Some(design) = bindings.design {
                match design.validate() {
                    Ok(()) => discovery.design = design,
                    Err(error) => discovery.diagnostics.push(format!("{source}: {error}")),
                }
            }
            if let Some(declared) = bindings.agent_text {
                match crate::agent_text::validate_globs(&declared.globs) {
                    Ok(()) => discovery.agent_text = declared.globs,
                    Err(error) => discovery.diagnostics.push(format!("{source}: {error}")),
                }
            }
            match crate::quality::Policy::new(bindings.mutants.as_ref(), bindings.quality.as_ref())
            {
                Ok(policy) => discovery.quality = policy,
                Err(error) => discovery.diagnostics.push(format!("{source}: {error}")),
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
            if let Some(playbooks) = bindings.playbooks {
                discovery.playbooks = playbooks;
            }
            discovery.verification = bindings.verification;
            discovery.hooks = bindings.hooks.unwrap_or_default();
            discovery.outbound = bindings.outbound;
            let egress = bindings.egress.unwrap_or_default();
            let redact = bindings.redact.unwrap_or_default();
            discovery.diagnostics.extend(
                egress
                    .scanners
                    .iter()
                    .filter_map(|scanner| scanner.check().err())
                    .chain(
                        redact
                            .patterns
                            .iter()
                            .filter_map(|pattern| pattern.check().err()),
                    )
                    .map(|problem| format!("{source}: {problem}")),
            );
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
            discovery.reduce = bindings.reduce.unwrap_or_default();
            match bindings.latency.unwrap_or_default() {
                latency if latency.validate().is_ok() => discovery.latency = latency,
                latency => discovery.diagnostics.push(format!(
                    "{source}: {}",
                    latency.validate().err().unwrap_or_default()
                )),
            }
            match bindings.architecture.unwrap_or_default() {
                levels if levels.check().is_ok() => discovery.architecture = levels,
                levels => discovery
                    .diagnostics
                    .push(levels.check().err().unwrap_or_default()),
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
/// What to do instead, for a policy that still pins a preset or lists
/// extensions (ADR 0084). Both are gone, and the file is refused whole
/// rather than half read.
fn removed_pin(config: &Bindings) -> Option<&'static str> {
    if config.preset.is_some() {
        return Some(
            "`preset` is no longer supported: haydn ships no presets or catalogs. \
             Remove the pin, build the project's environment and verifiers, and \
             declare them under [[verifications]] in the policy of the project's \
             home (`haydn home`)",
        );
    }
    config.extensions.is_some().then_some(
        "`extensions` is no longer supported: project playbooks replaced extensions. \
         Remove the pin and keep the team's changes as playbooks under \
         .agents/playbooks/ or in the project's home (`haydn home`); see \
         `haydn playbook list`",
    )
}

fn read_bindings(
    repository: &dyn RepositoryView,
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
    if let Some(removed) = removed_pin(&config) {
        return Err(removed.into());
    }
    if !directory.is_empty() {
        if config.delivery.is_some()
            || config.retention.is_some()
            || config.report.is_some()
            || config.mutants.is_some()
            || config.quality.is_some()
            || config.verification.is_some()
            || config.hooks.is_some()
            || config.outbound.is_some()
            || config.egress.is_some()
            || config.redact.is_some()
            || config.handoff.is_some()
            || config.graph.is_some()
            || config.output.is_some()
            || config.architecture.is_some()
            || config.latency.is_some()
            || config.reduce.is_some()
            || !config.budgets.is_empty()
            || !config.generated.is_empty()
            || config.playbooks.is_some()
        {
            return Err(
                "a nested policy declares only verifications, a workflow and \
                 tighter gates; delivery, retention, report bars, mutants, quality, verification, hooks, outbound, egress, redact, \
                 handoff, graph, output, architecture, budgets, generated outputs and playbooks \
                 tighter gates; delivery, retention, report bars, verification, hooks, outbound, \
                 handoff, graph, output, budgets, generated outputs and playbooks \
                 handoff, graph, latency, budgets, generated outputs, presets and extensions \
                 handoff, graph, latency, reduce, budgets, generated outputs, presets and extensions \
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
                    "verifier {} declares resources, which belong to the root policy",
                    binding.id
                )
                .into());
            }
        }
    }
    if let Some(playbooks) = &config.playbooks {
        playbooks.validate()?;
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
    crate::quality::Policy::new(config.mutants.as_ref(), config.quality.as_ref())?;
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
    if delivery
        .babysit_rounds
        .is_some_and(|rounds| !(1..=20).contains(&rounds))
    {
        return Err("babysit_rounds takes a number from 1 to 20".into());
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
    /// Container limits beyond the defaults; the root policy sets them.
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
    /// Read and ignored: a delivery that meets its requirements is recorded (ADR 0106).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<crate::automation::Mode>,
    /// Fix, push and recheck rounds a babysit makes before it stops and
    /// reports (ADR 0085); 3 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub babysit_rounds: Option<u32>,
    /// The text that marks temporary debug output; delivery refuses while a
    /// line the change adds still holds it (ADR 0102). `[DEBUG-` by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug_tag: Option<String>,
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
    /// `[mutants]` and `[quality]`; the defaults when the policy sets none.
    #[serde(skip_serializing_if = "crate::quality::Policy::is_default")]
    pub quality: crate::quality::Policy,
    /// What `[work_kinds]` lets a oneliner change; the defaults when unset.
    #[serde(skip_serializing_if = "kinds::Limits::is_default")]
    pub work_kind_limits: kinds::Limits,
    /// The rules of `[[rules]]`: what the project keeps and how each is enforced.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<crate::lessons::Rule>,
    /// What `[playbooks]` lets a project playbook change; nothing when unset.
    #[serde(skip_serializing_if = "crate::playbook::Policy::is_default")]
    pub playbooks: crate::playbook::Policy,
    /// What `[design]` sets for the signals and the taste judge; the defaults when unset.
    #[serde(skip_serializing_if = "crate::signals::Policy::is_default")]
    pub design: crate::signals::Policy,
    /// The globs `[agent_text]` declares for the project's agent-facing text (ADR 0094).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub agent_text: Vec<String>,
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
    /// The levels of `[architecture]`, for the dependency rule.
    #[serde(skip_serializing_if = "crate::architecture::Architecture::is_default")]
    pub architecture: crate::architecture::Architecture,
    #[serde(skip_serializing_if = "crate::latency::LatencyPolicy::is_default")]
    pub latency: crate::latency::LatencyPolicy,
    #[serde(skip_serializing_if = "crate::reduce::ReducePolicy::is_default")]
    pub reduce: crate::reduce::ReducePolicy,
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
            if !lever.properties.is_empty() && self.report.is_none() {
                return Err(format!(
                    "verifier {} declares lever properties but no `report = {{ format = ... }}`: its report, in JUnit, SARIF or metrics, is where each property gets a status; add it in [[verifications]] of {POLICY}",
                    self.id
                )
                .into());
            }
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

    fn layered(root: String) -> Tree {
        Tree(BTreeMap::from([(
            POLICY,
            (EntryKind::File, &*Box::leak(root.into_boxed_str())),
        )]))
    }

    #[test]
    fn a_policy_that_pins_a_preset_or_extensions_says_what_to_do() {
        for (pin, hint) in [
            (
                "preset = { name = \"rust-cli\", version = \"1.0.0\" }",
                "under [[verifications]] in the policy of the project's home (`haydn home`)",
            ),
            ("extensions = []", "keep the team's changes as playbooks"),
            (
                "extensions = [{ name = \"review\", version = \"0.1.0\" }]",
                "keep the team's changes as playbooks",
            ),
        ] {
            // Key-value pins come before the tables, as TOML requires.
            let root = format!(
                "schema_version = 1\n{pin}\n\n[[verifications]]\nid = \"test\"\n\
                 stage = \"verify\"\nargv = [\"make\", \"test\"]\ncriterion = \"Makefile\"\n"
            );
            let policy = policy_on_tree(&layered(root), "tree", &[], &[]).unwrap();
            assert!(policy.verifications.is_empty(), "{pin}");
            let message = &policy.diagnostics[0];
            assert!(message.contains(hint), "{message}");
            assert!(!message.contains("unknown field"), "{message}");
        }
    }

    #[test]
    fn a_nested_policy_cannot_adopt_playbook_changes() {
        let tree = nested(&[(
            "crates/a/.haydn.toml",
            "schema_version = 1\n[playbooks]\nadopted = []\n",
        )]);
        let policy = policy_on_tree(&tree, "tree", &[], &[]).unwrap();
        assert!(policy.diagnostics[0].contains("generated outputs and playbooks"));
    }

    #[test]
    fn the_root_policy_adopts_playbook_changes_by_digest() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let adopted = format!("schema_version = 1\n[playbooks]\nadopted = [\"{digest}\"]\n");
        let tree = layered(adopted);
        let policy = policy_on_tree(&tree, "tree", &[], &[]).unwrap();
        assert_eq!(policy.playbooks.adopted, [digest]);
        let malformed = layered("schema_version = 1\n[playbooks]\nadopted = [\"abc\"]\n".into());
        let policy = policy_on_tree(&malformed, "tree", &[], &[]).unwrap();
        assert!(
            policy.diagnostics[0].contains("not sha256:HEX"),
            "{:?}",
            policy.diagnostics
        );
    }
}
