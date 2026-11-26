//! How strongly an approved verification is isolated from the host.
//!
//! A container is recommended; a host process in a scratch checkout is accepted
//! unless the root policy asks for more.

use schemars::JsonSchema;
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
}

/// The runtime an approval asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    Container,
    Process,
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
        let selection = select(Runtime::Auto, probe);
        Self {
            container_runtime_responded: selection.isolation == Isolation::Container,
            warning: selection.warning,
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

/// `[verifications.resources]`: container limits a verifier needs beyond
/// [`Limits::DEFAULT`]. A preset or the root policy declares them, the
/// operator approves them, and the receipt records them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Resources {
    /// Memory in MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mib: Option<u32>,
    /// The most processes the container may run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processes: Option<u32>,
    /// Size of `/tmp` in MiB. It still cannot hold executables.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmp_mib: Option<u32>,
    /// Size in MiB of a writable `/work` that can hold executables, such
    /// as build output. Without it the container has no `/work`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_mib: Option<u32>,
}

impl Resources {
    pub fn validate(&self) -> crate::Result<()> {
        let max = Limits::MAX;
        for (value, bound, name) in [
            (self.memory_mib, max.memory_mib, "memory_mib"),
            (self.processes, max.processes, "processes"),
            (self.tmp_mib, max.tmp_mib, "tmp_mib"),
            (self.work_mib, max.work_mib.unwrap_or(0), "work_mib"),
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
        }
    }
}

/// The resource limits one container runs under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub memory_mib: u32,
    pub processes: u32,
    pub tmp_mib: u32,
    /// The executable `/work` directory, when one is mounted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_mib: Option<u32>,
}

impl Limits {
    /// What a verifier gets without `[verifications.resources]`.
    pub const DEFAULT: Self = Self {
        memory_mib: 256,
        processes: 64,
        tmp_mib: 64,
        work_mib: None,
    };
    /// The most any declaration can ask for.
    pub const MAX: Self = Self {
        memory_mib: 8192,
        processes: 4096,
        tmp_mib: 4096,
        work_mib: Some(16384),
    };

    pub fn describe(&self) -> String {
        let mut text = format!(
            "{} MiB of memory, {} processes, a {} MiB /tmp",
            self.memory_mib, self.processes, self.tmp_mib
        );
        if let Some(work) = self.work_mib {
            text.push_str(&format!(", a {work} MiB executable /work"));
        }
        text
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
    fn a_missing_container_runtime_is_only_a_warning() {
        let missing = RuntimeReadiness::probe(&Probe::new(Err("no docker".into())));
        assert!(!missing.container_runtime_responded);
        assert_eq!(
            missing.warning.map(|warning| warning.reason),
            Some(WarningReason::ContainerRuntimeUnavailable)
        );
        let present = RuntimeReadiness::probe(&Probe::new(Ok(())));
        assert!(present.container_runtime_responded);
        assert_eq!(present.warning, None);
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
                ..Resources::default()
            },
        ] {
            assert!(resources.validate().is_err());
        }
    }
}
