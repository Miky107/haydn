//! How strongly an approved verification is isolated from the host.
//!
//! A host process in a scratch checkout is the default; a container is used
//! when the root policy or the caller asks for one.

use schemars::JsonSchema;

use crate::automation::Mode;
use serde::{Deserialize, Serialize};

/// Ordered from weakest to strongest.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Isolation {
    #[default]
    /// A host process with a scrubbed environment in a scratch checkout of the pinned tree.
    Process,
    /// An OCI container without network, with a read-only root and resource limits.
    Container,
}

impl Isolation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Process => "process",
            Self::Container => "container",
        }
    }
}

/// The root policy's `[verification]` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VerificationPolicy {
    /// The weakest isolation a delivery gate accepts. Defaults to `process`.
    #[serde(default)]
    pub isolation: Isolation,
    /// Read and ignored: a reserved attempt is approved when it runs (ADR 0106).
    #[serde(default, skip_serializing_if = "is_automatic")]
    pub approval: Mode,
}

fn is_automatic(mode: &Mode) -> bool {
    *mode == Mode::Automatic
}

/// The runtime an approval asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    Container,
    /// A host process with a scrubbed environment.
    Process,
    /// A host process in the developer's environment: the default.
    Host,
    /// A container when a container CLI responds, otherwise a host process.
    Auto,
}

/// Detects whether a container runtime can serve an approval.
pub trait ContainerProbe {
    /// `Err` explains why no container runtime responded.
    fn respond(&self) -> std::result::Result<(), String>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WarningCode {
    ContainerIsolationRecommended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WarningReason {
    /// The approval asked for a host process.
    ProcessRequested,
    /// No container runtime responded, so the approval fell back to a host process.
    ContainerRuntimeUnavailable,
}

/// Raised whenever verification runs without a container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IsolationWarning {
    pub code: WarningCode,
    pub reason: WarningReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl IsolationWarning {
    pub fn new(reason: WarningReason, detail: Option<String>) -> Self {
        Self {
            code: WarningCode::ContainerIsolationRecommended,
            reason,
            detail,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub isolation: Isolation,
    pub warning: Option<IsolationWarning>,
}

/// Resolve the requested runtime. Only `auto` consults the probe.
/// A host process is the default; a container only when asked for.
pub fn select(requested: Runtime, probe: &dyn ContainerProbe) -> Selection {
    let process = |reason, detail| Selection {
        isolation: Isolation::Process,
        warning: Some(IsolationWarning::new(reason, detail)),
    };
    match requested {
        Runtime::Container => Selection {
            isolation: Isolation::Container,
            warning: None,
        },
        Runtime::Process => process(WarningReason::ProcessRequested, None),
        Runtime::Host => Selection {
            isolation: Isolation::Process,
            warning: None,
        },
        Runtime::Auto => match probe.respond() {
            Ok(()) => Selection {
                isolation: Isolation::Container,
                warning: None,
            },
            Err(detail) => process(WarningReason::ContainerRuntimeUnavailable, Some(detail)),
        },
    }
}

/// Whether a container runtime responded on this host, as `discover` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RuntimeReadiness {
    pub container_runtime_responded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<IsolationWarning>,
}

impl RuntimeReadiness {
    pub fn probe(probe: &dyn ContainerProbe) -> Self {
        // A host process is the default, so an absent container runtime is no warning.
        Self {
            container_runtime_responded: probe.respond().is_ok(),
            warning: None,
        }
    }
}

/// A required isolation level an attempt did not reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IsolationShortfall {
    pub required: Isolation,
    /// `None` when the attempt recorded no isolation.
    pub observed: Option<Isolation>,
}

/// `None` when `observed` meets `required`.
pub fn shortfall(required: Isolation, observed: Option<Isolation>) -> Option<IsolationShortfall> {
    (observed < Some(required)).then_some(IsolationShortfall { required, observed })
}

/// `[verifications.resources]`: limits a verifier needs beyond
/// [`Limits::DEFAULT`]. The root policy declares them, the
/// operator approves them, and the receipt records them. A container
/// applies them all; a host process applies the ones its platform can.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Resources {
    /// Memory in MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mib: Option<u32>,
    /// The most processes the container may run. A host process may start
    /// this many more than its user already runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processes: Option<u32>,
    /// Size of `/tmp` in MiB. It still cannot hold executables.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmp_mib: Option<u32>,
    /// Size in MiB of a writable `/work` that can hold executables, such
    /// as build output. Without it the container has no `/work`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_mib: Option<u32>,
    /// Seconds one run may take; 60 without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u32>,
    /// The check reaches a running application over the network, such as a
    /// staging deployment. Such a run is never approved automatically and
    /// its receipt says the network was open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<bool>,
    /// Seconds a run's output may stay still while its process tree idles
    /// before Haydn kills it as hung (ADR 0092); 300 without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hang_seconds: Option<u32>,
    /// The CPU, in thousandths of one CPU, under which a silent process
    /// tree counts as idle; 100 (0.1 CPU) without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hang_milli_cpu: Option<u32>,
}

impl Resources {
    pub fn validate(&self) -> crate::Result<()> {
        let max = Limits::MAX;
        for (value, bound, name) in [
            (self.memory_mib, max.memory_mib, "memory_mib"),
            (self.processes, max.processes, "processes"),
            (self.tmp_mib, max.tmp_mib, "tmp_mib"),
            (self.work_mib, max.work_mib.unwrap_or(0), "work_mib"),
            (
                self.timeout_seconds,
                max.timeout_seconds.unwrap_or(0),
                "timeout_seconds",
            ),
            (
                self.hang_seconds,
                max.hang_seconds.unwrap_or(0),
                "hang_seconds",
            ),
            (
                self.hang_milli_cpu,
                max.hang_milli_cpu.unwrap_or(0),
                "hang_milli_cpu",
            ),
        ] {
            if let Some(value) = value
                && !(1..=bound).contains(&value)
            {
                return Err(format!("resources.{name} must lie between 1 and {bound}").into());
            }
        }
        Ok(())
    }

