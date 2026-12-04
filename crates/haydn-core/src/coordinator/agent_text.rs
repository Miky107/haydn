//! Enforce, don't narrate (ADR 0094), scoped to a run: which agent text is in
//! scope, what the agent says each claim is, and the refusal to delete an
//! enforceable claim before something enforceable replaces it.
//!
//! The pure rules are in [`crate::agent_text`]. This module reads the store
//! and the trees, and writes only to the store: nothing goes into the
//! repository.

use std::collections::BTreeMap;

use super::observe::place;
use super::ports::{Clock, Operator, SessionRecord};
use super::*;
use crate::agent_text::{self as rules, Claim, Class, Entry};
use crate::detect::{Event, Observation};

/// The agent-text globs the project declared. Bridge: ADR 0071 puts the
/// project's policy in Haydn's home, which this release does not have, so
/// the confirmed declaration is a record in the run store, keyed by
/// checkout. When the home lands, only this function changes.
pub(super) fn declared_globs(records: &dyn Records, repo: &str) -> Result<Vec<String>> {
    Ok(records
        .session_events(None, None, Some(repo))?
        .into_iter()
        .rev()
        .find_map(|record| match record.event.observation {
            Observation::TextClasses { globs } if record.event.repo.as_deref() == Some(repo) => {
                Some(globs)
            }
            _ => None,
        })
        .unwrap_or_default())
}

/// What `haydn text propose` did.
#[derive(Serialize)]
pub struct Proposed {
    pub declared: bool,
    pub globs: Vec<String>,
}

/// Ask the user to declare `globs` as the project's agent text. Without
/// globs, say what is declared and ask for nothing. Haydn suggests none: the
/// agent proposes them from the project, and the user confirms.
pub fn propose(
    context: RunContext<'_>,
    operator: &dyn Operator,
    directory: &Path,
    globs: Vec<String>,
) -> Result<Proposed> {
    let repository = context.repositories.open(directory)?;
    let repo = repository.root().to_string_lossy().into_owned();
    if globs.is_empty() {
        let globs = if context.store.exists() {
            declared_globs(context.store.read()?.as_ref(), &repo)?
        } else {
            Vec::new()
        };
        return Ok(Proposed {
            declared: !globs.is_empty(),
            globs,
        });
    }
    rules::validate_globs(&globs)?;
    operator.require_available()?;
    let presentation = format!(
        "Declare these globs as this project's agent-facing text, which `haydn text` scopes to a run's work: {}.\nIt reads nothing and writes nothing into the repository; only paths that match are recorded when a session opens them.",
        globs.join(", ")
    );
    if !operator.confirm(&presentation, "textclasses")? {
        return Ok(Proposed {
            declared: false,
            globs: Vec::new(),
        });
    }
    let tx = context.store.begin()?;
    tx.save_session_event(&SessionRecord {
        key: format!("text_classes:{}", context.clock.now_ms()),
        session: String::new(),
        run_id: None,
        event: Event {
            observation: Observation::TextClasses {
                globs: globs.clone(),
            },
            repo: Some(repo),
            tree: None,
            at_ms: context.clock.now_ms(),
        },
    })?;
    tx.commit()?;
    Ok(Proposed {
        declared: true,
        globs,
    })
}

