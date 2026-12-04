//! What `haydn catalog` reports.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Catalog, Origin, Preset, Summary};
use crate::Result;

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
    /// The manifest file in the catalog.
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
}

pub fn list(catalog: &Catalog) -> CatalogList {
    CatalogList {
        schema_version: 1,
        origin: catalog.origin.clone(),
        digest: catalog.digest(),
        name: catalog.index.name.clone(),
        description: catalog.index.description.clone(),
        presets: catalog
            .presets()
            .into_iter()
            .map(|(summary, problem)| Listed { summary, problem })
            .collect(),
    }
}

/// The preset NAME of CATALOG.
pub fn show(
    catalog: &Catalog,
    name: &str,
    version: Option<&str>,
    digest: Option<&str>,
) -> Result<CatalogShow> {
    let found = catalog.preset(name, version, digest)?;
    Ok(CatalogShow {
        schema_version: 1,
        origin: catalog.origin.clone(),
        catalog_digest: catalog.digest(),
        path: found.path,
        digest: found.digest,
        item: Item::Preset(Box::new(found.preset)),
    })
}