    /// The limits a container runs under, defaults filling what is undeclared.
    pub fn limits(&self) -> Limits {
        let default = Limits::DEFAULT;
        Limits {
            memory_mib: self.memory_mib.unwrap_or(default.memory_mib),
            processes: self.processes.unwrap_or(default.processes),
            tmp_mib: self.tmp_mib.unwrap_or(default.tmp_mib),
            work_mib: self.work_mib,
            timeout_seconds: self.timeout_seconds,
            network: self.network.unwrap_or(false),
            hang_seconds: self.hang_seconds,
            hang_milli_cpu: self.hang_milli_cpu,
        }
    }
}

/// The resource limits one execution runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub memory_mib: u32,
    pub processes: u32,
    pub tmp_mib: u32,
    /// The executable `/work` directory, when one is mounted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_mib: Option<u32>,
    /// The declared time limit; [`Limits::TIMEOUT_SECONDS`] without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u32>,
    /// The network was open to the run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub network: bool,
    /// The hang rule's quiet window and idle threshold, when declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hang_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hang_milli_cpu: Option<u32>,
}

impl Limits {
    /// How long a run may take when nothing declares otherwise.
    pub const TIMEOUT_SECONDS: u32 = 60;

    /// What a verifier gets without `[verifications.resources]`.
    pub const DEFAULT: Self = Self {
        memory_mib: 256,
        processes: 64,
        tmp_mib: 64,
        work_mib: None,
        timeout_seconds: None,
        network: false,
        hang_seconds: None,
        hang_milli_cpu: None,
    };
    /// The most any declaration can ask for.
    pub const MAX: Self = Self {
        memory_mib: 8192,
        processes: 4096,
        tmp_mib: 4096,
        work_mib: Some(16384),
        timeout_seconds: Some(3600),
        network: true,
        hang_seconds: Some(3600),
        hang_milli_cpu: Some(1000),
    };

