//! Lockfile parsers. Each reads one resolution format with its real
//! grammar (TOML or JSON through serde, Go's line grammar by token) into
//! the selections it records.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde::de::IgnoredAny;

use super::{Package, Role};
use crate::Result;

/// One selected package recorded by a lockfile.
#[derive(Debug)]
pub struct Entry {
    /// Identity within the lockfile: the install location for npm, else the name.
    pub key: String,
    pub name: String,
    pub package: Package,
    /// Names this entry depends on, when the format records edges.
    pub dependencies: BTreeSet<String>,
}

/// The selections of one lockfile on one tree.
#[derive(Debug, Default)]
pub struct Resolution {
    pub entries: Vec<Entry>,
    /// Workspace members and the root project: the starts of dependency paths.
    pub roots: BTreeMap<String, BTreeSet<String>>,
    /// Whether the format records dependency edges.
    pub graph: bool,
    /// Requirements that select no single version.
    pub unpinned: Vec<String>,
}

impl Resolution {
    pub(super) fn root(&mut self, name: &str, dependencies: impl IntoIterator<Item = String>) {
        self.roots
            .entry(name.to_owned())
            .or_default()
            .extend(dependencies);
    }
}

#[derive(Deserialize)]
struct CargoLock {
    #[serde(default)]
    package: Vec<CargoPackage>,
}

#[derive(Deserialize)]
struct CargoPackage {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
    #[serde(default)]
    dependencies: Vec<String>,
}

