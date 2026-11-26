//! What `haydn catalog` and `haydn extension` report.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    AppliedExtension, Catalog, Extension, ExtensionPin, Origin, Preset, PresetPin, SkillKind,
    Summary, open,
};
use crate::Result;
use crate::repository::{POLICY, RepositoryView, policy_on_tree};

const SKILL_LIMIT: usize = 256 * 1024;

/// What `haydn catalog list` reports.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct CatalogList {
    pub schema_version: u32,
    pub origin: Origin,
    /// The digest of every file the catalog holds.
    pub digest: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub presets: Vec<Listed>,
    pub extensions: Vec<Listed>,
}

/// An index entry with its digest, or the reason it does not resolve.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Listed {
    #[serde(flatten)]
    pub summary: Summary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// What `haydn catalog show` reports: one manifest as the catalog holds it.
#[derive(Debug, Serialize, JsonSchema)]
pub struct CatalogShow {
    pub schema_version: u32,
    pub origin: Origin,
    pub catalog_digest: String,
    /// The manifest file, or the extension directory, in the catalog.
    pub path: String,
    /// The digest a policy pin names.
    pub digest: String,
    #[serde(flatten)]
    pub item: Item,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "manifest", rename_all = "snake_case")]
pub enum Item {
    Preset(Box<Preset>),
    Extension(Box<Extension>),
}

/// What `haydn extension list` reports: the root policy's pins and what
/// each applied on the policy tree.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ExtensionList {
    pub schema_version: u32,
    pub policy_tree: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<PresetPin>,
    pub extensions: Vec<Pinned>,
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Pinned {
    pub pin: ExtensionPin,
    /// Absent when the pin does not resolve; `diagnostics` says why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied: Option<AppliedExtension>,
}

/// What `haydn extension show` reports: one pinned extension with the text
/// of its skills and playbooks.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ExtensionShow {
    pub schema_version: u32,
    pub policy_tree: String,
    pub pin: ExtensionPin,
    pub origin: Origin,
    pub path: String,
    pub digest: String,
    pub extension: Extension,
    pub skills: Vec<SkillText>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct SkillText {
    pub name: String,
    pub kind: SkillKind,
    /// The file within the catalog.
    pub path: String,
    pub text: String,
}

