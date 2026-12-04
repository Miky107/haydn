use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use marked_yaml::{LoaderOptions, Node, parse_yaml_with_options};
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use schemars::JsonSchema;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};


use crate::{
    Result,
    repository::{is_instruction_filename, validate_instruction_files, validate_path},
};

pub const MAX_SOURCES: usize = 64;
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
pub const MAX_SCAN_BYTES: usize = 512 * 1024;
const MAX_CANDIDATES: usize = 128;
const MAX_LITERAL_BYTES: usize = 4096;

pub struct Query {
    intent: Option<String>,
    words: Vec<String>,
    pub instruction_sources: BTreeSet<String>,
    pub instruction_files: Vec<String>,
}

impl Query {
    pub fn new(
        intent: Option<String>,
        instruction_sources: Vec<String>,
        instruction_files: Vec<String>,
    ) -> Result<Self> {
        validate_instruction_files(&instruction_files)?;
        let words = intent.as_deref().map(words).unwrap_or_default();
        if let Some(intent) = intent.as_deref()
            && (intent.len() > 256 || intent.chars().any(char::is_control) || words.is_empty())
        {
            return Err("invalid command discovery intent".into());
        }
        if instruction_sources.len() > MAX_SOURCES {
            return Err("instruction source count exceeds the discovery limit".into());
        }
        for path in &instruction_sources {
            validate_path(path)?;
        }
        Ok(Self {
            intent,
            words,
            instruction_sources: instruction_sources.into_iter().collect(),
            instruction_files,
        })
    }

    fn matches(&self, item: &Candidate) -> bool {
        if self.words.is_empty() {
            return true;
        }
        let searchable = [
            item.path.as_str(),
            item.name.as_deref().unwrap_or(""),
            item.command.as_deref().unwrap_or(""),
            item.reference.as_deref().unwrap_or(""),
            item.context.as_deref().unwrap_or(""),
        ];
        let candidate_words: Vec<_> = searchable.into_iter().flat_map(words).collect();
        // `unittest`, `pytest` and `tests` are about testing too.
        self.words.iter().all(|word| {
            candidate_words.iter().any(|candidate| {
                candidate == word
                    || (word.len() >= 4
                        && (candidate.starts_with(word.as_str())
                            || candidate.ends_with(word.as_str())))
            })
        })
    }
}

fn words(value: &str) -> Vec<String> {
    value
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Instructions,
    Make,
    Just,
    Task,
    Package,
    Workflow,
    Executable,
}

impl SourceKind {
    pub fn recognize(path: &str, executable: bool, instruction_files: &[String]) -> Option<Self> {
        let name = Path::new(path).file_name()?.to_str()?;
        match name {
            "README.md" => Some(Self::Instructions),
            filename if is_instruction_filename(filename, instruction_files) => {
                Some(Self::Instructions)
            }
            "Makefile" | "makefile" | "GNUmakefile" => Some(Self::Make),
            "justfile" | "Justfile" | ".justfile" => Some(Self::Just),
            "Taskfile.yml" | "Taskfile.yaml" => Some(Self::Task),
            "package.json" => Some(Self::Package),
            _ if parent(path) == ".github/workflows"
                && (name.ends_with(".yml") || name.ends_with(".yaml")) =>
            {
                Some(Self::Workflow)
            }
            _ if executable => Some(Self::Executable),
            _ => None,
        }
    }

    pub fn in_scope(self, path: &str, scope: &[String]) -> bool {
        match self {
            Self::Workflow => true,
            Self::Executable => {
                scope.is_empty()
                    || scope
                        .iter()
                        .any(|prefix| Path::new(path).starts_with(prefix))
            }
            _ => directory_in_scope(parent(path), scope),
        }
    }

    pub fn priority(self) -> u8 {
        match self {
            Self::Instructions => 0,
            Self::Workflow => 1,
            Self::Make | Self::Just | Self::Task | Self::Package => 2,
            Self::Executable => 3,
        }
    }
}

