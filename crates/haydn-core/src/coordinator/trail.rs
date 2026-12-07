//! The decision trail (ADR 0070): one run's timeline, merged from what its
//! sessions' hooks observed, the checks that finished and what the
//! journal and the chat approvals recorded, in time order.
//!
//! Haydn writes it from its own records. The agent supplies the words of
//! a journal entry and nothing else: the tree, the commit, the receipt
//! and the result beside an entry are found by Haydn when the entry is
//! written. A cell is one line, and evidence is a pointer (a receipt, a
//! commit, a tree or a path), never prose. The trail stays in Haydn's
//! store; nothing here writes into the repository.

use std::fmt::Write as _;

use super::chat_approval::{ChatApproval, ChatState};
use super::ports::SessionRecord;
use super::*;
use crate::detect::{Attached, CheckResult, EntryKind, Event, Observation};

/// How the trail is printed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrailFormat {
    Tsv,
    Markdown,
}

/// One line of the trail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub at_ms: u64,
    pub phase: &'static str,
    pub kind: &'static str,
    pub what: String,
    pub why: String,
    pub evidence: String,
    pub result: String,
}

/// The columns, in order.
pub const COLUMNS: [&str; 7] = ["ts", "phase", "kind", "what", "why", "evidence", "result"];

/// How many paths one edit row points to.
const PATHS: usize = 5;

/// How a finished attempt came out. A command that failed or did not
/// finish is that; one that succeeded can still regress against the base
/// or fail to compare with it when its verifier declares a report.
pub(super) fn check_result(run: &Run, attempt: &Attempt) -> CheckResult {
    match attempt.receipt.as_ref().map(|receipt| receipt.outcome) {
        Some(Outcome::CommandFailed) => return CheckResult::Failed,
        Some(Outcome::CommandSucceeded) => {}
        _ => return CheckResult::Inconclusive,
    }
    if attempt.binding.report.is_some()
        && let Some(gate) = super::report_gate::latest(run, &attempt.binding.id, &attempt.subject)
    {
        match &gate.result {
            super::report_gate::GateResult::Incomparable { .. } => {
                return CheckResult::Incomparable;
            }
            super::report_gate::GateResult::Compared { evaluation } if evaluation.regression => {
                return CheckResult::Regression;
            }
            super::report_gate::GateResult::Compared { .. } => {}
        }
    }
    CheckResult::Passed
}

/// The latest finished check on `tree` that says something about the
/// change: not a probe, not a replay of a kept input.
pub(super) fn latest_check<'a>(run: &'a Run, tree: &str) -> Option<&'a Attempt> {
    run.attempts.iter().rev().find(|attempt| {
        attempt.subject == tree
            && attempt.disposition == AttemptState::Finished
            && attempt.receipt.is_some()
            && !attempt.probe
            && attempt.input.is_none()
    })
}

/// What Haydn attaches to an entry written now: the commit at HEAD and the
/// latest check on the working tree, when there are any.
pub(super) fn attach(run: Option<&Run>, commit: Option<String>, tree: Option<&str>) -> Attached {
    let check = run
        .zip(tree)
        .and_then(|(run, tree)| latest_check(run, tree).map(|attempt| (run, attempt)));
    Attached {
        commit,
        receipt: check.map(|(_, attempt)| attempt.id.clone()),
        result: check.map(|(run, attempt)| check_result(run, attempt)),
        attempts: run.map(|run| u32::try_from(run.attempts.len()).unwrap_or(u32::MAX)),
    }
}

/// File a check that just finished, so the trail can put it in time. A
/// probe and a replay of a kept input say nothing about the change and
/// are not filed.
pub(super) fn file_check(
    tx: &dyn Transaction,
    clock: &dyn Clock,
    run: &str,
    attempt: &Attempt,
) -> Result<()> {
    if attempt.receipt.is_none() || attempt.probe || attempt.input.is_some() {
        return Ok(());
    }
    tx.save_session_event(&SessionRecord {
        key: format!("check:{}", attempt.id),
        session: String::new(),
        run_id: Some(run.to_owned()),
        event: Event {
            observation: Observation::Check {
                verifier: attempt.binding.id.clone(),
                attempt: attempt.id.clone(),
            },
            repo: None,
            tree: Some(attempt.subject.clone()),
            at_ms: clock.now_ms(),
        },
    })?;
    Ok(())
}