pub fn cargo(text: &str) -> Result<Resolution> {
    let lock: CargoLock = toml::from_str(text)?;
    let mut resolution = Resolution {
        graph: true,
        ..Resolution::default()
    };
    for package in lock.package {
        // An entry is "name", "name version" or "name version (source)".
        let dependencies = package
            .dependencies
            .iter()
            .filter_map(|spec| spec.split_whitespace().next().map(str::to_owned))
            .collect();
        if package.source.is_none() {
            resolution.root(&package.name, dependencies);
            continue;
        }
        resolution.entries.push(Entry {
            key: package.name.clone(),
            name: package.name,
            package: Package::new(package.version, package.source, package.checksum),
            dependencies,
        });
    }
    Ok(resolution)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NpmLock {
    lockfile_version: u32,
    name: Option<String>,
    packages: Option<BTreeMap<String, NpmPackage>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NpmPackage {
    name: Option<String>,
    version: Option<String>,
    resolved: Option<String>,
    integrity: Option<String>,
    #[serde(default)]
    link: bool,
    #[serde(default)]
    dev: bool,
    #[serde(default)]
    optional: bool,
    #[serde(default)]
    dev_optional: bool,
    #[serde(default)]
    peer: bool,
    #[serde(default)]
    has_install_script: bool,
    #[serde(default)]
    dependencies: BTreeMap<String, IgnoredAny>,
    #[serde(default)]
    optional_dependencies: BTreeMap<String, IgnoredAny>,
}

/// `package-lock.json` or `npm-shrinkwrap.json`, lockfile versions 2 and 3.
pub fn npm(text: &str) -> Result<Resolution> {
    let lock: NpmLock = serde_json::from_str(text)?;
    let packages = match (lock.lockfile_version, lock.packages) {
        (2 | 3, Some(packages)) => packages,
        (version, _) => {
            return Err(format!("lockfile version {version} has no packages map").into());
        }
    };
    let mut resolution = Resolution {
        graph: true,
        ..Resolution::default()
    };
    for (location, package) in packages {
        let dependencies: BTreeSet<_> = package
            .dependencies
            .into_keys()
            .chain(package.optional_dependencies.into_keys())
            .collect();
        let installed = location.rsplit_once("node_modules/").map(|(_, name)| name);
        let Some(installed) = installed else {
            // The root project or a workspace folder.
            let name = package
                .name
                .or_else(|| location.is_empty().then(|| lock.name.clone()).flatten())
                .unwrap_or_else(|| location.clone());
            resolution.root(&name, dependencies);
            continue;
        };
        if package.link {
            continue;
        }
        let name = package.name.unwrap_or_else(|| installed.to_owned());
        let role = if package.dev_optional {
            Role::DevelopmentOptional
        } else if package.dev {
            Role::Development
        } else if package.optional {
            Role::Optional
        } else if package.peer {
            Role::Peer
        } else {
            Role::Production
        };
        let mut selected = Package::new(
            package.version.unwrap_or_default(),
            package.resolved,
            package.integrity,
        );
        selected.role = Some(role);
        selected.install_script = package.has_install_script;
        selected.location = Some(location.clone());
        resolution.entries.push(Entry {
            key: location,
            name,
            package: selected,
            dependencies,
        });
    }
    Ok(resolution)
}

#[derive(Deserialize)]
struct UvLock {
    #[serde(default)]
    package: Vec<UvPackage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct UvPackage {
    name: String,
    version: Option<String>,
    #[serde(default)]
    source: BTreeMap<String, String>,
    sdist: Option<UvArtifact>,
    #[serde(default)]
    wheels: Vec<UvArtifact>,
    #[serde(default)]
    dependencies: Vec<UvDependency>,
    #[serde(default)]
    optional_dependencies: BTreeMap<String, Vec<UvDependency>>,
    #[serde(default)]
    dev_dependencies: BTreeMap<String, Vec<UvDependency>>,
}

#[derive(Deserialize)]
struct UvArtifact {
    hash: Option<String>,
}

#[derive(Deserialize)]
struct UvDependency {
    name: String,
}

pub fn uv(text: &str) -> Result<Resolution> {
    let lock: UvLock = toml::from_str(text)?;
    let mut resolution = Resolution {
        graph: true,
        ..Resolution::default()
    };
    for package in lock.package {
        let dependencies = package
            .dependencies
            .iter()
            .chain(package.optional_dependencies.values().flatten())
            .chain(package.dev_dependencies.values().flatten())
            .map(|dependency| dependency.name.clone())
            .collect();
        let local = ["editable", "virtual"]
            .iter()
            .any(|kind| package.source.contains_key(*kind));
        let Some(version) = package.version.filter(|_| !local) else {
            resolution.root(&package.name, dependencies);
            continue;
        };
        // A source table has one kind: registry, git, url, path or directory.
        let source = package
            .source
            .iter()
            .next()
            .map(|(kind, location)| format!("{kind}+{location}"));
        let integrity = package
            .sdist
            .and_then(|sdist| sdist.hash)
            .or_else(|| package.wheels.into_iter().find_map(|wheel| wheel.hash));
        resolution.entries.push(Entry {
            key: package.name.clone(),
            name: package.name,
            package: Package::new(version, source, integrity),
            dependencies,
        });
    }
    Ok(resolution)
}

#[derive(Deserialize)]
struct PoetryLock {
    #[serde(default)]
    package: Vec<PoetryPackage>,
}

#[derive(Deserialize)]
struct PoetryPackage {
    name: String,
    version: String,
    category: Option<String>,
    #[serde(default)]
    optional: bool,
    #[serde(default)]
    files: Vec<PoetryFile>,
    source: Option<PoetrySource>,
    #[serde(default)]
    dependencies: BTreeMap<String, IgnoredAny>,
}

#[derive(Deserialize)]
struct PoetryFile {
    file: String,
    hash: String,
}

#[derive(Deserialize)]
struct PoetrySource {
    #[serde(rename = "type")]
    kind: String,
    url: String,
    resolved_reference: Option<String>,
}

pub fn poetry(text: &str) -> Result<Resolution> {
    let lock: PoetryLock = toml::from_str(text)?;
    let mut resolution = Resolution {
        graph: true,
        ..Resolution::default()
    };
    for package in lock.package {
        // Poetry omits the source of the default index.
        let source = package.source.map(|source| {
            let reference = source
                .resolved_reference
                .map_or_else(String::new, |reference| format!("#{reference}"));
            format!("{}+{}{reference}", source.kind, source.url)
        });
        let mut files = package.files;
        files.sort_by(|a, b| {
            (!a.file.ends_with(".tar.gz"), &a.file).cmp(&(!b.file.ends_with(".tar.gz"), &b.file))
        });
        let integrity = files.into_iter().next().map(|file| file.hash);
        let mut selected = Package::new(package.version, source, integrity);
        selected.role = match package.category.as_deref() {
            Some("dev") => Some(Role::Development),
            _ if package.optional => Some(Role::Optional),
            Some(_) => Some(Role::Production),
            None => None,
        };
        let name = normalize_python(&package.name);
        resolution.entries.push(Entry {
            key: name.clone(),
            name,
            package: selected,
            dependencies: package
                .dependencies
                .into_keys()
                .map(|name| normalize_python(&name))
                .collect(),
        });
    }
    Ok(resolution)
}

/// PEP 503 name normalization, so dependency edges meet their entries.
pub(super) fn normalize_python(name: &str) -> String {
    let mut normalized = String::with_capacity(name.len());
    for character in name.chars() {
        if matches!(character, '-' | '_' | '.') {
            if !normalized.ends_with('-') {
                normalized.push('-');
            }
        } else {
            normalized.push(character.to_ascii_lowercase());
        }
    }
    normalized
}

/// Go selections: `go.mod` requirements and replacements, with the
/// module content hashes from `go.sum`. Go records no module graph.
pub fn go(module: &str, sums: Option<&str>) -> Result<Resolution> {
    let mut hashes = BTreeMap::new();
    for (number, line) in sums.unwrap_or_default().lines().enumerate() {
        match line.split_whitespace().collect::<Vec<_>>()[..] {
            [] => {}
            [path, version, hash] => {
                if !version.ends_with("/go.mod") {
                    hashes.insert((path.to_owned(), version.to_owned()), hash.to_owned());
                }
            }
            _ => return Err(format!("go.sum line {} is malformed", number + 1).into()),
        }
    }
    let mut resolution = Resolution::default();
    let mut requirements = Vec::new();
    let mut replacements = BTreeMap::new();
    let mut root = None;
    let mut block: Option<String> = None;
    for (number, raw) in module.lines().enumerate() {
        let (code, comment) = raw.split_once("//").unwrap_or((raw, ""));
        let indirect = comment.split([' ', ';']).any(|word| word == "indirect");
        let mut tokens: Vec<&str> = code.split_whitespace().map(unquote).collect();
        if tokens.is_empty() {
            continue;
        }
        let directive = match (&block, &tokens[..]) {
            (Some(_), [")"]) => {
                block = None;
                continue;
            }
            (Some(directive), _) => directive.clone(),
            (None, [directive, "("]) => {
                block = Some((*directive).to_owned());
                continue;
            }
            (None, _) => tokens.remove(0).to_owned(),
        };
        let malformed = || format!("go.mod line {} is malformed", number + 1);
        match (directive.as_str(), &tokens[..]) {
            ("module", [path]) => root = Some((*path).to_owned()),
            ("require", [path, version]) => {
                requirements.push(((*path).to_owned(), (*version).to_owned(), indirect));
            }
            ("replace", tokens) => {
                let arrow = tokens.iter().position(|token| *token == "=>");
                let (old, new) = tokens.split_at(arrow.ok_or_else(malformed)?);
                let (old, new) = (old, &new[1..]);
                if old.is_empty() || old.len() > 2 || new.is_empty() || new.len() > 2 {
                    return Err(malformed().into());
                }
                replacements.insert(
                    (old[0].to_owned(), old.get(1).map(|v| (*v).to_owned())),
                    (new[0].to_owned(), new.get(1).map(|v| (*v).to_owned())),
                );
            }
            ("module" | "require", _) => return Err(malformed().into()),
            _ => {}
        }
    }
    let root = root.ok_or("go.mod has no module directive")?;
    let mut direct = BTreeSet::new();
    for (path, version, indirect) in requirements {
        let replacement = replacements
            .get(&(path.clone(), Some(version.clone())))
            .or_else(|| replacements.get(&(path.clone(), None)));
        let (source, content) = match replacement {
            Some((target, Some(target_version))) => (
                Some(format!("{target}@{target_version}")),
                Some((target.clone(), target_version.clone())),
            ),
            // A replacement without a version is a local directory.
            Some((target, None)) => (Some(format!("path+{target}")), None),
            None => (None, Some((path.clone(), version.clone()))),
        };
        let integrity = content.and_then(|key| hashes.get(&key).cloned());
        let mut selected = Package::new(version, source, integrity);
        selected.role = Some(if indirect {
            Role::Indirect
        } else {
            direct.insert(path.clone());
            Role::Direct
        });
        resolution.entries.push(Entry {
            key: path.clone(),
            name: path,
            package: selected,
            dependencies: BTreeSet::new(),
        });
    }
    resolution.root(&root, direct);
    Ok(resolution)
}

fn unquote(token: &str) -> &str {
    token
        .strip_prefix('"')
        .and_then(|token| token.strip_suffix('"'))
        .unwrap_or(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_members_are_roots_and_sources_are_kept() {
        let resolution = cargo(
            r#"
version = 4
[[package]]
name = "app"
version = "0.1.0"
dependencies = ["serde 1.0.0", "rand"]

[[package]]
name = "serde"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "abc"
"#,
        )
        .unwrap();
        assert_eq!(
            resolution.roots["app"],
            BTreeSet::from(["serde".into(), "rand".into()])
        );
        let serde = &resolution.entries[0].package;
        assert_eq!(serde.integrity.as_deref(), Some("abc"));
        assert!(serde.source.as_deref().unwrap().starts_with("registry+"));
    }

    #[test]
    fn npm_v1_is_refused_and_v3_roles_are_read() {
        assert!(npm(r#"{"lockfileVersion": 1, "dependencies": {}}"#).is_err());
        let resolution = npm(r#"{"lockfileVersion": 3, "name": "web", "packages": {
            "": {"dependencies": {"a": "^1"}},
            "node_modules/a": {"version": "1.0.0", "dev": true, "hasInstallScript": true},
            "node_modules/a/node_modules/@s/b": {"version": "2.0.0"},
            "node_modules/w": {"resolved": "packages/w", "link": true}
        }}"#)
        .unwrap();
        assert!(resolution.roots.contains_key("web"));
        let names: Vec<_> = resolution.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["a", "@s/b"]);
        assert_eq!(resolution.entries[0].package.role, Some(Role::Development));
        assert!(resolution.entries[0].package.install_script);
    }

    #[test]
    fn go_reads_blocks_replacements_and_sums() {
        let resolution = go(
            "module example.com/app\n\ngo 1.22\n\nrequire (\n\tgolang.org/x/text v0.3.0\n\
             \tgithub.com/a/b v1.0.0 // indirect\n)\n\nreplace github.com/a/b => ../b\n",
            Some("golang.org/x/text v0.3.0 h1:text=\ngolang.org/x/text v0.3.0/go.mod h1:mod=\n"),
        )
        .unwrap();
        let text = &resolution.entries[0].package;
        assert_eq!(text.integrity.as_deref(), Some("h1:text="));
        assert_eq!(text.role, Some(Role::Direct));
        let local = &resolution.entries[1].package;
        assert_eq!(local.source.as_deref(), Some("path+../b"));
        assert_eq!(local.role, Some(Role::Indirect));
        assert!(go("require x\n", None).is_err());
    }

    #[test]
    fn python_locks_normalize_names_and_mark_local_roots() {
        let resolution = uv(r#"
version = 1
[[package]]
name = "app"
version = "0.1.0"
source = { editable = "." }
dependencies = [{ name = "requests" }]

[[package]]
name = "requests"
version = "2.31.0"
source = { registry = "https://pypi.org/simple" }
sdist = { url = "https://x/requests.tar.gz", hash = "sha256:aa" }
"#)
        .unwrap();
        assert!(resolution.roots["app"].contains("requests"));
        let requests = &resolution.entries[0].package;
        assert_eq!(
            requests.source.as_deref(),
            Some("registry+https://pypi.org/simple")
        );
        assert_eq!(requests.integrity.as_deref(), Some("sha256:aa"));
        let resolution = poetry(
            r#"
[[package]]
name = "Typing_Extensions"
version = "4.0.0"
category = "dev"
files = [{ file = "t.whl", hash = "sha256:w" }, { file = "t.tar.gz", hash = "sha256:s" }]
"#,
        )
        .unwrap();
        assert_eq!(resolution.entries[0].name, "typing-extensions");
        assert_eq!(
            resolution.entries[0].package.integrity.as_deref(),
            Some("sha256:s")
        );
    }
}