/// Record a read of agent text, when the project declared any and the path
/// matches. A read of anything else leaves no record.
pub(super) fn record_read(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    cwd: &Path,
    paths: &[PathBuf],
    session: Option<&str>,
    call: Option<&str>,
) -> Result<()> {
    if !store.exists() {
        return Ok(());
    }
    let Some(root) = repositories
        .locate(cwd)
        .map(|located| located.root)
        .or_else(|| {
            repositories
                .open(cwd)
                .ok()
                .map(|view| view.root().to_path_buf())
        })
    else {
        return Ok(());
    };
    let repo = root.to_string_lossy().into_owned();
    let globs = declared_globs(store.read()?.as_ref(), &repo)?;
    let kept: Vec<String> = paths
        .iter()
        .filter_map(|path| rules::read_path(&globs, &root, path))
        .collect();
    if kept.is_empty() {
        return Ok(());
    }
    let now = clock.now_ms();
    let tx = store.begin()?;
    let run = match place(tx.as_ref(), repositories, cwd)? {
        Some(place) => place.run,
        None => return Ok(()),
    };
    let session = session.map_or_else(|| format!("cwd:{repo}"), str::to_owned);
    for path in kept {
        let key = match call {
            Some(call) => format!("read:{call}:{path}"),
            None => format!("read:{path}:{}", now / 2_000),
        };
        tx.save_session_event(&SessionRecord {
            key,
            session: session.clone(),
            run_id: run.as_ref().map(|run| run.id.clone()),
            event: Event {
                observation: Observation::Read { path },
                repo: Some(repo.clone()),
                tree: None,
                at_ms: now,
            },
        })?;
    }
    tx.commit()
}

/// Record that a host session reports finished reads, so an absence of them
/// means the agent did not open the file rather than that nobody could tell.
pub(super) fn announce_reads(
    store: &dyn RunStore,
    repositories: &dyn RepositoryProvider,
    clock: &dyn Clock,
    cwd: &Path,
    session: Option<&str>,
) -> Result<()> {
    let Some(root) = repositories
        .locate(cwd)
        .map(|located| located.root)
        .or_else(|| {
            repositories
                .open(cwd)
                .ok()
                .map(|view| view.root().to_path_buf())
        })
    else {
        return Ok(());
    };
    let tx = store.begin()?;
    tx.save_session_event(&SessionRecord {
        key: "reads_reported".to_owned(),
        session: session.unwrap_or("-").to_owned(),
        run_id: None,
        event: Event {
            observation: Observation::ReadsReported,
            repo: Some(root.to_string_lossy().into_owned()),
            tree: None,
            at_ms: clock.now_ms(),
        },
    })?;
    tx.commit()
}

/// Why a cited check, rule, lever or gate rule does not stand in for a
/// deleted claim, or `None` when its qualification is current. A verifier
/// (a check, a lever, a gate rule's verifier) stands when `check --fault`
/// or `--fault-from` showed it catches a mistake in this environment, and a
/// lever also while its covered paths are unchanged. `rule:ID` cites the
/// rules table ([ADR 0080]): the rule must be raised to a level a check
/// enforces, and that check must stand.
pub(super) fn cite_standing(
    run: &Run,
    repository: &dyn crate::repository::RepositoryView,
    cite: &str,
) -> Option<String> {
    let check = match cite.strip_prefix("rule:") {
        Some(id) => {
            let Some(entry) = super::rules::table(run)
                .into_iter()
                .find(|entry| entry.rule.id() == id)
            else {
                return Some("rule_unknown".to_owned());
            };
            let rule = entry.rule;
            if !rule.level.enforced() {
                return Some(super::rules::RULE_NOT_RAISED.to_owned());
            }
            match rule.check.as_deref() {
                Some(check) => check.to_owned(),
                None => return Some(super::rules::RULE_UNQUALIFIED.to_owned()),
            }
        }
        None => cite.to_owned(),
    };
    let Some(binding) = run.bindings.iter().find(|binding| binding.id == check) else {
        return Some("check_unknown".to_owned());
    };
    let current = matches!(
        super::report_gate::standing_of(run, repository, &check),
        Ok((super::report_gate::Standing::Current, _))
    );
    let stale = binding.lever.is_some()
        && matches!(
            super::lever_gate::shortfall(run, &check, super::unmet::latest_subject(run)),
            Some(super::lever_gate::UNQUALIFIED | super::lever_gate::STALE)
        );
    (!current || stale).then(|| "check_unqualified".to_owned())
}