/// The rows of a run's trail.
pub fn trail(context: RunContext<'_>, run_id: &str) -> Result<Vec<Row>> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let events = records.run_events(run_id)?;
    let approvals = records.chat_approvals()?;
    let result_of = |attempt: &str| {
        run.attempts
            .iter()
            .find(|found| found.id == attempt)
            .map(|found| check_result(&run, found))
    };
    Ok(build(run_id, &events, &approvals, &result_of))
}

/// Merge the records into rows, oldest first, each in the phase the run
/// had reached: `start` until something is edited, `build` while it is,
/// `verify` once a check finishes, `report` once a report is produced or
/// the agent says it is done; an edit after that is `build` again.
/// `result_of` says how a check's attempt came out as the run now holds it:
/// a comparison with the base may have come after the receipt.
pub fn build(
    run: &str,
    events: &[SessionRecord],
    approvals: &[ChatApproval],
    result_of: &dyn Fn(&str) -> Option<CheckResult>,
) -> Vec<Row> {
    let mut rows: Vec<(u64, Row)> = Vec::new();
    for record in events {
        // A journal entry or a check belongs to the run it was filed under.
        let own = record.run_id.as_deref() == Some(run);
        if let Some(row) = event_row(result_of, &record.event, own) {
            rows.push((record.event.at_ms, row));
        }
    }
    for approval in approvals
        .iter()
        .filter(|approval| approval.run_id.as_deref() == Some(run))
    {
        rows.extend(approval_rows(approval));
    }
    // Stable: records with one time keep the order they were gathered in.
    rows.sort_by_key(|(at, _)| *at);
    let mut phase = "start";
    rows.into_iter()
        .map(|(_, mut row)| {
            match row.kind {
                "edit" => phase = "build",
                "check" => phase = "verify",
                "report" | "stop" => phase = "report",
                _ => {}
            }
            row.phase = phase;
            row
        })
        .collect()
}

