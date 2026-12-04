//! Measurements Haydn runs itself: the alternating order of the two sides,
//! and the set built from what the measuring verifier printed. The agent
//! publishes sets with `record`; only a set built here is marked as run by
//! Haydn.

use super::*;

/// Samples per side when the protocol does not say.
pub const DEFAULT_SAMPLES: u32 = 5;
/// The fewest samples per side of a protocol that is not a rough estimate.
pub const MIN_SAMPLES: u32 = 5;
/// The default noise limit: half a busy core per core.
pub(super) const DEFAULT_NOISY_BP: u32 = 5_000;

/// One run of the measuring verifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Turn {
    /// From 1; the baseline and the candidate of one round are a pair.
    pub round: u32,
    pub role: Role,
}

/// The order of the runs: baseline, candidate, baseline, candidate, ...
/// Alternating spreads drift in the machine over both sides.
pub fn schedule(samples: u32) -> Vec<Turn> {
    (1..=samples)
        .flat_map(|round| {
            [Role::Baseline, Role::Candidate]
                .into_iter()
                .map(move |role| Turn { round, role })
        })
        .collect()
}

impl Protocol {
    /// Samples per side.
    pub fn samples(&self) -> u32 {
        self.measuring
            .as_ref()
            .and_then(|measuring| measuring.samples)
            .unwrap_or(DEFAULT_SAMPLES)
    }

    /// The load per core above which a set is noisy, in basis points.
    pub fn noisy_limit_bp(&self) -> u64 {
        u64::from(self.noisy_load_per_core_bp.unwrap_or(DEFAULT_NOISY_BP))
    }
}

/// What Haydn knows about a run and the verifier cannot say.
pub struct Identity {
    pub id: String,
    pub variant: String,
    pub role: Role,
    pub phase: Phase,
    /// The tree the verifier ran on.
    pub subject: String,
    pub started_ms: u64,
    pub finished_ms: u64,
    pub execution: Execution,
}

/// The fields Haydn fills in; a verifier that prints one is refused, so a
/// set cannot claim to be something it was not.
const OWNED: [&str; 10] = [
    "id",
    "variant",
    "role",
    "phase",
    "protocol_version",
    "subject",
    "started_ms",
    "finished_ms",
    "executed_by",
    "execution",
];

/// The set a measuring verifier printed, completed with what Haydn observed
/// and marked as run by Haydn.
pub fn executed_set(
    protocol: &Protocol,
    stdout: &str,
    truncated: bool,
    identity: Identity,
) -> Result<MeasurementSet> {
    if truncated {
        return Err("the verifier's output was cut short, so it holds no whole sample set".into());
    }
    crate::strict_json::validate(stdout.as_bytes())?;
    let mut value: serde_json::Value = serde_json::from_str(stdout)
        .map_err(|error| format!("the verifier did not print one JSON sample set: {error}"))?;
    let Some(object) = value.as_object_mut() else {
        return Err("the verifier prints one JSON object, a measurement sample set".into());
    };
    if let Some(field) = OWNED.iter().find(|field| object.contains_key(**field)) {
        return Err(format!(
            "the verifier printed `{field}`, which Haydn sets; print the measured data only"
        )
        .into());
    }
    let mut put = |field: &str, value: serde_json::Value| {
        object.insert(field.to_owned(), value);
    };
    put("id", identity.id.into());
    put("variant", identity.variant.into());
    put("role", serde_json::to_value(identity.role)?);
    put("phase", serde_json::to_value(identity.phase)?);
    put("protocol_version", protocol.version.into());
    put("subject", identity.subject.into());
    put("started_ms", identity.started_ms.into());
    put("finished_ms", identity.finished_ms.into());
    put("executed_by", serde_json::to_value(ExecutedBy::Haydn)?);
    put("execution", serde_json::to_value(identity.execution)?);
    serde_json::from_value(value)
        .map_err(|error| format!("the printed sample set does not fit the format: {error}").into())
}
