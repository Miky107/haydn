//! The owning store's lease on a run. Every change the store records renews
//! it with a Clock reading. Expiry is reported, never acted on: ownership
//! still moves only by an explicit transfer (ADR 0054), so a lapsed lease
//! cannot let two stores act on the same run.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::ports::Clock;
use crate::transfer::Ownership;

/// How long a renewal keeps the lease current.
pub(super) const DURATION_MS: u64 = 30 * 60 * 1000;

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema)]
pub(super) struct Lease {
    renewed_at_ms: u64,
    duration_ms: u64,
}

impl Lease {
    pub(super) fn renewed_at_ms(&self) -> u64 {
        self.renewed_at_ms
    }

    /// A reading behind the last renewal keeps the later one.
    pub(super) fn renew(previous: Option<Self>, clock: &dyn Clock) -> Self {
        let now = clock.now_ms();
        Self {
            renewed_at_ms: previous.map_or(now, |lease| lease.renewed_at_ms.max(now)),
            duration_ms: DURATION_MS,
        }
    }

    /// Whether no change was recorded for a whole lease duration. A clock reading behind the
    /// last renewal is not expiry.
    pub(super) fn expired(self, clock: &dyn Clock) -> bool {
        clock.now_ms() > self.expires_at_ms()
    }

    fn expires_at_ms(self) -> u64 {
        self.renewed_at_ms.saturating_add(self.duration_ms)
    }
}

/// Whether this store's lease on the run is current at the observed clock
/// reading. Advisory: it changes no admission and no ownership.
#[derive(Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LeaseStatus {
    Current {
        renewed_at_ms: u64,
        expires_at_ms: u64,
        observed_at_ms: u64,
    },
    /// No change was recorded within the lease duration.
    Expired {
        renewed_at_ms: u64,
        expires_at_ms: u64,
        observed_at_ms: u64,
    },
    /// The clock reads before the last renewal; currency is unresolved.
    ClockBehind {
        renewed_at_ms: u64,
        observed_at_ms: u64,
    },
    /// The run has recorded no change since leases were introduced.
    Unrecorded { observed_at_ms: u64 },
    /// Another store owns the run; this store holds no lease on it.
    Released,
}

impl LeaseStatus {
    pub(super) fn observe(lease: Option<Lease>, ownership: &Ownership, clock: &dyn Clock) -> Self {
        if matches!(ownership, Ownership::Transferred { .. }) {
            return Self::Released;
        }
        let observed_at_ms = clock.now_ms();
        let Some(lease) = lease else {
            return Self::Unrecorded { observed_at_ms };
        };
        let renewed_at_ms = lease.renewed_at_ms;
        let expires_at_ms = lease.expires_at_ms();
        if observed_at_ms < renewed_at_ms {
            Self::ClockBehind {
                renewed_at_ms,
                observed_at_ms,
            }
        } else if observed_at_ms < expires_at_ms {
            Self::Current {
                renewed_at_ms,
                expires_at_ms,
                observed_at_ms,
            }
        } else {
            Self::Expired {
                renewed_at_ms,
                expires_at_ms,
                observed_at_ms,
            }
        }
    }
}
