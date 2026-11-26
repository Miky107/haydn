//! The layer that pinned presets and extensions put beneath the root policy.
//! Extensions form the base, the preset replaces their verifiers by id, and
//! the root policy replaces both; nested policy files then apply as usual.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    Catalog, EXTENSION_MANIFEST, ExtensionPin, Gate, Origin, PresetPin, RunnerSuggestion, Skill,
    Snapshot, validate_pin,
};
use crate::Result;
use crate::generated::Declaration;
use crate::repository::{Binding, PolicyConflict, RepositoryView, Workflow};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

const MAX_EXTENSIONS: usize = 32;

/// What the pinned preset and extensions supply beneath the root policy.
pub struct Layer {
    verifications: Vec<Binding>,
    generated: Vec<Declaration>,
    workflow: Option<Workflow>,
    conflicts: Vec<PolicyConflict>,
    applied: Applied,
}

/// The preset and extensions a root policy applied.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Applied {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<AppliedPreset>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<AppliedExtension>,
}

/// A preset as applied. `verifiers` lists those the repository policy left
/// in place; `runners` are suggestions for the operator, never approvals.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct AppliedPreset {
    pub name: String,
    pub version: String,
    pub digest: String,
    pub catalog: Origin,
    pub verifiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runners: Vec<RunnerSuggestion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gates: Vec<Gate>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct AppliedExtension {
    pub id: String,
    pub version: String,
    pub digest: String,
    pub catalog: Origin,
    /// The directory of the extension in the policy tree.
    pub path: String,
    pub verifiers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<Skill>,
}

/// Open the catalog at PATH of the policy tree, or the built-in catalog.
pub fn open(
    repository: &dyn RepositoryView,
    entries: &[crate::repository::TreeEntry],
    path: Option<&str>,
) -> Result<Catalog> {
    match path {
        None => Catalog::builtin(),
        Some(path) => Catalog::open(
            Origin::Policy { path: path.into() },
            Snapshot::from_tree(repository, entries, path)?,
        )
        .map_err(|error| format!("catalog {path}: {error}").into()),
    }
}

/// Resolve the pins of a root policy against catalogs of the policy tree.
pub fn resolve(
    repository: &dyn RepositoryView,
    tree: &str,
    preset: Option<&PresetPin>,
    extensions: &[ExtensionPin],
) -> Result<Layer> {
    if extensions.len() > MAX_EXTENSIONS {
        return Err("extension count exceeds the policy limit".into());
    }
    let entries = repository.entries(tree)?;
    let mut applied = Applied::default();
    let mut offered: Vec<Binding> = Vec::new();
    let mut sources: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for pin in extensions {
        validate_pin(&pin.id, pin.version.as_deref(), pin.digest.as_deref())?;
        if applied.extensions.iter().any(|other| other.id == pin.id) {
            return Err(format!("extension {} is pinned twice", pin.id).into());
        }
        let catalog = open(repository, &entries, Some(&pin.catalog))?;
        let resolved = catalog
            .extension(&pin.id, pin.version.as_deref(), pin.digest.as_deref())
            .map_err(|error| format!("extension {}: {error}", pin.id))?;
        let path = format!("{}/{}", pin.catalog, resolved.path);
        let source = format!("{path}/{EXTENSION_MANIFEST}");
        for binding in &resolved.extension.verifications {
            sources
                .entry(binding.id.clone())
                .or_default()
                .push(source.clone());
        }
        applied.extensions.push(AppliedExtension {
            id: resolved.extension.id,
            version: resolved.extension.version,
            digest: resolved.digest,
            catalog: catalog.origin,
            path,
            verifiers: ids(&resolved.extension.verifications),
            skills: resolved.extension.skills,
        });
        offered.extend(resolved.extension.verifications);
    }
    let mut conflicts = sources
        .into_iter()
        .filter(|(_, sources)| sources.len() > 1)
        .map(|(verifier, sources)| PolicyConflict { verifier, sources })
        .collect::<Vec<_>>();
    offered.retain(|binding| conflicts.iter().all(|c| c.verifier != binding.id));
    let mut layer = Layer {
        verifications: offered,
        generated: Vec::new(),
        workflow: None,
        conflicts: Vec::new(),
        applied,
    };
    if let Some(pin) = preset {
        validate_pin(&pin.name, pin.version.as_deref(), pin.digest.as_deref())?;
        let catalog = open(repository, &entries, pin.catalog.as_deref())?;
        let resolved = catalog
            .preset(&pin.name, pin.version.as_deref(), pin.digest.as_deref())
            .map_err(|error| format!("preset {}: {error}", pin.name))?;
        let preset = resolved.preset;
        let own = ids(&preset.verifications);
        conflicts.retain(|conflict| !own.contains(&conflict.verifier));
        layer
            .verifications
            .retain(|binding| !own.contains(&binding.id));
        layer.verifications.splice(0..0, preset.verifications);
        layer.generated = preset.generated;
        layer.workflow = preset.workflow;
        layer.applied.preset = Some(AppliedPreset {
            name: preset.name,
            version: preset.version,
            digest: resolved.digest,
            catalog: catalog.origin,
            verifiers: own,
            runners: preset.runners,
            gates: preset.gates,
        });
    }
    layer.conflicts = conflicts;
    Ok(layer)
}

impl Layer {
    /// Put the root policy's declarations over this layer: an id the policy
    /// declares replaces the layered one, and the layered workflow applies
    /// only when the policy declares none.
    pub fn under(
        self,
        verifications: &mut Vec<Binding>,
        generated: &mut Vec<Declaration>,
        workflow: &mut Option<Workflow>,
    ) -> (Applied, Vec<PolicyConflict>) {
        let own = verifications
            .iter()
            .map(|binding| binding.id.clone())
            .chain(generated.iter().map(Declaration::verifier_id))
            .collect::<BTreeSet<_>>();
        let mut layered = self.generated;
        layered.retain(|declaration| generated.iter().all(|o| o.id != declaration.id));
        layered.append(generated);
        *generated = layered;
        let mut layered = self.verifications;
        layered.retain(|binding| !own.contains(&binding.id));
        layered.append(verifications);
        *verifications = layered;
        if workflow.is_none() {
            *workflow = self.workflow;
        }
        let mut applied = self.applied;
        let kept = |ids: &mut Vec<String>| ids.retain(|id| !own.contains(id));
        if let Some(preset) = &mut applied.preset {
            kept(&mut preset.verifiers);
        }
        for extension in &mut applied.extensions {
            kept(&mut extension.verifiers);
        }
        let mut conflicts = self.conflicts;
        conflicts.retain(|conflict| !own.contains(&conflict.verifier));
        (applied, conflicts)
    }
}

fn ids(bindings: &[Binding]) -> Vec<String> {
    bindings.iter().map(|binding| binding.id.clone()).collect()
}
