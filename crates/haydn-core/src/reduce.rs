//! Minimal reproduction of a kept failing input (ADR 0102): delta debugging
//! (ddmin, Zeller and Hildebrandt 2002) over the lines of the input, with a
//! budget of runs. Nothing here knows what the input means.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Result;

/// The root policy's `[reduce]` table.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReducePolicy {
    /// The most replays one reduction may run.
    #[serde(default = "ReducePolicy::runs")]
    pub max_runs: u32,
}

impl ReducePolicy {
    fn runs() -> u32 {
        64
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for ReducePolicy {
    fn default() -> Self {
        Self {
            max_runs: Self::runs(),
        }
    }
}

/// What a reduction found.
#[derive(Debug, PartialEq, Eq)]
pub struct Reduction {
    /// The smallest failing input found, in the original line order.
    pub best: Vec<String>,
    /// Replays run; cached repeats are not run again.
    pub runs: u32,
    /// The budget ran out before the input was known to be 1-minimal.
    pub exhausted: bool,
    /// A replay could not be judged (the runner is missing, or the operator
    /// has to approve it): why the search stopped with `best` as it stood.
    pub stopped: Option<String>,
}

/// What a replay showed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observed {
    /// Whether the replay reported the kept case failed; `None` without a case report.
    pub case_failed: Option<bool>,
    pub exit_code: Option<i64>,
}

/// Whether `replay` fails the way `original` did: the same case failed, or,
/// when the replay reports no cases, the same non-zero exit code.
pub fn same_failure(original: &Observed, replay: &Observed) -> bool {
    match replay.case_failed {
        Some(failed) => failed,
        None => {
            replay.exit_code.is_some_and(|code| code != 0) && replay.exit_code == original.exit_code
        }
    }
}

/// The lines of `bytes`, each keeping its newline, or `None` when it is not UTF-8.
pub fn lines(bytes: &[u8]) -> Option<Vec<String>> {
    Some(
        std::str::from_utf8(bytes)
            .ok()?
            .split_inclusive('\n')
            .map(str::to_owned)
            .collect(),
    )
}

/// Shrink `lines`, which fail, to a smaller failing subset. `fails` runs one
/// candidate and says whether it still fails the same way; at most `budget`
/// distinct candidates are run, and an error from it stops the reduction at
/// the best input so far.
pub fn ddmin(
    lines: Vec<String>,
    budget: u32,
    mut fails: impl FnMut(&[String]) -> Result<bool>,
) -> Reduction {
    let mut seen: BTreeMap<Vec<String>, bool> = BTreeMap::new();
    let mut runs = 0;
    let mut exhausted = false;
    let mut stopped = None;
    let mut current = lines;
    let mut parts = 2;
    // Whether `candidate` fails; `None` when the budget is spent.
    let mut test = |candidate: &[String], runs: &mut u32| -> Result<Option<bool>> {
        if candidate.is_empty() {
            return Ok(Some(false));
        }
        if let Some(known) = seen.get(candidate) {
            return Ok(Some(*known));
        }
        if *runs >= budget {
            return Ok(None);
        }
        *runs += 1;
        let result = fails(candidate)?;
        seen.insert(candidate.to_vec(), result);
        Ok(Some(result))
    };
    'search: while current.len() >= 2 {
        let size = current.len().div_ceil(parts);
        let chunks: Vec<&[String]> = current.chunks(size).collect();
        let mut next = None;
        for (index, chunk) in chunks.iter().enumerate() {
            let tried = match test(chunk, &mut runs) {
                Ok(tried) => tried,
                Err(error) => {
                    stopped = Some(error.to_string());
                    break 'search;
                }
            };
            match tried {
                None => {
                    exhausted = true;
                    break 'search;
                }
                Some(true) => {
                    next = Some((chunk.to_vec(), 2));
                    break;
                }
                Some(false) => {}
            }
            if chunks.len() > 2 {
                let complement: Vec<String> = chunks
                    .iter()
                    .enumerate()
                    .filter(|(other, _)| *other != index)
                    .flat_map(|(_, chunk)| chunk.iter().cloned())
                    .collect();
                let tried = match test(&complement, &mut runs) {
                    Ok(tried) => tried,
                    Err(error) => {
                        stopped = Some(error.to_string());
                        break 'search;
                    }
                };
                match tried {
                    None => {
                        exhausted = true;
                        break 'search;
                    }
                    Some(true) => {
                        next = Some((complement, parts.saturating_sub(1).max(2)));
                        break;
                    }
                    Some(false) => {}
                }
            }
        }
        match next {
            Some((smaller, granularity)) => {
                current = smaller;
                parts = granularity;
            }
            None if parts >= current.len() => break,
            None => parts = (parts * 2).min(current.len()),
        }
    }
    Reduction {
        best: current,
        runs,
        exhausted,
        stopped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbered(count: usize) -> Vec<String> {
        (1..=count).map(|n| format!("line {n}\n")).collect()
    }

    fn contains_all(needed: &'static [&'static str]) -> impl FnMut(&[String]) -> Result<bool> {
        move |candidate| {
            Ok(needed
                .iter()
                .all(|line| candidate.iter().any(|have| have.trim_end() == *line)))
        }
    }

