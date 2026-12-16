//! Execution adapter for a local, Docker-compatible OCI command-line client.
//!
//! [`OciCli`] owns the hardened container invocation of a verifier attempt, whose tree
//! arrives as an archive unpacked into a volume, never as a host directory. [`OciBackend`] implements the core [`ExecutionBackend`] port on top of it.

use haydn_adapters_system::pathfs;
use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs;
use std::hash::{Hash, Hasher};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, de::IgnoredAny};

use haydn_adapters_system::process::{Capture, capture, capture_with_bytes};
use haydn_core::Result;
use haydn_core::coordinator::ports::{
    Container as Named, ContainerRuntime, ExecutionBackend, Held, Observation, RunnerOptions,
};
use haydn_core::environment::Recipe;
use haydn_core::honest::{HangPolicy, HangWatch};
use haydn_core::isolation::{ContainerProbe, Isolation, Limits};

/// Records a declared time limit on the container that runs under it.
const DEADLINE_LABEL: &str = "org.haydn.deadline";
/// Record the hang rule a container runs under (ADR 0092).
const HANG_SECONDS_LABEL: &str = "org.haydn.hang_seconds";
const HANG_CPU_LABEL: &str = "org.haydn.hang_milli_cpu";
/// How often the hang rule samples a container, and how long a hung one gets
/// to end after TERM before it is killed.
const SAMPLE: Duration = Duration::from_secs(5);
const GRACE: Duration = Duration::from_secs(5);
/// The longest a runner image may take to build.
const BUILD_LIMIT: Duration = Duration::from_secs(900);
/// Names the volume that holds an attempt's tree, so removing the container removes it too.
const VOLUME_LABEL: &str = "org.haydn.volume";
/// The longest unpacking a tree into its volume may take.
const UNPACK_LIMIT: Duration = Duration::from_secs(120);

