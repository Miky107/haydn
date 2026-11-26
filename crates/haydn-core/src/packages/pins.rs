//! Pinned Python requirements and Julia manifests.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use super::Package;
use super::lockfiles::{Entry, Resolution, normalize_python};
use crate::Result;

/// A `requirements*.txt` file read as pins: each `name==version`
/// requirement is a selection. It records no dependency edges, and the
/// requirements that pin nothing are kept as unpinned.
pub fn requirements(text: &str) -> Result<Resolution> {
    let mut resolution = Resolution::default();
    let mut logical = String::new();
    for line in text.lines() {
        let code = match line.find('#') {
            Some(0) => "",
            Some(index) if line[..index].ends_with(char::is_whitespace) => &line[..index],
            _ => line,
        };
        if let Some(head) = code.trim_end().strip_suffix('\\') {
            logical.push_str(head);
            logical.push(' ');
            continue;
        }
        logical.push_str(code);
        let requirement = std::mem::take(&mut logical);
        if let Some(entry) = requirement_line(&requirement, &mut resolution.unpinned) {
            resolution.entries.push(entry);
        }
    }
    if let Some(entry) = requirement_line(&logical, &mut resolution.unpinned) {
        resolution.entries.push(entry);
    }
    Ok(resolution)
}

fn requirement_line(line: &str, unpinned: &mut Vec<String>) -> Option<Entry> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('-') {
        return None;
    }
    let mut integrity = None;
    let mut words = Vec::new();
    for word in line.split_whitespace() {
        if let Some(hash) = word.strip_prefix("--hash=") {
            integrity.get_or_insert_with(|| hash.to_owned());
        } else if !word.starts_with('-') {
            words.push(word);
        }
    }
    let words = words.join(" ");
    let requirement = words
        .split_once(';')
        .map_or(&*words, |(requirement, _)| requirement);
    let specifier: String = requirement.split_whitespace().collect();
    let end = specifier
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .unwrap_or(specifier.len());
    let (name, rest) = specifier.split_at(end);
    let rest = match rest.strip_prefix('[') {
        Some(extras) => extras.split_once(']').map_or("", |(_, rest)| rest),
        None => rest,
    };
    let version = rest
        .strip_prefix("==")
        .filter(|version| !version.starts_with('='))
        .filter(|version| {
            !version.is_empty() && !version.contains([',', '*', '<', '>', '!', '~', '='])
        });
    let Some(version) = version.filter(|_| !name.is_empty()) else {
        unpinned.push(requirement.trim().to_owned());
        return None;
    };
    let name = normalize_python(name);
    Some(Entry {
        key: name.clone(),
        name,
        package: Package::new(version.to_owned(), None, integrity),
        dependencies: BTreeSet::new(),
    })
}

