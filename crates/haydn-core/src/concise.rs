//! Concise by default; detail by digest (ADR 0081).
//!
//! An agent-facing command prints the verdict or state, what blocks it and
//! the next command to run. The whole document is one `--full` away, and
//! when it is larger than the output budget Haydn also keeps it as an
//! artifact and names its digest, so a reader fetches it only when it needs
//! the rest.
//!
//! This module is the one place that decides what a summary holds. It is
//! pure: it reads the full document as a JSON value and returns the
//! summary. The CLI owns the I/O (printing, keeping the artifact).
//! A command declares its summary in [`SPECS`], one row each.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The output budget when the policy sets none.
pub const DEFAULT_BUDGET_BYTES: u32 = 4096;
/// The smallest and largest budgets the policy may set.
pub const BUDGET_RANGE: std::ops::RangeInclusive<u32> = 512..=1_048_576;
/// How many trailing lines of a verifier's output `check` shows by default.
pub const DEFAULT_TAIL_LINES: u32 = 40;
/// The most tail lines the policy may ask for.
pub const TAIL_RANGE: std::ops::RangeInclusive<u32> = 1..=1000;
/// A line longer than this is cut when shown in a tail.
const LINE_LIMIT: usize = 240;
/// The longest string a summary copies from a top-level field.
const SCALAR_LIMIT: usize = 300;
/// How many lines of one section a text summary keeps.
const SECTION_LINES: usize = 8;

/// The root policy's `[output]` table.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OutputPolicy {
    /// A document larger than this many bytes is kept as an artifact, and
    /// its summary names the digest.
    #[serde(default = "OutputPolicy::budget")]
    pub budget_bytes: u32,
    /// How many trailing lines of a verifier's stdout and stderr `check`
    /// shows; the receipt keeps everything.
    #[serde(default = "OutputPolicy::tail")]
    pub verifier_tail_lines: u32,
}

impl OutputPolicy {
    fn budget() -> u32 {
        DEFAULT_BUDGET_BYTES
    }

    fn tail() -> u32 {
        DEFAULT_TAIL_LINES
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Why the values are out of range, for the policy's diagnostics.
    pub fn validate(&self) -> Result<(), String> {
        if !BUDGET_RANGE.contains(&self.budget_bytes) {
            return Err(format!(
                "[output] budget_bytes takes {} to {}",
                BUDGET_RANGE.start(),
                BUDGET_RANGE.end()
            ));
        }
        if !TAIL_RANGE.contains(&self.verifier_tail_lines) {
            return Err(format!(
                "[output] verifier_tail_lines takes {} to {}",
                TAIL_RANGE.start(),
                TAIL_RANGE.end()
            ));
        }
        Ok(())
    }
}

impl Default for OutputPolicy {
    fn default() -> Self {
        Self {
            budget_bytes: Self::budget(),
            verifier_tail_lines: Self::tail(),
        }
    }
}

/// What one command's summary keeps besides the top-level scalars.
pub struct Spec {
    /// The command path, such as `status` or `performance report`.
    pub command: &'static str,
    /// Paths kept as they are. A segment `name[]` projects the rest of the
    /// path over each element of the array `name`.
    pub keep: &'static [&'static str],
}