#[derive(Serialize, JsonSchema)]
pub struct Report {
    pub intent: Option<String>,
    pub candidates: Vec<Candidate>,
    pub examined_sources: usize,
    pub deferred_sources: usize,
    pub omitted_candidates: usize,
    pub coverage_gaps: Vec<Gap>,
}

impl Report {
    /// The commands the build files and CI workflows run, in rank order;
    /// prose examples are left out.
    pub fn documented(&self) -> impl Iterator<Item = (&str, &str)> {
        self.candidates
            .iter()
            // A command a README or contributing guide shows counts too: many
            // repositories document their tests nowhere else.
            .filter(|item| {
                matches!(
                    item.kind,
                    "package_script" | "ci_run_step" | "instruction_example"
                )
            })
            .filter_map(|item| Some((item.path.as_str(), item.command.as_deref()?)))
    }
}

#[derive(Serialize, JsonSchema)]
pub struct Gap {
    path: String,
    reason: &'static str,
}

#[derive(Serialize, JsonSchema)]
pub struct Candidate {
    #[serde(skip)]
    source_rank: usize,
    kind: &'static str,
    path: String,
    line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    declared_directory: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unresolved: Vec<&'static str>,
}

impl Candidate {
    fn new(kind: &'static str, path: &str, line: usize) -> Self {
        Self {
            source_rank: 0,
            kind,
            path: path.to_owned(),
            line,
            name: None,
            command: None,
            reference: None,
            context: None,
            declared_directory: None,
            unresolved: Vec::new(),
        }
    }
}

impl Report {
    pub fn new(query: &Query) -> Self {
        Self {
            intent: query.intent.clone(),
            candidates: Vec::new(),
            examined_sources: 0,
            deferred_sources: 0,
            omitted_candidates: 0,
            coverage_gaps: Vec::new(),
        }
    }

    pub fn gap(&mut self, path: &str, reason: &'static str) {
        self.coverage_gaps.push(Gap {
            path: path.to_owned(),
            reason,
        });
    }

    pub fn observe(
        &mut self,
        query: &Query,
        scope: &[String],
        kind: SourceKind,
        path: &str,
        text: &str,
    ) {
        self.examined_sources += 1;
        let candidates = match kind {
            SourceKind::Instructions => instructions(path, text),
            SourceKind::Make | SourceKind::Just => targets(kind, path, text),
            SourceKind::Task | SourceKind::Package | SourceKind::Workflow => {
                let manifest = if kind == SourceKind::Package {
                    let Ok(manifest) = serde_json::from_str::<PackageManifest>(text) else {
                        self.gap(path, "invalid_project_manifest");
                        return;
                    };
                    Some(manifest)
                } else {
                    None
                };
                let Ok(document) = parse_yaml_with_options(
                    0,
                    text,
                    LoaderOptions::default().error_on_duplicate_keys(true),
                ) else {
                    self.gap(path, "invalid_or_unsupported_document");
                    return;
                };
                if let Some(manifest) = manifest {
                    scripts(path, &document, &manifest)
                } else if kind == SourceKind::Task {
                    if field(&document, "includes").is_some() {
                        self.gap(path, "task_includes_unresolved");
                    }
                    tasks(path, &document)
                } else {
                    workflow(path, &document)
                }
            }
            SourceKind::Executable => {
                let mut item = Candidate::new("tracked_executable", path, 1);
                item.unresolved.push("invocation_context");
                vec![item]
            }
        };
        let mut source_rank = 0;
        for mut item in candidates {
            if item
                .declared_directory
                .as_deref()
                .is_some_and(|dir| !directory_in_scope(dir, scope))
                || !query.matches(&item)
            {
                continue;
            }
            if item
                .command
                .as_ref()
                .is_some_and(|command| command.len() > MAX_LITERAL_BYTES)
            {
                item.command = None;
                item.unresolved.push("command_literal_exceeds_limit");
            }
            item.source_rank = source_rank;
            source_rank += 1;
            self.candidates.push(item);
        }
    }

