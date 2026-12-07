//! Drives the coordinator through its ports only: an in-memory store, tree, and execution backend.
//! No git, container runtime, database, system clock, or randomness takes part.

mod assignments;
mod binding;
mod graph;
mod hypotheses;
mod integration;
mod playbooks;
mod quality;
mod replay;
mod resume;
mod retention;
mod standing;
mod undeclared_verifier;
mod usage;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::limits::{Boundary, ChargeState, DeadlineState, Decision, Source, Usage};
use super::ports::{
    ArtifactStore, Clock, Container, ContainerRuntime, ExecutionBackend, Executor, Ids,
    LaunchError, Observation, Operator, Records, RunContext, RunStore, Snapshot, SnapshotStager,
    Supervisor, Transaction,
};
use super::receipt::{Outcome, Receipt};
use super::request::{Input, Request};
use super::response::{AttemptDecision, Disposition, Response};
use super::{
    ApprovalTarget, Archival, AttemptState, BudgetReport, Run, approve, archive_run, budget_report,
    respond, revoke_standing, show_artifact, supervise,
};
use crate::Result;
use crate::artifacts::{
    ArchiveRecord, ArtifactRecord, ArtifactReference, Availability, CleanupDisposition,
    CleanupRecord, Role,
};
use crate::limits::{Budget, Deadline, Governs, Kind, Limit, Unit};
use crate::output::Output;
use crate::repository::SnapshotReader;
use crate::repository::{Change, EntryKind, POLICY, RepositoryProvider, RepositoryView, TreeEntry};

const ROOT: &str = "/repository";
const POLICY_TEXT: &str = r#"
schema_version = 1

[[verifications]]
id = "unit"
stage = "verify"
argv = ["make", "test"]
criterion = "CONTRIBUTING.md#tests"
"#;

#[derive(Clone, Default)]
struct Tables {
    runs: BTreeMap<String, String>,
    requests: BTreeMap<String, (String, String)>,
    events: Vec<(String, i64, String, String)>,
    artifacts: BTreeMap<String, ArtifactRecord>,
    references: Vec<ArtifactReference>,
    cleanups: Vec<CleanupRecord>,
    archives: BTreeMap<String, ArchiveRecord>,
    obligations: Vec<crate::artifacts::CleanupObligation>,
    expirations: BTreeMap<String, crate::artifacts::Expiration>,
    retired: BTreeMap<String, crate::artifacts::RetiredRequest>,
    compactions: Vec<(String, u64)>,
    session_events: Vec<super::ports::SessionRecord>,
    chat_approvals: Vec<super::chat_approval::ChatApproval>,
}

#[derive(Clone, Default)]
struct MemoryStore(Rc<RefCell<Tables>>);

struct Session {
    store: Option<MemoryStore>,
    tables: RefCell<Tables>,
}

impl RunStore for MemoryStore {
    fn exists(&self) -> bool {
        true
    }

    fn read(&self) -> Result<Box<dyn Records>> {
        Ok(Box::new(Session {
            store: None,
            tables: RefCell::new(self.0.borrow().clone()),
        }))
    }

    fn begin(&self) -> Result<Box<dyn Transaction>> {
        Ok(Box::new(Session {
            store: Some(self.clone()),
            tables: RefCell::new(self.0.borrow().clone()),
        }))
    }
}

impl Records for Session {
    fn run_state(&self, id: &str) -> Result<Option<String>> {
        Ok(self.tables.borrow().runs.get(id).cloned())
    }

    fn request(&self, id: &str) -> Result<Option<(String, String)>> {
        Ok(self.tables.borrow().requests.get(id).cloned())
    }

    fn requests(&self) -> Result<Vec<(String, String, String)>> {
        Ok(self
            .tables
            .borrow()
            .requests
            .iter()
            .map(|(id, (payload, result))| (id.clone(), payload.clone(), result.clone()))
            .collect())
    }

    fn runs(&self) -> Result<Vec<(String, String)>> {
        Ok(self.tables.borrow().runs.clone().into_iter().collect())
    }

    fn events(&self, run: &str) -> Result<Vec<(i64, String, String)>> {
        Ok(self
            .tables
            .borrow()
            .events
            .iter()
            .filter(|event| event.0 == run)
            .map(|(_, revision, kind, state)| (*revision, kind.clone(), state.clone()))
            .collect())
    }

    fn transfers(&self, _: &str) -> Result<Vec<crate::transfer::TransferRecord>> {
        Ok(Vec::new())
    }

    fn store_id(&self) -> Result<Option<String>> {
        Ok(Some("memory".into()))
    }

    fn artifact(&self, digest: &str) -> Result<Option<ArtifactRecord>> {
        Ok(self.tables.borrow().artifacts.get(digest).cloned())
    }

    fn artifact_references(&self, digest: &str) -> Result<Vec<ArtifactReference>> {
        Ok(self
            .tables
            .borrow()
            .references
            .iter()
            .filter(|reference| reference.digest == digest)
            .cloned()
            .collect())
    }

    fn previews(&self, run: &str) -> Result<Vec<ArtifactReference>> {
        Ok(self
            .tables
            .borrow()
            .references
            .iter()
            .filter(|reference| reference.run_id == run && reference.preview_id.is_some())
            .cloned()
            .collect())
    }

    fn archive(&self, run: &str) -> Result<Option<ArchiveRecord>> {
        Ok(self.tables.borrow().archives.get(run).cloned())
    }

    fn cleanups(&self, run: &str) -> Result<Vec<CleanupRecord>> {
        Ok(self
            .tables
            .borrow()
            .cleanups
            .iter()
            .filter(|cleanup| cleanup.run_id == run)
            .cloned()
            .collect())
    }

    fn obligations(&self, run: &str) -> Result<Vec<crate::artifacts::CleanupObligation>> {
        Ok(self
            .tables
            .borrow()
            .obligations
            .iter()
            .filter(|obligation| obligation.run_id == run)
            .cloned()
            .collect())
    }

    fn artifacts(&self) -> Result<Vec<ArtifactRecord>> {
        Ok(self.tables.borrow().artifacts.values().cloned().collect())
    }

    fn expiration(&self, digest: &str) -> Result<Option<crate::artifacts::Expiration>> {
        Ok(self.tables.borrow().expirations.get(digest).cloned())
    }

    fn retired(&self, id: &str) -> Result<Option<crate::artifacts::RetiredRequest>> {
        Ok(self.tables.borrow().retired.get(id).cloned())
    }

    fn compactions(&self, run: &str) -> Result<u32> {
        let tables = self.tables.borrow();
        Ok(tables
            .compactions
            .iter()
            .filter(|(id, _)| id == run)
            .count() as u32)
    }

    fn session_events(
        &self,
        session: Option<&str>,
        run: Option<&str>,
        repo: Option<&str>,
    ) -> Result<Vec<super::ports::SessionRecord>> {
        let tables = self.tables.borrow();
        Ok(tables
            .session_events
            .iter()
            .filter(|record| {
                Some(record.session.as_str()) == session
                    || (session.is_none() && record.run_id.as_deref() == run && run.is_some())
                    || (record.session.is_empty()
                        && (record.run_id.as_deref() == run && run.is_some()
                            || record.run_id.is_none()
                                && record.event.repo.as_deref() == repo
                                && repo.is_some()))
            })
            .cloned()
            .collect())
    }

    fn chat_approvals(&self) -> Result<Vec<super::chat_approval::ChatApproval>> {
        Ok(self.tables.borrow().chat_approvals.clone())
    }

    fn run_events(&self, run: &str) -> Result<Vec<super::ports::SessionRecord>> {
        use crate::detect::Observation;
        let tables = self.tables.borrow();
        let sessions: Vec<&str> = tables
            .session_events
            .iter()
            .filter(|record| record.run_id.as_deref() == Some(run))
            .map(|record| record.session.as_str())
            .collect();
        Ok(tables
            .session_events
            .iter()
            .filter(|record| {
                record.run_id.as_deref() == Some(run)
                    || (matches!(record.event.observation, Observation::Model { .. })
                        && sessions.contains(&record.session.as_str()))
            })
            .cloned()
            .collect())
    }

    fn repo_reads(&self, repo: &str) -> Result<Vec<super::ports::SessionRecord>> {
        use crate::detect::Observation;
        let tables = self.tables.borrow();
        Ok(tables
            .session_events
            .iter()
            .filter(|record| {
                record.event.repo.as_deref() == Some(repo)
                    && matches!(
                        record.event.observation,
                        Observation::Read { .. } | Observation::ReadsReported
                    )
            })
            .cloned()
            .collect())
    }

    fn last_compaction_ms(&self, run: &str) -> Result<Option<u64>> {
        let tables = self.tables.borrow();
        Ok(tables
            .compactions
            .iter()
            .filter(|(id, _)| id == run)
            .map(|(_, at)| *at)
            .max())
    }
}

impl Transaction for Session {
    fn save_run(&self, id: &str, revision: i64, event: &str, state: &str) -> Result<()> {
        let mut tables = self.tables.borrow_mut();
        if tables.archives.contains_key(id) {
            return Err(format!("run {id} was archived; it is read-only").into());
        }
        tables.runs.insert(id.into(), state.into());
        tables
            .events
            .push((id.into(), revision, event.into(), state.into()));
        Ok(())
    }

    fn save_request(&self, id: &str, payload: &str, result: &str) -> Result<()> {
        let mut tables = self.tables.borrow_mut();
        if tables.requests.contains_key(id) {
            return Err("duplicate request".into());
        }
        tables
            .requests
            .insert(id.into(), (payload.into(), result.into()));
        Ok(())
    }

    fn save_artifact(&self, record: &ArtifactRecord, reference: &ArtifactReference) -> Result<()> {
        let mut tables = self.tables.borrow_mut();
        tables
            .artifacts
            .entry(record.digest.clone())
            .or_insert_with(|| record.clone());
        tables.expirations.remove(&record.digest);
        tables.references.push(reference.clone());
        Ok(())
    }

    fn save_obligation(&self, obligation: &crate::artifacts::CleanupObligation) -> Result<()> {
        let mut tables = self.tables.borrow_mut();
        if tables.archives.contains_key(&obligation.run_id) {
            return Err(format!("run {} was archived; it is read-only", obligation.run_id).into());
        }
        match tables.obligations.iter_mut().find(|held| {
            held.run_id == obligation.run_id && held.attempt_id == obligation.attempt_id
        }) {
            Some(held) => {
                held.resource = obligation.resource.clone();
                held.snapshot = obligation.snapshot.clone();
            }
            None => tables.obligations.push(obligation.clone()),
        }
        Ok(())
    }

    fn save_expiration(&self, expiration: &crate::artifacts::Expiration) -> Result<()> {
        self.tables
            .borrow_mut()
            .expirations
            .entry(expiration.digest.clone())
            .or_insert_with(|| expiration.clone());
        Ok(())
    }

    fn save_session_event(&self, record: &super::ports::SessionRecord) -> Result<bool> {
        let mut tables = self.tables.borrow_mut();
        if tables
            .session_events
            .iter()
            .any(|held| held.session == record.session && held.key == record.key)
        {
            return Ok(false);
        }
        tables.session_events.push(record.clone());
        Ok(true)
    }

    fn replace_session_event(&self, record: &super::ports::SessionRecord) -> Result<()> {
        let mut tables = self.tables.borrow_mut();
        tables
            .session_events
            .retain(|held| !(held.session == record.session && held.key == record.key));
        tables.session_events.push(record.clone());
        Ok(())
    }

    fn prune_session_events(&self, before_ms: u64) -> Result<()> {
        self.tables
            .borrow_mut()
            .session_events
            .retain(|record| record.run_id.is_some() || record.event.at_ms >= before_ms);
        Ok(())
    }

    fn save_chat_approval(&self, approval: &super::chat_approval::ChatApproval) -> Result<()> {
        let mut tables = self.tables.borrow_mut();
        match tables
            .chat_approvals
            .iter_mut()
            .find(|held| held.id == approval.id)
        {
            Some(held) => *held = approval.clone(),
            None => tables.chat_approvals.push(approval.clone()),
        }
        Ok(())
    }

    fn prune_chat_approvals(&self, before_ms: u64) -> Result<()> {
        use super::chat_approval::ChatState;
        self.tables.borrow_mut().chat_approvals.retain(|held| {
            held.requested_ms >= before_ms
                || matches!(
                    held.state,
                    ChatState::Pending | ChatState::Approved | ChatState::Refused
                )
        });
        Ok(())
    }

    fn save_compaction(&self, run: &str, recorded_ms: u64) -> Result<()> {
        self.tables
            .borrow_mut()
            .compactions
            .push((run.to_owned(), recorded_ms));
        Ok(())
    }

    fn retire_request(&self, retired: &crate::artifacts::RetiredRequest) -> Result<()> {
        let mut tables = self.tables.borrow_mut();
        tables.requests.remove(&retired.request_id);
        tables
            .retired
            .entry(retired.request_id.clone())
            .or_insert_with(|| retired.clone());
        Ok(())
    }

    fn save_cleanup(&self, record: &CleanupRecord) -> Result<()> {
        self.tables.borrow_mut().cleanups.push(record.clone());
        Ok(())
    }

    fn save_archive(&self, record: &ArchiveRecord) -> Result<()> {
        self.tables
            .borrow_mut()
            .archives
            .insert(record.run_id.clone(), record.clone());
        Ok(())
    }

    fn commit(self: Box<Self>) -> Result<()> {
        let store = self.store.ok_or("read sessions cannot commit")?;
        *store.0.borrow_mut() = self.tables.into_inner();
        Ok(())
    }
}

struct Sequence(Cell<u32>);

impl Ids for Sequence {
    fn new_id(&self) -> String {
        self.0.set(self.0.get() + 1);
        format!("id-{}", self.0.get())
    }
}

struct Tree {
    materialized: RefCell<Vec<(String, PathBuf)>>,
    policy: String,
}

impl SnapshotReader for Tree {
    fn text_sources(&self, tree: &str, paths: &[&str]) -> Result<Vec<(String, Option<String>)>> {
        crate::repository::text_sources(self, tree, paths)
    }
}

impl RepositoryView for Tree {
    fn root(&self) -> &Path {
        Path::new(ROOT)
    }
    fn project_key(&self) -> Option<String> {
        Some("p-test".into())
    }
    fn tree(&self, _: &str) -> Result<String> {
        Ok("tree".into())
    }
    fn entries(&self, _: &str) -> Result<Vec<TreeEntry>> {
        Ok([
            (POLICY, EntryKind::File),
            ("CONTRIBUTING.md", EntryKind::File),
            ("Makefile", EntryKind::File),
        ]
        .map(|(path, kind)| TreeEntry {
            path: path.into(),
            kind,
            object: path.into(),
        })
        .into())
    }
    fn blob(&self, object: &str, _: usize) -> Result<Vec<u8>> {
        Ok(match object {
            POLICY => self.policy.as_str(),
            _ => "test:\n\ttrue\n",
        }
        .into())
    }
    fn check_ref_name(&self, _: &str) -> Result<()> {
        Ok(())
    }
    fn changes(&self, _: &str, _: &str) -> Result<Vec<Change>> {
        Ok(Vec::new())
    }
    fn materialize(&self, tree: &str, target: &Path) -> Result<()> {
        self.materialized
            .borrow_mut()
            .push((tree.into(), target.into()));
        Ok(())
    }
}

#[derive(Clone)]
struct Repositories(Rc<Tree>);

impl RepositoryProvider for Repositories {
    fn open(&self, path: &Path) -> Result<Box<dyn RepositoryView>> {
        assert_eq!(path, Path::new(ROOT));
        Ok(Box::new(SharedTree(self.0.clone())))
    }
}

struct SharedTree(Rc<Tree>);

impl SnapshotReader for SharedTree {
    fn text_sources(&self, tree: &str, paths: &[&str]) -> Result<Vec<(String, Option<String>)>> {
        self.0.text_sources(tree, paths)
    }
}

impl RepositoryView for SharedTree {
    fn root(&self) -> &Path {
        self.0.root()
    }
    fn project_key(&self) -> Option<String> {
        self.0.project_key()
    }
    fn tree(&self, reference: &str) -> Result<String> {
        self.0.tree(reference)
    }
    fn entries(&self, tree: &str) -> Result<Vec<TreeEntry>> {
        self.0.entries(tree)
    }
    fn blob(&self, object: &str, limit: usize) -> Result<Vec<u8>> {
        self.0.blob(object, limit)
    }
    fn check_ref_name(&self, reference: &str) -> Result<()> {
        self.0.check_ref_name(reference)
    }
    fn changes(&self, base: &str, candidate: &str) -> Result<Vec<Change>> {
        self.0.changes(base, candidate)
    }
    fn materialize(&self, tree: &str, target: &Path) -> Result<()> {
        self.0.materialize(tree, target)
    }
}

struct Confirm;

impl Operator for Confirm {
    fn require_available(&self) -> Result<()> {
        Ok(())
    }
    fn confirm(&self, _: &str, _: &str) -> Result<bool> {
        Ok(true)
    }
}

#[derive(Default)]
struct Backend {
    exceeds_deadline: bool,
    /// Creation fails, as when preparing the container breaks.
    refuses_create: bool,
    /// Removal fails, so recovery leaves the cleanup to archive.
    keeps: bool,
    /// Observation reports the execution as still running.
    running: Cell<bool>,
    /// Observation reports a container that never ran its command, with the runtime's reason.
    never_started: RefCell<Option<String>>,
    /// Observation reports a container created and not started.
    created: Cell<bool>,
    /// The container the runtime holds for an attempt that recorded none, and whether it started.
    held: RefCell<Option<(String, bool)>>,
    calls: RefCell<Vec<String>>,
    /// The exit code and stdout an exited execution reports.
    exit: RefCell<Option<(i32, String)>>,
    /// Runs the command as a host process instead of a container.
    process: bool,
    /// The controls a host process reports having enforced.
    enforcement: Option<crate::isolation::Enforcement>,
    /// Takes the tree as a tar archive instead of a directory.
    takes_tar: bool,
}

