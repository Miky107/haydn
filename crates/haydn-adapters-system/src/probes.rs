//! Version probes for `haydn doctor`: installed programs on PATH, and a
//! scripted table for reproducible tests.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::process::Command;
use std::time::Duration;

use haydn_core::Result;
use haydn_core::doctor::Toolchains;
use haydn_core::isolation::ContainerProbe;

use crate::process::{Capture, capture};

/// Runs each program found on PATH with the caller's environment, since
/// that environment is what the report describes.
pub struct PathTools {
    path: Option<OsString>,
}

impl PathTools {
    pub fn from_env() -> Self {
        Self {
            path: std::env::var_os("PATH"),
        }
    }
}

impl PathTools {
    fn run(&self, program: &str, args: &[&str]) -> std::result::Result<Capture, String> {
        let path = self.path.as_deref().unwrap_or_default();
        // A host that runs Haydn is found above this process when its
        // directory is not on PATH (ADR 0105).
        let Some(executable) = std::env::split_paths(path)
            .map(|directory| directory.join(program))
            .find(|candidate| candidate.is_file())
            .or_else(|| crate::running::ancestor(program))
        else {
            return Err(format!("{program} is not on PATH"));
        };
        let mut command = Command::new(&executable);
        command.args(args);
        let output = capture(command, Duration::from_secs(20), 64 * 1024, 64 * 1024)
            .map_err(|error| format!("{program} did not run: {error}"))?;
        if output.timed_out {
            return Err(format!("{program} did not answer within 20 seconds"));
        }
        Ok(output)
    }
}

impl Toolchains for PathTools {
    fn version(&self, program: &str, args: &[&str]) -> std::result::Result<String, String> {
        let output = self.run(program, args)?;
        if output.exit_code != Some(0) {
            return Err(format!("{program} exited with {:?}", output.exit_code));
        }
        first_line(&output.stdout.text())
            .or_else(|| first_line(&output.stderr.text()))
            .ok_or_else(|| format!("{program} printed no version"))
    }

    fn resolves(&self, program: &str) -> bool {
        if program.contains('/') {
            return std::path::Path::new(program).is_file();
        }
        let path = self.path.as_deref().unwrap_or_default();
        std::env::split_paths(path).any(|directory| directory.join(program).is_file())
    }

    /// Only the exit status is read: what the program prints about the
    /// sign-in can name accounts or mask tokens, and the report needs neither.
    fn signed_in(&self, program: &str, args: &[&str]) -> std::result::Result<(), String> {
        match self.run(program, args)?.exit_code {
            Some(0) => Ok(()),
            _ => Err(format!("{program} reports no valid sign-in")),
        }
    }
}

fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// Versions read from a script such as `git=git version 2.45;node=v22.1.0`.
/// A program the script omits is absent; `docker` or `podman` in the
/// script makes the container runtime respond. An entry such as
/// `gh:login=ok` signs the program in; any other value is why it is not.
pub struct Scripted(BTreeMap<String, String>);

impl Scripted {
    pub fn parse(script: &str) -> Result<Self> {
        script
            .split(';')
            .filter(|entry| !entry.trim().is_empty())
            .map(|entry| match entry.split_once('=') {
                Some((program, version)) => {
                    Ok((program.trim().to_owned(), version.trim().to_owned()))
                }
                None => Err(format!("probe entry {entry:?} lacks PROGRAM=VERSION").into()),
            })
            .collect::<Result<_>>()
            .map(Self)
    }
}

impl Toolchains for Scripted {
    fn version(&self, program: &str, _: &[&str]) -> std::result::Result<String, String> {
        self.0
            .get(program)
            .cloned()
            .ok_or_else(|| format!("{program} is not on PATH"))
    }

    fn resolves(&self, program: &str) -> bool {
        self.0.contains_key(program)
    }

    fn signed_in(&self, program: &str, _: &[&str]) -> std::result::Result<(), String> {
        match self.0.get(&format!("{program}:login")).map(String::as_str) {
            Some("ok") => Ok(()),
            Some(reason) => Err(reason.to_owned()),
            None => Err(format!("{program} reports no valid sign-in")),
        }
    }
}

impl ContainerProbe for Scripted {
    fn respond(&self) -> std::result::Result<(), String> {
        if self.0.contains_key("docker") || self.0.contains_key("podman") {
            Ok(())
        } else {
            Err("neither docker nor podman responded on PATH".to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_answers_only_for_its_programs() -> Result<()> {
        let probes = Scripted::parse("git=git version 2.45.0; node=v22.1.0")?;
        assert_eq!(probes.version("node", &[]), Ok("v22.1.0".to_owned()));
        assert!(probes.version("go", &[]).is_err());
        assert!(probes.respond().is_err());
        assert!(Scripted::parse("git").is_err());
        Ok(())
    }

    #[test]
    fn a_script_signs_a_program_in_only_when_it_says_so() -> Result<()> {
        let probes = Scripted::parse("gh=gh version 2.60.0;gh:login=ok;hub:login=expired")?;
        assert_eq!(probes.signed_in("gh", &[]), Ok(()));
        assert_eq!(probes.signed_in("hub", &[]), Err("expired".to_owned()));
        assert!(probes.signed_in("glab", &[]).is_err());
        Ok(())
    }

    #[test]
    fn a_program_off_path_is_absent() {
        let tools = PathTools {
            path: Some(OsString::from("/nonexistent")),
        };
        assert_eq!(
            tools.version("git", &["--version"]),
            Err("git is not on PATH".to_owned())
        );
    }
}
