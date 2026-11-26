//! Package dependency changes between two exact Git trees (ADR 0036).
//!
//! Compares the selections recorded by lockfiles at the resolution level.
//! Manifests are classified, never resolved; installation, artifact
//! presence, runtime use, and advisories stay reported coverage gaps.

mod lockfiles;
mod node_locks;
mod pins;
mod version;

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Serialize;

use crate::{Result, repository::RepositoryView};
use lockfiles::Resolution;

const LOCKFILE_LIMIT: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Ecosystem {
    Cargo,
    Npm,
    Go,
    Pypi,
    Rubygems,
    Packagist,
    Julia,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileRole {
    /// Declared constraints.
    Manifest,
    /// Resolved package selections.
    Lockfile,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Pairing {
    /// A related manifest or lockfile changed too.
    Paired,
    LockfileWithoutManifest,
    ManifestWithoutLockfile,
    /// No lockfile of the ecosystem governs this manifest on either tree.
    NoLockfile,
}

/// A changed manifest or lockfile.
#[derive(Debug, Serialize, JsonSchema)]
pub struct DependencyFile {
    pub path: String,
    pub ecosystem: Ecosystem,
    pub role: FileRole,
    /// Git name-status letter.
    pub status: String,
    pub pairing: Pairing,
    /// Changed files of the other role this one pairs with.
    pub related: Vec<String>,
    /// Lockfile format this build compares; absent when unsupported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Production,
    Development,
    Optional,
    DevelopmentOptional,
    Peer,
    Direct,
    Indirect,
}

/// A selected component's identity as one lockfile records it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Package {
    pub version: String,
    /// Registry, repository, override or path the selection comes from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Content hash or checksum recorded for the selection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integrity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    /// The lockfile declares an install script. Declaration, not execution.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub install_script: bool,
    /// Install location, for formats that nest packages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

impl Package {
    fn new(version: String, source: Option<String>, integrity: Option<String>) -> Self {
        Self {
            version,
            source,
            integrity,
            role: None,
            install_script: false,
            location: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Removed,
    Upgraded,
    Downgraded,
    /// The versions differ without a defined order.
    VersionChanged,
    /// Same version from a different source.
    SourceChanged,
    /// Same version and source with different recorded content.
    IntegrityChanged,
    RoleChanged,
    InstallScriptChanged,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageChange {
    /// The lockfile whose selections differ.
    pub file: String,
    pub ecosystem: Ecosystem,
    pub name: String,
    pub kind: ChangeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<Package>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Package>,
    /// Package names from a workspace root to this package on the side
    /// that selects it; absent when the lockfile records no path to it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GapKind {
    UnsupportedFormat,
    Unreadable,
    DependencyPathsUnavailable,
    InstallScriptNotObserved,
    InstalledInventoryNotObserved,
    RuntimeUseNotObserved,
    AdvisoriesNotEvaluated,
    UnpinnedRequirements,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
pub struct CoverageGap {
    pub kind: GapKind,
    /// The file or package the gap applies to; absent for the whole report.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub detail: String,
}

/// What `packages` reports.
#[derive(Debug, Serialize, JsonSchema)]
pub struct PackageReport {
    pub schema_version: u32,
    pub repository: PathBuf,
    pub base: String,
    pub candidate: String,
    pub method: &'static str,
    pub files: Vec<DependencyFile>,
    pub changes: Vec<PackageChange>,
    pub coverage: Vec<CoverageGap>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Cargo,
    Npm,
    GoSum,
    Uv,
    Poetry,
    Yarn,
    Pnpm,
    Requirements,
    JuliaManifest,
}

/// Classify a repository path by its file name.
fn classify(path: &str) -> Option<(Ecosystem, FileRole, Option<Format>)> {
    use {Ecosystem::*, FileRole::*};
    let name = path.rsplit('/').next().unwrap_or(path);
    if name.starts_with("requirements") && name.ends_with(".txt") {
        return Some((Pypi, Lockfile, Some(Format::Requirements)));
    }
    if name.starts_with("Manifest-v") && name.ends_with(".toml") {
        return Some((Julia, Lockfile, Some(Format::JuliaManifest)));
    }
    Some(match name {
        "Cargo.toml" => (Cargo, Manifest, None),
        "Cargo.lock" => (Cargo, Lockfile, Some(Format::Cargo)),
        "package.json" => (Npm, Manifest, None),
        "package-lock.json" | "npm-shrinkwrap.json" => (Npm, Lockfile, Some(Format::Npm)),
        "yarn.lock" => (Npm, Lockfile, Some(Format::Yarn)),
        "pnpm-lock.yaml" => (Npm, Lockfile, Some(Format::Pnpm)),
        "bun.lock" => (Npm, Lockfile, None),
        "go.mod" => (Go, Manifest, None),
        "go.sum" => (Go, Lockfile, Some(Format::GoSum)),
        "pyproject.toml" | "Pipfile" => (Pypi, Manifest, None),
        "uv.lock" => (Pypi, Lockfile, Some(Format::Uv)),
        "poetry.lock" => (Pypi, Lockfile, Some(Format::Poetry)),
        "Pipfile.lock" | "pdm.lock" => (Pypi, Lockfile, None),
        "Gemfile" => (Rubygems, Manifest, None),
        "Gemfile.lock" => (Rubygems, Lockfile, None),
        "composer.json" => (Packagist, Manifest, None),
        "composer.lock" => (Packagist, Lockfile, None),
        "Project.toml" | "JuliaProject.toml" => (Julia, Manifest, None),
        "Manifest.toml" | "JuliaManifest.toml" => (Julia, Lockfile, Some(Format::JuliaManifest)),
        _ => return None,
    })
}

fn format_name(format: Format) -> &'static str {
    match format {
        Format::Cargo => "cargo-lock",
        Format::Npm => "npm-package-lock-v2-v3",
        Format::GoSum => "go-mod-and-sum",
        Format::Uv => "uv-lock",
        Format::Poetry => "poetry-lock",
        Format::Yarn => "yarn-lock-v1-berry",
        Format::Pnpm => "pnpm-lock-v6-v9",
        Format::Requirements => "requirements-pins",
        Format::JuliaManifest => "julia-manifest-v2",
    }
}

fn directory(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(directory, _)| directory)
}

/// Whether a lockfile in `lock_dir` governs a manifest in `manifest_dir`.
/// Go modules nest, so only a `go.sum` beside the `go.mod` governs it.
fn governs(ecosystem: Ecosystem, lock_dir: &str, manifest_dir: &str) -> bool {
    lock_dir == manifest_dir
        || ecosystem != Ecosystem::Go
            && (lock_dir.is_empty() || manifest_dir.starts_with(&format!("{lock_dir}/")))
}

struct Side<'a> {
    repository: &'a dyn RepositoryView,
    files: BTreeMap<String, String>,
}

impl Side<'_> {
    /// The file's text, `None` when absent; an error when unreadable.
    fn read(&self, path: &str) -> std::result::Result<Option<String>, String> {
        let Some(object) = self.files.get(path) else {
            return Ok(None);
        };
        let bytes = self
            .repository
            .blob(object, LOCKFILE_LIMIT)
            .map_err(|error| error.to_string())?;
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| "not UTF-8 text".to_owned())
    }
}

pub fn compare(
    repository: &dyn RepositoryView,
    base: &str,
    candidate: &str,
) -> Result<PackageReport> {
    let base = repository.tree(base)?;
    let candidate = repository.tree(candidate)?;
    let side = |tree: &str| -> Result<Side<'_>> {
        Ok(Side {
            repository,
            files: repository
                .entries(tree)?
                .into_iter()
                .filter(|entry| entry.is_regular() && classify(&entry.path).is_some())
                .map(|entry| (entry.path, entry.object))
                .collect(),
        })
    };
    let (before, after) = (side(&base)?, side(&candidate)?);
    let changed: Vec<_> = repository
        .changes(&base, &candidate)?
        .into_iter()
        .filter_map(|change| classify(&change.path).map(|class| (change, class)))
        .collect();

    let mut files = Vec::new();
    for (change, (ecosystem, role, format)) in &changed {
        let dir = directory(&change.path);
        let related: Vec<String> = changed
            .iter()
            .filter(|(other, (other_ecosystem, other_role, _))| {
                let other_dir = directory(&other.path);
                *other_ecosystem == *ecosystem
                    && *other_role != *role
                    && match role {
                        FileRole::Lockfile => governs(*ecosystem, dir, other_dir),
                        FileRole::Manifest => governs(*ecosystem, other_dir, dir),
                    }
            })
            .map(|(other, _)| other.path.clone())
            .collect();
        let governed = || {
            before.files.keys().chain(after.files.keys()).any(|path| {
                matches!(classify(path), Some((e, FileRole::Lockfile, _)) if e == *ecosystem)
                    && governs(*ecosystem, directory(path), dir)
            })
        };
        let pairing = match role {
            _ if !related.is_empty() => Pairing::Paired,
            FileRole::Lockfile => Pairing::LockfileWithoutManifest,
            FileRole::Manifest if governed() => Pairing::ManifestWithoutLockfile,
            FileRole::Manifest => Pairing::NoLockfile,
        };
        files.push(DependencyFile {
            path: change.path.clone(),
            ecosystem: *ecosystem,
            role: *role,
            status: change.status.clone(),
            pairing,
            related,
            format: format.map(format_name),
        });
    }

    let mut changes = Vec::new();
    let mut coverage = BTreeSet::new();
    let mut compared = BTreeSet::new();
    for file in &files {
        let format = match classify(&file.path) {
            Some((_, FileRole::Lockfile, format)) => format,
            // A go.mod change alters Go selections even when go.sum stays.
            Some((Ecosystem::Go, FileRole::Manifest, _)) => Some(Format::GoSum),
            _ => continue,
        };
        let Some(format) = format else {
            coverage.insert(CoverageGap {
                kind: GapKind::UnsupportedFormat,
                scope: Some(file.path.clone()),
                detail: "this build does not parse the lockfile format".into(),
            });
            continue;
        };
        let lockfile = match format {
            Format::GoSum => format!("{}go.mod", prefix(directory(&file.path))),
            _ => file.path.clone(),
        };
        if !compared.insert(lockfile.clone()) {
            continue;
        }
        let sides = [&before, &after].map(|side| resolve(side, format, &lockfile));
        let [Ok(old), Ok(new)] = sides else {
            for error in sides.into_iter().filter_map(std::result::Result::err) {
                coverage.insert(CoverageGap {
                    kind: GapKind::Unreadable,
                    scope: Some(lockfile.clone()),
                    detail: error,
                });
            }
            continue;
        };
        if !new.graph && !(old.entries.is_empty() && new.entries.is_empty()) {
            coverage.insert(CoverageGap {
                kind: GapKind::DependencyPathsUnavailable,
                scope: Some(lockfile.clone()),
                detail: "the format records no dependency graph; only direct \
                         requirements have a path"
                    .into(),
            });
        }
        if !new.unpinned.is_empty() {
            coverage.insert(CoverageGap {
                kind: GapKind::UnpinnedRequirements,
                scope: Some(lockfile.clone()),
                detail: format!(
                    "requirements without one == version are not compared: {}",
                    new.unpinned.join(", ")
                ),
            });
        }
        diff(&lockfile, file.ecosystem, old, new, &mut changes);
    }

    for change in &changes {
        if let Some(after) = change.after.as_ref().filter(|after| after.install_script) {
            coverage.insert(CoverageGap {
                kind: GapKind::InstallScriptNotObserved,
                scope: Some(format!("{}@{}", change.name, after.version)),
                detail: "the lockfile declares an install script; whether an install \
                         profile runs it was not observed, and this inspection ran none"
                    .into(),
            });
        }
    }
    if !changes.is_empty() {
        for (kind, detail) in [
            (
                GapKind::InstalledInventoryNotObserved,
                "no installed or release artifact inventory was observed; \
                 selections are resolution evidence only",
            ),
            (
                GapKind::RuntimeUseNotObserved,
                "no runtime loading or reachability evidence was observed",
            ),
            (
                GapKind::AdvisoriesNotEvaluated,
                "no advisory source was consulted; no package data left this machine",
            ),
        ] {
            coverage.insert(CoverageGap {
                kind,
                scope: None,
                detail: detail.into(),
            });
        }
    }
    changes.sort_by(|a, b| {
        (&a.file, &a.name, a.kind, location(a)).cmp(&(&b.file, &b.name, b.kind, location(b)))
    });
    Ok(PackageReport {
        schema_version: 1,
        repository: repository.root().to_path_buf(),
        base,
        candidate,
        method: "lockfile-selection-diff-v1",
        files,
        changes,
        coverage: coverage.into_iter().collect(),
    })
}