/// Everything the run's records and trees say about its agent text.
struct Scope {
    globs: Vec<String>,
    entries: Vec<Entry>,
    reads_reported: bool,
    claims: Vec<Claim>,
    outcome: rules::Outcome,
}

fn short(object: &str) -> &str {
    object.get(..12).unwrap_or(object)
}

fn scope(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    run: &Run,
    subject: &str,
) -> Result<Scope> {
    let repo = run.repository.to_string_lossy().into_owned();
    let globs = declared_globs(records, &repo)?;
    let mut scope = Scope {
        globs,
        entries: Vec::new(),
        reads_reported: false,
        claims: Vec::new(),
        outcome: rules::Outcome::default(),
    };
    if scope.globs.is_empty() {
        return Ok(scope);
    }
    let view = repository_for_run(repositories, run)?;
    let base = view.tree(&run.baseline)?;
    let changes = view.changes(&base, subject)?;
    let mut facts = rules::Facts::default();
    facts
        .touched
        .extend(changes.iter().map(|change| change.path.clone()));
    let run_events = records.run_events(&run.id)?;
    let sessions: Vec<&str> = run_events
        .iter()
        .map(|record| record.session.as_str())
        .filter(|session| !session.is_empty())
        .collect();
    for record in records.repo_reads(&repo)? {
        match &record.event.observation {
            Observation::Read { path } => {
                *facts.opened_total.entry(path.clone()).or_default() += 1;
                if record.run_id.as_deref() == Some(run.id.as_str()) {
                    *facts.opened_in_run.entry(path.clone()).or_default() += 1;
                }
            }
            Observation::ReadsReported if sessions.contains(&record.session.as_str()) => {
                scope.reads_reported = true;
            }
            _ => {}
        }
    }
    for record in &run_events {
        if let Observation::Classified {
            file,
            line,
            digest,
            class,
            check,
            reason,
        } = &record.event.observation
        {
            scope.claims.push(Claim {
                file: file.clone(),
                line: *line,
                digest: digest.clone(),
                class: *class,
                check: check.clone(),
                reason: reason.clone(),
            });
        }
    }

    let entries = view.entries(subject)?;
    let mut texts: BTreeMap<String, (usize, Option<String>)> = BTreeMap::new();
    for entry in entries
        .iter()
        .filter(|entry| entry.is_regular() && rules::is_agent_text(&scope.globs, &entry.path))
    {
        texts.insert(
            entry.path.clone(),
            match view.blob(&entry.object, rules::READ_LIMIT) {
                Ok(bytes) => (bytes.len(), String::from_utf8(bytes).ok()),
                Err(_) => (rules::READ_LIMIT + 1, None),
            },
        );
    }
    for change in changes
        .iter()
        .filter(|change| change.status.starts_with('D'))
    {
        if rules::is_agent_text(&scope.globs, &change.path) {
            texts.entry(change.path.clone()).or_insert((0, None));
        }
    }
    let files: Vec<rules::File<'_>> = texts
        .iter()
        .map(|(path, (bytes, text))| rules::File {
            path,
            bytes: *bytes,
            text: text.as_deref(),
        })
        .collect();
    scope.entries = rules::inventory(&scope.globs, &files, &facts);

    // The deletion gate reads the baseline's claims against what the candidate keeps.
    let mut deleted = Vec::new();
    for entry in view
        .entries(&base)?
        .iter()
        .filter(|entry| entry.is_regular() && rules::is_agent_text(&scope.globs, &entry.path))
        .filter(|entry| facts.touched.contains(&entry.path))
    {
        let Ok(old) = view.blob(&entry.object, rules::READ_LIMIT) else {
            continue;
        };
        let Ok(old) = String::from_utf8(old) else {
            continue;
        };
        let new = texts
            .get(&entry.path)
            .and_then(|(_, text)| text.as_deref())
            .unwrap_or_default();
        deleted.extend(rules::deleted_lines(&entry.path, &old, new));
    }
    scope.outcome = rules::gate(&deleted, &scope.claims, &|cite| cite_standing(run, view.as_ref(), cite));
    Ok(scope)
}

