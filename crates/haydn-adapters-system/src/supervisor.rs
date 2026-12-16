//! Supervisor adapter: re-executes this binary as a detached `supervise` process.

use crate::pathfs;
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use haydn_core::coordinator::ports::{LaunchError, Supervisor};

/// Spawns `haydn supervise` in its own process group and hands it the one-use token on stdin.
pub struct ProcessSupervisor {
    store: PathBuf,
    backend_args: Vec<OsString>,
    env: Option<(OsString, OsString)>,
    inherit: bool,
}

impl ProcessSupervisor {
    /// `backend_args` must select the same execution backend in the child process.
    /// `env` is the one variable the cleared child environment keeps.
    pub fn new(
        store: &Path,
        backend_args: Vec<OsString>,
        env: Option<(OsString, OsString)>,
    ) -> Self {
        Self {
            store: store.to_owned(),
            backend_args,
            env,
            inherit: false,
        }
    }

    /// Keep the caller's environment, so the host runtime's check sees the developer's.
    pub fn inheriting(mut self) -> Self {
        self.inherit = true;
        self
    }
}

impl Supervisor for ProcessSupervisor {
    fn spawn(&self, run_id: &str, attempt_id: &str, handoff: &str) -> Result<(), LaunchError> {
        let preparation = |error: io::Error| LaunchError::Preparation(error.to_string());
        let executable = std::env::current_exe().map_err(preparation)?;
        let store = pathfs::canonicalize(&self.store).map_err(preparation)?;
        let mut command = Command::new(executable);
        command
            .arg("supervise")
            .arg("--store")
            .arg(store)
            .args(["--run", run_id, "--attempt", attempt_id])
            .args(&self.backend_args);
        if !self.inherit {
            command.env_clear();
        }
        let mut child = command
            .envs(self.env.clone())
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(preparation)?;
        let transfer = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("supervisor input is unavailable"))
            .and_then(|mut stdin| stdin.write_all(handoff.as_bytes()));
        let status = child
            .wait()
            .map_err(|error| LaunchError::Uncertain(error.to_string()))?;
        if let Err(error) = transfer {
            return Err(LaunchError::Uncertain(format!(
                "supervision handoff: {error}"
            )));
        }
        if !status.success() {
            return Err(LaunchError::Uncertain(format!(
                "supervisor ended with {status}"
            )));
        }
        Ok(())
    }
}
