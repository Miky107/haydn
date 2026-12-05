//! What holds a result when a host's hooks do not (ADR 0105).
//!
//! A hook brings a rule forward; the command every harness runs to produce a
//! result is where the rule is enforced. [`RULES`] lists each rule a host hook
//! enforces and the commands that enforce it at the boundary, so a rule only a
//! hook holds is a defect a test finds. [`judge`] says when a run's hooks are
//! not firing, and every text here addresses the agent with what it can do.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The events a host's hooks can deliver.
pub const EVENTS: [&str; 7] = [
    "session-start",
    "prompt",
    "pre-tool",
    "post-tool",
    "stop",
    "delegate-stop",
    "answers",
];

/// One rule a host hook enforces, and where the CLI holds it always.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    /// The word a `// hook-rule:` comment names in the code that enforces it.
    pub id: &'static str,
    /// What the hook holds early.
    pub held_early: &'static str,
    /// The commands that hold it whatever the host. Each is a command of the
    /// executable, or a `git` hook, and a test proves it exists.
    pub boundary: &'static [&'static str],
    /// What the boundary does, as the agent meets it.
    pub boundary_holds: &'static str,
    /// Why no command holds it, for a rule that depends on the host.
    pub host_only: Option<&'static str>,
}

/// Every rule a host hook enforces. A hook that denies, holds or asks must be
/// listed here with its boundary, or say why it has none.
pub const RULES: &[Rule] = &[
    Rule {
        id: "stop-hold",
        held_early: "a turn that ends with a criterion or delivery requirement unmet",
        boundary: &["deliver", "handoff", "integrate", "graph", "report"],
        boundary_holds: "`deliver`, `handoff`, `integrate` and `graph done` refuse while a criterion has no receipt on the candidate; `report` marks every criterion without a receipt as unverified",
        host_only: None,
    },
    Rule {
        id: "egress",
        held_early: "a push, pull request body, issue or prompt that carries a secret",
        boundary: &["hook git-pre-push", "external"],
        boundary_holds: "the git `pre-push` hook Haydn installs scans every push with the same scanner; `external approve` scans the body it sends",
        host_only: None,
    },
    Rule {
        id: "operator-action",
        held_early: "a command the user confirms, which the agent runs and the user answers in the chat",
        boundary: &[
            "approve",
            "deliver",
            "revise-scope",
            "revise-policy",
            "decide",
        ],
        boundary_holds: "a command the user confirms refuses without a terminal or an answer the host reported (ADR 0083)",
        host_only: None,
    },
    Rule {
        id: "session-context",
        held_early: "what a starting session is told about its run and notes",
        boundary: &["continue", "status", "recall"],
        boundary_holds: "`continue` and `status` print the same run, next action and context",
        host_only: None,
    },
    Rule {
        id: "worktree",
        held_early: "an edit or command made outside the checkout and branch the run is bound to",
        boundary: &["status", "deliver"],
        boundary_holds: "`status` shows the drift and `deliver` refuses a candidate from the wrong worktree",
        host_only: None,
    },
    Rule {
        id: "scope-edit",
        held_early: "an edit outside the paths the run admits",
        boundary: &["deliver", "revise-scope"],
        boundary_holds: "`deliver` refuses a candidate that changes paths outside the run's scope until the run's scope is revised with the user's approval in the chat",
        host_only: None,
    },
    Rule {
        id: "policy-edit",
        held_early: "an edit to a project's policy file outside a run",
        boundary: &["revise-policy"],
        boundary_holds: "a policy change takes effect only when `revise-policy` adopts it, which the user approves in the chat",
        host_only: None,
    },
    Rule {
        id: "hook-self",
        held_early: "the agent running `haydn hook` to report events to itself",
        boundary: &["hook"],
        boundary_holds: "an answer is kept only when the host reports it through a hook payload the agent does not write",
        host_only: None,
    },
    Rule {
        id: "undelivered-commit",
        held_early: "a commit or push before the run records a local delivery",
        boundary: &[],
        boundary_holds: "",
        host_only: Some(
            "committing is a git action no Haydn command stands in front of; the pre-push hook scans what a push sends but does not require a delivery",
        ),
    },
    Rule {
        id: "advice",
        held_early: "a detector's one-time hold or advice about how the work is going (ADR 0070)",
        boundary: &[],
        boundary_holds: "",
        host_only: Some(
            "it is advice by design: no result depends on it, and the commands refuse without it",
        ),
    },
    Rule {
        id: "destructive-command",
        held_early: "a command that destroys work",
        boundary: &[],
        boundary_holds: "",
        host_only: Some(
            "it depends on the host's own permission system; Haydn lists it as uncovered where hooks do not run",
        ),
    },
];

/// A function that only passes on a verdict another function decided names
/// this instead of a rule.
pub const FORWARDS: &str = "forwards";

/// The rule named `id`.
pub fn rule(id: &str) -> Option<&'static Rule> {
    RULES.iter().find(|rule| rule.id == id)
}

