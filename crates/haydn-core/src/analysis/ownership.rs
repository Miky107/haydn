//! The owner registry (ADRs 0003 and 0027): units the root policy declares
//! as the owners of a contract or decision, resolved on the candidate tree.
//! A registry entry locates an owner where a capped similarity index cannot;
//! a stale or unparsed entry stays visible instead of resolving silently.

use std::collections::BTreeSet;
use std::path::Path;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::units::extract;
use crate::{
    Result,
    repository::{RepositoryView, owner_registry, validate_path},
};
use haydn_analysis::{
    ports::UnitProvider,
    syntax_protocol::{Coverage, Span},
};

pub const MAX_OWNERS: usize = 256;
const MAX_SYMBOL_PARTS: usize = 16;
const MAX_GOVERNS: usize = 32;

/// One `[[owners]]` entry of the root policy.
#[derive(Clone, Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Owner {
    /// The contract or decision this unit owns.
    pub contract: String,
    pub path: String,
    /// The owning unit's qualified symbol, as `surface` and `similar` report it.
    pub symbol: Vec<String>,
    /// Path prefixes whose new or changed code this owner governs.
    pub governs: Vec<String>,
}

pub fn validate(owners: &[Owner]) -> Result<()> {
    if owners.len() > MAX_OWNERS {
        return Err("owner count exceeds the policy limit".into());
    }
    let mut contracts = BTreeSet::new();
    for owner in owners {
        crate::repository::validate_verifier_id(&owner.contract)?;
        if !contracts.insert(owner.contract.as_str()) {
            return Err(format!("duplicate owner contract {}", owner.contract).into());
        }
        validate_path(&owner.path)?;
        if owner.symbol.is_empty()
            || owner.symbol.len() > MAX_SYMBOL_PARTS
            || owner
                .symbol
                .iter()
                .any(|part| part.is_empty() || part.len() > 256)
        {
            return Err(format!("owner {} needs a short non-empty symbol", owner.contract).into());
        }
        if owner.governs.is_empty() || owner.governs.len() > MAX_GOVERNS {
            return Err(format!(
                "owner {} needs 1 to {MAX_GOVERNS} governed paths",
                owner.contract
            )
            .into());
        }
        for path in &owner.governs {
            validate_path(path)?;
        }
    }
    Ok(())
}

/// The registry as read from the baseline policy and resolved on the candidate.
#[derive(Serialize, JsonSchema)]
pub struct Registry {
    /// The tree whose root policy declared the registry.
    pub policy_tree: String,
    pub status: RegistryStatus,
    pub owners: Vec<ResolvedOwner>,
    pub diagnostic: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RegistryStatus {
    Declared,
    /// The policy declares no owners; ownership is unresolved, not absent.
    NotDeclared,
    /// The policy or the owner files could not be read; see `diagnostic`.
    Unavailable,
}

#[derive(Serialize, JsonSchema)]
pub struct ResolvedOwner {
    pub contract: String,
    pub path: String,
    pub symbol: Vec<String>,
    pub governs: Vec<String>,
    pub resolution: Resolution,
    /// Where the owner is on the candidate tree, when resolved.
    pub span: Option<Span>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Resolution {
    Resolved,
    /// The candidate tree has no file at the declared path.
    StalePath,
    /// The file parses but declares no unit with the declared symbol.
    StaleSymbol,
    /// The file has no unit evidence: unsupported, unreadable or unparsed.
    Uncovered,
}

impl Registry {
    /// Contracts whose governed paths cover PATH, except the unit's own.
    pub fn governing(&self, path: &str, symbol: &[String]) -> Vec<String> {
        self.owners
            .iter()
            .filter(|owner| {
                owner
                    .governs
                    .iter()
                    .any(|prefix| Path::new(path).starts_with(prefix))
                    && !(owner.path == path && owner.symbol == symbol)
            })
            .map(|owner| owner.contract.clone())
            .collect()
    }

    /// Contracts that the unit at PATH and SYMBOL is declared to own.
    pub fn owned_by(&self, path: &str, symbol: &[String]) -> Vec<String> {
        self.owners
            .iter()
            .filter(|owner| owner.path == path && owner.symbol == symbol)
            .map(|owner| owner.contract.clone())
            .collect()
    }
}

/// Read the owner registry from BASELINE's root policy and resolve each
/// owner on CANDIDATE, whose tracked files are TRACKED.
pub fn registry(
    provider: &dyn UnitProvider,
    repository: &dyn RepositoryView,
    baseline: &str,
    candidate: &str,
    tracked: &[String],
) -> Registry {
    let mut registry = Registry {
        policy_tree: baseline.to_owned(),
        status: RegistryStatus::NotDeclared,
        owners: Vec::new(),
        diagnostic: None,
    };
    let resolved = owner_registry(repository, baseline).and_then(|owners| {
        resolve(
            provider,
            repository,
            candidate,
            tracked,
            owners.unwrap_or_default(),
        )
    });
    match resolved {
        Ok(owners) if owners.is_empty() => {}
        Ok(owners) => {
            registry.status = RegistryStatus::Declared;
            registry.owners = owners;
        }
        Err(error) => {
            registry.status = RegistryStatus::Unavailable;
            registry.diagnostic = Some(error.to_string());
        }
    }
    registry
}

fn resolve(
    provider: &dyn UnitProvider,
    repository: &dyn RepositoryView,
    candidate: &str,
    tracked: &[String],
    owners: Vec<Owner>,
) -> Result<Vec<ResolvedOwner>> {
    let present: BTreeSet<&str> = tracked.iter().map(String::as_str).collect();
    let paths: BTreeSet<&str> = owners
        .iter()
        .map(|owner| owner.path.as_str())
        .filter(|path| present.contains(path))
        .collect();
    let files = extract(
        provider,
        repository,
        candidate,
        &paths.into_iter().collect::<Vec<_>>(),
    )?;
    Ok(owners
        .into_iter()
        .map(|owner| {
            let (resolution, span) = match files.get(&owner.path) {
                None => (Resolution::StalePath, None),
                Some(file) if file.coverage != Coverage::Parsed => (Resolution::Uncovered, None),
                Some(file) => file
                    .units
                    .iter()
                    .find(|unit| unit.symbol == owner.symbol)
                    .map_or((Resolution::StaleSymbol, None), |unit| {
                        (Resolution::Resolved, Some(unit.span))
                    }),
            };
            ResolvedOwner {
                contract: owner.contract,
                path: owner.path,
                symbol: owner.symbol,
                governs: owner.governs,
                resolution,
                span,
            }
        })
        .collect())
}