fn prefix(directory: &str) -> String {
    if directory.is_empty() {
        String::new()
    } else {
        format!("{directory}/")
    }
}

fn location(change: &PackageChange) -> Option<&str> {
    change
        .after
        .as_ref()
        .or(change.before.as_ref())
        .and_then(|package| package.location.as_deref())
}

fn resolve(side: &Side, format: Format, path: &str) -> std::result::Result<Resolution, String> {
    let Some(text) = side.read(path)? else {
        return Ok(Resolution::default());
    };
    let parsed = match format {
        Format::Cargo => lockfiles::cargo(&text),
        Format::Npm => lockfiles::npm(&text),
        Format::Uv => lockfiles::uv(&text),
        Format::Poetry => lockfiles::poetry(&text),
        Format::Requirements => pins::requirements(&text),
        Format::JuliaManifest => {
            let dir = prefix(directory(path));
            let project = match side.read(&format!("{dir}JuliaProject.toml"))? {
                Some(project) => Some(project),
                None => side.read(&format!("{dir}Project.toml"))?,
            };
            pins::julia(&text, project.as_deref())
        }
        Format::Yarn | Format::Pnpm => {
            let manifest = side.read(&format!("{}package.json", prefix(directory(path))))?;
            match format {
                Format::Yarn => node_locks::yarn(&text, manifest.as_deref()),
                _ => node_locks::pnpm(&text, manifest.as_deref()),
            }
        }
        Format::GoSum => {
            let sums = side.read(&format!("{}go.sum", prefix(directory(path))))?;
            lockfiles::go(&text, sums.as_deref())
        }
    };
    parsed.map_err(|error| error.to_string())
}