impl ExecutionBackend for Backend {
    fn identity(&self) -> String {
        "memory".into()
    }
    fn isolation(&self) -> crate::isolation::Isolation {
        if self.process {
            crate::isolation::Isolation::Process
        } else {
            crate::isolation::Isolation::Container
        }
    }
    fn search_path(&self) -> Option<String> {
        self.process.then(|| "/usr/bin:/bin".into())
    }
    fn create(
        &self,
        attempt: &str,
        snapshot: &Path,
        input: Option<&Path>,
        argv: &[String],
        limits: &crate::isolation::Limits,
    ) -> Result<String> {
        if self.refuses_create {
            return Err("create refused".into());
        }
        let input = input.map(|input| format!(" <{}", input.display()));
        let limits = (*limits != crate::isolation::Limits::DEFAULT)
            .then(|| format!(" [{}]", limits.describe()));
        self.calls.borrow_mut().push(format!(
            "create {attempt} {} {}{}{}",
            snapshot.display(),
            argv.join(" "),
            input.unwrap_or_default(),
            limits.unwrap_or_default()
        ));
        Ok("execution-1".into())
    }
    fn takes_tar(&self) -> bool {
        self.takes_tar
    }
    fn create_from_tar(
        &self,
        attempt: &str,
        tree: &[u8],
        _: Option<&Path>,
        argv: &[String],
        _: &crate::isolation::Limits,
    ) -> Result<String> {
        let names: Vec<_> = tree
            .chunks(512)
            .filter(|block| block.first().is_some_and(|byte| *byte != 0))
            .filter_map(|block| {
                let name = block[..100].split(|byte| *byte == 0).next()?;
                (block[156] == b'0').then(|| String::from_utf8_lossy(name).into_owned())
            })
            .collect();
        self.calls.borrow_mut().push(format!(
            "create_from_tar {attempt} [{}] {}",
            names.join(" "),
            argv.join(" ")
        ));
        Ok("execution-1".into())
    }
    fn start(&self, id: &str) -> Result<()> {
        self.calls.borrow_mut().push(format!("start {id}"));
        Ok(())
    }
    fn wait_for_deadline(&self, _: &str) -> Result<bool> {
        Ok(self.exceeds_deadline)
    }
    fn stop_after_timeout(&self, id: &str) -> Result<()> {
        self.calls.borrow_mut().push(format!("stop {id}"));
        Ok(())
    }
    fn observe(&self, id: &str, attempt: &str) -> Result<Observation> {
        self.calls
            .borrow_mut()
            .push(format!("observe {id} {attempt}"));
        if self.running.get() {
            return Ok(Observation::Pending("running".into()));
        }
        if let Some(reason) = self.never_started.borrow().clone() {
            return Ok(Observation::NeverStarted(reason));
        }
        if self.created.get() {
            return Ok(Observation::Unstarted("Docker status: created".into()));
        }
        if let Some((exit_code, stdout)) = self.exit.borrow().clone() {
            let output = |bytes: Vec<u8>| Output {
                bytes,
                truncated: false,
            };
            let logs = Some((output(stdout.into_bytes()), output(Vec::new())));
            return Ok(Observation::Exited {
                source: "memory",
                exit_code,
                logs,
                enforcement: self.enforcement.clone(),
            });
        }
        Ok(Observation::Exited {
            source: "memory",
            exit_code: if self.exceeds_deadline { 137 } else { 0 },
            logs: None,
            enforcement: self.enforcement.clone(),
        })
    }
    fn remove(&self, id: &str) -> Result<()> {
        self.calls.borrow_mut().push(format!("remove {id}"));
        if self.keeps {
            return Err("remove refused".into());
        }
        Ok(())
    }
    fn held_for(&self, attempt: &str) -> Result<Option<super::ports::Held>> {
        self.calls.borrow_mut().push(format!("held_for {attempt}"));
        Ok(self
            .held
            .borrow()
            .clone()
            .map(|(execution_id, started)| super::ports::Held {
                execution_id,
                started,
            }))
    }
    fn release(&self, attempt: &str) -> Result<()> {
        self.calls.borrow_mut().push(format!("release {attempt}"));
        Ok(())
    }
}

#[derive(Default)]
struct Stager {
    discarded: RefCell<Vec<PathBuf>>,
}

struct Staged;

impl Snapshot for Staged {
    fn path(&self) -> &Path {
        Path::new("/snapshot")
    }
    fn stage_input(&mut self, _: &[u8]) -> Result<PathBuf> {
        Ok("/snapshot.input".into())
    }
    fn retain(self: Box<Self>) {}
}

impl SnapshotStager for Stager {
    fn allocate(&self) -> Result<Box<dyn Snapshot>> {
        Ok(Box::new(Staged))
    }
    fn discard(&self, snapshot: &Path) {
        self.discarded.borrow_mut().push(snapshot.into());
    }
}

#[derive(Default)]
struct Handoffs(RefCell<Vec<(String, String, String)>>);

impl Supervisor for Handoffs {
    fn spawn(
        &self,
        run: &str,
        attempt: &str,
        handoff: &str,
    ) -> std::result::Result<(), LaunchError> {
        self.0
            .borrow_mut()
            .push((run.into(), attempt.into(), handoff.into()));
        Ok(())
    }
}

struct World {
    store: MemoryStore,
    repositories: Repositories,
    ids: Sequence,
    backend: Backend,
    stager: Stager,
    supervisor: Handoffs,
    clock: FakeClock,
    inputs: Payloads,
}

/// A clock the test sets and moves, in either direction.
#[derive(Default)]
struct FakeClock(Cell<u64>);

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}

impl World {
    fn new(backend: Backend) -> Self {
        Self::with_policy(backend, POLICY_TEXT)
    }

    fn with_policy(backend: Backend, policy: &str) -> Self {
        Self {
            store: MemoryStore::default(),
            repositories: Repositories(Rc::new(Tree {
                materialized: RefCell::default(),
                policy: policy.into(),
            })),
            ids: Sequence(Cell::new(0)),
            backend,
            stager: Stager::default(),
            supervisor: Handoffs::default(),
            clock: FakeClock(Cell::new(1_000)),
            inputs: Payloads::default(),
        }
    }

    fn set_clock(&self, reading: u64) {
        self.clock.0.set(reading);
    }

    fn context(&self) -> RunContext<'_> {
        RunContext {
            store: &self.store,
            repositories: &self.repositories,
            ids: &self.ids,
            clock: &self.clock,
            if_revision: None,
            edge: None,
        }
    }

    fn executor(&self) -> Executor<'_> {
        Executor {
            backend: &self.backend,
            stager: &self.stager,
            supervisor: &self.supervisor,
            inputs: &self.inputs,
        }
    }

    fn send(&self, request: Request, executor: Option<Executor<'_>>) -> Response {
        let bytes = serde_json::to_vec(&request).unwrap();
        respond(self.context(), &bytes, executor).unwrap()
    }

    fn open(&self, budgets: Vec<Budget>, deadlines: Vec<Deadline>) -> Response {
        self.open_as("open", budgets, deadlines)
    }

    fn open_as(
        &self,
        request_id: &str,
        budgets: Vec<Budget>,
        deadlines: Vec<Deadline>,
    ) -> Response {
        self.send(
            Request::Submit {
                schema_version: 1,
                run_id: None,
                request_id: request_id.into(),
                expected_revision: None,
                input: Input::Open {
                    repository: ROOT.into(),
                    baseline: "main".into(),
                    policy_ref: "main".into(),
                    scope: Vec::new(),
                    instruction_files: Vec::new(),
                    budgets,
                    deadlines,
                    existing_work: None,
                    work_kind: None,
                    description: None,
                    playbooks: Vec::new(),
                },
            },
            None,
        )
    }

    /// Open a run with these limits. Returns the run id.
    fn opened(&self, budgets: Vec<Budget>, deadlines: Vec<Deadline>) -> String {
        self.opened_as("open", budgets, deadlines)
    }

    fn opened_as(
        &self,
        request_id: &str,
        budgets: Vec<Budget>,
        deadlines: Vec<Deadline>,
    ) -> String {
        let opened = self.open_as(request_id, budgets, deadlines);
        let Disposition::Accepted { run_id, .. } = opened.disposition else {
            panic!("{}", shown(&opened));
        };
        run_id
    }

    fn reserve(&self, run: &str, request_id: &str, verifier: &str) -> Response {
        self.send(
            Request::Submit {
                schema_version: 1,
                run_id: Some(run.into()),
                request_id: request_id.into(),
                expected_revision: Some(self.revision(run)),
                input: Input::Reserve {
                    verifier: verifier.into(),
                    subject: "main".into(),
                    input: None,
                    probe: false,
                    selection: Vec::new(),
                },
            },
            None,
        )
    }

    fn revision(&self, run: &str) -> String {
        self.state(run).revision.to_string()
    }

    /// Open a run, reserve the declared verifier, and approve it. Returns (run, attempt).
    fn approved_attempt(&self) -> (String, String) {
        self.approved_attempt_with(Vec::new(), Vec::new())
    }

    fn approved_attempt_with(
        &self,
        budgets: Vec<Budget>,
        deadlines: Vec<Deadline>,
    ) -> (String, String) {
        self.approved_attempt_as("open", "reserve", budgets, deadlines)
    }

    /// A run with an approved attempt, opened and reserved under these request ids.
    fn approved_attempt_as(
        &self,
        open: &str,
        reserve: &str,
        budgets: Vec<Budget>,
        deadlines: Vec<Deadline>,
    ) -> (String, String) {
        let run = self.opened_as(open, budgets, deadlines);
        let reserved = self.reserve(&run, reserve, "unit");
        let Disposition::Reserved(AttemptDecision { attempt_id, .. }) = reserved.disposition else {
            panic!("{}", shown(&reserved));
        };
        let approved = approve(
            &self.store,
            &self.clock,
            &Confirm,
            ApprovalTarget {
                run_id: &run,
                attempt_id: &attempt_id,
                standing: None,
            },
            &self.backend,
            None,
        )
        .unwrap();
        assert!(
            matches!(approved.disposition, Disposition::Approved(_)),
            "{}",
            shown(&approved)
        );
        (run, attempt_id)
    }

    fn launch(&self, run: &str, attempt: &str, executor: Option<Executor<'_>>) -> Response {
        self.send(
            Request::Launch {
                schema_version: 1,
                run_id: run.into(),
                request_id: "launch".into(),
                attempt_id: attempt.into(),
            },
            executor,
        )
    }

    fn state(&self, run: &str) -> Run {
        serde_json::from_str(&self.store.0.borrow().runs[run]).unwrap()
    }

    /// The receipt recorded on the run's first attempt.
    fn receipt(&self, run: &str) -> Receipt {
        self.state(run).attempts[0].receipt.clone().unwrap()
    }
}

