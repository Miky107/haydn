//! Yarn and pnpm lockfiles. Yarn v1 is read by its line grammar, Yarn
//! berry and pnpm as YAML through serde. Neither records which roots are
//! development-only, so roles come from reachability: from the manifest
//! beside a Yarn lockfile, from the importers of a pnpm lockfile.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::Deserialize;
use serde::de::IgnoredAny;

use super::lockfiles::{Entry, Resolution};
use super::{Package, Role};
use crate::Result;

/// The `package.json` beside a lockfile: its name and direct requirements.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    name: Option<String>,
    #[serde(default)]
    dependencies: BTreeMap<String, IgnoredAny>,
    #[serde(default)]
    optional_dependencies: BTreeMap<String, IgnoredAny>,
    #[serde(default)]
    dev_dependencies: BTreeMap<String, IgnoredAny>,
}

/// Direct requirements of one root, split by whether they ship.
#[derive(Default)]
struct Starts {
    production: BTreeSet<String>,
    development: BTreeSet<String>,
}

impl Manifest {
    fn read(text: Option<&str>) -> Result<Option<Self>> {
        Ok(text.map(serde_json::from_str).transpose()?)
    }

    fn starts(&self) -> Starts {
        Starts {
            production: self
                .dependencies
                .keys()
                .chain(self.optional_dependencies.keys())
                .cloned()
                .collect(),
            development: self.dev_dependencies.keys().cloned().collect(),
        }
    }
}

/// `yarn.lock`, either the v1 line grammar or berry's YAML.
pub fn yarn(text: &str, manifest: Option<&str>) -> Result<Resolution> {
    let manifest = Manifest::read(manifest)?;
    let berry = text.lines().any(|line| line.starts_with("__metadata:"));
    let (mut resolution, optional) = if berry {
        yarn_berry(text)?
    } else {
        yarn_classic(text)?
    };
    let mut starts = Starts::default();
    if let Some(manifest) = &manifest {
        starts = manifest.starts();
        let name = manifest.name.as_deref().unwrap_or(".");
        if !berry || resolution.roots.is_empty() {
            resolution.root(
                name,
                starts.production.iter().chain(&starts.development).cloned(),
            );
        }
    }
    assign_roles(&mut resolution, &starts, &optional);
    Ok(resolution)
}

/// The name in a descriptor such as `left@^1`, `@s/b@npm:2` or `x@npm:y@1`.
fn descriptor_name(descriptor: &str) -> Option<&str> {
    let at = descriptor.get(1..)?.find('@')? + 1;
    Some(&descriptor[..at])
}

fn unquote(token: &str) -> &str {
    token
        .strip_prefix('"')
        .and_then(|token| token.strip_suffix('"'))
        .unwrap_or(token)
}

struct ClassicBlock {
    name: String,
    version: Option<String>,
    resolved: Option<String>,
    integrity: Option<String>,
    dependencies: BTreeSet<String>,
    optional: BTreeSet<String>,
}