/// Match selections by key and report what differs.
fn diff(
    file: &str,
    ecosystem: Ecosystem,
    old: Resolution,
    new: Resolution,
    changes: &mut Vec<PackageChange>,
) {
    let (old_groups, new_groups) = (group(&old), group(&new));
    let (old_paths, new_paths) = (Paths::new(&old), Paths::new(&new));
    let keys: BTreeSet<&str> = old_groups
        .keys()
        .chain(new_groups.keys())
        .copied()
        .collect();
    for key in keys {
        let mut before: Vec<_> = old_groups.get(key).cloned().unwrap_or_default();
        let mut after: Vec<_> = new_groups.get(key).cloned().unwrap_or_default();
        before.retain(|entry| {
            let same = after
                .iter()
                .position(|other| other.package == entry.package);
            same.map(|index| after.remove(index)).is_none()
        });
        let mut pairs = Vec::new();
        before.retain(|entry| {
            let same = after
                .iter()
                .position(|other| other.package.version == entry.package.version);
            same.map(|index| pairs.push((*entry, after.remove(index))))
                .is_none()
        });
        if let ([old], [new]) = (&before[..], &after[..]) {
            pairs.push((*old, *new));
            before.clear();
            after.clear();
        }
        for (old, new) in pairs {
            let (a, b) = (&old.package, &new.package);
            let kind = match version::compare(&a.version, &b.version) {
                _ if a.version == b.version && a.source != b.source => ChangeKind::SourceChanged,
                _ if a.version == b.version && a.integrity != b.integrity => {
                    ChangeKind::IntegrityChanged
                }
                _ if a.version == b.version && a.role != b.role => ChangeKind::RoleChanged,
                _ if a.version == b.version => ChangeKind::InstallScriptChanged,
                Some(Ordering::Less) => ChangeKind::Upgraded,
                Some(Ordering::Greater) => ChangeKind::Downgraded,
                _ => ChangeKind::VersionChanged,
            };
            changes.push(PackageChange {
                file: file.to_owned(),
                ecosystem,
                name: new.name.clone(),
                kind,
                before: Some(a.clone()),
                after: Some(b.clone()),
                path: new_paths.to(&new.name),
            });
        }
        for entry in before {
            changes.push(PackageChange {
                file: file.to_owned(),
                ecosystem,
                name: entry.name.clone(),
                kind: ChangeKind::Removed,
                before: Some(entry.package.clone()),
                after: None,
                path: old_paths.to(&entry.name),
            });
        }
        for entry in after {
            changes.push(PackageChange {
                file: file.to_owned(),
                ecosystem,
                name: entry.name.clone(),
                kind: ChangeKind::Added,
                before: None,
                after: Some(entry.package.clone()),
                path: new_paths.to(&entry.name),
            });
        }
    }
}

