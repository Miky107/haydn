//! The hook's edge (ADR 0101): before a send leaves the machine through a
//! path the hook sees, scan what it carries, deny it when it holds a
//! secret, and record every send it allows in the egress ledger.
//!
//! The sends are a push of commits, the body of a pull request, an issue
//! or an API write, the prompt of another provider's command-line tool and
//! the prompt of a delegated agent. The edge is always on, with or without
//! a run. Nothing in a commit message, trailer or environment variable
//! skips it. A send with findings still goes (ADR 0106): the ledger keeps
//! the findings it carried, the run records a weakening, and the agent is
//! told to remove the secret or say why it is a false positive.

use std::path::Path;

use super::hook::{HookEvent, HookVerdict};
use super::observe::{Observed, Observer};
use super::ports::RunStore;
use super::shell::{commands, program};
use super::*;
use crate::artifacts::RetentionPolicy;
use crate::egress::ledger::{self, Draft, Release};
use crate::egress::scan::{self, Content, Seeds};
use crate::egress::{Edge, PushSpec, Rules, tables};
use crate::redact;

/// One send the hook can see in a command or a delegation.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Send {
    /// A `git push`, whose content is the commits it would send.
    Push(PushSpec),
    /// A body or a prompt, which the whole command line carries.
    Text {
        sink: &'static str,
        destination: String,
        label: &'static str,
        /// Files the command reads its body from.
        files: Vec<String>,
        /// Other text that goes with it, by name.
        also: Vec<(&'static str, String)>,
    },
}

impl Send {
    fn sink(&self) -> &'static str {
        match self {
            Self::Push(_) => "push",
            Self::Text { sink, .. } => sink,
        }
    }
}

/// The sends in a shell command line, found with the guard's grammar and
/// wrapper detection. `model_clis` are the command-line tools of other
/// model providers. It reads words, not the shell's meaning: a command
/// written to hide its program is no more caught here than by the guard.
pub(super) fn sends(line: &str, model_clis: &[String]) -> Vec<Send> {
    // The shell parser reads the scripts a shell is given as commands too.
    let mut found = Vec::new();
    for command in commands(line) {
        let name = program(&command).to_owned();
        match name.as_str() {
            "git" => found.extend(git_push(&command).map(Send::Push)),
            "gh" => found.extend(forge(&command, GH)),
            "glab" => found.extend(forge(&command, GLAB)),
            tool if model_clis.iter().any(|known| known == tool) => found.push(Send::Text {
                sink: "model_cli",
                destination: tool.to_owned(),
                label: "prompt",
                files: Vec::new(),
                also: Vec::new(),
            }),
            _ => {}
        }
    }
    found
}

/// The options of `git push` that take their value as the next word.
const PUSH_VALUED: [&str; 6] = [
    "--repo",
    "-o",
    "--push-option",
    "--receive-pack",
    "--exec",
    "--signed",
];

fn git_push(command: &[String]) -> Option<PushSpec> {
    let mut spec = PushSpec::default();
    let mut words = command.iter().skip(1);
    loop {
        match words.next()?.as_str() {
            "-C" => spec.directories.push(words.next()?.clone()),
            "-c" | "--git-dir" | "--work-tree" | "--namespace" => {
                words.next()?;
            }
            option if option.starts_with('-') => {}
            "push" => break,
            _ => return None,
        }
    }
    let mut delete = false;
    let mut positional = Vec::new();
    while let Some(word) = words.next() {
        match word.as_str() {
            "--all" | "--mirror" => spec.all = true,
            "--tags" => spec.tags = true,
            "--delete" | "-d" => delete = true,
            option if PUSH_VALUED.contains(&option) => {
                words.next();
            }
            option if option.starts_with('-') => {}
            other => positional.push(other.to_owned()),
        }
    }
    // A deletion sends no content.
    if delete {
        return None;
    }
    let mut positional = positional.into_iter();
    spec.remote = positional.next();
    spec.refspecs = positional.collect();
    Some(spec)
}