    pub fn finish(mut self) -> Self {
        self.candidates.sort_by_key(|item| item.source_rank);
        self.omitted_candidates = self.candidates.len().saturating_sub(MAX_CANDIDATES);
        self.candidates.truncate(MAX_CANDIDATES);
        self
    }
}

fn parent(path: &str) -> &str {
    Path::new(path)
        .parent()
        .and_then(Path::to_str)
        .filter(|directory| !directory.is_empty())
        .unwrap_or(".")
}

fn directory_in_scope(directory: &str, scope: &[String]) -> bool {
    scope.is_empty()
        || directory == "."
        || scope.iter().any(|item| {
            Path::new(item).starts_with(directory) || Path::new(directory).starts_with(item)
        })
}

fn declared_directory(root: &str, text: &str) -> Option<String> {
    if text.is_empty()
        || text.contains(['$', '{', '}', '~', '\\'])
        || text.chars().any(char::is_control)
    {
        return None;
    }
    let mut directory = Path::new(root).to_path_buf();
    for component in Path::new(text).components() {
        match component {
            Component::Normal(segment) => directory.push(segment),
            Component::CurDir => (),
            _ => return None,
        }
    }
    let path = directory.to_str()?.trim_start_matches("./");
    Some(if path.is_empty() { "." } else { path }.to_owned())
}

fn instructions(path: &str, text: &str) -> Vec<Candidate> {
    let source = SourceLines::new(text);
    let mut candidates = Vec::new();
    let mut heading = String::new();
    let mut in_heading = false;
    let mut paragraph = "";
    let mut block = None::<(usize, String)>;
    for (event, span) in Parser::new(text).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { .. }) => {
                heading.clear();
                in_heading = true;
            }
            Event::End(TagEnd::Heading(_)) => in_heading = false,
            Event::Start(Tag::Paragraph) => paragraph = text.get(span.clone()).unwrap_or(""),
            Event::End(TagEnd::Paragraph) => paragraph = "",
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info)))
                if matches!(
                    info.split_whitespace().next(),
                    Some("sh" | "bash" | "zsh" | "shell")
                ) =>
            {
                block = Some((span.start, String::new()));
            }
            Event::Text(value) if in_heading => heading.push_str(&value),
            Event::Text(value) if block.is_some() => {
                if let Some((_, command)) = &mut block {
                    command.push_str(&value);
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((start, command)) = block.take() {
                    push_instruction(
                        &mut candidates,
                        path,
                        source.line_at(start).unwrap_or(1),
                        &heading,
                        "",
                        command.trim(),
                    );
                }
            }
            Event::Code(value)
                if !in_heading && !paragraph.is_empty() && resembles_command(&value) =>
            {
                push_instruction(
                    &mut candidates,
                    path,
                    source.line_at(span.start).unwrap_or(1),
                    &heading,
                    paragraph,
                    value.trim(),
                );
            }
            _ => (),
        }
    }
    candidates
}

fn resembles_command(code: &str) -> bool {
    let code = code.trim().strip_prefix("$ ").unwrap_or(code.trim());
    let mut parts = code.split_ascii_whitespace();
    let Some(program) = parts.next() else {
        return false;
    };
    !code.contains(['\n', '\r'])
        && program
            .bytes()
            .all(|letter| letter.is_ascii_alphanumeric() || b"_./+-".contains(&letter))
        && (program.starts_with("./") || parts.next().is_some())
}

