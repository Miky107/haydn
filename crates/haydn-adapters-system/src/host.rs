//! Execution adapter that runs an approved attempt as a host process.
//!
//! The command runs in the scratch checkout the coordinator staged, never in the working tree,
//! in its own process group, with a scrubbed environment and the same deadline as a container.
//! It is held to the verifier's limits and kept off the network as far as the platform allows,
//! and the observation says which controls were enforced. Its state lives in a directory beside
//! the run store so any later invocation can observe it.

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use haydn_core::Result;
use haydn_core::coordinator::ports::{ExecutionBackend, Observation, RunnerOptions};
use haydn_core::honest::HangWatch;
use haydn_core::isolation::{Enforcement, Isolation, Limits};
use haydn_core::output::Output;

use crate::confine;

/// The runner identity an approval records for a host process.
pub const IDENTITY: &str = "process:host";
/// System tools win; Homebrew on Apple silicon holds node, python and go.
const PATH: &str = "/usr/local/bin:/usr/bin:/bin:/opt/homebrew/bin";
const LOG_LIMIT: u64 = 256 * 1024;
/// Records the command's exit status once it ends, atomically.
const WRAPPER: &str = "d=$1; shift; \"$@\"; s=$?; printf %s \"$s\" > \"$d/exit.tmp\" && mv \"$d/exit.tmp\" \"$d/exit\"";

pub struct ProcessBackend {
    root: PathBuf,
    deadline: Duration,
    /// Directories searched before the system ones.
    toolchain: Vec<PathBuf>,
}

impl ProcessBackend {
    pub fn beside(store: &Path) -> Result<Self> {
        let parent = store
            .parent()
            .ok_or("store path requires a containing directory")?;
        Ok(Self {
            root: parent.join("executions"),
            deadline: Duration::from_secs(60),
            toolchain: Vec::new(),
        })
    }

    /// Search these directories before the system ones, so a verifier
    /// finds a toolchain the operator named. They become part of the
    /// runner identity an approval records.
    pub fn with_toolchain(mut self, directories: Vec<PathBuf>) -> Result<Self> {
        for directory in &directories {
            let usable = directory.to_str().is_some_and(|text| {
                directory.is_absolute()
                    && !text.contains(':')
                    && !text.chars().any(char::is_control)
            });
            if !usable {
                return Err(format!(
                    "toolchain directory {directory:?} must be an absolute UTF-8 path without ':'"
                )
                .into());
            }
        }
        self.toolchain = directories;
        Ok(self)
    }

    /// A run's declared time limit, else the backend's.
    fn limit_of(&self, limits: &Limits) -> Duration {
        limits
            .timeout_seconds
            .map_or(self.deadline, |seconds| Duration::from_secs(seconds.into()))
    }

    fn path(&self) -> String {
        let mut path = joined(&self.toolchain);
        if !path.is_empty() {
            path.push(':');
        }
        path.push_str(PATH);
        path
    }

    /// Whether `program` names an executable the process would find: a path
    /// relative to the checkout, or a name on the search path.
    fn executable(&self, program: &str, checkout: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        let runnable = |path: &Path| {
            fs::metadata(path).is_ok_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
        };
        if program.contains('/') {
            let path = Path::new(program);
            return runnable(&if path.is_absolute() {
                path.to_owned()
            } else {
                checkout.join(path)
            });
        }
        self.path()
            .split(':')
            .any(|directory| runnable(&Path::new(directory).join(program)))
    }

    fn directory(&self, id: &str) -> Result<PathBuf> {
        let parsed = uuid::Uuid::parse_str(id).map_err(|_| "invalid recorded process ID")?;
        if parsed.hyphenated().to_string() != id {
            return Err("invalid recorded process ID".into());
        }
        Ok(self.root.join(id))
    }
}

