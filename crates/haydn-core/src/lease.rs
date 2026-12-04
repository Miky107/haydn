//! Leases on fired graph nodes and on integration slots (ADR 0097). A lease
//! is granted when a node is fired or a slot is taken, renewed by the owner's
//! activity, and read lazily: nothing runs on a timer. Every function here
//! is a pure decision over values and a clock reading.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How long a grant or a renewal keeps a lease live: 30 minutes.
pub const DEFAULT_TTL_MS: u64 = 30 * 60 * 1000;
/// The grace period after expiry is this many times the lease's TTL.
pub const GRACE_FACTOR: u64 = 2;
/// The longest lease a policy or a flag may ask for: one day.
pub const MAX_TTL_MS: u64 = 24 * 60 * 60 * 1000;

/// The exit code of a command that lost a race: its `--if-revision` was not
/// the run's revision, so it wrote nothing.
pub const EXIT_REVISION_CONFLICT: i32 = 3;

/// What an agent holds: a node it fired or an integration slot it took.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Lease {
    pub owner: String,
    pub granted_ms: u64,
    pub ttl_ms: u64,
    /// The worktree the owner said it works in, when it said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
}

/// The lock on one integration target branch (ADR 0097).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Lock {
    pub target: String,
    pub lease: Lease,
}

/// Where a lease stands at a clock reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    Live,
    /// Expired, but not by more than the grace period.
    InGrace,
    /// Expired by more than the grace period: `reclaim` may take it.
    Orphaned,
}

impl Standing {
    pub fn label(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::InGrace => "lease expired, in grace",
            Self::Orphaned => "orphaned: reclaimable",
        }
    }
}

/// A lease read at a clock reading.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Reading {
    pub owner: String,
    pub standing: Standing,
    pub label: String,
    pub granted_ms: u64,
    /// The last time the owner's activity renewed it, or the grant.
    pub renewed_ms: u64,
    pub expires_at_ms: u64,
    /// From this time on (exclusive) the lease is orphaned.
    pub reclaimable_after_ms: u64,
}

impl Lease {
    pub fn new(owner: &str, now_ms: u64, ttl_ms: u64, worktree: Option<String>) -> Self {
        Self {
            owner: owner.to_owned(),
            granted_ms: now_ms,
            ttl_ms,
            worktree,
        }
    }

    pub fn grace_ms(&self) -> u64 {
        self.ttl_ms.saturating_mul(GRACE_FACTOR)
    }

    /// The renewal that counts: the latest of the grant and the owner's own
    /// activity. Activity of anyone else is not in `by_owner`.
    pub fn renewed_ms(&self, activity: &[u64]) -> u64 {
        activity.iter().copied().fold(self.granted_ms, u64::max)
    }

    pub fn read(&self, activity: &[u64], now_ms: u64) -> Reading {
        let renewed_ms = self.renewed_ms(activity);
        let expires_at_ms = renewed_ms.saturating_add(self.ttl_ms);
        let reclaimable_after_ms = expires_at_ms.saturating_add(self.grace_ms());
        let standing = if now_ms <= expires_at_ms {
            Standing::Live
        } else if now_ms <= reclaimable_after_ms {
            Standing::InGrace
        } else {
            Standing::Orphaned
        };
        Reading {
            owner: self.owner.clone(),
            standing,
            label: standing.label().to_owned(),
            granted_ms: self.granted_ms,
            renewed_ms,
            expires_at_ms,
            reclaimable_after_ms,
        }
    }

    pub fn owned_by(&self, agent: &str) -> bool {
        self.owner == agent
    }
}

/// The activity times that renew a lease, keyed by the subject (`node:ID` or
/// `slot:TARGET`) and the agent that did it. Only the owner's entry is read,
/// so a renewal never extends another agent's lease.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Activity(BTreeMap<(String, String), Vec<u64>>);

impl Activity {
    pub fn note(&mut self, subject: &str, agent: &str, at_ms: u64) {
        self.0
            .entry((subject.to_owned(), agent.to_owned()))
            .or_default()
            .push(at_ms);
    }

    /// The times the lease's owner was active on `subject`.
    pub fn of(&self, subject: &str, lease: &Lease) -> &[u64] {
        self.0
            .get(&(subject.to_owned(), lease.owner.clone()))
            .map_or(&[], Vec::as_slice)
    }

    pub fn read(&self, subject: &str, lease: &Lease, now_ms: u64) -> Reading {
        lease.read(self.of(subject, lease), now_ms)
    }
}

/// Why an agent may not act on a lease it does not hold.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fenced {
    pub owner: String,
    pub agent: String,
}

/// The anti-steal fence: releasing or finishing a lease that is live or in
/// grace needs `--agent` to name the owner. Leaving the agent out does not
/// pass. A lease past grace has no live owner to protect, so an action that
/// names no agent passes; another agent still does not.
pub fn fence(reading: &Reading, agent: Option<&str>) -> Result<(), Fenced> {
    let refused = |agent: &str| Fenced {
        owner: reading.owner.clone(),
        agent: agent.to_owned(),
    };
    match agent {
        Some(agent) if reading.owner != agent => Err(refused(agent)),
        None if reading.standing != Standing::Orphaned => Err(refused("no agent")),
        _ => Ok(()),
    }
}

