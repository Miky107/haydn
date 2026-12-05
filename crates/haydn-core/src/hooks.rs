//! The hook protocol `haydn hook` speaks: a host's hook payload on stdin
//! and its decision on stdout. Unknown payload fields are ignored, so a
//! host that adds fields keeps working; an allow prints nothing, except
//! at a stop, where hosts that require a reply get `{"continue":true}`.
//! A tool call that finished (`post-tool-use`) is recorded, never refused.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::coordinator::{HookEvent, HookVerdict, Observed, Reply};

/// The hook point a host calls `haydn hook` from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookPoint {
    /// The agent, or a delegated agent, is about to end its turn.
    Stop,
    /// A tool call is about to run.
    PreToolUse,
    /// A tool call has run.
    PostToolUse,
    /// A session starts, resumes, or continues after a compaction.
    SessionStart,
    /// The user sent a message.
    UserPromptSubmit,
}

impl HookPoint {
    /// Where a notice reaches the agent once per turn, not once per tool call.
    pub fn announces_enforcement(self) -> bool {
        matches!(self, Self::SessionStart | Self::UserPromptSubmit)
    }
}

impl FromStr for HookPoint {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, String> {
        match name {
            "stop" => Ok(Self::Stop),
            "pre-tool-use" => Ok(Self::PreToolUse),
            "post-tool-use" => Ok(Self::PostToolUse),
            "session-start" => Ok(Self::SessionStart),
            "user-prompt-submit" => Ok(Self::UserPromptSubmit),
            _ => Err(format!(
                "unknown hook event `{name}`; use stop, pre-tool-use, post-tool-use, user-prompt-submit or session-start"
            )),
        }
    }
}

/// The fields of a host hook payload a decision reads.
#[derive(Debug, Deserialize)]
pub struct HookInput {
    /// Absent from some payloads; the caller falls back to its own.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub stop_hook_active: bool,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub tool_input: Option<ToolInput>,
    /// Why a session starts: `compact` after a context compaction.
    #[serde(default)]
    pub source: Option<String>,
    /// The host's session identifier.
    #[serde(default)]
    pub session_id: Option<String>,
    /// The host's identifier of the tool call, the same at its pre and post hooks.
    #[serde(default)]
    pub tool_use_id: Option<String>,
    /// `SubagentStop` when a delegated agent stops.
    #[serde(default)]
    pub hook_event_name: Option<String>,
    /// Present in the payloads of a delegated agent.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// The agent's final reply, which a detector reads and nothing keeps.
    #[serde(default)]
    pub last_assistant_message: Option<String>,
    /// What the user typed, read for an answer to an approval request and kept by nothing.
    #[serde(default)]
    pub prompt: Option<String>,
    /// The model the session runs, when the host says.
    #[serde(default)]
    pub model: Option<String>,
    /// The host's file of this session's transcript, bound to the run, and
    /// read by the delegation lint to tell a pasted history from a brief.
    #[serde(default)]
    pub transcript_path: Option<PathBuf>,
    /// What a tool returned; read only for the user's answers to a question.
    #[serde(default)]
    pub tool_response: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
pub struct ToolInput {
    #[serde(default)]
    file_path: Option<PathBuf>,
    #[serde(default)]
    notebook_path: Option<PathBuf>,
    /// Where other hosts' read tools name the file (`path`, `filePath`).
    #[serde(default)]
    path: Option<PathBuf>,
    #[serde(default, rename = "filePath")]
    file_path_camel: Option<PathBuf>,
    #[serde(default)]
    command: Option<CommandLine>,
    /// The skill a `Skill` call loads.
    #[serde(default)]
    skill: Option<String>,
    /// The kind of agent an `Agent` call launches.
    #[serde(default)]
    subagent_type: Option<String>,
    #[serde(default)]
    description: Option<String>,
    /// The model an `Agent` call asks for.
    #[serde(default)]
    model: Option<String>,
    /// What an `Agent` call tells the agent it launches; read by the delegation
    /// lint and scanned for secrets, never kept.
    #[serde(default)]
    prompt: Option<String>,
    /// Every other field; a host that names the launch's text differently
    /// still has it scanned.
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

impl ToolInput {
    /// The text a delegation carries: its prompt and every other string the
    /// call holds, apart from the names Haydn already records.
    fn delegated_text(&self) -> Option<String> {
        fn strings(value: &serde_json::Value, found: &mut Vec<String>) {
            match value {
                serde_json::Value::String(text) => found.push(text.clone()),
                serde_json::Value::Array(items) => items.iter().for_each(|v| strings(v, found)),
                serde_json::Value::Object(map) => map.values().for_each(|v| strings(v, found)),
                _ => {}
            }
        }
        let mut found: Vec<String> = self.prompt.iter().cloned().collect();
        self.other
            .values()
            .for_each(|value| strings(value, &mut found));
        found.retain(|text| !text.is_empty());
        (!found.is_empty()).then(|| found.join("\n"))
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum CommandLine {
    Text(String),
    Argv(Vec<String>),
}

impl CommandLine {
    fn text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Argv(argv) => argv.join(" "),
        }
    }
}

impl HookInput {
    /// The shell command a tool call runs, when it is one.
    pub fn command_text(&self) -> Option<String> {
        self.tool_input
            .as_ref()?
            .command
            .as_ref()
            .map(CommandLine::text)
    }