#[derive(Debug)]
pub struct OciCli {
    docker: PathBuf,
    socket: PathBuf,
    image: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Container {
    id: String,
    image: String,
    config: ContainerConfig,
    state: ContainerState,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerConfig {
    labels: HashMap<String, String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ContainerState {
    status: String,
    exit_code: i32,
    started_at: String,
    /// The runtime's reason a start failed, empty otherwise.
    #[serde(default)]
    error: String,
}

impl ContainerState {
    fn never_ran(&self) -> bool {
        self.started_at.is_empty() || self.started_at.starts_with("0001-")
    }

    /// The runtime's reason the command never ran, when it says so: a start it
    /// refused leaves the container `created` with an error, or `exited`
    /// without ever having started. A `created` container without an error
    /// is still on its way to starting.
    fn never_started(&self) -> Option<String> {
        let failed = match self.status.as_str() {
            "created" => !self.error.trim().is_empty(),
            "exited" | "dead" => self.never_ran(),
            _ => false,
        };
        failed.then(|| {
            let reason = self.error.trim();
            if reason.is_empty() {
                format!(
                    "the container is {} and never started (exit code {})",
                    self.status, self.exit_code
                )
            } else {
                format!(
                    "the container is {} and never started (exit code {}): {reason}",
                    self.status, self.exit_code
                )
            }
        })
    }
}

/// Whether a failed `inspect` or `rm` says the container or volume is not there.
fn is_missing(stderr: &str) -> bool {
    let stderr = stderr.to_ascii_lowercase();
    [
        "no such container",
        "no container with",
        "no such volume",
        "no volume with",
    ]
    .iter()
    .any(|missing| stderr.contains(missing))
}

impl OciCli {
    pub fn local(docker: &Path, socket: &Path, image: String) -> Result<Self> {
        let (docker, socket) = local_paths(docker, socket)?;
        if image
            .strip_prefix("sha256:")
            .is_none_or(|digest| !is_digest(digest))
        {
            return Err("runner image must be pinned to a full local sha256 image ID".into());
        }
        Ok(Self {
            docker,
            socket,
            image,
        })
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.docker);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .args(endpoint(&self.docker, &self.socket));
        command
    }

    fn control(&self, args: &[&str]) -> Result<Capture> {
        let mut command = self.command();
        command.args(args);
        capture(command, Duration::from_secs(8), 256 * 1024, 256 * 1024)
    }

    /// Remove a container, and the volume that held its tree when it had one.
    /// A container that is already gone counts as removed.
    fn remove(&self, id: &str, force: bool) -> Result<()> {
        let volume = self
            .control(&[
                "container",
                "inspect",
                "--format",
                &format!("{{{{index .Config.Labels \"{VOLUME_LABEL}\"}}}}"),
                id,
            ])
            .ok()
            .filter(|labelled| labelled.exit_code == Some(0) && !labelled.timed_out)
            .map(|labelled| labelled.stdout.text().trim().to_owned())
            .filter(|name| !name.is_empty());
        let mut args = vec!["container", "rm"];
        if force {
            args.push("--force");
        }
        args.push(id);
        let removed = self.control(&args)?;
        // A container that is already gone is removed.
        if removed.exit_code != Some(0) && is_missing(&removed.stderr.text()) {
            return match volume {
                Some(name) => self.remove_volume(&name),
                None => Ok(()),
            };
        }
        check(&removed, "rm")?;
        match volume {
            Some(name) => self.remove_volume(&name),
            None => Ok(()),
        }
    }

    fn remove_volume(&self, name: &str) -> Result<()> {
        check(
            &self.control(&["volume", "rm", "--force", name])?,
            "remove tree volume",
        )
    }

    /// A volume named for the attempt, holding the tree `archive` carries.
    /// It is unpacked by the runtime into a container that is never started,
    /// so no file system on the host holds the tree.
    fn volume_with(&self, attempt: &str, archive: &[u8]) -> Result<String> {
        let volume = format!("haydn-{attempt}");
        let helper = format!("haydn-{attempt}-tree");
        check(
            &self.control(&[
                "volume",
                "create",
                "--label",
                &format!("org.haydn.attempt={attempt}"),
                &volume,
            ])?,
            "create tree volume",
        )?;
        let unpacked = (|| -> Result<()> {
            check(
                &self.control(&[
                    "container",
                    "create",
                    "--pull=never",
                    "--network=none",
                    "--name",
                    &helper,
                    "--mount",
                    &format!("type=volume,source={volume},target=/repo,volume-nocopy"),
                    "--entrypoint",
                    "/bin/true",
                    &self.image,
                ])?,
                "create tree container",
            )?;
            let mut command = self.command();
            command.args(["container", "cp", "-", &format!("{helper}:/repo")]);
            let copied = capture_with_bytes(command, archive.to_vec(), UNPACK_LIMIT, 4096, 8192)?;
            check(&copied, "copy the tree")
        })();
        let removed = self.control(&["container", "rm", "--force", &helper]);
        if let Err(error) = unpacked {
            let _ = self.remove_volume(&volume);
            return Err(error);
        }
        check(&removed?, "remove tree container")?;
        Ok(volume)
    }

    pub fn image(&self) -> &str {
        &self.image
    }

    /// The command-line flags that select this client again in a re-executed process.
    pub fn cli_args(&self) -> Vec<OsString> {
        vec![
            "--container-client".into(),
            self.docker.clone().into_os_string(),
            "--container-socket".into(),
            self.socket.clone().into_os_string(),
            "--runner-image".into(),
            self.image.clone().into(),
        ]
    }

    fn isolated_command(
        &self,
        operation: &[&str],
        attempt: &str,
        volume: &str,
        input: Option<&Path>,
        argv: &[String],
        limits: &Limits,
    ) -> Result<Command> {
        let metadata = self.control(&[
            "image",
            "inspect",
            "--format",
            "{{json .Config.Volumes}}",
            &self.image,
        ])?;
        check(&metadata, "image inspect")?;
        // Docker writes each declared volume as an empty object; only the keys matter.
        let volumes: Option<HashMap<String, IgnoredAny>> =
            serde_json::from_slice(&metadata.stdout.bytes)?;
        let covers = volume_covers(volumes.into_iter().flat_map(HashMap::into_keys))?;
        let mount = format!("type=volume,source={volume},target=/repo,readonly");
        let input = input
            .map(|input| mount_source(input, "input"))
            .transpose()?;
        let (program, arguments) = argv.split_first().ok_or("empty verifier command")?;
        let name = format!("haydn-{attempt}");
        let label = format!("org.haydn.attempt={attempt}");
        let mut command = self.command();
        command.arg("container").args(operation).args([
            "--pull=never",
            "--restart=no",
            if limits.network {
                "--network=bridge"
            } else {
                "--network=none"
            },
            "--read-only",
            "--no-healthcheck",
            "--ipc=none",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--log-driver=local",
            "--log-opt=max-size=1m",
            "--log-opt=max-file=2",
            "--workdir=/repo",
        ]);
        if let Some(seconds) = limits.timeout_seconds {
            command.arg(format!("--label={DEADLINE_LABEL}={seconds}"));
        }
        if let Some(seconds) = limits.hang_seconds {
            command.arg(format!("--label={HANG_SECONDS_LABEL}={seconds}"));
        }
        if let Some(cpu) = limits.hang_milli_cpu {
            command.arg(format!("--label={HANG_CPU_LABEL}={cpu}"));
        }
        command
            .args(limit_flags(limits))
            .args(covers)
            .args(["--name", &name, "--label", &label, "--mount", &mount])
            .arg(format!("--label={VOLUME_LABEL}={volume}"));
        if let Some(input) = input {
            command.args([
                "--mount",
                &format!("type=bind,source={input},target={INPUT},readonly"),
                &format!("--env=HAYDN_INPUT={INPUT}"),
            ]);
        }
        command
            .args(["--entrypoint", program, &self.image])
            .args(arguments);
        Ok(command)
    }
}

/// Where a replay's kept input appears inside the container.
const INPUT: &str = "/haydn/input";

fn mount_source<'a>(path: &'a Path, what: &str) -> Result<&'a str> {
    let source = path
        .to_str()
        .ok_or_else(|| format!("{what} path is not UTF-8"))?;
    if source
        .chars()
        .any(|character| character.is_control() || character == ',')
    {
        return Err(format!("invalid {what} path for container mount").into());
    }
    Ok(source)
}

/// Runs each approved attempt as one hardened, network-less container.
#[derive(Debug)]
pub struct OciBackend {
    cli: OciCli,
    /// Containers whose wait ended because they hung.
    hung: Mutex<BTreeSet<String>>,
}

impl OciBackend {
    pub fn new(cli: OciCli) -> Self {
        Self {
            cli,
            hung: Mutex::new(BTreeSet::new()),
        }
    }

    fn label(&self, id: &str, name: &str) -> Result<Option<u32>> {
        let labelled = self.cli.control(&[
            "container",
            "inspect",
            "--format",
            &format!("{{{{index .Config.Labels \"{name}\"}}}}"),
            id,
        ])?;
        check(&labelled, "inspect")?;
        Ok(labelled.stdout.text().trim().parse().ok())
    }

    /// A number that changes whenever the container's recent output does.
    fn output_mark(&self, id: &str) -> u64 {
        let logs = self
            .cli
            .control(&["container", "logs", "--tail", "200", id])
            .ok();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        if let Some(logs) = logs {
            logs.stdout.bytes.hash(&mut hasher);
            logs.stderr.bytes.hash(&mut hasher);
        }
        hasher.finish()
    }

    /// The share of one CPU the container used lately, in thousandths.
    fn cpu_milli(&self, id: &str) -> u64 {
        let stats = self
            .cli
            .control(&[
                "container",
                "stats",
                "--no-stream",
                "--format",
                "{{.CPUPerc}}",
                id,
            ])
            .ok();
        stats
            .and_then(|stats| {
                stats
                    .stdout
                    .text()
                    .trim()
                    .trim_end_matches('%')
                    .parse::<f64>()
                    .ok()
            })
            .map_or(0, |percent| (percent * 10.0) as u64)
    }

    pub fn cli(&self) -> &OciCli {
        &self.cli
    }

