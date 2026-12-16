//! What a host process can be held to, decided per run, and an honest record of it.
//!
//! A container applies the verifier's limits and has no network. A host process borrows what the
//! platform offers: rlimits on the command, and a network jail from `unshare` on Linux or
//! `sandbox-exec` on macOS. Each control is applied when the platform allows it and recorded as
//! not enforced, with the reason, when it does not.

use crate::pathfs;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use haydn_core::isolation::{Control, ControlKind, Enforcement, Limits};

#[allow(unsafe_code)]
mod sys;

pub use sys::{Resource, limit_child};

const MIB: u64 = 1024 * 1024;
/// Descriptors a verifier may hold open. Containers set none, so this is fixed.
const OPEN_FILES: u64 = 1024;
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
const SANDBOX_PROFILE: &str = "(version 1)(allow default)(deny network*)";
const UNSHARE: [&str; 2] = ["/usr/bin/unshare", "/bin/unshare"];
/// Tried in order: privileged, the same uid in a user namespace, then root in one.
const UNSHARE_MODES: [(&[&str], &str); 3] = [
    (
        &["--net"],
        "a network namespace from unshare --net: no interfaces, loopback included",
    ),
    (
        &["--map-current-user", "--net"],
        "user and network namespaces from unshare --map-current-user --net: no interfaces, loopback included",
    ),
    (
        &["--map-root-user", "--net"],
        "user and network namespaces from unshare --map-root-user --net: no interfaces, loopback included; the verifier sees itself as uid 0",
    ),
];

/// The limits to set, the program that jails the network, and the record of both.
pub struct Plan {
    pub rlimits: Vec<(Resource, u64)>,
    /// A program and leading arguments that run what follows without a network; empty when the
    /// platform offers none.
    pub jail: Vec<OsString>,
    pub enforcement: Enforcement,
}

/// Decide what to apply to a command that may run until `deadline` under `limits`.
pub fn plan(limits: &Limits, deadline: Duration) -> Plan {
    let mut plan = Plan {
        rlimits: Vec::new(),
        jail: Vec::new(),
        enforcement: Enforcement::default(),
    };
    let cpu = deadline.as_secs().max(1);
    plan.limit(
        ControlKind::CpuTime,
        Resource::CpuSeconds,
        cpu,
        |seconds| seconds,
        "RLIMIT_CPU in seconds, the verifier deadline, per process",
    );
    memory(&mut plan, limits);
    plan.limit(
        ControlKind::OpenFiles,
        Resource::OpenFiles,
        OPEN_FILES,
        |files| files,
        "RLIMIT_NOFILE per process",
    );
    processes(&mut plan, limits);
    if limits.network {
        plan.record(
            ControlKind::Network,
            false,
            None,
            "not enforced: the check declared that it needs the network",
        );
    } else {
        network(&mut plan);
    }
    plan
}

/// The host runtime: the developer's machine with a deadline. Nothing but the CPU time and the
/// descriptors is limited, and the record says what is left open.
pub fn plan_developer(deadline: Duration) -> Plan {
    let mut plan = Plan {
        rlimits: Vec::new(),
        jail: Vec::new(),
        enforcement: Enforcement::default(),
    };
    plan.limit(
        ControlKind::CpuTime,
        Resource::CpuSeconds,
        deadline.as_secs().max(1),
        |seconds| seconds,
        "RLIMIT_CPU in seconds, the verifier deadline, per process",
    );
    plan.limit(
        ControlKind::OpenFiles,
        Resource::OpenFiles,
        OPEN_FILES,
        |files| files,
        "RLIMIT_NOFILE per process",
    );
    for (control, what) in [
        (ControlKind::Memory, "memory"),
        (ControlKind::Processes, "processes"),
        (ControlKind::Network, "the network"),
    ] {
        plan.not_enforced(
            control,
            format!("the host runtime leaves {what} to the developer's machine"),
        );
    }
    plan
}

impl Plan {
    /// Queue an rlimit of `wanted` and record the control as enforced. A lower hard limit that
    /// already binds the command wins, and `shown` turns the value that applies into the number
    /// the record carries.
    fn limit(
        &mut self,
        control: ControlKind,
        resource: Resource,
        wanted: u64,
        shown: impl Fn(u64) -> u64,
        detail: &str,
    ) {
        match sys::ceiling(resource) {
            Ok(ceiling) => {
                let applied = wanted.min(ceiling);
                self.rlimits.push((resource, applied));
                self.record(control, true, Some(shown(applied)), detail);
            }
            Err(error) => {
                self.not_enforced(control, format!("the limit could not be read: {error}"));
            }
        }
    }