    #[test]
    fn forty_lines_shrink_to_the_one_failing_line() {
        let found = ddmin(numbered(40), 64, contains_all(&["line 17"]));
        assert_eq!(found.best, ["line 17\n"]);
        assert!(!found.exhausted);
        assert!(found.runs <= 64);
    }

    #[test]
    fn two_lines_that_must_stay_together_are_both_kept() {
        let found = ddmin(numbered(40), 64, contains_all(&["line 3", "line 30"]));
        assert_eq!(found.best, ["line 3\n", "line 30\n"]);
    }

    #[test]
    fn a_spent_budget_reports_the_best_input_so_far() {
        let found = ddmin(numbered(40), 3, contains_all(&["line 17"]));
        assert!(found.exhausted);
        assert_eq!(found.runs, 3);
        assert!(found.best.len() < 40);
        assert!(found.best.contains(&"line 17\n".to_owned()));
    }

    #[test]
    fn an_input_that_cannot_shrink_is_returned_whole_and_never_empty() {
        let all = numbered(4);
        let found = ddmin(all.clone(), 64, |candidate| Ok(candidate.len() == 4));
        assert_eq!(found.best, all);
    }

    #[test]
    fn an_error_from_a_replay_stops_the_reduction_at_the_best_input_so_far() {
        let mut calls = 0;
        let found = ddmin(numbered(8), 64, |candidate| {
            calls += 1;
            if calls == 1 {
                Ok(true)
            } else {
                let _ = candidate;
                Err("needs approval".into())
            }
        });
        assert_eq!(found.stopped.as_deref(), Some("needs approval"));
        assert_eq!(found.best.len(), 4);
    }

    #[test]
    fn the_same_failure_is_the_same_case_or_the_same_exit_code() {
        let original = Observed {
            case_failed: Some(true),
            exit_code: Some(1),
        };
        let case = |failed| Observed {
            case_failed: Some(failed),
            exit_code: Some(1),
        };
        assert!(same_failure(&original, &case(true)));
        assert!(!same_failure(&original, &case(false)));
        let exit = |code| Observed {
            case_failed: None,
            exit_code: code,
        };
        assert!(same_failure(&original, &exit(Some(1))));
        assert!(!same_failure(&original, &exit(Some(2))));
        assert!(!same_failure(&original, &exit(None)));
        let passing = Observed {
            case_failed: None,
            exit_code: Some(0),
        };
        assert!(!same_failure(
            &Observed {
                exit_code: Some(0),
                ..original
            },
            &passing
        ));
    }

    #[test]
    fn lines_keep_their_newlines_and_reject_non_text() {
        assert_eq!(lines(b"a\nb").unwrap(), ["a\n", "b"]);
        assert!(lines(&[0xff, 0xfe]).is_none());
    }
}
