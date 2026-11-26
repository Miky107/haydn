use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use haydn_core::{Result, repository::validate_path};

use super::{Language, ROOT};

pub(super) struct Profile {
    pub directory: String,
    pub driver: &'static str,
    pub flags: Vec<String>,
    pub database: Option<String>,
    inputs: Vec<RequiredPath>,
}

enum RequiredPath {
    Directory(String),
    File(String),
}

#[derive(Deserialize)]
struct Entry {
    directory: PathBuf,
    file: PathBuf,
    arguments: Option<Vec<String>>,
    command: Option<String>,
}

impl Profile {
    pub fn isolated(language: Language) -> Self {
        Self {
            directory: String::new(),
            driver: "clang",
            flags: vec![
                "-x".into(),
                language.mode().into(),
                format!("-std={}", language.standard()),
                "-nostdinc".into(),
                "-I".into(),
                ROOT.into(),
            ],
            database: None,
            inputs: Vec::new(),
        }
    }

    pub fn project(
        database: &str,
        text: &str,
        origin: &Path,
        source: &str,
        language: Language,
    ) -> Result<Self> {
        let origin = normalize(origin)?;
        let entries: Vec<Entry> = serde_json::from_str(text)?;
        let mut matches = entries.into_iter().filter_map(|entry| {
            let directory = normalize(&origin.join(&entry.directory)).ok()?;
            let file = rooted(&origin, &directory.join(&entry.file)).ok()?;
            (file == source).then_some((entry, directory))
        });
        let (entry, directory) = matches
            .next()
            .ok_or("compilation database has no entry for the selected file")?;
        if matches.next().is_some() {
            return Err("compilation database has multiple entries for the selected file".into());
        }
        let words = match (entry.arguments, entry.command) {
            (Some(arguments), None) => arguments,
            (None, Some(command)) if !command.chars().any(char::is_control) => {
                shlex::split(&command).ok_or("invalid quoting in the compile command")?
            }
            _ => {
                return Err(
                    "compilation entry requires one arguments vector or command string".into(),
                );
            }
        };
        if words.len() > 256
            || words.iter().any(|word| {
                word.is_empty() || word.len() > 4096 || word.chars().any(char::is_control)
            })
        {
            return Err("invalid or oversized compile arguments".into());
        }
        let (program, arguments) = words.split_first().ok_or("empty compile command")?;
        let driver =
            clang_driver(program).ok_or("compilation entry requires an explicit Clang driver")?;
        let mut profile = Self {
            directory: rooted(&origin, &directory)?,
            driver,
            flags: vec!["-x".into(), language.mode().into()],
            database: Some(database.to_owned()),
            inputs: Vec::new(),
        };
        profile.add_flags(arguments, &origin, &directory, source, language)?;
        Ok(profile)
    }

    fn add_flags(
        &mut self,
        arguments: &[String],
        origin: &Path,
        directory: &Path,
        source: &str,
        language: Language,
    ) -> Result<()> {
        let mut arguments = arguments.iter().map(String::as_str);
        let mut sources = 0;
        while let Some(argument) = arguments.next() {
            match argument {
                "-c" | "-MD" | "-MMD" | "-MP" => {}
                "-o" | "-MF" | "-MT" | "-MQ" => {
                    let output = next_argument(&mut arguments, argument)?;
                    if output != "-" && output.starts_with(['-', '@']) {
                        return Err(format!("invalid compile output for {argument}").into());
                    }
                }
                "-x" => {
                    if next_argument(&mut arguments, argument)? != language.mode() {
                        return Err(
                            "compilation entry disagrees with the selected source language".into(),
                        );
                    }
                }
                "-I" | "-iquote" | "-isystem" | "-include" | "-imacros" => {
                    let path = next_argument(&mut arguments, argument)?;
                    self.add_path(argument, path, origin, directory)?;
                }
                "-D" | "-U" => {
                    let macro_value = next_argument(&mut arguments, argument)?;
                    self.flags.push(macro_flag(argument, macro_value)?);
                }
                "-target" | "--target" => {
                    let target = next_argument(&mut arguments, argument)?;
                    self.flags.push(target_flag(target)?);
                }
                _ if argument.starts_with("-I") => {
                    self.add_path("-I", &argument[2..], origin, directory)?
                }
                _ if argument.starts_with("-D") || argument.starts_with("-U") => {
                    self.flags.push(macro_flag(&argument[..2], &argument[2..])?);
                }
                _ if argument.starts_with("--target=") => {
                    self.flags.push(target_flag(&argument[9..])?)
                }
                _ if supported_flag(argument, language) => self.flags.push(argument.into()),
                _ if !argument.starts_with(['-', '@'])
                    && rooted(origin, &directory.join(argument))
                        .is_ok_and(|path| path == source) =>
                {
                    sources += 1
                }
                _ => return Err(format!("unsupported compile argument {argument:?}").into()),
            }
        }
        if sources != 1 {
            return Err("compile command must contain the selected file exactly once".into());
        }
        Ok(())
    }

