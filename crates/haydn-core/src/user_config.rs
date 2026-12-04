//! The operator's own settings, kept outside every repository.
//!
//! The file is `config.toml` in Haydn's directory under the user's config
//! home. Nothing a repository ships can set it, which is why receipt keys
//! and trust live here and not in the repository's policy. This module
//! parses and checks the text; the composition root reads the file.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Result;

/// The parsed `config.toml`. Every table and key is optional; an unknown
/// one is an error, so a misspelled trust setting cannot pass unnoticed.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserConfig {
    #[serde(default)]
    pub receipts: ReceiptSettings,
    #[serde(default)]
    pub runner: RunnerSettings,
    /// The `[automation]` table: `manual` brings back a confirmation.
    #[serde(default)]
    pub automation: crate::automation::Automation,
    /// The `[memory]` table: budgets, lifetime and caps for notes (ADR 0096).
    #[serde(default)]
    pub memory: crate::memory::Policy,
    /// The `[egress]` table: model tools, scanners and allow markers the
    /// operator adds to what a repository declares (ADR 0101).
    #[serde(default)]
    pub egress: crate::egress::EgressPolicy,
    /// The `[redact]` table: patterns the operator adds.
    #[serde(default)]
    pub redact: crate::redact::RedactPolicy,
}

/// The `[runner]` table: the verification runner the operator uses, so
/// that approving needs no runner flags.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RunnerSettings {
    /// The container client executable.
    #[serde(
        default,
        rename = "container_client",
        alias = "docker_bin",
        skip_serializing_if = "Option::is_none"
    )]
    pub docker_bin: Option<PathBuf>,
    /// The local Unix socket the client connects to.
    #[serde(
        default,
        rename = "container_socket",
        alias = "docker_socket",
        skip_serializing_if = "Option::is_none"
    )]
    pub docker_socket: Option<PathBuf>,
    /// The runner image, as a full `sha256:` image ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Directories a host process searches before the system ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<PathBuf>,
    /// Settings for one repository, replacing the image or directories above.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repository: Vec<RepositoryRunner>,
}

/// One `[[runner.repository]]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryRunner {
    /// The entry applies to this directory and everything under it.
    pub root: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<PathBuf>,
}

/// The settings that apply to one repository.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RunnerChoice {
    /// The client, socket and image, when all three are set.
    pub container: Option<(PathBuf, PathBuf, String)>,
    pub toolchain: Vec<PathBuf>,
}

impl RunnerSettings {
    /// What applies to `repository`: the innermost matching entry over
    /// the defaults.
    pub fn choose(&self, repository: &Path) -> RunnerChoice {
        let entry = self
            .repository
            .iter()
            .filter(|entry| repository.starts_with(&entry.root))
            .max_by_key(|entry| entry.root.components().count());
        let image = entry
            .and_then(|entry| entry.image.clone())
            .or_else(|| self.image.clone());
        let toolchain = entry
            .map(|entry| &entry.path)
            .filter(|path| !path.is_empty())
            .unwrap_or(&self.path)
            .clone();
        RunnerChoice {
            container: match (&self.docker_bin, &self.docker_socket, image) {
                (Some(bin), Some(socket), Some(image)) => {
                    Some((bin.clone(), socket.clone(), image))
                }
                _ => None,
            },
            toolchain,
        }
    }

    fn validate(&self) -> std::result::Result<(), String> {
        let paths = self
            .docker_bin
            .iter()
            .chain(&self.docker_socket)
            .chain(&self.path)
            .chain(
                self.repository
                    .iter()
                    .flat_map(|entry| std::iter::once(&entry.root).chain(&entry.path)),
            );
        for path in paths {
            if !path.is_absolute() {
                return Err(format!("runner path {path:?} must be absolute"));
            }
        }
        Ok(())
    }
}

/// The `[receipts]` table.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceiptSettings {
    /// The SSH key that signs exported receipts: a private key file, or
    /// the public key file of a key held by `ssh-agent`.
    pub signing_key: Option<Location>,
    /// The allowed-signers file naming the keys `receipt verify` trusts.
    pub allowed_signers: Option<Location>,
}

impl UserConfig {
    pub fn parse(text: &str) -> Result<Self> {
        let invalid = |error: String| format!("invalid Haydn user config: {error}");
        let config: Self = toml::from_str(text).map_err(|error| invalid(error.to_string()))?;
        config.runner.validate().map_err(invalid)?;
        Ok(config)
    }

    /// `text` with its `[runner]` table replaced by `runner`. A file with
    /// comments is refused, because rewriting it would drop them.
    pub fn with_runner(text: &str, runner: &RunnerSettings) -> Result<String> {
        Self::parse(text)?;
        if text.lines().any(|line| line.trim_start().starts_with('#')) {
            return Err(
                "the user config has comments, which a rewrite would drop; edit its [runner] table by hand"
                    .into(),
            );
        }
        runner.validate()?;
        let mut table: toml::Table = toml::from_str(text)?;
        table.insert("runner".to_owned(), toml::Value::try_from(runner)?);
        Ok(toml::to_string(&table)?)
    }
}

