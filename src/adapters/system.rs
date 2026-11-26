//! System sources the core receives through ports: random identifiers and the clock.

use std::time::{SystemTime, UNIX_EPOCH};

use uuid::Uuid;

use haydn_core::coordinator::ports::{Clock, Ids};

/// Random version-4 UUIDs.
pub struct RandomIds;

impl Ids for RandomIds {
    fn new_id(&self) -> String {
        Uuid::new_v4().to_string()
    }
}

/// The host wall clock. A reading before the epoch reads as zero.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| {
                u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
            })
    }
}

/// A clock pinned to one reading, selected by the composition root for reproducible runs.
pub struct FixedClock(pub u64);

impl Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        self.0
    }
}