fn event_row(
    result_of: &dyn Fn(&str) -> Option<CheckResult>,
    event: &Event,
    own: bool,
) -> Option<Row> {
    let tree = |tree: &Option<String>| tree.as_ref().map(|tree| format!("tree:{tree}"));
    let row = |kind, what: String, why: String, evidence: Vec<String>, result: String| Row {
        at_ms: event.at_ms,
        phase: "start",
        kind,
        what: cell(&what),
        why: cell(&why),
        evidence: cell(&evidence.join(" ")),
        result,
    };
    Some(match &event.observation {
        Observation::Edit { paths, agent, .. } => row(
            "edit",
            format!(
                "edited {} file{}{}",
                paths.len(),
                if paths.len() == 1 { "" } else { "s" },
                if agent.is_some() {
                    " by a delegated agent"
                } else {
                    ""
                }
            ),
            String::new(),
            paths
                .iter()
                .take(PATHS)
                .map(|path| format!("path:{path}"))
                .chain((paths.len() > PATHS).then(|| format!("+{} more", paths.len() - PATHS)))
                .collect(),
            String::new(),
        ),
        Observation::Skill { name } => row(
            "skill",
            format!("loaded skill {name}"),
            String::new(),
            Vec::new(),
            String::new(),
        ),
        Observation::Agent {
            subagent_type,
            model,
            ..
        } => row(
            "delegate",
            format!(
                "launched {}{}",
                subagent_type.as_deref().unwrap_or("an agent"),
                model
                    .as_ref()
                    .map(|model| format!(" on {model}"))
                    .unwrap_or_default()
            ),
            String::new(),
            Vec::new(),
            String::new(),
        ),
        Observation::Check { verifier, attempt } if own => row(
            "check",
            format!("check {verifier}"),
            String::new(),
            [Some(format!("receipt:{attempt}")), tree(&event.tree)]
                .into_iter()
                .flatten()
                .collect(),
            result_of(attempt)
                .map(|result| result.as_str().to_owned())
                .unwrap_or_default(),
        ),
        Observation::Stop => row(
            "stop",
            "said it was done".to_owned(),
            String::new(),
            tree(&event.tree).into_iter().collect(),
            String::new(),
        ),
        Observation::Report => row(
            "report",
            "produced the report".to_owned(),
            String::new(),
            tree(&event.tree).into_iter().collect(),
            String::new(),
        ),
        Observation::Guard {
            what,
            lost,
            instead,
        } if own => row(
            "guard",
            format!("refused {what}: it would destroy {lost}"),
            "the run is unattended".to_owned(),
            Vec::new(),
            format!("instead: {instead}"),
        ),
        Observation::Journal {
            entry,
            text,
            because,
            instead,
            attached,
            ..
        } if own => row(
            match entry {
                EntryKind::Note => "note",
                EntryKind::Decision => "decision",
                EntryKind::Finding => "finding",
                // Hypotheses and rulings are recorded as observations of their own.
                EntryKind::Hypothesis => "hypothesis",
                EntryKind::Ruling => "ruling",
            },
            text.clone(),
            match (because, instead) {
                (Some(because), Some(instead)) => format!("{because}; instead of: {instead}"),
                (Some(because), None) => because.clone(),
                (None, Some(instead)) => format!("instead of: {instead}"),
                (None, None) => String::new(),
            },
            [
                attached
                    .commit
                    .as_ref()
                    .map(|commit| format!("commit:{commit}")),
                tree(&event.tree),
                attached.receipt.as_ref().map(|id| format!("receipt:{id}")),
            ]
            .into_iter()
            .flatten()
            .collect(),
            attached
                .result
                .map(|result| result.as_str().to_owned())
                .unwrap_or_default(),
        ),
        Observation::Ruling { text, tag, .. } if own => row(
            "ruling",
            format!("the user said: {text}"),
            tag.as_ref()
                .map(|tag| format!("tagged {tag}"))
                .unwrap_or_default(),
            Vec::new(),
            String::new(),
        ),
        Observation::Savepoint { commit, kept, .. } if own => row(
            "savepoint",
            format!(
                "paused safely, keeping {} file{}",
                kept.len(),
                if kept.len() == 1 { "" } else { "s" }
            ),
            String::new(),
            [Some(format!("commit:{commit}")), tree(&event.tree)]
                .into_iter()
                .flatten()
                .chain(kept.iter().map(|file| format!("digest:{}", file.digest)))
                .collect(),
            String::new(),
        ),
        _ => return None,
    })
}

/// A request, its answer and its use, each at its own time.
fn approval_rows(approval: &ChatApproval) -> Vec<(u64, Row)> {
    let row = |at_ms: u64, result: &str| {
        (
            at_ms,
            Row {
                at_ms,
                phase: "start",
                kind: "approval",
                what: cell(approval.headline()),
                why: String::new(),
                evidence: format!("approval:{}", approval.id),
                result: result.to_owned(),
            },
        )
    };
    let mut rows = vec![row(approval.requested_ms, "requested")];
    if let Some(at) = approval.decided_ms {
        let answer = match approval.state {
            ChatState::Refused | ChatState::Closed => "refused",
            _ => "approved",
        };
        rows.push(row(at, answer));
    }
    if let Some(at) = approval.used_ms {
        rows.push(row(at, "used"));
    }
    rows
}