/// What `haydn extension check` reports. `ok` is true when every pin
/// resolves, every skill reads as text, and no verifier stays pending.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ExtensionCheck {
    pub schema_version: u32,
    pub policy_tree: String,
    pub ok: bool,
    pub extensions: Vec<Checked>,
    /// Verifiers two extensions declare that the root policy does not.
    pub pending: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Checked {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

pub fn list(catalog: &Catalog) -> CatalogList {
    let listed = |items: Vec<(Summary, Option<String>)>| {
        items
            .into_iter()
            .map(|(summary, problem)| Listed { summary, problem })
            .collect()
    };
    CatalogList {
        schema_version: 1,
        origin: catalog.origin.clone(),
        digest: catalog.digest(),
        name: catalog.index.name.clone(),
        description: catalog.index.description.clone(),
        presets: listed(catalog.presets()),
        extensions: listed(catalog.extensions()),
    }
}

/// The preset NAME, or with EXTENSION the extension NAME, of CATALOG.
pub fn show(
    catalog: &Catalog,
    name: &str,
    extension: bool,
    version: Option<&str>,
    digest: Option<&str>,
) -> Result<CatalogShow> {
    let (path, item_digest, item) = if extension {
        let found = catalog.extension(name, version, digest)?;
        (
            found.path,
            found.digest,
            Item::Extension(Box::new(found.extension)),
        )
    } else {
        let found = catalog.preset(name, version, digest)?;
        (
            found.path,
            found.digest,
            Item::Preset(Box::new(found.preset)),
        )
    };
    Ok(CatalogShow {
        schema_version: 1,
        origin: catalog.origin.clone(),
        catalog_digest: catalog.digest(),
        path,
        digest: item_digest,
        item,
    })
}

#[derive(Default, Deserialize)]
struct Pins {
    preset: Option<PresetPin>,
    #[serde(default)]
    extensions: Vec<ExtensionPin>,
}

fn pins(repository: &dyn RepositoryView, tree: &str) -> Result<Pins> {
    let entries = repository.entries(tree)?;
    if !entries
        .iter()
        .any(|entry| entry.path == POLICY && entry.is_regular())
    {
        return Ok(Pins::default());
    }
    let text = repository.policy_file(tree, POLICY)?;
    Ok(toml::from_str(&text).map_err(|error| format!("{POLICY}: {error}"))?)
}

pub fn extensions(repository: &dyn RepositoryView, reference: &str) -> Result<ExtensionList> {
    let tree = repository.tree(reference)?;
    let pins = pins(repository, &tree)?;
    let policy = policy_on_tree(repository, &tree, &[], &[])?;
    let mut applied = policy.catalog.map(|c| c.extensions).unwrap_or_default();
    let extensions = pins
        .extensions
        .into_iter()
        .map(|pin| {
            let index = applied.iter().position(|a| a.id == pin.id);
            let applied = index.map(|index| applied.remove(index));
            Pinned { pin, applied }
        })
        .collect();
    Ok(ExtensionList {
        schema_version: 1,
        policy_tree: tree,
        preset: pins.preset,
        extensions,
        diagnostics: policy.diagnostics,
    })
}

pub fn extension(
    repository: &dyn RepositoryView,
    reference: &str,
    id: &str,
) -> Result<ExtensionShow> {
    let tree = repository.tree(reference)?;
    let pin = pins(repository, &tree)?
        .extensions
        .into_iter()
        .find(|pin| pin.id == id)
        .ok_or_else(|| format!("the root policy pins no extension {id}"))?;
    let (origin, path, digest, extension, skills) = read(repository, &tree, &pin)?;
    Ok(ExtensionShow {
        schema_version: 1,
        policy_tree: tree,
        pin,
        origin,
        path,
        digest,
        extension,
        skills,
    })
}

pub fn check(repository: &dyn RepositoryView, reference: &str) -> Result<ExtensionCheck> {
    let tree = repository.tree(reference)?;
    let pins = pins(repository, &tree)?;
    let extensions = pins
        .extensions
        .iter()
        .map(|pin| match read(repository, &tree, pin) {
            Ok((_, _, digest, _, _)) => Checked {
                id: pin.id.clone(),
                digest: Some(digest),
                problem: None,
            },
            Err(error) => Checked {
                id: pin.id.clone(),
                digest: None,
                problem: Some(error.to_string()),
            },
        })
        .collect::<Vec<_>>();
    let policy = policy_on_tree(repository, &tree, &[], &[])?;
    let pending = policy
        .conflicts
        .into_iter()
        .filter(|conflict| {
            conflict
                .sources
                .iter()
                .all(|s| s.ends_with("/extension.toml"))
        })
        .map(|conflict| conflict.verifier)
        .collect::<Vec<_>>();
    Ok(ExtensionCheck {
        schema_version: 1,
        policy_tree: tree,
        ok: pending.is_empty() && extensions.iter().all(|e| e.problem.is_none()),
        extensions,
        pending,
    })
}

type Read = (Origin, String, String, Extension, Vec<SkillText>);

fn read(repository: &dyn RepositoryView, tree: &str, pin: &ExtensionPin) -> Result<Read> {
    let entries = repository.entries(tree)?;
    let catalog = open(repository, &entries, Some(&pin.catalog))?;
    let found = catalog.extension(&pin.id, pin.version.as_deref(), pin.digest.as_deref())?;
    let mut skills = Vec::new();
    for skill in &found.extension.skills {
        let path = format!("{}/{}", found.path, skill.path);
        let bytes = catalog.snapshot.read(&path)?;
        if bytes.len() > SKILL_LIMIT {
            return Err(format!("skill {} exceeds the text limit", skill.name).into());
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| format!("skill {} is not UTF-8 text", skill.name))?;
        skills.push(SkillText {
            name: skill.name.clone(),
            kind: skill.kind,
            path,
            text: text.to_owned(),
        });
    }
    let path = format!("{}/{}", pin.catalog, found.path);
    Ok((catalog.origin, path, found.digest, found.extension, skills))
}