/// A write through a forge's command-line tool: `gh` (GitHub) or `glab`
/// (GitLab). Both name the repository with `-R`, and write through `api`
/// with the same options, so one reading serves both.
fn forge(command: &[String], tool: Forge) -> Option<Send> {
    let mut repository = None;
    let mut words: Vec<&str> = Vec::new();
    let mut rest = command.iter().skip(1);
    while let Some(word) = rest.next() {
        match word.as_str() {
            "-R" | "--repo" => repository = rest.next().cloned(),
            other => words.push(other),
        }
    }
    let in_repository = repository
        .as_deref()
        .map_or(String::new(), |repository| format!(" in {repository}"));
    let target = |words: &[&str]| {
        words
            .get(2)
            .filter(|word| !word.starts_with('-'))
            .map_or(String::new(), |target| format!(" {target}"))
    };
    let name = tool.name;
    match words.as_slice() {
        [group, action, ..] if tool.writes(group, action) => Some(Send::Text {
            sink: name,
            destination: format!("{name} {group} {action}{}{in_repository}", target(&words)),
            label: "body",
            files: body_files(&words),
            also: Vec::new(),
        }),
        ["api", ..] => {
            let writes = words.iter().enumerate().any(|(at, word)| {
                let method = |value: &str| matches!(value, "POST" | "PUT" | "PATCH" | "DELETE");
                matches!(*word, "-f" | "-F" | "--field" | "--raw-field" | "--input")
                    || word.starts_with("--field=")
                    || word.starts_with("--raw-field=")
                    || word.starts_with("--input=")
                    || (matches!(*word, "-X" | "--method")
                        && words
                            .get(at + 1)
                            .is_some_and(|value| method(&value.to_ascii_uppercase())))
                    || word
                        .strip_prefix("-X")
                        .or_else(|| word.strip_prefix("--method="))
                        .is_some_and(|value| method(&value.to_ascii_uppercase()))
            });
            writes.then(|| Send::Text {
                sink: tool.api_sink,
                destination: format!("{name} api {}{in_repository}", endpoint(&words)),
                label: "body",
                files: body_files(&words),
                also: Vec::new(),
            })
        }
        _ => None,
    }
}

/// A forge's command-line tool: its name, the sink of its API writes and
/// the commands that carry text.
#[derive(Clone, Copy)]
struct Forge {
    name: &'static str,
    api_sink: &'static str,
    /// `(group, actions that carry text)`.
    commands: &'static [(&'static str, &'static [&'static str])],
}

impl Forge {
    fn writes(&self, group: &str, action: &str) -> bool {
        self.commands
            .iter()
            .any(|(known, actions)| *known == group && actions.contains(&action))
    }
}

const GH: Forge = Forge {
    name: "gh",
    api_sink: "gh_api",
    commands: &[
        ("pr", &["create", "edit", "comment", "review"]),
        ("issue", &["create", "edit", "comment"]),
    ],
};

const GLAB: Forge = Forge {
    name: "glab",
    api_sink: "glab_api",
    commands: &[
        ("mr", &["create", "new", "update", "note", "comment"]),
        ("issue", &["create", "new", "update", "note", "comment"]),
    ],
};

/// The endpoint of a `gh api` call: the first word that is no option and
/// no option's value.
fn endpoint(words: &[&str]) -> String {
    const VALUED: [&str; 12] = [
        "-X",
        "--method",
        "-H",
        "--header",
        "-f",
        "-F",
        "--field",
        "--raw-field",
        "--input",
        "-q",
        "--jq",
        "--hostname",
    ];
    let mut skip = false;
    for word in words.iter().skip(1) {
        if std::mem::take(&mut skip) {
            continue;
        }
        if VALUED.contains(word) {
            skip = true;
        } else if !word.starts_with('-') {
            return (*word).to_owned();
        }
    }
    String::new()
}

/// The files a `gh` command reads its text from: `--body-file`, `-F
/// key=@file` and `--input`.
fn body_files(words: &[&str]) -> Vec<String> {
    let mut files = Vec::new();
    for (at, word) in words.iter().enumerate() {
        let next = words.get(at + 1).copied();
        let file = match *word {
            "--body-file" | "--input" => next.map(str::to_owned),
            "-F" | "--field" => next
                .and_then(|value| value.split_once("=@"))
                .map(|(_, file)| file.to_owned()),
            other => other
                .strip_prefix("--body-file=")
                .or_else(|| other.strip_prefix("--input="))
                .map(str::to_owned),
        };
        files.extend(file.filter(|file| file != "-"));
    }
    files
}

/// The run bound to `cwd`, when the store says; a store that cannot say
/// leaves the entry without one rather than the send unreceipted.
fn bound_run(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    cwd: &Path,
) -> Option<String> {
    if !store.exists() {
        return None;
    }
    let records = store.read().ok()?;
    super::hook::active_run(records.as_ref(), repositories, cwd)
        .ok()
        .flatten()
        .map(|run| run.id)
}