/// The commands that print a concise result. A command that prints a
/// document or a host protocol reply, or whose result is one short line, is
/// not listed and prints as it always did. Adding a row is all a command
/// does to join; `haydn schema NAME-summary` follows from it.
pub const SPECS: &[Spec] = &[
    Spec {
        command: "check",
        keep: &[
            "refused",
            "no_runner",
            "attempt.check",
            "attempt.attempt_id",
            "attempt.subject",
            "attempt.state",
            "attempt.isolation",
            "attempt.outcome",
            "attempt.exit_code",
            "attempt.criteria[].id",
            "attempt.criteria[].state",
            "stop",
            "next_action",
            "report.format",
            "report.status",
            "report.base_source",
            "report.regression",
            "report.gate_met",
            "report.reason",
            "report.fix",
            "report.regressions.count",
            "report.regressions.items[].key",
            "report.regressions.items[].reason",
            "report.debts[].waive",
            "report.qualification.status",
            "report.qualification.fix",
            "qualification",
        ],
    },
    Spec {
        command: "status",
        keep: &[
            "holds",
            "current_attempt.attempt_id",
            "current_attempt.verifier",
            "current_attempt.disposition",
            "current_attempt.outcome",
            "verifiers[].verifier",
            "verifiers[].tier",
            "verifiers[].source",
            "enforcement.state",
            "enforcement.advice",
            "git_pre_push",
            "environment_changed",
            "cancelled",
            "guidance",
            "next_action",
        ],
    },
    Spec {
        command: "continue",
        keep: &["stop", "guidance", "next_action", "resume", "thread"],
    },
    Spec {
        command: "handoff",
        keep: &[
            "verification.checks[].verifier",
            "verification.checks[].disposition",
            "verification.checks[].attempt_id",
            "verification.checks[].receipt.outcome",
            "verification.checks[].receipt.exit_code",
            "delivery.disposition",
            "delivery.evidence.blockers",
            "pending_attempts",
        ],
    },
    Spec {
        command: "cases",
        keep: &["cases[].verifier", "cases[].case"],
    },
    Spec {
        command: "findings",
        keep: &[
            "findings[].finding_id",
            "findings[].disposition",
            "findings[].finding.title",
        ],
    },
    Spec {
        command: "experiments",
        keep: &["experiments[].id", "experiments[].state"],
    },
    Spec {
        command: "budget",
        keep: &[],
    },
    Spec {
        command: "history",
        keep: &["consistent"],
    },
    Spec {
        command: "runs list",
        keep: &["runs[].run_id", "runs[].status", "runs[].attempts"],
    },
    Spec {
        command: "attribute",
        keep: &[],
    },
    Spec {
        command: "preview",
        keep: &[],
    },
    Spec {
        command: "restrictions",
        keep: &[],
    },
    Spec {
        command: "scope-review",
        keep: &[],
    },
    Spec {
        command: "performance report",
        keep: &[],
    },
    Spec {
        command: "mutants",
        keep: &[
            "caught[].path",
            "survived[].path",
            "survived[].line",
            "undecided[].path",
            "candidate_check.stop",
            "candidate_check.next_action",
        ],
    },
    Spec {
        command: "quality signals",
        keep: &[
            "co_change_missed[].path",
            "co_change_missed[].partner",
            "new_cross_module[].modules",
            "size[].path",
            "size[].how",
            "size[].candidate",
            "size_decided",
            "scattered_conditionals[].verifier",
            "scattered_conditionals[].score",
            "unavailable",
        ],
    },
    Spec {
        command: "quality coupling",
        keep: &["partners[].path", "partners[].support", "partners[].strong"],
    },
    // The judge reads the packets whole; the summary only moves a packet
    // over the budget to an artifact.
    Spec {
        command: "taste judge prepare",
        keep: &["instructions", "orders", "simplicity"],
    },
    Spec {
        command: "taste judge record",
        keep: &[],
    },
    Spec {
        command: "taste calibrate",
        keep: &[
            "instructions",
            "packets",
            "unavailable",
            "scored",
            "standing",
        ],
    },
    Spec {
        command: "taste list",
        keep: &[
            "entries[].id",
            "entries[].principle",
            "entries[].verdict",
            "entries[].reason",
        ],
    },
    Spec {
        command: "doctor",
        keep: &["missing"],
    },
    Spec {
        command: "graph show",
        keep: &["nodes[].id", "nodes[].state", "nodes[].waiting_for"],
    },
    Spec {
        command: "graph next",
        keep: &[
            "prescribed",
            "ready[].id",
            "ready[].kind",
            "ready[].title",
            "held",
            "stuck",
        ],
    },
    Spec {
        command: "graph plan",
        keep: &["critical_path", "recommendation"],
    },
    Spec {
        command: "graph add",
        keep: &["missing"],
    },
    Spec {
        command: "graph fire",
        keep: &["missing"],
    },
    Spec {
        command: "graph done",
        keep: &["missing"],
    },
    Spec {
        command: "graph fail",
        keep: &["missing"],
    },
    Spec {
        command: "graph retire",
        keep: &["missing"],
    },
    Spec {
        command: "interrogate prepare",
        keep: &[
            "adversaries[].slot",
            "adversaries[].submitted",
            "findings[].finding_id",
            "findings[].title",
            "findings[].verdict",
            "clearance",
            "reruns",
            "waiting",
            "packet",
        ],
    },
    Spec {
        command: "interrogate record",
        keep: &[
            "adversaries[].slot",
            "adversaries[].submitted",
            "findings[].finding_id",
            "findings[].title",
            "findings[].verdict",
            "clearance",
            "reruns",
            "waiting",
            "packet",
        ],
    },
    Spec {
        command: "interrogate reproduce",
        keep: &[
            "adversaries[].slot",
            "adversaries[].submitted",
            "findings[].finding_id",
            "findings[].title",
            "findings[].verdict",
            "clearance",
            "reruns",
            "waiting",
            "packet",
        ],
    },
    Spec {
        command: "interrogate judge",
        keep: &[
            "adversaries[].slot",
            "adversaries[].submitted",
            "findings[].finding_id",
            "findings[].title",
            "findings[].verdict",
            "clearance",
            "reruns",
            "waiting",
            "packet",
        ],
    },
    Spec {
        command: "interrogate verdict",
        keep: &[
            "adversaries[].slot",
            "adversaries[].submitted",
            "findings[].finding_id",
            "findings[].title",
            "findings[].verdict",
            "clearance",
            "reruns",
            "waiting",
            "packet",
        ],
    },
    Spec {
        command: "interrogate verify",
        keep: &[
            "adversaries[].slot",
            "adversaries[].submitted",
            "findings[].finding_id",
            "findings[].title",
            "findings[].verdict",
            "clearance",
            "reruns",
            "waiting",
            "packet",
        ],
    },
    Spec {
        command: "interrogate status",
        keep: &[
            "adversaries[].slot",
            "adversaries[].submitted",
            "findings[].finding_id",
            "findings[].title",
            "findings[].verdict",
            "clearance",
            "reruns",
            "waiting",
            "packet",
        ],
    },
    Spec {
        command: "performance run",
        keep: &[
            "executed[].round",
            "executed[].role",
            "executed[].attempt_id",
            "executed[].noisy",
            "stopped",
            "report.verdict",
        ],
    },
    Spec {
        command: "rules list",
        keep: &[
            "rules[].id",
            "rules[].text",
            "rules[].level",
            "rules[].check",
            "rules[].source",
            "rules[].doc_only",
            "rules[].standing",
            "adopt",
        ],
    },
    Spec {
        command: "rules add",
        keep: &["response", "adopt"],
    },
    Spec {
        command: "home",
        keep: &["legacy_files"],
    },
    Spec {
        command: "home import",
        keep: &["imported"],
    },
];