/// A run with one finished passing attempt of `unit`, and a criterion on it.
pub(super) fn finished_run() -> Run {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    let launched = world.launch(&run, &attempt, Some(world.executor()));
    let Disposition::LaunchClaimed(_) = launched.disposition else {
        panic!("{}", shown(&launched));
    };
    let (_, _, handoff) = world.supervisor.0.borrow()[0].clone();
    supervise(
        world.context(),
        &run,
        &attempt,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();
    let mut state = world.state(&run);
    state.criteria = serde_json::from_value(serde_json::json!([
        {"id": "C", "statement": "it passes", "proof": {"kind": "check", "verifier": "unit"}}
    ]))
    .unwrap();
    state
}

fn shown(response: &Response) -> String {
    serde_json::to_string(response).unwrap()
}

#[test]
fn a_runtime_that_takes_an_archive_gets_the_tree_without_it_touching_the_host() {
    let world = World::new(Backend {
        takes_tar: true,
        ..Backend::default()
    });
    let (run, attempt) = world.approved_attempt();

    let launched = world.launch(&run, &attempt, Some(world.executor()));
    assert!(
        matches!(launched.disposition, Disposition::LaunchClaimed(_)),
        "{}",
        shown(&launched)
    );
    assert!(
        world.repositories.0.materialized.borrow().is_empty(),
        "no snapshot directory holds the tree"
    );
    let calls = world.backend.calls.borrow();
    let created = calls
        .iter()
        .find(|call| call.starts_with("create_from_tar"))
        .unwrap_or_else(|| panic!("{calls:?}"));
    assert!(
        created.contains("[.haydn.toml CONTRIBUTING.md Makefile]"),
        "{created}"
    );
    assert!(calls.iter().all(|call| !call.starts_with("create ")));
}

#[test]
fn an_approved_attempt_runs_through_the_ports_to_a_receipt() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();

    let launched = world.launch(&run, &attempt, Some(world.executor()));
    assert!(
        matches!(launched.disposition, Disposition::LaunchClaimed(_)),
        "{}",
        shown(&launched)
    );
    assert_eq!(
        *world.repositories.0.materialized.borrow(),
        [("tree".to_owned(), PathBuf::from("/snapshot"))],
        "the core materializes the subject tree into the staged snapshot"
    );
    let (spawned_run, spawned_attempt, handoff) = world.supervisor.0.borrow()[0].clone();
    assert_eq!(
        (spawned_run.as_str(), spawned_attempt.as_str()),
        (run.as_str(), attempt.as_str())
    );
    let execution = world.state(&run).attempts[0].execution.clone().unwrap();
    assert_eq!(execution.execution_id, "execution-1");

    supervise(
        world.context(),
        &run,
        &attempt,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();

    let finished = world.state(&run).attempts.remove(0);
    assert!(finished.disposition == AttemptState::Finished);
    assert_eq!(finished.execution.unwrap().supervisor_pid, Some(42));
    let receipt = finished.receipt.unwrap();
    assert_eq!(receipt.outcome, Outcome::CommandSucceeded);
    let exit = receipt.exit().unwrap();
    assert_eq!(exit.provider_execution_id, "execution-1");
    assert_eq!(exit.runner.as_deref(), Some("memory"));
    assert_eq!(exit.source, "memory");
    assert_eq!(
        *world.backend.calls.borrow(),
        [
            format!("create {attempt} /snapshot make test"),
            "start execution-1".to_owned(),
            format!("observe execution-1 {attempt}"),
            "remove execution-1".to_owned(),
        ]
    );
    assert_eq!(
        *world.stager.discarded.borrow(),
        [PathBuf::from("/snapshot")]
    );
    assert!(
        world
            .store
            .0
            .borrow()
            .events
            .iter()
            .any(|event| event.2 == "execution_created")
    );

    let replayed = world.send(
        Request::Reconcile {
            schema_version: 1,
            run_id: run,
            request_id: "reconcile".into(),
            attempt_id: attempt,
        },
        None,
    );
    let Disposition::Observed {
        receipt: Some(observed),
        ..
    } = replayed.disposition
    else {
        panic!("{}", shown(&replayed));
    };
    assert_eq!(observed, receipt);
}

#[test]
fn a_supervision_handoff_is_single_use() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    let handoff = world.supervisor.0.borrow()[0].2.clone();

    assert!(
        supervise(
            world.context(),
            &run,
            &attempt,
            "forged",
            7,
            world.executor()
        )
        .is_err()
    );
    supervise(
        world.context(),
        &run,
        &attempt,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();
    assert!(
        supervise(
            world.context(),
            &run,
            &attempt,
            &handoff,
            43,
            world.executor()
        )
        .is_err()
    );
}

#[test]
fn a_backend_deadline_is_recorded_and_stops_the_execution() {
    let world = World::new(Backend {
        exceeds_deadline: true,
        ..Backend::default()
    });
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    let handoff = world.supervisor.0.borrow()[0].2.clone();
    supervise(
        world.context(),
        &run,
        &attempt,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();

    assert_eq!(world.receipt(&run).outcome, Outcome::DeadlineExceeded);
    assert!(
        world
            .backend
            .calls
            .borrow()
            .contains(&"stop execution-1".to_owned())
    );
}

#[test]
fn a_host_process_approval_shows_the_path_the_command_sees() {
    struct Shown(RefCell<String>);
    impl Operator for Shown {
        fn require_available(&self) -> Result<()> {
            Ok(())
        }
        fn confirm(&self, presentation: &str, _: &str) -> Result<bool> {
            self.0.replace(presentation.to_owned());
            Ok(true)
        }
    }
    let world = World::new(Backend {
        process: true,
        ..Backend::default()
    });
    let run = world.opened(Vec::new(), Vec::new());
    let reserved = world.reserve(&run, "reserve", "unit");
    let Disposition::Reserved(AttemptDecision { attempt_id, .. }) = reserved.disposition else {
        panic!("{}", shown(&reserved));
    };
    let operator = Shown(RefCell::default());
    approve(
        &world.store,
        &world.clock,
        &operator,
        ApprovalTarget {
            run_id: &run,
            attempt_id: &attempt_id,
            standing: None,
        },
        &world.backend,
        None,
    )
    .unwrap();
    let presentation = operator.0.into_inner();
    assert!(
        presentation.starts_with("Approve one host process execution?\n"),
        "{presentation}"
    );
    assert!(
        presentation.contains("\nPATH: /usr/bin:/bin; a program installed elsewhere"),
        "{presentation}"
    );
    assert!(
        presentation.contains(
            "\nLimits: 256 MiB of memory, 64 processes, the deadline in CPU time and no network, each applied only where the platform can; the receipt records which were enforced"
        ),
        "{presentation}"
    );
}

#[test]
fn declared_resources_are_approved_applied_and_recorded() {
    struct Shown(RefCell<String>);
    impl Operator for Shown {
        fn require_available(&self) -> Result<()> {
            Ok(())
        }
        fn confirm(&self, presentation: &str, _: &str) -> Result<bool> {
            self.0.replace(presentation.to_owned());
            Ok(true)
        }
    }
    let policy = format!(
        "{POLICY_TEXT}\n[verifications.resources]\nmemory_mib = 1024\nprocesses = 256\nwork_mib = 512\n"
    );
    let world = World::with_policy(Backend::default(), &policy);
    let run = world.opened(Vec::new(), Vec::new());
    let reserved = world.reserve(&run, "reserve", "unit");
    let Disposition::Reserved(AttemptDecision { attempt_id, .. }) = reserved.disposition else {
        panic!("{}", shown(&reserved));
    };
    let operator = Shown(RefCell::default());
    approve(
        &world.store,
        &world.clock,
        &operator,
        ApprovalTarget {
            run_id: &run,
            attempt_id: &attempt_id,
            standing: None,
        },
        &world.backend,
        None,
    )
    .unwrap();
    let limits = "1024 MiB of memory, 256 processes, a 64 MiB /tmp, a 512 MiB executable /work";
    let presentation = operator.0.into_inner();
    assert!(
        presentation.contains(&format!("\nLimits: {limits}")),
        "{presentation}"
    );
    world.launch(&run, &attempt_id, Some(world.executor()));
    let (_, _, handoff) = world.supervisor.0.borrow()[0].clone();
    supervise(
        world.context(),
        &run,
        &attempt_id,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();
    assert_eq!(
        world.backend.calls.borrow()[0],
        format!("create {attempt_id} /snapshot make test [{limits}]")
    );
    let recorded = world.receipt(&run).exit().unwrap().limits.unwrap();
    assert_eq!(recorded.work_mib, Some(512));
    assert_eq!(recorded.tmp_mib, 64);
}

#[test]
fn a_host_process_receipt_records_which_controls_were_enforced() {
    use crate::isolation::{Control, ControlKind, Enforcement};
    let enforcement = Enforcement {
        controls: vec![
            Control {
                control: ControlKind::OpenFiles,
                enforced: true,
                limit: Some(1024),
                detail: "RLIMIT_NOFILE per process".into(),
            },
            Control {
                control: ControlKind::Network,
                enforced: false,
                limit: None,
                detail: "not enforced: neither tool is installed".into(),
            },
        ],
    };
    let world = World::new(Backend {
        process: true,
        enforcement: Some(enforcement.clone()),
        ..Backend::default()
    });
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    let (_, _, handoff) = world.supervisor.0.borrow()[0].clone();
    supervise(
        world.context(),
        &run,
        &attempt,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();
    let receipt = world.receipt(&run);
    assert_eq!(receipt.exit().unwrap().enforcement, Some(enforcement));
    let text = serde_json::to_string(&receipt).unwrap();
    assert!(
        text.contains(r#""control":"network","enforced":false,"detail":"not enforced: "#),
        "{text}"
    );
}

#[test]
fn a_container_receipt_carries_no_enforcement() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    let (_, _, handoff) = world.supervisor.0.borrow()[0].clone();
    supervise(
        world.context(),
        &run,
        &attempt,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();
    assert_eq!(world.receipt(&run).exit().unwrap().enforcement, None);
    let receipt = serde_json::to_string(&world.receipt(&run)).unwrap();
    assert!(!receipt.contains("enforcement"), "{receipt}");
}

#[test]
fn default_limits_leave_the_receipt_unchanged() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    let (_, _, handoff) = world.supervisor.0.borrow()[0].clone();
    supervise(
        world.context(),
        &run,
        &attempt,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();
    let receipt = serde_json::to_string(&world.receipt(&run)).unwrap();
    assert!(!receipt.contains("limits"), "{receipt}");
}

#[test]
fn a_declined_approval_says_declined_and_names_the_container() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let reserved = world.reserve(&run, "reserve", "unit");
    let Disposition::Reserved(AttemptDecision { attempt_id, .. }) = reserved.disposition else {
        panic!("{}", shown(&reserved));
    };
    struct Refuse(RefCell<String>);
    impl Operator for Refuse {
        fn require_available(&self) -> Result<()> {
            Ok(())
        }
        fn confirm(&self, presentation: &str, _: &str) -> Result<bool> {
            self.0.replace(presentation.to_owned());
            Ok(false)
        }
    }
    let operator = Refuse(RefCell::default());
    let declined = approve(
        &world.store,
        &world.clock,
        &operator,
        ApprovalTarget {
            run_id: &run,
            attempt_id: &attempt_id,
            standing: None,
        },
        &world.backend,
        None,
    )
    .unwrap();
    assert!(matches!(declined.disposition, Disposition::Declined(_)));
    assert_eq!(
        serde_json::to_value(&declined).unwrap()["disposition"],
        "declined"
    );
    assert!(
        operator
            .0
            .into_inner()
            .starts_with("Approve one container execution?\n")
    );
}

#[test]
fn a_launch_without_the_approved_backend_stays_pending() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    let other = Backend::default();
    struct Renamed<'a>(&'a Backend);
    impl ExecutionBackend for Renamed<'_> {
        fn identity(&self) -> String {
            "another".into()
        }
        fn isolation(&self) -> crate::isolation::Isolation {
            self.0.isolation()
        }
        fn create(
            &self,
            a: &str,
            s: &Path,
            i: Option<&Path>,
            v: &[String],
            l: &crate::isolation::Limits,
        ) -> Result<String> {
            self.0.create(a, s, i, v, l)
        }
        fn start(&self, id: &str) -> Result<()> {
            self.0.start(id)
        }
        fn wait_for_deadline(&self, id: &str) -> Result<bool> {
            self.0.wait_for_deadline(id)
        }
        fn stop_after_timeout(&self, id: &str) -> Result<()> {
            self.0.stop_after_timeout(id)
        }
        fn observe(&self, id: &str, a: &str) -> Result<Observation> {
            self.0.observe(id, a)
        }
        fn remove(&self, id: &str) -> Result<()> {
            self.0.remove(id)
        }
    }
    let renamed = Renamed(&other);
    let executor = Executor {
        backend: &renamed,
        ..world.executor()
    };

    let launched = world.launch(&run, &attempt, Some(executor));
    assert!(
        matches!(launched.disposition, Disposition::Pending(_)),
        "{}",
        shown(&launched)
    );
    assert!(other.calls.borrow().is_empty());
    assert!(world.supervisor.0.borrow().is_empty());
    assert!(world.state(&run).attempts[0].disposition == AttemptState::Approved);
}

#[test]
fn records_written_as_container_id_still_load() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    let legacy = world.store.0.borrow().runs[&run].replace("\"execution_id\"", "\"container_id\"");
    assert!(legacy.contains("\"container_id\""));
    world.store.0.borrow_mut().runs.insert(run.clone(), legacy);
    let handoff = world.supervisor.0.borrow()[0].2.clone();

    supervise(
        world.context(),
        &run,
        &attempt,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();
    assert_eq!(
        world.receipt(&run).exit().unwrap().provider_execution_id,
        "execution-1"
    );
}

fn attempts(id: &str, limit: u64, verifier: Option<&str>) -> Budget {
    Budget {
        id: id.into(),
        unit: Unit::Attempts,
        limit,
        kind: Kind::Ceiling,
        verifier: verifier.map(Into::into),
    }
}

fn deadline(id: &str, governs: Governs, limit: Limit) -> Deadline {
    Deadline {
        id: id.into(),
        governs,
        limit,
    }
}

fn report(world: &World, run: &str) -> BudgetReport {
    budget_report(world.context(), run).unwrap()
}

/// The (settled, outstanding, released, available) usage of one budget, and its charge states.
fn usage(report: &BudgetReport, id: &str) -> ((u64, u64, u64, u64), Vec<ChargeState>) {
    let budget = report
        .budgets
        .iter()
        .find(|budget| budget.declared.budget.id == id)
        .unwrap();
    let Usage::Counted {
        settled,
        outstanding,
        released,
        available,
        ..
    } = budget.usage
    else {
        panic!("budget {id} is not counted");
    };
    (
        (settled, outstanding, released, available),
        budget.charges.iter().map(|charge| charge.state).collect(),
    )
}

/// Launch and supervise the approved attempt to a receipt.
fn finish(world: &World, run: &str, attempt: &str) {
    world.launch(run, attempt, Some(world.executor()));
    let handoff = world.supervisor.0.borrow()[0].2.clone();
    supervise(
        world.context(),
        run,
        attempt,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();
}

#[test]
fn an_exhausted_ceiling_refuses_reservation_without_a_state_change() {
    let world = World::new(Backend::default());
    let run = world.opened(vec![attempts("none", 0, None)], Vec::new());
    let revision = world.revision(&run);

    let refused = world.reserve(&run, "reserve", "unit");
    let Disposition::BudgetExhausted {
        budget_id,
        limit,
        settled,
        outstanding,
        ..
    } = refused.disposition
    else {
        panic!("{}", shown(&refused));
    };
    assert_eq!(
        (budget_id.as_str(), limit, settled, outstanding),
        ("none", 0, 0, 0)
    );
    assert!(world.state(&run).attempts.is_empty());
    assert_eq!(world.revision(&run), revision);
}

#[test]
fn a_replayed_reservation_charges_once() {
    let world = World::new(Backend::default());
    let run = world.opened(vec![attempts("one", 1, None)], Vec::new());
    let request = Request::Submit {
        schema_version: 1,
        run_id: Some(run.clone()),
        request_id: "reserve".into(),
        expected_revision: Some(world.revision(&run)),
        input: Input::Reserve {
            verifier: "unit".into(),
            subject: "main".into(),
            input: None,
            probe: false,
            selection: Vec::new(),
        },
    };
    let bytes = serde_json::to_vec(&request).unwrap();
    let first = respond(world.context(), &bytes, None).unwrap();
    let replayed = respond(world.context(), &bytes, None).unwrap();

    assert!(matches!(first.disposition, Disposition::Reserved(_)));
    assert_eq!(shown(&first), shown(&replayed));
    assert!(usage(&report(&world, &run), "one") == ((0, 1, 0, 0), vec![ChargeState::Reserved]));
}

#[test]
fn a_settled_charge_counts_against_later_reservations() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt_with(vec![attempts("one", 1, None)], Vec::new());
    finish(&world, &run, &attempt);

    assert!(usage(&report(&world, &run), "one") == ((1, 0, 0, 0), vec![ChargeState::Settled]));
    let refused = world.reserve(&run, "again", "unit");
    assert!(
        matches!(
            refused.disposition,
            Disposition::BudgetExhausted {
                settled: 1,
                outstanding: 0,
                ..
            }
        ),
        "{}",
        shown(&refused)
    );
}

#[test]
fn an_assignment_budget_charges_only_its_verifier() {
    let world = World::new(Backend::default());
    let run = world.opened(
        vec![
            attempts("other", 0, Some("other")),
            attempts("run", 2, None),
        ],
        Vec::new(),
    );

    let reserved = world.reserve(&run, "reserve", "unit");
    assert!(
        matches!(reserved.disposition, Disposition::Reserved(_)),
        "{}",
        shown(&reserved)
    );
    let report = report(&world, &run);
    assert!(usage(&report, "other") == ((0, 0, 0, 0), Vec::new()));
    assert!(usage(&report, "run") == ((0, 1, 0, 1), vec![ChargeState::Reserved]));
}

#[test]
fn a_policy_budget_applies_to_every_run_and_cannot_be_redeclared() {
    let policy =
        format!("{POLICY_TEXT}\n[[budgets]]\nid = \"policy\"\nunit = \"attempts\"\nlimit = 0\n");
    let world = World::with_policy(Backend::default(), &policy);
    let run = world.opened(Vec::new(), Vec::new());
    let refused = world.reserve(&run, "reserve", "unit");
    assert!(
        matches!(&refused.disposition, Disposition::BudgetExhausted { budget_id, .. } if budget_id == "policy"),
        "{}",
        shown(&refused)
    );
    assert!(report(&world, &run).budgets[0].declared.source == Source::Policy);

    let world = World::with_policy(Backend::default(), &policy);
    let rejected = world.open(vec![attempts("policy", 5, None)], Vec::new());
    assert!(
        matches!(rejected.disposition, Disposition::Rejected(_)),
        "{}",
        shown(&rejected)
    );
}

#[test]
fn an_expired_launch_window_refuses_reservation_even_if_the_clock_steps_back() {
    let world = World::new(Backend::default());
    let window = Limit::Elapsed { duration_ms: 500 };
    let run = world.opened(
        Vec::new(),
        vec![deadline("window", Governs::NewLaunches, window)],
    );

    world.set_clock(1_500);
    let refused = world.reserve(&run, "reserve", "unit");
    let Disposition::DeadlineExpired {
        deadline_ids,
        observed_at_ms,
        attempt_id: None,
        ..
    } = refused.disposition
    else {
        panic!("{}", shown(&refused));
    };
    assert_eq!(
        (deadline_ids, observed_at_ms),
        (vec!["window".to_owned()], 1_500)
    );

    world.set_clock(1_200);
    let again = world.reserve(&run, "again", "unit");
    assert!(
        matches!(
            again.disposition,
            Disposition::DeadlineExpired {
                observed_at_ms: 1_200,
                ..
            }
        ),
        "{}",
        shown(&again)
    );
    let report = report(&world, &run);
    assert!(report.deadlines[0].subjects[0].state == DeadlineState::Expired);
    let decisions: Vec<_> = report
        .observations
        .iter()
        .map(|observation| observation.decision.clone())
        .collect();
    assert!(
        decisions
            == [
                Decision::Expired {
                    deadline_ids: vec!["window".into()]
                },
                Decision::ClockDiscontinuity {
                    latest_reading_ms: 1_500
                }
            ]
    );
    assert!(world.state(&run).attempts.is_empty());
}

#[test]
fn a_clock_behind_its_last_reading_leaves_reservation_pending() {
    let world = World::new(Backend::default());
    let window = Limit::Calendar {
        expires_at_ms: 5_000,
    };
    let run = world.opened(
        Vec::new(),
        vec![deadline("window", Governs::NewLaunches, window)],
    );

    world.set_clock(900);
    let pending = world.reserve(&run, "reserve", "unit");
    assert!(
        matches!(pending.disposition, Disposition::Pending(_)),
        "{}",
        shown(&pending)
    );
    assert!(
        report(&world, &run).observations[0].decision
            == Decision::ClockDiscontinuity {
                latest_reading_ms: 1_000
            }
    );

    world.set_clock(1_100);
    let reserved = world.reserve(&run, "later", "unit");
    assert!(
        matches!(reserved.disposition, Disposition::Reserved(_)),
        "{}",
        shown(&reserved)
    );
}

#[test]
fn an_expired_launch_window_keeps_the_approved_reservation() {
    let world = World::new(Backend::default());
    let window = Limit::Elapsed { duration_ms: 500 };
    let (run, attempt) = world.approved_attempt_with(
        vec![attempts("one", 1, None)],
        vec![deadline("window", Governs::NewLaunches, window)],
    );

    world.set_clock(1_600);
    let refused = world.launch(&run, &attempt, Some(world.executor()));
    assert!(
        matches!(&refused.disposition, Disposition::DeadlineExpired { attempt_id: Some(id), .. } if *id == attempt),
        "{}",
        shown(&refused)
    );
    assert!(world.state(&run).attempts[0].disposition == AttemptState::Approved);
    assert!(world.backend.calls.borrow().is_empty());
    assert!(usage(&report(&world, &run), "one").1 == vec![ChargeState::Reserved]);
}

#[test]
fn an_expiry_before_the_backend_start_withdraws_and_releases_the_charge() {
    let world = World::new(Backend::default());
    let window = Limit::Calendar {
        expires_at_ms: 1_500,
    };
    let (run, attempt) = world.approved_attempt_with(
        vec![attempts("one", 1, None)],
        vec![deadline("window", Governs::NewLaunches, window)],
    );
    world.launch(&run, &attempt, Some(world.executor()));
    let handoff = world.supervisor.0.borrow()[0].2.clone();

    world.set_clock(2_000);
    supervise(
        world.context(),
        &run,
        &attempt,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();

    assert_eq!(
        world.receipt(&run).outcome,
        Outcome::DeadlineExpiredBeforeStart
    );
    assert!(world.state(&run).attempts[0].disposition == AttemptState::Retired);
    assert!(
        !world
            .backend
            .calls
            .borrow()
            .contains(&"start execution-1".to_owned())
    );
    assert!(usage(&report(&world, &run), "one") == ((0, 0, 1, 1), vec![ChargeState::Released]));
}

#[test]
fn an_expired_running_attempt_is_stopped_at_reconcile() {
    let world = World::new(Backend::default());
    world.backend.running.set(true);
    let window = Limit::Elapsed { duration_ms: 100 };
    let (run, attempt) = world.approved_attempt_with(
        Vec::new(),
        vec![deadline("run", Governs::RunningWork, window)],
    );
    world.launch(&run, &attempt, Some(world.executor()));
    let reconcile = |request_id: &str, executor| {
        world.send(
            Request::Reconcile {
                schema_version: 1,
                run_id: run.clone(),
                request_id: request_id.into(),
                attempt_id: attempt.clone(),
            },
            executor,
        )
    };
    let stop = "stop execution-1".to_owned();

    world.set_clock(1_050);
    reconcile("early", Some(world.executor()));
    assert!(!world.backend.calls.borrow().contains(&stop));
    let subject = &report(&world, &run).deadlines[0].subjects[0];
    assert_eq!(
        (subject.subject.as_deref(), subject.expires_at_ms),
        (Some(attempt.as_str()), Some(1_100))
    );

    world.set_clock(1_200);
    reconcile("unattended", None);
    assert!(!world.backend.calls.borrow().contains(&stop));
    assert!(report(&world, &run).observations.last().unwrap().boundary == Boundary::Reconcile);

    reconcile("late", Some(world.executor()));
    assert!(world.backend.calls.borrow().contains(&stop));

    world.backend.running.set(false);
    reconcile("exited", Some(world.executor()));
    assert_eq!(world.receipt(&run).outcome, Outcome::DeadlineExceeded);
}

#[test]
fn an_attempt_whose_container_never_started_settles_as_a_failed_launch() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    let reason = "OCI runtime create failed: failed to create shim task (exit code 127)";
    world.backend.running.set(true);
    let reconcile = |request_id: &str| {
        world.send(
            Request::Reconcile {
                schema_version: 1,
                run_id: run.clone(),
                request_id: request_id.into(),
                attempt_id: attempt.clone(),
            },
            Some(world.executor()),
        )
    };
    // A created container that is still starting is not a failure.
    let waiting = reconcile("waiting");
    assert!(matches!(waiting.disposition, Disposition::Pending { .. }));

    world.backend.running.set(false);
    *world.backend.never_started.borrow_mut() = Some(reason.into());
    let settled = reconcile("settled");
    assert!(
        matches!(settled.disposition, Disposition::Observed { .. }),
        "{}",
        shown(&settled)
    );
    let receipt = world.receipt(&run);
    assert_eq!(receipt.outcome, Outcome::LaunchUnavailable);
    let super::receipt::Evidence::Launch { detail, .. } = receipt.evidence else {
        panic!("a launch receipt is expected");
    };
    assert!(detail.contains(reason), "{detail}");
    // The container is removed and a new check is not refused as "still running".
    assert!(
        world
            .backend
            .calls
            .borrow()
            .iter()
            .any(|call| call.starts_with("remove "))
    );
    let next = world.reserve(&run, "again", "unit");
    assert!(
        matches!(next.disposition, Disposition::Reserved(_)),
        "{}",
        shown(&next)
    );
}

struct Options;

impl super::ports::RunnerOptions for Options {
    fn arguments(&self, identity: &str) -> Option<Vec<String>> {
        (identity == "memory").then(|| vec!["--runner".into(), identity.into()])
    }
}

/// An operator who allows automatic approval, for a repository whose
/// candidate may or may not define an environment.
struct Automatic {
    missing: bool,
}

impl super::ports::RunnerOptions for Automatic {
    fn arguments(&self, identity: &str) -> Option<Vec<String>> {
        Options.arguments(identity)
    }
    fn automation(&self, _: &Path) -> crate::automation::Automation {
        crate::automation::Automation {
            approval: crate::automation::Mode::Automatic,
            delivery: crate::automation::Mode::Manual,
        }
    }
    fn missing_environment(
        &self,
        _: &Path,
        _: &str,
        _: &str,
    ) -> Option<super::ports::MissingEnvironment> {
        self.missing.then(|| super::ports::MissingEnvironment {
            home: "/home/haydn/repos/app-1234".into(),
            reason: "the candidate defines no environment; write it in /home/haydn/repos/app-1234"
                .into(),
        })
    }
}

#[test]
fn a_reserved_attempt_without_an_environment_is_never_offered_for_approval() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    world.reserve(&run, "reserve", "unit");
    let next = |runner: &Automatic| {
        let report = super::status(world.context(), runner, None, &run).unwrap();
        serde_json::to_value(report).unwrap()["next_action"].clone()
    };
    // The same attempt, once its candidate defines an environment, is approved by `continue`.
    assert_eq!(
        next(&Automatic { missing: false })["action"],
        "approve_automatically"
    );
    let defined = next(&Automatic { missing: true });
    assert_eq!(defined["action"], "define_environment", "{defined}");
    assert_eq!(defined["home"], "/home/haydn/repos/app-1234");
    assert!(
        defined["reason"]
            .as_str()
            .unwrap()
            .contains("/home/haydn/repos/app-1234")
    );
    // What to run next is the check again, never `continue` or an approval.
    assert_eq!(defined["command"]["argv"][1], "check");
    assert_eq!(defined["command"]["actor"], "agent");
    let stopped = super::continue_run(
        world.context(),
        &Automatic { missing: true },
        None,
        None,
        &run,
        "continue-1",
        3,
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&stopped).unwrap()["next_action"]["action"],
        "define_environment"
    );
}