    fn create_with(
        &self,
        attempt: &str,
        volume: &str,
        input: Option<&Path>,
        argv: &[String],
        limits: &Limits,
    ) -> Result<String> {
        let command =
            self.cli
                .isolated_command(&["create"], attempt, volume, input, argv, limits)?;
        let created = capture(command, Duration::from_secs(15), 4096, 8192)?;
        check(&created, "create")?;
        let id = created.stdout.text().trim().to_owned();
        if !is_digest(&id) {
            return Err("Docker did not return a full container ID".into());
        }
        Ok(id)
    }
}

impl ExecutionBackend for OciBackend {
    fn identity(&self) -> String {
        format!(
            "{}:{}:{}",
            self.cli.docker.display(),
            self.cli.socket.display(),
            self.cli.image
        )
    }

    fn isolation(&self) -> Isolation {
        Isolation::Container
    }

    fn create(
        &self,
        _: &str,
        _: &Path,
        _: Option<&Path>,
        _: &[String],
        _: &Limits,
    ) -> Result<String> {
        Err(
            "a container runner takes the tree as an archive, never as a directory on the host"
                .into(),
        )
    }

    fn takes_tar(&self) -> bool {
        true
    }

    fn create_from_tar(
        &self,
        attempt: &str,
        tree: &[u8],
        input: Option<&Path>,
        argv: &[String],
        limits: &Limits,
    ) -> Result<String> {
        let volume = self.cli.volume_with(attempt, tree)?;
        self.create_with(attempt, &volume, input, argv, limits)
            .inspect_err(|_| {
                let _ = self.cli.remove_volume(&volume);
            })
    }

    fn start(&self, id: &str) -> Result<()> {
        check(&self.cli.control(&["container", "start", id])?, "start")
    }

    fn wait_for_deadline(&self, id: &str) -> Result<bool> {
        let labelled = self.cli.control(&[
            "container",
            "inspect",
            "--format",
            &format!("{{{{index .Config.Labels \"{DEADLINE_LABEL}\"}}}}"),
            id,
        ])?;
        check(&labelled, "inspect")?;
        // A container without the label runs under the default limit.
        let seconds = labelled
            .stdout
            .text()
            .trim()
            .parse()
            .unwrap_or(Limits::TIMEOUT_SECONDS);
        let policy = HangPolicy {
            seconds: self
                .label(id, HANG_SECONDS_LABEL)?
                .unwrap_or(HangPolicy::SECONDS),
            milli_cpu: self
                .label(id, HANG_CPU_LABEL)?
                .unwrap_or(HangPolicy::MILLI_CPU),
        };
        let mut watch = HangWatch::new(policy);
        let started = Instant::now();
        let deadline = Duration::from_secs(seconds.into());
        let (mut sampled, mut cpu_ms) = (started, 0_u64);
        loop {
            let left = deadline.saturating_sub(started.elapsed());
            if left.is_zero() {
                return Ok(true);
            }
            let mut command = self.cli.command();
            command.args(["container", "wait", id]);
            let waited = capture(command, left.min(SAMPLE), 4096, 8192)?;
            if !waited.timed_out {
                check(&waited, "wait")?;
                return Ok(false);
            }
            // The container is still running: apply the hang rule. CPU is
            // integrated from the recent share over the time since the last look.
            let now = Instant::now();
            cpu_ms += self.cpu_milli(id) * u64::try_from((now - sampled).as_millis())? / 1000;
            sampled = now;
            let at = u64::try_from(started.elapsed().as_millis())?;
            if watch.sample(at, self.output_mark(id), cpu_ms) {
                self.hung
                    .lock()
                    .map_err(|_| "hang record poisoned")?
                    .insert(id.to_owned());
                return Ok(true);
            }
        }
    }

    fn hung(&self, id: &str) -> Result<bool> {
        Ok(self
            .hung
            .lock()
            .map_err(|_| "hang record poisoned")?
            .contains(id))
    }

    fn stop_after_timeout(&self, id: &str) -> Result<()> {
        if self.hung(id)? {
            // A hung process gets to clean up before it is killed.
            check(
                &self
                    .cli
                    .control(&["container", "kill", "--signal", "TERM", id])?,
                "kill",
            )?;
            let mut command = self.cli.command();
            command.args(["container", "wait", id]);
            if !capture(command, GRACE, 4096, 8192)?.timed_out {
                return Ok(());
            }
        }
        check(&self.cli.control(&["container", "kill", id])?, "kill")
    }

    fn observe(&self, id: &str, attempt: &str) -> Result<Observation> {
        if !is_digest(id) {
            return Err("invalid recorded Docker container ID".into());
        }
        let output = self
            .cli
            .control(&["container", "inspect", "--format", "{{json .}}", id])?;
        if output.exit_code != Some(0) && is_missing(&output.stderr.text()) {
            return Ok(Observation::NeverStarted(format!(
                "the runtime no longer holds the container: {}",
                output.stderr.text().trim()
            )));
        }
        check(&output, "inspect")?;
        let container: Container = serde_json::from_slice(&output.stdout.bytes)?;
        if container.id != id
            || container.image != self.cli.image
            || container
                .config
                .labels
                .get("org.haydn.attempt")
                .map(String::as_str)
                != Some(attempt)
        {
            return Ok(Observation::Mismatched(
                "the container the runtime holds under the recorded identity is not this attempt's (its ID, image or attempt label differs)".to_owned(),
            ));
        }
        if let Some(reason) = container.state.never_started() {
            return Ok(Observation::NeverStarted(reason));
        }
        if container.state.status == "created" {
            return Ok(Observation::Unstarted(format!(
                "Docker status: {}",
                container.state.status
            )));
        }
        if container.state.status != "exited" || container.state.never_ran() {
            return Ok(Observation::Pending(format!(
                "Docker status: {}",
                container.state.status
            )));
        }
        let logs = self
            .cli
            .control(&["container", "logs", id])
            .ok()
            .filter(|logs| logs.exit_code == Some(0) && !logs.timed_out)
            .map(|logs| (logs.stdout, logs.stderr));
        Ok(Observation::Exited {
            source: "docker_container_inspect",
            exit_code: container.state.exit_code,
            logs,
            enforcement: None,
        })
    }