    pub fn describe(&self) -> String {
        let mut text = format!(
            "{} MiB of memory, {} processes, a {} MiB /tmp",
            self.memory_mib, self.processes, self.tmp_mib
        );
        if let Some(work) = self.work_mib {
            text.push_str(&format!(", a {work} MiB executable /work"));
        }
        if let Some(seconds) = self.timeout_seconds {
            text.push_str(&format!(", {seconds} seconds"));
        }
        if self.network {
            text.push_str(", the network open");
        }
        if let Some(seconds) = self.hang_seconds {
            text.push_str(&format!(", hung after {seconds} quiet seconds"));
        }
        text
    }

    /// The hang rule this run is held to.
    pub fn hang_policy(&self) -> crate::honest::HangPolicy {
        crate::honest::HangPolicy {
            seconds: self
                .hang_seconds
                .unwrap_or(crate::honest::HangPolicy::SECONDS),
            milli_cpu: self
                .hang_milli_cpu
                .unwrap_or(crate::honest::HangPolicy::MILLI_CPU),
        }
    }
}

/// A restriction a host process can run under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ControlKind {
    /// Seconds of CPU time each process may use.
    CpuTime,
    /// MiB of memory the process may map for its data.
    Memory,
    /// Descriptors the process may hold open.
    OpenFiles,
    /// Processes the verifier may start beyond those its user already runs.
    Processes,
    /// No network.
    Network,
}

/// One control, and whether this host applied it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Control {
    pub control: ControlKind,
    pub enforced: bool,
    /// The bound applied: seconds, MiB or a count, by kind. Absent for
    /// the network and for a control that was not enforced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    /// The mechanism when enforced, the reason when not.
    pub detail: String,
}

/// What a host process was actually held to. A container applies its own
/// limits and reports none of this; a host process applies what its
/// platform allows and records the rest as not enforced.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Enforcement {
    pub controls: Vec<Control>,
}

impl Enforcement {
    pub fn enforced(&self, kind: ControlKind) -> bool {
        self.controls
            .iter()
            .any(|control| control.control == kind && control.enforced)
    }