#[test]
fn status_shows_when_the_environment_the_checks_ran_in_changed() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    world.reserve(&run, "first", "unit");
    let mut stored: serde_json::Value =
        serde_json::from_str(&world.store.0.borrow().runs[&run]).unwrap();
    let attempt = stored["attempts"][0].clone();
    let with = |definition: &str, id: &str| {
        let mut attempt = attempt.clone();
        attempt["id"] = id.into();
        attempt["environment"] = serde_json::json!({"definition": definition, "approved": true});
        attempt
    };
    stored["attempts"] =
        serde_json::json!([with("aaa", "a1"), with("aaa", "a2"), with("bbb", "a3")]);
    world
        .store
        .0
        .borrow_mut()
        .runs
        .insert(run.clone(), stored.to_string());
    let report = status_of(&world, &run);
    assert_eq!(
        report["environment_changed"],
        serde_json::json!({"from": "aaa", "to": "bbb", "attempt_id": "a3"})
    );
    stored["attempts"] = serde_json::json!([with("aaa", "a1"), with("aaa", "a2")]);
    world
        .store
        .0
        .borrow_mut()
        .runs
        .insert(run.clone(), stored.to_string());
    assert!(status_of(&world, &run).get("environment_changed").is_none());
}

/// The status report as JSON, at the world's current clock reading.
fn status_of(world: &World, run: &str) -> serde_json::Value {
    let report = super::status(world.context(), &Options, None, run).unwrap();
    serde_json::to_value(report).unwrap()
}

#[test]
fn status_names_the_next_action_from_the_records_alone() {
    let world = World::with_policy(Backend::default(), &delivering_policy());
    let run = world.opened(Vec::new(), Vec::new());
    let opened = status_of(&world, &run);
    assert_eq!(opened["next_action"]["action"], "select_verifier");
    assert_eq!(opened["next_action"]["verifiers"][0], "unit");

    let reserved = world.reserve(&run, "reserve", "unit");
    let Disposition::Reserved(AttemptDecision { attempt_id, .. }) = reserved.disposition else {
        panic!("{}", shown(&reserved));
    };
    let awaiting = status_of(&world, &run);
    assert_eq!(awaiting["next_action"]["action"], "await_approval");
    assert_eq!(awaiting["next_action"]["command"]["actor"], "operator");
    assert_eq!(
        awaiting["current_attempt"]["attempt_id"],
        attempt_id.as_str()
    );

    approve(
        &world.store,
        &world.clock,
        &Confirm,
        ApprovalTarget {
            run_id: &run,
            attempt_id: &attempt_id,
            standing: None,
        },
        &world.backend,
        None,
    )
    .unwrap();
    world.set_clock(9_999_999);
    let first = status_of(&world, &run);
    assert_eq!(first["next_action"]["action"], "launch");
    let argv = &first["next_action"]["command"]["argv"];
    assert_eq!(argv[2], "--runner");
    assert_eq!(argv[3], "memory");
    assert_eq!(
        first["next_action"]["command"]["stdin"]["operation"],
        "launch"
    );
    world.set_clock(1);
    assert_eq!(
        first["next_action"],
        status_of(&world, &run)["next_action"],
        "the clock moves only the lease"
    );

    world.launch(&run, &attempt_id, Some(world.executor()));
    let launched = status_of(&world, &run);
    assert_eq!(launched["next_action"]["action"], "reconcile_attempt");
    assert_eq!(
        launched["next_action"]["command"]["stdin"]["operation"],
        "reconcile"
    );

    let handoff = world.supervisor.0.borrow()[0].2.clone();
    supervise(
        world.context(),
        &run,
        &attempt_id,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();
    let finished = status_of(&world, &run);
    assert_eq!(
        finished["next_action"]["action"], "deliver",
        "a read passing receipt moves the run on"
    );
    assert_eq!(finished["current_attempt"]["outcome"], "command_succeeded");
    let commands = &finished["next_action"]["commands"];
    assert_eq!(commands[0]["actor"], "agent");
    assert!(
        commands[0]["argv"]
            .as_array()
            .unwrap()
            .iter()
            .any(|arg| arg == "handoff")
    );
    assert_eq!(commands[1]["actor"], "operator");
    assert!(
        commands[1]["argv"]
            .as_array()
            .unwrap()
            .iter()
            .any(|arg| arg == "deliver")
    );
}

#[test]
fn a_clean_exit_satisfies_a_verifier_without_a_case_report() {
    let policy = format!(
        "{POLICY_TEXT}\n[delivery]\ntarget_ref = \"refs/heads/main\"\n\
         required_verifiers = [\"unit\"]\nindependent_review = false\n"
    );
    let world = World::with_policy(Backend::default(), &policy);
    let discovered =
        crate::repository::policy_on_tree(&*world.repositories.0, "tree", &[], &[]).unwrap();
    assert_eq!(discovered.warnings.len(), 1);
    assert_eq!(
        discovered.warnings[0].severity,
        crate::repository::WarningSeverity::Info
    );
    let run = world.opened(Vec::new(), Vec::new());
    let reserved = world.reserve(&run, "reserve", "unit");
    let Disposition::Reserved(AttemptDecision { attempt_id, .. }) = reserved.disposition else {
        panic!("{}", shown(&reserved));
    };
    approve(
        &world.store,
        &world.clock,
        &Confirm,
        ApprovalTarget {
            run_id: &run,
            attempt_id: &attempt_id,
            standing: None,
        },
        &world.backend,
        None,
    )
    .unwrap();
    continued(&world, &run, 8, Some(world.executor()));
    let preview = world.send(
        Request::Inspect {
            schema_version: 1,
            run_id: run.clone(),
            request_id: None,
            verification_subject: None,
            delivery_subject: Some("main".into()),
        },
        None,
    );
    assert!(
        matches!(preview.disposition, Disposition::DeliveryReady(_)),
        "{}",
        shown(&preview)
    );
    let preview = serde_json::to_value(preview).unwrap();
    let evidence = &preview["evidence"];
    assert_eq!(evidence["blockers"], serde_json::json!([]), "{preview}");
    assert!(evidence.get("warnings").is_none(), "{preview}");
    assert_eq!(
        evidence["verifier_attempts"],
        serde_json::json!([["unit", attempt_id]])
    );
    assert_eq!(evidence["case_detail"], serde_json::json!({"unit": "none"}));
    let handoff = world.send(
        Request::Inspect {
            schema_version: 1,
            run_id: run.clone(),
            request_id: None,
            verification_subject: Some("main".into()),
            delivery_subject: None,
        },
        None,
    );
    let handoff = serde_json::to_value(handoff).unwrap();
    assert_eq!(
        handoff["checks"][0]["disposition"], "command_succeeded_without_case_detail",
        "{handoff}"
    );
}

#[test]
fn a_failed_exit_without_a_case_report_still_holds_delivery() {
    let policy = format!(
        "{POLICY_TEXT}\n[delivery]\ntarget_ref = \"refs/heads/main\"\n\
         required_verifiers = [\"unit\"]\nindependent_review = false\n"
    );
    let backend = Backend {
        exit: RefCell::new(Some((1, String::new()))),
        ..Backend::default()
    };
    let world = World::with_policy(backend, &policy);
    let run = world.opened(Vec::new(), Vec::new());
    let reserved = world.reserve(&run, "reserve", "unit");
    let Disposition::Reserved(AttemptDecision { attempt_id, .. }) = reserved.disposition else {
        panic!("{}", shown(&reserved));
    };
    approve(
        &world.store,
        &world.clock,
        &Confirm,
        ApprovalTarget {
            run_id: &run,
            attempt_id: &attempt_id,
            standing: None,
        },
        &world.backend,
        None,
    )
    .unwrap();
    continued(&world, &run, 8, Some(world.executor()));
    let preview = world.send(
        Request::Inspect {
            schema_version: 1,
            run_id: run.clone(),
            request_id: None,
            verification_subject: None,
            delivery_subject: Some("main".into()),
        },
        None,
    );
    let preview = serde_json::to_value(preview).unwrap();
    assert_eq!(
        preview["evidence"]["blockers"][0]["reason"], "command_unsuccessful",
        "{preview}"
    );
    assert!(
        preview["evidence"].get("case_detail").is_none(),
        "{preview}"
    );
}

#[test]
fn an_unmet_check_says_whether_its_receipt_is_missing_pending_or_failed() {
    let policy = format!(
        "{POLICY_TEXT}\n[delivery]\ntarget_ref = \"refs/heads/main\"\n\
         required_verifiers = [\"unit\"]\nindependent_review = false\n[gates]\n\
         verification = \"warning\"\n"
    );
    let world = World::with_policy(
        Backend {
            exit: RefCell::new(Some((1, String::new()))),
            ..Backend::default()
        },
        &policy,
    );
    let run = world.opened(Vec::new(), Vec::new());
    let reason = || status_of(&world, &run)["gate_warnings"][0]["reason"].clone();
    assert_eq!(reason(), "receipt_missing");
    assert_eq!(
        status_of(&world, &run)["gate_warnings"][0]["hint"],
        crate::gates::hint("receipt_missing")
    );
    let reserved = world.reserve(&run, "reserve", "unit");
    let Disposition::Reserved(AttemptDecision { attempt_id, .. }) = reserved.disposition else {
        panic!("{}", shown(&reserved));
    };
    assert_eq!(reason(), "attempt_pending");
    approve(
        &world.store,
        &world.clock,
        &Confirm,
        ApprovalTarget {
            run_id: &run,
            attempt_id: &attempt_id,
            standing: None,
        },
        &world.backend,
        None,
    )
    .unwrap();
    continued(&world, &run, 8, Some(world.executor()));
    assert_eq!(reason(), "command_unsuccessful");
}

#[test]
fn a_failed_receipt_stays_for_interpretation() {
    let world = World::new(Backend {
        exit: RefCell::new(Some((1, String::new()))),
        ..Backend::default()
    });
    let (run, _) = world.approved_attempt();
    let report = continued(&world, &run, 8, Some(world.executor()));
    assert_eq!(report["next_action"]["action"], "interpret_receipt");
    assert_eq!(report["stop"]["reason"], "needs_agent");
}

#[test]
fn the_lease_is_renewed_by_each_change_and_expires_against_the_clock() {
    let world = World::new(Backend::default());
    world.set_clock(10_000);
    let run = world.opened(Vec::new(), Vec::new());
    let expiry = super::lease::DURATION_MS + 10_000;

    world.set_clock(expiry - 1);
    let current = status_of(&world, &run);
    assert_eq!(current["lease"]["state"], "current");
    assert_eq!(current["lease"]["renewed_at_ms"], 10_000);
    assert_eq!(current["lease"]["expires_at_ms"], expiry);

    world.set_clock(expiry);
    assert_eq!(status_of(&world, &run)["lease"]["state"], "expired");

    world.set_clock(9_000);
    assert_eq!(status_of(&world, &run)["lease"]["state"], "clock_behind");

    world.set_clock(expiry + 5);
    world.reserve(&run, "reserve", "unit");
    let again = status_of(&world, &run);
    assert_eq!(again["lease"]["state"], "current");
    assert_eq!(again["lease"]["renewed_at_ms"], expiry + 5);

    world.set_clock(1);
    world.reserve(&run, "reserve-again", "unit");
    let kept = serde_json::to_value(world.state(&run).lease).unwrap();
    assert_eq!(
        kept["renewed_at_ms"],
        expiry + 5,
        "a reading behind keeps the renewal"
    );
}

#[test]
fn status_refuses_a_run_the_store_does_not_hold() {
    let world = World::new(Backend::default());
    world.opened(Vec::new(), Vec::new());
    let missing = super::status(
        world.context(),
        &Options,
        None,
        "00000000-0000-4000-8000-000000000000",
    );
    assert!(missing.is_err());
}

fn pause(world: &World, run: &str, request_id: &str) -> Response {
    super::pause(world.context(), run.into(), request_id.into(), None).unwrap()
}

fn cancel(world: &World, run: &str, attempt: &str, request_id: &str) -> Response {
    super::cancel(
        world.context(),
        run.into(),
        attempt.into(),
        request_id.into(),
        Some(world.executor()),
    )
    .unwrap()
}

#[test]
fn a_pause_holds_admission_and_launch_and_replays() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();

    let paused = pause(&world, &run, "pause");
    let Disposition::Paused {
        ref held_attempt_ids,
        ..
    } = paused.disposition
    else {
        panic!("{}", shown(&paused));
    };
    assert_eq!(*held_attempt_ids, std::slice::from_ref(&attempt));
    assert_eq!(shown(&pause(&world, &run, "pause")), shown(&paused));

    let reserved = world.reserve(&run, "after-pause", "unit");
    assert!(
        matches!(reserved.disposition, Disposition::TransitionHeld { .. }),
        "{}",
        shown(&reserved)
    );
    let launched = world.launch(&run, &attempt, Some(world.executor()));
    assert!(
        !matches!(launched.disposition, Disposition::LaunchClaimed(_)),
        "{}",
        shown(&launched)
    );
    assert!(world.supervisor.0.borrow().is_empty());
}

