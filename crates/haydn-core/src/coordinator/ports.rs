use std::path::{Path, PathBuf};

use super::{ChangeGroup, FactCase, GroupingRequest, TrialGrade};
use crate::artifacts::{
    ArchiveRecord, ArtifactRecord, ArtifactReference, CleanupObligation, CleanupRecord, Expiration,
    RetiredRequest,
};
use crate::{Result, output::Output, repository::RepositoryProvider, transfer::TransferRecord};

#[derive(Clone, Copy)]
pub struct RunContext<'a> {
    pub store: &'a dyn RunStore,
    pub repositories: &'a dyn RepositoryProvider,
    pub ids: &'a dyn Ids,
    pub clock: &'a dyn Clock,
    /// `--if-revision`: the run revision the caller saw (ADR 0097).
    pub if_revision: Option<&'a str>,
    /// The egress edge, whose rules scan a body before it is drafted for
    /// sending: the same patterns the hook and the git `pre-push` hook
    /// apply (ADR 0105). Without one, the built-in patterns alone apply.
    pub edge: Option<&'a dyn crate::egress::Edge>,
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
    /// The decisions the operator lets Haydn record for this repository
    /// without asking (ADR 0057). None unless a runner says otherwise.
    fn automation(&self, repository: &Path) -> crate::automation::Automation {
        let _ = repository;
        crate::automation::Automation::MANUAL
    }
    /// The flags to offer before a runner is approved: container
    /// placeholders, or `--runtime process` where no container runtime
    /// responds. Empty when the operator's own config names the runner
    /// for this repository.
    fn unapproved(&self, repository: &Path) -> Vec<String> {
        let _ = repository;
        container_placeholders()
    }
    /// Why an automatic approval of an attempt on `subject` would find no
    /// environment to run in, when it would. `continue` says the same thing,
    /// so the next action never offers an approval it would refuse.
    fn missing_environment(
        &self,
        repository: &Path,
        policy_tree: &str,
        subject: &str,
    ) -> Option<MissingEnvironment> {
        let _ = (repository, policy_tree, subject);
        None
    }
}

/// What stops an automatic approval for want of an environment, and where the
/// agent writes it.
pub struct MissingEnvironment {
    /// The project's Haydn home, the single place the environment lives.
    pub home: String,
    /// The agent's step, as one sentence that names the home.
    pub reason: String,
}