    fn remove(&self, id: &str) -> Result<()> {
        self.cli.remove(id, false)
    }

    /// The container named for the attempt, when its label says it is the attempt's.
    fn held_for(&self, attempt: &str) -> Result<Option<Held>> {
        let name = format!("haydn-{attempt}");
        let output =
            self.cli
                .control(&["container", "inspect", "--format", "{{json .}}", &name])?;
        if output.exit_code != Some(0) && is_missing(&output.stderr.text()) {
            return Ok(None);
        }
        check(&output, "inspect")?;
        let container: Container = serde_json::from_slice(&output.stdout.bytes)?;
        let ours = is_digest(&container.id)
            && container.image == self.cli.image
            && container
                .config
                .labels
                .get("org.haydn.attempt")
                .map(String::as_str)
                == Some(attempt);
        // Another container under the attempt's name is not Haydn's to adopt or remove.
        Ok(ours.then(|| Held {
            execution_id: container.id,
            started: !container.state.never_ran(),
        }))
    }

    /// The volume that holds the attempt's tree and the helper container that unpacks it,
    /// both left behind by a launch that ended while preparing them.
    fn release(&self, attempt: &str) -> Result<()> {
        let helper = self.cli.control(&[
            "container",
            "rm",
            "--force",
            &format!("haydn-{attempt}-tree"),
        ])?;
        if helper.exit_code != Some(0) && !is_missing(&helper.stderr.text()) {
            check(&helper, "remove tree container")?;
        }
        let volume = format!("haydn-{attempt}");
        let labelled = self.cli.control(&[
            "volume",
            "inspect",
            "--format",
            "{{index .Labels \"org.haydn.attempt\"}}",
            &volume,
        ])?;
        if labelled.exit_code != Some(0) && is_missing(&labelled.stderr.text()) {
            return Ok(());
        }
        check(&labelled, "inspect tree volume")?;
        // A volume that does not name the attempt is not Haydn's to remove.
        if labelled.stdout.text().trim() != attempt {
            return Ok(());
        }
        self.cli.remove_volume(&volume)
    }
}

/// The full image ID a local reference names, such as a tag.
pub fn image_id(docker: &Path, socket: &Path, reference: &str) -> Result<String> {
    if reference.starts_with('-') {
        return Err("an image reference cannot start with '-'".into());
    }
    let (docker, socket) = local_paths(docker, socket)?;
    let mut command = Command::new(&docker);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args(endpoint(&docker, &socket))
        .args(["image", "inspect", "--format", "{{.Id}}", reference]);
    let inspected = capture(command, Duration::from_secs(8), 4096, 8192)?;
    check(&inspected, "image inspect")?;
    let id = inspected.stdout.text().trim().to_owned();
    if !id.strip_prefix("sha256:").is_some_and(is_digest) {
        return Err(format!("image {reference} has no usable ID").into());
    }
    Ok(id)
}

/// Remove the runner images Haydn built (`haydn-runner:*`) that no open run's
/// approved runner names. `in_use` holds the runner identities of those runs; an
/// image one of them mentions stays, and so does any image a container still
/// uses (the engine refuses, and nothing is forced). A rebuilt environment builds
/// its image again. Returns the tags removed.
pub fn prune_runner_images(docker: &Path, socket: &Path, in_use: &[String]) -> Result<Vec<String>> {
    let (client, socket_path) = local_paths(docker, socket)?;
    let mut command = Command::new(&client);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args(endpoint(&client, &socket_path))
        .args([
            "image",
            "ls",
            "--filter",
            "reference=haydn-runner:*",
            "--format",
            "{{.Repository}}:{{.Tag}}",
        ]);
    if let Some(home) = std::env::var_os("HOME") {
        command.env("HOME", home);
    }
    let listed = capture(command, Duration::from_secs(8), 64 * 1024, 8192)?;
    check(&listed, "image list")?;
    let mut removed = Vec::new();
    for tag in listed.stdout.text().lines().map(str::trim) {
        if !tag.starts_with("haydn-runner:") || tag.ends_with(":<none>") {
            continue;
        }
        let Ok(id) = image_id(docker, socket, tag) else {
            continue;
        };
        if in_use.iter().any(|identity| identity.contains(&id)) {
            continue;
        }
        let mut remove = Command::new(&client);
        remove
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .args(endpoint(&client, &socket_path))
            .args(["image", "rm", tag]);
        if let Some(home) = std::env::var_os("HOME") {
            remove.env("HOME", home);
        }
        if capture(remove, Duration::from_secs(30), 4096, 8192)
            .is_ok_and(|output| output.exit_code == Some(0))
        {
            removed.push(tag.to_owned());
        }
    }
    Ok(removed)
}

/// The directory the client was found in, then the caller's own search path.
fn build_path(docker: &Path, inherited: Option<OsString>) -> Result<OsString> {
    let mut directories: Vec<PathBuf> = docker.parent().map(Path::to_owned).into_iter().collect();
    directories.extend(
        inherited
            .iter()
            .flat_map(std::env::split_paths)
            .filter(|directory| directory.is_absolute()),
    );
    directories.extend(["/usr/bin".into(), "/bin".into()]);
    Ok(std::env::join_paths(directories)?)
}

