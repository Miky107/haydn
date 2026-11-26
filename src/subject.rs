//! Candidate subjects (ADR 0032): a commit tree, the staged index, the working tree or a
//! patched base, each named by what its paths hold rather than by a checkout.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    Result, artifacts,
    repository::{Change, EntryKind, Listing, RepositoryView, Unresolved, validate_path},
};

/// The version of the manifest layout; a new layout gets a new number.
pub const MANIFEST_VERSION: u32 = 1;

/// Where a candidate's content was read from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "view", rename_all = "snake_case")]
pub enum View {
    /// The tree of a commit or tree reference.
    Commit { reference: String, tree: String },
    /// The index as staged.
    Staged,
    /// The live files at tracked paths, plus untracked files or directories named explicitly.
    WorkingTree { included: Vec<String> },
    /// A patch applied to the tree of `base`, without touching the checkout.
    Patch {
        base: String,
        base_tree: String,
        /// The artifact digest of the patch bytes.
        patch: String,
    },
}

/// What a caller asked to preview.
pub enum Selection {
    Commit(String),
    Staged,
    WorkingTree(Vec<String>),
    Patch { base: String, bytes: Vec<u8> },
}

/// One path of a manifest and what it holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ManifestEntry {
    pub path: String,
    pub kind: EntryKind,
    /// The repository's object identity of the bytes (or link target) at the path.
    pub object: String,
}

#[derive(Serialize)]
struct Content<'a> {
    schema_version: u32,
    entries: &'a [ManifestEntry],
    unresolved: &'a [Unresolved],
}

/// The versioned description of a candidate that is not a stored tree.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Manifest {
    pub schema_version: u32,
    /// The digest of the schema version, entries and unresolved paths; the view is not
    /// part of it, so equal content read from different views has one identity.
    pub identity: String,
    pub view: View,
    pub entries: Vec<ManifestEntry>,
    pub unresolved: Vec<Unresolved>,
}

/// A resolved candidate: a stored tree, or a manifest of a staged, working or patched view.
pub struct Subject {
    pub view: View,
    pub tree: Option<String>,
    pub manifest: Option<Manifest>,
}

impl Subject {
    pub fn resolve(repository: &dyn RepositoryView, selection: Selection) -> Result<Self> {
        let (view, listing) = match selection {
            Selection::Commit(reference) => {
                let tree = repository.tree(&reference)?;
                return Ok(Self {
                    view: View::Commit {
                        reference,
                        tree: tree.clone(),
                    },
                    tree: Some(tree),
                    manifest: None,
                });
            }
            Selection::Staged => (View::Staged, repository.staged()?),
            Selection::WorkingTree(mut included) => {
                for path in &included {
                    validate_path(path)?;
                }
                included.sort();
                included.dedup();
                let listing = repository.working(&included)?;
                (View::WorkingTree { included }, listing)
            }
            Selection::Patch { base, bytes } => {
                let base_tree = repository.tree(&base)?;
                let listing = repository.patched(&base_tree, &bytes)?;
                let view = View::Patch {
                    base,
                    base_tree,
                    patch: artifacts::digest(&bytes),
                };
                (view, listing)
            }
        };
        Ok(Self {
            manifest: Some(Manifest::new(view.clone(), listing)?),
            view,
            tree: None,
        })
    }

    /// The tree identity for a stored tree, otherwise the manifest identity.
    pub fn identity(&self) -> &str {
        match (&self.tree, &self.manifest) {
            (Some(tree), _) => tree,
            (None, Some(manifest)) => &manifest.identity,
            (None, None) => "",
        }
    }

    pub fn unresolved(&self) -> &[Unresolved] {
        self.manifest
            .as_ref()
            .map_or(&[], |manifest| manifest.unresolved.as_slice())
    }

    /// The candidate's changes from `tree`, with each unresolved path reported as `U`.
    pub fn changes_from(&self, repository: &dyn RepositoryView, tree: &str) -> Result<Vec<Change>> {
        match (&self.tree, &self.manifest) {
            (Some(subject), _) if subject == tree => Ok(Vec::new()),
            (Some(subject), _) => repository.changes(tree, subject),
            (None, Some(manifest)) => manifest.changes_from(repository, tree),
            (None, None) => Err("subject has no content".into()),
        }
    }
}

impl Manifest {
    pub fn new(view: View, listing: Listing) -> Result<Self> {
        let mut entries: Vec<_> = listing
            .entries
            .into_iter()
            .map(|entry| ManifestEntry {
                path: entry.path,
                kind: entry.kind,
                object: entry.object,
            })
            .collect();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        entries.dedup_by(|a, b| a.path == b.path);
        let mut unresolved = listing.unresolved;
        unresolved.sort_by(|a, b| a.path.cmp(&b.path));
        unresolved.dedup_by(|a, b| a.path == b.path);
        let identity = artifacts::digest(&serde_json::to_vec(&Content {
            schema_version: MANIFEST_VERSION,
            entries: &entries,
            unresolved: &unresolved,
        })?);
        Ok(Self {
            schema_version: MANIFEST_VERSION,
            identity,
            view,
            entries,
            unresolved,
        })
    }