/// Text as one line: whitespace and control characters become single
/// spaces.
fn cell(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `2026-12-04T10:15:30Z`, from milliseconds since the Unix epoch.
pub fn timestamp(ms: u64) -> String {
    let seconds = ms / 1000;
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    // Days since 1970-01-01 to a civil date, valid for every date we meet.
    let shifted = i64::try_from(days).unwrap_or(0) + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// The trail as text: a header and one line per row.
pub fn render(rows: &[Row], format: TrailFormat) -> String {
    let mut out = String::new();
    let cells = |row: &Row| {
        [
            timestamp(row.at_ms),
            row.phase.to_owned(),
            row.kind.to_owned(),
            row.what.clone(),
            row.why.clone(),
            row.evidence.clone(),
            row.result.clone(),
        ]
    };
    match format {
        TrailFormat::Tsv => {
            let _ = writeln!(out, "{}", COLUMNS.join("\t"));
            for row in rows {
                let _ = writeln!(out, "{}", cells(row).join("\t"));
            }
        }
        TrailFormat::Markdown => {
            let escape = |text: &str| text.replace('|', "\\|");
            let _ = writeln!(out, "| {} |", COLUMNS.join(" | "));
            let _ = writeln!(out, "|{}", " --- |".repeat(COLUMNS.len()));
            for row in rows {
                let line: Vec<String> = cells(row).iter().map(|text| escape(text)).collect();
                let _ = writeln!(out, "| {} |", line.join(" | "));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::Detector;

    fn record(at_ms: u64, run: Option<&str>, observation: Observation) -> SessionRecord {
        SessionRecord {
            key: format!("{at_ms}"),
            session: "s".to_owned(),
            run_id: run.map(str::to_owned),
            event: Event {
                observation,
                repo: None,
                tree: Some("t1".to_owned()),
                at_ms,
            },
        }
    }

    fn approval(run: Option<&str>) -> ChatApproval {
        ChatApproval {
            id: "ap-00000001".to_owned(),
            digest: "d".to_owned(),
            word: "go".to_owned(),
            summary: "What it authorizes: publish the policy. More.".to_owned(),
            checkout: "/c".to_owned(),
            tree: "t1".to_owned(),
            run_id: run.map(str::to_owned),
            requested_ms: 40,
            state: ChatState::Used,
            decided_ms: Some(50),
            used_ms: Some(60),
            channel: Some("question".to_owned()),
        }
    }

    /// Attempt `a1` failed.
    fn results(attempt: &str) -> Option<CheckResult> {
        (attempt == "a1").then_some(CheckResult::Failed)
    }

    fn rows(run: &str, events: &[SessionRecord], approvals: &[ChatApproval]) -> Vec<Row> {
        build(run, events, approvals, &results)
    }

    fn mixed() -> Vec<SessionRecord> {
        vec![
            record(
                70,
                Some("r"),
                Observation::Check {
                    verifier: "unit".to_owned(),
                    attempt: "a1".to_owned(),
                },
            ),
            record(
                10,
                Some("r"),
                Observation::Edit {
                    paths: vec!["src/a.rs".to_owned(), "src/b.rs".to_owned()],
                    attempts: None,
                    agent: None,
                },
            ),
            record(
                20,
                Some("r"),
                Observation::Skill {
                    name: "haydn:build".to_owned(),
                },
            ),
            record(
                30,
                Some("r"),
                Observation::Agent {
                    subagent_type: Some("haydn-reviewer".to_owned()),
                    model: None,
                    call: None,
                    packet_hashes: Vec::new(),
                    prompt_reported: false,
                },
            ),
            record(
                80,
                Some("r"),
                Observation::Journal {
                    entry: EntryKind::Decision,
                    text: "keep the\tflag\nfor now".to_owned(),
                    because: Some("callers use it".to_owned()),
                    instead: Some("remove it".to_owned()),
                    source: None,
                    attached: Attached {
                        commit: Some("c0ffee".to_owned()),
                        receipt: Some("a1".to_owned()),
                        result: Some(CheckResult::Failed),
                        attempts: None,
                    },
                    tag: None,
                    hypothesis: None,
                },
            ),
            // Not part of the trail: a detector's note, another run's entry.
            record(
                5,
                Some("r"),
                Observation::Decision {
                    detector: Detector::EditWithoutRun,
                    scope: "x".to_owned(),
                },
            ),
            record(
                6,
                Some("other"),
                Observation::Journal {
                    entry: EntryKind::Note,
                    text: "elsewhere".to_owned(),
                    because: None,
                    instead: None,
                    source: None,
                    attached: Attached::default(),
                    tag: None,
                    hypothesis: None,
                },
            ),
            record(90, Some("r"), Observation::Report),
        ]
    }

    #[test]
    fn mixed_records_come_out_in_time_order_with_their_phase() {
        let rows = rows(
            "r",
            &mixed(),
            &[approval(Some("r")), approval(Some("other"))],
        );
        let seen: Vec<(&str, &str, &str)> = rows
            .iter()
            .map(|row| (row.phase, row.kind, row.result.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                ("build", "edit", ""),
                ("build", "skill", ""),
                ("build", "delegate", ""),
                ("build", "approval", "requested"),
                ("build", "approval", "approved"),
                ("build", "approval", "used"),
                ("verify", "check", "failed"),
                ("verify", "decision", "failed"),
                ("report", "report", ""),
            ]
        );
        assert!(rows.windows(2).all(|pair| pair[0].at_ms <= pair[1].at_ms));
    }

    #[test]
    fn a_row_before_any_edit_is_in_the_start_phase_and_an_edit_after_a_report_reopens_build() {
        let rows = rows(
            "r",
            &[
                record(
                    1,
                    Some("r"),
                    Observation::Skill {
                        name: "s".to_owned(),
                    },
                ),
                record(2, Some("r"), Observation::Report),
                record(
                    3,
                    Some("r"),
                    Observation::Edit {
                        paths: vec!["a".to_owned()],
                        attempts: None,
                        agent: None,
                    },
                ),
            ],
            &[],
        );
        let phases: Vec<&str> = rows.iter().map(|row| row.phase).collect();
        assert_eq!(phases, ["start", "report", "build"]);
    }

    #[test]
    fn an_entry_carries_what_haydn_attached_in_single_line_cells() {
        let rows = rows("r", &mixed(), &[]);
        let decision = rows.iter().find(|row| row.kind == "decision").unwrap();
        assert_eq!(decision.what, "keep the flag for now");
        assert_eq!(decision.why, "callers use it; instead of: remove it");
        assert_eq!(decision.evidence, "commit:c0ffee tree:t1 receipt:a1");
        assert_eq!(decision.result, "failed");
        for row in &rows {
            for text in [&row.what, &row.why, &row.evidence] {
                assert!(!text.contains(['\n', '\t', '\r']), "{text:?}");
            }
        }
        let edit = rows.iter().find(|row| row.kind == "edit").unwrap();
        assert_eq!(edit.what, "edited 2 files");
        assert_eq!(edit.evidence, "path:src/a.rs path:src/b.rs");
    }

    #[test]
    fn the_tsv_has_a_header_and_seven_cells_a_line() {
        let text = render(
            &rows("r", &mixed(), &[approval(Some("r"))]),
            TrailFormat::Tsv,
        );
        let mut lines = text.lines();
        assert_eq!(
            lines.next().unwrap(),
            "ts\tphase\tkind\twhat\twhy\tevidence\tresult"
        );
        let body: Vec<&str> = lines.collect();
        assert_eq!(body.len(), 9);
        assert!(body.iter().all(|line| line.split('\t').count() == 7));
        assert!(body[0].starts_with("1970-01-01T00:00:00Z\tbuild\tedit\t"));
    }

    #[test]
    fn the_markdown_is_a_table_that_escapes_a_pipe() {
        let mut records = mixed();
        records.push(record(
            100,
            Some("r"),
            Observation::Journal {
                entry: EntryKind::Note,
                text: "a | b".to_owned(),
                because: None,
                instead: None,
                source: None,
                attached: Attached::default(),
                tag: None,
                hypothesis: None,
            },
        ));
        let text = render(&rows("r", &records, &[]), TrailFormat::Markdown);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[0],
            "| ts | phase | kind | what | why | evidence | result |"
        );
        assert_eq!(lines[1], "| --- | --- | --- | --- | --- | --- | --- |");
        assert!(lines.last().unwrap().contains("a \\| b"));
    }

    #[test]
    fn timestamps_are_iso_in_utc() {
        assert_eq!(timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp(951_782_400_000), "2000-02-29T00:00:00Z");
        assert_eq!(timestamp(1_796_379_330_000), "2026-12-04T10:15:30Z");
    }

    #[test]
    fn a_refused_request_that_was_reported_is_still_a_refusal() {
        let mut closed = approval(Some("r"));
        closed.state = ChatState::Closed;
        closed.used_ms = None;
        let rows = rows("r", &[], &[closed]);
        let results: Vec<&str> = rows.iter().map(|row| row.result.as_str()).collect();
        assert_eq!(results, ["requested", "refused"]);
        assert_eq!(rows[0].what, "What it authorizes: publish the policy");
    }
}
