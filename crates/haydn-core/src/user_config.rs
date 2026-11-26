//! The operator's own settings, kept outside every repository.
//!
//! The file is `config.toml` in Haydn's directory under the user's config
//! home. Nothing a repository ships can set it, which is why receipt keys
//! and trust live here and not in the repository's policy. This module
//! parses and checks the text; the composition root reads the file.

use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use crate::Result;

/// The parsed `config.toml`. Every table and key is optional; an unknown
/// one is an error, so a misspelled trust setting cannot pass unnoticed.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserConfig {
    #[serde(default)]
    pub receipts: ReceiptSettings,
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
        toml::from_str(text).map_err(|error| format!("invalid Haydn user config: {error}").into())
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
