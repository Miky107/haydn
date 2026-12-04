//! How long each verifier takes, as a tier (ADR 0102): fast, medium or slow.
//!
//! The tier comes from the median duration of the verifier's receipts, with
//! thresholds from the root policy's `[latency]` table, unless the policy
//! pins it. Red-green steps and the next-action advice prefer fast
//! verifiers; delivery requires every verifier the criteria name.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(
    Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Fast,
    Medium,
    Slow,
}

/// Whether a tier was observed in receipts or fixed by the policy.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Measured,
    Pinned,
    /// No receipt yet: the verifier counts as fast until it has one.
    Unmeasured,
}

/// The root policy's `[latency]` table.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LatencyPolicy {
    /// A verifier whose median is under this many seconds is fast.
    #[serde(default = "LatencyPolicy::fast")]
    pub fast_seconds: u32,
    /// Under this many seconds, and not fast, it is medium; else slow.
    #[serde(default = "LatencyPolicy::medium")]
    pub medium_seconds: u32,
    /// Verifier ids whose tier the policy fixes, whatever their receipts say.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pins: BTreeMap<String, Tier>,
}

impl LatencyPolicy {
    fn fast() -> u32 {
        10
    }

    fn medium() -> u32 {
        120
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Thresholds must rise; a table that does not is refused when read.
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.fast_seconds == 0 || self.fast_seconds >= self.medium_seconds {
            return Err("[latency] needs 0 < fast_seconds < medium_seconds");
        }
        Ok(())
    }
}

impl Default for LatencyPolicy {
    fn default() -> Self {
        Self {
            fast_seconds: Self::fast(),
            medium_seconds: Self::medium(),
            pins: BTreeMap::new(),
        }
    }
}

/// A verifier's tier and where it came from.
#[derive(Clone, Debug, Serialize, PartialEq, Eq, JsonSchema)]
pub struct Classified {
    pub verifier: String,
    pub tier: Tier,
    pub source: Source,
    /// The median receipt duration in milliseconds, when any receipt exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub median_ms: Option<u64>,
    /// How many receipts the median is of.
    pub receipts: usize,
}

/// The median of `durations`; the lower middle of an even count.
pub fn median(durations: &[u64]) -> Option<u64> {
    let mut sorted = durations.to_vec();
    sorted.sort_unstable();
    sorted.get(sorted.len().checked_sub(1)? / 2).copied()
}

/// `verifier`'s tier from its receipts' durations in milliseconds.
pub fn classify(policy: &LatencyPolicy, verifier: &str, durations_ms: &[u64]) -> Classified {
    let median_ms = median(durations_ms);
    let (tier, source) = if let Some(tier) = policy.pins.get(verifier) {
        (*tier, Source::Pinned)
    } else if let Some(ms) = median_ms {
        let tier = if ms < u64::from(policy.fast_seconds) * 1000 {
            Tier::Fast
        } else if ms < u64::from(policy.medium_seconds) * 1000 {
            Tier::Medium
        } else {
            Tier::Slow
        };
        (tier, Source::Measured)
    } else {
        (Tier::Fast, Source::Unmeasured)
    };
    Classified {
        verifier: verifier.to_owned(),
        tier,
        source,
        median_ms,
        receipts: durations_ms.len(),
    }
}

/// The verifiers a red-green step or an automatic check may run: the fast
/// ones, or all of them when none is fast, in the order given.
pub fn quick<'a>(classified: &'a [Classified]) -> Vec<&'a str> {
    let fast: Vec<&str> = classified
        .iter()
        .filter(|found| found.tier == Tier::Fast)
        .map(|found| found.verifier.as_str())
        .collect();
    if fast.is_empty() {
        classified
            .iter()
            .map(|found| found.verifier.as_str())
            .collect()
    } else {
        fast
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_median_is_the_lower_middle() {
        assert_eq!(median(&[]), None);
        assert_eq!(median(&[9, 1, 5]), Some(5));
        assert_eq!(median(&[4, 1, 3, 2]), Some(2));
    }

    #[test]
    fn thresholds_split_fast_medium_and_slow() {
        let policy = LatencyPolicy::default();
        let tier = |ms: u64| classify(&policy, "v", &[ms]).tier;
        assert_eq!(tier(9_999), Tier::Fast);
        assert_eq!(tier(10_000), Tier::Medium);
        assert_eq!(tier(119_999), Tier::Medium);
        assert_eq!(tier(120_000), Tier::Slow);
    }

    #[test]
    fn one_slow_outlier_does_not_move_the_median() {
        let found = classify(&LatencyPolicy::default(), "v", &[900, 1_200, 400_000]);
        assert_eq!((found.tier, found.source), (Tier::Fast, Source::Measured));
        assert_eq!(found.median_ms, Some(1_200));
    }

    #[test]
    fn a_pin_wins_over_the_receipts() {
        let mut policy = LatencyPolicy::default();
        policy.pins.insert("v".into(), Tier::Slow);
        let found = classify(&policy, "v", &[100]);
        assert_eq!((found.tier, found.source), (Tier::Slow, Source::Pinned));
    }

    #[test]
    fn a_verifier_without_receipts_counts_as_fast_so_it_gets_measured() {
        let found = classify(&LatencyPolicy::default(), "v", &[]);
        assert_eq!((found.tier, found.source), (Tier::Fast, Source::Unmeasured));
    }

    #[test]
    fn quick_prefers_fast_and_falls_back_to_all() {
        let policy = LatencyPolicy::default();
        let both = [
            classify(&policy, "a", &[50_000]),
            classify(&policy, "b", &[10]),
        ];
        assert_eq!(quick(&both), ["b"]);
        let slow = [classify(&policy, "a", &[500_000])];
        assert_eq!(quick(&slow), ["a"]);
    }

    #[test]
    fn thresholds_must_rise() {
        assert!(LatencyPolicy::default().validate().is_ok());
        let bad = LatencyPolicy {
            fast_seconds: 30,
            medium_seconds: 30,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
    }
}