#[derive(Deserialize)]
struct JuliaManifest {
    manifest_format: Option<String>,
    #[serde(default)]
    deps: BTreeMap<String, Vec<JuliaPackage>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct JuliaPackage {
    version: Option<String>,
    git_tree_sha1: Option<String>,
    path: Option<String>,
    repo_url: Option<String>,
    repo_rev: Option<String>,
    #[serde(default)]
    deps: JuliaDeps,
}

/// Dependencies by name, or by name to UUID where names repeat.
#[derive(Deserialize)]
#[serde(untagged)]
enum JuliaDeps {
    Names(Vec<String>),
    Uuids(BTreeMap<String, String>),
}

impl Default for JuliaDeps {
    fn default() -> Self {
        Self::Names(Vec::new())
    }
}

impl JuliaDeps {
    fn names(self) -> BTreeSet<String> {
        match self {
            Self::Names(names) => names.into_iter().collect(),
            Self::Uuids(uuids) => uuids.into_keys().collect(),
        }
    }
}

#[derive(Deserialize)]
struct JuliaProject {
    name: Option<String>,
    #[serde(default)]
    deps: BTreeMap<String, String>,
}

/// A Julia `Manifest.toml` in format 2, rooted at the `Project.toml`
/// beside it. Standard libraries without a version ship with Julia and
/// are not selections; developed packages without one are roots.
pub fn julia(text: &str, project: Option<&str>) -> Result<Resolution> {
    let manifest: JuliaManifest = toml::from_str(text)?;
    match manifest.manifest_format.as_deref() {
        Some(format) if format.starts_with("2.") => {}
        _ => return Err("only manifest format 2 records its packages under deps".into()),
    }
    let mut resolution = Resolution {
        graph: true,
        ..Resolution::default()
    };
    if let Some(project) = project {
        let project: JuliaProject = toml::from_str(project)?;
        let name = project.name.unwrap_or_else(|| "Project.toml".to_owned());
        resolution.root(&name, project.deps.into_keys());
    }
    for (name, packages) in manifest.deps {
        for package in packages {
            let dependencies = package.deps.names();
            let Some(version) = package.version else {
                if package.path.is_some() {
                    resolution.root(&name, dependencies);
                }
                continue;
            };
            let source = match (package.repo_url, package.path) {
                (Some(url), _) => Some(match package.repo_rev {
                    Some(revision) => format!("git+{url}#{revision}"),
                    None => format!("git+{url}"),
                }),
                (None, Some(path)) => Some(format!("path+{path}")),
                (None, None) => None,
            };
            resolution.entries.push(Entry {
                key: name.clone(),
                name: name.clone(),
                package: Package::new(version, source, package.git_tree_sha1),
                dependencies,
            });
        }
    }
    Ok(resolution)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requirements_read_pins_hashes_and_keep_the_rest_unpinned() {
        let resolution = requirements(
            "# compiled\nFlask[async]==3.0.0 \\\n    --hash=sha256:aa \\\n    --hash=sha256:bb\n\
             numpy==1.26.4 ; python_version >= \"3.9\"  # via app\n-r base.txt\n\
             requests>=2\nidna==3.*\nlocal @ file:///x\n",
        )
        .unwrap();
        let pins: Vec<_> = resolution
            .entries
            .iter()
            .map(|entry| (entry.name.as_str(), entry.package.version.as_str()))
            .collect();
        assert_eq!(pins, [("flask", "3.0.0"), ("numpy", "1.26.4")]);
        assert_eq!(
            resolution.entries[0].package.integrity.as_deref(),
            Some("sha256:aa")
        );
        assert_eq!(
            resolution.unpinned,
            ["requests>=2", "idna==3.*", "local @ file:///x"]
        );
        assert!(!resolution.graph);
    }

    #[test]
    fn julia_reads_format_two_with_project_roots() {
        let manifest = r#"
julia_version = "1.11.1"
manifest_format = "2.0"

[[deps.JSON]]
deps = ["Dates", "Parsers"]
git-tree-sha1 = "abc"
uuid = "682c06a0-de6a-54ab-a142-c8b1cf79cde6"
version = "0.21.4"

[[deps.Parsers]]
deps = { Dates = "ade2ca70-3891-5945-98fb-dc099432e06a" }
repo-url = "https://github.com/JuliaData/Parsers.jl"
repo-rev = "main"
uuid = "69de0a69-1ddd-5017-9359-2bf0b02dc9f0"
version = "2.8.1"

[[deps.Dates]]
uuid = "ade2ca70-3891-5945-98fb-dc099432e06a"
"#;
        let resolution =
            julia(manifest, Some("name = \"App\"\n[deps]\nJSON = \"682c\"\n")).unwrap();
        assert_eq!(resolution.roots["App"], BTreeSet::from(["JSON".into()]));
        let names: Vec<_> = resolution.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["JSON", "Parsers"]);
        assert_eq!(
            resolution.entries[0].package.integrity.as_deref(),
            Some("abc")
        );
        assert_eq!(
            resolution.entries[1].package.source.as_deref(),
            Some("git+https://github.com/JuliaData/Parsers.jl#main")
        );
        assert!(resolution.entries[1].dependencies.contains("Dates"));
        assert!(julia("[[JSON]]\nversion = \"0.21.4\"\n", None).is_err());
    }
}
