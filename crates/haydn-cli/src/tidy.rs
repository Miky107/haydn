//! Haydn removes what it left on the machine itself (see
//! `haydn_adapters_system::housekeeping`): older releases when a new version
//! starts for the first time, and once a day, in a detached process that stops
//! after a fixed budget, the scratch a killed
//! command left, the artifacts whose retention elapsed and the runner images no
//! open run names. Nothing here asks anything, and a failure is never an error
//! of the command that started it.

use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::SystemTime;

use haydn_adapters_oci as oci;
use haydn_adapters_sqlite::{SqliteRunStore, default_path};
use haydn_adapters_system::{artifacts::FsArtifactStore, config, housekeeping, pathfs, system};
use haydn_core::Result;
use haydn_core::coordinator::{self, ports::RunStore as _};

/// Set to any value to leave the machine alone: the suites use it so a test never
/// starts a pass of its own, and the pass tests clear it.
pub const OFF: &str = "HAYDN_NO_HOUSEKEEPING";

/// The link `install.sh` keeps for `haydn`.
fn link() -> Option<PathBuf> {
    let bin = std::env::var_os("XDG_BIN_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/bin")))?;
    Some(bin.join("haydn"))
}

/// Run at the start of every command: prune the releases when this version starts
/// here for the first time, and begin the daily pass when a day has gone by.
pub fn at_start() {
    if std::env::var_os(OFF).is_some() {
        return;
    }
    let _ = (|| -> Result<()> {
        let data = config::data_dir()?;
        housekeeping::prune_versions(
            &data,
            env!("CARGO_PKG_VERSION"),
            link().as_deref(),
            std::env::current_exe().ok().as_deref(),
        )?;
        let stamp = config::state_dir()?.join("housekeeping");
        if housekeeping::claim(&stamp, SystemTime::now()) {
            drop(
                Command::new(std::env::current_exe()?)
                    .arg("housekeeping")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .process_group(0)
                    .spawn()?,
            );
        }
        Ok(())
    })();
}

/// What a pass removed.
#[derive(serde::Serialize)]
pub struct Report {
    project_keys: usize,
    scratch: Vec<PathBuf>,
    expired_artifacts: usize,
    runner_images: Vec<String>,
}

/// The daily pass. It stops itself after [`housekeeping::BUDGET`], and writes
/// `housekeeping.done` beside the store when it ends, so a caller can wait for it.
pub fn pass() -> Result<Report> {
    let report = run_pass();
    if let Ok(path) = default_path()
        && let Some(state) = path.parent()
    {
        let _ = pathfs::write(state.join("housekeeping.done"), b"");
    }
    report
}

fn run_pass() -> Result<Report> {
    std::thread::spawn(|| {
        std::thread::sleep(housekeeping::BUDGET);
        std::process::exit(0);
    });
    let now = SystemTime::now();
    let data = config::data_dir()?;
    let mut report = Report {
        project_keys: housekeeping::prune_keys(&data, now),
        scratch: Vec::new(),
        expired_artifacts: 0,
        runner_images: Vec::new(),
    };
    let path = default_path()?;
    if let Some(state) = path.parent() {
        report.scratch = housekeeping::sweep_scratch(state, now);
    }
    let store = SqliteRunStore::new(path);
    if !store.exists() {
        return Ok(report);
    }
    let artifacts = FsArtifactStore::beside(store.path())?;
    report.expired_artifacts = coordinator::prune_artifacts(coordinator::Pruning {
        store: &store,
        artifacts: &artifacts,
        clock: &system::SystemClock,
    })?
    .expired
    .len();
    if let Ok(client) = oci::container_client()
        && let Ok(socket) = oci::active_socket(&client)
    {
        let open = coordinator::open_runner_identities(&store)?;
        report.runner_images = oci::prune_runner_images(&client, &socket, &open)?;
    }
    Ok(report)
}
