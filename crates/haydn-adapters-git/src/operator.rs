//! The operator's memory on disk: a Git repository of plain TOML beside the
//! projects' homes, which the operator can sync between devices with Git.
//! Haydn commits there and never pushes (ADR 0071).

use haydn_adapters_system::pathfs;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use haydn_adapters_system::config;
use haydn_core::{
    Result,
    home::{self, KeySource, Project as Local},
    notes,
    operator::{self, Candidate, Facts, Memory, Project, Report, Texts},
};

use super::home::{commit_paths, init_repository};
use super::{Repository, git, git_unless};

/// `$XDG_DATA_HOME/haydn/operator`.
pub fn directory() -> Result<PathBuf> {
    Ok(config::data_dir()?.join("operator"))
}

fn read(directory: &Path, name: &str) -> Result<Option<String>> {
    match pathfs::read_to_string(directory.join(name)) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The operator's memory; empty when there is none yet.
pub fn load() -> Result<Memory> {
    let directory = directory()?;
    Memory::parse(&Texts {
        lessons: read(&directory, operator::LESSONS)?,
        instruments: read(&directory, operator::INSTRUMENTS)?,
        counters: read(&directory, operator::COUNTERS)?,
        rejections: read(&directory, operator::REJECTIONS)?,
    })
}

/// Write the memory's files and commit what changed. Nothing is written
/// when nothing differs, and nothing is pushed.
pub fn store(memory: &Memory) -> Result<Option<String>> {
    let directory = directory()?;
    let texts = memory.render()?;
    let files = [
        (operator::LESSONS, texts.lessons),
        (operator::INSTRUMENTS, texts.instruments),
        (operator::COUNTERS, texts.counters),
        (operator::REJECTIONS, texts.rejections),
    ];
    let changed: Vec<_> = files
        .iter()
        .filter(|(name, text)| read(&directory, name).ok().flatten() != *text)
        .collect();
    if changed.is_empty() {
        return Ok(None);
    }
    if !directory.join(".git").exists() {
        init_repository(&directory)?;
    }
    let mut names = Vec::new();
    for (name, text) in changed {
        match text {
            Some(text) => pathfs::write(directory.join(name), text)?,
            None => {
                let _ = pathfs::remove_file(directory.join(name));
            }
        }
        names.push((*name).to_owned());
    }
    commit_paths(&directory, &names, "chore: update the operator's memory")
}

/// Every project this device has a home for.
fn observe() -> Result<Vec<Project>> {
    let repos = config::data_dir()?.join("repos");
    let Ok(listing) = pathfs::read_dir(&repos) else {
        return Ok(Vec::new());
    };
    let mut projects = Vec::new();
    for entry in listing.flatten() {
        let directory = entry.path();
        let Some(dirname) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(Some(local)) = read(&directory, home::PROJECT_FILE) else {
            continue;
        };
        let Ok(local) = toml::from_str::<Local>(&local) else {
            continue;
        };
        let Some(key) = dirname
            .strip_prefix(&format!("{}-", local.name))
            .map(str::to_owned)
        else {
            continue;
        };
        let held = read(&directory, home::NOTES_FILE)?
            .map(|text| notes::lessons(&text))
            .transpose()
            .unwrap_or_default()
            .unwrap_or_default();
        let served = outcomes(Path::new(&local.root));
        let mut outcomes = BTreeMap::new();
        for lesson in &held {
            // A lesson with no source note here, or no verdict on it, is
            // neutral: it has no entry.
            if let Some(reinforced) = served.get(&lesson.id) {
                let slot = outcomes
                    .entry(operator::lesson_id(&lesson.text))
                    .or_insert(true);
                *slot &= *reinforced;
            }
        }
        let lessons = held
            .into_iter()
            .map(|lesson| Candidate {
                text: lesson.text,
                applies_when: lesson.applies_when,
            })
            .collect();
        let instruments = read(&directory, operator::PROJECT_INSTRUMENTS)?
            .and_then(|text| operator::parse_held(&text).ok())
            .unwrap_or_default();
        projects.push(Project {
            key,
            countable: local.key_source == KeySource::RootCommit,
            facts: facts(Path::new(&local.root), &local.name),
            lessons,
            instruments,
            outcomes,
        });
    }
    projects.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(projects)
}

/// What the project's own history says of the notes it served: reinforced
/// and never contradicted, or contradicted. A project that cannot be read, or
/// served nothing that history judged, says nothing.
fn outcomes(root: &Path) -> BTreeMap<String, bool> {
    let Ok(repository) = Repository::open(root) else {
        return BTreeMap::new();
    };
    // Nothing was served, so there is nothing to judge.
    if !super::memory::directory(&repository).is_ok_and(|state| state.join("served.jsonl").exists())
    {
        return BTreeMap::new();
    }
    let Ok(clock) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
        return BTreeMap::new();
    };
    let now_ms = u64::try_from(clock.as_millis()).unwrap_or(0);
    let Ok(report) = super::memory::outcomes(&repository, now_ms) else {
        return BTreeMap::new();
    };
    report
        .notes
        .iter()
        .filter(|row| row.reinforced > 0 || row.contradicted > 0)
        .map(|row| {
            (
                row.note.clone(),
                row.reinforced > 0 && row.contradicted == 0,
            )
        })
        .collect()
}