/// The delivery requirements the deletion gate holds: each enforceable claim
/// the candidate deleted without a check whose qualification is current.
pub(super) fn blockers(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    run: &Run,
    subject: &str,
) -> Result<Vec<(String, String)>> {
    Ok(scope(records, repositories, run, subject)?
        .outcome
        .held
        .into_iter()
        .map(|held| (format!("text:{}:{}", held.file, held.line), held.reason))
        .collect())
}

/// What `haydn text inventory` lists.
#[derive(Serialize)]
pub struct Inventory {
    pub run_id: String,
    pub declared: Vec<String>,
    /// Whether the run's sessions came from a host that reports reads.
    pub reads_reported: bool,
    pub files: Vec<Entry>,
    /// Said when the host reports no reads, in place of read counts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reads: Option<&'static str>,
}

const NOT_REPORTED: &str = "reads not reported by this host";

/// The agent-text files in scope for the run on `subject`, and no others.
pub fn inventory(context: RunContext<'_>, run_id: &str, subject: &str) -> Result<Inventory> {
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let found = scope(records.as_ref(), context.repositories, &run, subject)?;
    Ok(Inventory {
        run_id: run.id,
        declared: found.globs,
        reads_reported: found.reads_reported,
        files: found.entries,
        reads: (!found.reads_reported).then_some(NOT_REPORTED),
    })
}

/// What `haydn text classify` recorded.
#[derive(Serialize)]
pub struct Classified {
    pub run_id: String,
    pub file: String,
    pub line: u32,
    pub class: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
}

/// Record the agent's class for one line of agent text as the run's
/// baseline has it, scoped to the run.
pub fn classify(
    context: RunContext<'_>,
    run_id: &str,
    claim: &str,
    class: Class,
    check: Option<String>,
    reason: &str,
) -> Result<Classified> {
    let (file, line) = rules::parse_claim(claim)?;
    let reason = reason.trim();
    if reason.is_empty() || reason.chars().count() > 500 || reason.chars().any(char::is_control) {
        return Err("a reason takes 1 to 500 characters, without control characters".into());
    }
    let check = match (class, check) {
        (Class::Enforceable, check) => check
            .map(|check| check.trim().to_owned())
            .filter(|check| !check.is_empty()),
        (_, None) => None,
        (_, Some(_)) => return Err("`--check` applies to `--class enforceable`".into()),
    };
    if let Some(check) = &check
        && (check.chars().count() > 128 || check.chars().any(char::is_control))
    {
        return Err("a check, rule, lever or gate rule is cited by its id".into());
    }
    let records = context.store.read()?;
    let run = load_run(records.as_ref(), run_id)?.ok_or("unknown run")?;
    let repo = run.repository.to_string_lossy().into_owned();
    let globs = declared_globs(records.as_ref(), &repo)?;
    if globs.is_empty() {
        return Err(
            "no agent text is declared: propose its globs with `haydn text propose --glob G...`"
                .into(),
        );
    }
    if !rules::is_agent_text(&globs, &file) {
        return Err(format!("{file} is not agent text under the declared globs").into());
    }
    let view = repository_for_run(context.repositories, &run)?;
    let base = view.tree(&run.baseline)?;
    let object = view
        .entries(&base)?
        .into_iter()
        .find(|entry| entry.is_regular() && entry.path == file)
        .map(|entry| entry.object)
        .ok_or_else(|| {
            format!(
                "{file} is not in the run's baseline ({}): a claim the run adds is not one it can delete",
                short(&run.baseline)
            )
        })?;
    let text = String::from_utf8(view.blob(&object, rules::READ_LIMIT)?)
        .map_err(|_| "the file is not UTF-8 text")?;
    let said = rules::claim_line(&text, line)
        .ok_or("that line is blank or past the end of the file at the run's baseline")?;
    let now = context.clock.now_ms();
    let tx = context.store.begin()?;
    tx.save_session_event(&SessionRecord {
        key: format!("classified:{run_id}:{file}:{line}:{now}"),
        session: String::new(),
        run_id: Some(run.id.clone()),
        event: Event {
            observation: Observation::Classified {
                file: file.clone(),
                line,
                digest: rules::line_digest(said),
                class,
                check: check.clone(),
                reason: reason.to_owned(),
            },
            repo: Some(repo),
            tree: None,
            at_ms: now,
        },
    })?;
    tx.commit()?;
    Ok(Classified {
        run_id: run.id,
        file,
        line,
        class: class.as_str(),
        check,
    })
}