fn group(resolution: &Resolution) -> BTreeMap<&str, Vec<&lockfiles::Entry>> {
    let mut groups: BTreeMap<&str, Vec<&lockfiles::Entry>> = BTreeMap::new();
    for entry in &resolution.entries {
        groups.entry(&entry.key).or_default().push(entry);
    }
    groups
}

/// Shortest dependency paths by package name from the workspace roots.
struct Paths {
    parents: BTreeMap<String, Option<String>>,
}

impl Paths {
    fn new(resolution: &Resolution) -> Self {
        let mut edges: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for entry in &resolution.entries {
            edges
                .entry(&entry.name)
                .or_default()
                .extend(entry.dependencies.iter().map(String::as_str));
        }
        for (root, dependencies) in &resolution.roots {
            edges
                .entry(root)
                .or_default()
                .extend(dependencies.iter().map(String::as_str));
        }
        let mut parents = BTreeMap::new();
        let mut queue = VecDeque::new();
        for root in resolution.roots.keys() {
            parents.insert(root.clone(), None);
            queue.push_back(root.as_str());
        }
        while let Some(name) = queue.pop_front() {
            for next in edges.get(name).into_iter().flatten() {
                if !parents.contains_key(*next) {
                    parents.insert((*next).to_owned(), Some(name.to_owned()));
                    queue.push_back(next);
                }
            }
        }
        Self { parents }
    }