/// The text commands that print a concise form: `report` is Markdown.
pub const TEXT: &[&str] = &["report"];

pub fn spec(command: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|spec| spec.command == command)
}

fn scalar(value: &Value) -> bool {
    match value {
        Value::String(text) => text.chars().count() <= SCALAR_LIMIT,
        Value::Array(_) | Value::Object(_) => false,
        _ => true,
    }
}

/// Copy the value at `path` from `from` into `into`, creating the objects
/// and arrays on the way. A path that does not exist copies nothing, and a
/// value an earlier path kept whole stays whole.
fn pick(from: &Value, path: &[&str], into: &mut Value) {
    let Some((segment, rest)) = path.split_first() else {
        *into = from.clone();
        return;
    };
    let Some(object) = into.as_object_mut() else {
        return;
    };
    if let Some(name) = segment.strip_suffix("[]") {
        let Some(items) = from.get(name).and_then(Value::as_array) else {
            return;
        };
        let target = object
            .entry(name.to_owned())
            .or_insert_with(|| Value::Array(vec![Value::Null; items.len()]));
        let Some(target) = target.as_array_mut() else {
            return;
        };
        for (source, slot) in items.iter().zip(target.iter_mut()) {
            if slot.is_null() {
                *slot = Value::Object(Map::new());
            }
            pick(source, rest, slot);
        }
        return;
    }
    let Some(child) = from.get(segment) else {
        return;
    };
    let slot = object.entry((*segment).to_owned()).or_insert(Value::Null);
    if slot.is_null() && !rest.is_empty() {
        *slot = Value::Object(Map::new());
    }
    pick(child, rest, slot);
}