/// The report's "Enforced, not narrated" section, empty when the project
/// declared no agent text or nothing in the run touches it.
pub(super) fn report_text(
    records: &dyn Records,
    repositories: &dyn RepositoryProvider,
    run: &Run,
    subject: &str,
) -> Result<String> {
    use std::fmt::Write as _;
    let found = scope(records, repositories, run, subject)?;
    let outcome = &found.outcome;
    let kept: Vec<&Claim> = found
        .claims
        .iter()
        .filter(|claim| claim.class == Class::Judgment)
        .filter(|claim| {
            !outcome
                .judgment_deleted
                .iter()
                .any(|(file, line)| *file == claim.file && *line == claim.line)
        })
        .collect();
    let never = rules::never_opened(&found.entries);
    if found.globs.is_empty()
        || (found.entries.is_empty()
            && kept.is_empty()
            && outcome.converted.is_empty()
            && outcome.restated.is_empty())
    {
        return Ok(String::new());
    }
    fn list(out: &mut String, title: &str, lines: Vec<String>) -> std::fmt::Result {
        if !lines.is_empty() {
            writeln!(out, "{title} ({}):", lines.len())?;
            for line in lines {
                writeln!(out, "- {line}")?;
            }
            writeln!(out)?;
        }
        Ok(())
    }
    let mut out = String::from("\n## Enforced, not narrated\n\n");
    list(
        &mut out,
        "Converted into a check",
        outcome
            .converted
            .iter()
            .map(|(file, line, check)| format!("{file}:{line} → `{check}`"))
            .collect(),
    )?;
    list(
        &mut out,
        "Deleted as restating the code",
        outcome
            .restated
            .iter()
            .map(|(file, line)| format!("{file}:{line}"))
            .collect(),
    )?;
    list(
        &mut out,
        "Enforceable, deleted without a current check (holds delivery)",
        outcome
            .held
            .iter()
            .map(|held| {
                format!(
                    "{}:{} — {}",
                    held.file,
                    held.line,
                    held.reason.replace('_', " ")
                )
            })
            .collect(),
    )?;
    list(
        &mut out,
        "Judgment kept",
        kept.iter()
            .map(|claim| format!("{}:{} — {}", claim.file, claim.line, claim.reason))
            .collect(),
    )?;
    list(
        &mut out,
        "Deleted without a classification",
        outcome
            .unclassified
            .iter()
            .map(|(file, line)| format!("{file}:{line}"))
            .collect(),
    )?;
    list(
        &mut out,
        "Deleted although classified as judgment",
        outcome
            .judgment_deleted
            .iter()
            .map(|(file, line)| format!("{file}:{line}"))
            .collect(),
    )?;
    if !found.reads_reported {
        writeln!(out, "In-scope files never opened: {NOT_REPORTED}.")?;
    } else {
        list(
            &mut out,
            "In scope and never opened in this run",
            never.iter().map(|entry| entry.path.clone()).collect(),
        )?;
    }
    Ok(out.trim_end().to_owned() + "\n")
}