    fn record(&mut self, control: ControlKind, enforced: bool, limit: Option<u64>, detail: &str) {
        self.enforcement.controls.push(Control {
            control,
            enforced,
            limit,
            detail: detail.to_owned(),
        });
    }

    fn not_enforced(&mut self, control: ControlKind, reason: String) {
        self.record(control, false, None, &format!("not enforced: {reason}"));
    }
}

/// Linux counts private writable mappings against `RLIMIT_DATA`, which is closer to a container's
/// memory limit than `RLIMIT_AS`: runtimes reserve large address ranges they never touch.
fn memory(plan: &mut Plan, limits: &Limits) {
    if cfg!(target_os = "linux") {
        plan.limit(
            ControlKind::Memory,
            Resource::DataBytes,
            u64::from(limits.memory_mib) * MIB,
            |bytes| bytes / MIB,
            "RLIMIT_DATA, reported in MiB: the heap and private writable mappings of each process",
        );
    } else {
        plan.not_enforced(
            ControlKind::Memory,
            "this kernel does not enforce RLIMIT_AS or RLIMIT_DATA".to_owned(),
        );
    }
}

/// The kernel counts processes per user, not per command, so the allowance is added to what the
/// user already runs. The wrapper shell takes one place.
fn processes(plan: &mut Plan, limits: &Limits) {
    let allowance = u64::from(limits.processes);
    if exempt_from_process_limit() {
        plan.not_enforced(
            ControlKind::Processes,
            "root and holders of CAP_SYS_RESOURCE are exempt from RLIMIT_NPROC".to_owned(),
        );
        return;
    }
    let Some(running) = user_tasks() else {
        plan.not_enforced(
            ControlKind::Processes,
            "this platform gives no count of the user's processes to size RLIMIT_NPROC from"
                .to_owned(),
        );
        return;
    };
    plan.limit(
        ControlKind::Processes,
        Resource::Tasks,
        running + 1 + allowance,
        |applied| applied.saturating_sub(running + 1),
        "RLIMIT_NPROC at the processes the user already runs plus this allowance",
    );
}

fn network(plan: &mut Plan) {
    match jail() {
        Ok((jail, detail)) => {
            plan.jail = jail;
            plan.record(ControlKind::Network, true, None, &detail);
        }
        Err(reason) => plan.not_enforced(
            ControlKind::Network,
            format!("{reason}; the verifier keeps the host network"),
        ),
    }
}

/// A program that runs a command without a network, proven by running a trivial command in it.
fn jail() -> Result<(Vec<OsString>, String), String> {
    if cfg!(target_os = "macos") {
        let jail = [SANDBOX_EXEC, "-p", SANDBOX_PROFILE]
            .map(OsString::from)
            .to_vec();
        return if works(&jail, &["/usr/bin/true"]) {
            Ok((
                jail,
                "sandbox-exec with a profile that denies network*: loopback and unix sockets included"
                    .into(),
            ))
        } else {
            Err("sandbox-exec could not apply a profile here, as inside another sandbox".into())
        };
    }
    let Some(unshare) = UNSHARE.iter().find(|path| Path::new(path).exists()) else {
        return Err("no unshare or sandbox-exec is installed".into());
    };
    for (flags, detail) in UNSHARE_MODES {
        let jail: Vec<OsString> = std::iter::once(*unshare)
            .chain(flags.iter().copied())
            .map(OsString::from)
            .collect();
        if works(&jail, &["/bin/sh", "-c", ":"]) {
            return Ok((jail, (*detail).to_owned()));
        }
    }
    Err("unshare could not create a network namespace here".into())
}

/// Whether `probe` runs to success behind `jail`.
fn works(jail: &[OsString], probe: &[&str]) -> bool {
    let Some((first, rest)) = jail.split_first() else {
        return false;
    };
    Command::new(first)
        .args(rest)
        .args(probe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Whether the kernel skips `RLIMIT_NPROC` for this process: uid 0, or on Linux the capabilities
/// that override it. Doubt counts as exempt, so a limit is never claimed that might not bind.
fn exempt_from_process_limit() -> bool {
    if sys::real_uid() == 0 || sys::effective_uid() == 0 {
        return true;
    }
    cfg!(target_os = "linux") && holds_capability()
}

/// `CAP_SYS_ADMIN` (21) or `CAP_SYS_RESOURCE` (24) in the effective set, or an unreadable set.
fn holds_capability() -> bool {
    let Ok(status) = pathfs::read_to_string("/proc/self/status") else {
        return true;
    };
    let Some(effective) = status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))
        .and_then(|hex| u64::from_str_radix(hex.trim(), 16).ok())
    else {
        return true;
    };
    effective & ((1 << 21) | (1 << 24)) != 0
}