fn read_text(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn bounded(path: &Path) -> Result<Output> {
    let file = File::open(path)?;
    let length = file.metadata()?.len();
    let mut bytes = Vec::new();
    file.take(LOG_LIMIT).read_to_end(&mut bytes)?;
    Ok(Output {
        bytes,
        truncated: length > LOG_LIMIT,
    })
}

/// What `start` recorded; absent when the execution predates the record or it cannot be read.
fn enforcement(directory: &Path) -> Option<Enforcement> {
    serde_json::from_slice(&fs::read(directory.join("enforcement.json")).ok()?).ok()
}

fn kill_group(pid: &str) -> Result<()> {
    signal_group(pid, "KILL")
}

fn signal_group(pid: &str, signal: &str) -> Result<()> {
    let pid: u32 = pid
        .trim()
        .parse()
        .map_err(|_| "invalid recorded process group")?;
    Command::new("/bin/kill")
        .args([&format!("-{signal}"), "--", &format!("-{pid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    Ok(())
}

/// How long a hung process group gets to end after TERM before KILL.
const GRACE: Duration = Duration::from_secs(5);
/// How often the hang rule samples.
const SAMPLE: Duration = Duration::from_secs(1);

/// The CPU milliseconds the processes of group `pgid` have used, from `ps`.
fn group_cpu_ms(pgid: u32) -> Option<u64> {
    let listing = Command::new("/bin/ps")
        .args(["-A", "-o", "pgid=", "-o", "cputime="])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&listing.stdout);
    let mut total = 0;
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        if fields.next().and_then(|field| field.parse::<u32>().ok()) == Some(pgid) {
            total += fields.next().and_then(cpu_ms)?;
        }
    }
    Some(total)
}

/// `[[dd-]hh:]mm:ss[.cc]` as milliseconds.
fn cpu_ms(text: &str) -> Option<u64> {
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, text),
    };
    let mut seconds = 0.0_f64;
    for part in clock.split(':') {
        seconds = seconds * 60.0 + part.parse::<f64>().ok()?;
    }
    Some((((days as f64) * 86_400.0 + seconds) * 1000.0) as u64)
}

fn output_len(directory: &Path) -> u64 {
    ["stdout", "stderr"]
        .iter()
        .filter_map(|name| fs::metadata(directory.join(name)).ok())
        .map(|metadata| metadata.len())
        .sum()
}

impl ExecutionBackend for ProcessBackend {
    fn identity(&self) -> String {
        if self.toolchain.is_empty() {
            IDENTITY.to_owned()
        } else {
            format!("{IDENTITY}+{}", joined(&self.toolchain))
        }
    }

    fn isolation(&self) -> Isolation {
        Isolation::Process
    }

    fn search_path(&self) -> Option<String> {
        Some(self.path())
    }