/// What `fire` or `slot take` does about a lease that already exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Claim {
    /// The same owner asks again: nothing changes.
    NoOp,
    /// Another agent holds it, live or in grace.
    Held(Reading),
    /// Another agent's lease is orphaned: only `reclaim` takes it.
    Orphaned(Reading),
}

pub fn claim(reading: &Reading, agent: &str) -> Claim {
    if reading.owner == agent {
        return Claim::NoOp;
    }
    match reading.standing {
        Standing::Orphaned => Claim::Orphaned(reading.clone()),
        _ => Claim::Held(reading.clone()),
    }
}

/// Whether `reclaim` may take the lease: only past grace.
pub fn reclaimable(reading: &Reading) -> bool {
    reading.standing == Standing::Orphaned
}

/// A duration such as `90s`, `30m` or `2h`, in milliseconds. At least one
/// second and at most a day.
pub fn parse_duration(text: &str) -> Result<u64, String> {
    let bad = || format!("`{text}` is not a duration: write 90s, 30m or 2h, up to 24h");
    let text = text.trim();
    let (digits, unit) = text.split_at(text.len().saturating_sub(1));
    let count: u64 = digits.parse().map_err(|_| bad())?;
    let ms = match unit {
        "s" => count.checked_mul(1000),
        "m" => count.checked_mul(60_000),
        "h" => count.checked_mul(3_600_000),
        _ => None,
    }
    .ok_or_else(bad)?;
    if !(1000..=MAX_TTL_MS).contains(&ms) {
        return Err(bad());
    }
    Ok(ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: u64 = 60_000;

    fn lease() -> Lease {
        Lease::new("a1", 0, 30 * M, None)
    }

    #[test]
    fn a_lease_is_live_until_its_ttl_then_in_grace_then_orphaned() {
        let lease = lease();
        assert_eq!(lease.read(&[], 30 * M).standing, Standing::Live);
        assert_eq!(lease.read(&[], 30 * M + 1).standing, Standing::InGrace);
        // grace is twice the TTL: reclaimable after 90 minutes of silence
        assert_eq!(lease.read(&[], 90 * M).standing, Standing::InGrace);
        assert_eq!(lease.read(&[], 90 * M + 1).standing, Standing::Orphaned);
        let reading = lease.read(&[], 0);
        assert_eq!(reading.expires_at_ms, 30 * M);
        assert_eq!(reading.reclaimable_after_ms, 90 * M);
    }

    #[test]
    fn activity_renews_to_now_plus_ttl_and_a_late_reading_never_shortens_it() {
        let lease = lease();
        let reading = lease.read(&[10 * M, 50 * M, 20 * M], 60 * M);
        assert_eq!(reading.renewed_ms, 50 * M);
        assert_eq!(reading.expires_at_ms, 80 * M);
        assert_eq!(reading.standing, Standing::Live);
    }

    #[test]
    fn only_the_owner_renews() {
        let lease = lease();
        let mut activity = Activity::default();
        activity.note("node:n1", "other", 100 * M);
        activity.note("node:n1", "a1", 5 * M);
        activity.note("node:n2", "a1", 100 * M);
        let reading = activity.read("node:n1", &lease, 40 * M);
        assert_eq!(reading.renewed_ms, 5 * M);
        assert_eq!(reading.standing, Standing::InGrace);
    }

    #[test]
    fn only_a_lease_past_grace_is_reclaimable() {
        let lease = lease();
        assert!(!reclaimable(&lease.read(&[], 10 * M)));
        assert!(!reclaimable(&lease.read(&[], 60 * M)));
        assert!(!reclaimable(&lease.read(&[], 90 * M)));
        assert!(reclaimable(&lease.read(&[], 91 * M)));
    }

    #[test]
    fn a_claim_by_the_owner_is_a_no_op_and_by_another_never_steals() {
        let lease = lease();
        assert_eq!(claim(&lease.read(&[], M), "a1"), Claim::NoOp);
        assert!(matches!(claim(&lease.read(&[], M), "b"), Claim::Held(_)));
        assert!(matches!(
            claim(&lease.read(&[], 60 * M), "b"),
            Claim::Held(_)
        ));
        assert!(matches!(
            claim(&lease.read(&[], 100 * M), "b"),
            Claim::Orphaned(_)
        ));
    }

    #[test]
    fn the_fence_needs_the_owner_while_the_lease_is_live_or_in_grace() {
        let lease = lease();
        let read = |at| lease.read(&[], at);
        for at in [M, 60 * M, 90 * M] {
            assert!(fence(&read(at), Some("a1")).is_ok());
            assert_eq!(
                fence(&read(at), Some("b")),
                Err(Fenced {
                    owner: "a1".to_owned(),
                    agent: "b".to_owned()
                })
            );
            // Leaving --agent out is not a way around it.
            assert!(fence(&read(at), None).is_err());
        }
        // Past grace no live owner is left to protect; another agent still may not.
        assert!(fence(&read(91 * M), None).is_ok());
        assert!(fence(&read(91 * M), Some("b")).is_err());
    }

    #[test]
    fn durations_parse_with_a_unit_and_bounds() {
        assert_eq!(parse_duration("30m"), Ok(30 * M));
        assert_eq!(parse_duration("90s"), Ok(90_000));
        assert_eq!(parse_duration("2h"), Ok(120 * M));
        for bad in ["", "30", "m", "0s", "25h", "-5m", "1.5h", "10x"] {
            assert!(parse_duration(bad).is_err(), "{bad}");
        }
    }
}