    /// What a tool returned, as text: a string, or its output streams.
    pub fn response_text(&self) -> Option<String> {
        let response = self.tool_response.as_ref()?;
        match response {
            serde_json::Value::String(text) => Some(text.clone()),
            other => Some(
                ["stdout", "stderr", "output", "content"]
                    .iter()
                    .filter_map(|key| other.get(*key))
                    .map(|value| {
                        value
                            .as_str()
                            .map_or_else(|| value.to_string(), str::to_owned)
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
        }
    }

    /// The event this payload reports at `point`, or `None` for a tool
    /// call no policy looks at. Relative paths are joined to `cwd`.
    pub fn event(&self, point: HookPoint) -> Option<HookEvent> {
        match point {
            HookPoint::Stop => {
                return Some(HookEvent::Stop {
                    active: self.stop_hook_active,
                    delegated: self.hook_event_name.as_deref() == Some("SubagentStop")
                        || self.agent_id.is_some(),
                    reply: self.last_assistant_message.clone(),
                });
            }
            HookPoint::SessionStart => {
                return Some(HookEvent::SessionStart {
                    compacted: self.source.as_deref() == Some("compact"),
                    brief_cap: crate::memory::Policy::default().brief_cap,
                });
            }
            HookPoint::UserPromptSubmit => {
                return self
                    .prompt
                    .clone()
                    .map(|prompt| HookEvent::Answered(Reply::Message(prompt)));
            }
            HookPoint::PreToolUse | HookPoint::PostToolUse => {}
        }
        if point == HookPoint::PostToolUse && self.tool_name.as_deref() == Some("AskUserQuestion") {
            return self
                .answers()
                .map(|answers| HookEvent::Answered(Reply::Questions(answers)));
        }
        let input = self.tool_input.as_ref()?;
        let command = input.command.as_ref().map(CommandLine::text);
        let after = point == HookPoint::PostToolUse;
        let paths: Vec<PathBuf> = match self.tool_name.as_deref()? {
            "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => input
                .file_path
                .iter()
                .chain(&input.notebook_path)
                .cloned()
                .collect(),
            "apply_patch" => patch_paths(&command?),
            // A finished read is recorded for the paths that are agent text; a read
            // before it ran is nothing (ADR 0094).
            "Read" | "read" | "View" | "view" if after => {
                let path = input
                    .file_path
                    .as_ref()
                    .or(input.path.as_ref())
                    .or(input.file_path_camel.as_ref())?;
                let cwd = self.cwd.as_deref().unwrap_or(Path::new("."));
                return Some(HookEvent::Observe(Observed::Read(vec![cwd.join(path)])));
            }
            "Bash" if !after => return Some(HookEvent::Shell { command: command? }),
            "Skill" if after => {
                let name = input.skill.as_deref()?.trim();
                return (!name.is_empty())
                    .then(|| HookEvent::Observe(Observed::Skill(name.to_owned())));
            }
            "Agent" | "Task" if !after => {
                return Some(HookEvent::Observe(Observed::Delegate {
                    subagent_type: input.subagent_type.clone(),
                    description: input.description.clone().unwrap_or_default(),
                    model: input.model.clone().filter(|model| !model.trim().is_empty()),
                    prompt: input.delegated_text(),
                }));
            }
            _ => return None,
        };
        let cwd = self.cwd.as_deref().unwrap_or(Path::new("."));
        let paths = paths.iter().map(|path| cwd.join(path)).collect();
        Some(if after {
            HookEvent::Observe(Observed::Edited(paths))
        } else {
            HookEvent::Edit { paths }
        })
    }
}

impl HookInput {
    /// The user's answers to a question the agent asked: each question's text and the
    /// answer chosen or typed. Absent when the host reports none.
    fn answers(&self) -> Option<Vec<(String, String)>> {
        let answers = self.tool_response.as_ref()?.get("answers")?.as_object()?;
        Some(
            answers
                .iter()
                .map(|(question, answer)| {
                    let answer = match answer {
                        serde_json::Value::String(text) => text.clone(),
                        serde_json::Value::Array(items) => items
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", "),
                        _ => String::new(),
                    };
                    (question.clone(), answer)
                })
                .collect(),
        )
    }
}

/// Whether the payload `raw` of a tool call about to run is a send the
/// egress edge looks at; a hook that fails on it holds it (ADR 0101).
pub fn send_held(point: HookPoint, raw: &[u8], model_clis: &[String]) -> Option<()> {
    if point != HookPoint::PreToolUse {
        return None;
    }
    let input: HookInput = serde_json::from_slice(raw).ok()?;
    let event = input.event(point)?;
    crate::coordinator::is_send(&event, model_clis).then_some(())
}

/// The files a patch envelope adds, updates, deletes, or moves to.
fn patch_paths(patch: &str) -> Vec<PathBuf> {
    const MARKERS: [&str; 4] = [
        "*** Add File: ",
        "*** Update File: ",
        "*** Delete File: ",
        "*** Move to: ",
    ];
    patch
        .lines()
        .filter_map(|line| {
            MARKERS
                .iter()
                .find_map(|marker| line.strip_prefix(marker))
                .map(|path| PathBuf::from(path.trim()))
        })
        .collect()
}

/// What `haydn hook` prints for the host.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(untagged)]
pub enum HookOutput {
    /// Keep the agent working at a stop.
    Hold(Hold),
    /// Refuse a tool call.
    Deny(Deny),
    /// Let a stop through.
    Proceed(Proceed),
    /// Add context to a starting session.
    Advise(Advise),
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Hold {
    pub decision: Block,
    pub reason: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Block {
    Block,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Deny {
    pub hook_specific_output: ToolDecision,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolDecision {
    pub hook_event_name: ToolHook,
    pub permission_decision: Permission,
    pub permission_decision_reason: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub enum ToolHook {
    PreToolUse,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Deny,
    Ask,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Proceed {
    #[serde(rename = "continue")]
    pub proceed: bool,
    /// What the host shows the user when a stop passes: the action the
    /// run waits on them for (ADR 0089).
    #[serde(
        default,
        rename = "systemMessage",
        skip_serializing_if = "Option::is_none"
    )]
    pub system_message: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Advise {
    pub hook_specific_output: SessionContext,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionContext {
    pub hook_event_name: ContextHook,
    pub additional_context: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
pub enum ContextHook {
    SessionStart,
    PreToolUse,
    PostToolUse,
    UserPromptSubmit,
}

/// What a refusal that names a `haydn` command adds: an agent that holds no
/// skill has no wrapper on its path, and the host's variable for the plugin's
/// directory is set for hooks, not for the shell an agent runs.
const WHERE_HAYDN_IS: &str = " (`haydn` is the `haydn` skill's `scripts/haydn`.)";

fn says_where_haydn_is(text: String) -> String {
    if text.contains("`haydn ") || text.contains("`haydn`") {
        text + WHERE_HAYDN_IS
    } else {
        text
    }
}

/// The reply for a verdict at `point`; `None` prints nothing.
pub fn reply(point: HookPoint, verdict: HookVerdict) -> Option<HookOutput> {
    reply_for(point, verdict, false)
}

/// The reply where the host can ask the user; elsewhere an ask is a deny,
/// so a host that does not know the word never lets the command through.
/// hook-rule: forwards
pub fn reply_for(point: HookPoint, verdict: HookVerdict, can_ask: bool) -> Option<HookOutput> {
    // Whatever Haydn tells the agent passes the redactor (ADR 0101).
    let clean = |text: String| crate::redact::redact(&text).0;
    let verdict = match verdict {
        HookVerdict::Block(text) => HookVerdict::Block(says_where_haydn_is(clean(text))),
        HookVerdict::Advise(text) => HookVerdict::Advise(clean(text)),
        HookVerdict::Ask(text) => HookVerdict::Ask(says_where_haydn_is(clean(text))),
        other => other,
    };
    let verdict = match verdict {
        HookVerdict::Ask(reason) if point == HookPoint::PreToolUse && can_ask => {
            return Some(HookOutput::Deny(Deny {
                hook_specific_output: ToolDecision {
                    hook_event_name: ToolHook::PreToolUse,
                    permission_decision: Permission::Ask,
                    permission_decision_reason: reason,
                },
            }));
        }
        HookVerdict::Ask(reason) => HookVerdict::Block(reason),
        other => other,
    };
    match (point, verdict) {
        (HookPoint::Stop, HookVerdict::Block(reason)) => Some(HookOutput::Hold(Hold {
            decision: Block::Block,
            reason,
        })),
        (HookPoint::Stop, HookVerdict::Allow) => Some(HookOutput::Proceed(Proceed {
            proceed: true,
            system_message: None,
        })),
        (HookPoint::PreToolUse, HookVerdict::Block(reason)) => Some(HookOutput::Deny(Deny {
            hook_specific_output: ToolDecision {
                hook_event_name: ToolHook::PreToolUse,
                permission_decision: Permission::Deny,
                permission_decision_reason: reason,
            },
        })),
        (
            point @ (HookPoint::SessionStart
            | HookPoint::PreToolUse
            | HookPoint::PostToolUse
            | HookPoint::UserPromptSubmit),
            HookVerdict::Advise(context),
        ) => Some(HookOutput::Advise(Advise {
            hook_specific_output: SessionContext {
                hook_event_name: match point {
                    HookPoint::SessionStart => ContextHook::SessionStart,
                    HookPoint::PreToolUse => ContextHook::PreToolUse,
                    HookPoint::UserPromptSubmit => ContextHook::UserPromptSubmit,
                    _ => ContextHook::PostToolUse,
                },
                additional_context: context,
            },
        })),
        (HookPoint::Stop, HookVerdict::Release(said)) => Some(HookOutput::Proceed(Proceed {
            proceed: true,
            system_message: Some(said),
        })),
        (HookPoint::Stop, HookVerdict::Advise(_) | HookVerdict::Ask(_)) => {
            Some(HookOutput::Proceed(Proceed {
                proceed: true,
                system_message: None,
            }))
        }
        (
            HookPoint::PreToolUse
            | HookPoint::PostToolUse
            | HookPoint::SessionStart
            | HookPoint::UserPromptSubmit,
            _,
        ) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(point: &str, payload: &str) -> Option<HookEvent> {
        serde_json::from_str::<HookInput>(payload)
            .unwrap()
            .event(point.parse().unwrap())
    }

    #[test]
    fn a_launch_under_another_hosts_field_names_is_still_read() {
        let payload = r#"{"cwd":"/r","tool_name":"Task","tool_input":{"agent":"x","instructions":"do it","extra":{"notes":["a","b"]}}}"#;
        assert!(matches!(
            event("pre-tool-use", payload),
            Some(HookEvent::Observe(Observed::Delegate { prompt: Some(prompt), .. })) if prompt == "x\ndo it\na\nb" || prompt.contains("do it")
        ));
    }

    #[test]
    fn a_launch_carries_its_prompt_for_the_edge_and_a_failed_hook_holds_a_send() {
        let payload = r#"{"cwd":"/r","tool_name":"Task","tool_input":{"subagent_type":"x","description":"d","prompt":"do it","model":"opus"}}"#;
        assert!(matches!(
            event("pre-tool-use", payload),
            Some(HookEvent::Observe(Observed::Delegate { prompt: Some(prompt), .. })) if prompt == "do it"
        ));
        let tools = ["tool-a".to_owned()];
        let held = |point, raw: &str| send_held(point, raw.as_bytes(), &tools).is_some();
        assert!(held(HookPoint::PreToolUse, payload));
        assert!(!held(HookPoint::PostToolUse, payload));
        for (command, send) in [
            ("git push origin main", true),
            ("gh pr comment 1 -b x", true),
            ("tool-a exec hi", true),
            ("git status", false),
        ] {
            let raw = format!(
                r#"{{"cwd":"/r","tool_name":"Bash","tool_input":{{"command":"{command}"}}}}"#
            );
            assert_eq!(held(HookPoint::PreToolUse, &raw), send, "{command}");
        }
        assert!(!held(HookPoint::PreToolUse, "not json"));
    }

    #[test]
    fn what_the_agent_is_told_never_holds_a_secret() {
        let token = format!("{}{}", "ghp_", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6");
        for verdict in [
            HookVerdict::Block(format!("no {token}")),
            HookVerdict::Advise(format!("see {token}")),
        ] {
            let output = reply_for(HookPoint::PreToolUse, verdict, false).unwrap();
            let text = serde_json::to_string(&output).unwrap();
            assert!(!text.contains(&token) && text.contains("[redacted:github_token]"));
        }
    }

    #[test]
    fn tool_payloads_become_edits_and_shell_commands() {
        let edit = event(
            "pre-tool-use",
            r#"{"cwd":"/r","tool_name":"Edit","tool_input":{"file_path":"src/a.rs","old_string":"x"}}"#,
        );
        assert!(
            matches!(edit, Some(HookEvent::Edit { paths }) if paths == [PathBuf::from("/r/src/a.rs")])
        );
        let patch = event(
            "pre-tool-use",
            r#"{"cwd":"/r","tool_name":"apply_patch","tool_input":{"command":"*** Begin Patch\n*** Update File: a.rs\n*** Move to: b.rs\n*** Add File: /abs/c.rs\n*** End Patch"}}"#,
        );
        let expected = ["/r/a.rs", "/r/b.rs", "/abs/c.rs"].map(PathBuf::from);
        assert!(matches!(patch, Some(HookEvent::Edit { paths }) if paths == expected));
        let shell = event(
            "pre-tool-use",
            r#"{"cwd":"/r","tool_name":"Bash","tool_input":{"command":["git","push"]}}"#,
        );
        assert!(matches!(shell, Some(HookEvent::Shell { command }) if command == "git push"));
        assert!(
            event(
                "pre-tool-use",
                r#"{"cwd":"/r","tool_name":"Read","tool_input":{}}"#
            )
            .is_none()
        );
        assert!(
            event(
                "pre-tool-use",
                r#"{"cwd":"/r","tool_name":"Read","tool_input":{"file_path":"RULES.md"}}"#
            )
            .is_none()
        );
        let stop = event(
            "stop",
            r#"{"cwd":"/r","stop_hook_active":true,"session_id":"s"}"#,
        );
        assert!(matches!(
            stop,
            Some(HookEvent::Stop {
                active: true,
                delegated: false,
                reply: None
            })
        ));
        assert!("Stop".parse::<HookPoint>().is_err());
    }

    #[test]
    fn a_declined_question_is_no_answer() {
        let unanswered = event(
            "post-tool-use",
            r#"{"cwd":"/r","tool_name":"AskUserQuestion","tool_input":{"questions":[]},"tool_response":"declined"}"#,
        );
        assert!(unanswered.is_none());
        assert_eq!(reply(HookPoint::UserPromptSubmit, HookVerdict::Allow), None);
    }

    #[test]
    fn a_finished_read_is_an_observation_and_nothing_else_reads_are() {
        for payload in [
            r#"{"cwd":"/r","tool_name":"Read","tool_input":{"file_path":"RULES.md"}}"#,
            r#"{"cwd":"/r","tool_name":"read","tool_input":{"path":"RULES.md"}}"#,
            r#"{"cwd":"/r","tool_name":"read","tool_input":{"filePath":"/r/RULES.md"}}"#,
        ] {
            match event("post-tool-use", payload) {
                Some(HookEvent::Observe(Observed::Read(paths))) => {
                    assert_eq!(paths, [PathBuf::from("/r/RULES.md")], "{payload}");
                }
                _ => panic!("expected a read: {payload}"),
            }
        }
        for payload in [
            r#"{"cwd":"/r","tool_name":"Read","tool_input":{}}"#,
            r#"{"cwd":"/r","tool_name":"Grep","tool_input":{"path":"src"}}"#,
        ] {
            assert!(event("post-tool-use", payload).is_none(), "{payload}");
        }
    }

    #[test]
    fn replies_match_the_host_shapes() {
        let text = |point, verdict| serde_json::to_string(&reply(point, verdict)).unwrap();
        assert_eq!(
            text(HookPoint::Stop, HookVerdict::Block("r".into())),
            r#"{"decision":"block","reason":"r"}"#
        );
        assert_eq!(
            text(HookPoint::PreToolUse, HookVerdict::Block("r".into())),
            r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"r"}}"#
        );
        assert_eq!(
            text(HookPoint::Stop, HookVerdict::Allow),
            r#"{"continue":true}"#
        );
        assert_eq!(reply(HookPoint::PreToolUse, HookVerdict::Allow), None);
        // A stop that passes can say what the user is waited for.
        assert_eq!(
            text(HookPoint::Stop, HookVerdict::Release("w".into())),
            r#"{"continue":true,"systemMessage":"w"}"#
        );
        assert_eq!(
            reply(HookPoint::PreToolUse, HookVerdict::Release("w".into())),
            None
        );
        assert_eq!(
            text(HookPoint::SessionStart, HookVerdict::Advise("a".into())),
            r#"{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"a"}}"#
        );
        assert_eq!(reply(HookPoint::SessionStart, HookVerdict::Allow), None);
        assert!(serde_json::from_str::<HookOutput>("{}").is_err());
    }

    #[test]
    fn the_users_replies_become_answers_and_nothing_else_does() {
        let answered = |point, payload| match event(point, payload) {
            Some(HookEvent::Answered(reply)) => Some(reply),
            _ => None,
        };
        assert!(matches!(
            answered("user-prompt-submit", r#"{"cwd":"/r","prompt":"approve ap-1"}"#),
            Some(Reply::Message(text)) if text == "approve ap-1"
        ));
        let asked = answered(
            "post-tool-use",
            r#"{"tool_name":"AskUserQuestion","tool_input":{"questions":[]},
                "tool_response":{"answers":{"Q one":"Approve ap-1","Q two":["A","B"]}}}"#,
        );
        match asked {
            Some(Reply::Questions(answers)) => assert_eq!(
                answers,
                [
                    ("Q one".to_owned(), "Approve ap-1".to_owned()),
                    ("Q two".to_owned(), "A, B".to_owned())
                ]
            ),
            _ => panic!("expected the answers"),
        }
        // A model's own words, in any other tool or hook, are not replies.
        for (point, payload) in [
            (
                "post-tool-use",
                r#"{"tool_name":"Bash","tool_input":{"command":"echo approve ap-1"},"tool_response":{"answers":{"Q":"approve ap-1"}}}"#,
            ),
            (
                "pre-tool-use",
                r#"{"tool_name":"AskUserQuestion","tool_input":{"questions":[]},"tool_response":{"answers":{"Q":"approve ap-1"}}}"#,
            ),
            ("stop", r#"{"last_assistant_message":"approve ap-1"}"#),
            (
                "post-tool-use",
                r#"{"tool_name":"AskUserQuestion","tool_input":{"questions":[]},"tool_response":"approve ap-1"}"#,
            ),
            ("user-prompt-submit", r#"{"cwd":"/r"}"#),
        ] {
            assert!(answered(point, payload).is_none(), "{point} {payload}");
        }
    }

    #[test]
    fn a_user_prompt_reply_adds_context_in_the_hosts_shape() {
        assert_eq!(
            serde_json::to_string(&reply(
                HookPoint::UserPromptSubmit,
                HookVerdict::Advise("a".into())
            ))
            .unwrap(),
            r#"{"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":"a"}}"#
        );
        assert_eq!(reply(HookPoint::UserPromptSubmit, HookVerdict::Allow), None);
        assert_eq!(
            reply(HookPoint::UserPromptSubmit, HookVerdict::Block("no".into())),
            None
        );
    }
}