    fn to(&self, name: &str) -> Option<Vec<String>> {
        let mut path = vec![name.to_owned()];
        let mut current = self.parents.get(name)?;
        while let Some(parent) = current {
            path.push(parent.clone());
            current = self.parents.get(parent)?;
        }
        path.reverse();
        (path.len() > 1).then_some(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, version: &str, source: Option<&str>, deps: &[&str]) -> lockfiles::Entry {
        lockfiles::Entry {
            key: name.into(),
            name: name.into(),
            package: Package::new(version.into(), source.map(Into::into), None),
            dependencies: deps.iter().map(|d| (*d).to_owned()).collect(),
        }
    }

    fn resolution(entries: Vec<lockfiles::Entry>) -> Resolution {
        let mut resolution = Resolution {
            entries,
            graph: true,
            ..Resolution::default()
        };
        resolution
            .roots
            .insert("app".into(), ["a".to_owned()].into());
        resolution
    }

    #[test]
    fn selections_are_matched_by_key_version_and_source() {
        let old = resolution(vec![
            entry("a", "1.0.0", Some("r"), &["b"]),
            entry("b", "1.0.0", Some("r"), &[]),
            entry("c", "2.0.0", Some("r"), &[]),
            entry("c", "1.0.0", Some("r"), &[]),
            entry("d", "1.0.0", Some("r"), &[]),
        ]);
        let new = resolution(vec![
            entry("a", "1.0.0", Some("r"), &["b"]),
            entry("b", "1.1.0", Some("r"), &[]),
            entry("c", "2.0.0", Some("r"), &[]),
            entry("c", "0.9.0", Some("r"), &[]),
            entry("d", "1.0.0", Some("fork"), &[]),
            entry("e", "1.0.0", None, &[]),
        ]);
        let mut changes = Vec::new();
        diff("Cargo.lock", Ecosystem::Cargo, old, new, &mut changes);
        let kinds: Vec<_> = changes.iter().map(|c| (c.name.as_str(), c.kind)).collect();
        assert_eq!(
            kinds,
            [
                ("b", ChangeKind::Upgraded),
                ("c", ChangeKind::Downgraded),
                ("d", ChangeKind::SourceChanged),
                ("e", ChangeKind::Added),
            ]
        );
        assert_eq!(
            changes[0].path.as_deref(),
            Some(&["app", "a", "b"].map(String::from)[..])
        );
        assert_eq!(changes[3].path, None);
    }

    #[test]
    fn workspace_lockfiles_govern_nested_manifests_except_in_go() {
        assert!(governs(Ecosystem::Cargo, "", "crates/a"));
        assert!(governs(Ecosystem::Npm, "web", "web/packages/ui"));
        assert!(!governs(Ecosystem::Npm, "web", "webapp"));
        assert!(!governs(Ecosystem::Go, "", "tools"));
        assert!(classify("a/b/Cargo.lock").is_some() && classify("Cargo.lock.bak").is_none());
    }
}