#[test]
fn cancelling_a_reservation_retires_it() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();

    let cancelled = cancel(&world, &run, &attempt, "cancel");
    assert!(
        matches!(
            cancelled.disposition,
            Disposition::CancellationRecorded {
                state: AttemptState::Retired,
                ..
            }
        ),
        "{}",
        shown(&cancelled)
    );
    let launched = world.launch(&run, &attempt, Some(world.executor()));
    assert!(!matches!(
        launched.disposition,
        Disposition::LaunchClaimed(_)
    ));
    let again = cancel(&world, &run, &attempt, "cancel-again");
    assert!(matches!(
        again.disposition,
        Disposition::AttemptAlreadyDisposed { .. }
    ));
}

#[test]
fn cancelling_a_launch_stops_it_and_withdraws_an_unstarted_execution() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    let handoff = world.supervisor.0.borrow()[0].2.clone();

    let cancelled = cancel(&world, &run, &attempt, "cancel");
    let Disposition::CancellationRecorded { ref stop, .. } = cancelled.disposition else {
        panic!("{}", shown(&cancelled));
    };
    assert!(matches!(stop, super::control::Stop::Acknowledged { .. }));
    assert!(
        world
            .backend
            .calls
            .borrow()
            .contains(&"stop execution-1".to_owned())
    );

    supervise(
        world.context(),
        &run,
        &attempt,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();
    assert_eq!(world.receipt(&run).outcome, Outcome::CancelledBeforeStart);
    assert!(
        !world
            .backend
            .calls
            .borrow()
            .contains(&"start execution-1".to_owned())
    );
}

/// The state a launch killed before it recorded a container leaves: the attempt is running,
/// no execution identity is recorded, and the cleanup obligation names no resource.
fn lose_the_launch(world: &World, run: &str) {
    let mut state = world.state(run);
    state.attempts[0].execution = None;
    state.supervision_handoff = None;
    world
        .store
        .0
        .borrow_mut()
        .runs
        .insert(run.to_owned(), serde_json::to_string(&state).unwrap());
    for obligation in &mut world.store.0.borrow_mut().obligations {
        obligation.resource = None;
    }
}

/// Thirty minutes and a millisecond after the launch: the run's lease has expired.
const LEASE_EXPIRED: u64 = 1_000 + 30 * 60 * 1_000 + 1;

fn reconciled(world: &World, run: &str, attempt: &str, request_id: &str) -> Response {
    world.send(
        Request::Reconcile {
            schema_version: 1,
            run_id: run.into(),
            request_id: request_id.into(),
            attempt_id: attempt.into(),
        },
        Some(world.executor()),
    )
}

fn open_cleanups(world: &World, run: &str) -> usize {
    let records = world.store.read().unwrap();
    super::obligations::undischarged(records.as_ref(), run)
        .unwrap()
        .len()
}

#[test]
fn an_attempt_whose_launch_died_before_recording_a_container_settles_as_never_started() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    lose_the_launch(&world, &run);
    assert_eq!(open_cleanups(&world, &run), 1);

    // Within the run's lease the launch may still be creating its container.
    let waiting = reconciled(&world, &run, &attempt, "waiting");
    assert!(
        matches!(waiting.disposition, Disposition::Pending { .. }),
        "{}",
        shown(&waiting)
    );
    assert_eq!(
        world.state(&run).attempts[0].disposition,
        AttemptState::Running
    );
    assert!(
        world
            .backend
            .calls
            .borrow()
            .iter()
            .all(|call| !call.starts_with("held_for")),
        "the runtime is not asked while the launch can still create the container"
    );

    world.set_clock(LEASE_EXPIRED);
    let settled = reconciled(&world, &run, &attempt, "settled");
    assert!(
        matches!(settled.disposition, Disposition::Observed { .. }),
        "{}",
        shown(&settled)
    );
    let receipt = world.receipt(&run);
    assert_eq!(receipt.outcome, Outcome::LaunchUnavailable);
    let super::receipt::Evidence::Launch { detail, .. } = receipt.evidence else {
        panic!("a launch receipt is expected");
    };
    assert!(detail.contains("lease"), "{detail}");
    // Nothing the attempt left behind stays owed, and the run can check again.
    let calls = world.backend.calls.borrow().clone();
    assert!(calls.contains(&format!("held_for {attempt}")), "{calls:?}");
    assert!(calls.contains(&format!("release {attempt}")), "{calls:?}");
    assert_eq!(open_cleanups(&world, &run), 0);
    assert_eq!(
        world.stager.discarded.borrow().as_slice(),
        [PathBuf::from("/snapshot")]
    );
    let next = world.reserve(&run, "again", "unit");
    assert!(
        matches!(next.disposition, Disposition::Reserved(_)),
        "{}",
        shown(&next)
    );
}

#[test]
fn a_container_the_runtime_holds_for_an_attempt_that_recorded_none_is_adopted_and_observed() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    lose_the_launch(&world, &run);
    *world.backend.held.borrow_mut() = Some(("execution-9".into(), true));
    world.backend.running.set(true);
    world.set_clock(LEASE_EXPIRED);

    let adopted = reconciled(&world, &run, &attempt, "adopted");
    assert!(
        matches!(adopted.disposition, Disposition::Pending { .. }),
        "{}",
        shown(&adopted)
    );
    let recorded = world.state(&run).attempts[0].execution.clone();
    assert_eq!(recorded.unwrap().execution_id, "execution-9");
    assert!(
        world
            .backend
            .calls
            .borrow()
            .contains(&format!("observe execution-9 {attempt}"))
    );
    // From then on it is observed as any recorded container is.
    world.backend.running.set(false);
    let observed = reconciled(&world, &run, &attempt, "observed");
    assert!(
        matches!(observed.disposition, Disposition::Observed { .. }),
        "{}",
        shown(&observed)
    );
    assert_eq!(world.receipt(&run).outcome, Outcome::CommandSucceeded);
    assert!(
        world
            .backend
            .calls
            .borrow()
            .contains(&"remove execution-9".to_owned())
    );
    assert_eq!(open_cleanups(&world, &run), 0);
}

#[test]
fn a_container_the_launch_created_but_never_started_settles_and_is_removed() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    lose_the_launch(&world, &run);
    *world.backend.held.borrow_mut() = Some(("execution-9".into(), false));
    world.set_clock(LEASE_EXPIRED);

    let settled = reconciled(&world, &run, &attempt, "settled");
    assert!(
        matches!(settled.disposition, Disposition::Observed { .. }),
        "{}",
        shown(&settled)
    );
    assert_eq!(world.receipt(&run).outcome, Outcome::LaunchUnavailable);
    assert!(
        world
            .backend
            .calls
            .borrow()
            .contains(&"remove execution-9".to_owned())
    );
    assert_eq!(open_cleanups(&world, &run), 0);
}

#[test]
fn cancelling_an_attempt_with_no_recorded_container_settles_it() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    lose_the_launch(&world, &run);

    // The lease is current: the cancellation is what says nothing will launch it.
    let cancelled = cancel(&world, &run, &attempt, "cancel");
    assert!(
        matches!(
            cancelled.disposition,
            Disposition::CancellationRecorded {
                state: AttemptState::Finished,
                stop: super::control::Stop::BeforeStart,
                ..
            }
        ),
        "{}",
        shown(&cancelled)
    );
    let receipt = world.receipt(&run);
    assert_eq!(receipt.outcome, Outcome::LaunchUnavailable);
    let super::receipt::Evidence::Launch { detail, .. } = receipt.evidence else {
        panic!("a launch receipt is expected");
    };
    assert!(detail.contains("cancel"), "{detail}");
    assert_eq!(open_cleanups(&world, &run), 0);
    let next = world.reserve(&run, "again", "unit");
    assert!(
        matches!(next.disposition, Disposition::Reserved(_)),
        "{}",
        shown(&next)
    );
}

#[test]
fn a_created_container_whose_supervisor_died_before_starting_it_settles_as_never_started() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    // The launch recorded the container and handed it to a supervisor that never started it.
    world.launch(&run, &attempt, Some(world.executor()));
    world.backend.created.set(true);

    let waiting = reconciled(&world, &run, &attempt, "waiting");
    let reason = shown(&waiting);
    assert!(
        matches!(waiting.disposition, Disposition::Pending { .. }),
        "{reason}"
    );
    assert!(
        reason.contains("lease") && reason.contains("cancelled"),
        "{reason}"
    );
    assert_eq!(
        world.state(&run).attempts[0].disposition,
        AttemptState::Running
    );

    world.set_clock(LEASE_EXPIRED);
    let settled = reconciled(&world, &run, &attempt, "settled");
    assert!(
        matches!(settled.disposition, Disposition::Observed { .. }),
        "{}",
        shown(&settled)
    );
    let receipt = world.receipt(&run);
    assert_eq!(receipt.outcome, Outcome::LaunchUnavailable);
    let super::receipt::Evidence::Launch { detail, .. } = receipt.evidence else {
        panic!("a launch receipt is expected");
    };
    assert!(
        detail.contains("created") && detail.contains("lease"),
        "{detail}"
    );
    assert!(
        world
            .backend
            .calls
            .borrow()
            .contains(&"remove execution-1".to_owned())
    );
    assert_eq!(open_cleanups(&world, &run), 0);
    let next = world.reserve(&run, "again", "unit");
    assert!(
        matches!(next.disposition, Disposition::Reserved(_)),
        "{}",
        shown(&next)
    );
}

#[test]
fn a_cancelled_attempt_whose_container_was_never_started_settles_at_reconcile() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    world.backend.created.set(true);

    // The lease is current: the cancellation is what says nothing will start it.
    cancel(&world, &run, &attempt, "cancel");
    let settled = reconciled(&world, &run, &attempt, "settled");
    assert!(
        matches!(settled.disposition, Disposition::Observed { .. }),
        "{}",
        shown(&settled)
    );
    assert_eq!(world.receipt(&run).outcome, Outcome::LaunchUnavailable);
    assert!(
        world
            .backend
            .calls
            .borrow()
            .contains(&"remove execution-1".to_owned())
    );
}

#[test]
fn a_container_adopted_without_a_recorded_snapshot_records_no_snapshot() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    lose_the_launch(&world, &run);
    // An attempt launched before obligations learned snapshots.
    for obligation in &mut world.store.0.borrow_mut().obligations {
        obligation.snapshot = None;
    }
    *world.backend.held.borrow_mut() = Some(("execution-9".into(), true));
    world.backend.running.set(true);
    world.set_clock(LEASE_EXPIRED);

    reconciled(&world, &run, &attempt, "adopted");
    let adopted = serde_json::to_value(&world.state(&run).attempts[0].execution).unwrap();
    assert_eq!(adopted["execution_id"], "execution-9");
    assert!(
        adopted.get("snapshot").is_none(),
        "an unknown snapshot is absent, not an empty path: {adopted}"
    );

    world.backend.running.set(false);
    reconciled(&world, &run, &attempt, "observed");
    assert!(
        world.stager.discarded.borrow().is_empty(),
        "no unknown directory is discarded"
    );
    let records = world.store.read().unwrap();
    let cleanups = records.cleanups(&run).unwrap();
    assert_eq!(cleanups.len(), 1);
    assert_eq!(cleanups[0].snapshot, None);
}

/// A continuation's report as JSON.
fn continued(
    world: &World,
    run: &str,
    max: u32,
    executor: Option<Executor<'_>>,
) -> serde_json::Value {
    static CONTINUATIONS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let ordinal = CONTINUATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let id = format!("continue-{ordinal}");
    continued_as(world, run, &id, max, executor).unwrap()
}

fn continued_as(
    world: &World,
    run: &str,
    id: &str,
    max: u32,
    executor: Option<Executor<'_>>,
) -> Result<serde_json::Value> {
    let report = super::continue_run(world.context(), &Options, executor, None, run, id, max)?;
    Ok(serde_json::to_value(report)?)
}

fn steps(report: &serde_json::Value) -> Vec<String> {
    report["transitions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|transition| transition["action"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn a_pass_does_not_cover_another_check_that_failed_on_the_tree() {
    let world = World::new(Backend::default());
    let (run, first) = world.approved_attempt();
    continued(&world, &run, 8, Some(world.executor()));
    let records = world.context().store.read().unwrap();
    let mut recorded = super::load_run(records.as_ref(), &run).unwrap().unwrap();
    drop(records);
    assert!(super::failing_check(&recorded).is_none());

    let copy = serde_json::to_value(&recorded.attempts[0]).unwrap();
    let mut other: super::Attempt = serde_json::from_value(copy).unwrap();
    other.id = "other".to_owned();
    other.binding.id = "lint".to_owned();
    other.receipt.as_mut().unwrap().outcome = super::Outcome::CommandFailed;
    recorded.attempts.insert(0, other);

    let failed = super::failing_check(&recorded).unwrap();
    assert_eq!(failed.id, "other");
    assert_ne!(failed.id, first);
    assert!(matches!(
        super::after_pass(&recorded),
        super::Next::InterpretReceipt
    ));
}

/// The test policy with a local delivery that `unit` alone gates.
fn delivering_policy() -> String {
    format!(
        "{POLICY_TEXT}\n[delivery]\ntarget_ref = \"refs/heads/main\"\n\
         required_verifiers = [\"unit\"]\nindependent_review = false\n"
    )
}

#[test]
fn a_pass_without_a_delivery_policy_ends_as_verified() {
    let world = World::new(Backend::default());
    let (run, _) = world.approved_attempt();

    let report = continued(&world, &run, 8, Some(world.executor()));

    assert_eq!(report["stop"]["reason"], "verified");
    assert_eq!(report["next_action"]["action"], "verified");
}

#[test]
fn a_task_revision_that_removes_a_criterion_is_named_wherever_the_run_is_verified() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    revise_task(&world, &run, "first", "export totals first");
    super::revise_task(
        world.context(),
        &Confirm,
        run.clone(),
        world.revision(&run),
        "second".into(),
        "export totals first".into(),
        Vec::new(),
        "the column order was never asked for".into(),
    )
    .unwrap();
    let reserved = world.reserve(&run, "reserve", "unit");
    let Disposition::Reserved(AttemptDecision { attempt_id, .. }) = reserved.disposition else {
        panic!("{}", shown(&reserved));
    };
    approve(
        &world.store,
        &world.clock,
        &Confirm,
        ApprovalTarget {
            run_id: &run,
            attempt_id: &attempt_id,
            standing: None,
        },
        &world.backend,
        None,
    )
    .unwrap();

    let report = continued(&world, &run, 8, Some(world.executor()));

    let said = "removed criterion `the export keeps its column order`: the column order was never asked for";
    assert_eq!(report["next_action"]["action"], "verified");
    assert_eq!(report["next_action"]["weakened"][0], said);
    let status = status_of(&world, &run);
    assert_eq!(status["weakened"][0]["kind"], "removed_criterion");
    assert_eq!(
        status["weakened"][0]["reason"],
        "the column order was never asked for"
    );
    assert_eq!(status["next_action"]["weakened"][0], said);
}

#[test]
fn continue_launches_and_reconciles_then_hands_back_for_delivery() {
    let world = World::with_policy(Backend::default(), &delivering_policy());
    let (run, attempt) = world.approved_attempt();
    let offered = status_of(&world, &run)["next_action"]["command"]["stdin"]["request_id"].clone();

    let report = continued(&world, &run, 8, Some(world.executor()));
    assert_eq!(steps(&report), ["launch", "reconcile_attempt"]);
    let launch = &report["transitions"][0];
    assert_eq!(
        launch["request_id"], offered,
        "the step runs the offered command"
    );
    assert_eq!(launch["attempt_id"], attempt.as_str());
    assert_eq!(launch["response"]["disposition"], "launch_claimed");
    assert_eq!(report["stop"]["reason"], "needs_agent");
    assert_eq!(report["next_action"]["action"], "deliver");
    assert_eq!(report["revision"], world.revision(&run));
    assert_eq!(world.receipt(&run).outcome, Outcome::CommandSucceeded);
}

#[test]
fn an_outstanding_observation_stops_as_a_repeat_without_retrying() {
    let world = World::new(Backend::default());
    world.backend.running.set(true);
    let (run, _) = world.approved_attempt();

    let report = continued(&world, &run, 8, Some(world.executor()));
    assert_eq!(steps(&report), ["launch", "reconcile_attempt"]);
    assert_eq!(
        report["transitions"][1]["response"]["disposition"],
        "pending"
    );
    assert_eq!(report["stop"]["reason"], "repeated");
    assert_eq!(report["stop"]["first_seen_after"], 1);
    assert_eq!(report["next_action"]["action"], "reconcile_attempt");
    let observed = || {
        world
            .backend
            .calls
            .borrow()
            .iter()
            .filter(|call| call.starts_with("observe"))
            .count()
    };
    assert_eq!(observed(), 1, "the repeat is reported, not observed again");

    let again = continued(&world, &run, 8, Some(world.executor()));
    assert_eq!(steps(&again), ["reconcile_attempt"]);
    assert_ne!(
        again["transitions"][0]["request_id"], report["transitions"][1]["request_id"],
        "a recorded pending reconcile is not replayed"
    );
    assert_eq!(observed(), 2);
}