/// A path the config names. It is absolute, or begins with `~/` and so
/// sits under the home directory; a relative path is refused because it
/// would mean a different file in every working directory.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub enum Location {
    Absolute(PathBuf),
    /// The part after `~/`.
    Home(PathBuf),
}

impl TryFrom<String> for Location {
    type Error = String;

    fn try_from(text: String) -> std::result::Result<Self, String> {
        if text == "~" {
            return Err("name a file under the home directory, as ~/path".into());
        }
        if let Some(rest) = text.strip_prefix("~/") {
            let rest = PathBuf::from(rest);
            return match rest.components().next() {
                Some(Component::Normal(_)) => Ok(Self::Home(rest)),
                _ => Err(format!(
                    "{text:?} does not name a file under the home directory"
                )),
            };
        }
        let path = PathBuf::from(&text);
        if path.is_absolute() {
            Ok(Self::Absolute(path))
        } else {
            Err(format!(
                "{text:?} is relative; use an absolute path or one that begins with ~/"
            ))
        }
    }
}

impl Location {
    /// The path this names, given the user's home directory.
    pub fn resolve(&self, home: Option<&Path>) -> Result<PathBuf> {
        match self {
            Self::Absolute(path) => Ok(path.clone()),
            Self::Home(rest) => {
                let home = home
                    .filter(|home| home.is_absolute())
                    .ok_or("a ~/ path in the user config needs an absolute HOME")?;
                Ok(home.join(rest))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_config_sets_nothing() {
        assert_eq!(UserConfig::parse("").unwrap(), UserConfig::default());
        assert_eq!(
            UserConfig::parse("[receipts]")
                .unwrap()
                .receipts
                .signing_key,
            None
        );
    }

    #[test]
    fn receipt_paths_are_absolute_or_under_home() {
        let config = UserConfig::parse(
            "[receipts]\nsigning_key = \"~/.ssh/haydn\"\nallowed_signers = \"/etc/haydn/signers\"\n",
        )
        .unwrap();
        let key = config.receipts.signing_key.unwrap();
        assert_eq!(key, Location::Home(PathBuf::from(".ssh/haydn")));
        assert_eq!(
            key.resolve(Some(Path::new("/home/me"))).unwrap(),
            PathBuf::from("/home/me/.ssh/haydn")
        );
        assert_eq!(
            config
                .receipts
                .allowed_signers
                .unwrap()
                .resolve(None)
                .unwrap(),
            PathBuf::from("/etc/haydn/signers")
        );
        assert!(key.resolve(None).is_err());
        assert!(key.resolve(Some(Path::new("relative"))).is_err());
    }

    #[test]
    fn the_innermost_repository_entry_replaces_the_default_runner() {
        let config = UserConfig::parse(
            "[runner]\ndocker_bin = \"/bin/docker\"\ndocker_socket = \"/run/docker.sock\"\nimage = \"sha256:base\"\npath = [\"/tools\"]\n[[runner.repository]]\nroot = \"/work\"\nimage = \"sha256:work\"\n[[runner.repository]]\nroot = \"/work/app\"\npath = [\"/node\"]\n",
        )
        .unwrap();
        let app = config.runner.choose(Path::new("/work/app"));
        assert_eq!(app.container.unwrap().2, "sha256:base");
        assert_eq!(app.toolchain, [PathBuf::from("/node")]);
        let other = config.runner.choose(Path::new("/work/lib"));
        assert_eq!(other.container.unwrap().2, "sha256:work");
        assert_eq!(other.toolchain, [PathBuf::from("/tools")]);
        assert!(UserConfig::parse("[runner]\npath = [\"bin\"]\n").is_err());
    }

    #[test]
    fn the_runner_table_is_replaced_and_the_rest_kept() {
        let runner = RunnerSettings {
            path: vec!["/tools".into()],
            ..RunnerSettings::default()
        };
        let text = UserConfig::with_runner(
            "[receipts]\nsigning_key = \"/key\"\n[runner]\npath = [\"/old\"]\n",
            &runner,
        )
        .unwrap();
        let config = UserConfig::parse(&text).unwrap();
        assert_eq!(config.runner, runner);
        assert!(config.receipts.signing_key.is_some());
        assert!(UserConfig::with_runner("# mine\n", &runner).is_err());
    }

    #[test]
    fn relative_paths_and_unknown_keys_are_refused() {
        for text in [
            "[receipts]\nsigning_key = \"keys/haydn\"\n",
            "[receipts]\nsigning_key = \"./haydn\"\n",
            "[receipts]\nsigning_key = \"~\"\n",
            "[receipts]\nsigning_key = \"~/\"\n",
            "[receipts]\nsigning_key = \"~user/haydn\"\n",
            "[receipts]\nallowed_signer = \"/etc/signers\"\n",
            "[receipt]\nsigning_key = \"/k\"\n",
            "[receipts]\nsigning_key = 1\n",
        ] {
            let error = UserConfig::parse(text).unwrap_err().to_string();
            assert!(
                error.starts_with("invalid Haydn user config"),
                "{text}: {error}"
            );
        }
    }
}
