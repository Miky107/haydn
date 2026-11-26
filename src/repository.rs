use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::analysis::ports::SnapshotReader;
use crate::{Result, cases, commands, dependencies, generated, limits, provider_report};

/// The repository policy file, read from the approved policy tree.
pub const POLICY: &str = ".haydn.toml";
const POLICY_FILE_LIMIT: usize = 256 * 1024;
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

/// The repository policy file, `.haydn.toml`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Bindings {
    schema_version: u32,
    #[serde(default)]
    verifications: Vec<Binding>,
    #[serde(default)]
    dependency_rules: Vec<dependencies::Rule>,
    delivery: Option<DeliveryPolicy>,
    /// Budgets every run opened on this policy applies.
    #[serde(default)]
    budgets: Vec<limits::Budget>,
    /// Generated outputs; each declaration also runs as verifier `generated.ID`.
    #[serde(default)]
    generated: Vec<generated::Declaration>,
}

/// What `discover` reports.
#[derive(Serialize, JsonSchema)]
pub struct Discovery {
    #[serde(flatten)]
    pub policy: RepositoryPolicy,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_discovery: Option<commands::Report>,
}

/// The JSON Schema of the repository policy file, `.haydn.toml`.
pub fn policy_schema() -> schemars::Schema {
    schemars::schema_for!(Bindings)
}

/// What `read-source` reports: one file's text on one tree.
#[derive(Serialize, JsonSchema)]
pub struct SourceText {
    pub schema_version: u32,
    pub content: String,
    pub tree: String,
    pub path: String,
}

impl SourceText {
    pub fn read(repository: &dyn RepositoryView, reference: &str, path: &str) -> Result<Self> {
        let tree = repository.tree(reference)?;
        Ok(Self {
            schema_version: 1,
            content: repository.policy_file(&tree, path)?,
            tree,
            path: path.to_owned(),
        })
    }
}

/// What `review` reports: the changes between two pinned trees.
#[derive(Serialize, JsonSchema)]
pub struct TreeDiff {
    pub schema_version: u32,
    pub repository: PathBuf,
    pub base: String,
    pub candidate: String,
    pub changes: Vec<Change>,
    pub method: String,
    /// How the changes touch generated outputs the base policy declares.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generated: Option<generated::Classification>,
}

impl TreeDiff {
    pub fn compute(repository: &dyn RepositoryView, base: &str, candidate: &str) -> Result<Self> {
        let base = repository.tree(base)?;
        let candidate = repository.tree(candidate)?;
        let changes = repository.changes(&base, &candidate)?;
        let declarations = policy_on_tree(repository, &base, &[], &[])?.generated;
        Ok(Self {
            schema_version: 1,
            repository: repository.root().to_path_buf(),
            generated: (!declarations.is_empty())
                .then(|| generated::classify(&declarations, &changes)),
            changes,
            base,
            candidate,
            method: "git-tree-diff".to_owned(),
        })
    }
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
        dependency_rules: Vec::new(),
        delivery: None,
        budgets: Vec::new(),
        generated: Vec::new(),
        diagnostics: Vec::new(),
    };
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
            || entry.path == POLICY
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
        if entry.path == POLICY {
            match read_bindings(repository, entry, scope) {
                Ok(bindings) => {
                    discovery.verifications = bindings.verifications;
                    discovery.dependency_rules = bindings.dependency_rules;
                    discovery.budgets = bindings.budgets;
                    discovery.generated = bindings.generated;
                    if let Some(delivery) = bindings.delivery {
                        match validate_delivery(repository, &delivery) {
                            Ok(()) => discovery.delivery = Some(delivery),
                            Err(error) => discovery
                                .diagnostics
                                .push(format!("{POLICY} delivery: {error}")),
                        }
                    }
                }
                Err(error) => discovery.diagnostics.push(format!("{POLICY}: {error}")),
            }
        }
    }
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
    discovery.dependency_rules.retain(|rule| {
        let (found, criterion) = present(&rule.criterion);
        if !found {
            discovery.diagnostics.push(format!(
                "dependency rule {} has an unavailable criterion file: {criterion}",
                rule.id
            ));
        }
        found
            && discovery
                .verifications
                .iter()
                .any(|binding| binding.id == rule.verifier)
    });
    let command_discovery =
        query.map(|query| discover_commands(repository, &entries, scope, &query));
    Ok(Discovery {
        policy: discovery,
        command_discovery,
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

fn read_bindings(
    repository: &dyn RepositoryView,
    entry: &TreeEntry,
    scope: &[String],
) -> Result<Bindings> {
    let text = String::from_utf8(repository.blob(&entry.object, POLICY_FILE_LIMIT)?)?;
    let mut config: Bindings = toml::from_str(&text)?;
    if config.schema_version != 1 {
        return Err("unsupported binding schema version".into());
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
    let mut rule_ids = BTreeSet::new();
    if config.dependency_rules.len() > dependencies::MAX_RULES {
        return Err("dependency rule count exceeds the policy limit".into());
    }
    for rule in &config.dependency_rules {
        rule.validate()?;
        if !rule_ids.insert(rule.id.as_str()) {
            return Err(format!("duplicate dependency rule id {}", rule.id).into());
        }
        if !config
            .verifications
            .iter()
            .any(|binding| binding.id == rule.verifier && binding.dependency_report.is_some())
        {
            return Err(format!(
                "dependency rule {} requires a declared graph verifier",
                rule.id
            )
            .into());
        }
    }
    config
        .verifications
        .retain(|binding| binding.applies_to(scope));
    Ok(config)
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric_report: Option<Box<provider_report::Binding>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependency_report: Option<Box<provider_report::Binding>>,
    /// Set only on the verifier synthesized from a `[[generated]]` declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regeneration: Option<Box<generated::Regeneration>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub syntax_report: Option<Box<provider_report::Binding>>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeliveryPolicy {
    pub target_ref: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_ref: Option<String>,
    pub required_verifiers: Vec<String>,
    pub independent_review: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct RepositoryPolicy {
    pub schema_version: u32,
    pub repository: PathBuf,
    pub policy_tree: String,
    pub policy_sources: Vec<String>,
    pub command_sources: Vec<String>,
    pub verifications: Vec<Binding>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dependency_rules: Vec<dependencies::Rule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivery: Option<DeliveryPolicy>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub budgets: Vec<limits::Budget>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub generated: Vec<generated::Declaration>,
    pub diagnostics: Vec<String>,
}

pub use crate::source::Change;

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
            self.metric_report.is_some(),
            self.dependency_report.is_some(),
            self.regeneration.is_some(),
            self.syntax_report.is_some(),
        ]
        .into_iter()
        .filter(|present| *present)
        .count()
            > 1
        {
            return Err("a verifier stdout can declare one report format".into());
        }
        for report in [
            self.metric_report.as_deref(),
            self.dependency_report.as_deref(),
            self.syntax_report.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            report.validate()?;
        }
        if self
            .syntax_report
            .as_ref()
            .is_some_and(|report| report.schema_version != crate::syntax_protocol::VERSION)
        {
            return Err("unsupported syntax report protocol version".into());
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
    fn policy_files_and_text_sources_skip_non_regular_entries() {
        let tree = tree();
        assert!(tree.policy_file("tree", "docs/missing.md").is_err());
        assert_eq!(tree.tracked_files("tree").unwrap().len(), 4);
        let texts = text_sources(&tree, "tree", &["Makefile", "docs/missing.md"]).unwrap();
        assert!(texts[0].1.is_some());
        assert!(texts[1].1.is_none());
    }
}