/// The ID of the image `recipe` describes, building it when this machine
/// has none yet. Only the build reaches the network.
pub fn build_image(docker: &Path, socket: &Path, recipe: &Recipe) -> Result<String> {
    let tag = recipe.tag();
    if let Ok(existing) = image_id(docker, socket, &tag) {
        return Ok(existing);
    }
    let context = tempfile::tempdir()?;
    // Kept apart from the context, so a repository file cannot replace it.
    let definition = tempfile::NamedTempFile::new()?;
    pathfs::write(definition.path(), &recipe.dockerfile)?;
    for file in &recipe.files {
        let target = context.path().join(&file.path);
        if let Some(parent) = target.parent() {
            pathfs::create_dir_all(parent)?;
        }
        pathfs::write(&target, &file.bytes)?;
        // Build scripts keep the permission the tree records.
        let mode = if file.executable { 0o755 } else { 0o644 };
        pathfs::set_permissions(&target, fs::Permissions::from_mode(mode))?;
    }
    let (client, socket_path) = local_paths(docker, socket)?;
    let search = build_path(docker, std::env::var_os("PATH"))?;
    let mut command = Command::new(&client);
    // The client finds its build plugin and registry settings under HOME,
    // and the credential helper those settings name on PATH.
    command.env_clear().env("PATH", search);
    if let Some(home) = std::env::var_os("HOME") {
        command.env("HOME", home);
    }
    command
        .args(endpoint(&client, &socket_path))
        .args(["build", "--quiet", "--tag", &tag, "--file"])
        .arg(definition.path())
        .arg(context.path());
    let built = capture(command, BUILD_LIMIT, 64 * 1024, 1024 * 1024)?;
    if built.timed_out || built.exit_code != Some(0) {
        let log = built.stderr.text();
        let mut tail: Vec<&str> = log.trim().lines().rev().take(15).collect();
        tail.reverse();
        return Err(format!("building the runner image failed: {}", tail.join("\n")).into());
    }
    image_id(docker, socket, &tag)
}

/// The clients this adapter drives: each takes the Docker command line for
/// containers and images, and differs only in how it names its endpoint.
const CLIENTS: [&str; 2] = ["docker", "podman"];

fn is_podman(client: &Path) -> bool {
    client
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("podman"))
}

/// The flags that point `client` at `socket`.
fn endpoint(client: &Path, socket: &Path) -> [String; 2] {
    let flag = if is_podman(client) { "--url" } else { "--host" };
    [flag.to_owned(), format!("unix://{}", socket.display())]
}

/// The first supported client on PATH whose local socket can be found.
pub fn container_client() -> Result<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut tried = Vec::new();
    for name in CLIENTS {
        let Some(client) = std::env::split_paths(&path)
            .filter(|directory| directory.is_absolute())
            .map(|directory| directory.join(name))
            .find(|candidate| candidate.is_file())
        else {
            continue;
        };
        match active_socket(&client) {
            Ok(_) => return Ok(client),
            Err(error) => tried.push(format!("{name}: {error}")),
        }
    }
    Err(if tried.is_empty() {
        format!("no container client ({}) is on PATH", CLIENTS.join(" or ")).into()
    } else {
        format!("no container client answered: {}", tried.join("; ")).into()
    })
}

/// The Unix socket the client uses by default.
pub fn active_socket(client: &Path) -> Result<PathBuf> {
    let mut command = Command::new(client);
    let format: &[&str] = if is_podman(client) {
        &["info", "--format", "{{.Host.RemoteSocket.Path}}"]
    } else {
        &[
            "context",
            "inspect",
            "--format",
            "{{.Endpoints.docker.Host}}",
        ]
    };
    command.args(format);
    let inspected = capture(command, Duration::from_secs(8), 4096, 8192)?;
    check(&inspected, "socket lookup")?;
    let text = inspected.stdout.text();
    let text = text.trim();
    let path = text.strip_prefix("unix://").unwrap_or(text);
    if path.starts_with('/') {
        Ok(PathBuf::from(path))
    } else {
        Err(format!("{} does not use a local Unix socket", client.display()).into())
    }
}

/// Reads the `--container-client`, `--container-socket` and `--runner-image` options
/// back from an [`OciBackend`] identity. An identity whose paths cannot be
/// told apart yields none.
pub struct OciRunnerOptions;

impl RunnerOptions for OciRunnerOptions {
    fn arguments(&self, identity: &str) -> Option<Vec<String>> {
        let split = identity.len().checked_sub(72)?;
        let (paths, image) = (
            identity.get(..split)?,
            identity.get(split..)?.strip_prefix(':')?,
        );
        image
            .strip_prefix("sha256:")
            .filter(|digest| is_digest(digest))?;
        let [(separator, _)] = paths.match_indices(":/").collect::<Vec<_>>()[..] else {
            return None;
        };
        let (docker, socket) = (&paths[..separator], &paths[separator + 1..]);
        docker.starts_with('/').then(|| {
            [
                "--container-client",
                docker,
                "--container-socket",
                socket,
                "--runner-image",
                image,
            ]
            .map(str::to_owned)
            .to_vec()
        })
    }
}

fn local_paths(docker: &Path, socket: &Path) -> Result<(PathBuf, PathBuf)> {
    if !docker.is_absolute() {
        return Err(format!(
            "--container-client {} must be an absolute path to the container client",
            docker.display()
        )
        .into());
    }
    if !socket.is_absolute() {
        // `docker context ls` prints endpoints as unix:///path URLs.
        let hint = socket
            .to_str()
            .and_then(|text| text.strip_prefix("unix://"))
            .map(|path| format!("; pass {path} without unix://"))
            .unwrap_or_default();
        return Err(format!(
            "--container-socket {} must be an absolute path to the client's Unix socket{hint}",
            socket.display()
        )
        .into());
    }
    let docker = pathfs::canonicalize(docker)
        .map_err(|error| format!("--container-client {}: {error}", docker.display()))?;
    let socket = pathfs::canonicalize(socket)
        .map_err(|error| format!("--container-socket {}: {error}", socket.display()))?;
    if !pathfs::metadata(&docker)?.is_file() || !pathfs::metadata(&socket)?.file_type().is_socket()
    {
        return Err("runner requires a local Docker executable and Unix socket".into());
    }
    Ok((docker, socket))
}

/// The local runtime that held attempt containers, for cleanup once they settled. Its identity
/// is the runtime part of the runner identity [`OciBackend`] records.
#[derive(Debug)]
pub struct OciRuntime {
    cli: OciCli,
}

impl OciRuntime {
    pub fn local(docker: &Path, socket: &Path) -> Result<Self> {
        let (docker, socket) = local_paths(docker, socket)?;
        Ok(Self {
            cli: OciCli {
                docker,
                socket,
                image: String::new(),
            },
        })
    }
}

