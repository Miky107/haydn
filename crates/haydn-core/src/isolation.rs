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
}