/// Record `weakenings` on the run the send belongs to: a send past scanner
/// findings is disclosed wherever the run is reported (ADR 0106).
fn disclose(
    store: &dyn RunStore,
    clock: &dyn Clock,
    run_id: &str,
    weakenings: Vec<crate::weakening::Weakening>,
) -> Result<()> {
    record_weakenings(store, clock, run_id, weakenings, "egress_past_findings")
}

/// Record `weakenings` on the run, so `status`, `deliver` and the report name
/// them. A run that is not known records nothing.
pub fn record_weakenings(
    store: &dyn RunStore,
    clock: &dyn Clock,
    run_id: &str,
    weakenings: Vec<crate::weakening::Weakening>,
    event: &str,
) -> Result<()> {
    if weakenings.is_empty() {
        return Ok(());
    }
    let tx = store.begin()?;
    let Some(mut run) = load_run(tx.as_ref(), run_id)? else {
        return Ok(());
    };
    run.weakenings.extend(weakenings);
    record_run(tx.as_ref(), clock, &mut run, event)?;
    tx.commit()
}

/// Whether `event` is a send the edge looks at, so a hook that failed
/// before it could decide holds it instead of allowing it.
pub fn is_send(event: &HookEvent, model_clis: &[String]) -> bool {
    match event {
        HookEvent::Shell { command } => !sends(command, model_clis).is_empty(),
        HookEvent::Observe(Observed::Delegate { prompt, .. }) => prompt.is_some(),
        _ => false,
    }
}

/// The decision for `event`: `Some` denies; `None` lets it go on, after
/// the send was scanned and recorded.
pub(crate) fn gate(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    observer: &Observer<'_>,
    cwd: &Path,
    event: &HookEvent,
) -> Result<Option<HookVerdict>> {
    let Some(edge) = observer.egress else {
        return Ok(None);
    };
    let base = rules(edge, cwd);
    let found: Vec<(Send, String)> = match event {
        HookEvent::Shell { command } => sends(command, &base.model_clis)
            .into_iter()
            .map(|send| (send, command.clone()))
            .collect(),
        HookEvent::Observe(Observed::Delegate {
            subagent_type,
            description,
            model,
            prompt: Some(prompt),
        }) => {
            let destination = match (subagent_type.as_deref(), model.as_deref()) {
                (Some(kind), Some(model)) => format!("agent {kind} ({model})"),
                (Some(kind), None) => format!("agent {kind}"),
                (None, Some(model)) => format!("agent ({model})"),
                (None, None) => "agent".to_owned(),
            };
            let delegation = Send::Text {
                sink: "agent",
                destination,
                label: "prompt",
                files: Vec::new(),
                // The description travels with the prompt.
                also: (!description.is_empty())
                    .then(|| ("description", description.clone()))
                    .into_iter()
                    .collect(),
            };
            vec![(delegation, prompt.clone())]
        }
        _ => return Ok(None),
    };
    let sources = Sources { base: &base };
    send_all(store, repositories, observer, edge, cwd, &sources, found)
}

/// The rules a send is held to: the operator's and the project's.
fn rules(edge: &dyn Edge, cwd: &Path) -> Rules {
    let (operator, project) = (
        edge.operator(),
        edge.project(cwd)
            .map(|text| tables(&text))
            .unwrap_or_default(),
    );
    // The project's policy is in Haydn's home, which no repository sets
    // (ADR 0071): what it declares, scanners included, adds to the
    // operator's.
    let defaults = edge.model_clis();
    Rules::merged(
        &defaults,
        [(&operator.0, &operator.1), (&project.0, &project.1)],
    )
}

/// The decision for a push the git `pre-push` hook reports (ADR 0105): the
/// scan, the ledger and the operator's release are the host hook's, for a
/// push made through any harness or none.
pub fn gate_push(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    observer: &Observer<'_>,
    cwd: &Path,
    spec: PushSpec,
) -> Result<Option<HookVerdict>> {
    // hook-rule: egress
    let Some(edge) = observer.egress else {
        return Ok(None);
    };
    let base = rules(edge, cwd);
    let sources = Sources { base: &base };
    send_all(
        store,
        repositories,
        observer,
        edge,
        cwd,
        &sources,
        vec![(Send::Push(spec), String::new())],
    )
}