impl ContainerRuntime for OciRuntime {
    fn identity(&self) -> String {
        format!(
            "{}:{}",
            self.cli.docker.display(),
            self.cli.socket.display()
        )
    }

    fn named_for(&self, attempt: &str) -> Result<Vec<Named>> {
        let filter = format!("name=^/haydn-{attempt}$");
        let listed = self.cli.control(&[
            "container",
            "ls",
            "--all",
            "--no-trunc",
            "--filter",
            &filter,
            "--format",
            "{{.ID}}\t{{.Label \"org.haydn.attempt\"}}",
        ])?;
        check(&listed, "list attempt containers")?;
        listed
            .stdout
            .text()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| {
                let (id, label) = line.split_once('\t').unwrap_or((line, ""));
                if !is_digest(id) {
                    return Err("Docker returned an invalid container ID".into());
                }
                Ok(Named {
                    id: id.to_owned(),
                    attempt: (!label.is_empty()).then(|| label.to_owned()),
                })
            })
            .collect()
    }

    fn remove(&self, id: &str) -> Result<()> {
        if !is_digest(id) {
            return Err("container removal requires a full container ID".into());
        }
        self.cli.remove(id, true)
    }
}

impl ContainerProbe for OciRuntime {
    fn respond(&self) -> std::result::Result<(), String> {
        self.cli
            .control(&["version"])
            .and_then(|output| check(&output, "version"))
            .map_err(|error| error.to_string())
    }
}

/// Looks for a `docker` or `podman` client on a search path that answers `version`.
pub struct PathProbe {
    path: Option<OsString>,
}

impl PathProbe {
    pub fn from_env() -> Self {
        Self {
            path: std::env::var_os("PATH"),
        }
    }
}

impl ContainerProbe for PathProbe {
    fn respond(&self) -> std::result::Result<(), String> {
        let path = self.path.as_deref().unwrap_or_default();
        for name in ["docker", "podman"] {
            for candidate in std::env::split_paths(path).map(|directory| directory.join(name)) {
                if !candidate.is_file() {
                    continue;
                }
                let mut command = Command::new(&candidate);
                command
                    .arg("version")
                    .env_clear()
                    .env("PATH", "/usr/bin:/bin")
                    .envs(
                        ["HOME", "DOCKER_HOST", "XDG_RUNTIME_DIR"]
                            .into_iter()
                            .filter_map(|key| std::env::var_os(key).map(|value| (key, value))),
                    );
                if capture(command, Duration::from_secs(8), 64 * 1024, 64 * 1024)
                    .is_ok_and(|output| output.exit_code == Some(0) && !output.timed_out)
                {
                    return Ok(());
                }
            }
        }
        Err("neither docker nor podman responded on PATH".to_owned())
    }
}

// plugin/references/coordinator.md states the defaults to agents.
fn limit_flags(limits: &Limits) -> Vec<String> {
    let mut flags = vec![
        "--user=65534:65534".to_owned(),
        "--env=HOME=/tmp".to_owned(),
        format!("--memory={}m", limits.memory_mib),
        format!("--pids-limit={}", limits.processes),
        "--cpus=1".to_owned(),
        format!(
            "--tmpfs=/tmp:rw,nosuid,nodev,noexec,size={}m",
            limits.tmp_mib
        ),
    ];
    if let Some(work) = limits.work_mib {
        flags.push(format!(
            "--tmpfs=/work:rw,nosuid,nodev,exec,size={work}m,mode=1777"
        ));
    }
    flags
}

/// The container paths Haydn mounts itself; an image volume may not cover them.
const OWN_MOUNTS: [&str; 4] = ["/repo", "/tmp", "/work", "/haydn"];
const VOLUMES: usize = 16;

/// Docker gives each volume an image declares a writable anonymous volume. An
/// empty read-only tmpfs on the same path takes its place, so a server image
/// runs with nothing writable beyond the declared limits.
fn volume_covers(volumes: impl Iterator<Item = String>) -> Result<Vec<String>> {
    let mut paths: Vec<String> = volumes.collect();
    paths.sort();
    if paths.len() > VOLUMES {
        return Err(
            format!("runner images with more than {VOLUMES} volumes are unavailable").into(),
        );
    }
    paths
        .into_iter()
        .map(|path| {
            let path = path.trim_end_matches('/');
            let plain = path.starts_with('/')
                && !path
                    .chars()
                    .any(|character| character.is_control() || ":,".contains(character))
                && !Path::new(path)
                    .components()
                    .any(|part| part == Component::ParentDir);
            let overlaps = OWN_MOUNTS
                .iter()
                .any(|own| Path::new(path).starts_with(own) || Path::new(own).starts_with(path));
            if !plain || overlaps {
                return Err(format!("runner image volume {path:?} cannot be covered").into());
            }
            Ok(format!("--tmpfs={path}:ro,size=1m"))
        })
        .collect()
}

