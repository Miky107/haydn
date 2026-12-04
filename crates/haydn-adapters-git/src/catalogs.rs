//! Fetch Git catalogs into a bare cache and read them at one commit.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::time::Duration;

use sha2::Digest;

use haydn_core::catalog::{
    self, CatalogFetcher, Fetched, Snapshot, is_object, validate_reference, validate_url,
};
use haydn_core::{Result, repository::RepositoryView};

use super::{Repository, git_unless, run};

const FETCH_DEADLINE: Duration = Duration::from_secs(120);

/// Git catalogs kept in bare repositories under one cache directory.
pub struct GitCatalogs {
    cache: PathBuf,
}

impl GitCatalogs {
    pub fn new(cache: PathBuf) -> Self {
        Self { cache }
    }
}

impl CatalogFetcher for GitCatalogs {
    fn fetch(&self, url: &str, reference: &str) -> Result<Fetched> {
        validate_url(url)?;
        validate_reference(reference)?;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.cache)?;
        let key = sha2::Sha256::digest(url.as_bytes());
        let name = key[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let root = self.cache.join(format!("{name}.git"));
        if !root.join("HEAD").is_file() {
            let path = root.to_str().ok_or("catalog cache path is not UTF-8")?;
            run(
                &self.cache,
                &["init", "--bare", "--quiet", "--", path],
                &[],
                None,
                4096,
                None,
                FETCH_DEADLINE,
            )?;
        }
        let cached = |revision: &str| -> Result<Option<String>> {
            let revision = format!("{revision}^{{commit}}");
            let output = git_unless(
                &root,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    "--end-of-options",
                    &revision,
                ],
                4096,
                Some(1),
            )?;
            Ok(output.map(|bytes| String::from_utf8_lossy(&bytes).trim().to_owned()))
        };
        let commit = match is_object(reference)
            .then(|| cached(reference))
            .transpose()?
            .flatten()
        {
            Some(commit) => commit,
            None => {
                let args = [
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    "--no-recurse-submodules",
                    "--depth=1",
                    "--end-of-options",
                    url,
                    reference,
                ];
                let environment = passed();
                let environment = environment
                    .iter()
                    .map(|(name, value)| (*name, value.as_os_str()))
                    .collect::<Vec<_>>();
                run(
                    &root,
                    &args,
                    &environment,
                    None,
                    64 * 1024,
                    None,
                    FETCH_DEADLINE,
                )?;
                cached("FETCH_HEAD")?.ok_or("fetch named no commit")?
            }
        };
        let repository = Repository {
            root,
            project: false,
        };
        let tree = repository.tree(&commit)?;
        let mut snapshot = Snapshot::default();
        for entry in repository.entries(&tree)? {
            if entry.is_regular() {
                let bytes = repository.blob(&entry.object, catalog::FILE_LIMIT + 1)?;
                snapshot.insert(&entry.path, bytes)?;
            }
        }
        Ok(Fetched { commit, snapshot })
    }
}

/// The environment of a fetch: HTTPS, SSH and file transports only, checked
/// objects, no prompts, and the home directory and agent socket that
/// private catalogs need for their credentials.
fn passed() -> Vec<(&'static str, OsString)> {
    let mut environment = [
        ("GIT_ALLOW_PROTOCOL", "https:ssh:file"),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_CONFIG_COUNT", "1"),
        ("GIT_CONFIG_KEY_0", "fetch.fsckObjects"),
        ("GIT_CONFIG_VALUE_0", "true"),
    ]
    .map(|(name, value)| (name, OsString::from(value)))
    .to_vec();
    for name in ["HOME", "SSH_AUTH_SOCK"] {
        if let Some(value) = std::env::var_os(name) {
            environment.push((name, value));
        }
    }
    environment
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(directory: &std::path::Path, args: &[&str], input: Option<&str>) -> String {
        use std::io::Write;
        let mut child = Command::new("/usr/bin/git")
            .current_dir(directory)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(input) = input {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        }
        drop(child.stdin.take());
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "git {args:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn a_fetched_catalog_records_its_commit_and_reuses_the_cache() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source");
        fs::create_dir(&source).unwrap();
        git(&source, &["init", "--quiet"], None);
        fs::write(
            source.join("catalog.toml"),
            "schema_version = 1\nname = \"team\"\n",
        )
        .unwrap();
        git(&source, &["add", "catalog.toml"], None);
        let tree = git(&source, &["write-tree"], None);
        let person = "Fixture <fixture@example.invalid> 0 +0000";
        let body = format!("tree {tree}\nauthor {person}\ncommitter {person}\n\nfixture\n");
        let commit = git(
            &source,
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            Some(&body),
        );
        git(&source, &["update-ref", "refs/heads/main", &commit], None);

        let url = format!("file://{}", source.display());
        let fetcher = GitCatalogs::new(directory.path().join("cache"));
        let catalog = catalog::fetch(&fetcher, &url, "main").unwrap();
        assert_eq!(
            catalog.origin,
            catalog::Origin::Git {
                url: url.clone(),
                reference: "main".into(),
                commit: commit.clone(),
                pinned: false,
            }
        );
        assert_eq!(catalog.index.name, "team");
        let fresh = GitCatalogs::new(directory.path().join("fresh"));
        let direct = catalog::fetch(&fresh, &url, &commit).unwrap();
        assert_eq!(direct.digest(), catalog.digest());
        fs::remove_dir_all(&source).unwrap();
        let pinned = catalog::fetch(&fetcher, &url, &commit).unwrap();
        assert_eq!(pinned.digest(), catalog.digest());
        assert!(catalog::fetch(&fetcher, &url, "main").is_err());
    }
}