    /// No kind appears twice.
    pub fn is_consistent(&self) -> bool {
        self.controls.iter().enumerate().all(|(index, control)| {
            self.controls[..index]
                .iter()
                .all(|earlier| earlier.control != control.control)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    struct Probe {
        answer: std::result::Result<(), String>,
        calls: Cell<u32>,
    }

    impl Probe {
        fn new(answer: std::result::Result<(), String>) -> Self {
            Self {
                answer,
                calls: Cell::new(0),
            }
        }
    }

    impl ContainerProbe for Probe {
        fn respond(&self) -> std::result::Result<(), String> {
            self.calls.set(self.calls.get() + 1);
            self.answer.clone()
        }
    }

    #[test]
    fn auto_prefers_a_responding_container_runtime() {
        let probe = Probe::new(Ok(()));
        let selection = select(Runtime::Auto, &probe);
        assert_eq!(selection.isolation, Isolation::Container);
        assert_eq!(selection.warning, None);
        assert_eq!(probe.calls.get(), 1);
    }

    #[test]
    fn auto_falls_back_to_a_process_with_a_warning() {
        let probe = Probe::new(Err("docker: not found".into()));
        let selection = select(Runtime::Auto, &probe);
        assert_eq!(selection.isolation, Isolation::Process);
        assert_eq!(
            selection.warning,
            Some(IsolationWarning {
                code: WarningCode::ContainerIsolationRecommended,
                reason: WarningReason::ContainerRuntimeUnavailable,
                detail: Some("docker: not found".into()),
            })
        );
    }

    #[test]
    fn a_missing_container_runtime_is_no_warning() {
        let missing = RuntimeReadiness::probe(&Probe::new(Err("no docker".into())));
        assert!(!missing.container_runtime_responded);
        assert_eq!(missing.warning, None);
        let present = RuntimeReadiness::probe(&Probe::new(Ok(())));
        assert!(present.container_runtime_responded);
        assert_eq!(present.warning, None);
    }

    #[test]
    fn the_host_runtime_never_probes_and_never_warns() {
        let probe = Probe::new(Ok(()));
        assert_eq!(
            select(Runtime::Host, &probe),
            Selection {
                isolation: Isolation::Process,
                warning: None
            }
        );
        assert_eq!(probe.calls.get(), 0);
    }

    #[test]
    fn explicit_runtimes_do_not_probe() {
        let probe = Probe::new(Err("unreachable".into()));
        assert_eq!(
            select(Runtime::Container, &probe),
            Selection {
                isolation: Isolation::Container,
                warning: None
            }
        );
        let process = select(Runtime::Process, &probe);
        assert_eq!(process.isolation, Isolation::Process);
        assert_eq!(
            process.warning.map(|warning| warning.reason),
            Some(WarningReason::ProcessRequested)
        );
        assert_eq!(probe.calls.get(), 0);
    }

    #[test]
    fn the_minimum_level_orders_process_below_container() {
        assert_eq!(
            shortfall(Isolation::Process, Some(Isolation::Process)),
            None
        );
        assert_eq!(
            shortfall(Isolation::Process, Some(Isolation::Container)),
            None
        );
        assert_eq!(
            shortfall(Isolation::Container, Some(Isolation::Container)),
            None
        );
        assert_eq!(
            shortfall(Isolation::Container, Some(Isolation::Process)),
            Some(IsolationShortfall {
                required: Isolation::Container,
                observed: Some(Isolation::Process)
            })
        );
        assert!(shortfall(Isolation::Process, None).is_some());
    }

    #[test]
    fn the_policy_defaults_to_process() {
        let policy: VerificationPolicy = toml::from_str("").unwrap();
        assert_eq!(policy.isolation, Isolation::Process);
        let policy: VerificationPolicy = toml::from_str("isolation = \"container\"").unwrap();
        assert_eq!(policy.isolation, Isolation::Container);
        assert!(toml::from_str::<VerificationPolicy>("isolation = \"vm\"").is_err());
    }

    #[test]
    fn resources_fill_defaults_and_stay_within_the_maxima() {
        assert_eq!(Resources::default().limits(), Limits::DEFAULT);
        let declared = Resources {
            memory_mib: Some(2048),
            work_mib: Some(1024),
            timeout_seconds: None,
            ..Resources::default()
        };
        declared.validate().unwrap();
        let limits = declared.limits();
        assert_eq!(limits.memory_mib, 2048);
        assert_eq!(limits.processes, Limits::DEFAULT.processes);
        assert_eq!(limits.work_mib, Some(1024));
        assert!(limits.describe().ends_with("a 1024 MiB executable /work"));
        for resources in [
            Resources {
                memory_mib: Some(Limits::MAX.memory_mib + 1),
                ..Resources::default()
            },
            Resources {
                processes: Some(0),
                ..Resources::default()
            },
            Resources {
                work_mib: Some(Limits::MAX.work_mib.unwrap() + 1),
                timeout_seconds: None,
                ..Resources::default()
            },
        ] {
            assert!(resources.validate().is_err());
        }
    }

    #[test]
    fn enforcement_reports_each_control_once() {
        let control = |control, enforced| Control {
            control,
            enforced,
            limit: enforced.then_some(7),
            detail: "why".into(),
        };
        let held = Enforcement {
            controls: vec![
                control(ControlKind::Network, false),
                control(ControlKind::OpenFiles, true),
            ],
        };
        assert!(held.is_consistent());
        assert!(held.enforced(ControlKind::OpenFiles));
        assert!(!held.enforced(ControlKind::Network));
        assert!(!held.enforced(ControlKind::Memory));
        let twice = Enforcement {
            controls: vec![
                control(ControlKind::Network, true),
                control(ControlKind::Network, false),
            ],
        };
        assert!(!twice.is_consistent());
        let encoded = serde_json::to_string(&held).unwrap();
        assert!(encoded.contains(r#""control":"open_files""#), "{encoded}");
        assert!(!encoded.contains("null"), "{encoded}");
        assert_eq!(serde_json::from_str::<Enforcement>(&encoded).unwrap(), held);
        assert!(
            serde_json::from_str::<Enforcement>(r#"{"controls":[],"extra":1}"#).is_err(),
            "unknown fields are rejected"
        );
    }
}