    fn add_path(&mut self, flag: &str, value: &str, origin: &Path, directory: &Path) -> Result<()> {
        if value.starts_with(['-', '=']) || value.starts_with('$') {
            return Err(format!("unsupported path form for {flag}").into());
        }
        let path = rooted(origin, &directory.join(value))?;
        self.flags.extend([flag.to_owned(), projected(&path)]);
        self.inputs
            .push(if matches!(flag, "-include" | "-imacros") {
                RequiredPath::File(path)
            } else {
                RequiredPath::Directory(path)
            });
        Ok(())
    }

    pub fn validate_inputs(&self, sources: &BTreeMap<String, String>) -> Result<()> {
        for input in &self.inputs {
            match input {
                RequiredPath::Directory(path)
                    if !sources.keys().any(|source| {
                        Path::new(source)
                            .parent()
                            .is_some_and(|parent| parent.starts_with(path))
                    }) =>
                {
                    return Err(format!(
                        "no selected source covers compile include directory {path:?}"
                    )
                    .into());
                }
                RequiredPath::File(path) if !sources.contains_key(path) => {
                    return Err(format!(
                        "compile input {path:?} is outside the selected source scope"
                    )
                    .into());
                }
                _ => {}
            }
        }
        Ok(())
    }
}

pub(super) fn projected(path: &str) -> String {
    if path.is_empty() {
        ROOT.to_owned()
    } else {
        format!("{ROOT}/{path}")
    }
}

fn normalize(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err("compile root must be an absolute path from the database producer".into());
    }
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::RootDir | Component::Normal(_) => result.push(part),
            Component::CurDir => {}
            Component::ParentDir if result.pop() => {}
            _ => return Err("invalid absolute compile path".into()),
        }
    }
    Ok(result)
}

fn rooted(origin: &Path, path: &Path) -> Result<String> {
    let path = normalize(path)?;
    let relative = path
        .strip_prefix(origin)
        .map_err(|_| "compile path is outside the declared repository root")?;
    let relative = relative.to_str().ok_or("compile path is not UTF-8")?;
    if !relative.is_empty() {
        validate_path(relative)?;
    }
    Ok(relative.to_owned())
}

fn next_argument<'a>(arguments: &mut impl Iterator<Item = &'a str>, flag: &str) -> Result<&'a str> {
    arguments
        .next()
        .ok_or_else(|| format!("compile flag {flag} requires a value").into())
}

fn clang_driver(path: &str) -> Option<&'static str> {
    let name = Path::new(path).file_name()?.to_str()?;
    let name = name
        .rsplit_once('-')
        .filter(|(_, version)| {
            !version.is_empty()
                && version
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'.')
        })
        .map_or(name, |(name, _)| name);
    match name {
        "clang" => Some("clang"),
        "clang++" => Some("clang++"),
        _ => None,
    }
}

fn macro_flag(flag: &str, value: &str) -> Result<String> {
    let (name, _) = value.split_once('=').unwrap_or((value, ""));
    if name.is_empty()
        || !name.bytes().enumerate().all(|(index, byte)| {
            byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
        })
        || (flag == "-U" && name != value)
    {
        return Err(format!("invalid compile macro for {flag}").into());
    }
    Ok(format!("{flag}{value}"))
}

fn target_flag(value: &str) -> Result<String> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    {
        return Err("invalid compile target triple".into());
    }
    Ok(format!("--target={value}"))
}

fn supported_flag(flag: &str, language: Language) -> bool {
    if let Some(standard) = flag.strip_prefix("-std=") {
        return !standard.is_empty()
            && standard
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'+')
            && standard.contains("++") == (language.mode() == "c++");
    }
    if let Some(warning) = flag.strip_prefix("-W") {
        return !warning.is_empty()
            && warning
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-=_".contains(&byte));
    }
    matches!(
        flag,
        "-g" | "-g0"
            | "-g1"
            | "-g2"
            | "-g3"
            | "-O0"
            | "-O1"
            | "-O2"
            | "-O3"
            | "-Og"
            | "-Os"
            | "-Oz"
            | "-fPIC"
            | "-fpic"
            | "-fPIE"
            | "-fpie"
            | "-fexceptions"
            | "-fno-exceptions"
            | "-frtti"
            | "-fno-rtti"
            | "-pthread"
            | "-pedantic"
            | "-pedantic-errors"
            | "-nostdinc"
            | "-nostdinc++"
    )
}