fn push_instruction(
    candidates: &mut Vec<Candidate>,
    path: &str,
    line: usize,
    heading: &str,
    paragraph: &str,
    command: &str,
) {
    if command.is_empty() {
        return;
    }
    let mut item = Candidate::new("instruction_example", path, line);
    item.name = (!heading.is_empty()).then(|| heading.chars().take(128).collect());
    item.context = (!paragraph.is_empty()).then(|| {
        paragraph
            .split_whitespace()
            .take(48)
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(512)
            .collect()
    });
    item.command = Some(command.to_owned());
    item.unresolved.push("invocation_context");
    candidates.push(item);
}

fn targets(kind: SourceKind, path: &str, text: &str) -> Vec<Candidate> {
    let mut candidates = Vec::new();
    let mut continuation = false;
    let mut definition_depth = 0_usize;
    for (index, line) in text.lines().enumerate() {
        let continued = continuation;
        continuation = line.trim_end().ends_with('\\');
        if continued || line.starts_with(char::is_whitespace) {
            continue;
        }
        if kind == SourceKind::Make {
            let directive = line.strip_prefix("override ").unwrap_or(line);
            if directive.starts_with("define ") {
                definition_depth += 1;
                continue;
            }
            if definition_depth > 0 {
                if directive.trim_end() == "endef" {
                    definition_depth -= 1;
                }
                continue;
            }
        }
        let Some((head, tail)) = line.split('#').next().and_then(|line| line.split_once(':'))
        else {
            continue;
        };
        if tail.trim_start_matches(':').trim_start().starts_with('=') {
            continue;
        }
        if kind == SourceKind::Make
            && tail
                .split(';')
                .next()
                .is_some_and(|tail| tail.contains('='))
        {
            continue;
        }
        let names: Vec<_> = head.split_whitespace().collect();
        if kind == SourceKind::Make && !names.iter().all(|name| target_name(name)) {
            continue;
        }
        for name in names.iter().take(if kind == SourceKind::Just {
            1
        } else {
            names.len()
        }) {
            if !target_name(name) {
                continue;
            }
            let mut item = Candidate::new(
                if kind == SourceKind::Make {
                    "make_target"
                } else {
                    "just_recipe"
                },
                path,
                index + 1,
            );
            item.name = Some((*name).to_owned());
            item.declared_directory = Some(parent(path).to_owned());
            item.unresolved.push("recipe_effects");
            if kind == SourceKind::Just && names.len() > 1 {
                item.unresolved.push("recipe_parameters");
            }
            candidates.push(item);
        }
    }
    candidates
}

fn target_name(name: &str) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|letter| letter.is_ascii_alphanumeric() || b"_./+-".contains(&letter))
}

/// The `package.json` members discovery reads. Any valid JSON parses; a
/// non-object manifest, `scripts` member, or script command reads as absent.
#[derive(Deserialize)]
#[serde(untagged)]
enum PackageManifest {
    Object(BTreeMap<String, Member>),
    Other(IgnoredAny),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Member {
    Map(BTreeMap<String, Member>),
    Text(String),
    Other(IgnoredAny),
}

impl PackageManifest {
    fn script(&self, name: &str) -> Option<&str> {
        let Self::Object(members) = self else {
            return None;
        };
        let Some(Member::Map(scripts)) = members.get("scripts") else {
            return None;
        };
        match scripts.get(name)? {
            Member::Text(command) => Some(command),
            _ => None,
        }
    }
}

fn scripts(path: &str, document: &Node, manifest: &PackageManifest) -> Vec<Candidate> {
    let Some(entries) = field(document, "scripts").and_then(Node::as_mapping) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|(name, _)| {
            let command = manifest.script(name.as_str())?;
            let mut item = Candidate::new("package_script", path, name.span().start()?.line());
            item.name = Some(name.as_str().to_owned());
            item.command = Some(command.to_owned());
            item.declared_directory = Some(parent(path).to_owned());
            item.unresolved.push("package_lifecycle_and_runtime");
            Some(item)
        })
        .collect()
}

