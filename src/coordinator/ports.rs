use std::path::Path;

use crate::{Result, output::Output, repository::RepositoryProvider, transfer::TransferRecord};

#[derive(Clone, Copy)]
pub struct RunContext<'a> {
    pub store: &'a dyn RunStore,
    pub repositories: &'a dyn RepositoryProvider,
    pub ids: &'a dyn Ids,
    pub clock: &'a dyn Clock,
}

/// Source of fresh identifiers for runs, attempts, checkpoints, evaluations and deliveries.
/// The core reads no randomness of its own.
pub trait Ids {
    fn new_id(&self) -> String;
}

/// The only time source of the core. A reading that affects a decision is recorded with it,
/// so a replay reads the recorded value instead of the clock.
pub trait Clock {
    /// Milliseconds since the Unix epoch.
    fn now_ms(&self) -> u64;
}

/// Recovers the runner options an approved runner identity was built from,
/// so a next action can repeat them.
pub trait RunnerOptions {
    fn arguments(&self, identity: &str) -> Option<Vec<String>>;
}

pub trait Operator {
    fn require_available(&self) -> Result<()>;
    fn confirm(&self, presentation: &str, word: &str) -> Result<bool>;
}

pub trait RunStore {
    fn exists(&self) -> bool;
    fn read(&self) -> Result<Box<dyn Records>>;

    /// Hold the exclusive writer boundary until commit or drop. Drop discards pending writes.
    fn begin(&self) -> Result<Box<dyn Transaction>>;
}

pub trait Records {
    fn run_state(&self, id: &str) -> Result<Option<String>>;
    fn request(&self, id: &str) -> Result<Option<(String, String)>>;
    /// Every run as (id, state), ordered by identifier.
    fn runs(&self) -> Result<Vec<(String, String)>>;
    /// A run's recorded revisions in order as (revision, event, state).
    fn events(&self, run: &str) -> Result<Vec<(i64, String, String)>>;
    /// A run's ownership handoffs in order.
    fn transfers(&self, run: &str) -> Result<Vec<TransferRecord>>;
    fn store_id(&self) -> Result<Option<String>>;
}

pub trait Transaction: Records {
    fn save_run(&self, id: &str, revision: i64, event: &str, state: &str) -> Result<()>;
    fn save_request(&self, id: &str, payload: &str, result: &str) -> Result<()>;
    fn commit(self: Box<Self>) -> Result<()>;
}

/// Isolated execution of one approved command against a staged snapshot.
/// Implementations own process isolation and the wall-clock deadline; the core owns every decision.
pub trait ExecutionBackend {
    /// Stable identity recorded at approval. A different identity cannot launch the attempt.
    fn identity(&self) -> String;
    fn create(&self, attempt: &str, snapshot: &Path, argv: &[String]) -> Result<String>;
    /// Return after the bounded start call. Waiting for completion takes place separately.
    fn start(&self, execution_id: &str) -> Result<()>;
    /// Wait up to the backend deadline. `true` means the deadline passed before the command exited.
    fn wait_for_deadline(&self, execution_id: &str) -> Result<bool>;
    fn stop_after_timeout(&self, execution_id: &str) -> Result<()>;
    /// Ask the provider to stop a cancelled execution. `Ok` is its acknowledgment, not an exit.
    fn request_stop(&self, execution_id: &str) -> Result<()> {
        self.stop_after_timeout(execution_id)
    }
    fn observe(&self, execution_id: &str, attempt: &str) -> Result<Observation>;
    fn remove(&self, execution_id: &str) -> Result<()>;
}

/// Allocates and discards the directories that hold a materialized subject tree.
pub trait SnapshotStager {
    fn allocate(&self) -> Result<Box<dyn Snapshot>>;
    fn discard(&self, snapshot: &Path);
}

/// Starts the detached supervisor that drives one claimed attempt to an observation.
pub trait Supervisor {
    fn spawn(
        &self,
        run: &str,
        attempt: &str,
        handoff: &str,
    ) -> std::result::Result<(), LaunchError>;
}

/// The execution adapters the composition root selected for one invocation.
#[derive(Clone, Copy)]
pub struct Executor<'a> {
    pub backend: &'a dyn ExecutionBackend,
    pub stager: &'a dyn SnapshotStager,
    pub supervisor: &'a dyn Supervisor,
}

impl Executor<'_> {
    pub fn identity(&self) -> String {
        self.backend.identity()
    }

    /// Remove the execution and, only once it is gone, its snapshot.
    pub fn cleanup(&self, execution_id: &str, snapshot: &Path) {
        if self.backend.remove(execution_id).is_ok() {
            self.stager.discard(snapshot);
        }
    }
}

pub trait Snapshot {
    fn path(&self) -> &Path;
    fn retain(self: Box<Self>);
}

pub enum LaunchError {
    Preparation(String),
    Uncertain(String),
}

pub enum Observation {
    Pending(String),
    Exited {
        source: &'static str,
        exit_code: i32,
        logs: Option<(Output, Output)>,
    },
}
