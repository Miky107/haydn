//! Drives the coordinator through its ports only: an in-memory store, tree, and execution backend.
//! No git, container runtime, database, clock, or randomness takes part.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde_json::{Value, json};

use super::ports::{
    ExecutionBackend, Executor, Ids, LaunchError, Observation, Operator, Records, RunContext,
    RunStore, Snapshot, SnapshotStager, Supervisor, Transaction,
};
use super::{approve, respond, supervise};
use crate::Result;
use crate::analysis::ports::SnapshotReader;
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
    events: Vec<String>,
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
}

impl Transaction for Session {
    fn save_run(&self, id: &str, _: i64, event: &str, state: &str) -> Result<()> {
        let mut tables = self.tables.borrow_mut();
        tables.runs.insert(id.into(), state.into());
        tables.events.push(event.into());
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
            POLICY => POLICY_TEXT,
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
    calls: RefCell<Vec<String>>,
}

impl ExecutionBackend for Backend {
    fn identity(&self) -> String {
        "memory".into()
    }
    fn create(&self, attempt: &str, snapshot: &Path, argv: &[String]) -> Result<String> {
        self.calls.borrow_mut().push(format!(
            "create {attempt} {} {}",
            snapshot.display(),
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
        Ok(Observation::Exited {
            source: "memory",
            exit_code: if self.exceeds_deadline { 137 } else { 0 },
            logs: None,
        })
    }
    fn remove(&self, id: &str) -> Result<()> {
        self.calls.borrow_mut().push(format!("remove {id}"));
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
}

impl World {
    fn new(backend: Backend) -> Self {
        Self {
            store: MemoryStore::default(),
            repositories: Repositories(Rc::new(Tree {
                materialized: RefCell::default(),
            })),
            ids: Sequence(Cell::new(0)),
            backend,
            stager: Stager::default(),
            supervisor: Handoffs::default(),
        }
    }

    fn context(&self) -> RunContext<'_> {
        RunContext {
            store: &self.store,
            repositories: &self.repositories,
            ids: &self.ids,
        }
    }

    fn executor(&self) -> Executor<'_> {
        Executor {
            backend: &self.backend,
            stager: &self.stager,
            supervisor: &self.supervisor,
        }
    }

    fn send(&self, request: Value, executor: Option<Executor<'_>>) -> Value {
        respond(self.context(), request.to_string().as_bytes(), executor).unwrap()
    }

    /// Open a run, reserve the declared verifier, and approve it. Returns (run, attempt).
    fn approved_attempt(&self) -> (String, String) {
        let opened = self.send(
            json!({"schema_version": 1, "operation": "submit", "run_id": null,
                "request_id": "open", "expected_revision": null,
                "input": {"kind": "open", "repository": ROOT, "baseline": "main", "policy_ref": "main"}}),
            None,
        );
        assert_eq!(opened["disposition"], "accepted", "{opened}");
        let run = opened["run_id"].as_str().unwrap().to_owned();
        let reserved = self.send(
            json!({"schema_version": 1, "operation": "submit", "run_id": run,
                "request_id": "reserve", "expected_revision": opened["decided_revision"],
                "input": {"kind": "reserve", "verifier": "unit", "subject": "main"}}),
            None,
        );
        assert_eq!(reserved["disposition"], "reserved", "{reserved}");
        let attempt = reserved["attempt_id"].as_str().unwrap().to_owned();
        let approved = approve(&self.store, &Confirm, &run, &attempt, &self.backend).unwrap();
        assert_eq!(approved["disposition"], "approved", "{approved}");
        (run, attempt)
    }

    fn launch(&self, run: &str, attempt: &str, executor: Option<Executor<'_>>) -> Value {
        self.send(
            json!({"schema_version": 1, "operation": "launch", "run_id": run,
                "request_id": "launch", "attempt_id": attempt}),
            executor,
        )
    }

    fn state(&self, run: &str) -> Value {
        serde_json::from_str(&self.store.0.borrow().runs[run]).unwrap()
    }
}

#[test]
fn an_approved_attempt_runs_through_the_ports_to_a_receipt() {
    let world = World::new(Backend::default());
    let (run, attempt) = world.approved_attempt();

    let launched = world.launch(&run, &attempt, Some(world.executor()));
    assert_eq!(launched["disposition"], "launch_claimed", "{launched}");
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
    let execution = &world.state(&run)["attempts"][0]["execution"];
    assert_eq!(execution["execution_id"], "execution-1");

    supervise(
        world.context(),
        &run,
        &attempt,
        &handoff,
        42,
        world.executor(),
    )
    .unwrap();

    let state = world.state(&run);
    let finished = &state["attempts"][0];
    assert_eq!(finished["disposition"], "finished");
    assert_eq!(finished["execution"]["supervisor_pid"], 42);
    let receipt = &finished["receipt"];
    assert_eq!(receipt["outcome"], "command_succeeded");
    assert_eq!(receipt["provider_execution_id"], "execution-1");
    assert_eq!(receipt["runner"], "memory");
    assert_eq!(receipt["source"], "memory");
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
            .any(|event| event == "execution_created")
    );

    let replayed = world.send(
        json!({"schema_version": 1, "operation": "reconcile", "run_id": run,
            "request_id": "reconcile", "attempt_id": attempt}),
        None,
    );
    assert_eq!(replayed["disposition"], "observed", "{replayed}");
    assert_eq!(replayed["receipt"], *receipt);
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

    let receipt = &world.state(&run)["attempts"][0]["receipt"];
    assert_eq!(receipt["outcome"], "deadline_exceeded");
    assert!(
        world
            .backend
            .calls
            .borrow()
            .contains(&"stop execution-1".to_owned())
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
        fn create(&self, a: &str, s: &Path, v: &[String]) -> Result<String> {
            self.0.create(a, s, v)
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
    assert_eq!(launched["disposition"], "pending", "{launched}");
    assert!(other.calls.borrow().is_empty());
    assert!(world.supervisor.0.borrow().is_empty());
    assert_eq!(world.state(&run)["attempts"][0]["disposition"], "approved");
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
        world.state(&run)["attempts"][0]["receipt"]["provider_execution_id"],
        "execution-1"
    );
}