fn tasks(path: &str, document: &Node) -> Vec<Candidate> {
    let Some(entries) = field(document, "tasks").and_then(Node::as_mapping) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|(name, task)| {
            let mut item = Candidate::new("task_target", path, name.span().start()?.line());
            item.name = Some(name.as_str().to_owned());
            item.context = scalar(task, "desc").map(str::to_owned);
            item.declared_directory =
                declared_directory(parent(path), scalar(task, "dir").unwrap_or("."));
            item.unresolved.push("task_dependencies_and_templates");
            Some(item)
        })
        .collect()
}

fn scalar<'a>(node: &'a Node, key: &str) -> Option<&'a str> {
    field(node, key)?.as_scalar().map(|scalar| scalar.as_str())
}

fn field<'a>(node: &'a Node, key: &str) -> Option<&'a Node> {
    node.as_mapping()?.get_node(key)
}

fn defaults<'a>(node: &'a Node, key: &str) -> Option<&'a str> {
    scalar(field(field(node, "defaults")?, "run")?, key)
}

fn workflow(path: &str, document: &Node) -> Vec<Candidate> {
    let Some(jobs) = field(document, "jobs").and_then(Node::as_mapping) else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for (job_id, job) in jobs.iter() {
        if let Some(reference) =
            workflow_reference(path, job, "ci_workflow_reference", job_id.as_str())
        {
            candidates.push(reference);
        }
        let Some(steps) = field(job, "steps").and_then(Node::as_sequence) else {
            continue;
        };
        for step in steps.iter() {
            if let Some(reference) =
                workflow_reference(path, step, "ci_action_reference", job_id.as_str())
            {
                candidates.push(reference);
            }
            let Some(run) = field(step, "run").and_then(Node::as_scalar) else {
                continue;
            };
            let Some(mark) = run.span().start() else {
                continue;
            };
            let mut item = Candidate::new("ci_run_step", path, mark.line());
            item.name = scalar(step, "name").map(str::to_owned);
            item.context = Some(job_id.as_str().to_owned());
            item.command = Some(run.as_str().to_owned());
            let directory = scalar(step, "working-directory")
                .or_else(|| defaults(job, "working-directory"))
                .or_else(|| defaults(document, "working-directory"))
                .unwrap_or(".");
            item.declared_directory = declared_directory(".", directory);
            item.unresolved.push("ci_workflow_context");
            if field(step, "if").is_some() || field(job, "if").is_some() {
                item.unresolved.push("ci_condition");
            }
            if field(job, "strategy")
                .and_then(|strategy| field(strategy, "matrix"))
                .is_some()
            {
                item.unresolved.push("ci_matrix");
            }
            if item.declared_directory.is_none() {
                item.unresolved.push("working_directory");
            }
            candidates.push(item);
        }
    }
    candidates
}

fn workflow_reference(path: &str, node: &Node, kind: &'static str, job: &str) -> Option<Candidate> {
    let reference = field(node, "uses")?.as_scalar()?;
    let mut item = Candidate::new(kind, path, reference.span().start()?.line());
    item.name = scalar(node, "name").map(str::to_owned);
    item.context = Some(job.to_owned());
    item.reference = Some(reference.as_str().to_owned());
    item.unresolved.push("referenced_ci_definition");
    Some(item)
}

/// Line numbers of byte offsets in one text.
struct SourceLines<'a> {
    text: &'a str,
    newlines: Vec<usize>,
}

impl<'a> SourceLines<'a> {
    fn new(text: &'a str) -> Self {
        let newlines = text
            .bytes()
            .enumerate()
            .filter_map(|(index, byte)| (byte == b'\n').then_some(index))
            .collect();
        Self { text, newlines }
    }

    /// The 1-based line holding `offset`, if it is a character boundary.
    fn line_at(&self, offset: usize) -> Option<usize> {
        self.text
            .is_char_boundary(offset)
            .then(|| self.newlines.partition_point(|index| *index < offset) + 1)
    }
}