    fn changes_from(&self, repository: &dyn RepositoryView, tree: &str) -> Result<Vec<Change>> {
        let mut base: BTreeMap<String, (EntryKind, String)> = repository
            .entries(tree)?
            .into_iter()
            .map(|entry| (entry.path, (entry.kind, entry.object)))
            .collect();
        let mut changes = BTreeMap::new();
        for entry in &self.entries {
            let status = match base.remove(&entry.path) {
                None => "A",
                Some((kind, object)) if kind == entry.kind && object == entry.object => continue,
                Some((kind, _)) if regular(kind) == regular(entry.kind) => "M",
                Some(_) => "T",
            };
            changes.insert(entry.path.clone(), status);
        }
        for path in &self.unresolved {
            base.remove(&path.path);
            changes.insert(path.path.clone(), "U");
        }
        changes.extend(base.into_keys().map(|path| (path, "D")));
        Ok(changes
            .into_iter()
            .map(|(path, status)| Change {
                status: status.to_owned(),
                path,
            })
            .collect())
    }
}

fn regular(kind: EntryKind) -> Option<EntryKind> {
    match kind {
        EntryKind::File | EntryKind::Executable => None,
        other => Some(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::{TreeEntry, UnresolvedReason};

    fn entry(path: &str, kind: EntryKind, object: &str) -> TreeEntry {
        TreeEntry {
            path: path.to_owned(),
            kind,
            object: object.repeat(40),
        }
    }

    #[test]
    fn identity_names_content_not_the_view() {
        let listing = || Listing {
            entries: vec![
                entry("src/b", EntryKind::File, "b"),
                entry("src/a", EntryKind::File, "a"),
            ],
            unresolved: Vec::new(),
        };
        let staged = Manifest::new(View::Staged, listing()).unwrap();
        let working = Manifest::new(
            View::WorkingTree {
                included: Vec::new(),
            },
            listing(),
        )
        .unwrap();
        assert_eq!(staged.identity, working.identity);
        assert_eq!(staged.entries[0].path, "src/a");
        let mut changed = listing();
        changed.entries[0].kind = EntryKind::Executable;
        let changed = Manifest::new(View::Staged, changed).unwrap();
        assert_ne!(changed.identity, staged.identity);
        let mut unresolved = listing();
        unresolved.unresolved.push(Unresolved {
            path: "src/c".into(),
            reason: UnresolvedReason::Unmerged,
        });
        let unresolved = Manifest::new(View::Staged, unresolved).unwrap();
        assert_ne!(unresolved.identity, staged.identity);
    }

    struct Tree(Vec<TreeEntry>);

    impl crate::analysis::ports::SnapshotReader for Tree {
        fn text_sources(&self, _: &str, _: &[&str]) -> Result<Vec<(String, Option<String>)>> {
            unimplemented!()
        }
    }

    impl RepositoryView for Tree {
        fn root(&self) -> &std::path::Path {
            unimplemented!()
        }
        fn tree(&self, _: &str) -> Result<String> {
            unimplemented!()
        }
        fn entries(&self, _: &str) -> Result<Vec<TreeEntry>> {
            Ok(self.0.clone())
        }
        fn blob(&self, _: &str, _: usize) -> Result<Vec<u8>> {
            unimplemented!()
        }
        fn check_ref_name(&self, _: &str) -> Result<()> {
            unimplemented!()
        }
        fn changes(&self, _: &str, _: &str) -> Result<Vec<Change>> {
            unimplemented!()
        }
        fn materialize(&self, _: &str, _: &std::path::Path) -> Result<()> {
            unimplemented!()
        }
    }

    #[test]
    fn listing_changes_name_each_path_once() {
        let base = Tree(vec![
            entry("kept", EntryKind::File, "k"),
            entry("edited", EntryKind::File, "e"),
            entry("moded", EntryKind::File, "m"),
            entry("linked", EntryKind::File, "l"),
            entry("removed", EntryKind::File, "r"),
            entry("conflicted", EntryKind::File, "c"),
        ]);
        let listing = Listing {
            entries: vec![
                entry("kept", EntryKind::File, "k"),
                entry("edited", EntryKind::File, "f"),
                entry("moded", EntryKind::Executable, "m"),
                entry("linked", EntryKind::Symlink, "l"),
                entry("added", EntryKind::File, "a"),
            ],
            unresolved: vec![Unresolved {
                path: "conflicted".into(),
                reason: UnresolvedReason::Unmerged,
            }],
        };
        let subject = Subject {
            view: View::Staged,
            tree: None,
            manifest: Some(Manifest::new(View::Staged, listing).unwrap()),
        };
        let changes: Vec<_> = subject
            .changes_from(&base, &"0".repeat(40))
            .unwrap()
            .into_iter()
            .map(|change| format!("{} {}", change.status, change.path))
            .collect();
        assert_eq!(
            changes,
            [
                "A added",
                "U conflicted",
                "M edited",
                "T linked",
                "M moded",
                "D removed"
            ]
        );
    }
}