/// Fields a summary adds itself; a document that has one prints unchanged.
const RESERVED: [&str; 5] = ["summary", "command", "counts", "omitted", "detail"];

/// The summary of `full` for `spec`, or `None` when it would drop nothing,
/// so a document that is already short prints unchanged.
///
/// It holds the top-level scalars, the paths the spec keeps, how many
/// entries each array it does not keep has, and the names of the other
/// fields it left out, so that nothing disappears silently.
pub fn summarize(spec: &Spec, full: &Value) -> Option<Value> {
    let source = full.as_object()?;
    if RESERVED.iter().any(|name| source.contains_key(*name)) {
        return None;
    }
    let mut kept = Value::Object(Map::new());
    for path in spec.keep {
        let segments: Vec<&str> = path.split('.').collect();
        pick(full, &segments, &mut kept);
    }
    let mut summary = Map::new();
    summary.insert("summary".into(), Value::Bool(true));
    summary.insert("command".into(), spec.command.into());
    let mut counts = Map::new();
    let mut omitted = Vec::new();
    let mut dropped = false;
    for (name, value) in source {
        if scalar(value) {
            summary.insert(name.clone(), value.clone());
        } else if let Some(shown) = kept.get(name) {
            if shown != value {
                dropped = true;
            }
            summary.insert(name.clone(), shown.clone());
        } else if let Value::Array(items) = value {
            dropped = true;
            counts.insert(name.clone(), items.len().into());
        } else {
            dropped = true;
            omitted.push(Value::from(name.as_str()));
        }
    }
    if !dropped {
        return None;
    }
    if !counts.is_empty() {
        summary.insert("counts".into(), Value::Object(counts));
    }
    if !omitted.is_empty() {
        summary.insert("omitted".into(), Value::Array(omitted));
    }
    Some(Value::Object(summary))
}

/// Say where the whole document is. `artifact` is its digest when it was
/// kept; a document within the budget needs only `--full`.
pub fn attach_detail(summary: &mut Value, artifact: Option<&str>, bytes: usize) {
    let mut detail = Map::new();
    if let Some(digest) = artifact {
        detail.insert("artifact".into(), digest.into());
    }
    detail.insert("bytes".into(), bytes.into());
    if let Some(object) = summary.as_object_mut() {
        object.insert("detail".into(), Value::Object(detail));
    }
}