/// What the repository at `root` contains, or `None` when it cannot be read
/// here now or is no longer the project it was.
fn facts(root: &Path, name: &str) -> Option<Facts> {
    let repository = Repository::open(root).ok()?;
    let common = repository.common_dir().ok()?;
    if home::project_name(&common) != name {
        return None;
    }
    let listed = git(
        &repository.root,
        &["ls-files", "-z", "--cached"],
        16 * 1024 * 1024,
    )
    .ok()?;
    let tracked: BTreeSet<String> = listed
        .split(|byte| *byte == 0)
        .filter_map(|path| std::str::from_utf8(path).ok())
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect();
    let remotes = git_unless(
        &repository.root,
        &["config", "--get-regexp", r"^remote\..*\.url$"],
        64 * 1024,
        Some(1),
    )
    .ok()?
    .map(|output| {
        String::from_utf8_lossy(&output)
            .lines()
            .filter_map(|line| line.split_once(' ').map(|(_, url)| url.to_owned()))
            .collect()
    })
    .unwrap_or_default();
    Some(Facts {
        name: name.to_owned(),
        tracked,
        remotes,
    })
}

/// The method lessons, normalized, that the countable projects other than
/// `own` hold in their notes: what makes a lesson a recurrence.
pub fn lessons_elsewhere(own: &str) -> Result<BTreeSet<String>> {
    Ok(observe()?
        .into_iter()
        .filter(|project| project.countable && project.key != own)
        .flat_map(|project| project.lessons)
        .map(|lesson| operator::normalize(&lesson.text))
        .collect())
}

/// One promotion pass over every project's home on this device. Counters,
/// promoted items and refusals are written to the operator's repository.
pub fn sync() -> Result<(Report, Memory)> {
    let mut memory = load()?;
    // The budget is the operator's own setting, never a repository's.
    let budget = config::load_default()
        .map(|config| config.memory.operator_budget_chars)
        .unwrap_or_else(|_| haydn_core::memory::Policy::default().operator_budget_chars);
    let report = operator::sync(&mut memory, &observe()?, budget);
    store(&memory)?;
    Ok((report, memory))
}

/// The lines a session start adds for the project at `root`.
pub fn session_lines(root: &Path) -> Result<Vec<String>> {
    let memory = load()?;
    if memory.lessons.is_empty() {
        return Ok(Vec::new());
    }
    let repository = Repository::open(root)?;
    let listed = git(
        &repository.root,
        &["ls-files", "-z", "--cached"],
        16 * 1024 * 1024,
    )?;
    let tracked: Vec<String> = listed
        .split(|byte| *byte == 0)
        .filter_map(|path| std::str::from_utf8(path).ok())
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect();
    Ok(operator::session_lines(&memory, &tracked))
}