fn is_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn check(output: &Capture, operation: &str) -> Result<()> {
    if output.timed_out || output.stdout.truncated || output.exit_code != Some(0) {
        return Err(format!(
            "Docker {operation} unavailable: {}",
            output.stderr.text().trim()
        )
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_client_is_pointed_at_its_socket_its_own_way() {
        let socket = Path::new("/run/engine.sock");
        assert_eq!(
            endpoint(Path::new("/usr/bin/docker"), socket),
            ["--host", "unix:///run/engine.sock"]
        );
        assert_eq!(
            endpoint(Path::new("/opt/bin/podman"), socket),
            ["--url", "unix:///run/engine.sock"]
        );
    }

    #[test]
    fn an_image_volume_is_covered_read_only() {
        let covers = volume_covers(["/var/lib/server/".to_owned()].into_iter()).unwrap();
        assert_eq!(covers, ["--tmpfs=/var/lib/server:ro,size=1m"]);
        for refused in [
            "/",
            "/tmp",
            "/tmp/data",
            "/repo",
            "relative",
            "/a:rw",
            "/a/../repo",
        ] {
            assert!(
                volume_covers([refused.to_owned()].into_iter()).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn the_coordinator_reference_states_the_container_limits() {
        let reference = include_str!("../../../plugin/references/coordinator.md");
        for (limit, stated) in limit_flags(&Limits::DEFAULT).iter().zip([
            "user 65534",
            "`HOME=/tmp`",
            "256 MiB of memory",
            "64 processes",
            "one CPU",
            "64 MiB `/tmp` that cannot hold executables",
        ]) {
            assert!(
                reference.contains(stated),
                "{limit} is not stated as {stated}"
            );
        }
        let playbook = include_str!("../../../plugin/references/playbook.md");
        assert!(playbook.contains("the command hit the [container limits]"));
    }

    #[test]
    fn declared_resources_raise_the_limits_and_mount_an_executable_work_directory() {
        assert!(
            !limit_flags(&Limits::DEFAULT)
                .iter()
                .any(|flag| flag.contains("/work"))
        );
        let limits = Limits {
            memory_mib: 2048,
            processes: 512,
            tmp_mib: 256,
            work_mib: Some(1024),
            timeout_seconds: None,
            network: false,
            hang_seconds: None,
            hang_milli_cpu: None,
        };
        let flags = limit_flags(&limits);
        for expected in [
            "--memory=2048m",
            "--pids-limit=512",
            "--tmpfs=/tmp:rw,nosuid,nodev,noexec,size=256m",
            "--tmpfs=/work:rw,nosuid,nodev,exec,size=1024m,mode=1777",
        ] {
            assert!(flags.iter().any(|flag| flag == expected), "{expected}");
        }
    }

    #[test]
    fn runner_options_are_recovered_from_an_approved_identity() {
        let image = format!("sha256:{}", "0".repeat(64));
        let identity = format!("/bin/sh:/tmp/docker.sock:{image}");
        let expected = [
            "--container-client",
            "/bin/sh",
            "--container-socket",
            "/tmp/docker.sock",
            "--runner-image",
            &image,
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(OciRunnerOptions.arguments(&identity), Some(expected));
        for foreign in [
            "memory".to_owned(),
            format!("/bin/sh:/a:/b:{image}"),
            format!("sh:/tmp/docker.sock:{image}"),
            format!("/bin/sh:/tmp/docker.sock:sha256:{}", "z".repeat(64)),
        ] {
            assert_eq!(OciRunnerOptions.arguments(&foreign), None, "{foreign}");
        }
    }

    #[test]
    fn a_bad_runner_path_names_the_flag_and_the_value() {
        let error = |docker: &str, socket: &str| {
            local_paths(Path::new(docker), Path::new(socket))
                .map(|_| ())
                .unwrap_err()
                .to_string()
        };
        assert_eq!(
            error("/bin/sh", "unix:///tmp/docker.sock"),
            "--container-socket unix:///tmp/docker.sock must be an absolute path to \
             the client's Unix socket; pass /tmp/docker.sock without unix://"
        );
        assert_eq!(
            error("docker", "/tmp/docker.sock"),
            "--container-client docker must be an absolute path to the container client"
        );
        assert!(
            error("/bin/sh", "/nonexistent/docker.sock")
                .starts_with("--container-socket /nonexistent/docker.sock: ")
        );
    }

    #[test]
    fn a_path_without_a_container_client_does_not_respond() -> Result<()> {
        let empty = tempfile::tempdir()?;
        let probe = PathProbe {
            path: Some(empty.path().as_os_str().to_owned()),
        };
        assert_eq!(
            probe.respond(),
            Err("neither docker nor podman responded on PATH".to_owned())
        );
        Ok(())
    }

    /// A stand-in container client whose `inspect` and `rm` answer from files.
    struct FakeEngine {
        directory: tempfile::TempDir,
        _socket: std::os::unix::net::UnixListener,
        backend: OciBackend,
    }

    const CONTAINER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    impl FakeEngine {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let socket =
                std::os::unix::net::UnixListener::bind(directory.path().join("s")).unwrap();
            let docker = directory.path().join("docker");
            fs::write(
                &docker,
                "#!/bin/sh\n[ \"$1\" = ready ] && exit 0\ncd \"$(dirname \"$0\")\"\necho \"$*\" >> calls.log\ncase \"$3 $4\" in\n\
                 \"container inspect\") cat inspect.json 2>/dev/null || { echo \"$(cat inspect.err)\" >&2; exit 1; } ;;\n\
                 \"container rm\") echo \"$(cat rm.err)\" >&2; exit 1 ;;\n\
                 \"volume inspect\") cat volume.label 2>/dev/null || { echo \"$(cat volume.err)\" >&2; exit 1; } ;;\n\
                 \"volume rm\") exit 0 ;;\nesac\n",
            )
            .unwrap();
            fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
            // A test thread that forks while the script is still open for
            // writing makes the first exec fail as busy; wait that out.
            for _ in 0..200 {
                match Command::new(&docker).arg("ready").output() {
                    Err(error) if error.raw_os_error() == Some(26) => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    _ => break,
                }
            }
            let image = format!("sha256:{}", "a".repeat(64));
            let cli = OciCli::local(&docker, &directory.path().join("s"), image).unwrap();
            Self {
                directory,
                _socket: socket,
                backend: OciBackend::new(cli),
            }
        }

        fn inspect(&self, state: &str) {
            let image = self.backend.cli.image();
            fs::write(
                self.directory.path().join("inspect.json"),
                format!(
                    r#"{{"Id":"{CONTAINER}","Image":"{image}","Config":{{"Labels":{{"org.haydn.attempt":"a1"}}}},"State":{state}}}"#
                ),
            )
            .unwrap();
        }

        fn fail(&self, command: &str, stderr: &str) {
            let _ = fs::remove_file(self.directory.path().join("inspect.json"));
            fs::write(self.directory.path().join(format!("{command}.err")), stderr).unwrap();
        }

        fn observe(&self) -> Observation {
            self.backend.observe(CONTAINER, "a1").unwrap()
        }
    }

    #[test]
    fn a_container_the_runtime_could_not_start_never_started() {
        let engine = FakeEngine::new();
        // PROD: created, exit code 127, "failed to create shim task".
        engine.inspect(
            r#"{"Status":"created","ExitCode":127,"StartedAt":"0001-01-01T00:00:00Z","Error":"failed to create shim task: OCI runtime create failed"}"#,
        );
        let Observation::NeverStarted(reason) = engine.observe() else {
            panic!("a start the runtime refused must not stay pending");
        };
        assert!(reason.contains("failed to create shim task"), "{reason}");
        assert!(reason.contains("127"), "{reason}");
        engine.inspect(
            r#"{"Status":"exited","ExitCode":125,"StartedAt":"0001-01-01T00:00:00Z","Error":""}"#,
        );
        assert!(matches!(engine.observe(), Observation::NeverStarted(_)));
    }

    #[test]
    fn a_container_that_is_not_the_attempts_is_a_mismatch_not_an_error() {
        let engine = FakeEngine::new();
        engine.inspect(
            r#"{"Status":"running","ExitCode":0,"StartedAt":"2026-12-05T10:00:00Z","Error":""}"#,
        );
        // The runtime holds the recorded ID for another attempt.
        let observed = engine
            .backend
            .observe(CONTAINER, "another-attempt")
            .unwrap();
        let Observation::Mismatched(reason) = observed else {
            panic!("it must settle, not fail every observation forever");
        };
        assert!(reason.contains("not this attempt's"), "{reason}");
    }

    #[test]
    fn a_container_still_starting_or_running_is_pending() {
        let engine = FakeEngine::new();
        engine.inspect(
            r#"{"Status":"created","ExitCode":0,"StartedAt":"0001-01-01T00:00:00Z","Error":""}"#,
        );
        // Created and not started: pending while its launch can start it, unstarted for the core.
        assert!(matches!(engine.observe(), Observation::Unstarted(_)));
        engine.inspect(
            r#"{"Status":"running","ExitCode":0,"StartedAt":"2026-12-05T10:00:00Z","Error":""}"#,
        );
        assert!(matches!(engine.observe(), Observation::Pending(_)));
    }

    #[test]
    fn a_container_the_runtime_no_longer_holds_never_started() {
        let engine = FakeEngine::new();
        for stderr in [
            "Error response from daemon: No such container: 0123",
            "Error: no container with name or ID \"0123\" found: no such container",
        ] {
            engine.fail("inspect", stderr);
            let Observation::NeverStarted(reason) = engine.observe() else {
                panic!("{stderr}");
            };
            assert!(
                reason.to_lowercase().contains("no such container")
                    || reason.contains("no container with"),
                "{reason}"
            );
        }
        // Another failure says nothing about the container.
        engine.fail("inspect", "Cannot connect to the Docker daemon");
        assert!(engine.backend.observe(CONTAINER, "a1").is_err());
    }

    #[test]
    fn removing_a_container_that_is_gone_succeeds() {
        let engine = FakeEngine::new();
        engine.fail("rm", "Error response from daemon: No such container: 0123");
        assert!(engine.backend.remove(CONTAINER).is_ok());
        engine.fail("rm", "Error response from daemon: permission denied");
        assert!(engine.backend.remove(CONTAINER).is_err());
    }
    #[test]
    fn the_container_named_for_an_attempt_is_held_when_its_label_says_so() {
        let engine = FakeEngine::new();
        engine.inspect(
            r#"{"Status":"created","ExitCode":0,"StartedAt":"0001-01-01T00:00:00Z","Error":""}"#,
        );
        let held = engine.backend.held_for("a1").unwrap().unwrap();
        assert_eq!(held.execution_id, CONTAINER);
        assert!(!held.started, "a created container never ran its command");
        let calls = fs::read_to_string(engine.directory.path().join("calls.log")).unwrap();
        assert!(
            calls.contains("container inspect --format {{json .}} haydn-a1"),
            "{calls}"
        );
        engine.inspect(
            r#"{"Status":"exited","ExitCode":1,"StartedAt":"2026-12-05T10:00:00Z","Error":""}"#,
        );
        assert!(engine.backend.held_for("a1").unwrap().unwrap().started);
        // Another attempt's label under this name is not Haydn's to adopt.
        assert!(engine.backend.held_for("another").unwrap().is_none());
        engine.fail(
            "inspect",
            "Error response from daemon: No such container: haydn-a1",
        );
        assert!(engine.backend.held_for("a1").unwrap().is_none());
        // Another failure says nothing about the runtime's containers.
        engine.fail("inspect", "Cannot connect to the Docker daemon");
        assert!(engine.backend.held_for("a1").is_err());
    }

    #[test]
    fn releasing_an_attempt_removes_only_the_volume_that_names_it() {
        let engine = FakeEngine::new();
        let calls = || fs::read_to_string(engine.directory.path().join("calls.log")).unwrap();
        // The helper is gone and so is the volume: nothing was left.
        engine.fail(
            "rm",
            "Error response from daemon: No such container: haydn-a1-tree",
        );
        engine.fail("volume", "Error: No such volume: haydn-a1");
        engine.backend.release("a1").unwrap();
        assert!(
            calls().contains("container rm --force haydn-a1-tree"),
            "{}",
            calls()
        );
        assert!(!calls().contains("volume rm"), "{}", calls());
        // A volume labelled for another attempt stays.
        fs::write(engine.directory.path().join("volume.label"), "another\n").unwrap();
        engine.backend.release("a1").unwrap();
        assert!(!calls().contains("volume rm"), "{}", calls());
        // The attempt's own volume is removed.
        fs::write(engine.directory.path().join("volume.label"), "a1\n").unwrap();
        engine.backend.release("a1").unwrap();
        assert!(
            calls().contains("volume rm --force haydn-a1"),
            "{}",
            calls()
        );
        // A helper that cannot be removed leaves the cleanup open.
        engine.fail("rm", "Error response from daemon: permission denied");
        assert!(engine.backend.release("a1").is_err());
    }
}
