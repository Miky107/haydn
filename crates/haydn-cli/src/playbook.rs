//! `haydn playbook`: read the playbook sources, compose and check them, and
//! record the ones a run applies (ADR 0084). The rules are in
//! `haydn_core::playbook`; this reads files and prints what they decide.
//!
//! Three sources, in application order: the operator's playbooks and the
//! project's, both in Haydn's home, then the repository's
//! `.agents/playbooks/`, read from the pinned policy tree. Nothing here
//! creates, edits or suggests writing a file of the repository.

use haydn_adapters_system::pathfs;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use haydn_adapters_git as git;
use haydn_core::Result;
use haydn_core::kinds::WorkKind;
use haydn_core::playbook::{
    self, CheckReport, Document, FILE_LIMIT, FILES_LIMIT, How, Layer, ListReport, ProposeReport,
    Record, ShowReport, Verb,
};
use haydn_core::repository::{self, RepositoryView};

/// Every playbook visible to a repository, and what read them.
pub struct Sources {
    pub documents: Vec<Document>,
    pub diagnostics: Vec<String>,
    pub policy_tree: String,
    /// `change_digest` values the policy adopted.
    pub adopted: Vec<String>,
    homes: git::PlaybookHomes,
}

/// The `*.md` files directly under `directory`, as documents of `layer`.
/// A directory that does not exist has none; it is never created.
fn home_documents(
    directory: &Path,
    layer: Layer,
    label: &str,
    diagnostics: &mut Vec<String>,
) -> Vec<Document> {
    let Ok(listing) = pathfs::read_dir(directory) else {
        return Vec::new();
    };
    let mut names: Vec<PathBuf> = listing
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    names.sort();
    let mut documents = Vec::new();
    for path in names {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let shown = path.display().to_string();
        let regular = pathfs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file());
        if !regular {
            diagnostics.push(format!("{shown}: not a regular file, not read"));
            continue;
        }
        if documents.len() == FILES_LIMIT {
            diagnostics.push(format!(
                "{}: more than {FILES_LIMIT} playbooks, the rest are not read",
                directory.display()
            ));
            break;
        }
        match pathfs::read(&path) {
            Ok(bytes) if bytes.len() > FILE_LIMIT => {
                diagnostics.push(format!("{shown}: larger than {FILE_LIMIT} bytes, not read"));
            }
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => documents.push(Document {
                    layer,
                    file: format!("{label}/{name}"),
                    path: shown,
                    text,
                }),
                Err(_) => diagnostics.push(format!("{shown}: not UTF-8 text, not read")),
            },
            Err(error) => diagnostics.push(format!("{shown}: {error}")),
        }
    }
    documents
}

/// Read the sources for the repository at `repo`, its repository playbooks
/// from the tree `policy_ref` names.
pub fn read(repo: &Path, policy_ref: &str) -> Result<Sources> {
    let view = git::Repository::open(repo)?;
    let tree = view.tree(policy_ref)?;
    let homes = view.playbook_homes()?;
    let mut diagnostics = Vec::new();
    let mut documents = home_documents(
        &homes.operator,
        Layer::Operator,
        "operator",
        &mut diagnostics,
    );
    documents.extend(home_documents(
        &homes.project,
        Layer::Project,
        "project",
        &mut diagnostics,
    ));
    let prefix = format!("{}/", playbook::REPOSITORY_DIRECTORY);
    let mut found = 0;
    for entry in view.entries(&tree)? {
        let Some(name) = entry.path.strip_prefix(&prefix) else {
            continue;
        };
        if !entry.is_regular() || name.contains('/') || !name.ends_with(".md") {
            continue;
        }
        found += 1;
        if found > FILES_LIMIT {
            diagnostics.push(format!(
                "{prefix}: more than {FILES_LIMIT} playbooks, the rest are not read"
            ));
            break;
        }
        match view
            .blob(&entry.object, FILE_LIMIT)
            .map_err(|error| error.to_string())
            .and_then(|bytes| String::from_utf8(bytes).map_err(|_| "not UTF-8 text".to_owned()))
        {
            Ok(text) => documents.push(Document {
                layer: Layer::Repository,
                file: entry.path.clone(),
                path: entry.path.clone(),
                text,
            }),
            Err(error) => diagnostics.push(format!("{}: {error}, not read", entry.path)),
        }
    }
    let adopted = match repository::policy_on_tree(&view, &tree, &[], &[]) {
        Ok(policy) => {
            diagnostics.extend(
                policy
                    .diagnostics
                    .into_iter()
                    .filter(|line| line.contains("playbooks")),
            );
            policy.playbooks.adopted
        }
        Err(error) => {
            diagnostics.push(format!("policy: {error}"));
            Vec::new()
        }
    };
    Ok(Sources {
        documents,
        diagnostics,
        policy_tree: tree,
        adopted,
        homes,
    })
}

/// The bundled playbooks that the playbooks visible to the repository around
/// `directory` extend, in the bundle's order. None when it has no commit.
pub fn changed(directory: &Path) -> Vec<String> {
    let Ok(sources) = read(directory, "HEAD") else {
        return Vec::new();
    };
    let extended: Vec<String> = playbook::list(&sources.documents, None)
        .into_iter()
        .flat_map(|listed| listed.extends)
        .collect();
    playbook::stems()
        .into_iter()
        .filter(|stem| extended.iter().any(|name| name == stem))
        .map(str::to_owned)
        .collect()
}

