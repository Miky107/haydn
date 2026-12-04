//! The layer that a pinned preset puts beneath the root policy: the preset
//! replaces nothing the root policy declares, and nested policy files then
//! apply as usual.

use std::collections::BTreeSet;

use super::{Catalog, Origin, PresetPin, RunnerSuggestion, Snapshot, validate_pin};
use crate::Result;
use crate::gates::Gate;
use crate::generated::Declaration;
use crate::repository::{Binding, RepositoryView, Workflow};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What the pinned preset supplies beneath the root policy.
pub struct Layer {
    verifications: Vec<Binding>,
    generated: Vec<Declaration>,
    workflow: Option<Workflow>,
    applied: Applied,
}

/// The preset a root policy applied.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Applied {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<AppliedPreset>,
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

/// Resolve the pin of a root policy against a catalog of the policy tree.
pub fn resolve(
    repository: &dyn RepositoryView,
    tree: &str,
    preset: Option<&PresetPin>,
) -> Result<Layer> {
    let entries = repository.entries(tree)?;
    let mut layer = Layer {
        verifications: Vec::new(),
        generated: Vec::new(),
        workflow: None,
        applied: Applied::default(),
    };
    if let Some(pin) = preset {
        validate_pin(&pin.name, pin.version.as_deref(), pin.digest.as_deref())?;
        let catalog = open(repository, &entries, pin.catalog.as_deref())?;
        let resolved = catalog
            .preset(&pin.name, pin.version.as_deref(), pin.digest.as_deref())
            .map_err(|error| format!("preset {}: {error}", pin.name))?;
        let preset = resolved.preset;
        let own = ids(&preset.verifications);
        layer.verifications = preset.verifications;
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
    ) -> Applied {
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
        if let Some(preset) = &mut applied.preset {
            preset.verifiers.retain(|id| !own.contains(id));
        }
        applied
    }
}

fn ids(bindings: &[Binding]) -> Vec<String> {
    bindings.iter().map(|binding| binding.id.clone()).collect()
}
