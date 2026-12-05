//! Reads the operator's own config file, which lives outside every repository.

use crate::pathfs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use haydn_core::Result;
use haydn_core::user_config::UserConfig;

/// `config.toml` in Haydn's directory under the user's config home:
/// `$XDG_CONFIG_HOME/haydn/config.toml`, else `$HOME/.config/haydn/config.toml`.
/// There is no path when neither variable is set, and a config home that is
/// not absolute is an error, as for the run store.
pub fn default_path() -> Result<Option<PathBuf>> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => match home() {
            Some(home) => home.join(".config"),
            None => return Ok(None),
        },
    };
    if !base.is_absolute() {
        return Err("config directory must be absolute".into());
    }
    Ok(Some(base.join("haydn").join("config.toml")))
}

/// Haydn's home: `$XDG_DATA_HOME/haydn`, else `$HOME/.local/share/haydn`. The
/// projects' homes and the operator's memory live under it, outside every
/// repository. A data home that is not absolute is an error.
pub fn data_dir() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_DATA_HOME").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => home()
            .ok_or("HOME is unavailable")?
            .join(".local")
            .join("share"),
    };
    if !base.is_absolute() {
        return Err("data directory must be absolute".into());
    }
    Ok(base.join("haydn"))
}

/// Where the run store lives by default: `$XDG_STATE_HOME/haydn`, else
/// `$HOME/.local/state/haydn`.
pub fn state_dir() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_STATE_HOME").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => home()
            .ok_or("HOME is unavailable")?
            .join(".local")
            .join("state"),
    };
    if !base.is_absolute() {
        return Err("state directory must be absolute".into());
    }
    Ok(base.join("haydn"))
}

/// The user's config, or the empty config when there is no file to read.
pub fn load_default() -> Result<UserConfig> {
    match default_path()? {
        Some(path) => load(&path),
        None => Ok(UserConfig::default()),
    }
}

/// Replace the config at `path` atomically, readable by its owner only.
pub fn write(path: &Path, text: &str) -> Result<()> {
    let parent = path.parent().ok_or("config path has no directory")?;
    pathfs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

/// The user's home directory, when `HOME` names one.
pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// Read and parse the config at `path`. A file that does not exist is the
/// empty config: nothing is signed and no key is trusted until the operator
/// writes one.
pub fn load(path: &Path) -> Result<UserConfig> {
    match pathfs::read_to_string(path) {
        Ok(text) => {
            UserConfig::parse(&text).map_err(|error| format!("{}: {error}", path.display()).into())
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(UserConfig::default()),
        Err(error) => Err(format!("cannot read {}: {error}", path.display()).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_missing_file_is_the_empty_config() {
        let dir = tempfile::tempdir().unwrap();
        let config = load(&dir.path().join("config.toml")).unwrap();
        assert_eq!(config, UserConfig::default());
    }

    #[test]
    fn a_file_is_parsed_and_a_bad_one_names_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "[receipts]\nsigning_key = \"/keys/haydn\"\n").unwrap();
        let config = load(&path).unwrap();
        assert!(config.receipts.signing_key.is_some());
        fs::write(&path, "[receipts]\nsigning_key = \"keys/haydn\"\n").unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(error.starts_with(&path.display().to_string()), "{error}");
        assert!(error.contains("relative"), "{error}");
    }

    #[test]
    fn a_directory_in_place_of_the_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).is_err());
    }
}