/// Container runner flags with placeholders for the operator to fill in.
pub fn container_placeholders() -> Vec<String> {
    [
        "--container-client",
        "CONTAINER_CLIENT",
        "--container-socket",
        "CONTAINER_SOCKET",
        "--runner-image",
        "RUNNER_IMAGE",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Reads and moves the repository refs an integration updates.
pub trait Refs {
    /// The commit `revision` names, or `None` when it names no commit.
    fn commit(&self, repository: &Path, revision: &str) -> Result<Option<String>>;
    fn is_ancestor(&self, repository: &Path, ancestor: &str, descendant: &str) -> Result<bool>;
    /// A worktree has `reference` checked out, so moving it would strand
    /// that worktree's files.
    fn checked_out(&self, repository: &Path, reference: &str) -> Result<bool>;
    /// Move `reference` from `old` to `new` only while it still names `old`.
    /// `false` means another writer moved it first.
    fn compare_and_swap(
        &self,
        repository: &Path,
        reference: &str,
        new: &str,
        old: &str,
    ) -> Result<bool>;
}

/// Reads the review state of the change request that carries a
/// repository's candidate from its provider (ADR 0040).
pub trait ProviderApprovals {
    fn review(
        &self,
        repository: &Path,
    ) -> std::result::Result<super::ProviderReview, super::ProviderError>;
}

/// Evaluates whether a model gets a computable fact wrong (ADR 0053 rule 5).
/// The adapter owns the model, the trial budget accounting and the grader
/// that compares each answer with the command's result.
pub trait TrialRunner {
    /// At most `budget` graded trials, or `None` when no runner is configured.
    fn run(&self, case: &FactCase, budget: u32) -> Result<Option<Vec<TrialGrade>>>;
}

/// Groups a candidate's changes outside the run's scope for review
/// (ADR 0017). A model adapter can also explain how a group relates to the
/// requested outcome; the groups must cover each path exactly once.
pub trait ChangeGrouper {
    /// The grouping method, shown in the packet.
    fn basis(&self) -> String;
    fn group(&self, request: &GroupingRequest<'_>) -> Result<Vec<ChangeGroup>>;
}

pub trait Operator {
    fn require_available(&self) -> Result<()>;
    fn confirm(&self, presentation: &str, word: &str) -> Result<bool>;

    /// Bind an approval carried across invocations to data outside the question.
    fn confirm_bound(&self, presentation: &str, word: &str, _binding: &str) -> Result<bool> {
        self.confirm(presentation, word)
    }

    /// Put several items to the operator at once and take a verdict on
    /// each: `Some(true)` approves it, `Some(false)` rejects it, `None`
    /// leaves it undecided. An operator that cannot take a verdict on each
    /// item refuses; one answer is never stretched over several items.
    fn choose(&self, _heading: &str, _items: &[Choice]) -> Result<Vec<Option<bool>>> {
        Err("this operator cannot decide on each item separately".into())
    }
}

/// One item of a group the operator decides on item by item.
pub struct Choice {
    /// A short name, such as the review thread a reply answers.
    pub label: String,
    /// The item in full, which is what an approval authorizes.
    pub text: String,
}

pub trait RunStore {
    fn exists(&self) -> bool;
    fn read(&self) -> Result<Box<dyn Records>>;

    /// Hold the exclusive writer boundary until commit or drop. Drop discards pending writes.
    fn begin(&self) -> Result<Box<dyn Transaction>>;
}

/// One observation a host hook reported, as the store keeps it (ADR 0070).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionRecord {
    /// Names the hook event, so a delivery repeated by the host records once.
    pub key: String,
    /// The host's session; empty for a record of a run or a checkout.
    pub session: String,
    /// The run bound to the session when it was recorded.
    pub run_id: Option<String>,
    pub event: crate::detect::Event,
}

pub trait Records {
    fn run_state(&self, id: &str) -> Result<Option<String>>;
    fn request(&self, id: &str) -> Result<Option<(String, String)>>;
    /// Every recorded request as (id, payload, result), ordered by id.
    fn requests(&self) -> Result<Vec<(String, String, String)>>;
    /// Every run as (id, state), ordered by identifier.
    fn runs(&self) -> Result<Vec<(String, String)>>;
    /// A run's recorded revisions in order as (revision, event, state).
    fn events(&self, run: &str) -> Result<Vec<(i64, String, String)>>;
    /// A run's ownership handoffs in order.
    fn transfers(&self, run: &str) -> Result<Vec<TransferRecord>>;
    fn store_id(&self) -> Result<Option<String>>;
    fn artifact(&self, digest: &str) -> Result<Option<ArtifactRecord>>;
    /// Every run reference to a payload, ordered by run, role and attempt.
    fn artifact_references(&self, digest: &str) -> Result<Vec<ArtifactReference>>;
    /// A run's references to previewed manifests and patches, oldest first.
    fn previews(&self, run: &str) -> Result<Vec<ArtifactReference>>;
    /// Present once the run is read-only.
    fn archive(&self, run: &str) -> Result<Option<ArchiveRecord>>;
    fn cleanups(&self, run: &str) -> Result<Vec<CleanupRecord>>;
    /// A run's cleanup obligations, ordered by attempt.
    fn obligations(&self, run: &str) -> Result<Vec<CleanupObligation>>;
    /// Every catalogued payload, ordered by digest.
    fn artifacts(&self) -> Result<Vec<ArtifactRecord>>;
    fn expiration(&self, digest: &str) -> Result<Option<Expiration>>;
    fn retired(&self, id: &str) -> Result<Option<RetiredRequest>>;
    /// How many context compactions host hooks recorded for a run.
    fn compactions(&self, run: &str) -> Result<u32>;
    /// When host hooks last recorded a compaction for a run, in Unix epoch milliseconds.
    fn last_compaction_ms(&self, run: &str) -> Result<Option<u64>>;
    /// A session's recorded observations, oldest first, with the records
    /// of `run` and the checkout's unbound ones, which belong to no session.
    /// With no session, the records of every session bound to `run`.
    fn session_events(
        &self,
        session: Option<&str>,
        run: Option<&str>,
        repo: Option<&str>,
    ) -> Result<Vec<SessionRecord>>;
    /// Everything recorded for a run, from any session, with the model
    /// records of the sessions it came from, oldest first (ADR 0074).
    fn run_events(&self, run: &str) -> Result<Vec<SessionRecord>>;
    /// The reads of agent text recorded in a checkout by any session, with the
    /// marks that its host reports reads, oldest first (ADR 0094).
    fn repo_reads(&self, repo: &str) -> Result<Vec<SessionRecord>>;
    /// Every approval request kept, oldest first (ADR 0083).
    fn chat_approvals(&self) -> Result<Vec<super::chat_approval::ChatApproval>>;
}

pub trait Transaction: Records {
    fn save_run(&self, id: &str, revision: i64, event: &str, state: &str) -> Result<()>;
    fn save_request(&self, id: &str, payload: &str, result: &str) -> Result<()>;
    /// Catalogue a published payload, once per digest, and the run's reference to it.
    fn save_artifact(&self, record: &ArtifactRecord, reference: &ArtifactReference) -> Result<()>;
    fn save_cleanup(&self, record: &CleanupRecord) -> Result<()>;
    /// Record an obligation, or the resources it has learned since.
    fn save_obligation(&self, obligation: &CleanupObligation) -> Result<()>;
    /// Mark a payload reclaimed. Publishing it again clears the mark.
    fn save_expiration(&self, expiration: &Expiration) -> Result<()>;
    /// Replace a request record with its retirement.
    fn retire_request(&self, retired: &RetiredRequest) -> Result<()>;
    /// From the commit on, the store refuses every state change for the run.
    fn save_archive(&self, record: &ArchiveRecord) -> Result<()>;
    /// Record that the host compacted a session working on the run.
    fn save_compaction(&self, run: &str, recorded_ms: u64) -> Result<()>;
    /// Record an observation once per session and key; `false` when it was already there.
    fn save_session_event(&self, record: &SessionRecord) -> Result<bool>;
    /// Record an observation, replacing the one held for the same session
    /// and key.
    fn replace_session_event(&self, record: &SessionRecord) -> Result<()>;
    /// Forget unbound observations recorded before `before_ms`.
    fn prune_session_events(&self, before_ms: u64) -> Result<()>;
    /// Insert an approval request, or replace the one with its identifier.
    fn save_chat_approval(&self, approval: &super::chat_approval::ChatApproval) -> Result<()>;
    /// Forget approvals requested before `before_ms` that nothing can use.
    fn prune_chat_approvals(&self, before_ms: u64) -> Result<()>;
    fn commit(self: Box<Self>) -> Result<()>;
}

/// Immutable payload bytes addressed by their digest. The core computes and checks every
/// digest, so an adapter only stores and returns bytes.
pub trait ArtifactStore {
    /// Store `bytes` under `digest`. Storing the same bytes again leaves them unchanged.
    fn put(&self, digest: &str, bytes: &[u8]) -> Result<()>;
    /// The stored bytes, read up to `limit` plus one byte, or `None` when absent.
    fn get(&self, digest: &str, limit: usize) -> Result<Option<Vec<u8>>>;
    /// Reclaim the bytes; removing absent bytes succeeds.
    fn remove(&self, digest: &str) -> Result<()>;
}

/// The container runtime that holds attempt executions, for cleanup after an attempt settled.
pub trait ContainerRuntime {
    /// The runtime part of an approved runner identity. Cleanup acts only on attempts whose
    /// runner names this runtime.
    fn identity(&self) -> String;
    /// Every container that carries the name the backend gives an attempt's execution.
    fn named_for(&self, attempt: &str) -> Result<Vec<Container>>;
    /// Remove exactly the container with this full identifier.
    fn remove(&self, id: &str) -> Result<()>;
}

#[derive(Clone)]
pub struct Container {
    pub id: String,
    /// The attempt the container's ownership label names, if any.
    pub attempt: Option<String>,
}

/// Isolated execution of one approved command against a staged snapshot.
/// Implementations own process isolation and the wall-clock deadline; the core owns every decision.
pub trait ExecutionBackend {
    /// Stable identity recorded at approval. A different identity cannot launch the attempt.
    fn identity(&self) -> String;
    /// How strongly the command is isolated from the host, recorded with the approval.
    fn isolation(&self) -> crate::isolation::Isolation;
    /// The fixed `PATH` a host command sees, shown at approval. `None` for a container.
    fn search_path(&self) -> Option<String> {
        None
    }
    /// `input`, when given, is a kept failing input the command reads at `$HAYDN_INPUT`.
    /// A container applies `limits`. A host process applies the ones its platform can and
    /// reports which in the observation's `enforcement`.
    fn create(
        &self,
        attempt: &str,
        snapshot: &Path,
        input: Option<&Path>,
        argv: &[String],
        limits: &crate::isolation::Limits,
    ) -> Result<String>;
    /// Whether the runtime takes the tree as a tar archive, so that the tree is never
    /// written to the host (`create_from_tar`). A runtime that does not is given a
    /// directory the tree was placed in, which the host file system may refuse.
    fn takes_tar(&self) -> bool {
        false
    }
    /// As `create`, with the tree as the tar archive of what Git stores, unpacked by the
    /// runtime where the command sees it as `/repo` or its own working directory.
    fn create_from_tar(
        &self,
        _attempt: &str,
        _tree: &[u8],
        _input: Option<&Path>,
        _argv: &[String],
        _limits: &crate::isolation::Limits,
    ) -> Result<String> {
        Err("this runtime cannot take the tree as an archive".into())
    }
    /// Return after the bounded start call. Waiting for completion takes place separately.
    fn start(&self, execution_id: &str) -> Result<()>;
    /// Wait up to the backend deadline. `true` means the deadline passed before the command exited.
    fn wait_for_deadline(&self, execution_id: &str) -> Result<bool>;
    fn stop_after_timeout(&self, execution_id: &str) -> Result<()>;
    /// Whether the wait ended because the process hung (its output stood
    /// still while its process tree idled), not because time ran out.
    /// Only meaningful after `wait_for_deadline` returned `true`.
    fn hung(&self, _execution_id: &str) -> Result<bool> {
        Ok(false)
    }
    /// Ask the provider to stop a cancelled execution. `Ok` is its acknowledgment, not an exit.
    fn request_stop(&self, execution_id: &str) -> Result<()> {
        self.stop_after_timeout(execution_id)
    }
    fn observe(&self, execution_id: &str, attempt: &str) -> Result<Observation>;
    fn remove(&self, execution_id: &str) -> Result<()>;
    /// The execution the runtime holds for an attempt whose launch ended before recording
    /// one, found by the name and label this backend gives an attempt's execution. `None`
    /// when it holds nothing that is the attempt's. An error says nothing about the
    /// runtime, so the attempt stays unsettled.
    fn held_for(&self, _attempt: &str) -> Result<Option<Held>> {
        Ok(None)
    }
    /// Remove what a launch that never recorded an execution may have left in the runtime
    /// for this attempt, apart from an execution (`held_for` finds that). Nothing left is
    /// success.
    fn release(&self, _attempt: &str) -> Result<()> {
        Ok(())
    }
}

/// An execution the runtime holds for an attempt that recorded none.
pub struct Held {
    pub execution_id: String,
    /// Whether its command ever ran. One that did not, will not, once its launch is gone.
    pub started: bool,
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
    /// Where a replay reads the kept input it runs against.
    pub inputs: &'a dyn ArtifactStore,
}

impl Executor<'_> {
    pub fn identity(&self) -> String {
        self.backend.identity()
    }
}

pub trait Snapshot {
    fn path(&self) -> &Path;
    /// Write a replay's input beside the tree, removed with it.
    fn stage_input(&mut self, bytes: &[u8]) -> Result<PathBuf>;
    fn retain(self: Box<Self>);
}

pub enum LaunchError {
    Preparation(String),
    Uncertain(String),
}

pub enum Observation {
    Pending(String),
    /// The runtime holds the execution but it never ran its command, or no
    /// longer holds it at all; the reason is the runtime's own.
    NeverStarted(String),
    /// The runtime answers for the recorded identity with something that is
    /// not this attempt's execution: nothing it holds is Haydn's to remove,
    /// and the attempt can never be observed.
    Mismatched(String),
    /// The runtime holds the execution created, its command not started: only a launch
    /// still under way would start it, so once the launch is gone it never will.
    Unstarted(String),
    /// The attempt recorded no execution and nothing can still launch one, and the
    /// runtime holds this execution for it. `then` is what observing it says: the
    /// attempt takes it as its own and goes on from there.
    Adopted {
        execution_id: String,
        then: Box<Observation>,
    },
    Exited {
        source: &'static str,
        exit_code: i32,
        logs: Option<(Output, Output)>,
        /// What a host process was held to; `None` for a container.
        enforcement: Option<crate::isolation::Enforcement>,
    },
}