/// Where Haydn's git `pre-push` hook stands in a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum GitHook {
    /// Installed and current.
    Installed,
    /// Not installed, and Haydn could not install it.
    NotInstalled { reason: String },
    /// `core.hooksPath` sends git to another directory, which Haydn does not
    /// write to.
    HooksPath {
        path: String,
        /// The directory is inside the repository's working tree.
        in_repository: bool,
    },
}

impl GitHook {
    /// What the agent can do about a gap, when there is one.
    pub fn advice(&self) -> Option<String> {
        match self {
            Self::Installed => None,
            Self::NotInstalled { reason } => Some(format!(
                "Haydn's git pre-push hook is not installed ({reason}), so a push is scanned only when a host hook sees it. Fix what the reason names; the next `haydn` command installs the hook."
            )),
            Self::HooksPath {
                path,
                in_repository: true,
            } => Some(format!(
                "git runs hooks from {path}, a directory this repository tracks, so Haydn did not write there. Add one line to its `pre-push` script as part of your change: `haydn hook git-pre-push \"$@\"`, with the hook's standard input passed through."
            )),
            Self::HooksPath {
                path,
                in_repository: false,
            } => Some(format!(
                "git runs hooks from {path}, outside this repository, so Haydn did not write there. Pushes are scanned only when a host hook sees them; ask the user in the chat before you add `haydn hook git-pre-push \"$@\"` to the `pre-push` script there."
            )),
        }
    }
}

/// How the run's hooks are doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum State {
    /// No host hook has reported in this checkout since the run started.
    #[serde(rename = "cli-only")]
    CliOnly,
    /// A hook binary older than the store refuses to read it, so it allows
    /// everything.
    #[serde(rename = "off (binary older than store)")]
    Off,
}

/// What the hooks of a host are not doing for a run, and what still holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Enforcement {
    pub state: State,
    /// What the host's hooks would hold early, and does not here.
    pub not_held_early: Vec<String>,
    /// What holds at the commands whatever the host does.
    pub still_holds: Vec<String>,
    /// What to do, addressed to the agent.
    pub advice: String,
}

impl Enforcement {
    /// One line for a text report.
    pub fn line(&self) -> String {
        match self.state {
            State::CliOnly => format!("enforcement: cli-only. {}", self.advice),
            State::Off => format!(
                "enforcement: off (binary older than store). {}",
                self.advice
            ),
        }
    }
}

/// What the commands saw of the hooks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sightings {
    /// When the run was opened, if its records say.
    pub run_opened_ms: Option<u64>,
    /// The latest time any host hook ran in this checkout.
    pub hook_seen_ms: Option<u64>,
    /// When a hook binary older than the store last failed to read it.
    pub skew_ms: Option<u64>,
}

/// Whether the run's hooks are firing; `None` when they are, or when the
/// commands have no sign they should be.
pub fn judge(seen: Sightings) -> Option<Enforcement> {
    let after = |at: Option<u64>, mark: u64| at.is_some_and(|at| at >= mark);
    let held = |state| {
        let (still, advice): (Vec<String>, String) = match state {
            State::Off => (
                still_holding(),
                format!(
                    "The hook binary this host runs is older than the store this run uses, so it allows every event. {NOT_EARLY} {STILL} Install the current release with the plugin's `scripts/install.sh`, or update the plugin; until then run `check` for each criterion before you report, and call none met without its receipt."
                ),
            ),
            State::CliOnly => (
                still_holding(),
                format!(
                    "No host hook has run in this checkout since this run opened. {NOT_EARLY} {STILL} Run `check` for each criterion before you report, say in your final report that hooks did not run, and call none met without its receipt."
                ),
            ),
        };
        Enforcement {
            state,
            not_held_early: RULES
                .iter()
                .map(|rule| rule.held_early.to_owned())
                .collect(),
            still_holds: still,
            advice,
        }
    };
    if let Some(skew) = seen.skew_ms
        && !after(seen.hook_seen_ms, skew)
    {
        return Some(held(State::Off));
    }
    let opened = seen.run_opened_ms?;
    (!after(seen.hook_seen_ms, opened)).then(|| held(State::CliOnly))
}

/// What no command stands in front of where hooks do not run.
pub const UNCOVERED_WITHOUT_HOOKS: &str = "Not covered without hooks: a command that destroys work depends on the host's own permissions, and a pull request or issue body sent with `gh` or `glab` is scanned only when it goes through `external approve`.";

/// What a hook would hold early, in a sentence.
const NOT_EARLY: &str = "Not held early: a turn that ends with an unmet criterion, a secret in a push or a body, an edit outside the run's scope, session context and chat approvals.";
/// What holds at the commands, in a sentence.
pub const STILL: &str = "Still held: `deliver`, `handoff`, `integrate` and `graph done` refuse an unmet criterion, `report` marks it unverified, and the git pre-push hook scans every push.";