#[test]
fn continue_stops_at_its_bound() {
    let world = World::new(Backend::default());
    let (run, _) = world.approved_attempt();
    let report = continued(&world, &run, 1, Some(world.executor()));
    assert_eq!(steps(&report), ["launch"]);
    assert_eq!(report["stop"]["reason"], "transition_limit");
    assert_eq!(report["next_action"]["action"], "reconcile_attempt");
}

#[test]
fn continue_never_takes_an_agent_or_operator_step() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let selecting = continued(&world, &run, 8, Some(world.executor()));
    assert!(steps(&selecting).is_empty());
    assert_eq!(selecting["stop"]["reason"], "needs_agent");
    assert_eq!(selecting["next_action"]["action"], "select_verifier");

    world.reserve(&run, "reserve", "unit");
    let revision = world.revision(&run);
    let approving = continued(&world, &run, 8, Some(world.executor()));
    assert!(steps(&approving).is_empty());
    assert_eq!(approving["stop"]["reason"], "needs_operator");
    assert_eq!(approving["next_action"]["action"], "await_approval");
    assert_eq!(world.revision(&run), revision);
    assert!(matches!(
        world.state(&run).attempts[0].disposition,
        AttemptState::Reserved
    ));
    assert!(world.backend.calls.borrow().is_empty());
}

#[test]
fn continue_leaves_a_pause_to_the_operator() {
    let world = World::new(Backend::default());
    let (run, _) = world.approved_attempt();
    pause(&world, &run, "pause");
    let revision = world.revision(&run);
    let paused = continued(&world, &run, 8, Some(world.executor()));
    assert!(steps(&paused).is_empty());
    assert_eq!(paused["stop"]["reason"], "needs_operator");
    assert_eq!(paused["next_action"]["action"], "paused");
    assert_eq!(world.revision(&run), revision);
    assert!(world.backend.calls.borrow().is_empty());
}

#[test]
fn a_continuation_replays_its_recorded_report() {
    let world = World::new(Backend::default());
    let (run, _) = world.approved_attempt();
    let first = continued_as(&world, &run, "c", 8, Some(world.executor())).unwrap();
    let calls = world.backend.calls.borrow().len();
    let revision = world.revision(&run);

    let again = continued_as(&world, &run, "c", 8, Some(world.executor())).unwrap();
    assert_eq!(again, first);
    assert_eq!(world.backend.calls.borrow().len(), calls);
    assert_eq!(world.revision(&run), revision);

    let conflict = continued_as(&world, &run, "c", 3, Some(world.executor()));
    assert!(
        conflict
            .unwrap_err()
            .to_string()
            .contains("different inputs")
    );

    let history = serde_json::to_value(super::history(&world.store, &run).unwrap()).unwrap();
    let recorded = &history["continuations"][0];
    assert_eq!(recorded["request_id"], "c");
    assert_eq!(recorded["stop"], first["stop"]);
    assert_eq!(recorded["steps"].as_array().unwrap().len(), 2);
    let status = status_of(&world, &run);
    assert_eq!(status["last_continuation"]["request_id"], "c");
}

#[test]
fn an_interrupted_continuation_resumes_within_its_limit() {
    let world = World::new(Backend::default());
    let (run, _) = world.approved_attempt();
    let first = continued_as(&world, &run, "c", 1, Some(world.executor())).unwrap();
    assert_eq!(steps(&first), ["launch"]);
    world.store.0.borrow_mut().requests.remove("c");

    let resumed = continued_as(&world, &run, "c", 1, Some(world.executor())).unwrap();
    assert_eq!(steps(&resumed), ["launch"], "the recorded step counts");
    assert_eq!(resumed["stop"]["reason"], "transition_limit");
    assert_eq!(
        world
            .backend
            .calls
            .borrow()
            .iter()
            .filter(|call| call.starts_with("observe"))
            .count(),
        0,
        "no step is taken past the original limit"
    );
}

#[test]
fn offered_request_ids_are_derived_and_run_as_written() {
    let world = World::new(Backend::default());
    let (run, _) = world.approved_attempt();
    let offered = || status_of(&world, &run)["next_action"]["command"]["stdin"].clone();
    let first = offered();
    assert_eq!(first, offered(), "the same records offer the same request");

    let other = World::new(Backend::default());
    let (other_run, _) = other.approved_attempt();
    assert_eq!(other_run, run);
    assert_eq!(
        status_of(&other, &run)["next_action"]["command"]["stdin"],
        first
    );

    let request = || serde_json::from_value::<Request>(first.clone()).unwrap();
    let launched = world.send(request(), Some(world.executor()));
    assert!(
        matches!(launched.disposition, Disposition::LaunchClaimed(_)),
        "{}",
        shown(&launched)
    );
    assert_eq!(
        shown(&world.send(request(), Some(world.executor()))),
        shown(&launched),
        "running the command again replays its result"
    );
}

fn revise_task(world: &World, run: &str, request_id: &str, outcome: &str) -> Response {
    super::revise_task(
        world.context(),
        &Confirm,
        run.into(),
        world.revision(run),
        request_id.into(),
        outcome.into(),
        vec!["the export keeps its column order".into()],
        "the request changed".into(),
    )
    .unwrap()
}

/// Revise the task and return the decision it raised: (id, digest).
fn revised(world: &World, run: &str, request_id: &str, outcome: &str) -> (String, String) {
    let revised = revise_task(world, run, request_id, outcome);
    let Disposition::TaskRevised {
        decision: Some(ref decision),
        ..
    } = revised.disposition
    else {
        panic!("{}", shown(&revised));
    };
    (decision.id().to_owned(), decision.digest().to_owned())
}

fn decide(
    world: &World,
    run: &str,
    decision: &str,
    digest: &str,
    option: u32,
    id: &str,
) -> Response {
    super::decide(
        world.context(),
        &Confirm,
        run.into(),
        decision.into(),
        digest.into(),
        option,
        id.into(),
    )
    .unwrap()
}

#[test]
fn a_task_revision_holds_earlier_work_until_the_operator_keeps_it() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    let (decision, digest) = revised(&world, &run, "revise", "export totals first");

    let held = world.launch(&run, &attempt, Some(world.executor()));
    assert!(
        matches!(
            held.disposition,
            Disposition::RevisionHeld {
                task_revision: 0,
                ..
            }
        ),
        "{}",
        shown(&held)
    );
    let status = status_of(&world, &run);
    assert_eq!(status["status"], "revision_held");
    assert_eq!(status["next_action"]["action"], "revision_held");
    assert_eq!(status["next_action"]["digest"], digest.as_str());
    let argv = &status["next_action"]["commands"][0]["argv"];
    assert_eq!(argv[1], "decide");
    assert!(argv.as_array().unwrap().iter().any(|arg| arg == "1"));

    let wrong = "0".repeat(64);
    assert!(matches!(
        decide(&world, &run, &decision, &wrong, 1, "wrong").disposition,
        Disposition::Stale(_)
    ));
    let kept = decide(&world, &run, &decision, &digest, 1, "keep");
    assert!(
        matches!(
            kept.disposition,
            Disposition::DecisionSettled { option: 1, .. }
        ),
        "{}",
        shown(&kept)
    );
    assert_eq!(
        shown(&decide(&world, &run, &decision, &digest, 1, "keep")),
        shown(&kept)
    );
    assert_eq!(
        shown(&decide(&world, &run, &decision, &digest, 1, "keep-again")),
        shown(&kept),
        "a second answer with the same option recovers the first"
    );
    assert!(matches!(
        decide(&world, &run, &decision, &digest, 2, "retire").disposition,
        Disposition::Conflict(_)
    ));
    assert_eq!(world.state(&run).attempts[0].task_revision, 1);
    let launched = world.send(
        Request::Launch {
            schema_version: 1,
            run_id: run.clone(),
            request_id: "launch-kept".into(),
            attempt_id: attempt.clone(),
        },
        Some(world.executor()),
    );
    assert!(
        matches!(launched.disposition, Disposition::LaunchClaimed(_)),
        "{}",
        shown(&launched)
    );
}

#[test]
fn retiring_held_work_frees_the_run_for_new_work() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    let (decision, digest) = revised(&world, &run, "revise", "export totals first");
    decide(&world, &run, &decision, &digest, 2, "retire");
    let state = world.state(&run);
    assert_eq!(state.attempts[0].id, attempt);
    assert!(state.attempts[0].disposition == AttemptState::Retired);
    assert_eq!(
        status_of(&world, &run)["next_action"]["action"],
        "select_verifier"
    );
    let reserved = world.reserve(&run, "again", "unit");
    assert!(matches!(reserved.disposition, Disposition::Reserved(_)));
    assert_eq!(world.state(&run).attempts[1].task_revision, 1);
}

#[test]
fn an_answer_to_a_changed_premise_is_represented_not_applied() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    let (first, digest) = revised(&world, &run, "revise", "export totals first");
    let (second, _) = revised(&world, &run, "revise-again", "export ids first");
    let late = decide(&world, &run, &first, &digest, 1, "late");
    assert!(
        matches!(late.disposition, Disposition::Stale(_)) && shown(&late).contains(&second),
        "{}",
        shown(&late)
    );

    cancel(&world, &run, &attempt, "cancel");
    let state = world.state(&run);
    let pending = state.decisions.last().unwrap();
    let represented = decide(
        &world,
        &run,
        pending.id(),
        pending.digest(),
        1,
        "after-cancel",
    );
    assert!(
        matches!(
            represented.disposition,
            Disposition::DecisionRepresented {
                replacement: None,
                ..
            }
        ),
        "{}",
        shown(&represented)
    );
    assert!(world.state(&run).attempts[0].disposition == AttemptState::Retired);
}

#[test]
fn a_task_revision_withdraws_a_launch_that_has_not_started() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    let handoff = world.supervisor.0.borrow()[0].2.clone();
    let revised = revise_task(&world, &run, "revise", "export totals first");
    assert!(
        matches!(
            revised.disposition,
            Disposition::TaskRevised { decision: None, .. }
        ),
        "{}",
        shown(&revised)
    );
    supervise(
        world.context(),
        &run,
        &attempt,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();
    assert_eq!(world.receipt(&run).outcome, Outcome::TaskRevisedBeforeStart);
}

#[test]
fn a_task_revision_needs_the_local_operator() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let unconfirmed = world.send(
        Request::Submit {
            schema_version: 1,
            run_id: Some(run.clone()),
            request_id: "agent".into(),
            expected_revision: Some(world.revision(&run)),
            input: Input::ReviseTask {
                outcome: "anything".into(),
                criteria: Vec::new(),
                reason: "agent".into(),
            },
        },
        None,
    );
    assert!(matches!(unconfirmed.disposition, Disposition::Rejected(_)));
    revise_task(&world, &run, "revise", "export totals first");
    assert!(matches!(
        revise_task(&world, &run, "same", "export totals first").disposition,
        Disposition::Unchanged(_)
    ));
}

#[derive(Default)]
struct Payloads(RefCell<BTreeMap<String, Vec<u8>>>);

impl ArtifactStore for Payloads {
    fn put(&self, digest: &str, bytes: &[u8]) -> Result<()> {
        self.0.borrow_mut().insert(digest.into(), bytes.to_vec());
        Ok(())
    }
    fn get(&self, digest: &str, _: usize) -> Result<Option<Vec<u8>>> {
        Ok(self.0.borrow().get(digest).cloned())
    }
    fn remove(&self, digest: &str) -> Result<()> {
        self.0.borrow_mut().remove(digest);
        Ok(())
    }
}

/// Containers by attempt name; records each removal.
struct Runtime {
    identity: &'static str,
    containers: RefCell<Vec<(String, Container)>>,
    removed: RefCell<Vec<String>>,
}

impl Runtime {
    fn new(identity: &'static str) -> Self {
        Self {
            identity,
            containers: RefCell::default(),
            removed: RefCell::default(),
        }
    }

    fn holds(&self, attempt: &str, id: &str, label: Option<&str>) {
        self.containers.borrow_mut().push((
            attempt.into(),
            Container {
                id: id.into(),
                attempt: label.map(Into::into),
            },
        ));
    }
}

impl ContainerRuntime for Runtime {
    fn identity(&self) -> String {
        self.identity.into()
    }
    fn named_for(&self, attempt: &str) -> Result<Vec<Container>> {
        Ok(self
            .containers
            .borrow()
            .iter()
            .filter(|(name, _)| name == attempt)
            .map(|(_, container)| container.clone())
            .collect())
    }
    fn remove(&self, id: &str) -> Result<()> {
        self.removed.borrow_mut().push(id.into());
        self.containers
            .borrow_mut()
            .retain(|(_, container)| container.id != id);
        Ok(())
    }
}

struct Decline;

impl Operator for Decline {
    fn require_available(&self) -> Result<()> {
        Ok(())
    }
    fn confirm(&self, _: &str, _: &str) -> Result<bool> {
        Ok(false)
    }
}

fn archival<'a>(
    world: &'a World,
    payloads: &'a Payloads,
    runtime: Option<&'a dyn ContainerRuntime>,
) -> Archival<'a> {
    Archival {
        store: &world.store,
        artifacts: payloads,
        clock: &world.clock,
        runtime,
        stager: &world.stager,
    }
}

#[test]
fn archive_removes_the_owned_container_and_preserves_a_replacement() {
    let world = World::new(Backend {
        keeps: true,
        ..Backend::default()
    });
    let (run, attempt) = world.approved_attempt();
    finish(&world, &run, &attempt);
    let runtime = Runtime::new("memory");
    runtime.holds(&attempt, "execution-1", Some(&attempt));
    runtime.holds(&attempt, "replacement", Some(&attempt));
    let payloads = Payloads::default();
    world.set_clock(5_000);

    let report = archive_run(archival(&world, &payloads, Some(&runtime)), &Confirm, &run).unwrap();

    assert_eq!(*runtime.removed.borrow(), ["execution-1"]);
    let [cleanup] = report.cleanups.as_slice() else {
        panic!("one cleanup per execution");
    };
    assert_eq!(cleanup.disposition, CleanupDisposition::Removed);
    assert_eq!(cleanup.preserved, ["replacement"]);
    assert_eq!(
        (cleanup.runtime.as_str(), cleanup.owner.as_str()),
        ("memory", "memory")
    );
    assert_eq!(report.archived_ms, 5_000);
    let state = world.state(&run);
    assert_eq!(report.archived_revision, state.revision.to_string());
    let record = &report.artifacts[0];
    assert_eq!(record.role, Role::RunRecord);
    let shown = show_artifact(&world.store, &payloads, &record.digest).unwrap();
    assert_eq!(shown.availability, Availability::Available);
    assert_eq!(shown.references.len(), 1);
    let archived: Run = serde_json::from_str(shown.content.as_deref().unwrap()).unwrap();
    assert_eq!(archived.revision + 1, state.revision);

    let again = archive_run(archival(&world, &payloads, Some(&runtime)), &Confirm, &run);
    assert!(again.unwrap_err().to_string().contains("was archived"));
    let late = serde_json::to_vec(&Request::Submit {
        schema_version: 1,
        run_id: Some(run.clone()),
        request_id: "late".into(),
        expected_revision: Some(state.revision.to_string()),
        input: Input::Reserve {
            verifier: "unit".into(),
            subject: "main".into(),
            input: None,
            probe: false,
            selection: Vec::new(),
        },
    })
    .unwrap();
    let Err(refused) = respond(world.context(), &late, None) else {
        panic!("an archived run accepted a change");
    };
    assert!(refused.to_string().contains("read-only"));
    assert_eq!(world.state(&run).revision, state.revision);

    let status = status_of(&world, &run);
    assert_eq!(status["status"], "archived");
    assert_eq!(status["next_action"]["action"], "archived");
    assert_eq!(
        status["next_action"]["revision"],
        state.revision.to_string()
    );
    let report = continued(&world, &run, 5, None);
    assert_eq!(report["stop"]["reason"], "archived");
    assert!(steps(&report).is_empty());
}

#[test]
fn a_container_without_the_owned_identity_is_absent_and_kept() {
    let world = World::new(Backend {
        keeps: true,
        ..Backend::default()
    });
    let (run, attempt) = world.approved_attempt();
    finish(&world, &run, &attempt);
    let runtime = Runtime::new("memory");
    runtime.holds(&attempt, "execution-1", Some("someone-else"));
    let payloads = Payloads::default();

    let report = archive_run(archival(&world, &payloads, Some(&runtime)), &Confirm, &run).unwrap();

    assert!(runtime.removed.borrow().is_empty());
    assert_eq!(report.cleanups[0].disposition, CleanupDisposition::Absent);
    assert_eq!(report.cleanups[0].preserved, ["execution-1"]);
}

#[test]
fn archive_refuses_unsettled_foreign_or_unnamed_runtimes_and_declines() {
    let world = World::new(Backend {
        keeps: true,
        ..Backend::default()
    });
    let (run, attempt) = world.approved_attempt();
    let payloads = Payloads::default();
    let memory = Runtime::new("memory");
    let unsettled = archive_run(archival(&world, &payloads, Some(&memory)), &Confirm, &run);
    assert!(
        unsettled
            .unwrap_err()
            .to_string()
            .contains("has not settled")
    );

    finish(&world, &run, &attempt);
    let missing = archive_run(archival(&world, &payloads, None), &Confirm, &run);
    assert!(
        missing
            .unwrap_err()
            .to_string()
            .contains("--container-client")
    );
    let foreign = Runtime::new("elsewhere");
    let refused = archive_run(archival(&world, &payloads, Some(&foreign)), &Confirm, &run);
    assert!(refused.unwrap_err().to_string().contains("ran on memory"));
    let declined = archive_run(archival(&world, &payloads, Some(&memory)), &Decline, &run);
    assert!(declined.unwrap_err().to_string().contains("declined"));

    assert!(world.store.0.borrow().archives.is_empty());
    assert!(payloads.0.borrow().is_empty());
    assert!(memory.removed.borrow().is_empty());
}

