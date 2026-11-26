//! Package dependency changes between two exact Git trees (ADR 0036).
//!
//! Compares the selections recorded by lockfiles at the resolution level.
//! Manifests are classified, never resolved; installation, artifact
//! presence, runtime use, and advisories stay reported coverage gaps.

#![allow(dead_code)]

mod lockfiles;
mod version;

use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Ecosystem {
    Cargo,
    Npm,
    Go,
    Pypi,
    Rubygems,
    Packagist,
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