fn yarn_classic(text: &str) -> Result<(Resolution, BTreeSet<String>)> {
    let mut blocks: Vec<ClassicBlock> = Vec::new();
    let mut section = None;
    for (number, line) in text.lines().enumerate() {
        let content = line.trim();
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        let malformed = || format!("line {}: unexpected `{content}`", number + 1);
        match line.len() - line.trim_start().len() {
            0 => {
                let header = content.strip_suffix(':').ok_or_else(malformed)?;
                let first = header.split(',').next().map(|spec| unquote(spec.trim()));
                let name = first.and_then(descriptor_name).ok_or_else(malformed)?;
                blocks.push(ClassicBlock {
                    name: name.to_owned(),
                    version: None,
                    resolved: None,
                    integrity: None,
                    dependencies: BTreeSet::new(),
                    optional: BTreeSet::new(),
                });
                section = None;
            }
            2 => {
                let block = blocks.last_mut().ok_or_else(malformed)?;
                if let Some(name) = content.strip_suffix(':') {
                    section = Some(name == "optionalDependencies");
                    continue;
                }
                section = None;
                let (key, value) = content.split_once(' ').ok_or_else(malformed)?;
                let value = Some(unquote(value.trim()).to_owned());
                match key {
                    "version" => block.version = value,
                    "resolved" => block.resolved = value,
                    "integrity" => block.integrity = value,
                    _ => {}
                }
            }
            _ => {
                let (block, Some(optional)) = (blocks.last_mut().ok_or_else(malformed)?, section)
                else {
                    continue;
                };
                let name = unquote(content.split(' ').next().unwrap_or_default()).to_owned();
                if optional {
                    block.optional.insert(name.clone());
                }
                block.dependencies.insert(name);
            }
        }
    }
    let mut resolution = Resolution {
        graph: true,
        ..Resolution::default()
    };
    let mut optional = BTreeSet::new();
    for block in blocks {
        let version = block
            .version
            .ok_or_else(|| format!("{} has no version", block.name))?;
        optional.extend(block.optional);
        resolution.entries.push(Entry {
            key: block.name.clone(),
            name: block.name,
            package: Package::new(version, block.resolved, block.integrity),
            dependencies: block.dependencies,
        });
    }
    Ok((resolution, optional))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BerryEntry {
    version: Option<String>,
    resolution: Option<String>,
    checksum: Option<String>,
    link_type: Option<String>,
    #[serde(default)]
    dependencies: BTreeMap<String, IgnoredAny>,
    #[serde(default)]
    dependencies_meta: BTreeMap<String, BerryMeta>,
}

#[derive(Deserialize)]
struct BerryMeta {
    #[serde(default)]
    optional: bool,
}

fn yarn_berry(text: &str) -> Result<(Resolution, BTreeSet<String>)> {
    let lock: BTreeMap<String, BerryEntry> =
        marked_yaml::from_yaml(0, text).map_err(|error| error.to_string())?;
    let mut resolution = Resolution {
        graph: true,
        ..Resolution::default()
    };
    let mut optional = BTreeSet::new();
    for (descriptors, entry) in lock {
        if descriptors == "__metadata" {
            continue;
        }
        let locator = entry
            .resolution
            .ok_or_else(|| format!("{descriptors} has no resolution"))?;
        let name = descriptor_name(&locator)
            .ok_or_else(|| format!("{locator} is not a locator"))?
            .to_owned();
        let reference = &locator[name.len() + 1..];
        optional.extend(
            entry
                .dependencies_meta
                .into_iter()
                .filter(|(_, meta)| meta.optional)
                .map(|(name, _)| name),
        );
        let dependencies = entry.dependencies.into_keys().collect();
        if reference.starts_with("workspace:") {
            resolution.root(&name, dependencies);
            continue;
        }
        if entry.link_type.as_deref() == Some("soft") {
            continue;
        }
        // The default registry is not established by the lockfile.
        let source = (!reference.starts_with("npm:")).then(|| reference.to_owned());
        let version = entry
            .version
            .ok_or_else(|| format!("{locator} has no version"))?;
        resolution.entries.push(Entry {
            key: name.clone(),
            name,
            package: Package::new(version, source, entry.checksum),
            dependencies,
        });
    }
    Ok((resolution, optional))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PnpmImporter {
    #[serde(default)]
    dependencies: BTreeMap<String, PnpmRequirement>,
    #[serde(default)]
    optional_dependencies: BTreeMap<String, PnpmRequirement>,
    #[serde(default)]
    dev_dependencies: BTreeMap<String, PnpmRequirement>,
}

#[derive(Deserialize)]
struct PnpmRequirement {
    version: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PnpmLock {
    lockfile_version: String,
    #[serde(default)]
    importers: BTreeMap<String, PnpmImporter>,
    // A single-project v6 lockfile keeps its requirements at the top.
    #[serde(default)]
    dependencies: BTreeMap<String, PnpmRequirement>,
    #[serde(default)]
    optional_dependencies: BTreeMap<String, PnpmRequirement>,
    #[serde(default)]
    dev_dependencies: BTreeMap<String, PnpmRequirement>,
    #[serde(default)]
    packages: BTreeMap<String, PnpmPackage>,
    #[serde(default)]
    snapshots: BTreeMap<String, PnpmSnapshot>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PnpmPackage {
    name: Option<String>,
    version: Option<String>,
    #[serde(default)]
    resolution: PnpmResolution,
    #[serde(default)]
    optional: bool,
    #[serde(default)]
    requires_build: bool,
    #[serde(default)]
    dependencies: BTreeMap<String, IgnoredAny>,
    #[serde(default)]
    optional_dependencies: BTreeMap<String, IgnoredAny>,
}

#[derive(Default, Deserialize)]
struct PnpmResolution {
    integrity: Option<String>,
    tarball: Option<String>,
    repo: Option<String>,
    commit: Option<String>,
    directory: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PnpmSnapshot {
    #[serde(default)]
    optional: bool,
    #[serde(default)]
    dependencies: BTreeMap<String, IgnoredAny>,
    #[serde(default)]
    optional_dependencies: BTreeMap<String, IgnoredAny>,
}

/// `name@version` from a v9 key or a v6 `/name@version`, without the
/// peer suffix `(peer@1)`.
fn pnpm_key(key: &str) -> Option<(&str, &str)> {
    let key = key.strip_prefix('/').unwrap_or(key);
    let key = key.split_once('(').map_or(key, |(key, _)| key);
    let name = descriptor_name(key)?;
    Some((name, &key[name.len() + 1..]))
}

/// `pnpm-lock.yaml`, lockfile versions 6 and 9.
pub fn pnpm(text: &str, manifest: Option<&str>) -> Result<Resolution> {
    let mut lock: PnpmLock = marked_yaml::from_yaml(0, text).map_err(|error| error.to_string())?;
    if !["6.", "9."]
        .iter()
        .any(|major| lock.lockfile_version.starts_with(major))
    {
        return Err(format!("lockfile version {} is not 6 or 9", lock.lockfile_version).into());
    }
    if lock.importers.is_empty() {
        lock.importers.insert(
            ".".into(),
            PnpmImporter {
                dependencies: lock.dependencies,
                optional_dependencies: lock.optional_dependencies,
                dev_dependencies: lock.dev_dependencies,
            },
        );
    }
    let project = Manifest::read(manifest)?.and_then(|manifest| manifest.name);
    let mut resolution = Resolution {
        graph: true,
        ..Resolution::default()
    };
    let mut starts = Starts::default();
    for (path, importer) in lock.importers {
        let linked = |(_, requirement): &(String, PnpmRequirement)| {
            !requirement.version.starts_with("link:")
        };
        let names = |requirements: BTreeMap<String, PnpmRequirement>| {
            requirements
                .into_iter()
                .filter(linked)
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        };
        let production: Vec<_> = names(importer.dependencies)
            .into_iter()
            .chain(names(importer.optional_dependencies))
            .collect();
        let development = names(importer.dev_dependencies);
        let name = match path.as_str() {
            "." => project.clone().unwrap_or(path),
            _ => path,
        };
        resolution.root(&name, production.iter().chain(&development).cloned());
        starts.production.extend(production);
        starts.development.extend(development);
    }
    // v9 keeps edges in snapshots, one per peer variant of a package.
    let mut snapshots: BTreeMap<String, (bool, BTreeSet<String>)> = BTreeMap::new();
    for (key, snapshot) in lock.snapshots {
        let Some((name, version)) = pnpm_key(&key) else {
            return Err(format!("{key} is not a package key").into());
        };
        let merged = snapshots
            .entry(format!("{name}@{version}"))
            .or_insert((true, BTreeSet::new()));
        merged.0 &= snapshot.optional;
        merged.1.extend(snapshot.dependencies.into_keys());
        merged.1.extend(snapshot.optional_dependencies.into_keys());
    }
    let mut optional = BTreeSet::new();
    let mut selected: BTreeMap<String, Entry> = BTreeMap::new();
    for (key, package) in lock.packages {
        let (name, version) = match (package.name, package.version) {
            (Some(name), Some(version)) => (name, version),
            _ => pnpm_key(&key)
                .map(|(name, version)| (name.to_owned(), version.to_owned()))
                .ok_or_else(|| format!("{key} is not a package key"))?,
        };
        let id = format!("{name}@{version}");
        let resolved = package.resolution;
        let source = resolved
            .tarball
            .or(resolved.repo.map(|repo| match resolved.commit {
                Some(commit) => format!("{repo}#{commit}"),
                None => repo,
            }))
            .or(resolved.directory);
        let mut dependencies: BTreeSet<String> = package
            .dependencies
            .into_keys()
            .chain(package.optional_dependencies.into_keys())
            .collect();
        let mut is_optional = package.optional;
        if let Some((snapshot_optional, edges)) = snapshots.remove(&id) {
            is_optional |= snapshot_optional;
            dependencies.extend(edges);
        }
        if is_optional {
            optional.insert(name.clone());
        }
        let entry = selected.entry(id).or_insert_with(|| Entry {
            key: name.clone(),
            name,
            package: Package::new(version, source, resolved.integrity),
            dependencies: BTreeSet::new(),
        });
        entry.package.install_script |= package.requires_build;
        entry.dependencies.extend(dependencies);
    }
    resolution.entries = selected.into_values().collect();
    assign_roles(&mut resolution, &starts, &optional);
    Ok(resolution)
}

/// Production when reachable from a shipped requirement, else development
/// when reachable from a development one; unknown without a manifest.
fn assign_roles(resolution: &mut Resolution, starts: &Starts, optional: &BTreeSet<String>) {
    let mut edges: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for entry in &resolution.entries {
        edges
            .entry(&entry.name)
            .or_default()
            .extend(entry.dependencies.iter().map(String::as_str));
    }
    let reach = |starts: &BTreeSet<String>| {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut queue: VecDeque<&str> = starts.iter().map(String::as_str).collect();
        while let Some(name) = queue.pop_front() {
            if seen.insert(name.to_owned()) {
                queue.extend(edges.get(name).into_iter().flatten().copied());
            }
        }
        seen
    };
    let (production, development) = (reach(&starts.production), reach(&starts.development));
    for entry in &mut resolution.entries {
        let optional = optional.contains(&entry.name);
        entry.package.role = if production.contains(&entry.name) {
            Some(if optional {
                Role::Optional
            } else {
                Role::Production
            })
        } else if development.contains(&entry.name) {
            Some(if optional {
                Role::DevelopmentOptional
            } else {
                Role::Development
            })
        } else {
            None
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn by_name(resolution: &Resolution) -> BTreeMap<&str, &Entry> {
        resolution
            .entries
            .iter()
            .map(|entry| (entry.name.as_str(), entry))
            .collect()
    }

    #[test]
    fn yarn_classic_reads_blocks_and_roles_from_the_manifest() {
        let resolution = yarn(
            "# yarn lockfile v1\n\n\n\"@s/left@^1\", \"@s/left@^1.1\":\n  version \"1.2.0\"\n  \
             resolved \"https://r/left-1.2.0.tgz#abc\"\n  integrity sha512-left\n  \
             dependencies:\n    pad \"^2\"\n  optionalDependencies:\n    native \"^3\"\n\n\
             pad@^2:\n  version \"2.0.0\"\n\nnative@^3:\n  version \"3.0.0\"\n\n\
             tap@^1:\n  version \"1.0.0\"\n",
            Some(r#"{"name": "web", "dependencies": {"@s/left": "^1"}, "devDependencies": {"tap": "^1"}}"#),
        )
        .unwrap();
        let entries = by_name(&resolution);
        let left = &entries["@s/left"];
        assert_eq!(left.package.version, "1.2.0");
        assert_eq!(left.package.integrity.as_deref(), Some("sha512-left"));
        assert_eq!(
            left.dependencies,
            BTreeSet::from(["pad".into(), "native".into()])
        );
        assert_eq!(entries["pad"].package.role, Some(Role::Production));
        assert_eq!(entries["native"].package.role, Some(Role::Optional));
        assert_eq!(entries["tap"].package.role, Some(Role::Development));
        assert!(resolution.roots["web"].contains("tap"));
        assert!(yarn("left@^1:\n  resolved \"x\"\n", None).is_err());
    }

    #[test]
    fn yarn_berry_reads_locators_workspaces_and_sources() {
        let resolution = yarn(
            "__metadata:\n  version: 6\n  cacheKey: 8\n\n\
             \"left@npm:^1.0.0\":\n  version: 1.2.0\n  resolution: \"left@npm:1.2.0\"\n  \
             dependencies:\n    pad: \"npm:^2\"\n  checksum: abc\n  languageName: node\n  linkType: hard\n\n\
             \"pad@https://example.com/pad.tgz\":\n  version: 2.0.0\n  \
             resolution: \"pad@https://example.com/pad.tgz\"\n  linkType: hard\n\n\
             \"web@workspace:.\":\n  version: 0.0.0-use.local\n  resolution: \"web@workspace:.\"\n  \
             dependencies:\n    left: \"npm:^1.0.0\"\n  languageName: unknown\n  linkType: soft\n",
            None,
        )
        .unwrap();
        let entries = by_name(&resolution);
        assert_eq!(resolution.roots["web"], BTreeSet::from(["left".into()]));
        assert_eq!(entries["left"].package.source, None);
        assert_eq!(entries["left"].package.integrity.as_deref(), Some("abc"));
        assert_eq!(
            entries["pad"].package.source.as_deref(),
            Some("https://example.com/pad.tgz")
        );
        assert_eq!(entries["left"].package.role, None);
    }

    #[test]
    fn pnpm_reads_v9_snapshots_and_v6_packages() {
        let v9 = pnpm(
            "lockfileVersion: '9.0'\n\nimporters:\n  .:\n    dependencies:\n      left:\n        \
             specifier: ^1.0.0\n        version: 1.2.0(react@18.0.0)\n    devDependencies:\n      \
             tap:\n        specifier: ^1\n        version: 1.0.0\n\npackages:\n  left@1.2.0:\n    \
             resolution: {integrity: sha512-left}\n  pad@2.0.0:\n    resolution: {integrity: sha512-pad}\n  \
             tap@1.0.0:\n    resolution: {tarball: https://example.com/tap.tgz}\n\nsnapshots:\n  \
             left@1.2.0(react@18.0.0):\n    dependencies:\n      pad: 2.0.0\n  pad@2.0.0: {}\n  tap@1.0.0: {}\n",
            Some(r#"{"name": "web"}"#),
        )
        .unwrap();
        let entries = by_name(&v9);
        assert_eq!(entries["left"].dependencies, BTreeSet::from(["pad".into()]));
        assert_eq!(entries["pad"].package.role, Some(Role::Production));
        assert_eq!(entries["tap"].package.role, Some(Role::Development));
        assert_eq!(
            entries["tap"].package.source.as_deref(),
            Some("https://example.com/tap.tgz")
        );
        assert!(v9.roots["web"].contains("left"));
        let v6 = pnpm(
            "lockfileVersion: '6.0'\n\ndependencies:\n  native:\n    specifier: ^3\n    version: 3.0.0\n\n\
             packages:\n\n  /native@3.0.0:\n    resolution: {integrity: sha512-n}\n    \
             requiresBuild: true\n    dev: false\n",
            None,
        )
        .unwrap();
        let native = &by_name(&v6)["native"];
        assert!(native.package.install_script);
        assert!(v6.roots["."].contains("native"));
        assert!(pnpm("lockfileVersion: 5.4\n", None).is_err());
    }
}