    fn create(
        &self,
        attempt: &str,
        snapshot: &Path,
        input: Option<&Path>,
        argv: &[String],
        limits: &Limits,
    ) -> Result<String> {
        if argv.is_empty() || argv.iter().any(|argument| argument.contains('\0')) {
            return Err("invalid verifier command".into());
        }
        // The runner knows whether the command can be executed at all; a
        // missing binary is the environment's fault, certainly (ADR 0092).
        if !self.executable(&argv[0], snapshot) {
            return Err(format!(
                "the command {:?} was not found or is not executable",
                argv[0]
            )
            .into());
        }
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.root)?;
        let id = uuid::Uuid::new_v4().hyphenated().to_string();
        let directory = self.root.join(&id);
        fs::DirBuilder::new().mode(0o700).create(&directory)?;
        for name in ["home", "tmp"] {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(directory.join(name))?;
        }
        fs::write(directory.join("attempt"), attempt)?;
        fs::write(directory.join("snapshot"), snapshot.as_os_str().as_bytes())?;
        if let Some(input) = input {
            fs::write(directory.join("input"), input.as_os_str().as_bytes())?;
        }
        fs::write(directory.join("argv"), argv.join("\0"))?;
        fs::write(directory.join("limits.json"), serde_json::to_vec(limits)?)?;
        Ok(id)
    }

    fn start(&self, id: &str) -> Result<()> {
        let directory = self.directory(id)?;
        let argv = fs::read_to_string(directory.join("argv"))?;
        let snapshot = PathBuf::from(std::ffi::OsStr::from_bytes(&fs::read(
            directory.join("snapshot"),
        )?));
        // An execution created before limits were recorded gets the defaults.
        let limits = match fs::read(directory.join("limits.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Limits::DEFAULT,
            Err(error) => return Err(error.into()),
        };
        let plan = confine::plan(&limits, self.limit_of(&limits));
        fs::write(
            directory.join("enforcement.json"),
            serde_json::to_vec(&plan.enforcement)?,
        )?;
        let mut command = match plan.jail.split_first() {
            Some((program, arguments)) => {
                let mut jailed = Command::new(program);
                jailed.args(arguments).arg("/bin/sh");
                jailed
            }
            None => Command::new("/bin/sh"),
        };
        command
            .arg("-c")
            .arg(WRAPPER)
            .arg("sh")
            .arg(&directory)
            .args(argv.split('\0'))
            .env_clear()
            .env("PATH", self.path())
            .env("HOME", directory.join("home"))
            .env("TMPDIR", directory.join("tmp"))
            .env("LANG", "C")
            .current_dir(snapshot)
            .stdin(Stdio::null())
            .stdout(File::create(directory.join("stdout"))?)
            .stderr(File::create(directory.join("stderr"))?)
            .process_group(0);
        if let Ok(input) = fs::read(directory.join("input")) {
            command.env("HAYDN_INPUT", std::ffi::OsStr::from_bytes(&input));
        }
        confine::limit_child(&mut command, plan.rlimits);
        let child = command.spawn()?;
        fs::write(directory.join("pid"), child.id().to_string())?;
        Ok(())
    }

    fn wait_for_deadline(&self, id: &str) -> Result<bool> {
        let directory = self.directory(id)?;
        let deadline = match fs::read(directory.join("limits.json")) {
            Ok(bytes) => self.limit_of(&serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.deadline,
            Err(error) => return Err(error.into()),
        };
        let policy = match fs::read(directory.join("limits.json")) {
            Ok(bytes) => serde_json::from_slice::<Limits>(&bytes)?.hang_policy(),
            Err(_) => Limits::DEFAULT.hang_policy(),
        };
        let pgid: Option<u32> =
            read_text(&directory.join("pid"))?.and_then(|pid| pid.trim().parse().ok());
        let mut watch = HangWatch::new(policy);
        let exit = directory.join("exit");
        let start = Instant::now();
        let mut sampled = Instant::now();
        while !exit.exists() {
            if start.elapsed() >= deadline {
                return Ok(true);
            }
            if sampled.elapsed() >= SAMPLE {
                sampled = Instant::now();
                let cpu = pgid.and_then(group_cpu_ms).unwrap_or(0);
                let now = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                if watch.sample(now, output_len(&directory), cpu) {
                    fs::write(directory.join("hung"), "")?;
                    return Ok(true);
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(false)
    }

    fn hung(&self, id: &str) -> Result<bool> {
        Ok(self.directory(id)?.join("hung").exists())
    }

    fn stop_after_timeout(&self, id: &str) -> Result<()> {
        let directory = self.directory(id)?;
        let pid = read_text(&directory.join("pid"))?.ok_or("the process was not started")?;
        if directory.join("hung").exists() {
            // A hung process gets to clean up before it is killed.
            signal_group(&pid, "TERM")?;
            let waited = Instant::now();
            while waited.elapsed() < GRACE && !directory.join("exit").exists() {
                thread::sleep(Duration::from_millis(50));
            }
        }
        kill_group(&pid)?;
        let killed = directory.join("exit.killed");
        fs::write(&killed, "137")?;
        // Keeps the status the command recorded if it ended first.
        match fs::hard_link(&killed, directory.join("exit")) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error.into()),
            _ => Ok(()),
        }
    }

    fn observe(&self, id: &str, attempt: &str) -> Result<Observation> {
        let directory = self.directory(id)?;
        if read_text(&directory.join("attempt"))?.as_deref() != Some(attempt) {
            return Err("process observation does not match the recorded attempt".into());
        }
        let Some(status) = read_text(&directory.join("exit"))? else {
            let state = if directory.join("pid").exists() {
                "running"
            } else {
                "created"
            };
            return Ok(Observation::Pending(format!("process status: {state}")));
        };
        let exit_code = status
            .trim()
            .parse()
            .map_err(|_| "invalid recorded process exit status")?;
        let logs = bounded(&directory.join("stdout"))
            .and_then(|stdout| Ok((stdout, bounded(&directory.join("stderr"))?)))
            .ok();
        Ok(Observation::Exited {
            source: "process_exit_status",
            exit_code,
            logs,
            enforcement: enforcement(&directory),
        })
    }

    fn remove(&self, id: &str) -> Result<()> {
        match fs::remove_dir_all(self.directory(id)?) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }
}

fn joined(directories: &[PathBuf]) -> String {
    directories
        .iter()
        .map(|directory| directory.to_string_lossy())
        .collect::<Vec<_>>()
        .join(":")
}

/// Recovers `--runtime process`, and any toolchain directories, from a
/// host-process runner identity.
pub struct ProcessRunnerOptions;

impl RunnerOptions for ProcessRunnerOptions {
    fn arguments(&self, identity: &str) -> Option<Vec<String>> {
        let rest = identity.strip_prefix(IDENTITY)?;
        let mut arguments = vec!["--runtime".to_owned(), "process".to_owned()];
        if !rest.is_empty() {
            let toolchain = rest.strip_prefix('+').filter(|path| !path.is_empty())?;
            arguments.extend(["--process-path".to_owned(), toolchain.to_owned()]);
        }
        Some(arguments)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use haydn_core::isolation::ControlKind;

    fn run(backend: &ProcessBackend, snapshot: &Path, script: &str) -> Result<String> {
        run_under(backend, snapshot, script, &Limits::DEFAULT)
    }

    fn run_under(
        backend: &ProcessBackend,
        snapshot: &Path,
        script: &str,
        limits: &Limits,
    ) -> Result<String> {
        let argv = ["/bin/sh", "-c", script].map(str::to_owned);
        let id = backend.create("attempt-1", snapshot, None, &argv, limits)?;
        backend.start(&id)?;
        Ok(id)
    }

    /// Wait for the run to end and return its exit code, stdout and what it recorded.
    fn finished(backend: &ProcessBackend, id: &str) -> Result<(i32, String, Option<Enforcement>)> {
        assert!(!backend.wait_for_deadline(id)?);
        let Observation::Exited {
            exit_code,
            logs,
            enforcement,
            ..
        } = backend.observe(id, "attempt-1")?
        else {
            panic!("the process did not exit");
        };
        let (stdout, _) = logs.ok_or("missing logs")?;
        Ok((exit_code, stdout.text(), enforcement))
    }

    #[test]
    fn a_process_runs_in_its_checkout_with_a_scrubbed_environment() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let snapshot = tempfile::tempdir_in(parent.path())?;
        let backend = ProcessBackend::beside(&parent.path().join("runs.sqlite"))?;
        let id = run(
            &backend,
            snapshot.path(),
            "pwd; printenv PATH; env | cut -d= -f1 | sort; exit 3",
        )?;
        assert!(!backend.wait_for_deadline(&id)?);
        assert!(backend.observe(&id, "another").is_err());
        let Observation::Exited {
            exit_code, logs, ..
        } = backend.observe(&id, "attempt-1")?
        else {
            panic!("the process did not exit");
        };
        assert_eq!(exit_code, 3);
        let (stdout, _) = logs.ok_or("missing logs")?;
        let checkout = fs::canonicalize(snapshot.path())?;
        let text = stdout.text();
        let mut lines = text.lines();
        assert_eq!(lines.next().map(PathBuf::from), Some(checkout));
        assert_eq!(lines.next(), Some(PATH));
        // The shell itself sets these.
        let names: Vec<&str> = lines
            .filter(|name| !["PWD", "OLDPWD", "SHLVL", "_"].contains(name))
            .collect();
        assert_eq!(names, ["HOME", "LANG", "PATH", "TMPDIR"]);
        backend.remove(&id)?;
        assert!(!backend.root.join(&id).exists());
        Ok(())
    }

    #[test]
    fn a_silent_idle_process_is_killed_as_hung_not_as_a_timeout() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let snapshot = tempfile::tempdir_in(parent.path())?;
        let backend = ProcessBackend::beside(&parent.path().join("runs.sqlite"))?;
        let limits = Limits {
            timeout_seconds: Some(60),
            hang_seconds: Some(2),
            ..Limits::DEFAULT
        };
        let id = run_under(&backend, snapshot.path(), "sleep 30", &limits)?;
        let started = Instant::now();
        assert!(backend.wait_for_deadline(&id)?);
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(backend.hung(&id)?);
        backend.stop_after_timeout(&id)?;
        assert!(matches!(
            backend.observe(&id, "attempt-1")?,
            Observation::Exited { .. }
        ));
        Ok(())
    }

    #[test]
    fn a_process_that_keeps_printing_is_not_hung() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let snapshot = tempfile::tempdir_in(parent.path())?;
        let backend = ProcessBackend::beside(&parent.path().join("runs.sqlite"))?;
        let limits = Limits {
            hang_seconds: Some(2),
            ..Limits::DEFAULT
        };
        let id = run_under(
            &backend,
            snapshot.path(),
            "i=0; while [ $i -lt 6 ]; do echo tick; sleep 1; i=$((i+1)); done",
            &limits,
        )?;
        assert!(!backend.wait_for_deadline(&id)?);
        assert!(!backend.hung(&id)?);
        Ok(())
    }

    #[test]
    fn a_missing_binary_is_refused_at_launch_before_anything_runs() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let snapshot = tempfile::tempdir_in(parent.path())?;
        let backend = ProcessBackend::beside(&parent.path().join("runs.sqlite"))?;
        for program in [
            "/no/such/binary",
            "no-such-tool-anywhere",
            "scripts/absent.sh",
        ] {
            let argv = [program.to_owned()];
            let error = backend
                .create("attempt-1", snapshot.path(), None, &argv, &Limits::DEFAULT)
                .unwrap_err();
            assert!(error.to_string().contains("not found"), "{error}");
        }
        let argv = ["/bin/sh".to_owned()];
        assert!(
            backend
                .create("attempt-1", snapshot.path(), None, &argv, &Limits::DEFAULT)
                .is_ok()
        );
        Ok(())
    }

    #[test]
    fn cpu_times_read_as_milliseconds() {
        assert_eq!(cpu_ms("0:00.05"), Some(50));
        assert_eq!(cpu_ms("01:02"), Some(62_000));
        assert_eq!(cpu_ms("1:00:00.50"), Some(3_600_500));
        assert_eq!(cpu_ms("1-00:00:01"), Some(86_401_000));
        assert_eq!(cpu_ms("x"), None);
    }

    #[test]
    fn a_process_past_its_deadline_is_killed() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let snapshot = tempfile::tempdir_in(parent.path())?;
        let mut backend = ProcessBackend::beside(&parent.path().join("runs.sqlite"))?;
        backend.deadline = Duration::from_millis(100);
        let id = run(&backend, snapshot.path(), "sleep 30")?;
        assert!(matches!(
            backend.observe(&id, "attempt-1")?,
            Observation::Pending(_)
        ));
        assert!(backend.wait_for_deadline(&id)?);
        backend.stop_after_timeout(&id)?;
        assert!(matches!(
            backend.observe(&id, "attempt-1")?,
            Observation::Exited { exit_code: 137, .. }
        ));
        Ok(())
    }

    #[test]
    fn the_limits_a_process_runs_under_are_the_ones_it_records() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let snapshot = tempfile::tempdir_in(parent.path())?;
        let backend = ProcessBackend::beside(&parent.path().join("runs.sqlite"))?;
        let limits = Limits {
            memory_mib: 512,
            // Room for what other tests start meanwhile, which counts against it.
            processes: 256,
            ..Limits::DEFAULT
        };
        let id = run_under(
            &backend,
            snapshot.path(),
            // dash has no `-u`.
            "ulimit -t; ulimit -n; ulimit -u 2>/dev/null || echo unsupported; ulimit -d",
            &limits,
        )?;
        let (code, stdout, enforcement) = finished(&backend, &id)?;
        assert_eq!(code, 0, "{stdout}");
        let enforcement = enforcement.ok_or("the run recorded no enforcement")?;
        assert!(enforcement.is_consistent());
        let [cpu, files, processes, memory]: [&str; 4] = stdout
            .lines()
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| "unexpected ulimit output")?;
        let recorded = |kind| {
            enforcement
                .controls
                .iter()
                .find(|control| control.control == kind)
                .and_then(|control| control.enforced.then_some(control.limit))
                .flatten()
        };
        // The kernel limits are not assumed: these two apply wherever limits can be read.
        assert_eq!(recorded(ControlKind::CpuTime), cpu.parse().ok());
        assert_eq!(recorded(ControlKind::OpenFiles), files.parse().ok());
        if let (Some(allowance), Ok(absolute)) =
            (recorded(ControlKind::Processes), processes.parse::<u64>())
        {
            // The user's own processes come first, and they are counted when the run starts.
            assert!(
                absolute > allowance,
                "{absolute} leaves no room for {allowance}"
            );
        }
        match recorded(ControlKind::Memory) {
            // `ulimit -d` counts KiB.
            Some(mib) => assert_eq!(memory.parse().ok(), Some(mib * 1024)),
            None => assert!(!enforcement.enforced(ControlKind::Memory)),
        }
        Ok(())
    }

    #[test]
    fn the_network_is_denied_exactly_when_the_record_says_so() -> Result<()> {
        if !Path::new("/bin/bash").exists() {
            return Ok(());
        }
        let parent = tempfile::tempdir()?;
        let snapshot = tempfile::tempdir_in(parent.path())?;
        let backend = ProcessBackend::beside(&parent.path().join("runs.sqlite"))?;
        // A local listener keeps the test off the internet; it queues the connection unaccepted.
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let script = format!("exec 3<>/dev/tcp/127.0.0.1/{port}");
        let argv = ["/bin/bash", "-c", &script].map(str::to_owned);
        let id = backend.create("attempt-1", snapshot.path(), None, &argv, &Limits::DEFAULT)?;
        backend.start(&id)?;
        let (code, _, enforcement) = finished(&backend, &id)?;
        let enforcement = enforcement.ok_or("the run recorded no enforcement")?;
        let network = enforcement
            .controls
            .iter()
            .find(|control| control.control == ControlKind::Network)
            .ok_or("the network control is missing")?;
        assert_eq!(code != 0, network.enforced, "{network:?}");
        if !network.enforced {
            assert!(network.detail.starts_with("not enforced: "));
            assert!(network.detail.ends_with("keeps the host network"));
        }
        Ok(())
    }

    #[test]
    fn a_run_that_recorded_nothing_reports_nothing() -> Result<()> {
        let parent = tempfile::tempdir()?;
        let snapshot = tempfile::tempdir_in(parent.path())?;
        let backend = ProcessBackend::beside(&parent.path().join("runs.sqlite"))?;
        let argv = ["/bin/sh".to_owned()];
        let id = backend.create("attempt-1", snapshot.path(), None, &argv, &Limits::DEFAULT)?;
        let directory = backend.root.join(&id);
        fs::write(directory.join("exit"), "0")?;
        fs::write(directory.join("stdout"), "")?;
        fs::write(directory.join("stderr"), "")?;
        let (_, _, enforcement) = finished(&backend, &id)?;
        assert_eq!(enforcement, None);
        fs::write(directory.join("enforcement.json"), "{")?;
        let (_, _, enforcement) = finished(&backend, &id)?;
        assert_eq!(enforcement, None);
        Ok(())
    }

    #[test]
    fn only_the_host_identity_maps_to_process_options() {
        assert_eq!(
            ProcessRunnerOptions.arguments(IDENTITY),
            Some(vec!["--runtime".to_owned(), "process".to_owned()])
        );
        assert_eq!(ProcessRunnerOptions.arguments("/bin/docker:/s:sha"), None);
    }
}