/// A Markdown document cut to its first lines of each `## ` section, or
/// `None` when no section is longer than that.
pub fn summarize_text(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut in_section = 0usize;
    let mut skipped = 0usize;
    let mut dropped = false;
    let flush = |out: &mut String, skipped: &mut usize| {
        if *skipped > 0 {
            out.push_str(&format!("(+{skipped} more lines; --full shows them)\n"));
            *skipped = 0;
        }
    };
    for line in text.lines() {
        if line.starts_with("## ") {
            flush(&mut out, &mut skipped);
            in_section = 0;
        }
        in_section += 1;
        if in_section > SECTION_LINES {
            skipped += 1;
            dropped = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    flush(&mut out, &mut skipped);
    dropped.then_some(out)
}

/// The last `lines` lines of `text`, each cut to a readable length. Text
/// that is already shorter comes back as it is.
pub fn tail_lines(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    let from = all.len().saturating_sub(lines);
    let mut out = String::new();
    if from > 0 {
        out.push_str(&format!("… {from} earlier lines in the receipt\n"));
    }
    for line in &all[from..] {
        match line.char_indices().nth(LINE_LIMIT) {
            Some((cut, _)) => {
                out.push_str(&line[..cut]);
                out.push_str("…\n");
            }
            None => {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

/// What `haydn schema NAME-summary` describes: `schema` is the full
/// output schema of the command, narrowed to what its summary prints.
pub fn summary_schema(command: &str, mut schema: Value) -> Value {
    let kept: std::collections::BTreeSet<&str> = spec(command)
        .map(|spec| {
            spec.keep
                .iter()
                .map(|path| {
                    path.split('.')
                        .next()
                        .unwrap_or_default()
                        .trim_end_matches("[]")
                })
                .collect()
        })
        .unwrap_or_default();
    // A summary is a projection: no field below the top is required.
    fn relax(value: &mut Value) {
        match value {
            Value::Object(object) => {
                if object.get("required").is_some_and(Value::is_array) {
                    object.remove("required");
                }
                object.values_mut().for_each(relax);
            }
            Value::Array(items) => items.iter_mut().for_each(relax),
            _ => {}
        }
    }
    relax(&mut schema);
    if let Some(object) = schema.as_object_mut() {
        // An output that is one of several shapes has no properties of its
        // own; its summary keeps the scalars and the fields it names, whichever
        // shape it took.
        if !object.contains_key("properties") {
            for union in ["oneOf", "anyOf"] {
                object.remove(union);
            }
            object.insert("type".into(), "object".into());
            object.insert("properties".into(), Value::Object(Map::new()));
        }
        if let Some(Value::Object(properties)) = object.get_mut("properties") {
            let scalars: Vec<String> = properties
                .iter()
                .filter(|(_, value)| value_is_scalar_type(value))
                .map(|(name, _)| name.clone())
                .collect();
            properties.retain(|name, _| kept.contains(name.as_str()) || scalars.contains(name));
        }
        object.insert("additionalProperties".into(), Value::Bool(true));
        let title = object
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("output")
            .to_owned();
        object.insert("title".into(), format!("{title} (summary)").into());
        if let Some(Value::Object(properties)) = object.get_mut("properties") {
            properties.insert("summary".into(), serde_json::json!({"const": true}));
            properties.insert("command".into(), serde_json::json!({"const": command}));
            properties.insert(
                "counts".into(),
                serde_json::json!({"type": "object", "additionalProperties": {"type": "integer"}}),
            );
            properties.insert(
                "omitted".into(),
                serde_json::json!({"type": "array", "items": {"type": "string"}}),
            );
            properties.insert(
                "detail".into(),
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "artifact": {"type": "string", "pattern": "^sha256:[0-9a-f]{64}$"},
                        "bytes": {"type": "integer"}
                    },
                    "required": ["bytes"]
                }),
            );
        }
    }
    schema
}

fn value_is_scalar_type(schema: &Value) -> bool {
    let simple = |kind: &Value| {
        matches!(
            kind.as_str(),
            Some("string" | "integer" | "number" | "boolean" | "null")
        )
    };
    match schema.get("type") {
        Some(Value::Array(kinds)) => kinds.iter().all(simple),
        Some(kind) => simple(kind),
        None => schema.get("enum").is_some() || schema.get("const").is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status() -> Value {
        json!({
            "schema_version": 1,
            "run_id": "r",
            "status": "await_approval",
            "holds": [],
            "current_attempt": {"attempt_id": "a", "verifier": "v", "runner": "x", "lease": 5},
            "lease": {"state": "current"},
            "previews": [1, 2, 3],
            "next_action": {"action": "launch", "command": {"argv": ["haydn"]}}
        })
    }

    #[test]
    fn a_summary_keeps_scalars_and_declared_paths_and_counts_the_rest() {
        let summary = summarize(spec("status").unwrap(), &status()).unwrap();
        assert_eq!(summary["summary"], true);
        assert_eq!(summary["command"], "status");
        assert_eq!(summary["run_id"], "r");
        assert_eq!(summary["status"], "await_approval");
        assert_eq!(
            summary["current_attempt"],
            json!({"attempt_id": "a", "verifier": "v"})
        );
        assert_eq!(summary["next_action"]["command"]["argv"], json!(["haydn"]));
        assert_eq!(summary["counts"], json!({"previews": 3}));
        assert_eq!(summary["omitted"], json!(["lease"]));
    }

    #[test]
    fn a_document_that_loses_nothing_prints_unchanged() {
        let spec = Spec {
            command: "x",
            keep: &["items[].id"],
        };
        let small = json!({"schema_version": 1, "items": [{"id": 1}, {"id": 2}]});
        assert_eq!(summarize(&spec, &small), None);
        let more = json!({"items": [{"id": 1, "body": "x"}]});
        let summary = summarize(&spec, &more).unwrap();
        assert_eq!(summary["items"], json!([{"id": 1}]));
    }

    #[test]
    fn array_paths_project_each_element() {
        let spec = Spec {
            command: "x",
            keep: &["a.rows[].k", "a.rows[].v.n"],
        };
        let full = json!({"a": {"rows": [{"k": 1, "v": {"n": 2, "m": 3}, "z": 4}, {"k": 5}]}});
        let summary = summarize(&spec, &full).unwrap();
        assert_eq!(
            summary["a"],
            json!({"rows": [{"k": 1, "v": {"n": 2}}, {"k": 5}]})
        );
    }

    #[test]
    fn detail_names_the_artifact_and_the_size() {
        let mut summary = summarize(spec("status").unwrap(), &status()).unwrap();
        attach_detail(&mut summary, Some("sha256:ab"), 9000);
        assert_eq!(
            summary["detail"],
            json!({"artifact": "sha256:ab", "bytes": 9000})
        );
        attach_detail(&mut summary, None, 10);
        assert_eq!(summary["detail"], json!({"bytes": 10}));
    }

    #[test]
    fn tails_keep_the_last_lines_and_say_what_they_skipped() {
        let text: String = (1..=100).map(|n| format!("line {n}\n")).collect();
        let tail = tail_lines(&text, 40);
        assert!(tail.starts_with("… 60 earlier lines in the receipt\nline 61\n"));
        assert!(tail.ends_with("line 100\n"));
        assert_eq!(tail_lines("a\nb\n", 40), "a\nb\n");
        let long = "x".repeat(1000);
        assert!(tail_lines(&long, 1).len() < 300);
    }

    #[test]
    fn a_markdown_report_keeps_the_head_of_each_section() {
        let body: String = (1..=20).map(|n| format!("- row {n}\n")).collect();
        let text = format!("## Verification\n\n{body}\n## Still open\n\n- one\n");
        let short = summarize_text(&text).unwrap();
        assert!(short.contains("## Verification"));
        assert!(short.contains("- row 5"));
        assert!(!short.contains("- row 12"));
        assert!(short.contains("(+15 more lines; --full shows them)"));
        assert!(short.contains("## Still open\n\n- one"));
        assert_eq!(summarize_text("## A\n\nshort\n"), None);
    }

    #[test]
    fn the_policy_names_its_bounds() {
        assert!(OutputPolicy::default().validate().is_ok());
        let policy = OutputPolicy {
            budget_bytes: 10,
            ..OutputPolicy::default()
        };
        assert!(policy.validate().unwrap_err().contains("budget_bytes"));
        let policy = OutputPolicy {
            verifier_tail_lines: 0,
            ..OutputPolicy::default()
        };
        assert!(
            policy
                .validate()
                .unwrap_err()
                .contains("verifier_tail_lines")
        );
    }

    #[test]
    fn the_summary_schema_narrows_the_full_one() {
        let full = json!({
            "title": "StatusReport",
            "type": "object",
            "required": ["run_id", "lease"],
            "properties": {
                "run_id": {"type": "string"},
                "lease": {"type": "object"},
                "next_action": {"type": "object"}
            }
        });
        let narrowed = summary_schema("status", full);
        let properties = narrowed["properties"].as_object().unwrap();
        assert!(properties.contains_key("run_id"));
        assert!(properties.contains_key("next_action"));
        assert!(!properties.contains_key("lease"));
        assert!(properties.contains_key("detail"));
        assert!(narrowed.get("required").is_none());
    }
}