#[test]
fn recovery_discharges_the_obligation_launch_recorded() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    let [obligation] = world
        .store
        .0
        .borrow()
        .obligations
        .clone()
        .try_into()
        .unwrap();
    assert_eq!(obligation.attempt_id, attempt);
    assert_eq!(obligation.resource.as_deref(), Some("execution-1"));
    assert_eq!(obligation.snapshot.as_deref(), Some("/snapshot"));
    assert_eq!(obligation.recorded_ms, 1_000);
    let open = status_of(&world, &run);
    assert_eq!(open["undischarged_cleanups"][0]["resource"], "execution-1");

    let handoff = world.supervisor.0.borrow()[0].2.clone();
    supervise(
        world.context(),
        &run,
        &attempt,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();
    assert!(
        status_of(&world, &run)
            .get("undischarged_cleanups")
            .is_none()
    );
    let payloads = Payloads::default();
    let report = archive_run(archival(&world, &payloads, None), &Confirm, &run).unwrap();
    let [cleanup] = report.cleanups.as_slice() else {
        panic!("recovery recorded one cleanup");
    };
    assert_eq!(cleanup.disposition, CleanupDisposition::Removed);
    assert_eq!(cleanup.snapshot.as_deref(), Some("/snapshot"));
    assert_eq!(world.stager.discarded.borrow().len(), 1);
}

#[test]
fn archive_settles_an_open_obligation_and_discards_its_snapshot() {
    let world = World::new(Backend {
        keeps: true,
        ..Backend::default()
    });
    let (run, attempt) = world.approved_attempt();
    finish(&world, &run, &attempt);
    assert!(world.stager.discarded.borrow().is_empty());
    let status = status_of(&world, &run);
    assert_eq!(status["undischarged_cleanups"][0]["attempt_id"], attempt);
    let runtime = Runtime::new("memory");
    runtime.holds(&attempt, "execution-1", Some(&attempt));
    let payloads = Payloads::default();

    let report = archive_run(archival(&world, &payloads, Some(&runtime)), &Confirm, &run).unwrap();

    assert_eq!(*runtime.removed.borrow(), ["execution-1"]);
    assert_eq!(report.cleanups[0].snapshot.as_deref(), Some("/snapshot"));
    assert_eq!(
        *world.stager.discarded.borrow(),
        [PathBuf::from("/snapshot")]
    );
    assert!(
        status_of(&world, &run)
            .get("undischarged_cleanups")
            .is_none()
    );
}

#[test]
fn archive_settles_a_failed_preparation_by_its_label() {
    let world = World::new(Backend {
        refuses_create: true,
        ..Backend::default()
    });
    let (run, attempt) = world.approved_attempt();
    world.launch(&run, &attempt, Some(world.executor()));
    let status = status_of(&world, &run);
    let open = &status["undischarged_cleanups"][0];
    assert!(open.get("resource").is_none());
    assert_eq!(open["snapshot"], "/snapshot");
    let payloads = Payloads::default();
    let missing = archive_run(archival(&world, &payloads, None), &Confirm, &run);
    assert!(
        missing
            .unwrap_err()
            .to_string()
            .contains("--container-client")
    );
    let runtime = Runtime::new("memory");
    runtime.holds(&attempt, "partial", Some(&attempt));
    runtime.holds(&attempt, "foreign", Some("someone-else"));

    let report = archive_run(archival(&world, &payloads, Some(&runtime)), &Confirm, &run).unwrap();

    assert_eq!(*runtime.removed.borrow(), ["partial"]);
    let [cleanup] = report.cleanups.as_slice() else {
        panic!("one cleanup for the attempt");
    };
    assert_eq!(cleanup.resource, "partial");
    assert_eq!(cleanup.preserved, ["foreign"]);
}

#[test]
fn a_shown_artifact_reports_missing_and_corrupt_payloads() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let payloads = Payloads::default();
    let report = archive_run(archival(&world, &payloads, None), &Confirm, &run).unwrap();
    assert!(report.cleanups.is_empty());
    let digest = report.artifacts[0].digest.clone();

    payloads
        .0
        .borrow_mut()
        .insert(digest.clone(), b"tampered".to_vec());
    let corrupt = show_artifact(&world.store, &payloads, &digest).unwrap();
    assert_eq!(corrupt.availability, Availability::Corrupt);
    assert!(corrupt.content.is_none());
    payloads.0.borrow_mut().clear();
    let missing = show_artifact(&world.store, &payloads, &digest).unwrap();
    assert_eq!(missing.availability, Availability::Missing);

    let unknown = format!("sha256:{}", "0".repeat(64));
    assert!(show_artifact(&world.store, &payloads, &unknown).is_err());
    assert!(show_artifact(&world.store, &payloads, "sha256:short").is_err());
}

const COMMENT: &str = "The export keeps its column order.\n";

/// Draft a comment on the run. Returns (draft id, body digest).
fn drafted(world: &World, run: &str) -> (String, String) {
    let drafted = super::draft_external(
        world.context(),
        run.into(),
        world.revision(run),
        "draft".into(),
        super::TargetKind::PrComment,
        "owner/repo#12".into(),
        COMMENT.into(),
    )
    .unwrap();
    let Disposition::ExternalDrafted { ref draft, .. } = drafted.disposition else {
        panic!("{}", shown(&drafted));
    };
    (draft.draft_id.clone(), draft.body_digest.clone())
}

fn approve_draft(world: &World, run: &str, draft: &str, digest: &str, id: &str) -> Response {
    super::approve_external(
        world.context(),
        &Confirm,
        run.into(),
        id.into(),
        draft.into(),
        digest.into(),
    )
    .unwrap()
}

fn published(world: &World, run: &str, draft: &str, body: &str, id: &str) -> Response {
    super::record_publication(
        world.context(),
        run.into(),
        id.into(),
        draft.into(),
        body.as_bytes(),
        "https://example.test/owner/repo/pull/12#comment-1".into(),
    )
    .unwrap()
}

#[test]
fn an_outward_write_is_drafted_approved_and_recorded_once() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let (draft, digest) = drafted(&world, &run);
    let pending = status_of(&world, &run);
    assert_eq!(pending["pending_external_writes"][0]["state"], "drafted");
    assert_eq!(
        pending["pending_external_writes"][0]["command"]["actor"],
        "operator"
    );

    let early = published(&world, &run, &draft, COMMENT, "early");
    assert!(matches!(early.disposition, Disposition::Rejected(_)));

    let approved = approve_draft(&world, &run, &draft, &digest, "approve");
    assert!(
        matches!(approved.disposition, Disposition::ExternalApproved { .. }),
        "{}",
        shown(&approved)
    );
    let pending = status_of(&world, &run);
    assert_eq!(pending["pending_external_writes"][0]["state"], "approved");
    assert_eq!(
        pending["pending_external_writes"][0]["command"]["argv"][2],
        "record-published"
    );

    let altered = published(&world, &run, &draft, "Something else.\n", "altered");
    assert!(matches!(altered.disposition, Disposition::Rejected(_)));
    let recorded = published(&world, &run, &draft, COMMENT, "publish");
    assert!(
        matches!(recorded.disposition, Disposition::ExternalPublished { .. }),
        "{}",
        shown(&recorded)
    );
    assert_eq!(
        shown(&published(&world, &run, &draft, COMMENT, "publish")),
        shown(&recorded)
    );
    let again = published(&world, &run, &draft, COMMENT, "again");
    assert!(matches!(again.disposition, Disposition::Conflict(_)));
    assert!(
        status_of(&world, &run)
            .get("pending_external_writes")
            .is_none()
    );
}

#[test]
fn only_the_operator_approves_the_drafted_body() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let (draft, digest) = drafted(&world, &run);
    let submitted = world.send(
        Request::Submit {
            schema_version: 1,
            run_id: Some(run.clone()),
            request_id: "self-approve".into(),
            expected_revision: None,
            input: Input::ApproveExternal {
                draft_id: draft.clone(),
                body_digest: digest.clone(),
            },
        },
        None,
    );
    assert!(matches!(submitted.disposition, Disposition::Rejected(_)));

    let other = crate::artifacts::digest(b"another body");
    let stale = approve_draft(&world, &run, &draft, &other, "stale");
    assert!(matches!(stale.disposition, Disposition::Stale(_)));
    assert!(world.state(&run).external_drafts[0].approved_ms.is_none());

    approve_draft(&world, &run, &draft, &digest, "approve");
    let twice = approve_draft(&world, &run, &draft, &digest, "twice");
    assert!(matches!(twice.disposition, Disposition::Conflict(_)));
}

struct Reports(std::result::Result<super::ProviderReview, super::ProviderError>);

impl super::ports::ProviderApprovals for Reports {
    fn review(&self, _: &Path) -> std::result::Result<super::ProviderReview, super::ProviderError> {
        self.0.clone()
    }
}

fn review_of(head: &str) -> super::ProviderReview {
    super::ProviderReview {
        change: "owner/repo#12".into(),
        head: head.into(),
        reviewers: vec!["ana".into()],
        approvals: vec![super::ProviderApproval {
            reviewer: "ana".into(),
            commit: head.into(),
        }],
        base: None,
        head_ref: None,
        base_ref: None,
        draft: false,
        mergeable: None,
        checks: Vec::new(),
        base_checks: Vec::new(),
        threads: Vec::new(),
    }
}

#[test]
fn only_the_provider_reports_approvals() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let head = "1111111111111111111111111111111111111111";
    let submitted = world.send(
        Request::Submit {
            schema_version: 1,
            run_id: Some(run.clone()),
            request_id: "self-approve".into(),
            expected_revision: None,
            input: Input::ObserveApprovals {
                review: review_of(head),
            },
        },
        None,
    );
    assert!(matches!(submitted.disposition, Disposition::Rejected(_)));
    assert!(world.state(&run).provider_approvals.is_empty());

    let observed = super::observe_approvals(
        world.context(),
        &Reports(Ok(review_of(head))),
        run.clone(),
        "observe".into(),
    )
    .unwrap();
    assert!(
        matches!(observed.disposition, Disposition::ApprovalsObserved { .. }),
        "{}",
        shown(&observed)
    );
    assert_eq!(world.state(&run).provider_approvals[0].subject, "tree");
}

#[test]
fn a_provider_that_cannot_report_records_nothing_and_says_why() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let failure = super::ProviderError::new(super::ProviderFailure::Unauthenticated, "no login");
    let response = super::observe_approvals(
        world.context(),
        &Reports(Err(failure)),
        run.clone(),
        "offline".into(),
    )
    .unwrap();
    match response.disposition {
        Disposition::ProviderUnavailable {
            run_id,
            reason,
            detail,
        } => {
            assert_eq!(run_id, run);
            assert_eq!(reason, super::ProviderFailure::Unauthenticated);
            assert_eq!(detail, "no login");
        }
        _ => panic!("{}", shown(&response)),
    }
    assert!(world.state(&run).provider_approvals.is_empty());
}

const TOKEN: &str = "ghp_0123456789abcdefABCDEF0123456789abcd";

#[test]
fn a_receipt_keeps_command_output_with_secrets_redacted() {
    let world = World::new(Backend {
        exit: RefCell::new(Some((0, format!("pushed with {TOKEN}\n")))),
        ..Backend::default()
    });
    let (run, attempt) = world.approved_attempt();
    finish(&world, &run, &attempt);
    let receipt = world.receipt(&run);
    let stdout = receipt.exit().unwrap().stdout.clone().unwrap();
    assert_eq!(stdout.text, "pushed with [redacted:github_token]\n");
    assert_eq!(
        stdout.redactions,
        [crate::redact::Redaction {
            kind: crate::redact::SecretKind::GithubToken,
            count: 1,
        }]
    );
}

#[test]
fn a_draft_carrying_a_secret_is_refused_and_not_kept() {
    let world = World::new(Backend::default());
    let run = world.opened(Vec::new(), Vec::new());
    let refused = super::draft_external(
        world.context(),
        run.clone(),
        world.revision(&run),
        "draft".into(),
        super::TargetKind::PrComment,
        "owner/repo#12".into(),
        format!("Use {TOKEN} to push.\n"),
    )
    .unwrap();
    let shown = shown(&refused);
    assert!(
        matches!(refused.disposition, Disposition::Rejected(_)),
        "{shown}"
    );
    assert!(
        shown.contains("github_token") && !shown.contains(TOKEN),
        "{shown}"
    );
    assert!(world.state(&run).external_drafts.is_empty());
    // The refused request was not logged: its id is still free.
    drafted(&world, &run);
}

mod chat_approval_cycle {
    use super::*;
    use crate::coordinator::{
        ChatApproval, ChatOperator, ChatState, Reply, answer, ports::Operator,
        settle_chat_approvals,
    };

    fn pending(store: &MemoryStore) -> ChatApproval {
        let all = store.read().unwrap().chat_approvals().unwrap();
        all.into_iter().next().expect("a request was stored")
    }

    fn ask(store: &MemoryStore, clock: &FakeClock) -> (Result<bool>, Vec<ChatApproval>) {
        let known = store.read().unwrap().chat_approvals().unwrap();
        let operator = ChatOperator::new(known, "/r".into(), "t".into(), None, clock);
        let outcome = operator.confirm("Admit publishing.\nRun: r", "publish");
        settle_chat_approvals(store, clock, &operator.changes()).unwrap();
        (outcome, store.read().unwrap().chat_approvals().unwrap())
    }

    fn said(verdict: crate::coordinator::HookVerdict) -> String {
        match verdict {
            crate::coordinator::HookVerdict::Advise(text) => text,
            other => panic!("expected advice, got {other:?}"),
        }
    }

    #[test]
    fn a_request_is_stored_answered_by_the_user_used_once_and_then_asked_again() {
        let store = MemoryStore::default();
        let clock = FakeClock(Cell::new(1_000));
        let (first, held) = ask(&store, &clock);
        assert!(first.is_err());
        let request = pending(&store);
        assert_eq!((held.len(), request.state), (1, ChatState::Pending));

        // Nothing but the user's reply moves it: not a second command, not a long wait.
        let (again, held) = ask(&store, &clock);
        assert!(again.is_err());
        assert_eq!(held, vec![request.clone()]);

        let reply = Reply::Questions(vec![(
            format!("{} {}", request.id, request.summary),
            format!("Approve {}", request.id),
        )]);
        clock.0.set(2_000);
        let text = said(answer(&store, &clock, &reply).unwrap());
        assert!(
            text.contains(&request.id) && text.contains("approval"),
            "{text}"
        );
        let approved = pending(&store);
        assert_eq!(approved.state, ChatState::Approved);
        assert_eq!(approved.channel.as_deref(), Some("question"));
        assert_eq!(approved.decided_ms, Some(2_000));

        clock.0.set(3_000);
        let (used, held) = ask(&store, &clock);
        assert!(used.unwrap());
        assert_eq!(
            (held[0].state, held[0].used_ms),
            (ChatState::Used, Some(3_000))
        );

        clock.0.set(4_000);
        let (reused, held) = ask(&store, &clock);
        assert!(reused.is_err(), "an approval is used once");
        assert_eq!(held.len(), 2);
        assert_ne!(held[1].id, request.id);
    }

    #[test]
    fn a_refusal_is_recorded_and_reported_to_the_next_command_once() {
        let store = MemoryStore::default();
        let clock = FakeClock(Cell::new(1_000));
        assert!(ask(&store, &clock).0.is_err());
        let request = pending(&store);
        let reply = Reply::Message(format!("deny {}", request.id));
        let text = said(answer(&store, &clock, &reply).unwrap());
        assert!(text.contains("refusal"), "{text}");
        assert_eq!(pending(&store).state, ChatState::Refused);
        let (declined, held) = ask(&store, &clock);
        assert!(!declined.unwrap());
        assert_eq!(held[0].state, ChatState::Closed);
    }

    #[test]
    fn replies_that_do_not_answer_a_request_change_nothing_and_say_nothing() {
        let store = MemoryStore::default();
        let clock = FakeClock(Cell::new(1_000));
        assert!(ask(&store, &clock).0.is_err());
        let request = pending(&store);
        for reply in [
            Reply::Message("looks fine, go ahead".into()),
            Reply::Message("approve".into()),
            Reply::Questions(vec![("Which color?".into(), "Blue".into())]),
        ] {
            let verdict = answer(&store, &clock, &reply).unwrap();
            assert_eq!(verdict, crate::coordinator::HookVerdict::Allow);
            assert_eq!(pending(&store), request);
        }
    }

    #[test]
    fn an_answer_after_thirty_minutes_does_not_approve() {
        let store = MemoryStore::default();
        let clock = FakeClock(Cell::new(0));
        assert!(ask(&store, &clock).0.is_err());
        let request = pending(&store);
        clock.0.set(crate::coordinator::APPROVAL_LIFETIME_MS);
        let reply = Reply::Message(format!("approve {}", request.id));
        let text = said(answer(&store, &clock, &reply).unwrap());
        assert!(text.contains("expired"), "{text}");
        assert_eq!(pending(&store).state, ChatState::Pending);
    }
}