fn still_holding() -> Vec<String> {
    RULES
        .iter()
        .filter(|rule| rule.host_only.is_none())
        .map(|rule| rule.boundary_holds.to_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(opened: Option<u64>, hook: Option<u64>, skew: Option<u64>) -> Sightings {
        Sightings {
            run_opened_ms: opened,
            hook_seen_ms: hook,
            skew_ms: skew,
        }
    }

    #[test]
    fn a_run_without_a_hook_since_it_opened_is_cli_only() {
        let found = judge(seen(Some(100), None, None)).unwrap();
        assert_eq!(found.state, State::CliOnly);
        let found = judge(seen(Some(100), Some(99), None)).unwrap();
        assert_eq!(found.state, State::CliOnly);
        assert!(judge(seen(Some(100), Some(100), None)).is_none());
        assert!(judge(seen(Some(100), Some(500), None)).is_none());
    }

    #[test]
    fn a_hook_older_than_the_store_is_off_until_a_newer_hook_runs() {
        let found = judge(seen(Some(100), Some(150), Some(200))).unwrap();
        assert_eq!(found.state, State::Off);
        assert!(judge(seen(Some(100), Some(250), Some(200))).is_none());
    }

    #[test]
    fn a_run_that_never_recorded_its_opening_is_judged_by_skew_only() {
        assert!(judge(seen(None, None, None)).is_none());
        assert!(judge(seen(None, None, Some(5))).is_some());
    }

    #[test]
    fn every_text_addresses_the_agent_and_no_one_else() {
        let found = judge(seen(Some(1), None, None)).unwrap();
        let mut texts = vec![found.advice.clone(), found.line()];
        for hook in [
            GitHook::HooksPath {
                path: ".husky".into(),
                in_repository: true,
            },
            GitHook::HooksPath {
                path: "/etc/hooks".into(),
                in_repository: false,
            },
            GitHook::NotInstalled {
                reason: "read-only".into(),
            },
        ] {
            texts.extend(hook.advice());
        }
        texts.extend(found.still_holds.clone());
        texts.extend(found.not_held_early.clone());
        for text in texts {
            for banned in [
                "the user runs",
                "the operator runs",
                "recommend",
                "you should ask the user to run",
            ] {
                assert!(!text.contains(banned), "{text}");
            }
        }
    }

    #[test]
    fn every_rule_has_a_boundary_or_says_why_it_has_none() {
        for rule in RULES {
            assert!(
                !rule.boundary.is_empty() || rule.host_only.is_some(),
                "{} is held only by a hook",
                rule.id
            );
            assert!(rule.boundary.is_empty() || !rule.boundary_holds.is_empty());
        }
        let mut ids: Vec<_> = RULES.iter().map(|rule| rule.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), RULES.len());
    }

    /// Every function that denies, holds or asks in a hook names the rule it
    /// enforces in a `// hook-rule: ID` comment, and the rule is in [`RULES`].
    /// A new hook rule with no entry fails here.
    #[test]
    fn every_function_that_denies_in_a_hook_names_its_rule() {
        let sources = [
            ("coordinator/hook.rs", include_str!("coordinator/hook.rs")),
            (
                "coordinator/egress.rs",
                include_str!("coordinator/egress.rs"),
            ),
            ("coordinator/guard.rs", include_str!("coordinator/guard.rs")),
            (
                "coordinator/observe.rs",
                include_str!("coordinator/observe.rs"),
            ),
            ("hooks.rs", include_str!("hooks.rs")),
        ];
        let mut untagged = Vec::new();
        for (name, text) in sources {
            let live = text.split("#[cfg(test)]").next().unwrap_or(text);
            let lines: Vec<&str> = live.lines().collect();
            let functions: Vec<usize> = lines
                .iter()
                .enumerate()
                .filter(|(_, line)| {
                    let line = line.trim_start();
                    line.starts_with("fn ")
                        || line.starts_with("pub fn ")
                        || line.starts_with("pub(super) fn ")
                        || line.starts_with("pub(crate) fn ")
                })
                .map(|(at, _)| at)
                .collect();
            for (index, begin) in functions.iter().enumerate() {
                let end = functions.get(index + 1).copied().unwrap_or(lines.len());
                // The comment and attributes above a function belong to it.
                let mut first = *begin;
                while first > 0 {
                    let above = lines[first - 1].trim_start();
                    if above.starts_with("//") || above.starts_with("#[") {
                        first -= 1;
                    } else {
                        break;
                    }
                }
                let body = lines[first..end].join("\n");
                let denies = body.contains("HookVerdict::Block(")
                    || body.contains("HookVerdict::Ask(")
                    || body.contains("Verdict::Block(")
                    || body.contains("Verdict::Ask(");
                if !denies {
                    continue;
                }
                let tagged = body
                    .lines()
                    .filter_map(|line| line.split("hook-rule:").nth(1))
                    .flat_map(|ids| ids.split(',').map(|id| id.trim().to_owned()))
                    .collect::<Vec<_>>();
                if tagged.is_empty() || tagged.iter().any(|id| id != FORWARDS && rule(id).is_none())
                {
                    untagged.push(format!("{name}: {}", lines[*begin].trim()));
                }
            }
        }
        assert!(
            untagged.is_empty(),
            "functions that deny in a hook without a `// hook-rule: ID` naming a rule of enforcement::RULES: {untagged:#?}"
        );
    }
}