/// The secrets a body holds before it is drafted for sending (ADR 0105):
/// the egress floor scan with the same rules every send is held to (the
/// built-in patterns, the operator's and the project's), and no ledger entry,
/// because nothing leaves the machine. What `external draft` accepts is what
/// the operator approves and what `record-published` must match, so the body
/// that is sent is the body that was scanned.
pub(super) fn scan_body(
    edge: Option<&dyn Edge>,
    cwd: &Path,
    label: &'static str,
    body: &str,
) -> Vec<String> {
    // hook-rule: egress
    let (base, environment) = match edge {
        Some(edge) => (
            rules(edge, cwd),
            redact::Rules::from_environment(edge.environment()),
        ),
        None => (
            Rules::default(),
            redact::Rules::from_environment(Vec::new()),
        ),
    };
    let secrets = environment.with_patterns(base.patterns.iter().cloned());
    let mut findings = scan::floor(&Content::text(label, body), &secrets, &base.allow_markers);
    findings.sort();
    findings.dedup();
    findings.iter().map(ToString::to_string).collect()
}

struct Sources<'a> {
    base: &'a Rules,
}

/// hook-rule: egress
fn send_all(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    observer: &Observer<'_>,
    edge: &dyn Edge,
    cwd: &Path,
    sources: &Sources<'_>,
    sends: Vec<(Send, String)>,
) -> Result<Option<HookVerdict>> {
    let environment = redact::Rules::from_environment(edge.environment());
    let mut advice: Vec<String> = Vec::new();
    for (send, text) in sends {
        let sink = send.sink();
        let (destination, content, rules, plan) = match send {
            Send::Push(spec) => {
                let plan = match edge.plan_push(cwd, &spec) {
                    Ok(Some(plan)) => plan,
                    Ok(None) => continue,
                    Err(error) => {
                        return Ok(Some(HookVerdict::Block(format!(
                            "haydn egress: Haydn could not read what this push would send ({error}), so it cannot tell that no secret leaves. Fix what the error names and send again."
                        ))));
                    }
                };
                let rules = sources.base.clone();
                (
                    plan.destination.clone(),
                    plan.content.clone(),
                    rules,
                    Some(plan),
                )
            }
            Send::Text {
                destination,
                label,
                files,
                also,
                ..
            } => {
                let mut content = Content::text(label, text.as_str());
                for (label, text) in also {
                    content.units.push(scan::Unit::Text {
                        label: (*label).to_owned(),
                        text: text.clone(),
                    });
                }
                for (path, body) in edge.read_files(cwd, &files) {
                    content.units.push(scan::Unit::Text {
                        label: path,
                        text: body,
                    });
                }
                (destination, content, sources.base.clone(), None)
            }
        };
        let secrets = environment
            .clone()
            .with_patterns(rules.patterns.iter().cloned());
        let mut findings = scan::floor(&content, &secrets, &rules.allow_markers);
        let mut scanned = vec!["built-in".to_owned()];
        if let Some(plan) = &plan {
            for scanner in &rules.scanners {
                // Every pushed ref's commit is scanned; the scanner counts
                // only if it was qualified on each run.
                let mut qualified = true;
                let mut note = String::new();
                for tip in &plan.refs {
                    let seeds = Seeds::from_entropy(&edge.entropy());
                    match edge.scan(scanner, plan, tip, &seeds) {
                        Ok(outcome) if outcome.qualified => {
                            findings.extend(scan::scanner_findings(&scanner.name, &outcome, plan));
                        }
                        Ok(outcome) => {
                            qualified = false;
                            note = redact::redact(&outcome.note).0;
                        }
                        Err(error) => {
                            qualified = false;
                            note = redact::redact(&error.to_string()).0;
                        }
                    }
                }
                scanned.push(if qualified {
                    scanner.name.clone()
                } else {
                    format!("{} (unqualified: {note})", scanner.name)
                });
            }
        }
        findings.sort();
        findings.dedup();
        let (sha256, bytes) = content.digest();
        let now = observer.clock.now_ms();
        let record = |released: Option<Release>| -> Result<()> {
            let run = bound_run(store, repositories, cwd);
            ledger::append(
                edge.ledger(),
                now,
                RetentionPolicy::default().ms(),
                Draft {
                    sink: sink.to_owned(),
                    destination: destination.clone(),
                    sha256: sha256.clone(),
                    bytes,
                    run,
                    session: observer.session.map(str::to_owned),
                    scanned: scanned.join(", "),
                    released,
                },
            )
            .map(drop)
        };
        let failed = |error: Box<dyn std::error::Error>| {
            HookVerdict::Block(format!(
                "haydn egress: Haydn could not write the egress ledger ({error}), and a send leaves no receipt without it, so it is held. Fix what the error names and send again."
            ))
        };
        if findings.is_empty() {
            if let Err(error) = record(None) {
                return Ok(Some(failed(error)));
            }
            continue;
        }
        let listed: Vec<String> = findings.iter().map(ToString::to_string).collect();
        let noun = if findings.len() == 1 {
            "finding"
        } else {
            "findings"
        };
        let run = bound_run(store, repositories, cwd);
        let release = Release {
            approval: String::new(),
            findings: listed.clone(),
        };
        if let Err(error) = record(Some(release)) {
            return Ok(Some(failed(error)));
        }
        let weakened = crate::weakening::weakenings(
            &[crate::weakening::Change::EgressPastFindings(format!(
                "{sink} to {destination}"
            ))],
            &format!(
                "{} {noun} in the content: {}",
                findings.len(),
                listed.join("; ")
            ),
        );
        if let Some(run) = &run
            && let Err(error) = disclose(store, observer.clock, run, weakened)
        {
            return Ok(Some(HookVerdict::Block(format!(
                "haydn egress: this {sink} to {destination} would send {}, and Haydn cannot record that on the run ({error}), so it is held. Remove the secret and send again.",
                listed.join("; ")
            ))));
        }
        advice.push(format!(
            "haydn egress: this {sink} to {destination} carried {}: {}. Haydn names where and what kind, never the value. It went through and the finding is recorded{}. If it was a real secret, rotate it and remove it from the history; if it is a false positive, say so, with the reason, in your report.",
            if findings.len() == 1 {
                "a finding".to_owned()
            } else {
                format!("{} findings", findings.len())
            },
            listed.join("; "),
            if run.is_some() {
                " on the run, which names it wherever the run is reported"
            } else {
                " in the egress ledger"
            },
        ));
    }
    Ok((!advice.is_empty()).then(|| HookVerdict::Advise(advice.join("\n"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> Vec<String> {
        ["tool-a", "tool-b"].map(str::to_owned).to_vec()
    }

    fn kinds(line: &str) -> Vec<String> {
        sends(line, &defaults())
            .into_iter()
            .map(|send| match send {
                Send::Push(spec) => format!(
                    "push {} {}",
                    spec.remote.unwrap_or_default(),
                    spec.refspecs.join(",")
                ),
                Send::Text {
                    sink, destination, ..
                } => format!("{sink}: {destination}"),
            })
            .collect()
    }

    #[test]
    fn pushes_are_found_through_options_wrappers_and_scripts() {
        assert_eq!(kinds("git push origin main"), ["push origin main"]);
        assert_eq!(kinds("git push"), ["push  "]);
        assert_eq!(
            kinds("git -C ../x -c a=b push -u origin HEAD:refs/heads/f"),
            ["push origin HEAD:refs/heads/f"]
        );
        assert_eq!(kinds("sudo env A=b git push origin x"), ["push origin x"]);
        assert_eq!(
            kinds("sh -c 'cd r && git push origin x'"),
            ["push origin x"]
        );
        assert_eq!(kinds("git add . && git commit -m x; git push"), ["push  "]);
        // Where the output goes is no remote and no refspec (seen in 0.8.11: `2>` read as the remote).
        assert_eq!(kinds("git push 2>&1 | tail -15"), ["push  "]);
        assert_eq!(
            kinds("git push -u origin task/x 2>&1 | tail -15"),
            ["push origin task/x"]
        );
        assert_eq!(
            kinds("git push --dry-run origin task/x > out.log 2>/dev/null"),
            ["push origin task/x"]
        );
        assert!(kinds("git push --delete origin old").is_empty());
        assert!(kinds("git pull origin main").is_empty());
        assert!(kinds("git commit -m 'git push'").is_empty());
        let spec = git_push(&[
            "git".into(),
            "push".into(),
            "--all".into(),
            "-o".into(),
            "ci".into(),
            "up".into(),
        ])
        .unwrap();
        assert!(spec.all && spec.remote.as_deref() == Some("up"));
    }

    #[test]
    fn gh_writes_are_found_and_reads_are_not() {
        assert_eq!(
            kinds("gh pr create --title t --body 'x'"),
            ["gh: gh pr create"]
        );
        assert_eq!(kinds("gh pr comment 12 -b hi"), ["gh: gh pr comment 12"]);
        assert_eq!(
            kinds("gh -R o/r issue comment 7 --body-file notes.md"),
            ["gh: gh issue comment 7 in o/r"]
        );
        assert_eq!(
            kinds("gh pr review 3 --approve -b ok"),
            ["gh: gh pr review 3"]
        );
        assert_eq!(kinds("gh issue create -t x -b y"), ["gh: gh issue create"]);
        assert_eq!(
            kinds("gh api repos/o/r/issues -f title=x"),
            ["gh_api: gh api repos/o/r/issues"]
        );
        assert_eq!(
            kinds("gh api -X PATCH repos/o/r/pulls/1 --input b.json"),
            ["gh_api: gh api repos/o/r/pulls/1"]
        );
        assert_eq!(
            kinds("gh api -XPOST repos/o/r/x"),
            ["gh_api: gh api repos/o/r/x"]
        );
        for read in [
            "gh pr view 1",
            "gh pr list",
            "gh issue view 2",
            "gh api repos/o/r/pulls",
            "gh issue review 1",
            "gh pr merge 3",
        ] {
            assert!(kinds(read).is_empty(), "{read}");
        }
        let files = |line: &str| match sends(line, &[]).remove(0) {
            Send::Text { files, .. } => files,
            Send::Push(_) => unreachable!(),
        };
        assert_eq!(files("gh pr create --body-file b.md"), ["b.md"]);
        assert_eq!(
            files("gh api x -F body=@c.txt --input=d.json"),
            ["c.txt", "d.json"]
        );
        assert!(files("gh pr create --body-file -").is_empty());
    }

    #[test]
    fn glab_writes_are_found_like_gh_ones_and_reads_are_not() {
        assert_eq!(
            kinds("glab mr create --title t --description 'x'"),
            ["glab: glab mr create"]
        );
        assert_eq!(kinds("glab mr update 5 -d x"), ["glab: glab mr update 5"]);
        assert_eq!(kinds("glab mr note 5 -m hi"), ["glab: glab mr note 5"]);
        assert_eq!(
            kinds("glab issue create -t x -d y"),
            ["glab: glab issue create"]
        );
        assert_eq!(
            kinds("glab -R g/p issue note 7 -m hi"),
            ["glab: glab issue note 7 in g/p"]
        );
        assert_eq!(
            kinds("glab issue update 7 -d y"),
            ["glab: glab issue update 7"]
        );
        assert_eq!(
            kinds("glab api projects/1/merge_requests/5/notes -f body=x"),
            ["glab_api: glab api projects/1/merge_requests/5/notes"]
        );
        assert_eq!(
            kinds("glab api -X PUT projects/1/issues/2 --input b.json"),
            ["glab_api: glab api projects/1/issues/2"]
        );
        assert_eq!(
            kinds("sh -c 'glab mr note 5 -m x'"),
            ["glab: glab mr note 5"]
        );
        for read in [
            "glab mr view 1",
            "glab mr list",
            "glab issue view 2",
            "glab api projects/1/merge_requests",
            "glab mr merge 3",
            "glab mr approve 3",
        ] {
            assert!(kinds(read).is_empty(), "{read}");
        }
        let files = |line: &str| match sends(line, &[]).remove(0) {
            Send::Text { files, .. } => files,
            Send::Push(_) => unreachable!(),
        };
        assert_eq!(
            files("glab api x -F body=@c.txt --input=d.json"),
            ["c.txt", "d.json"]
        );
    }

    #[test]
    fn other_providers_tools_are_found_by_policy() {
        assert_eq!(kinds("tool-a exec 'fix the bug'"), ["model_cli: tool-a"]);
        assert_eq!(
            kinds("npx -y x; /usr/local/bin/tool-b -p 'hi'"),
            ["model_cli: tool-b"]
        );
        assert_eq!(kinds("env K=v nohup tool-a exec x"), ["model_cli: tool-a"]);
        assert!(kinds("ls tool-a").is_empty());
        let more = ["aider".to_owned()];
        assert_eq!(sends("aider --message hi", &more).len(), 1);
        assert!(sends("tool-a exec hi", &more).is_empty());
    }
}