mod egress_gate {
    use super::*;
    use crate::coordinator::{HookEvent, HookVerdict, Observed, Observer, Reply, answer};
    use crate::egress::ledger::{LedgerStore, Segment};
    use crate::egress::scan::{Content, FileAdds, Seeds, Unit};
    use crate::egress::{
        Basis, Edge, EgressPolicy, Outcome, PushPlan, PushSpec, Raw, Scanner, ledger,
    };
    use crate::redact::RedactPolicy;

    /// A machine with no repository at all: every run is bound by its path.
    struct Nowhere;

    impl RepositoryProvider for Nowhere {
        fn open(&self, _: &Path) -> Result<Box<dyn RepositoryView>> {
            Err("no repository".into())
        }
    }

    fn token() -> String {
        format!("{}{}", "ghp_", "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6")
    }

    #[derive(Default)]
    struct Memory {
        segments: RefCell<Vec<Segment>>,
        anchor: RefCell<Option<ledger::Anchor>>,
        broken: Cell<bool>,
    }

    impl LedgerStore for Memory {
        fn segments(&self) -> Result<Vec<Segment>> {
            Ok(self.segments.borrow().clone())
        }
        fn append(&self, index: u32, prev: &str, line: &str) -> Result<()> {
            if self.broken.get() {
                return Err("disk full".into());
            }
            let mut segments = self.segments.borrow_mut();
            match segments.iter_mut().find(|segment| segment.index == index) {
                Some(segment) => segment.lines.push(line.to_owned()),
                None => segments.push(Segment {
                    index,
                    prev: prev.to_owned(),
                    lines: vec![line.to_owned()],
                }),
            }
            Ok(())
        }
        fn remove(&self, _: u32) -> Result<()> {
            Ok(())
        }
        fn anchor(&self) -> Result<Option<ledger::Anchor>> {
            Ok(self.anchor.borrow().clone())
        }
        fn set_anchor(&self, anchor: &ledger::Anchor) -> Result<()> {
            *self.anchor.borrow_mut() = Some(anchor.clone());
            Ok(())
        }
    }

    #[derive(Default)]
    struct Fake {
        content: RefCell<Content>,
        ledger: Memory,
        /// The commits a push updates, when it is more than one.
        tips: Vec<&'static str>,
        /// A scanner the operator declared, and the tip it finds a secret on.
        scanner: Option<(Scanner, &'static str)>,
        scanned: RefCell<Vec<String>>,
    }

    impl Edge for Fake {
        fn model_clis(&self) -> Vec<String> {
            vec!["tool-a".into()]
        }
        fn environment(&self) -> Vec<(String, String)> {
            vec![("DEPLOY_TOKEN".into(), "plain-value-0042".into())]
        }
        fn operator(&self) -> (EgressPolicy, RedactPolicy) {
            let egress = EgressPolicy {
                scanners: self
                    .scanner
                    .iter()
                    .map(|(scanner, _)| scanner.clone())
                    .collect(),
                ..EgressPolicy::default()
            };
            (egress, RedactPolicy::default())
        }
        fn project(&self, _: &Path) -> Option<String> {
            None
        }
        fn plan_push(&self, _: &Path, _: &PushSpec) -> Result<Option<PushPlan>> {
            Ok(Some(PushPlan {
                root: "/r".into(),
                destination: "origin/main".into(),
                refs: if self.tips.is_empty() {
                    vec!["t"]
                } else {
                    self.tips.clone()
                }
                .into_iter()
                .map(str::to_owned)
                .collect(),
                basis: Basis::Range { base: "b".into() },
                content: self.content.borrow().clone(),
                changed: vec!["a.txt".into()],
            }))
        }
        fn scan(&self, _: &Scanner, _: &PushPlan, tip: &str, _: &Seeds) -> Result<Outcome> {
            let Some((_, flagged)) = &self.scanner else {
                return Err("no scanner here".into());
            };
            self.scanned.borrow_mut().push(tip.to_owned());
            Ok(Outcome {
                qualified: true,
                findings: if tip == *flagged {
                    vec![Raw {
                        rule: "stub-rule".into(),
                        path: Some("a.txt".into()),
                        line: Some(2),
                    }]
                } else {
                    Vec::new()
                },
                note: String::new(),
            })
        }
        fn read_files(&self, _: &Path, _: &[String]) -> Vec<(String, String)> {
            Vec::new()
        }
        fn entropy(&self) -> String {
            "e".into()
        }
        fn ledger(&self) -> &dyn LedgerStore {
            &self.ledger
        }
    }

    fn file(text: &str) -> Content {
        Content {
            units: vec![Unit::File(FileAdds {
                commit: Some("0123456789ab".into()),
                path: "a.txt".into(),
                lines: vec![(1, "x".into()), (2, text.into())],
            })],
        }
    }

    fn gate(
        store: &MemoryStore,
        edge: &Fake,
        clock: &FakeClock,
        event: &HookEvent,
    ) -> Option<HookVerdict> {
        let working_tree = |_: &Path| None;
        let skills = || None;
        let observer = Observer {
            clock,
            session: Some("s1"),
            call: None,
            working_tree: &working_tree,
            shipped_skills: &skills,
            answers: true,
            agent: None,
            model: None,
            runner: &Options,
            store_path: None,
            conflicts: &|_| Vec::new(),
            transcript: &|| None,
            reads: false,
            egress: Some(edge),
        };
        crate::coordinator::egress_gate(store, &Nowhere, &observer, Path::new("/r"), event).unwrap()
    }

    fn denial(verdict: Option<HookVerdict>) -> String {
        match verdict {
            Some(HookVerdict::Block(reason)) => reason,
            other => panic!("expected a denial, got {other:?}"),
        }
    }

    fn id_of(reason: &str) -> String {
        let at = reason.find("Request ap-").unwrap() + "Request ".len();
        reason[at..at + 11].to_owned()
    }

    fn push() -> HookEvent {
        HookEvent::Shell {
            command: "git push origin main".into(),
        }
    }

    #[test]
    fn an_override_covers_that_content_hash_once_and_an_edit_is_scanned_again() {
        let store = MemoryStore::default();
        let clock = FakeClock(Cell::new(1_000));
        let secret = token();
        let edge = Fake {
            content: RefCell::new(file(&format!("key = {secret}"))),
            ledger: Memory::default(),
            ..Fake::default()
        };
        let reason = denial(gate(&store, &edge, &clock, &push()));
        assert!(
            reason.contains("github_token at a.txt:2 (commit 01234567)"),
            "{reason}"
        );
        assert!(!reason.contains(&secret));
        assert!(edge.ledger.segments().unwrap().is_empty());
        let (hash, _) = edge.content.borrow().digest();
        assert!(reason.contains(&hash), "the request names the content hash");
        let request = id_of(&reason);

        // Words that are not the user's exact answer release nothing.
        let verdict = answer(&store, &clock, &Reply::Message(format!("sure {request}"))).unwrap();
        assert!(matches!(verdict, HookVerdict::Advise(_)));
        denial(gate(&store, &edge, &clock, &push()));

        answer(
            &store,
            &clock,
            &Reply::Message(format!("approve {request}")),
        )
        .unwrap();
        assert_eq!(gate(&store, &edge, &clock, &push()), None);
        let entries = ledger::list(&edge.ledger.segments().unwrap(), None, None);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].sha256, hash);
        let released = entries[0].released.clone().unwrap();
        assert_eq!(released.approval, request);
        assert_eq!(
            released.findings,
            ["github_token at a.txt:2 (commit 01234567)"]
        );

        // Once: the same send is held again, under a new request.
        clock.0.set(2_000);
        let again = denial(gate(&store, &edge, &clock, &push()));
        assert_ne!(id_of(&again), request);

        // Approved, then the content is edited: the approval does not cover it.
        answer(
            &store,
            &clock,
            &Reply::Message(format!("approve {}", id_of(&again))),
        )
        .unwrap();
        clock.0.set(3_000);
        *edge.content.borrow_mut() = file(&format!("key = {secret} # changed"));
        let edited = denial(gate(&store, &edge, &clock, &push()));
        assert_ne!(id_of(&edited), id_of(&again));
        assert!(
            ledger::verify(
                &edge.ledger.segments().unwrap(),
                edge.ledger.anchor.borrow().as_ref()
            )
            .is_ok()
        );
    }

    #[test]
    fn a_push_of_two_refs_is_scanned_on_each_and_a_finding_on_the_second_holds_it() {
        let store = MemoryStore::default();
        let clock = FakeClock(Cell::new(1_000));
        let scanner = Scanner {
            name: "stub".into(),
            command: vec!["stub".into()],
            sarif: "-".into(),
            config: None,
        };
        let edge = Fake {
            content: RefCell::new(file("nothing here")),
            tips: vec!["first", "second"],
            scanner: Some((scanner, "second")),
            ..Fake::default()
        };
        let reason = denial(gate(&store, &edge, &clock, &push()));
        assert!(
            reason.contains("scanner:stub:stub-rule at a.txt:2"),
            "{reason}"
        );
        assert_eq!(*edge.scanned.borrow(), ["first", "second"]);
        assert!(edge.ledger.segments().unwrap().is_empty());
    }

    #[test]
    fn a_clean_send_is_recorded_and_a_ledger_that_cannot_record_holds_it() {
        let store = MemoryStore::default();
        let clock = FakeClock(Cell::new(5_000));
        let edge = Fake {
            content: RefCell::new(file("nothing here")),
            ledger: Memory::default(),
            ..Fake::default()
        };
        assert_eq!(gate(&store, &edge, &clock, &push()), None);
        let entries = ledger::list(&edge.ledger.segments().unwrap(), None, None);
        assert_eq!(
            (entries[0].sink.as_str(), entries[0].destination.as_str()),
            ("push", "origin/main")
        );
        assert_eq!(entries[0].session.as_deref(), Some("s1"));
        edge.ledger.broken.set(true);
        let reason = denial(gate(&store, &edge, &clock, &push()));
        assert!(reason.contains("egress ledger"), "{reason}");
        // Events that are no send are not looked at.
        let edit = HookEvent::Edit { paths: Vec::new() };
        assert_eq!(gate(&store, &edge, &clock, &edit), None);
    }

    #[test]
    fn a_subagent_prompt_is_scanned_on_every_host_and_environment_values_are_secrets() {
        let store = MemoryStore::default();
        let clock = FakeClock(Cell::new(1_000));
        let edge = Fake {
            content: RefCell::new(file("x")),
            ledger: Memory::default(),
            ..Fake::default()
        };
        let launch = |prompt: &str| {
            HookEvent::Observe(Observed::Delegate {
                subagent_type: Some("reviewer".into()),
                description: "look".into(),
                model: Some("sonnet".into()),
                prompt: Some(prompt.into()),
            })
        };
        let reason = denial(gate(
            &store,
            &edge,
            &clock,
            &launch(&format!("use {}", token())),
        ));
        assert!(
            reason.contains("github_token at prompt, offset 4"),
            "{reason}"
        );
        assert!(reason.contains("agent reviewer (sonnet)"));
        let reason = denial(gate(
            &store,
            &edge,
            &clock,
            &launch("the value plain-value-0042 here"),
        ));
        assert!(
            reason.contains("env_value at prompt, offset 10"),
            "{reason}"
        );
        assert_eq!(gate(&store, &edge, &clock, &launch("review src/")), None);
        let entries = ledger::list(&edge.ledger.segments().unwrap(), None, None);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].destination, "agent reviewer (sonnet)");
        // A launch with no prompt in its payload sends nothing the edge can read.
        let bare = HookEvent::Observe(Observed::Delegate {
            subagent_type: None,
            description: String::new(),
            model: None,
            prompt: None,
        });
        assert_eq!(gate(&store, &edge, &clock, &bare), None);
    }
}

mod stop_holds {
    use super::*;
    use crate::coordinator::{HookEvent, HookVerdict, Observer, hook};

    /// The host's stop in `session`, from `agent` when a delegated agent stops,
    /// with the working tree `tree` (`None` when it cannot be read).
    fn stop(
        world: &World,
        session: &str,
        tree: Option<&'static str>,
        agent: Option<&str>,
    ) -> HookVerdict {
        let working_tree = move |_: &Path| tree.map(str::to_owned);
        let observer = Observer {
            clock: &world.clock,
            session: Some(session),
            call: None,
            working_tree: &working_tree,
            shipped_skills: &|| None,
            answers: false,
            agent,
            model: None,
            runner: &Options,
            store_path: None,
            conflicts: &|_| Vec::new(),
            transcript: &|| None,
            reads: false,
            egress: None,
        };
        let event = HookEvent::Stop {
            active: false,
            delegated: agent.is_some(),
            reply: None,
        };
        hook(
            &world.store,
            &world.repositories,
            &Options,
            None,
            Path::new(ROOT),
            &event,
            &observer,
        )
        .unwrap()
    }

    fn blocked(verdict: HookVerdict) -> String {
        match verdict {
            HookVerdict::Block(reason) => reason,
            other => panic!("expected a hold, got {other:?}"),
        }
    }

    fn released(verdict: HookVerdict) -> String {
        match verdict {
            HookVerdict::Release(said) => said,
            other => panic!("expected a release, got {other:?}"),
        }
    }

    #[test]
    fn a_step_that_continue_reported_repeated_releases_the_stop_instead_of_holding_it() {
        let world = World::with_policy(Backend::default(), &delivering_policy());
        world.backend.running.set(true);
        let (run, _) = world.approved_attempt();
        // Before anything was tried the step is the agent's to take.
        assert!(blocked(stop(&world, "before", Some("t1"), None)).contains(&run));
        let report = continued(&world, &run, 8, Some(world.executor()));
        assert_eq!(report["stop"]["reason"], "repeated");
        assert_eq!(report["next_action"]["action"], "reconcile_attempt");
        // Now it is not: nothing the agent runs moves it, and it is told so once.
        let said = released(stop(&world, "after", Some("t1"), None));
        assert!(said.contains("repeated") && said.contains(&run), "{said}");
        assert!(!said.to_lowercase().contains("operator"), "{said}");
        assert_eq!(stop(&world, "after", Some("t1"), None), HookVerdict::Allow);
    }

    #[test]
    fn a_hold_blocks_once_and_releases_once_even_when_the_tree_cannot_be_read() {
        let world = World::with_policy(Backend::default(), &delivering_policy());
        world.backend.running.set(true);
        world.approved_attempt();
        for tree in [Some("t1"), None] {
            let first = blocked(stop(&world, "s", tree, None));
            assert!(first.contains("unmet delivery gates"), "{first}");
            let again = released(stop(&world, "s", tree, None));
            assert!(again.contains("unchanged since the last hold"), "{again}");
            assert_eq!(stop(&world, "s", tree, None), HookVerdict::Allow);
        }
    }

    #[test]
    fn a_step_that_is_the_users_releases_the_stop_with_a_question_for_the_chat() {
        let world = World::with_policy(Backend::default(), &delivering_policy());
        let run = world.opened(Vec::new(), Vec::new());
        let reserved = world.reserve(&run, "reserve", "unit");
        assert!(matches!(reserved.disposition, Disposition::Reserved(_)));
        assert_eq!(
            status_of(&world, &run)["next_action"]["action"],
            "await_approval"
        );
        let said = released(stop(&world, "s", Some("t1"), None));
        assert!(said.contains("Ask the user in the chat"), "{said}");
        assert!(said.contains("haydn approve"), "{said}");
        assert!(!said.to_lowercase().contains("operator"), "{said}");
        assert_eq!(stop(&world, "s", Some("t1"), None), HookVerdict::Allow);
    }

    #[test]
    fn the_same_requirement_with_a_new_reason_is_a_new_hold() {
        use crate::coordinator::hook::hold_key;
        use crate::detect::{
            Acts, Binding, Decision, Detector, Event, Hold, Observation, Situation, delivery_hold,
        };
        let key = |reason| hold_key("deliver", [("criterion:C1", reason)].into_iter());
        assert_eq!(key("report_unqualified"), key("report_unqualified"));
        assert_ne!(key("report_unqualified"), key("report_debt"));
        // Held for the first reason, the stop is held again for the second.
        let situation = Situation {
            repo: Some(ROOT.into()),
            tree: Some("t1".into()),
            binding: Binding::None,
        };
        let hold = |reason| Hold {
            run: "r".into(),
            next: key(reason),
            summary: String::new(),
            step: String::new(),
            reason: reason.into(),
            acts: Acts::Agent,
        };
        let first = delivery_hold(&situation, &[], &hold("report_unqualified"));
        let told = [Event {
            observation: Observation::Decision {
                detector: Detector::DeliveryHold,
                scope: first.scope.clone(),
            },
            repo: None,
            tree: None,
            at_ms: 0,
        }];
        assert!(matches!(
            delivery_hold(&situation, &told, &hold("report_unqualified")).decision,
            Decision::Release(_)
        ));
        assert!(matches!(
            delivery_hold(&situation, &told, &hold("report_debt")).decision,
            Decision::BlockOnce(_)
        ));
    }

    #[test]
    fn a_delegated_agent_is_never_held_by_the_runs_gates() {
        let world = World::with_policy(Backend::default(), &delivering_policy());
        world.backend.running.set(true);
        world.approved_attempt();
        assert!(matches!(
            stop(&world, "s", Some("t1"), None),
            HookVerdict::Block(_)
        ));
        for _ in 0..2 {
            assert_eq!(
                stop(&world, "s", Some("t1"), Some("reader")),
                HookVerdict::Allow
            );
        }
        // The caller's own hold was not spent by the agent's stop, and is still once.
        assert!(matches!(
            stop(&world, "s", Some("t1"), None),
            HookVerdict::Release(_)
        ));
    }
}