/// Tasks the real user runs now, threads included on Linux.
fn user_tasks() -> Option<u64> {
    let uid = sys::real_uid();
    if cfg!(target_os = "linux") {
        return linux_tasks(Path::new("/proc"), uid);
    }
    sys::user_processes(uid)
}

fn linux_tasks(proc: &Path, uid: u32) -> Option<u64> {
    let mut total = 0;
    for entry in pathfs::read_dir(proc).ok()?.flatten() {
        let numbered = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.bytes().all(|byte| byte.is_ascii_digit()));
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        if !numbered || metadata.uid() != uid {
            continue;
        }
        total +=
            pathfs::read_dir(entry.path().join("task")).map_or(1, |tasks| tasks.count() as u64);
    }
    (total > 0).then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn kinds(plan: &Plan) -> Vec<ControlKind> {
        plan.enforcement
            .controls
            .iter()
            .map(|control| control.control)
            .collect()
    }

    #[test]
    fn every_control_is_reported_once_with_a_reason() {
        let plan = plan(&Limits::DEFAULT, Duration::from_secs(60));
        assert_eq!(
            kinds(&plan),
            [
                ControlKind::CpuTime,
                ControlKind::Memory,
                ControlKind::OpenFiles,
                ControlKind::Processes,
                ControlKind::Network,
            ]
        );
        assert!(plan.enforcement.is_consistent());
        for control in &plan.enforcement.controls {
            assert!(!control.detail.is_empty());
            assert_eq!(
                control.detail.starts_with("not enforced"),
                !control.enforced,
                "{control:?}"
            );
            assert_eq!(
                control.limit.is_some(),
                control.enforced && control.control != ControlKind::Network,
                "{control:?}"
            );
        }
        // The jail is queued exactly when the record says it is enforced.
        assert_eq!(
            plan.jail.is_empty(),
            !plan.enforcement.enforced(ControlKind::Network)
        );
    }

    #[test]
    fn the_declared_limits_size_what_is_applied() {
        let limits = Limits {
            memory_mib: 512,
            processes: 7,
            ..Limits::DEFAULT
        };
        let plan = plan(&limits, Duration::from_secs(30));
        let limit = |kind| {
            plan.enforcement
                .controls
                .iter()
                .find(|control| control.control == kind)
                .and_then(|control| control.limit)
        };
        assert_eq!(limit(ControlKind::CpuTime), Some(30));
        assert!(limit(ControlKind::OpenFiles).is_some_and(|files| files <= OPEN_FILES));
        if plan.enforcement.enforced(ControlKind::Memory) {
            assert_eq!(limit(ControlKind::Memory), Some(512));
            assert!(plan.rlimits.contains(&(Resource::DataBytes, 512 * MIB)));
        }
        if plan.enforcement.enforced(ControlKind::Processes) {
            assert_eq!(limit(ControlKind::Processes), Some(7));
            let applied = plan
                .rlimits
                .iter()
                .find(|(resource, _)| *resource == Resource::Tasks)
                .map(|(_, value)| *value)
                .unwrap_or(0);
            // The user's own processes plus the wrapper and the allowance.
            assert!(applied > 8, "{applied}");
        }
    }

    #[test]
    fn a_pid_directory_is_counted_with_its_threads() {
        let proc = tempfile::tempdir().unwrap();
        let uid = sys::real_uid();
        for (pid, threads) in [("12", 3), ("40", 1)] {
            for thread in 0..threads {
                fs::create_dir_all(proc.path().join(pid).join("task").join(thread.to_string()))
                    .unwrap();
            }
        }
        fs::create_dir_all(proc.path().join("self/task/1")).unwrap();
        fs::write(proc.path().join("version"), "x").unwrap();
        assert_eq!(linux_tasks(proc.path(), uid), Some(4));
        assert_eq!(linux_tasks(proc.path(), uid.wrapping_add(1)), None);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn this_user_runs_at_least_this_process() {
        assert!(user_tasks().is_some_and(|tasks| tasks >= 1));
    }
}