pub fn list(sources: &Sources, kind: Option<WorkKind>) -> ListReport {
    ListReport {
        schema_version: 1,
        policy_tree: sources.policy_tree.clone(),
        stems: playbook::stems().into_iter().map(str::to_owned).collect(),
        playbooks: playbook::list(&sources.documents, kind),
        diagnostics: sources.diagnostics.clone(),
    }
}

pub fn show(sources: &Sources, stem: &str, kind: Option<WorkKind>) -> Result<ShowReport> {
    let composition = playbook::compose(stem, kind, &sources.documents, &sources.adopted)
        .ok_or_else(|| {
            format!(
                "this version bundles no playbook `{stem}`; the stems are {}",
                playbook::stems().join(", ")
            )
        })?;
    Ok(ShowReport {
        schema_version: 1,
        policy_tree: sources.policy_tree.clone(),
        text: composition.text(),
        composition,
        diagnostics: sources.diagnostics.clone(),
    })
}

pub fn check(sources: &Sources, kind: Option<WorkKind>) -> CheckReport {
    CheckReport {
        schema_version: 1,
        policy_tree: sources.policy_tree.clone(),
        check: playbook::check(&sources.documents, kind, &sources.adopted),
        diagnostics: sources.diagnostics.clone(),
    }
}

/// The playbook a name means: its listed `file`, its path, or a name that
/// only one playbook has.
pub fn find<'a>(sources: &'a Sources, name: &str) -> Result<&'a Document> {
    let canonical = pathfs::canonicalize(name).ok();
    let exact: Vec<&Document> = sources
        .documents
        .iter()
        .filter(|document| {
            document.file == name
                || document.path == name
                || canonical.as_ref().is_some_and(|path| {
                    pathfs::canonicalize(&document.path).is_ok_and(|other| other == *path)
                })
        })
        .collect();
    let named: Vec<&Document> = sources
        .documents
        .iter()
        .filter(|document| {
            Path::new(&document.file)
                .file_stem()
                .is_some_and(|stem| stem == name)
                || Path::new(&document.file)
                    .file_name()
                    .is_some_and(|file| file == name)
        })
        .collect();
    match (exact.as_slice(), named.as_slice()) {
        ([one], _) | ([], [one]) => Ok(one),
        ([], []) => {
            Err(format!("no playbook {name}; `haydn playbook list` shows each one's file").into())
        }
        _ => Err(format!(
            "{name} names several playbooks; use the `file` that `haydn playbook list` shows"
        )
        .into()),
    }
}

/// The records the declared kind selects deterministically.
pub fn selected(sources: &Sources, kind: WorkKind) -> Vec<Record> {
    playbook::selected(&sources.documents, kind)
        .into_iter()
        .map(|document| Record::of(document, How::Selected))
        .collect()
}

/// Add one change to a project playbook in Haydn's home, validated against
/// the bundled steps. A change that would replace a step a gate rests on is
/// refused here, as it would be refused when applied.
pub fn propose(
    sources: &Sources,
    stem: &str,
    verb: Verb,
    anchor: &str,
    text: &str,
    file: Option<&str>,
    when: Option<&str>,
) -> Result<ProposeReport> {
    let item = playbook::render_change(verb, anchor, text);
    let name = match file {
        Some(name) => name.to_owned(),
        None => format!("{stem}.md"),
    };
    if name.contains(['/', '\\']) || !name.ends_with(".md") || name.starts_with('.') {
        return Err("--file names a Markdown file, with no directory".into());
    }
    let path = sources.homes.project.join(&name);
    let existing = pathfs::read_to_string(&path).ok();
    let created = existing.is_none();
    let mut document = match existing {
        Some(text) => text,
        None => {
            let when = when
                .map(str::trim)
                .filter(|when| !when.is_empty() && !when.contains(['\n', '#']))
                .ok_or("a new project playbook needs `--when \"the requests it serves\"`")?;
            format!("---\nextends: {stem}\nwhen: {when}\n---\n\n# Project changes to {stem}\n\n")
        }
    };
    let parsed = playbook::parse(&document);
    if !parsed.extends.iter().any(|name| name == stem) {
        return Err(format!("{name} does not extend {stem}").into());
    }
    if !document.ends_with('\n') {
        document.push('\n');
    }
    document.push_str(&item);
    document.push('\n');
    // The change must anchor, by itself and as the file reads with it.
    let trial = Document {
        layer: Layer::Project,
        file: format!("project/{name}"),
        path: path.display().to_string(),
        text: document.clone(),
    };
    let composition = playbook::compose(stem, None, std::slice::from_ref(&trial), &sources.adopted)
        .ok_or_else(|| format!("this version bundles no playbook `{stem}`"))?;
    let added = composition
        .changes
        .last()
        .ok_or("the change was not read as a change")?;
    if added.line != document.lines().count() || added.verb != verb {
        return Err(format!("\"{anchor}\" is not in a step of {stem}").into());
    }
    let change_digest = added.change_digest.clone();
    if let Some(problem) = &added.problem {
        return Err(format!("the change does not apply: {}", problem.detail).into());
    }
    if let Some(directory) = path.parent() {
        pathfs::create_dir_all(directory)?;
    }
    let mut file = pathfs::open_with(
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true),
        &path,
    )?;
    file.write_all(document.as_bytes())?;
    Ok(ProposeReport {
        schema_version: 1,
        path: path.display().to_string(),
        created,
        change: item,
        change_digest,
    })
}
