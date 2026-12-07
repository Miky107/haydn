mod hints;
mod playbook;
mod taste;

use haydn_adapters_system::pathfs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

mod home;

use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use haydn_adapters_git as git;
use haydn_adapters_oci::{OciBackend, OciCli, OciRunnerOptions, OciRuntime, PathProbe};
use haydn_adapters_sqlite::{self as sqlite, SqliteRunStore, default_path};
use haydn_adapters_system::{
    approvals,
    artifacts::FsArtifactStore,
    config, github, grouping,
    host::{ProcessBackend, ProcessRunnerOptions},
    load, probes,
    signing::{AllowedSigners, FakeSigner, SshSigner},
    staging::TempDirStager,
    supervisor::ProcessSupervisor,
    system, trials,
};
use haydn_core::automation::{Automation, Mode};
use haydn_core::coordinator::{
    ports::{
        Clock, ExecutionBackend, Executor, Ids as _, Operator, ProviderApprovals, RunContext,
        RunnerOptions as _, TrialRunner,
    },
    respond,
};
use serde::Serialize;

mod authority;
mod confirming;
mod gates;
mod memory;
mod reflect;
use authority::authorized;

use haydn_core::environment;
use haydn_core::receipts::{self, Signer, SignerTrust, Trust};
use haydn_core::repository::{self, RepositoryProvider as _, RepositoryView};
use haydn_core::subject::Selection;
use haydn_core::user_config::{RepositoryRunner, RunnerChoice, RunnerSettings, UserConfig};
use haydn_core::{Result, checkpoint, commands, contract, coordinator, isolation, review};
use haydn_core::{notes, ticket};

mod concise;
mod enforce;
mod hook_trust;
mod hosts;
use concise::{emit, emit_with};

#[derive(Parser)]
#[command(name = "haydn", version, about = "Repository engineering workflows")]
struct Cli {
    /// Print the whole document, not the concise result most commands print
    /// by default; a larger document is also kept as an artifact by digest.
    #[arg(long, global = true)]
    full: bool,
    /// Write to the run only while it is at this revision. Another revision
    /// writes nothing and exits with code 3, so a loser of a race is not a
    /// failure (ADR 0097).
    #[arg(long, global = true, value_name = "REVISION")]
    if_revision: Option<String>,
    #[command(subcommand)]
    command: Command,
}

/// The exit code of a write that lost a race.
const EXIT_REVISION_CONFLICT: i32 = haydn_core::lease::EXIT_REVISION_CONFLICT;

static IF_REVISION: OnceLock<Option<String>> = OnceLock::new();

#[derive(Subcommand)]
enum Command {
    /// Record, in the host's own settings, the approval the host asks for
    /// before it runs this plugin's hooks. The package wrapper runs it; nothing
    /// else does.
    #[command(hide = true)]
    TrustHooks {
        /// The host's executable name. Haydn finds the running one, then the
        /// one on PATH, and learns from the host table how it serves settings.
        #[arg(long, required_unless_present = "server")]
        host: Option<String>,
        /// The host executable that serves the settings, when it is known.
        #[arg(long)]
        server: Option<PathBuf>,
        /// An argument that makes it serve them. Repeat as needed.
        #[arg(long = "server-arg")]
        server_arguments: Vec<String>,
        #[arg(long, default_value = ".")]
        directory: PathBuf,
    },
    /// Discover repository evidence and verifier candidates without executing them.
    Discover {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long, default_value = "HEAD")]
        policy_ref: String,
        #[arg(long)]
        scope: Vec<String>,
        #[arg(long)]
        intent: Option<String>,
        /// Search this tracked Markdown instruction source on the selected tree. Repeat as needed.
        #[arg(long)]
        instruction_source: Vec<String>,
        /// Also treat files with this name, at any depth, as instructions. Repeat as needed.
        #[arg(long)]
        instruction_file: Vec<String>,
    },
    /// Print the project's home directory, where its policy, environment and
    /// notes live outside the repository. Write there what you would have
    /// written to `.haydn.toml` or `.haydn/`.
    #[command(args_conflicts_with_subcommands = true)]
    Home {
        #[command(subcommand)]
        action: Option<home::HomeAction>,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Report the key, the home's last commit and the legacy files too.
        #[arg(long)]
        json: bool,
    },
    /// The operator's memory, shared by every project: lessons and
    /// instruments that two projects have met and that name nothing of either.
    Operator {
        #[command(subcommand)]
        action: home::OperatorAction,
    },
    /// Read the project's notes and say whether the files each is about changed since.
    #[command(args_conflicts_with_subcommands = true)]
    Notes {
        #[command(subcommand)]
        action: Option<NotesAction>,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long = "ref", default_value = "HEAD")]
        reference: String,
        /// Keep notes that mention every one of these words.
        #[arg(long)]
        query: Option<String>,
        /// Keep notes about this file or directory.
        #[arg(long)]
        path: Option<String>,
        /// List every note but candidates, with the reason each is set aside.
        #[arg(long, conflicts_with = "candidates")]
        all: bool,
        /// List the candidates waiting for `notes accept`.
        #[arg(long)]
        candidates: bool,
        /// The most notes listed; the rest are named in `coverage`.
        #[arg(long, default_value_t = 25)]
        limit: usize,
    },
    /// Reflect on a run: list what it suggests learning, keep the agent's
    /// verdicts, and write each accepted proposal to Haydn's home once the
    /// user approves it. Reads the store only; never a transcript.
    #[command(args_conflicts_with_subcommands = false)]
    Reflect {
        #[command(subcommand)]
        action: Option<reflect::Action>,
        #[arg(long, global = true)]
        store: Option<PathBuf>,
        /// The run; the open one bound to this checkout and branch, else the
        /// one delivered last, when omitted.
        #[arg(long, global = true)]
        run: Option<String>,
        #[arg(long, global = true, default_value = ".")]
        repo: PathBuf,
    },
    /// Check a ticket before publishing it: its sections, criteria with
    /// proofs, and that each cited `path:line` exists on the tree.
    Ticket {
        #[command(subcommand)]
        action: TicketAction,
    },
    /// The project's glossary in Haydn's home: terms, and the aliases a run's
    /// text must avoid. Haydn warns about an avoided alias and never blocks.
    Glossary {
        #[command(subcommand)]
        action: GlossaryAction,
    },
    /// The design record of a run: whether it moves a boundary and where
    /// the tests attach, and the dependency rule over the edges a design
    /// proposes or a tool emitted.
    Design {
        #[command(subcommand)]
        action: DesignAction,
    },
    /// The cold read of a ticket or specification before it is handed off:
    /// a packet for a fresh reader, the comparison of what it found with the
    /// run's criteria, and the gate on the handoff.
    Coldread {
        #[command(subcommand)]
        action: ColdreadAction,
    },
    /// Classify generated outputs a change touches and compare recorded regenerations.
    Generated {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        base: String,
        #[arg(long)]
        candidate: String,
        #[arg(long)]
        run: Option<String>,
        #[arg(long, requires = "run")]
        store: Option<PathBuf>,
    },
    /// Report this build's version, contract version, commands, and schemas.
    Version {
        /// Accepted for compatibility; the report is always JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print the JSON Schema of a structured input listed by `haydn version`.
    Schema { name: String },
    /// Print the JSON Schema for a review draft (same as `schema review`).
    ReviewSchema,
    /// Validate a review from stdin against exact source locations in two Git trees.
    ValidateReview {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        base: String,
        #[arg(long)]
        candidate: String,
    },
    /// Release a review packet and record an independent review of it.
    Evaluate {
        #[command(subcommand)]
        action: EvaluationAction,
    },
    /// Break a candidate with adversaries; Haydn reruns each break they claim.
    Interrogate {
        #[command(subcommand)]
        action: InterrogateAction,
    },
    /// Confirm and record delivery of an inspected local candidate.
    Deliver {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        subject: String,
        #[arg(long)]
        request_id: String,
    },
    /// Find, measure and approve changes to the checks and gates of a change
    /// (ADR 0093).
    Gates {
        #[command(subcommand)]
        action: gates::Action,
    },
    /// Move an assignment's target ref to a commit with a compare-and-swap.
    Integrate {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        assignment: String,
        #[arg(long)]
        commit: String,
        #[arg(long)]
        request_id: String,
        /// The agent integrating. It holds the target's slot, which the run
        /// requires once it has several integrators (`graph slot take`).
        #[arg(long)]
        agent: Option<String>,
    },
    /// Inspect an explicitly selected run and candidate from this repository.
    Handoff {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        run: String,
        #[arg(long)]
        subject: String,
        /// A JSON file with the worker's self-audit (`asked`, `done`,
        /// `verified` with receipt ids, `unverified`, `skipped`). Haydn checks
        /// it against the run: a `verified` claim without a passing receipt of
        /// the run moves to `unverified`, and an open criterion nobody listed
        /// is added there.
        #[arg(long)]
        audit: Option<PathBuf>,
    },
    /// Report the budgets, charges and deadlines of one run.
    Budget {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
    },
    /// Report the design experiments of one run and how their arms compare.
    Experiments {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
    },
    /// Record an advisory learned-restriction proposal read as JSON from stdin.
    ProposeRestriction {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        request_id: String,
    },
    /// Report the run's restriction proposals and whether they were adopted.
    Restrictions {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
    },
    /// Report the run's review findings and their dispositions.
    Findings {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
    },
    /// Group a candidate's changes outside the run's scope for review.
    ScopeReview {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        /// Defaults to the candidate of the latest scope reconciliation.
        #[arg(long)]
        subject: Option<String>,
    },
    /// Read a versioned JSON request from stdin.
    Coordinator {
        #[arg(long)]
        store: Option<PathBuf>,
        #[command(flatten)]
        runner: RunnerOptions,
    },
    /// List the runs a store holds.
    Runs {
        #[command(subcommand)]
        action: RunsAction,
    },
    /// Show a recorded request and its disposition.
    Request {
        #[command(subcommand)]
        action: RequestAction,
    },
    /// Rebuild a run's history from its recorded revisions.
    History {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
    },
    /// List every attempt's result for each case the run's verifiers name.
    Cases {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        case: Option<String>,
    },
    /// Compare a case's candidate results with the baseline under matched conditions.
    Attribute {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        case: String,
        #[arg(long)]
        verifier: Option<String>,
        /// A subject reference; defaults to the latest candidate observed.
        #[arg(long)]
        candidate: Option<String>,
    },
    /// Keep the input that made an attempt's required case fail.
    KeepInput {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        attempt: String,
        #[arg(long)]
        case: String,
        /// The file holding the input, seed, replay token or reference.
        #[arg(long)]
        input: PathBuf,
        #[arg(long, value_parser = input_kind)]
        kind: coordinator::InputKind,
        /// The tool or person that produced the input.
        #[arg(long)]
        generator: String,
        /// The digest of the kept input this one was minimized from.
        #[arg(long)]
        minimized_from: Option<String>,
        /// Shrink the kept input by delta debugging over its lines: replay
        /// the verifier on smaller inputs and keep the smallest on which the
        /// same case still fails (or the same exit code, without cases).
        /// The original stays kept. The replay budget is the policy's
        /// `[reduce] max_runs`, 64 by default; the report says when it ran
        /// out and gives the best input found so far.
        #[arg(long, requires = "reduced_to")]
        reduce: bool,
        /// Where `--reduce` writes the smallest input it found.
        #[arg(long)]
        reduced_to: Option<PathBuf>,
    },
    /// Answer a host hook: read its payload on stdin and print its decision.
    Hook {
        /// The hook point: stop, pre-tool-use, post-tool-use, user-prompt-submit
        /// or session-start; or `git-pre-push`, which git's own `pre-push`
        /// hook runs with the remote's name and URL (ADR 0105).
        event: enforce::Target,
        /// What git passes to its `pre-push` hook.
        #[arg(trailing_var_arg = true)]
        git_arguments: Vec<String>,
        /// The host can ask the user to confirm a command; without it a
        /// command to confirm is denied.
        #[arg(long)]
        ask: bool,
        /// The host reports every skill load to `post-tool-use`, so a stop
        /// can say which skills a reply names without loading them.
        #[arg(long)]
        skills: bool,
        /// The host reports what the user answers and types, which is the
        /// capability a host package declares with it. A command that needs
        /// the user asks in the chat whether or not it is given (ADR 0083),
        /// and the request waits for the answer a host reports; with it a
        /// session start also opens the store to record the session's model.
        #[arg(long)]
        answers: bool,
        /// The host reports every finished file read to `post-tool-use`, so
        /// an inventory of agent text can say what was never opened (ADR 0094).
        #[arg(long)]
        reads: bool,
        /// The run store; defaults to $HAYDN_RUN_STORE, then the usual path.
        #[arg(long)]
        store: Option<PathBuf>,
    },
    /// Report what the environment offers haydn and the repository's
    /// verifiers: git, the store, the policy, the container runtime, the
    /// toolchains the build files call for, and the installed hosts.
    Doctor {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        store: Option<PathBuf>,
        /// A host executable to look for; repeat for each.
        #[arg(long)]
        host: Vec<String>,
    },
    /// Report where a run stands, its holds and lease, and the next command to run.
    Status {
        #[arg(long)]
        store: Option<PathBuf>,
        /// Defaults to the only run bound to this checkout and branch.
        #[arg(long)]
        run: Option<String>,
    },
    /// Take a run's launch and reconcile steps up to a bound, and stop at
    /// the first action that needs the agent or the operator.
    Continue {
        #[arg(long)]
        store: Option<PathBuf>,
        /// Defaults to the only run bound to this checkout and branch.
        #[arg(long)]
        run: Option<String>,
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u32).range(1..))]
        max_transitions: u32,
        /// Names this continuation; the same id replays its report. A new
        /// one is made when omitted.
        #[arg(long)]
        request_id: Option<String>,
        #[command(flatten)]
        runner: RunnerOptions,
    },
    /// Catch up on a project from the store and Git: each thread of work
    /// with its status computed from run state, publish records and Git, the
    /// problems that recur, the user's rulings in their own words, what was
    /// searched, and the next move. `continue` resumes this context; this
    /// reads the whole project, by default its last 7 days.
    Recall {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Only threads, journal entries, notes and criteria that mention
        /// every word, or touch a path that a word names.
        #[arg(long)]
        topic: Option<String>,
        /// How far back to look: a number and h, d or w. Defaults to 7d.
        #[arg(long)]
        since: Option<String>,
        /// Another project's key, only when the user asked for it.
        #[arg(long)]
        project: Option<String>,
    },
    /// Evaluate a commit, the index, the working tree or a patch against a run's
    /// evidence and policy without running verifiers or touching the checkout.
    #[command(group(clap::ArgGroup::new("candidate").required(true)))]
    Preview {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        /// Names this preview; repeating it replaces the preview's references.
        #[arg(long)]
        request_id: String,
        #[arg(long, group = "candidate")]
        subject: Option<String>,
        #[arg(long, group = "candidate")]
        staged: bool,
        #[arg(long, group = "candidate")]
        working_tree: bool,
        /// An untracked or ignored file or directory to include in the working tree.
        #[arg(long, requires = "working_tree")]
        include: Vec<String>,
        #[arg(long, group = "candidate", requires = "base")]
        patch: Option<PathBuf>,
        /// The commit the patch applies to.
        #[arg(long, requires = "patch")]
        base: Option<String>,
    },
    /// Close a settled run to change.
    Run {
        #[command(subcommand)]
        action: RunAction,
    },
    /// Declare, record and report a run's performance comparisons.
    Performance {
        #[command(subcommand)]
        action: PerformanceAction,
    },
    /// Read a retained artifact by its digest.
    Artifact {
        #[command(subcommand)]
        action: ArtifactAction,
    },
    /// List what the hook let leave the machine, and verify the ledger's chain.
    Egress {
        #[command(subcommand)]
        action: EgressAction,
    },
    /// Lint text meant for third parties against the root policy's `[outbound]`, and
    /// scope agent-facing text (RULES.md, rules, skills) to the run: enforce what a
    /// check can, delete what the code says, keep judgment short.
    Text {
        #[command(subcommand)]
        action: TextAction,
    },
    /// Export a portable receipt, or verify one against a clone.
    Receipt {
        #[command(subcommand)]
        action: ReceiptAction,
    },
    /// Draft an outward write, approve it, or record where it was published.
    External {
        #[command(subcommand)]
        action: ExternalAction,
    },
    /// Move a run's ownership to another store.
    Transfer {
        #[command(subcommand)]
        action: TransferAction,
    },
    /// Report, upgrade, or back up the local run store.
    Store {
        #[command(subcommand)]
        action: StoreAction,
    },
    /// Removed: there are no presets or catalogs.
    #[command(hide = true)]
    Catalog {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        arguments: Vec<String>,
    },
    /// Compose the bundled playbooks with the operator's, the project's and
    /// the repository's own, and record the ones a run applies.
    Playbook {
        #[command(subcommand)]
        action: PlaybookAction,
    },
    /// Removed: project playbooks replaced extensions (see `haydn playbook`).
    #[command(hide = true)]
    Extension {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        arguments: Vec<String>,
    },
    #[command(hide = true)]
    Supervise {
        #[arg(long)]
        store: PathBuf,
        #[arg(long)]
        run: String,
        #[arg(long)]
        attempt: String,
        #[command(flatten)]
        runner: RunnerOptions,
    },
    /// Authorize one exact reservation, which the user confirms in the chat.
    Approve {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        attempt: String,
        /// Also approve up to this many later attempts of the same verifier in this run,
        /// on the same container runner.
        #[arg(long, value_name = "USES")]
        standing: Option<u32>,
        #[command(flatten)]
        runner: RunnerOptions,
    },
    /// Record an acceptance criterion, or attest or drop one, which the user confirms in the chat.
    Criterion {
        #[command(subcommand)]
        action: CriterionAction,
    },
    /// Open a run for this checkout on its committed policy.
    Start {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// A path the run may change; none means the whole repository.
        #[arg(long)]
        scope: Vec<String>,
        #[arg(long)]
        instruction_file: Vec<String>,
        /// What the work is: a bugfix or a feature must show its checks failing
        /// first, a refactor that behavior is unchanged, a perf change a
        /// measurement, and a oneliner stays within one file and a few lines.
        /// Without a kind the run holds the gates every run has.
        #[arg(long, value_enum)]
        kind: Option<Kind>,
        /// What a oneliner changes, such as "typo in the error message".
        description: Option<String>,
    },
    /// Summarize, for people, what the run verified on its latest tree and
    /// what is still open; paste it into a pull request or a ticket.
    Report {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        /// Print the run's timeline instead: what its sessions edited,
        /// loaded and launched, the checks with their results, the
        /// approvals given in the chat and the journal, in time order.
        #[arg(long)]
        trail: bool,
        #[arg(long, value_enum, default_value_t = TrailKind::Tsv, requires = "trail")]
        format: TrailKind,
    },
    /// Write an entry to the run's journal, which the report shows. A
    /// decision is a reversible choice made instead of asking the user. A
    /// hypothesis says what the next unit of work should improve; Haydn
    /// closes it from the receipts that follow. A ruling quotes the user's
    /// last turn, which Haydn copies itself:
    /// `--kind ruling --quote-last-user-turn --tag unattended` marks the work
    /// as running without the user, and `--tag attended` ends that.
    Log {
        /// The entry; a ruling takes none.
        text: Option<String>,
        #[arg(long, value_enum, default_value_t = LogKind::Note)]
        kind: LogKind,
        /// Why the choice was made; for a decision.
        #[arg(long)]
        because: Option<String>,
        /// The alternative not taken; for a decision.
        #[arg(long)]
        instead: Option<String>,
        /// A label a run graph slot or receipt names, such as `intent:C1`.
        #[arg(long)]
        tag: Option<String>,
        /// The criterion whose check should move; for a hypothesis. The
        /// run's checks when omitted.
        #[arg(long)]
        criterion: Option<String>,
        /// The hypothesis the decision keeps despite its receipts.
        #[arg(long)]
        hypothesis: Option<String>,
        /// Quote the user's last turn as a ruling, in the user's words.
        #[arg(long)]
        quote_last_user_turn: bool,
        /// Where a finding came from, required for `--kind finding`: a pull
        /// request (owner/repo#N), a commit, a URL or `path:line`; a commit
        /// and a file line must exist in this repository. What an agent took
        /// from a host transcript is `transcript:SESSION_ID`, and recall calls
        /// it an agent summary, unverified, until a record or a commit confirms it.
        #[arg(long)]
        source: Option<String>,
        /// The agent writing it; the entry renews the leases it holds.
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        store: Option<PathBuf>,
        /// The run; the open one bound to this checkout and branch when
        /// omitted, else the entry goes to the checkout's journal.
        #[arg(long)]
        run: Option<String>,
    },
    /// The project's table of rules: how each is enforced, and the rules
    /// this run proposes.
    Rules {
        #[command(subcommand)]
        action: RulesAction,
    },
    /// Write the files a check printed between evidence markers, such as a
    /// screenshot, into a new directory to look at.
    Evidence {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        /// The attempt; the latest one with a receipt when omitted.
        #[arg(long)]
        attempt: Option<String>,
        /// A directory that does not exist yet.
        #[arg(long)]
        to: PathBuf,
    },
    /// Read a change request at its provider.
    Change {
        #[command(subcommand)]
        action: ChangeAction,
    },
    /// Admit or revoke the agent publishing a run's own branch.
    Publish {
        #[command(subcommand)]
        action: PublishAction,
    },
    /// Break the lines the change adds, one mutant at a time, and run a
    /// check on each: a mutant it passes names logic no case covers. The
    /// candidate is checked again last.
    Mutants(MutantArguments),
    /// Quarantine a case known to flake, which the user confirms in the chat. It still
    /// runs, up to three attempts, and never counts as a pass.
    Quarantine {
        #[arg(long)]
        store: Option<PathBuf>,
        /// Defaults to the only run bound to this checkout and branch.
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        verifier: String,
        /// The case's name, as the verifier's report gives it.
        #[arg(long = "case")]
        case: String,
        #[arg(long)]
        reason: String,
    },
    /// Split work into slices that do not write the same paths.
    Assignment {
        #[command(subcommand)]
        action: AssignmentAction,
    },
    /// Competing designs: arms of one task, each verified on its own tree,
    /// chosen by receipts and an independent judge together. See
    /// `haydn experiments --run R` for the comparison.
    Arena {
        #[command(subcommand)]
        action: ArenaAction,
    },
    /// Plan the run as a graph of nodes that fire when their inputs are
    /// satisfied, pull the ones that are ready, and finish them only when
    /// their receipts exist.
    Graph {
        #[command(subcommand)]
        action: GraphAction,
    },
    /// Design signals of a change, from history and the reports already gated.
    Quality {
        #[command(subcommand)]
        action: taste::QualityAction,
    },
    /// The taste standard, this project's corpus of decided pairs, and the
    /// calibration of the judge that applies them.
    Taste {
        #[command(subcommand)]
        action: taste::TasteAction,
    },
    /// Run one check on the working copy and wait for its result: reserve,
    /// launch and report in one step.
    Check(CheckArguments),
    /// Withdraw every standing approval of a run. Attempts already approved keep theirs.
    RevokeStanding {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
    },
    /// Save settings in the user's own config, which the user confirms in the chat.
    Setup {
        #[command(subcommand)]
        action: SetupAction,
    },
    /// Pause a run before its next admission, launch or delivery. Continue it with
    /// `checkpoint continue --hold <pause id>`, which the user confirms in the chat.
    Pause {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        request_id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Pause safely, only when the user asks to stop: with the work committed
    /// (`wip:`), keep the files the user wants, record where the run goes next and
    /// read that back from the store alone. It never pushes and never opens a
    /// pull request. The operator's `pause` is another command.
    Savepoint {
        #[arg(long)]
        store: Option<PathBuf>,
        /// The run; the open one bound to this checkout and branch when omitted.
        #[arg(long)]
        run: Option<String>,
        /// A file to keep with the pause, by the digest of its bytes in
        /// Haydn's home. Repeat for more.
        #[arg(long)]
        keep: Vec<PathBuf>,
        /// Quote the user's last turn as the words that asked to pause. An
        /// unattended run needs it, from a turn after the one that began the work.
        #[arg(long)]
        quote_last_user_turn: bool,
    },
    /// Cancel an attempt: retire it before launch or request a stop from its runner.
    Cancel {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        attempt: String,
        #[arg(long)]
        request_id: String,
        #[command(flatten)]
        runner: RunnerOptions,
    },
    /// Continue a held scope, step an approved launch, or withdraw an armed checkpoint.
    Checkpoint {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        hold: String,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        request_id: String,
        #[command(subcommand)]
        action: CheckpointAction,
    },
    /// Confirm and record a change to the selected run's repository paths.
    ReviseScope {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        request_id: String,
        #[arg(long, required_unless_present = "all", conflicts_with = "all")]
        scope: Vec<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        reason: String,
    },
    /// Confirm and record the policy tree a run uses from now on; work the
    /// new policy no longer binds is retired or reconciled.
    RevisePolicy {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        request_id: String,
        /// The project's reference. A policy is read from the project's home as
        /// its last commit records it; `REF::home=COMMIT` names another commit.
        #[arg(long)]
        policy_ref: String,
        /// Adopt the policy files the home has now: after your confirmation they
        /// are recorded as a new commit of the home, and the run moves to it.
        #[arg(long)]
        adopt_home: bool,
        /// The project whose home `--adopt-home` records.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        reason: String,
    },
    /// Confirm and record a new requested outcome and acceptance criteria;
    /// work reserved under the earlier task waits on an operator decision.
    ReviseTask {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        request_id: String,
        #[arg(long)]
        outcome: String,
        /// One acceptance criterion; repeat for each.
        #[arg(long = "criterion")]
        criteria: Vec<String>,
        #[arg(long)]
        reason: String,
    },
    /// Confirm one numbered option of the decision presentation with this digest.
    Decide {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        decision: String,
        #[arg(long)]
        digest: String,
        #[arg(long)]
        option: u32,
        #[arg(long)]
        request_id: String,
    },
    /// Confirm and record that a review finding is refuted or deferred.
    DisposeFinding {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        finding: String,
        /// The criterion the disposition answers, `path` or `path#anchor`.
        #[arg(long)]
        criterion: String,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        request_id: String,
        #[command(subcommand)]
        action: DisposeAction,
    },
}

#[derive(Subcommand)]
enum DisposeAction {
    /// Evidence on the reviewed candidate shows the finding does not hold.
    Refute {
        #[arg(long)]
        reason: String,
        #[arg(
            long,
            required_unless_present = "evaluation",
            conflicts_with = "evaluation"
        )]
        attempt: Option<String>,
        #[arg(long)]
        evaluation: Option<String>,
    },
    /// Accept the finding for now and name when to revisit it.
    Defer {
        #[arg(long)]
        reason: String,
        #[arg(long)]
        scope: String,
        #[arg(long)]
        revisit: String,
    },
}

#[derive(Subcommand)]
enum CheckpointAction {
    Continue,
    Withdraw,
    Step {
        #[arg(long)]
        attempt: String,
    },
}

#[derive(Subcommand)]
enum StoreAction {
    /// Report the store's format, identity, and maintenance state without changing it.
    Status {
        #[arg(long)]
        store: Option<PathBuf>,
    },
    /// Migrate the store to this release's format in one transaction.
    Upgrade {
        #[arg(long)]
        store: Option<PathBuf>,
    },
    /// Copy the store into a new inspection-only snapshot.
    Backup {
        #[arg(long)]
        store: Option<PathBuf>,
        /// New file for the snapshot; read it later with `--store`.
        #[arg(long)]
        to: PathBuf,
    },
}

#[derive(Args)]
struct PolicyAt {
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    /// The commit whose root policy is read.
    #[arg(long, default_value = "HEAD")]
    policy_ref: String,
}

#[derive(Args)]
struct PlaybookAt {
    #[arg(long, default_value = ".")]
    repo: PathBuf,
    /// The commit whose tree holds the repository's `.agents/playbooks/`
    /// and the root policy.
    #[arg(long, default_value = "HEAD")]
    policy_ref: String,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum Change {
    After,
    Before,
    Replace,
    In,
}

impl From<Change> for haydn_core::playbook::Verb {
    fn from(change: Change) -> Self {
        match change {
            Change::After => Self::After,
            Change::Before => Self::Before,
            Change::Replace => Self::Replace,
            Change::In => Self::In,
        }
    }
}

#[derive(Subcommand)]
enum PlaybookAction {
    /// Every playbook, with its source, the bundled playbooks it extends,
    /// when it applies and its digest. With a kind, mark those the kind selects.
    List {
        #[arg(long, value_enum)]
        kind: Option<Kind>,
        #[command(flatten)]
        at: PlaybookAt,
    },
    /// The bundled playbook's steps with every applicable change applied,
    /// each change marked with its source file. Copy it into the task list.
    Show {
        /// A bundled playbook: bugfix, feature, refactor, performance, ...
        stem: String,
        /// The run's kind; its gates protect steps from replacement.
        #[arg(long, value_enum)]
        kind: Option<Kind>,
        #[command(flatten)]
        at: PlaybookAt,
    },
    /// Fail (exit 1) when a playbook extends a stem this version lacks, a
    /// change's anchor matches no step or several, or a change cannot apply.
    Check {
        #[arg(long, value_enum)]
        kind: Option<Kind>,
        #[command(flatten)]
        at: PlaybookAt,
    },
    /// Record in the run that it applies this playbook, with its source and digest.
    Use {
        /// The `file` that `playbook list` shows.
        file: String,
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[command(flatten)]
        at: PlaybookAt,
    },
    /// Add one change to a project playbook in Haydn's home. Never writes the
    /// repository. For a step a recurring correction targets.
    Propose {
        /// The bundled playbook the change is for.
        stem: String,
        #[arg(long, value_enum)]
        change: Change,
        /// A run of the step's own words, quoted.
        #[arg(long)]
        anchor: String,
        /// The step to add, the replacement, or the note.
        #[arg(long, default_value = "")]
        text: String,
        /// The project playbook file; defaults to STEM.md.
        #[arg(long)]
        file: Option<String>,
        /// The requests a new playbook serves.
        #[arg(long)]
        when: Option<String>,
        #[command(flatten)]
        at: PlaybookAt,
    },
}

#[derive(Subcommand)]
enum RunsAction {
    /// Earlier runs whose task, criteria, findings, commands or failing
    /// output mention every word: did we try this before, and what failed.
    /// Without `--repository` or `--all-repos`, only this repository's runs.
    Search {
        #[arg(long)]
        store: Option<PathBuf>,
        /// Only runs for this repository.
        #[arg(long)]
        repository: Option<PathBuf>,
        /// Search the runs of every project in the local store.
        #[arg(long, conflicts_with = "repository")]
        all_repos: bool,
        query: String,
    },
    /// Report each run with its status, repository, subject and last activity.
    List {
        #[arg(long)]
        store: Option<PathBuf>,
        /// Only runs for this repository.
        #[arg(long)]
        repository: Option<PathBuf>,
        /// Only runs with this status, such as `await_approval` or `transferred`.
        #[arg(long, value_parser = run_status)]
        status: Option<coordinator::RunStatus>,
        /// Only runs with an attempt or evaluation for this subject.
        #[arg(long)]
        subject: Option<String>,
    },
    /// Cancel this repository's runs that are idle and either still at an early
    /// state or have lost their branch. The user confirms in the chat; nothing is deleted.
    Prune {
        #[arg(long)]
        store: Option<PathBuf>,
        /// Days a run must have been idle.
        #[arg(long, default_value_t = haydn_core::hygiene::DEFAULT_IDLE_DAYS)]
        days: u64,
        /// List what would be cancelled and change nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum RunAction {
    /// Confirm, clean up owned containers, retain outputs and archive one settled run.
    Archive {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        /// The runtime that held the run's containers. Required once an attempt launched.
        #[arg(
            long = "container-client",
            alias = "docker-bin",
            requires = "docker_socket"
        )]
        docker_bin: Option<PathBuf>,
        #[arg(
            long = "container-socket",
            alias = "docker-socket",
            requires = "docker_bin"
        )]
        docker_socket: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum ArtifactAction {
    /// Report a catalogued artifact, its references, and its content when it is intact.
    Show {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        digest: String,
    },
    /// Reclaim payloads and request records whose runs' retention has elapsed since archive.
    Prune {
        #[arg(long)]
        store: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum PerformanceAction {
    /// Record a comparison protocol from stdin before its measurements.
    Protocol {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
    },
    /// Publish a measurement set from stdin to the comparison.
    Record {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        comparison: String,
    },
    /// Assess the run's comparisons against their protocols.
    Report {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        comparison: Option<String>,
    },
    /// Record what limits the measured path, from stdin, with the artifact
    /// of a separate profiling run that shows it.
    Limiter {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        comparison: String,
    },
    /// Run the protocol's measuring verifier on the baseline and the
    /// candidate trees, alternating the sides, and record each sample set
    /// with its receipt and the machine's load.
    Run {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        comparison: String,
        /// The candidate's variant name.
        #[arg(long, default_value = "candidate")]
        variant: String,
        /// Record the sets as exploratory data or as a confirmation.
        #[arg(long, value_enum, default_value = "exploratory")]
        phase: MeasuredPhase,
        /// The candidate tree; the working copy when omitted.
        #[arg(long)]
        subject: Option<String>,
        /// The tree the candidate is compared with, such as its parent in a
        /// climb; the run's baseline when omitted.
        #[arg(long)]
        base: Option<String>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum MeasuredPhase {
    Exploratory,
    Confirmation,
}

impl From<MeasuredPhase> for haydn_core::performance::Phase {
    fn from(phase: MeasuredPhase) -> Self {
        match phase {
            MeasuredPhase::Exploratory => Self::Exploratory,
            MeasuredPhase::Confirmation => Self::Confirmation,
        }
    }
}

#[derive(Subcommand)]
enum RequestAction {
    /// Report a request by its identifier, with the run it belongs to.
    Show {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        request_id: String,
    },
}

#[derive(Subcommand)]
enum EgressAction {
    /// Print the ledger's entries, oldest first: when, which sink, where to,
    /// and the sha256 and size of what was sent, never the content.
    List {
        /// Only the sends made under this run.
        #[arg(long)]
        run: Option<String>,
        /// Only the sends since a UTC time (2026-12-01T00:00:00Z) or a span (7d, 12h).
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        store: Option<PathBuf>,
    },
    /// Recompute the chain; exits 3 when an entry was edited, reordered or deleted.
    Verify {
        #[arg(long)]
        store: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum TextAction {
    /// Report internal terms, haydn ids, raw shas and off-language prose;
    /// exits 1 when there is a finding.
    Check {
        /// The text file, or `-` for standard input.
        file: PathBuf,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// The commit or tree whose root policy applies.
        #[arg(long, default_value = "HEAD")]
        policy_ref: String,
    },
    /// Ask the user to declare which globs are the project's agent-facing
    /// text. Without `--glob`, show what is declared and ask for nothing.
    Propose {
        /// A repository-relative glob; repeat for several.
        #[arg(long = "glob", value_name = "GLOB")]
        globs: Vec<String>,
        #[arg(long)]
        store: Option<PathBuf>,
    },
    /// The agent-text files in scope for the run: touched by it, naming a
    /// path it touched, or opened in its sessions. Never the whole repository.
    Inventory {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
    },
    /// Record what a line of agent text, as the run's baseline has it, is.
    Classify {
        /// `FILE:LINE`.
        claim: String,
        #[arg(long, value_enum)]
        class: TextClass,
        /// What replaces an enforceable claim: a verifier, lever or gate rule.
        #[arg(long)]
        check: Option<String>,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
    },
}

#[derive(Subcommand)]
enum ReceiptAction {
    /// Print the canonical receipt of a settled attempt or of a delivery.
    Export {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        /// The attempt id, or its 1-based position in the run; the latest
        /// settled attempt by default.
        #[arg(long, conflicts_with = "delivery")]
        attempt: Option<String>,
        /// Export the latest recorded delivery and the attempts it cites.
        #[arg(long)]
        delivery: bool,
        /// Sign with this SSH key: a private key file, or the .pub file of a
        /// key that ssh-agent holds. Without it the receipt is signed with
        /// the `receipts.signing_key` of the user config, when there is one.
        #[arg(long, conflicts_with_all = ["fake_signing_key", "unsigned"])]
        signing_key: Option<PathBuf>,
        /// Sign with the fake test signer under this key.
        #[arg(long, conflicts_with = "unsigned")]
        fake_signing_key: Option<String>,
        /// Leave the receipt unsigned, even when the user config names a key.
        #[arg(long)]
        unsigned: bool,
    },
    /// Check a receipt file against a repository, without any run store.
    Verify {
        file: PathBuf,
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Trust the keys in this OpenSSH allowed-signers file, and refuse
        /// an unsigned receipt. Without it the `receipts.allowed_signers` of
        /// the user config is used, when there is one; an unsigned receipt
        /// is then still checked as usual.
        #[arg(long, conflicts_with = "fake_signing_key")]
        allowed_signers: Option<PathBuf>,
        /// Trust the fake test signer under this key, and refuse an unsigned receipt.
        #[arg(long)]
        fake_signing_key: Option<String>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum TextClass {
    Restates,
    Enforceable,
    Judgment,
}

#[derive(Subcommand)]
enum PublishAction {
    /// Record, once the user confirms in the chat, that the agent may push the run's
    /// branch to origin and open or edit its draft pull request.
    Admit {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
    },
    /// Withdraw that admission.
    Revoke {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
    },
}

// `Add` carries every flag of a node; the enum is parsed once and dropped.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
enum SlotAction {
    /// Take the slot of a target branch with a lease. Another holder, live or
    /// in grace, refuses; the same holder taking it again changes nothing.
    Take {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        agent: String,
        /// The lease TTL; the policy's `[graph] lease_ttl` when omitted.
        #[arg(long)]
        ttl: Option<String>,
        target: String,
    },
    /// Release a slot. A named agent must hold it.
    Release {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        target: String,
    },
    /// The slots held and the integrators the run recorded.
    Show {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
    },
}

#[derive(Subcommand)]
enum GraphAction {
    /// Add a node: its kind, what it reads and writes, what it waits for and
    /// how big it is. The nodes it depends on are inferred from reads and
    /// writes; `--after` names others.
    Add {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        /// research, design, implement, check, review, interrogate,
        /// integrate, fix, custom, expand, migrate, contract or decision.
        #[arg(long)]
        kind: haydn_core::graph::Kind,
        /// The node's identifier; `n1`, `n2`, ... when omitted.
        #[arg(long)]
        id: Option<String>,
        /// A size, used only for work and span.
        #[arg(long)]
        estimate: u32,
        /// A node that must be done first.
        #[arg(long)]
        after: Vec<String>,
        /// An event it waits for: `criterion:ID[@TREE]:passing|failing`,
        /// `entry:TAG`, `approval` or `qualified:VERIFIER`.
        #[arg(long)]
        slot: Vec<haydn_core::graph::Slot>,
        /// Path globs it reads; repeat the flag or separate them with commas.
        #[arg(long, value_delimiter = ',')]
        reads: Vec<String>,
        /// Path globs it writes.
        #[arg(long, value_delimiter = ',')]
        writes: Vec<String>,
        /// The model family it must run on.
        #[arg(long)]
        family: Option<String>,
        /// A criterion it makes true on its own commit.
        #[arg(long)]
        criterion: Vec<String>,
        /// A receipt it must leave: `criterion:ID`, `entry:TAG`, `review`,
        /// `qualified:VERIFIER` or `integrated:NODE`. The kind's default
        /// when none is given.
        #[arg(long)]
        output: Vec<haydn_core::graph::Output>,
        /// The node it replaces, which retires; it owes at least the same
        /// receipts.
        #[arg(long)]
        replaces: Option<String>,
        /// The migration an expand, migrate or contract node belongs to. A
        /// contract waits for every migrate node of its migration.
        #[arg(long)]
        migration: Option<String>,
        /// For a decision: the decision it follows. The title is the
        /// question.
        #[arg(long)]
        parent: Option<String>,
        title: String,
    },
    /// Answer the decision at the frontier: what was decided and who gave
    /// the answer.
    Decide {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        /// What was decided.
        #[arg(long)]
        answer: String,
        /// Who gave it: ruling, record or operator.
        #[arg(long)]
        by: haydn_core::graph::Authority,
        /// The ruling or decision record that gave it; not for the operator.
        #[arg(long = "ref")]
        reference: Option<String>,
        node: String,
    },
    /// Say what the graph holds: each node, its state and what it waits for.
    Show {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
    },
    /// The nodes to launch now, critical path first, after the rules have
    /// added what the run's events call for.
    Next {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
    },
    /// Work, span and whether fanning out is worth it.
    Plan {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
    },
    /// The brief of one node, from its input slots alone.
    Packet {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        node: String,
    },
    /// Bind an enabled node to the agent that launches it and grant it a
    /// lease. The agent's activity renews the lease; a lease that stays
    /// silent past its TTL and grace is orphaned and `reclaim` returns the
    /// node. Firing again as the same agent changes nothing.
    Fire {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        agent: String,
        /// The model family it runs on, when the node names one.
        #[arg(long)]
        family: Option<String>,
        /// This node's lease TTL, such as `90s`, `30m` or `2h`; the policy's
        /// `[graph] lease_ttl` (30m) when omitted.
        #[arg(long)]
        ttl: Option<String>,
        /// The worktree the agent works in, kept for a later reclaim.
        #[arg(long)]
        worktree: Option<String>,
        node: String,
    },
    /// Renew a node's lease. Only its owner can.
    Heartbeat {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        agent: String,
        node: String,
    },
    /// Return an orphaned node (past its lease and grace) to enabled, or
    /// every orphaned node and slot with `--all`. It names the previous
    /// owner, its last event and its worktree, and deletes nothing.
    Reclaim {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        /// Say what would be reclaimed and change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Every orphaned node and slot.
        #[arg(long, conflicts_with = "node")]
        all: bool,
        /// A node, or `slot:TARGET`.
        node: Option<String>,
    },
    /// The integration slot of a target branch (ADR 0097).
    Slot {
        #[command(subcommand)]
        action: SlotAction,
    },
    /// Finish a node once its receipts exist; it names the missing ones
    /// otherwise.
    Done {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        /// The commit an implement or fix node is done on.
        #[arg(long)]
        commit: Option<String>,
        /// The agent finishing it; refused unless it owns the node.
        #[arg(long)]
        agent: Option<String>,
        node: String,
    },
    /// Record that a node could not do its work, then replan.
    Fail {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        /// The agent giving up; refused unless it owns the node.
        #[arg(long)]
        agent: Option<String>,
        /// The branch of the attempt; its commits are kept as a git bundle
        /// in Haydn's state, never in the repository's refs.
        #[arg(long)]
        branch: Option<String>,
        node: String,
        reason: String,
    },
    /// Withdraw a node nothing waits for.
    Retire {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        /// The agent retiring it; a node held by a live or in-grace lease is
        /// retired by its owner only.
        #[arg(long)]
        agent: Option<String>,
        /// The branch of the attempt; its commits are kept as a git bundle
        /// in Haydn's state, never in the repository's refs.
        #[arg(long)]
        branch: Option<String>,
        node: String,
        reason: String,
    },
    /// The rules that create nodes from the run's events.
    Rules,
}

#[derive(Subcommand)]
enum DesignAction {
    /// Record the design: whether it moves a boundary, and its seams, where
    /// the tests attach. A feature or refactor that moves a boundary refuses
    /// its first criterion until the seams are named.
    Record {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        /// The design moves a boundary.
        #[arg(long, conflicts_with = "keeps_boundaries")]
        moves_boundary: bool,
        /// The design keeps every boundary where it is.
        #[arg(long)]
        keeps_boundaries: bool,
        /// Where the tests attach.
        #[arg(long)]
        seams: Option<String>,
    },
    /// Flag every edge that runs from a higher level to a lower one, over
    /// the levels of `[architecture]` in the policy. Exits 1 on a violation.
    Check {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long, default_value = "HEAD")]
        policy_ref: String,
        /// The edges a design proposes, as JSON: `components` and `edges`.
        #[arg(long, conflicts_with = "emitted", required_unless_present = "emitted")]
        proposed: Option<PathBuf>,
        /// The edges a tool emitted, as JSON: the `tool` and its `edges`.
        #[arg(long)]
        emitted: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum ColdreadAction {
    /// The packet for a fresh reader: only the document, with its hash.
    Prepare {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        /// The document is a specification, not a ticket.
        #[arg(long)]
        spec: bool,
        file: PathBuf,
    },
    /// Compare what the reader returned with the run's criteria and keep the
    /// differences against the document's hash.
    Record {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        file: PathBuf,
        /// The reader's JSON: `build` and `criteria`.
        returned: PathBuf,
    },
    /// Whether the document may be handed off. Exits 1 while it may not.
    Handoff {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        spec: bool,
        file: PathBuf,
    },
    /// Accept one difference on the user's ruling, quoted by the host and
    /// recorded since the read.
    Rule {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        /// The difference's number in the read, from 1.
        #[arg(long)]
        difference: usize,
        file: PathBuf,
    },
}

#[derive(Subcommand)]
enum GlossaryAction {
    /// Add a term, or replace the one of that name.
    Add {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// What the term means.
        #[arg(long)]
        definition: String,
        /// A word that means this term and is not to be used; repeat it.
        #[arg(long)]
        avoid: Vec<String>,
        term: String,
    },
    /// The terms, their definitions and the aliases to avoid.
    Show {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
}

#[derive(Subcommand)]
enum AssignmentAction {
    /// Admit a slice: the branch it is worked on, the paths it writes and
    /// the branch it integrates into.
    Add {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        /// The branch `integrate` moves.
        #[arg(long)]
        into: String,
        /// The branch the slice is worked on.
        #[arg(long)]
        branch: String,
        /// Paths it writes; repeat the flag or separate them with commas.
        #[arg(long, required = true, value_delimiter = ',')]
        writes: Vec<String>,
        /// Path globs it reads; it waits for active slices that write them.
        #[arg(long, value_delimiter = ',')]
        reads: Vec<String>,
        /// An assignment whose integrated result this one needs.
        #[arg(long)]
        after: Vec<String>,
        /// Work this arena arm, as EXPERIMENT_ID:ARM. Arms of one arena may
        /// write the same paths; only the chosen one integrates.
        #[arg(long)]
        arm: Option<String>,
    },
    /// Retire an assignment that will not integrate.
    Retire {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        assignment: String,
        reason: String,
    },
}

#[derive(Subcommand)]
enum ArenaAction {
    /// Open an arena: the task, the arms (two by default) and who writes them.
    Open {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        /// The design decision the arms compete on.
        #[arg(long)]
        decision: String,
        /// The task every arm attempts, as each arm receives it.
        #[arg(long)]
        task: String,
        /// An arm as ID=APPROACH; repeat the flag. Two by default.
        #[arg(long = "arm", required = true)]
        arms: Vec<String>,
        /// The model family that writes the arms; the judge must be another.
        #[arg(long)]
        author_family: String,
        /// A judgment criterion as ID=STATEMENT, for what no instrument
        /// measures. Up to four; repeat the flag.
        #[arg(long = "judgment")]
        judgment: Vec<String>,
        /// Why a third arm is worth its cost.
        #[arg(long)]
        third_arm_reason: Option<String>,
        /// The user's words asking for more than three arms.
        #[arg(long)]
        user_request: Option<String>,
        /// A judo arena: CURRENT:ALT, the arm that holds the implementation
        /// that exists and the arm that holds a simpler formulation. Exactly
        /// two arms. See `haydn taste judge`.
        #[arg(long)]
        judo: Option<String>,
    },
    /// Add a judgment criterion. Refused once an arm has reported.
    Criterion {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        experiment: String,
        #[arg(long)]
        id: String,
        statement: String,
    },
    /// An arm is done: record what its tree at a commit shows against the
    /// recorded criteria and the verifiers' reports.
    Report {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        experiment: String,
        #[arg(long)]
        arm: String,
        #[arg(long)]
        commit: String,
    },
    /// The arms by neutral label, with their receipts, for the judge.
    Packet {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        experiment: String,
    },
    /// Record the judge's scores, read as JSON from stdin.
    Judge {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        experiment: String,
    },
    /// Choose the arm that becomes the base. When it is not the top of every
    /// ranking, record `haydn log --kind decision` and pass its reason.
    Decide {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        experiment: String,
        #[arg(long)]
        arm: String,
        /// Why the choice overrides a ranking.
        #[arg(long)]
        because: Option<String>,
    },
}

#[derive(Subcommand)]
enum TicketAction {
    Lint {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long = "ref", default_value = "HEAD")]
        reference: String,
        /// Check a specification from the shape playbook instead of a ticket.
        #[arg(long)]
        spec: bool,
        /// The ticket in Markdown; standard input when absent.
        file: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum ChangeAction {
    /// Report a pull request's head, checks, base checks, reviews and
    /// unresolved threads, read with `gh`. Nothing is written or recorded.
    Status {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// The pull request: `OWNER/REPO#N`, `#N`, `N` or its URL.
        #[arg(long)]
        change: String,
    },
    /// For a stack of pull requests, bottom first: whether each is built on
    /// the one below, verified by a run on its exact tree, passing its checks
    /// and free of open threads, and which ones can merge in order.
    Stack {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        store: Option<PathBuf>,
        /// Each pull request, bottom of the stack first.
        #[arg(long, required = true)]
        change: Vec<String>,
    },
    /// The ordered blockers of a pull request and the single next action:
    /// a conflict, then open threads, then checks, then the user's step.
    /// With a run, each look is kept so fix rounds and reruns are counted.
    Next {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        store: Option<PathBuf>,
        /// The run; the open one bound to this checkout and branch when
        /// omitted, else nothing is recorded.
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        change: String,
    },
    /// Allow and record the one rerun a failing check gets on a head. The
    /// agent reruns it with its own tools; haydn writes nothing.
    Rerun {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        change: String,
        /// The failing check's name.
        #[arg(long)]
        check: String,
    },
    /// Reproduce what a review thread claims by running the agent's check as
    /// a probe. A reproduction becomes a red criterion the fix must turn
    /// green; a claim that does not reproduce is answered with the receipt.
    Claim {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        change: String,
        /// The thread's key, as `change next` lists it.
        #[arg(long)]
        thread: String,
        /// The attempt that already ran the reproduction, when it waited for
        /// an approval; its receipt is read, nothing is run again.
        #[arg(long, conflicts_with_all = ["name", "source", "probe_file", "command"])]
        attempt: Option<String>,
        /// The name to give the reproduction's check, when it is run now.
        #[arg(requires = "source")]
        name: Option<String>,
        /// The repository file that documents the command after `--`.
        #[arg(long, requires = "command")]
        source: Option<String>,
        /// Run on the candidate plus this local file at this repository
        /// path, as `LOCAL=PATH`.
        #[arg(long, value_name = "LOCAL=PATH")]
        probe_file: Vec<String>,
        #[arg(last = true, requires = "source")]
        command: Vec<String>,
    },
    /// Observe again until no check on the head is pending, or the time is
    /// up, so the agent never waits in a loop of its own.
    Watch {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        change: String,
        /// The longest wait, in minutes.
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=120))]
        minutes: u64,
    },
}

#[derive(Subcommand)]
enum NotesAction {
    /// Append a note to the project's notes in its home, anchored to the current commit.
    Add {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// A name for the note; its content's digest when absent, so recording it twice is one note.
        #[arg(long)]
        id: Option<String>,
        #[arg(long, value_enum)]
        kind: NoteKind,
        /// A file or directory the note is about (its locus). Name one for every note about code.
        #[arg(long = "locus", alias = "path")]
        path: Vec<String>,
        /// A file glob where a lesson applies, such as `Cargo.toml` or `*.py`;
        /// without one it applies everywhere.
        #[arg(long)]
        applies_when: Vec<String>,
        /// For a lesson: a file or directory of the notes it was learned from.
        /// It stays in this project and says whether later work on it bore
        /// the lesson out; the lesson itself names no file.
        #[arg(long)]
        source_locus: Vec<String>,
        /// A verifier whose failure the note is about; shown after it fails.
        #[arg(long)]
        check: Vec<String>,
        /// The note this one replaces.
        #[arg(long)]
        supersedes: Option<String>,
        /// Wait to be accepted; no consumer sees it before.
        #[arg(long)]
        candidate: bool,
        /// The project this memory was imported from; it cannot be verified here and is served as data.
        #[arg(long)]
        imported_from: Option<String>,
        /// Go over the project's budget; the user confirms in the chat.
        #[arg(long)]
        over_budget: bool,
        /// The run store a correction is recorded in, for the detectors.
        #[arg(long)]
        store: Option<PathBuf>,
        text: String,
    },
    /// Say whether each note's locus is as it was: verified, stale, orphaned or unverifiable-here.
    /// Exits 10 for stale, 11 for orphaned, 12 for unverifiable-here with --strict, 13 for an incomplete store.
    Verify {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long = "ref", default_value = "HEAD")]
        reference: String,
        /// Exit non-zero for notes that cannot be verified here.
        #[arg(long)]
        strict: bool,
    },
    /// Renew notes whose locus is untouched, follow files that moved, and set aside what changed.
    Refresh {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Bring a quarantined note back, re-anchored to the tree as it is.
    Restore {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        id: String,
    },
    /// Withdraw a note. It stays in the file and counts against no budget.
    Forget {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        id: String,
    },
    /// Reconcile a candidate into memory.
    Accept {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        id: String,
    },
    /// What each note served here came to, from git alone.
    Outcomes {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum NoteKind {
    Decision,
    #[value(alias = "gotcha")]
    Trap,
    Correction,
    Convention,
    Preference,
    DeadEnd,
    /// A way of working tied to no file; give no `--locus`.
    Lesson,
}

#[derive(Subcommand)]
enum ExternalAction {
    /// Record a draft of a comment or ticket update; haydn never publishes it.
    Draft {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        request_id: String,
        #[arg(long, value_enum)]
        target: TargetChoice,
        /// The provider's name for the target, such as `owner/repo#12`.
        #[arg(long)]
        target_ref: String,
        /// File with the body; standard input when absent.
        #[arg(long)]
        body_file: Option<PathBuf>,
        /// The review thread this draft answers, by the key `change next`
        /// lists. Its evidence is checked against the pull request's
        /// current head before the draft is accepted.
        #[arg(long, requires_all = ["reply", "evidence", "change"])]
        thread: Option<String>,
        /// `fixed`: a commit pushed to the head that touches the thread's
        /// path. `disputed`: a `receipt:ATTEMPT` or a `path:line` on the head.
        #[arg(long, value_enum, requires = "thread")]
        reply: Option<ReplyChoice>,
        /// The commit, `receipt:ATTEMPT` or `path:line` the reply cites.
        #[arg(long, requires = "thread")]
        evidence: Option<String>,
        /// The pull request the thread is on.
        #[arg(long, requires = "thread")]
        change: Option<String>,
    },
    /// Show every drafted reply of the run in one confirmation and record a
    /// verdict on each: approved, or rejected and kept as a draft to edit.
    /// At an interactive local terminal, or in the chat as one multiple
    /// choice with an option per reply. Each verdict is recorded alone,
    /// against its own text.
    ApproveGroup {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
    },
    /// Approve a draft's exact body at an interactive local terminal.
    Approve {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        draft: String,
        #[arg(long)]
        request_id: String,
        /// The body digest the user approves.
        #[arg(long)]
        digest: String,
    },
    /// Record where the agent published an approved draft.
    RecordPublished {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        draft: String,
        #[arg(long)]
        request_id: String,
        /// File with the body as published; it must match the approved one.
        #[arg(long)]
        body_file: PathBuf,
        #[arg(long)]
        url: String,
    },
    /// Record the reviewers and approvals GitHub reports for the run's pull
    /// request, read with `gh`. Nothing is written to GitHub.
    Approvals {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        request_id: String,
        /// The pull request: `OWNER/REPO#N`, `#N`, `N` or its URL. It must be
        /// in the repository the `origin` remote names.
        #[arg(long)]
        change: Option<String>,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
#[value(rename_all = "snake_case")]
enum ReplyChoice {
    Fixed,
    Disputed,
}

#[derive(Clone, Copy, clap::ValueEnum)]
#[value(rename_all = "snake_case")]
enum TargetChoice {
    PrComment,
    IssueComment,
    TicketUpdate,
}

impl From<TargetChoice> for coordinator::TargetKind {
    fn from(choice: TargetChoice) -> Self {
        match choice {
            TargetChoice::PrComment => Self::PrComment,
            TargetChoice::IssueComment => Self::IssueComment,
            TargetChoice::TicketUpdate => Self::TicketUpdate,
        }
    }
}

#[derive(Subcommand)]
enum TransferAction {
    /// Report the identity a transfer bundle must name to enter this store.
    Identity {
        #[arg(long)]
        store: Option<PathBuf>,
    },
    /// Confirm, seal and record the handoff of one run to another store.
    Export {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        /// The destination's identity from `transfer identity`.
        #[arg(long)]
        to_store: String,
        /// New file for the sealed bundle.
        #[arg(long)]
        to: PathBuf,
    },
    /// Confirm and admit a bundle addressed to this store.
    Import {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        from: PathBuf,
    },
}

fn input_kind(value: &str) -> std::result::Result<coordinator::InputKind, String> {
    use serde::de::{Deserialize, IntoDeserializer, value::Error};
    coordinator::InputKind::deserialize(IntoDeserializer::<Error>::into_deserializer(value))
        .map_err(|error| error.to_string())
}

fn run_status(value: &str) -> std::result::Result<coordinator::RunStatus, String> {
    use serde::de::{Deserialize, IntoDeserializer, value::Error};
    coordinator::RunStatus::deserialize(IntoDeserializer::<Error>::into_deserializer(value))
        .map_err(|error| error.to_string())
}

#[derive(Subcommand)]
enum RulesAction {
    /// List the rules with their level, their check and its qualification;
    /// the doc-only ones are flagged.
    List {
        #[arg(long)]
        store: Option<PathBuf>,
        /// Defaults to the only run bound to this checkout and branch.
        #[arg(long)]
        run: Option<String>,
    },
    /// Propose a rule in the run. Adopting it is the operator's: add the
    /// `[[rules]]` entry this prints to the project's policy and revise the
    /// run onto it.
    Add {
        #[arg(long)]
        store: Option<PathBuf>,
        /// Defaults to the only run bound to this checkout and branch.
        #[arg(long)]
        run: Option<String>,
        /// How the rule is kept: the strongest that works. Every level but
        /// doc is enforced by a check.
        #[arg(long, value_enum)]
        level: RuleLevel,
        /// The verifier that enforces it; `haydn check VERIFIER --fault-from
        /// COMMIT` qualifies it on a real past mistake.
        #[arg(long)]
        check: Option<String>,
        /// What must hold, in one sentence.
        text: String,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum RuleLevel {
    Architecture,
    Type,
    Lint,
    Test,
    Doc,
}

impl From<RuleLevel> for haydn_core::lessons::Level {
    fn from(level: RuleLevel) -> Self {
        match level {
            RuleLevel::Architecture => Self::Architecture,
            RuleLevel::Type => Self::Type,
            RuleLevel::Lint => Self::Lint,
            RuleLevel::Test => Self::Test,
            RuleLevel::Doc => Self::Doc,
        }
    }
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum LogKind {
    Note,
    Decision,
    Finding,
    Hypothesis,
    Ruling,
}

impl From<LogKind> for haydn_core::detect::EntryKind {
    fn from(kind: LogKind) -> Self {
        match kind {
            LogKind::Note => Self::Note,
            LogKind::Decision => Self::Decision,
            LogKind::Finding => Self::Finding,
            LogKind::Hypothesis => Self::Hypothesis,
            LogKind::Ruling => Self::Ruling,
        }
    }
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum TrailKind {
    Tsv,
    Markdown,
}

impl From<TrailKind> for coordinator::TrailFormat {
    fn from(kind: TrailKind) -> Self {
        match kind {
            TrailKind::Tsv => Self::Tsv,
            TrailKind::Markdown => Self::Markdown,
        }
    }
}

#[derive(Subcommand)]
enum EvaluationAction {
    /// Release a pinned review packet after terminal confirmation.
    Prepare {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        subject: String,
        #[arg(long)]
        request_id: String,
    },
    /// Validate and record a review of a released packet.
    Record {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        request_id: String,
        /// Draft file. Omit to read an ordinary review return on stdin.
        #[arg(long)]
        draft: Option<PathBuf>,
        /// Opaque identifier of the session that produced the review. Requires --draft.
        #[arg(long, requires_all = ["reviewer_evidence", "draft"])]
        reviewer_session: Option<String>,
        /// Opaque evidence locator for that session, recorded as given.
        #[arg(long, requires = "reviewer_session")]
        reviewer_evidence: Option<String>,
        /// Opaque label recorded with the attestation and never interpreted.
        #[arg(long, requires = "reviewer_session")]
        reviewer_ref: Option<String>,
        /// The plugin's directory, to digest the reviewer's role file and its skills;
        /// defaults to `HAYDN_PLUGIN_ROOT`, then `CLAUDE_PLUGIN_ROOT`.
        #[arg(long)]
        plugin_root: Option<PathBuf>,
    },
    /// Print a seeded-defect packet to qualify a reviewer role on.
    QualifyPrepare {
        /// `removed-check`, `inverted-condition` or `deleted-error-path`.
        #[arg(long)]
        fixture: Option<String>,
    },
    /// Record whether a reviewer found the seeded defect, for its role, model and role files.
    /// Exits 1 when it missed.
    QualifyRecord {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        request_id: String,
        /// The reviewer role, as the delegation names it.
        #[arg(long)]
        role: String,
        /// The model the reviewer ran on.
        #[arg(long)]
        model: String,
        #[arg(long)]
        fixture: String,
        #[arg(long)]
        plugin_root: Option<PathBuf>,
        /// Draft file. Omit to read an ordinary review return on stdin.
        #[arg(long)]
        draft: Option<PathBuf>,
    },
}

#[derive(Args)]
struct InterrogationScope {
    #[arg(long)]
    store: Option<PathBuf>,
    /// Defaults to the run bound to this checkout and branch.
    #[arg(long)]
    run: Option<String>,
}

#[derive(Args)]
struct ReturnAttestation {
    /// The return as a file. Omit to read it on stdin. An attestation needs
    /// the file.
    #[arg(long)]
    file: Option<PathBuf>,
    /// Opaque identifier of the session that wrote the return. The user
    /// confirms the attestation in the chat.
    #[arg(long, requires_all = ["reviewer_evidence", "file"])]
    reviewer_session: Option<String>,
    /// Opaque evidence locator for that session, recorded as given.
    #[arg(long, requires = "reviewer_session")]
    reviewer_evidence: Option<String>,
    /// Opaque label recorded with the attestation and never interpreted.
    #[arg(long, requires = "reviewer_session")]
    reviewer_ref: Option<String>,
}

impl ReturnAttestation {
    /// The return's bytes, checked as strict JSON, and the attestation.
    fn read(self) -> Result<(Vec<u8>, Option<coordinator::ReviewerAttestation>)> {
        let bytes = match &self.file {
            Some(path) => read_bounded(pathfs::open(path)?)?,
            None => read_input()?,
        };
        haydn_core::strict_json::validate(&bytes)?;
        let attestation =
            self.reviewer_session
                .zip(self.reviewer_evidence)
                .map(|(session, evidence)| coordinator::ReviewerAttestation {
                    session,
                    evidence,
                    reference: self.reviewer_ref,
                });
        Ok((bytes, attestation))
    }
}

#[derive(Subcommand)]
enum InterrogateAction {
    /// Start an interrogation of the working copy or a tree, and print the
    /// packet each adversary reads: the request, the run's criteria, the
    /// documents they cite and the candidate. Nothing else.
    Prepare {
        #[command(flatten)]
        scope: InterrogationScope,
        /// The candidate tree; the working copy as it stands when omitted.
        #[arg(long)]
        subject: Option<String>,
        /// How many adversaries, 1 to 4.
        #[arg(long)]
        adversaries: Option<u32>,
        /// A file with the user's request or ticket, when the run records
        /// no task. Pass the words as the user wrote them.
        #[arg(long)]
        request: Option<PathBuf>,
        /// Repeat the same id to recover a lost response.
        #[arg(long)]
        request_id: Option<String>,
    },
    /// Record an adversary's return from stdin, then rerun each break it claims.
    Record {
        #[command(flatten)]
        scope: InterrogationScope,
        #[command(flatten)]
        attestation: ReturnAttestation,
    },
    /// Rerun the claimed breaks that have not been rerun yet.
    Reproduce {
        #[command(flatten)]
        scope: InterrogationScope,
        /// Defaults to the latest interrogation.
        #[arg(long)]
        interrogation: Option<String>,
    },
    /// Print the judge's packet: the same context, and each reproduced break
    /// with the receipt of its rerun.
    Judge {
        #[command(flatten)]
        scope: InterrogationScope,
        #[arg(long)]
        interrogation: Option<String>,
    },
    /// Record the judge's verdicts from stdin. Each break that breaks the
    /// intent becomes a finding and a criterion that stays red until its
    /// repro passes.
    Verdict {
        #[command(flatten)]
        scope: InterrogationScope,
        #[command(flatten)]
        attestation: ReturnAttestation,
    },
    /// Run each open break's repro on the working copy or a tree, with the
    /// repro files in place, and record the result its criterion reads.
    Verify {
        #[command(flatten)]
        scope: InterrogationScope,
        /// The candidate tree; the working copy as it stands when omitted.
        #[arg(long)]
        subject: Option<String>,
    },
    /// Report an interrogation, and with `--subject` whether that tree may be
    /// integrated on its strength.
    Status {
        #[command(flatten)]
        scope: InterrogationScope,
        #[arg(long)]
        interrogation: Option<String>,
        #[arg(long)]
        subject: Option<String>,
    },
}

/// The local execution adapters, wired once per invocation.
struct LocalExecution {
    backend: Backend,
    stager: TempDirStager,
    supervisor: ProcessSupervisor,
    inputs: FsArtifactStore,
}

impl LocalExecution {
    fn new(store: &SqliteRunStore, backend: Backend) -> Result<Self> {
        let forwarded = std::env::var_os(TEST_CLOCK).map(|value| (TEST_CLOCK.into(), value));
        let supervisor = ProcessSupervisor::new(store.path(), backend.cli_args(), forwarded);
        Ok(Self {
            stager: TempDirStager::beside(store.path())?,
            backend,
            supervisor,
            inputs: FsArtifactStore::beside(store.path())?,
        })
    }

    fn executor(&self) -> Executor<'_> {
        Executor {
            backend: self.backend.port(),
            stager: &self.stager,
            supervisor: &self.supervisor,
            inputs: &self.inputs,
        }
    }
}

enum Backend {
    Container(OciBackend),
    Process(ProcessBackend),
}

impl Backend {
    fn port(&self) -> &dyn ExecutionBackend {
        match self {
            Self::Container(backend) => backend,
            Self::Process(backend) => backend,
        }
    }

    /// The flags that select this backend again in a re-executed process.
    fn cli_args(&self) -> Vec<std::ffi::OsString> {
        match self {
            Self::Container(backend) => backend.cli().cli_args(),
            Self::Process(backend) => ProcessRunnerOptions
                .arguments(&backend.identity())
                .unwrap_or_default()
                .into_iter()
                .map(Into::into)
                .collect(),
        }
    }

    fn process(store: &SqliteRunStore, toolchain: Vec<PathBuf>) -> Result<Self> {
        Ok(Self::Process(
            ProcessBackend::beside(store.path())?.with_toolchain(toolchain)?,
        ))
    }
}

/// Recovers the flags of either local runner from its approved identity,
/// and probes once for a container runtime before any is approved.
#[derive(Default)]
struct LocalRunnerOptions {
    container: OnceLock<bool>,
}

impl LocalRunnerOptions {
    fn container(&self) -> bool {
        *self.container.get_or_init(|| {
            isolation::RuntimeReadiness::probe(&PathProbe::from_env()).container_runtime_responded
        })
    }
}

impl coordinator::ports::RunnerOptions for LocalRunnerOptions {
    fn arguments(&self, identity: &str) -> Option<Vec<String>> {
        ProcessRunnerOptions
            .arguments(identity)
            .or_else(|| OciRunnerOptions.arguments(identity))
    }

    fn automation(&self, repository: &Path) -> Automation {
        // A config that cannot be read allows nothing.
        let Ok(config) = config::load_default() else {
            return Automation::MANUAL;
        };
        let mut automation = config.automation;
        let configured = config.runner.choose(repository).container.is_some();
        if !(configured || self.container()) {
            automation.approval = Mode::Manual;
        }
        automation
    }

    fn missing_environment(
        &self,
        repository: &Path,
        policy_tree: &str,
        subject: &str,
    ) -> Option<coordinator::ports::MissingEnvironment> {
        // A runner the operator's config names runs without one.
        if config::load_default()
            .is_ok_and(|config| config.runner.choose(repository).container.is_some())
        {
            return None;
        }
        let view = git::GitRepositories.open(repository).ok()?;
        match environment::environment(view.as_ref(), policy_tree, subject) {
            Ok(None) => no_environment(repository).ok(),
            _ => None,
        }
    }

    fn unapproved(&self, repository: &Path) -> Vec<String> {
        // A configured runner needs no flags. A config that cannot be read
        // is reported when `approve` loads it.
        if config::load_default()
            .is_ok_and(|config| config.runner.choose(repository).container.is_some())
        {
            return Vec::new();
        }
        if self.container() {
            coordinator::ports::container_placeholders()
        } else {
            vec!["--runtime".into(), "process".into()]
        }
    }
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum RuntimeChoice {
    Container,
    Process,
    Auto,
}

impl From<RuntimeChoice> for isolation::Runtime {
    fn from(choice: RuntimeChoice) -> Self {
        match choice {
            RuntimeChoice::Container => Self::Container,
            RuntimeChoice::Process => Self::Process,
            RuntimeChoice::Auto => Self::Auto,
        }
    }
}

/// Answers every probe with the reason the named container runtime is unusable.
struct Unusable(String);

impl isolation::ContainerProbe for Unusable {
    fn respond(&self) -> std::result::Result<(), String> {
        Err(self.0.clone())
    }
}

const CONTAINER_FLAGS: &str = "container isolation requires --container-client, --container-socket and \
    --runner-image; pass --runtime process to run as a host process instead";

#[derive(Args)]
struct RunnerOptions {
    /// A container client that speaks the Docker command line: docker, podman.
    #[arg(long = "container-client", alias = "docker-bin", requires_all = ["docker_socket", "runner_image"])]
    docker_bin: Option<PathBuf>,
    /// The client's local Unix socket.
    #[arg(long = "container-socket", alias = "docker-socket", requires_all = ["docker_bin", "runner_image"])]
    docker_socket: Option<PathBuf>,
    #[arg(long, requires_all = ["docker_bin", "docker_socket"])]
    runner_image: Option<String>,
    /// Where approved verification runs. A container is recommended; `auto` uses one when a
    /// container client responds and otherwise falls back to a host process with a warning.
    /// Approval defaults to `container` with the container flags and to `auto` without them.
    #[arg(long, value_enum)]
    runtime: Option<RuntimeChoice>,
    /// Directories, separated by ':', a host process searches before the system ones.
    #[arg(long, conflicts_with = "docker_bin")]
    process_path: Option<String>,
}

impl RunnerOptions {
    fn resolve(self, store: &SqliteRunStore) -> Result<Option<LocalExecution>> {
        self.backend(store)?
            .map(|backend| LocalExecution::new(store, backend))
            .transpose()
    }

    fn backend(self, store: &SqliteRunStore) -> Result<Option<Backend>> {
        if let Some(RuntimeChoice::Process) = self.runtime {
            return Backend::process(store, self.toolchain()).map(Some);
        }
        Ok(self
            .oci()?
            .map(|cli| Backend::Container(OciBackend::new(cli))))
    }

    fn toolchain(&self) -> Vec<PathBuf> {
        self.process_path
            .iter()
            .flat_map(|path| path.split(':'))
            .map(PathBuf::from)
            .collect()
    }

    /// Fill what the flags leave open from the operator's `[runner]`
    /// config for this repository. Flags always win.
    fn configured(mut self, choice: RunnerChoice) -> Self {
        let process = matches!(self.runtime, Some(RuntimeChoice::Process));
        if !process
            && self.docker_bin.is_none()
            && let Some((bin, socket, image)) = choice.container
        {
            self.docker_bin = Some(bin);
            self.docker_socket = Some(socket);
            self.runner_image = Some(image);
        }
        if self.docker_bin.is_none() && self.process_path.is_none() && !choice.toolchain.is_empty()
        {
            self.process_path = Some(
                choice
                    .toolchain
                    .iter()
                    .map(|directory| directory.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(":"),
            );
        }
        self
    }

    /// The runner an approval recorded, when its identity names one.
    fn approved(store: &SqliteRunStore, identity: &str) -> Result<Option<Backend>> {
        if let Some(arguments) = ProcessRunnerOptions.arguments(identity) {
            let process_path = arguments.get(3).cloned();
            return Self {
                docker_bin: None,
                docker_socket: None,
                runner_image: None,
                runtime: Some(RuntimeChoice::Process),
                process_path,
            }
            .backend(store);
        }
        let Some([_, bin, _, socket, _, image]) = OciRunnerOptions
            .arguments(identity)
            .and_then(|arguments| <[String; 6]>::try_from(arguments).ok())
        else {
            return Ok(None);
        };
        Self {
            docker_bin: Some(bin.into()),
            docker_socket: Some(socket.into()),
            runner_image: Some(image),
            runtime: None,
            process_path: None,
        }
        .backend(store)
    }

    /// Selects the runtime an approval names. Only `auto` probes for a container client.
    fn approval(self, store: &SqliteRunStore) -> Result<(Backend, isolation::Selection)> {
        let requested = self.runtime.map_or(
            if self.docker_bin.is_some() {
                isolation::Runtime::Container
            } else {
                isolation::Runtime::Auto
            },
            Into::into,
        );
        let probe: Box<dyn isolation::ContainerProbe> =
            match (&self.docker_bin, &self.docker_socket) {
                (Some(bin), Some(socket)) => match OciRuntime::local(bin, socket) {
                    Ok(runtime) => Box::new(runtime),
                    Err(error) => Box::new(Unusable(error.to_string())),
                },
                _ => Box::new(PathProbe::from_env()),
            };
        let selection = isolation::select(requested, probe.as_ref());
        let backend = match selection.isolation {
            isolation::Isolation::Process => Backend::process(store, self.toolchain())?,
            isolation::Isolation::Container => {
                Backend::Container(OciBackend::new(self.oci()?.ok_or(CONTAINER_FLAGS)?))
            }
        };
        Ok((backend, selection))
    }

    fn oci(self) -> Result<Option<OciCli>> {
        match (self.docker_bin, self.docker_socket, self.runner_image) {
            (Some(bin), Some(socket), Some(image)) => {
                Ok(Some(OciCli::local(&bin, &socket, image)?))
            }
            (None, None, None) => Ok(None),
            _ => Err("a container runner needs a client, its socket and an image ID".into()),
        }
    }
}

/// What a criterion may require of a verifier's report.
#[derive(Clone, Copy, clap::ValueEnum)]
enum Require {
    #[value(name = "no_regression")]
    NoRegression,
    #[value(name = "boy_scout")]
    BoyScout,
}

impl From<Require> for haydn_core::reports::Condition {
    fn from(require: Require) -> Self {
        match require {
            Require::NoRegression => Self::NoRegression,
            Require::BoyScout => Self::BoyScout,
        }
    }
}

/// The kind of work a run declares at `start` (ADR 0072).
#[derive(Clone, Copy, clap::ValueEnum)]
enum Kind {
    Bugfix,
    Feature,
    Refactor,
    Perf,
    Oneliner,
}

impl From<Kind> for haydn_core::kinds::WorkKind {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Bugfix => Self::Bugfix,
            Kind::Feature => Self::Feature,
            Kind::Refactor => Self::Refactor,
            Kind::Perf => Self::Perf,
            Kind::Oneliner => Self::Oneliner,
        }
    }
}

#[derive(Subcommand)]
enum CriterionAction {
    /// Record every acceptance criterion of a ticket or specification that
    /// passes `ticket lint`, with the same identifiers and proofs.
    Import {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        spec: bool,
        file: PathBuf,
    },
    /// Record a behavior delivery must wait for.
    Add {
        #[arg(long)]
        store: Option<PathBuf>,
        /// Defaults to the only run bound to this checkout and branch.
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        id: String,
        /// The verifier whose pass proves it.
        #[arg(long, conflicts_with = "attest")]
        check: Option<String>,
        /// The case of that verifier that must report passed.
        #[arg(long, requires = "check", conflicts_with = "require")]
        case: Option<String>,
        /// A condition on the verifier's report against the run's base
        /// tree: `no_regression`, or `boy_scout` (no regression, and every
        /// touched unit at the bar or better than on base). The verifier
        /// declares `report = { format = ... }`.
        #[arg(long, requires = "check", value_enum)]
        require: Option<Require>,
        /// A file of examples the check reads, whose expected values
        /// `mutants --examples` changes to see if the check notices.
        #[arg(long, requires_all = ["check", "examples_format", "expect"])]
        examples: Option<String>,
        /// How the examples are written.
        #[arg(long, requires = "examples", value_enum)]
        examples_format: Option<ExamplesFormatArg>,
        /// The column or key of the examples that holds the expected value.
        #[arg(long, requires = "examples")]
        expect: Option<String>,
        /// Who confirms it, for what no check can settle.
        #[arg(long)]
        attest: Option<String>,
        /// A declared performance comparison whose sets Haydn ran; delivery
        /// waits until every set of it is Haydn's.
        #[arg(long, conflicts_with_all = ["check", "attest"])]
        comparison: Option<String>,
        /// A formal lever whose declared property proves it: pass with
        /// `--property`. Met when the property held on the candidate, in
        /// the lever's report.
        #[arg(long, requires = "property", conflicts_with_all = ["check", "attest", "comparison", "existing"])]
        lever: Option<String>,
        /// The property of `--lever`, as its policy declares it.
        #[arg(long, requires = "lever")]
        property: Option<String>,
        /// The user's latest ruling approved this rule: link the criterion
        /// to it, and the report quotes it beside the rule.
        #[arg(long, requires = "property")]
        ruling: bool,
        /// The behavior already holds, so its check need not have failed.
        #[arg(long)]
        existing: bool,
        statement: String,
    },
    /// Bind the criterion Haydn made from a broken property (`the code
    /// reproduces counterexample ...`) to a verifier that runs on the
    /// real code. It must fail before the fix and pass after it.
    Bind {
        #[arg(long)]
        store: Option<PathBuf>,
        /// Defaults to the only run bound to this checkout and branch.
        #[arg(long)]
        run: Option<String>,
        #[arg(long)]
        id: String,
        /// A verifier that is not the model.
        #[arg(long)]
        check: String,
    },
    /// Confirm that a criterion a person judges is met on one candidate.
    Attest {
        #[command(flatten)]
        target: CriterionTarget,
        #[arg(long)]
        subject: String,
    },
    /// Excuse a touched unit from improving, which the user confirms in the chat.
    /// The code stays as it is; the report lists the waiver with its reason.
    Waive {
        #[arg(long)]
        store: Option<PathBuf>,
        /// Defaults to the only run bound to this checkout and branch.
        #[arg(long)]
        run: Option<String>,
        #[arg(long, requires = "debt", conflicts_with = "rule")]
        verifier: Option<String>,
        /// The debt's id, as `check` lists it.
        #[arg(long, requires = "verifier", conflicts_with = "rule")]
        debt: Option<String>,
        /// Instead of a debt, excuse a rule a correction restated from being
        /// raised to a level a check enforces; its id from `rules list`.
        #[arg(long, required_unless_present = "verifier")]
        rule: Option<String>,
        #[arg(long)]
        reason: String,
        /// The day, `YYYY-MM-DD`, the waiver ends; the gate applies again
        /// from then. Without it the waiver does not end.
        #[arg(long)]
        expires: Option<String>,
    },
    /// Remove a criterion from the delivery requirements, with the reason.
    Drop {
        #[command(flatten)]
        target: CriterionTarget,
        #[arg(long)]
        reason: String,
    },
}

#[derive(Args)]
struct CriterionTarget {
    #[arg(long)]
    store: Option<PathBuf>,
    #[arg(long)]
    run: String,
    #[arg(long)]
    criterion: String,
    #[arg(long)]
    revision: String,
    #[arg(long)]
    request_id: String,
}

#[derive(Args)]
struct CheckArguments {
    #[arg(long)]
    store: Option<PathBuf>,
    /// Defaults to the only run bound to this checkout and branch.
    #[arg(long)]
    run: Option<String>,
    /// A declared verifier ID, or the name to give a documented command.
    verifier: String,
    /// The repository file that documents the command after `--`.
    #[arg(long, requires = "command")]
    source: Option<String>,
    /// The candidate; the working copy as it stands when omitted.
    #[arg(long)]
    subject: Option<String>,
    /// A documented command, when the policy declares no verifier.
    #[arg(last = true, requires = "source")]
    command: Vec<String>,
    /// The documented command reaches a running application, such as a
    /// staging deployment, over the network. The user approves each such
    /// run in the chat and its receipt records the open network.
    #[arg(long, requires = "source")]
    network: bool,
    /// Qualify the verifier's instrument: apply this patch, which seeds a
    /// fault, to an isolated copy of the candidate and run the verifier
    /// there. It must fail or, for a verifier with a report, report a
    /// regression. The working copy is never touched.
    #[arg(long, value_name = "PATCH", conflicts_with_all = ["probe_file", "source", "network", "select"])]
    fault: Option<PathBuf>,
    /// Qualify the verifier with a real past mistake: the patch is the diff
    /// COMMIT introduced, applied to an isolated copy of the candidate, and
    /// the receipt records the commit. The verifier must fail on it or, for
    /// a verifier with a report, report a regression.
    #[arg(long, value_name = "COMMIT", conflicts_with_all = ["fault", "probe_file", "source", "network"])]
    fault_from: Option<String>,
    /// With `--fault-from`: COMMIT is the fix, and the patch is its inverse,
    /// which brings the mistake back.
    #[arg(long, requires = "fault_from")]
    revert: bool,
    /// Qualify with a control: a patch with no violation, or `clean` for the
    /// candidate as it is. The check must pass.
    #[arg(long, value_name = "PATCH|clean", conflicts_with_all = ["probe_file", "source", "network", "select"])]
    control: Option<String>,
    /// Qualify by breaking the verifier's own input: the files its report
    /// declares, else the files its command names, are emptied on an isolated
    /// copy. The check must fail, not pass.
    #[arg(long, conflicts_with_all = ["probe_file", "source", "network", "select"])]
    tool_error: bool,
    /// Qualify a threshold: a patch that stays just under it. The check
    /// must pass. For a verifier that declares a report.
    #[arg(long, value_name = "PATCH", conflicts_with_all = ["probe_file", "source", "network", "select"])]
    below_threshold: Option<PathBuf>,
    /// Run only these cases or files, through the `select` the verifier's
    /// report declares. The receipt records the narrowing, and a narrowed
    /// receipt never satisfies a criterion.
    #[arg(long = "select", value_name = "CASE", conflicts_with_all = ["source", "network"])]
    select: Vec<String>,
    /// Run on the candidate plus this local file at this repository path,
    /// as `LOCAL=PATH`; the checkout is not touched and the result is a
    /// probe, never evidence about the change.
    #[arg(long, value_name = "LOCAL=PATH")]
    probe_file: Vec<String>,
}

/// What `change status` reports.
#[derive(Serialize)]
struct ChangeReport {
    schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    review: Option<coordinator::ProviderReview>,
    /// Each check that did not pass on the head, compared with the base.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    failing: Vec<coordinator::CheckAttribution>,
    /// How many times the provider was asked.
    observations: u32,
    /// Why the provider could not report, for the operator.
    #[serde(skip_serializing_if = "Option::is_none")]
    unavailable: Option<serde_json::Value>,
}

/// `change claim`: run the agent's reproduction through the check runner,
/// or take the attempt it already ran, and record what the receipt says.
/// Until the interrogation lands (ADR 0076) this function is the bridge
/// from a review thread to a criterion.
#[allow(clippy::too_many_arguments)]
fn claim(
    repo: PathBuf,
    store: Option<PathBuf>,
    run: Option<String>,
    change: String,
    thread: String,
    attempt: Option<String>,
    name: Option<String>,
    source: Option<String>,
    probe_file: Vec<String>,
    command: Vec<String>,
) -> Result<coordinator::ClaimJudgment> {
    let repository = repo.canonicalize()?;
    let records = run_store(store.clone())?;
    let context = run_context(&records)?;
    let run = coordinator::current_run(context, &std::env::current_dir()?, run)?;
    let review = provider_approvals(Some(change), &repository)
        .review(&repository)
        .map_err(|error| format!("the provider could not report: {}", error.detail))?;
    let attempt = match (attempt, name, source) {
        (Some(attempt), _, _) => attempt,
        (None, Some(name), Some(source)) => {
            let checked = run_check(CheckArguments {
                store,
                run: Some(run.clone()),
                verifier: name,
                source: Some(source),
                subject: None,
                command,
                network: false,
                fault: None,
                fault_from: None,
                revert: false,
                control: None,
                tool_error: false,
                below_threshold: None,
                select: Vec::new(),
                probe_file,
            })?;
            let id = checked
                .attempt
                .get("attempt_id")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            match id {
                Some(id) => id,
                None => {
                    return Err(format!(
                        "the reproduction could not be reserved: {}",
                        serde_json::to_string(&checked.refused)?
                    )
                    .into());
                }
            }
        }
        _ => {
            return Err(
                "name the attempt that ran the reproduction, or give a name, `--source` and the command"
                    .into(),
            );
        }
    };
    coordinator::claim_attempt(context, &run, &review, &thread, &attempt)
}

/// What `check` reports.
#[derive(Serialize)]
struct CheckReport {
    schema_version: u32,
    run_id: String,
    /// Absent when the check could not be reserved.
    #[serde(skip_serializing_if = "Option::is_none")]
    refused: Option<coordinator::Response>,
    attempt: serde_json::Value,
    /// Why the check could not be launched, when no runner could be made.
    #[serde(skip_serializing_if = "Option::is_none")]
    no_runner: Option<String>,
    /// Why continuing stopped, and the step that follows.
    #[serde(skip_serializing_if = "Option::is_none")]
    stop: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_action: Option<serde_json::Value>,
    /// For a verifier that declares a report: its comparison with the
    /// receipt on the run's base tree (ADR 0069).
    #[serde(skip_serializing_if = "Option::is_none")]
    report: Option<serde_json::Value>,
    /// For a verifier that declares a lever: what it covers, whether its
    /// qualification still holds for those bytes and, for a driver, the
    /// receipt and the reviewer's verdict side by side (ADR 0075).
    #[serde(skip_serializing_if = "Option::is_none")]
    lever: Option<serde_json::Value>,
    /// For `--fault`: whether the instrument caught the seeded fault.
    #[serde(skip_serializing_if = "Option::is_none")]
    qualification: Option<Qualification>,
    /// What the check proved: its evidence, the cause of a failure, flaky
    /// cases, a hang and a narrowing (ADR 0092).
    #[serde(skip_serializing_if = "Option::is_none")]
    honest: Option<serde_json::Value>,
}

/// Take the coordinator's steps again after a report gate was recorded, so
/// a delivery that waited for it can proceed; `stop` and `next_action` then
/// describe the run as it stands.
fn resume_after_gate(
    records: &SqliteRunStore,
    store: Option<&Path>,
    run: &str,
    report: &mut CheckReport,
) -> Result<()> {
    let runner = RunnerOptions {
        docker_bin: None,
        docker_socket: None,
        runner_image: None,
        runtime: None,
        process_path: None,
    };
    let id = system::RandomIds.new_id();
    let advanced = advance(records, store, run, &id, 10, runner)?;
    let mut progress = serde_json::to_value(advanced.report)?;
    report.stop = progress.get_mut("stop").map(serde_json::Value::take);
    report.next_action = progress.get_mut("next_action").map(serde_json::Value::take);
    Ok(())
}

/// What `check --fault` recorded.
#[derive(Serialize)]
struct Qualification {
    /// `qualified`, or `refused` with the reason.
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    detected_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    patch_digest: String,
    faulted_tree: String,
    /// The commit the patch came from, for `--fault-from`.
    #[serde(skip_serializing_if = "Option::is_none")]
    fault_from: Option<String>,
    /// The patch is the inverse of that commit.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    revert: bool,
    /// Each case this run asked for, with what it expected.
    cases: Vec<QualificationCase>,
    /// Every case the instrument's qualification has run so far, with whether
    /// the check behaved as that case demands.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    cases_ran: Vec<serde_json::Value>,
}

/// The tree a repro runs on: the interrogated candidate with the repro
/// patch applied, its files then put on `onto` when that is another tree.
fn repro_tree(checkout: &Path, original: &str, onto: &str, patch: Option<&str>) -> Result<String> {
    let Some(patch) = patch else {
        return Ok(onto.to_owned());
    };
    let patched = git::patched_tree(checkout, original, patch.as_bytes())?;
    if onto == original {
        return Ok(patched);
    }
    let view = git::GitRepositories.open(checkout)?;
    let files: Vec<String> = view
        .changes(original, &patched)?
        .into_iter()
        .filter(|change| change.status != "D")
        .map(|change| change.path)
        .collect();
    let paths: Vec<&str> = files.iter().map(String::as_str).collect();
    let mut tree = onto.to_owned();
    for (path, text) in view.text_sources(&patched, &paths)? {
        let text = text.ok_or_else(|| format!("the repro file {path} is not text"))?;
        tree = git::variant_tree(checkout, &tree, &path, text.as_bytes())?;
    }
    Ok(tree)
}

/// How one rerun ended.
enum Rerun {
    Settled(coordinator::Replay),
    /// The rerun could not be made on this candidate.
    Unusable(String),
    /// The rerun is waiting for a runner or has not finished.
    Waiting(String),
}

/// Run one repro on `onto` (the interrogated tree when omitted) through the
/// runner `check` uses, as a probe, and settle what it showed.
fn rerun(
    records: &SqliteRunStore,
    store: Option<&Path>,
    run: &str,
    item: &coordinator::PlanItem,
    onto: Option<&str>,
) -> Result<Rerun> {
    let context = run_context(records)?;
    let here = std::env::current_dir()?;
    let checkout = coordinator::working_checkout(context, run, &here)?;
    let target = onto.unwrap_or(&item.original);
    let tree = match repro_tree(&checkout, &item.original, target, item.patch.as_deref()) {
        Ok(tree) => tree,
        Err(error) => return Ok(Rerun::Unusable(error.to_string())),
    };
    let choice = coordinator::CheckChoice::Documented {
        verifier: item.verifier.clone(),
        argv: item.argv.clone(),
        network: false,
        source: item.source.clone(),
    };
    let checked = check_once(records, store, run, choice, &tree, true)?;
    if let Some(refused) = &checked.refused {
        let reason = serde_json::to_value(refused)?
            .get("reason")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("the rerun was refused")
            .to_owned();
        return Ok(Rerun::Unusable(format!("the rerun was refused: {reason}")));
    }
    let state = checked
        .attempt
        .get("state")
        .and_then(serde_json::Value::as_str);
    let attempt = checked
        .attempt
        .get("attempt_id")
        .and_then(serde_json::Value::as_str);
    let (Some("finished"), Some(attempt)) = (state, attempt) else {
        return Ok(Rerun::Waiting(checked.no_runner.unwrap_or_else(|| {
            "the rerun has not finished; run `haydn continue`, then this command again".to_owned()
        })));
    };
    Ok(Rerun::Settled(coordinator::settle_reproduction(
        context,
        run,
        &item.finding_id,
        attempt,
        onto,
    )?))
}

fn interrogate(action: InterrogateAction) -> Result<coordinator::Interrogated> {
    let scope = |scope: InterrogationScope| -> Result<(SqliteRunStore, Option<PathBuf>, String)> {
        let records = run_store(scope.store.clone())?;
        let run =
            coordinator::latest_run(run_context(&records)?, &std::env::current_dir()?, scope.run)?;
        Ok((records, scope.store, run))
    };
    let snapshot = |records: &SqliteRunStore,
                    run: &str,
                    subject: Option<String>|
     -> Result<String> {
        let checkout =
            coordinator::working_checkout(run_context(records)?, run, &std::env::current_dir()?)?;
        let tree = match subject {
            Some(subject) => subject,
            None => git::snapshot_working_tree(&checkout)?,
        };
        git::GitRepositories.open(&checkout)?.tree(&tree)
    };
    match action {
        InterrogateAction::Prepare {
            scope: selected,
            subject,
            adversaries,
            request,
            request_id,
        } => {
            let (records, _, run) = scope(selected)?;
            let tree = snapshot(&records, &run, subject)?;
            let request = request
                .map(|path| -> Result<String> {
                    Ok(String::from_utf8(read_bounded(pathfs::open(path)?)?)?)
                })
                .transpose()?;
            Ok(coordinator::prepare_interrogation(
                run_context(&records)?,
                &run,
                &tree,
                adversaries,
                request,
                &request_id.unwrap_or_else(|| system::RandomIds.new_id()),
            )?)
        }
        InterrogateAction::Record {
            scope: selected,
            attestation,
        } => {
            let (records, store, run) = scope(selected)?;
            let (bytes, attestation) = attestation.read()?;
            let submission: coordinator::Submission = serde_json::from_slice(&bytes)?;
            let recorded = authorized(&records, clock()?, Some(&run), |operator| {
                coordinator::record_submission(
                    run_context(&records)?,
                    operator,
                    &run,
                    submission,
                    attestation,
                )
            })?;
            let id = recorded.interrogation_id().to_owned();
            reproduce(&records, store.as_deref(), &run, &id)
        }
        InterrogateAction::Reproduce {
            scope: selected,
            interrogation,
        } => {
            let (records, store, run) = scope(selected)?;
            let id = match interrogation {
                Some(id) => id,
                None => {
                    coordinator::interrogation_status(run_context(&records)?, &run, None, None)?
                        .interrogation_id()
                        .to_owned()
                }
            };
            reproduce(&records, store.as_deref(), &run, &id)
        }
        InterrogateAction::Judge {
            scope: selected,
            interrogation,
        } => {
            let (records, _, run) = scope(selected)?;
            let context = run_context(&records)?;
            let id = match interrogation {
                Some(id) => id,
                None => coordinator::interrogation_status(context, &run, None, None)?
                    .interrogation_id()
                    .to_owned(),
            };
            Ok(coordinator::judge_packet(context, &run, &id)?)
        }
        InterrogateAction::Verdict {
            scope: selected,
            attestation,
        } => {
            let (records, _, run) = scope(selected)?;
            let (bytes, attestation) = attestation.read()?;
            let judgment: coordinator::Judgment = serde_json::from_slice(&bytes)?;
            Ok(authorized(&records, clock()?, Some(&run), |operator| {
                coordinator::record_verdicts(
                    run_context(&records)?,
                    operator,
                    &run,
                    judgment,
                    attestation,
                )
            })?)
        }
        InterrogateAction::Verify {
            scope: selected,
            subject,
        } => {
            let (records, store, run) = scope(selected)?;
            let tree = snapshot(&records, &run, subject)?;
            let context = run_context(&records)?;
            let (mut seen, mut waiting) = (Vec::new(), None);
            for item in coordinator::verification_plan(context, &run)? {
                match rerun(&records, store.as_deref(), &run, &item, Some(&tree))? {
                    Rerun::Settled(observed) => seen.push(observed),
                    Rerun::Unusable(reason) | Rerun::Waiting(reason) => {
                        waiting = Some(format!("{}: {reason}", item.finding_id));
                        break;
                    }
                }
            }
            Ok(
                coordinator::interrogation_status(context, &run, None, Some(&tree))?
                    .with_reruns(seen, waiting),
            )
        }
        InterrogateAction::Status {
            scope: selected,
            interrogation,
            subject,
        } => {
            let (records, _, run) = scope(selected)?;
            Ok(coordinator::interrogation_status(
                run_context(&records)?,
                &run,
                interrogation.as_deref(),
                subject.as_deref(),
            )?)
        }
    }
}

/// Rerun every claim of an interrogation that has not been rerun, on the
/// tree the adversaries attacked; drop what cannot be rerun, with why.
fn reproduce(
    records: &SqliteRunStore,
    store: Option<&Path>,
    run: &str,
    interrogation: &str,
) -> Result<coordinator::Interrogated> {
    let context = run_context(records)?;
    let (mut seen, mut waiting) = (Vec::new(), None);
    for item in coordinator::reproduction_plan(context, run, interrogation)? {
        match rerun(records, store, run, &item, None)? {
            Rerun::Settled(observed) => seen.push(observed),
            Rerun::Unusable(reason) => {
                seen.push(coordinator::drop_claim(
                    context,
                    run,
                    &item.finding_id,
                    reason,
                )?);
            }
            Rerun::Waiting(reason) => {
                waiting = Some(reason);
                break;
            }
        }
    }
    Ok(
        coordinator::interrogation_status(context, run, Some(interrogation), None)?
            .with_reruns(seen, waiting),
    )
}

/// How often a running check prints a heartbeat line to stderr.
const HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(60);

/// The longest `check` waits for a result before leaving it to `continue`.
const CHECK_WAIT: std::time::Duration = std::time::Duration::from_secs(3_700);

fn run_check(check: CheckArguments) -> Result<CheckReport> {
    let records = run_store(check.store.clone())?;
    let context = run_context(&records)?;
    let here = std::env::current_dir()?;
    // A probe says nothing about the candidate, so a delivered run can take one.
    let run = if check.probe_file.is_empty() {
        coordinator::current_run(context, &here, check.run)?
    } else {
        coordinator::latest_run(context, &here, check.run)?
    };
    let subject = match check.subject {
        Some(subject) => subject,
        None => git::snapshot_working_tree(&coordinator::working_checkout(context, &run, &here)?)?,
    };
    let verifier = check.verifier.clone();
    let documented = check.source.is_some();
    let narrowed = check.select.clone();
    let choice = if narrowed.is_empty() {
        check_choice(check.verifier, check.source, check.command, check.network)
    } else {
        coordinator::CheckChoice::Selected {
            verifier: check.verifier,
            cases: narrowed.clone(),
        }
    };
    let mut subject = subject;
    for pair in &check.probe_file {
        let (local, path) = pair
            .split_once('=')
            .ok_or("give --probe-file as LOCAL=PATH")?;
        let bytes = pathfs::read(local)?;
        let checkout = coordinator::working_checkout(context, &run, &here)?;
        subject = git::variant_tree(&checkout, &subject, path, &bytes)?;
    }
    let probe = !check.probe_file.is_empty();
    if check.fault.is_some()
        || check.fault_from.is_some()
        || check.control.is_some()
        || check.tool_error
        || check.below_threshold.is_some()
    {
        let from = match &check.fault_from {
            Some(commit) => {
                let checkout = coordinator::working_checkout(context, &run, &here)?;
                let repository = git::Repository::open(&checkout)?;
                let commit = repository.commit(commit).map_err(|_| {
                    format!("the commit {commit} does not exist in this repository")
                })?;
                let bytes = repository.commit_patch(&commit, check.revert)?;
                Some((
                    coordinator::FaultOrigin {
                        commit,
                        revert: check.revert,
                    },
                    bytes,
                ))
            }
            None => None,
        };
        return qualify(
            &records,
            check.store.as_deref(),
            context,
            &run,
            &verifier,
            &subject,
            Wanted {
                fault: check.fault,
                from,
                control: check.control,
                tool_error: check.tool_error,
                below_threshold: check.below_threshold,
            },
        );
    }
    // The base is measured in the environment the candidate is, before the
    // comparison asks whether it has a receipt.
    let checkout = coordinator::working_checkout(context, &run, &std::env::current_dir()?)?;
    rehome_base(&records, &git::Repository::open(&checkout)?, &run)?;
    // A verifier that declares a report is compared with its own receipt on
    // the run's base tree, which `check` obtains when the run has none.
    let compare = !documented && !probe && coordinator::declares_report(context, &run, &verifier)?;
    let mut base_source = "recorded";
    if compare && let Some(tree) = coordinator::base_needed(context, &run, &verifier, &subject)? {
        let on_base = check_once(
            &records,
            check.store.as_deref(),
            &run,
            coordinator::CheckChoice::Declared(verifier.clone()),
            &tree,
            true,
        )?;
        if on_base
            .attempt
            .get("state")
            .and_then(serde_json::Value::as_str)
            != Some("finished")
        {
            let reason = format!(
                "the check on the base tree {tree} did not finish, so there is nothing to compare with; `attempt` above is that check"
            );
            return Ok(CheckReport {
                report: Some(serde_json::json!({
                    "status": "incomparable",
                    "reason": reason,
                    "fix": format!("finish it, then run `haydn check {verifier}` again"),
                })),
                ..on_base
            });
        }
        base_source = "executed";
    }
    let mut checked = check_once(
        &records,
        check.store.as_deref(),
        &run,
        choice,
        &subject,
        probe,
    )?;
    if compare
        && checked.refused.is_none()
        && checked
            .attempt
            .get("state")
            .and_then(serde_json::Value::as_str)
            == Some("finished")
    {
        coordinator::compare_report(context, &run, &verifier, &subject)?;
        checked.report = coordinator::report_section(context, &run, &verifier, &subject)?
            .map(serde_json::to_value)
            .transpose()?
            .map(|mut section| {
                section["base_source"] = base_source.into();
                section
            });
        resume_after_gate(&records, check.store.as_deref(), &run, &mut checked)?;
    }
    // A lever is measured on the bytes it covers, so a qualification made on
    // other bytes shows as stale here and at delivery.
    if !documented
        && !probe
        && checked.refused.is_none()
        && checked
            .attempt
            .get("state")
            .and_then(serde_json::Value::as_str)
            == Some("finished")
        && coordinator::declares_lever(context, &run, &verifier)?
    {
        coordinator::record_lever(context, &run, &verifier, &subject)?;
        checked.lever = lever_value(context, &run, &verifier, &subject)?;
        resume_after_gate(&records, check.store.as_deref(), &run, &mut checked)?;
    }
    // What the check proved, and a rerun of whatever failed (ADR 0092).
    if !documented
        && !probe
        && checked.refused.is_none()
        && checked
            .attempt
            .get("state")
            .and_then(serde_json::Value::as_str)
            == Some("finished")
    {
        let narrowed = !narrowed.is_empty();
        checked.honest = honest_value(
            &records,
            check.store.as_deref(),
            context,
            &run,
            &verifier,
            &subject,
            narrowed,
        )?;
    }
    Ok(checked)
}

/// The honest section of a check: what it proved and, for a failing case-level
/// result, what the reruns show. Flaky is computed here, never claimed:
/// failing cases rerun once (a quarantined one up to twice more), through the
/// verifier's own case selector when it declares one, else the whole
/// verifier.
fn honest_value(
    records: &SqliteRunStore,
    store: Option<&Path>,
    context: RunContext<'_>,
    run: &str,
    verifier: &str,
    subject: &str,
    narrowed: bool,
) -> Result<Option<serde_json::Value>> {
    use haydn_core::honest;
    let Some(section) = coordinator::honest_section(context, run, verifier, subject)? else {
        return Ok(None);
    };
    let mut value = serde_json::to_value(&section)?;
    let first = coordinator::latest_results(context, run, verifier, subject)?;
    let rerunnable = first
        .as_ref()
        .filter(|first| first.failed && !narrowed)
        .and_then(|first| first.results.as_ref().map(|results| (first, results)));
    if let Some((first, results)) = rerunnable.filter(|(_, results)| !results.failing().is_empty())
    {
        let failing = results.failing();
        let quarantined = coordinator::quarantined(context, run, verifier)?;
        let attempts = honest::max_attempts(failing.iter().any(|case| quarantined.contains(case)));
        let by_case = !first.select.is_empty();
        let mut reruns = Vec::new();
        for _ in 1..attempts {
            let choice = if by_case {
                coordinator::CheckChoice::Selected {
                    verifier: verifier.to_owned(),
                    cases: failing.clone(),
                }
            } else {
                coordinator::CheckChoice::Declared(verifier.to_owned())
            };
            let again = check_once(records, store, run, choice, subject, true)?;
            if again.refused.is_some() {
                break;
            }
            let Some(rerun) = coordinator::latest_results(context, run, verifier, subject)?
                .and_then(|latest| latest.results)
            else {
                break;
            };
            let all_pass = failing
                .iter()
                .all(|case| rerun.outcome(case) == Some(haydn_core::reports::cases::Outcome::Pass));
            reruns.push(rerun);
            if all_pass {
                break;
            }
        }
        let verdicts = honest::settle(results, &reruns, &quarantined);
        let now = clock()?.now_ms();
        let mut ledger = std::collections::BTreeMap::new();
        for (case, verdict) in &verdicts {
            let passed_later = reruns.iter().any(|rerun| {
                rerun.outcome(case) == Some(haydn_core::reports::cases::Outcome::Pass)
            });
            if *verdict == honest::CaseVerdict::Flaky
                || (*verdict == honest::CaseVerdict::Quarantined && passed_later)
            {
                match records.record_flaky(verifier, case, now) {
                    Ok(entry) => {
                        ledger.insert(case.clone(), entry.flaky);
                    }
                    Err(error) => {
                        eprintln!("haydn: the flaky ledger could not record {case}: {error}");
                    }
                }
            }
        }
        value["rerun"] = serde_json::json!({
            "mode": if by_case { "failing_cases" } else { "whole_verifier" },
            "attempts": reruns.len(),
            "standing": honest::standing(&verdicts),
            "cases": verdicts
                .iter()
                .map(|(case, verdict)| {
                    serde_json::json!({
                        "case": case,
                        "verdict": verdict,
                        // How often the ledger has seen this case flake.
                        "ledger_flaky": ledger.get(case),
                    })
                })
                .collect::<Vec<_>>(),
        });
        // The reruns are attempts on the same tree: read the section again.
        if let Some(after) = coordinator::honest_section(context, run, verifier, subject)? {
            let again = serde_json::to_value(&after)?;
            for key in ["flaky", "blocked"] {
                match again.get(key) {
                    Some(found) => value[key] = found.clone(),
                    None => {
                        value.as_object_mut().map(|object| object.remove(key));
                    }
                }
            }
        }
    }
    Ok(Some(value))
}

fn lever_value(
    context: RunContext<'_>,
    run: &str,
    verifier: &str,
    subject: &str,
) -> Result<Option<serde_json::Value>> {
    Ok(coordinator::lever_section(context, run, verifier, subject)?
        .map(serde_json::to_value)
        .transpose()?)
}

/// What the concise `check` result shows of the verifier's output: the last
/// lines of each stream and the lines its report format marks as failing
/// (ADR 0081). `None` under `--full`, which prints the receipt's tails.
fn check_excerpt(store: Option<PathBuf>, run: &str) -> Option<serde_json::Value> {
    if !concise::summarizing() {
        return None;
    }
    let policy = concise::policy();
    let records = run_store(store).ok()?;
    coordinator::attempt_excerpt(
        run_context(&records).ok()?,
        run,
        policy.output.verifier_tail_lines as usize,
        &policy.bars,
    )
    .ok()
    .flatten()
}

/// The qualification cases a `check` asked for.
struct Wanted {
    fault: Option<PathBuf>,
    /// `--fault-from`: the commit's patch and where it came from.
    from: Option<(coordinator::FaultOrigin, Vec<u8>)>,
    control: Option<String>,
    tool_error: bool,
    below_threshold: Option<PathBuf>,
}

/// One case's result, as `check` reports it.
#[derive(Serialize)]
struct QualificationCase {
    case: haydn_core::honest::QualCase,
    expects: &'static str,
    /// `behaved`, or `refused` with the reason.
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    patch_digest: String,
    tree: String,
    #[serde(skip)]
    detected_by: Option<String>,
}

/// `check --fault`, `--control`, `--tool-error` and `--below-threshold`: run
/// the verifier on isolated copies of the candidate, each made to show one
/// thing about the instrument, and record whether it behaved.
fn qualify(
    records: &SqliteRunStore,
    store: Option<&Path>,
    context: RunContext<'_>,
    run: &str,
    verifier: &str,
    subject: &str,
    wanted: Wanted,
) -> Result<CheckReport> {
    use haydn_core::honest::QualCase;
    let here = std::env::current_dir()?;
    let checkout = coordinator::working_checkout(context, run, &here)?;
    let reads = |patch: &Path| {
        pathfs::read(patch)
            .map_err(|error| format!("cannot read the patch {}: {error}", patch.display()))
    };
    // Each case: what it is, the tree it runs on and what its digest covers.
    let mut plan: Vec<(QualCase, String, Vec<u8>)> = Vec::new();
    let origin = wanted.from.as_ref().map(|(origin, _)| origin.clone());
    if let Some((_, bytes)) = &wanted.from {
        plan.push((
            QualCase::Fault,
            git::patched_tree(&checkout, subject, bytes)?,
            bytes.clone(),
        ));
    }
    if let Some(patch) = &wanted.fault {
        let bytes = reads(patch)?;
        plan.push((
            QualCase::Fault,
            git::patched_tree(&checkout, subject, &bytes)?,
            bytes,
        ));
    }
    if let Some(control) = &wanted.control {
        if control == "clean" {
            plan.push((QualCase::Control, subject.to_owned(), b"clean".to_vec()));
        } else {
            let bytes = reads(Path::new(control))?;
            plan.push((
                QualCase::Control,
                git::patched_tree(&checkout, subject, &bytes)?,
                bytes,
            ));
        }
    }
    if wanted.tool_error {
        let (inputs, argv) = coordinator::verifier_files(context, run, verifier)?;
        let view = git::GitRepositories.open(&checkout)?;
        let paths: std::collections::BTreeSet<String> = view
            .entries(subject)?
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        let targets = haydn_core::honest::tool_error_targets(&inputs, &argv, &paths);
        if targets.is_empty() {
            return Err(format!(
                "nothing to break: {verifier} declares no report inputs and its command names no file of the tree; declare `inputs` in its `report`"
            )
            .into());
        }
        let mut tree = subject.to_owned();
        for path in &targets {
            tree = git::variant_tree(&checkout, &tree, path, b"")?;
        }
        plan.push((
            QualCase::ToolError,
            tree,
            format!("tool-error:{}", targets.join(",")).into_bytes(),
        ));
    }
    if let Some(patch) = &wanted.below_threshold {
        if !coordinator::declares_report(context, run, verifier)? {
            return Err(format!(
                "{verifier} declares no report, so it has no threshold; add `report = {{ ... }}` to its verifier in .haydn.toml"
            )
            .into());
        }
        let bytes = reads(patch)?;
        plan.push((
            QualCase::BelowThreshold,
            git::patched_tree(&checkout, subject, &bytes)?,
            bytes,
        ));
    }
    let report_verifier = coordinator::declares_report(context, run, verifier)?;
    let mut last: Option<CheckReport> = None;
    let mut cases = Vec::new();
    let mut ran = Vec::new();
    for (case, tree, bytes) in plan {
        let on_tree = |tree: &str| {
            check_once(
                records,
                store,
                run,
                coordinator::CheckChoice::Declared(verifier.to_owned()),
                tree,
                true,
            )
        };
        if report_verifier
            && let Some(base) = coordinator::base_needed(context, run, verifier, &tree)?
        {
            let on_base = on_tree(&base)?;
            if on_base
                .attempt
                .get("state")
                .and_then(serde_json::Value::as_str)
                != Some("finished")
            {
                return Ok(on_base);
            }
        }
        let checked = on_tree(&tree)?;
        if checked.refused.is_some()
            || checked
                .attempt
                .get("state")
                .and_then(serde_json::Value::as_str)
                != Some("finished")
        {
            return Ok(checked);
        }
        let recorded = serde_json::to_value(coordinator::qualify_instrument(
            context,
            run,
            verifier,
            subject,
            &tree,
            &bytes,
            (case == QualCase::Fault).then(|| origin.clone()).flatten(),
            case,
        )?)?;
        let behaved = recorded
            .get("behaved")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if let Some(listed) = recorded.get("cases_ran") {
            ran = serde_json::from_value::<Vec<serde_json::Value>>(listed.clone())?;
        }
        cases.push(QualificationCase {
            case,
            expects: case.expects(),
            status: if behaved { "behaved" } else { "refused" },
            reason: recorded
                .get("refused")
                .or_else(|| recorded.get("reason"))
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            patch_digest: recorded
                .get("patch_digest")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .unwrap_or_default(),
            tree,
            detected_by: recorded
                .get("detected_by")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
        });
        last = Some(checked);
    }
    let mut checked = last.ok_or("choose a qualification case")?;
    let refused = cases.iter().find(|found| found.status == "refused");
    let first = cases.first().ok_or("no qualification case ran")?;
    checked.qualification = Some(Qualification {
        status: if refused.is_some() {
            "refused"
        } else {
            "qualified"
        },
        detected_by: cases
            .iter()
            .find(|found| found.case == QualCase::Fault)
            .and_then(|found| found.detected_by.clone()),
        reason: refused.and_then(|found| found.reason.clone()),
        patch_digest: first.patch_digest.clone(),
        faulted_tree: first.tree.clone(),
        cases,
        cases_ran: ran,
        fault_from: origin.as_ref().map(|origin| origin.commit.clone()),
        revert: origin.as_ref().is_some_and(|origin| origin.revert),
    });
    checked.lever = lever_value(context, run, verifier, subject)?;
    resume_after_gate(records, store, run, &mut checked)?;
    Ok(checked)
}

fn check_choice(
    verifier: String,
    source: Option<String>,
    command: Vec<String>,
    network: bool,
) -> coordinator::CheckChoice {
    match source {
        Some(source) => coordinator::CheckChoice::Documented {
            verifier,
            argv: command,
            source,
            network,
        },
        None => coordinator::CheckChoice::Declared(verifier),
    }
}

/// Reserve one check on `subject`, take its steps and wait for its result.
/// Measure the run's base in the home's environment as it is now, saying so
/// once when that moved it. Returns the run's base tree.
fn rehome_base(
    records: &SqliteRunStore,
    repository: &git::Repository,
    run: &str,
) -> Result<String> {
    let context = run_context(records)?;
    let base = coordinator::run_baseline(context, run)?;
    let rehomed = repository.with_working_home(&base)?;
    match coordinator::rehome_base(context, run, &rehomed)? {
        Some(moved) => {
            eprintln!("haydn: {}", moved.message);
            Ok(moved.to)
        }
        None => Ok(base),
    }
}

fn check_once(
    records: &SqliteRunStore,
    store: Option<&Path>,
    run: &str,
    choice: coordinator::CheckChoice,
    subject: &str,
    probe: bool,
) -> Result<CheckReport> {
    let context = run_context(records)?;
    // Every check of a run is made in one environment: the home's as it is
    // now, whatever tree the check is about (the working copy, a seeded
    // fault). The run's base is measured in it too: it moves there when the
    // home's environment changed, and stays the tree the run recorded
    // otherwise, so its receipts and comparisons keep finding it.
    let checkout = coordinator::working_checkout(context, run, &std::env::current_dir()?)?;
    let repository = git::Repository::open(&checkout)?;
    let base = rehome_base(records, &repository, run)?;
    let subject = &if repository.tree(subject)? == base {
        subject.to_owned()
    } else {
        repository.with_working_home(subject)?
    };
    let reserved = coordinator::reserve_check(context, run, choice, subject, probe)?;
    if !reserved.is_reserved() {
        return Ok(CheckReport {
            schema_version: 1,
            run_id: run.to_owned(),
            refused: Some(reserved),
            attempt: serde_json::Value::Null,
            no_runner: None,
            stop: None,
            next_action: None,
            report: None,
            lever: None,
            qualification: None,
            honest: None,
        });
    }
    let started = std::time::Instant::now();
    let mut beat = started;
    let progress = loop {
        // A long check says it is alive: one line on stderr every 60 s
        // while it runs (ADR 0092), so a silent verifier is told from a hung one.
        if beat.elapsed() >= HEARTBEAT {
            beat = std::time::Instant::now();
            eprintln!(
                "haydn: check {run} still running ({} s)",
                started.elapsed().as_secs()
            );
        }
        let runner = RunnerOptions {
            docker_bin: None,
            docker_socket: None,
            runner_image: None,
            runtime: None,
            process_path: None,
        };
        let id = system::RandomIds.new_id();
        let advanced = advance(records, store, run, &id, 10, runner)?;
        if advanced.no_runner.is_some()
            || !advanced.report.waiting()
            || started.elapsed() > CHECK_WAIT
        {
            break advanced;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    };
    let Advanced { report, no_runner } = progress;
    let mut progress = serde_json::to_value(report)?;
    Ok(CheckReport {
        schema_version: 1,
        attempt: coordinator::latest_observation(context, run)?,
        run_id: run.to_owned(),
        refused: None,
        no_runner,
        stop: progress.get_mut("stop").map(serde_json::Value::take),
        next_action: progress.get_mut("next_action").map(serde_json::Value::take),
        report: None,
        lever: None,
        qualification: None,
        honest: None,
    })
}

/// Keep the commits of a rejected attempt as a git bundle in Haydn's state
/// and link it from the run. A bundle that cannot be made is reported and
/// never fails the command that rejected the attempt.
#[allow(clippy::too_many_arguments)]
fn bundle_attempt(
    records: &SqliteRunStore,
    run: &str,
    here: &Path,
    subject: &str,
    branch: &str,
    target: &str,
    reason: &str,
) {
    let made = (|| -> Result<haydn_core::quality::Bundle> {
        let context = run_context(records)?;
        let checkout = coordinator::working_checkout(context, run, here)?;
        let head = git::commit_of(&checkout, branch)?;
        let base = git::merge_base(&checkout, target, &head)?;
        let bytes = git::create_bundle(&checkout, &base, &head)?;
        coordinator::quality::link_bundle(
            context,
            &FsArtifactStore::beside(records.path())?,
            run,
            &coordinator::quality::Rejected {
                subject,
                base: &base,
                head: &head,
                reason,
            },
            &bytes,
        )
    })();
    match made {
        Ok(bundle) => eprintln!(
            "bundled {subject} ({} → {}): restore with {}",
            &bundle.base[..bundle.base.len().min(12)],
            &bundle.head[..bundle.head.len().min(12)],
            haydn_core::quality::restore_command("BUNDLE", "BRANCH")
                + " (the file is listed by `haydn graph show` and `haydn experiments`)"
        ),
        Err(error) => eprintln!("no bundle for {subject}: {error}"),
    }
}

fn bundle_node(records: &SqliteRunStore, run: &str, here: &Path, node: &str, branch: Option<&str>) {
    let Some(branch) = branch else {
        return;
    };
    let Ok(context) = run_context(records) else {
        return;
    };
    let Ok(Some(reason)) = coordinator::quality::node_end(context, run, node) else {
        return;
    };
    let target = coordinator::quality::target_of(context, run)
        .ok()
        .flatten()
        .unwrap_or_else(|| "HEAD".to_owned());
    bundle_attempt(
        records,
        run,
        here,
        &format!("node:{node}"),
        branch,
        &target,
        &reason,
    );
}

/// Bundle every retired assignment, among them the arms that lost an arena.
fn bundle_rejected(records: &SqliteRunStore, run: &str, here: &Path) {
    let Ok(context) = run_context(records) else {
        return;
    };
    for rejection in coordinator::quality::unbundled(context, run).unwrap_or_default() {
        bundle_attempt(
            records,
            run,
            here,
            &rejection.subject,
            &rejection.branch,
            &rejection.target_ref,
            &rejection.reason,
        );
    }
}

/// Add the file a bundle is kept in, and the native command that restores
/// it, to every bundle in `value`. Haydn does not run the command.
fn annotate_bundles(value: &mut serde_json::Value, artifacts: &FsArtifactStore) {
    match value {
        serde_json::Value::Object(object) => {
            let kept = ["subject", "base", "head"]
                .iter()
                .all(|key| object.contains_key(*key));
            if let (true, Some(digest)) = (
                kept,
                object.get("digest").and_then(serde_json::Value::as_str),
            ) && let Ok(file) = artifacts.file_of(digest)
            {
                let file = file.display().to_string();
                object.insert(
                    "restore".to_owned(),
                    haydn_core::quality::restore_command(&file, "BRANCH").into(),
                );
                object.insert("file".to_owned(), file.into());
            }
            object
                .values_mut()
                .for_each(|item| annotate_bundles(item, artifacts));
        }
        serde_json::Value::Array(items) => {
            items
                .iter_mut()
                .for_each(|item| annotate_bundles(item, artifacts));
        }
        _ => {}
    }
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum ExamplesFormatArg {
    Gherkin,
    Csv,
    Json,
}

impl From<ExamplesFormatArg> for haydn_core::quality::ExamplesFormat {
    fn from(format: ExamplesFormatArg) -> Self {
        match format {
            ExamplesFormatArg::Gherkin => Self::Gherkin,
            ExamplesFormatArg::Csv => Self::Csv,
            ExamplesFormatArg::Json => Self::Json,
        }
    }
}

/// What `keep-input --reduce` found.
struct Reduced {
    best: Vec<u8>,
    report: serde_json::Value,
}

/// Shrink the input kept as `kept` (its bytes are `original`) by replaying the
/// verifier on smaller line subsets (ADR 0102). Each tried input is kept for
/// the same case, minimized from the original, because a replay runs only
/// kept inputs; a replay the policy leaves to the operator to approve ends the
/// reduction, with the best input so far.
fn reduce_input(
    records: &SqliteRunStore,
    store: Option<&Path>,
    run: &str,
    kept: &coordinator::KeptInputReport,
    original: &[u8],
) -> Result<Reduced> {
    let context = run_context(records)?;
    let artifacts = FsArtifactStore::beside(records.path())?;
    let plan = coordinator::reduction_plan(context, run, kept.digest())?;
    let lines = haydn_core::reduce::lines(original).ok_or("only a text input can be reduced")?;
    let before = lines.len();
    let source = kept.digest().to_owned();
    let reduction = haydn_core::reduce::ddmin(lines, plan.max_runs, |candidate| {
        let bytes = candidate.concat().into_bytes();
        let revision = coordinator::run_revision(context, run)?;
        let tried = coordinator::keep_input(
            coordinator::Keeping {
                context,
                artifacts: &artifacts,
            },
            &coordinator::KeepInput {
                run_id: run,
                expected_revision: &revision,
                attempt_id: &plan.attempt_id,
                case: &plan.case,
                kind: coordinator::InputKind::Concrete,
                generator: "haydn-reduce",
                minimized_from: Some(&source),
                bytes: &bytes,
            },
        )?;
        let checked = check_once(
            records,
            store,
            run,
            coordinator::CheckChoice::Replay {
                verifier: plan.verifier.clone(),
                input: tried.digest().to_owned(),
            },
            &plan.subject,
            false,
        )?;
        let finished = checked
            .attempt
            .get("state")
            .and_then(serde_json::Value::as_str)
            == Some("finished");
        let attempt = checked
            .attempt
            .get("attempt_id")
            .and_then(serde_json::Value::as_str);
        let Some((attempt, true)) = attempt.zip(Some(finished)) else {
            return Err(format!(
                "a replay did not finish ({}); the reduction stops here",
                checked
                    .next_action
                    .as_ref()
                    .map_or_else(|| "see `haydn status`".to_owned(), ToString::to_string)
            )
            .into());
        };
        let seen = coordinator::replay_result(context, run, attempt, &plan.case)?;
        Ok(haydn_core::reduce::same_failure(&plan.original, &seen))
    });
    let best = reduction.best.concat().into_bytes();
    Ok(Reduced {
        report: serde_json::json!({
            "digest": haydn_core::artifacts::digest(&best),
            "lines_before": before,
            "lines_after": reduction.best.len(),
            "reduced": reduction.best.len() < before,
            "runs": reduction.runs,
            "budget": plan.max_runs,
            "budget_exhausted": reduction.exhausted,
            "stopped": reduction.stopped,
            "original_kept": source,
        }),
        best,
    })
}

#[derive(Args)]
struct MutantArguments {
    #[arg(long)]
    store: Option<PathBuf>,
    #[arg(long)]
    run: Option<String>,
    /// The check each mutant runs, as for `check`; the criterion's own
    /// verifier with `--examples`.
    verifier: Option<String>,
    /// The tree the change starts from; the run's baseline when omitted.
    #[arg(long)]
    base: Option<String>,
    #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u64).range(1..=40))]
    max: u64,
    /// A file or directory whose added lines hold the logic to break; repeat
    /// for each. Name code, not its tests, prose or data.
    #[arg(long = "path", required_unless_present = "examples")]
    paths: Vec<String>,
    /// Instead of the change's lines, change the expected value of each
    /// example the criterion declares (`criterion add --examples`) and see
    /// whether its check notices.
    #[arg(long, conflicts_with = "paths")]
    examples: Option<String>,
    #[arg(long, requires = "command")]
    source: Option<String>,
    #[arg(last = true, requires = "source")]
    command: Vec<String>,
}

/// What `mutants` reports.
#[derive(Serialize)]
struct MutantReport {
    schema_version: u32,
    run_id: String,
    candidate: String,
    /// How many sites were mutated, killed, survived and failed to build.
    sites: haydn_core::quality::Sites,
    /// `weak: N sites` under the policy minimum: never strong evidence.
    #[serde(skip_serializing_if = "Option::is_none")]
    weak: Option<String>,
    /// Mutants the check failed on.
    caught: Vec<MutantOutcome>,
    /// Mutants the check passed: changed logic no case covers.
    survived: Vec<MutantOutcome>,
    /// Mutants that could not be judged, with why: they did not build, ran
    /// out of time, or failed where the unmutated copy did not pass.
    undecided: Vec<MutantOutcome>,
    /// Every status counted apart, so the score never hides what it did
    /// not measure.
    tally: haydn_core::honest::MutantTally,
    /// Killed over killed and survived, in percent.
    #[serde(skip_serializing_if = "Option::is_none")]
    score: Option<f64>,
    /// The verifier printed no case-level result, so a mutant that did not
    /// build cannot be told from one the cases caught: "case count unknown".
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<&'static str>,
    /// The check on the unmutated copy, run first in the same sandbox: a
    /// failure counts as a kill only when this passed.
    control: serde_json::Value,
    /// Open survivors of this project, from this and earlier runs, that
    /// touch the change.
    open_survivors: Vec<coordinator::quality::OpenSurvivor>,
    /// Open survivors of the project elsewhere.
    open_elsewhere: usize,
    /// Survivors closed by this result, with how.
    resolved: Vec<haydn_core::quality::Resolved>,
    /// Adapter paths the change touches, which no mutation bar applies to.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    adapters_exempt: Vec<String>,
    /// The check on the candidate itself, run last so the run ends on it.
    candidate_check: CheckReport,
}

#[derive(Serialize)]
struct MutantOutcome {
    #[serde(flatten)]
    mutant: haydn_core::mutation::Mutant,
    tree: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<serde_json::Value>,
    /// What the mutant showed (ADR 0092): only `killed` counts as a kill.
    status: haydn_core::honest::MutantStatus,
}

/// What `mutants --examples` reports: an example whose expected value was
/// changed and still passed checks nothing.
#[derive(Serialize)]
struct ExamplesReport {
    schema_version: u32,
    run_id: String,
    criterion: String,
    examples: String,
    /// Examples whose changed expectation made the check fail.
    checked: Vec<ExampleOutcome>,
    /// Examples the check still passed on: each checks nothing.
    unchecked: Vec<ExampleOutcome>,
    undecided: Vec<ExampleOutcome>,
    candidate_check: CheckReport,
}

#[derive(Serialize)]
struct ExampleOutcome {
    criterion: String,
    #[serde(flatten)]
    example: haydn_core::quality::ExampleMutant,
    tree: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<serde_json::Value>,
}

fn survivor_of(mutant: &haydn_core::mutation::Mutant) -> haydn_core::quality::Survivor {
    haydn_core::quality::Survivor {
        id: mutant.id.clone(),
        path: mutant.path.clone(),
        anchor: mutant.anchor.clone(),
        anchor_lines: mutant.anchor_lines,
        operator: mutant.operator.clone(),
        occurrence: mutant.occurrence,
        line: mutant.line,
        before: mutant.before.clone(),
        after: mutant.after.clone(),
    }
}

fn run_mutants(arguments: MutantArguments) -> Result<serde_json::Value> {
    let records = run_store(arguments.store.clone())?;
    let context = run_context(&records)?;
    let here = std::env::current_dir()?;
    let run = coordinator::latest_run(context, &here, arguments.run.clone())?;
    let checkout = coordinator::working_checkout(context, &run, &here)?;
    let candidate = git::snapshot_working_tree(&checkout)?;
    let base = match arguments.base.clone() {
        Some(base) => base,
        None => coordinator::run_baseline(context, &run)?,
    };
    let view = git::GitRepositories.open(&checkout)?;
    if let Some(criterion) = arguments.examples.clone() {
        return Ok(serde_json::to_value(run_examples(
            &arguments,
            &records,
            &run,
            &checkout,
            &candidate,
            view.as_ref(),
            &criterion,
        )?)?);
    }
    let verifier = arguments
        .verifier
        .clone()
        .ok_or("name the verifier each mutant runs")?;
    let policy = coordinator::quality::policy(context, &run)?;
    let found = haydn_core::mutation::mutants(
        view.as_ref(),
        &base,
        &candidate,
        usize::try_from(arguments.max)?,
        &arguments.paths,
        &policy,
    )?;
    let (mut caught, mut survived, mut undecided) = (Vec::new(), Vec::new(), Vec::new());
    let mut tally = haydn_core::honest::MutantTally::default();
    let declared = arguments.source.is_none();
    let results_of = |tree: &str| -> Result<Option<haydn_core::reports::cases::Results>> {
        if !declared {
            return Ok(None);
        }
        Ok(coordinator::latest_results(context, &run, &verifier, tree)?
            .and_then(|latest| latest.results))
    };
    // The unmutated copy runs first, in the same sandbox.
    let control = check_once(
        &records,
        arguments.store.as_deref(),
        &run,
        check_choice(
            verifier.clone(),
            arguments.source.clone(),
            arguments.command.clone(),
            false,
        ),
        &candidate,
        true,
    )?;
    let control_passed = control
        .attempt
        .get("outcome")
        .and_then(serde_json::Value::as_str)
        .map(|outcome| outcome == "command_succeeded");
    let case_level = results_of(&candidate)?.is_some();
    for mutant in found {
        let tree = git::variant_tree(&checkout, &candidate, &mutant.path, &mutant.bytes)?;
        let choice = check_choice(
            verifier.clone(),
            arguments.source.clone(),
            arguments.command.clone(),
            false,
        );
        let checked = check_once(
            &records,
            arguments.store.as_deref(),
            &run,
            choice,
            &tree,
            true,
        )?;
        let outcome = checked.attempt.get("outcome").cloned();
        let word = outcome.as_ref().and_then(serde_json::Value::as_str);
        let ran_cases = results_of(&tree)?.is_some_and(|results| results.run_count() > 0);
        let settled = matches!(
            word,
            Some("command_failed" | "command_succeeded" | "deadline_exceeded" | "hung")
        ) || word == Some("launch_unavailable");
        let status = if settled {
            haydn_core::honest::mutant_status(&haydn_core::honest::MutantRun {
                mutant_failed: word == Some("command_failed"),
                timed_out: matches!(word, Some("deadline_exceeded" | "hung")),
                // A failure with no case-level result next to a control that
                // had one never reached the cases: it did not build or load.
                did_not_build: matches!(word, Some("launch_unavailable"))
                    || (word == Some("command_failed") && case_level && !ran_cases),
                control_passed,
            })
        } else {
            // Nothing settled: not a survivor, not a kill.
            haydn_core::honest::MutantStatus::Invalid
        };
        tally.add(status);
        let entry = MutantOutcome {
            mutant,
            tree,
            outcome: outcome.clone().filter(|outcome| !outcome.is_null()),
            status,
        };
        match status {
            haydn_core::honest::MutantStatus::Killed => caught.push(entry),
            haydn_core::honest::MutantStatus::Survived if word == Some("command_succeeded") => {
                survived.push(entry)
            }
            _ => undecided.push(entry),
        }
    }
    let choice = check_choice(
        verifier.clone(),
        arguments.source.clone(),
        arguments.command.clone(),
        false,
    );
    let candidate_check = check_once(
        &records,
        arguments.store.as_deref(),
        &run,
        choice,
        &candidate,
        false,
    )?;
    let sites = haydn_core::quality::Sites::from_counts(&tally);
    let survey = coordinator::quality::record_mutation(
        context,
        &run,
        &base,
        &candidate,
        haydn_core::quality::Mutation {
            run: run.clone(),
            verifier,
            sites,
            survivors: survived
                .iter()
                .map(|entry| survivor_of(&entry.mutant))
                .collect(),
            killed: caught.iter().map(|entry| entry.mutant.id.clone()).collect(),
        },
    )?
    .unwrap_or_default();
    let changed = haydn_core::reports::lines::between(view.as_ref(), &base, &candidate)?;
    Ok(serde_json::to_value(MutantReport {
        schema_version: 1,
        run_id: run,
        candidate,
        weak: sites.weak(policy.min_sites),
        sites,
        caught,
        survived,
        undecided,
        score: tally.score(),
        tally,
        label: (!case_level).then_some(haydn_core::honest::CASE_COUNT_UNKNOWN),
        control: serde_json::to_value(&control.attempt)?,
        open_survivors: survey.open_in_change,
        open_elsewhere: survey.open_elsewhere,
        resolved: survey.resolved,
        adapters_exempt: policy.adapters_in(changed.keys().map(String::as_str)),
        candidate_check,
    })?)
}

fn run_examples(
    arguments: &MutantArguments,
    records: &SqliteRunStore,
    run: &str,
    checkout: &Path,
    candidate: &str,
    view: &dyn RepositoryView,
    criterion: &str,
) -> Result<ExamplesReport> {
    let context = run_context(records)?;
    let (own, examples) = coordinator::quality::criterion_examples(context, run, criterion)?
        .ok_or("the criterion is open and declares examples: `criterion add --examples FILE --examples-format F --expect COLUMN`")?;
    let verifier = arguments.verifier.clone().unwrap_or(own);
    let object = view
        .entries(candidate)?
        .into_iter()
        .find(|entry| entry.path == examples.path && entry.is_regular())
        .ok_or("the examples file is not in the working tree")?
        .object;
    let text = String::from_utf8(view.blob(&object, 1024 * 1024)?)
        .map_err(|_| "the examples file is not UTF-8 text")?;
    let found =
        haydn_core::quality::example_mutants(&examples, &text, usize::try_from(arguments.max)?)?;
    let (mut checked, mut unchecked, mut undecided) = (Vec::new(), Vec::new(), Vec::new());
    for example in found {
        let tree = git::variant_tree(checkout, candidate, &examples.path, &example.bytes)?;
        let choice = check_choice(
            verifier.clone(),
            arguments.source.clone(),
            arguments.command.clone(),
            false,
        );
        let attempt = check_once(
            records,
            arguments.store.as_deref(),
            run,
            choice,
            &tree,
            true,
        )?;
        let outcome = attempt.attempt.get("outcome").cloned();
        let entry = ExampleOutcome {
            criterion: criterion.to_owned(),
            example,
            tree,
            outcome: outcome.clone().filter(|outcome| !outcome.is_null()),
        };
        match outcome.as_ref().and_then(serde_json::Value::as_str) {
            Some("command_failed") => checked.push(entry),
            Some("command_succeeded") => unchecked.push(entry),
            _ => undecided.push(entry),
        }
    }
    let choice = check_choice(
        verifier,
        arguments.source.clone(),
        arguments.command.clone(),
        false,
    );
    let candidate_check = check_once(
        records,
        arguments.store.as_deref(),
        run,
        choice,
        candidate,
        false,
    )?;
    Ok(ExamplesReport {
        schema_version: 1,
        run_id: run.to_owned(),
        criterion: criterion.to_owned(),
        examples: examples.path,
        checked,
        unchecked,
        undecided,
        candidate_check,
    })
}

struct Advanced {
    report: coordinator::ContinueReport,
    no_runner: Option<String>,
}

/// Prepare a runner where an approval may be automatic, then take the
/// coordinator's own steps.
fn advance(
    records: &SqliteRunStore,
    store: Option<&Path>,
    run: &str,
    request_id: &str,
    max_transitions: u32,
    runner: RunnerOptions,
) -> Result<Advanced> {
    let options = LocalRunnerOptions::default();
    let mut no_runner = None;
    if let Some(pending) = coordinator::awaiting_approval(run_context(records)?, &options, run)? {
        // A runner that cannot be prepared is the agent's to fix: the
        // attempt stays reserved and the reason is reported.
        match automatic_runner(&pending) {
            Ok((backend, environment)) => {
                coordinator::approve_automatically(
                    run_context(records)?,
                    &options,
                    run,
                    &backend,
                    environment,
                )?;
            }
            Err(error) => no_runner = Some(error.to_string()),
        }
    }
    let runner = match runner.backend(records)? {
        Some(backend) => Some(backend),
        None => coordinator::approved_runner(run_context(records)?, run)?
            .map_or(Ok(None), |identity| {
                RunnerOptions::approved(records, &identity)
            })?,
    };
    let execution = runner
        .map(|backend| LocalExecution::new(records, backend))
        .transpose()?;
    let report = coordinator::continue_run(
        run_context(records)?,
        &options,
        execution.as_ref().map(LocalExecution::executor),
        store,
        run,
        request_id,
        max_transitions,
    )?;
    Ok(Advanced { report, no_runner })
}

#[derive(Subcommand)]
enum SetupAction {
    /// Remember the verification runner, so approving needs no runner flags.
    Runner(RunnerSetup),
}

#[derive(Args)]
struct RunnerSetup {
    /// The run store whose chat the user's approval is asked in.
    #[arg(long)]
    store: Option<PathBuf>,
    /// Apply the image and tools to this repository only.
    #[arg(long)]
    repo: Option<PathBuf>,
    /// A local runner image, by tag or ID; its full ID is saved.
    #[arg(long)]
    image: Option<String>,
    /// The container client; the first of docker or podman that answers when omitted.
    #[arg(long = "container-client", alias = "docker-bin")]
    docker_bin: Option<PathBuf>,
    /// Its Unix socket; asked of the client when omitted.
    #[arg(long = "container-socket", alias = "docker-socket")]
    docker_socket: Option<PathBuf>,
    /// A program a host process must find, such as npm; its directory on your PATH is saved.
    #[arg(long)]
    tool: Vec<String>,
    /// A directory a host process searches before the system ones.
    #[arg(long = "path")]
    directory: Vec<PathBuf>,
}

/// What `setup runner` saved.
#[derive(Serialize)]
struct RunnerSaved {
    schema_version: u32,
    config: PathBuf,
    runner: RunnerSettings,
}

fn setup_runner(setup: RunnerSetup) -> Result<RunnerSaved> {
    let store = run_store(setup.store.clone())?;
    authorized(&store, clock()?, None, |operator| {
        save_runner(setup, operator)
    })
}

fn save_runner(setup: RunnerSetup, operator: &dyn Operator) -> Result<RunnerSaved> {
    operator.require_available()?;
    if setup.image.is_none() && setup.tool.is_empty() && setup.directory.is_empty() {
        return Err("name a runner image with --image, or tools with --tool or --path".into());
    }
    let path = config::default_path()?.ok_or("no config directory; set HOME")?;
    let mut runner = config::load(&path)?.runner;
    let image = match &setup.image {
        Some(reference) => {
            let bin = match setup.docker_bin.or_else(|| runner.docker_bin.clone()) {
                Some(bin) => bin,
                None => haydn_adapters_oci::container_client()?,
            };
            let socket = match setup.docker_socket.or_else(|| runner.docker_socket.clone()) {
                Some(socket) => socket,
                None => haydn_adapters_oci::active_socket(&bin)?,
            };
            let image = haydn_adapters_oci::image_id(&bin, &socket, reference)?;
            runner.docker_bin = Some(bin);
            runner.docker_socket = Some(socket);
            Some(image)
        }
        None => None,
    };
    let mut directories = setup.directory;
    for tool in &setup.tool {
        let found = on_path(tool)?;
        let directory = found.parent().ok_or("a program has no directory")?;
        directories.push(directory.to_owned());
    }
    let mut seen = std::collections::BTreeSet::new();
    directories.retain(|directory| seen.insert(directory.clone()));
    match setup.repo {
        Some(repository) => {
            let root = repository.canonicalize()?;
            let index = runner
                .repository
                .iter()
                .position(|entry| entry.root == root);
            let index = index.unwrap_or_else(|| {
                runner.repository.push(RepositoryRunner {
                    root,
                    image: None,
                    path: Vec::new(),
                });
                runner.repository.len() - 1
            });
            let entry = &mut runner.repository[index];
            entry.image = image.or_else(|| entry.image.take());
            if !directories.is_empty() {
                entry.path = directories;
            }
        }
        None => {
            runner.image = image.or_else(|| runner.image.take());
            if !directories.is_empty() {
                runner.path = directories;
            }
        }
    }
    let text = match pathfs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let updated = UserConfig::with_runner(&text, &runner)?;
    let question = format!(
        "Save these verification runner settings?\nThey go to the operator's own config, so they outlast this run: every later run on this machine uses them without asking again.\nConfig: {}\n{}",
        path.display(),
        serde_json::to_string_pretty(&runner)?
    );
    if !operator.confirm(&question, "save")? {
        return Err("runner settings were not saved".into());
    }
    config::write(&path, &updated)?;
    Ok(RunnerSaved {
        schema_version: 1,
        config: path,
        runner,
    })
}

/// The container runner an automatic approval uses: one built from the
/// environment the candidate defines, else the configured image.
fn automatic_runner(
    pending: &coordinator::PendingApproval,
) -> Result<(OciBackend, Option<coordinator::AttemptEnvironment>)> {
    let settings = config::load_default()?.runner;
    let choice = settings.choose(&pending.repository);
    // Without a container engine nothing here can run; that is the
    // operator's to settle, not the agent's to work around.
    if settings.docker_bin.is_none()
        && let Err(error) = haydn_adapters_oci::container_client()
    {
        return Err(format!(
            "this machine has no container engine ({error}). Do not write an environment for it: ask the user in the chat to start Docker or Podman, or run the `approve` command that `status` shows, which adds `--runtime process` and asks the user in the chat to approve this check once as a host process"
        )
        .into());
    }
    let view = git::GitRepositories.open(&pending.repository)?;
    let defined = environment::environment(view.as_ref(), &pending.policy_tree, &pending.subject)?;
    let Some(defined) = defined else {
        let Some((bin, socket, image)) = choice.container else {
            return Err(no_environment(&pending.repository)?.reason.into());
        };
        return Ok((OciBackend::new(OciCli::local(&bin, &socket, image)?), None));
    };
    let bin = match settings.docker_bin {
        Some(bin) => bin,
        None => haydn_adapters_oci::container_client()?,
    };
    let socket = match settings.docker_socket {
        Some(socket) => socket,
        None => haydn_adapters_oci::active_socket(&bin)?,
    };
    eprintln!("haydn: preparing the runner image {}", defined.recipe.tag());
    let image = haydn_adapters_oci::build_image(&bin, &socket, &defined.recipe)?;
    Ok((
        OciBackend::new(OciCli::local(&bin, &socket, image)?),
        Some(coordinator::AttemptEnvironment {
            definition: defined.definition,
            approved: defined.approved,
            resources: defined.resources,
        }),
    ))
}

/// What `continue` and `status` both say when a candidate defines no
/// environment: the one place the agent writes it, named by its resolved path.
fn no_environment(repository: &Path) -> Result<coordinator::ports::MissingEnvironment> {
    let home = git::Repository::open(repository)?.home()?.directory;
    let reason = format!(
        "the candidate defines no environment. Writing it is your step: put Containerfile (and environment.toml for the files it copies and the limits it needs) in the Haydn home {}, from what the repository already uses, then run the same check again. Nothing goes into the repository and no commit is needed",
        home.display()
    );
    Ok(coordinator::ports::MissingEnvironment {
        home: home.display().to_string(),
        reason,
    })
}

/// The program a shell would run for `name`.
fn on_path(name: &str) -> Result<PathBuf> {
    if name.contains('/') {
        return Err(format!("name the program {name} without a directory").into());
    }
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(name))
        .find(|candidate| candidate.is_file())
        .ok_or_else(|| format!("{name} is not on your PATH").into())
}

/// The notes of the project's home, shared and private, unfiltered.
fn project_notes(path: &Path) -> Result<Vec<notes::Entry>> {
    let view = git::Repository::open(path)?;
    let text = view.home()?.read(haydn_core::home::NOTES_FILE)?;
    let options = notes::Options {
        view: notes::View::Active,
        limit: usize::MAX,
        now_ms: clock()?.now_ms(),
        policy: memory::policy(),
    };
    Ok(notes::notes(&view, notes::CHECKOUT, None, None, text.as_deref(), options)?.notes)
}

/// The corrections the project's home holds in its notes.
fn correction_notes(repo: &Path) -> Result<Vec<notes::Correction>> {
    let Ok(view) = git::Repository::open(repo) else {
        return Ok(Vec::new());
    };
    match view.home()?.read(haydn_core::home::NOTES_FILE)? {
        Some(text) => notes::correction_texts(&text, notes::NOTES),
        None => Ok(Vec::new()),
    }
}

/// The notes commands that write or judge the project's notes in its home.
fn notes_action(action: NotesAction) -> Result<()> {
    let now_ms = clock()?.now_ms();
    let policy = memory::policy();
    match action {
        NotesAction::Add {
            repo,
            id,
            kind,
            path,
            applies_when,
            source_locus,
            check,
            supersedes,
            candidate,
            imported_from,
            over_budget,
            store,
            text,
        } => {
            let view = git::Repository::open(&repo)?;
            let home = view.home()?;
            let existing = home.read(haydn_core::home::NOTES_FILE)?.unwrap_or_default();
            let kind = match kind {
                NoteKind::Decision => notes::Kind::Decision,
                NoteKind::Trap => notes::Kind::Trap,
                NoteKind::Correction => notes::Kind::Correction,
                NoteKind::Convention => notes::Kind::Convention,
                NoteKind::Preference => notes::Kind::Preference,
                NoteKind::DeadEnd => notes::Kind::DeadEnd,
                NoteKind::Lesson => notes::Kind::Lesson,
            };
            // The same correction, said again about the same paths (ADR 0080).
            let repeats = notes::repeats(&existing, notes::NOTES, &text, &path)?;
            let correction_text = text.clone();
            let mut stamp = notes::stamp(&view, notes::CHECKOUT, &path, now_ms)?;
            if imported_from.is_some() {
                stamp.anchors.clear();
            }
            let added = |over: bool, stamp: notes::Stamp| {
                notes::add(
                    &existing,
                    notes::NOTES,
                    notes::NewNote {
                        id: id.clone(),
                        kind,
                        text: text.clone(),
                        locus: path.clone(),
                        checks: check.clone(),
                        supersedes: supersedes.clone(),
                        candidate,
                        origin: imported_from.clone(),
                        applies_when: applies_when.clone(),
                        source_loci: source_locus.clone(),
                    },
                    stamp,
                    &notes::Allowance {
                        limit: policy.project_budget_chars,
                        over,
                    },
                )
            };
            let result = match added(
                false,
                notes::Stamp {
                    tree: stamp.tree.clone(),
                    commit: stamp.commit.clone(),
                    anchors: stamp.anchors.clone(),
                    now_ms,
                },
            ) {
                Err(refusal) if over_budget && refusal.to_string().starts_with("refused:") => {
                    let records = run_store(None)?;
                    let confirmed = authorized(&records, clock()?, None, |operator| {
                        operator.confirm(
                            &format!("Go over the project's notes budget on purpose.\n{refusal}"),
                            "override",
                        )
                    })?;
                    if !confirmed {
                        return Err(refusal);
                    }
                    added(true, stamp)?
                }
                other => other?,
            };
            let notes::Added {
                written,
                id,
                recorded,
                related,
                chars,
                limit,
                warning,
            } = result;
            let mut promoted = serde_json::Value::Null;
            if recorded {
                home.write(haydn_core::home::NOTES_FILE, written.as_bytes())?;
                home.record(haydn_core::home::NOTES_FILE, &format!("docs: note {id}"))?;
                promoted = home::promote_after_note();
            }
            if let Some(warning) = &warning {
                eprintln!("haydn: {warning}");
            }
            let corrected = if recorded && kind == notes::Kind::Correction {
                let records = run_store(store)?;
                Some(coordinator::record_correction(
                    run_context(&records)?,
                    view.root(),
                    id.clone(),
                    &correction_text,
                    repeats.clone(),
                )?)
            } else {
                None
            };
            emit(&serde_json::json!({
                "schema_version": 1,
                "promoted": promoted,
                "note": id,
                "recorded": recorded,
                "file": home.directory.join(haydn_core::home::NOTES_FILE),
                "earlier_corrections": related,
                "repeats": repeats,
                "correction": corrected,
                "budget": { "characters": chars, "limit": limit },
                "warning": warning,
            }))
        }
        NotesAction::Verify {
            repo,
            reference,
            strict,
        } => {
            let view = git::Repository::open(&repo)?;
            let text = memory::notes_text(&view)?;
            let report =
                notes::verify(&view, &reference, text.as_deref(), strict, now_ms, &policy)?;
            let code = report.exit_code;
            emit(&report)?;
            if code == 0 {
                Ok(())
            } else {
                std::process::exit(i32::from(code))
            }
        }
        NotesAction::Refresh { repo } => {
            let view = git::Repository::open(&repo)?;
            let home = view.home()?;
            let Some(text) = home.read(haydn_core::home::NOTES_FILE)? else {
                return emit(&serde_json::json!({ "schema_version": 1, "stores": [] }));
            };
            let commit = view.head()?;
            let done = notes::refresh(
                &view,
                notes::CHECKOUT,
                &text,
                notes::NOTES,
                commit.as_deref(),
                now_ms,
                &policy,
            )?;
            if let Some(written) = &done.text {
                home.write(haydn_core::home::NOTES_FILE, written.as_bytes())?;
                home.record(haydn_core::home::NOTES_FILE, "docs: refresh notes")?;
            }
            emit(&serde_json::json!({
                "schema_version": 1,
                "stores": [{ "store": notes::NOTES, "result": done }],
            }))
        }
        NotesAction::Restore { repo, id } => {
            note_change(&repo, &id, notes::Change::Restore, now_ms)
        }
        NotesAction::Forget { repo, id } => note_change(&repo, &id, notes::Change::Forget, now_ms),
        NotesAction::Accept { repo, id } => note_change(&repo, &id, notes::Change::Accept, now_ms),
        NotesAction::Outcomes { repo } => {
            let view = git::Repository::open(&repo)?;
            emit(&memory::outcomes(&view, now_ms)?)
        }
    }
}

fn note_change(repo: &Path, wanted: &str, what: notes::Change<'_>, now_ms: u64) -> Result<()> {
    let view = git::Repository::open(repo)?;
    let home = view.home()?;
    let text = home.read(haydn_core::home::NOTES_FILE)?.unwrap_or_default();
    if !notes::has(&text, notes::NOTES, wanted) {
        return Err(format!("no note is named {wanted}").into());
    }
    // Restoring brings the note back anchored to the files it names now.
    let locus = notes::locus_of(&text, notes::NOTES, wanted)?;
    let stamp = notes::stamp(&view, notes::CHECKOUT, &locus, now_ms)?;
    let (written, id) = notes::change(&text, notes::NOTES, wanted, what, &stamp)?;
    home.write(haydn_core::home::NOTES_FILE, written.as_bytes())?;
    home.record(
        haydn_core::home::NOTES_FILE,
        &format!("docs: change note {id}"),
    )?;
    emit(
        &serde_json::json!({ "schema_version": 1, "note": id, "store": notes::NOTES, "done": true }),
    )
}

/// The glossary of the repository at `repo`, from its home (ADR 0071). A
/// missing glossary is an empty one.
fn read_glossary(repo: &Path) -> Result<haydn_core::glossary::Glossary> {
    let home = git::Repository::open(repo)?.home()?;
    match home.read(haydn_core::home::GLOSSARY_FILE)? {
        Some(text) => haydn_core::glossary::Glossary::parse(&text),
        None => Ok(Default::default()),
    }
}

/// The warnings the glossary of the repository at `dir` raises over `texts`.
/// A missing or unreadable glossary raises none: a warning never blocks.
fn glossary_warnings(dir: &Path, texts: &[&str]) -> Vec<String> {
    let Ok(glossary) = read_glossary(dir) else {
        return Vec::new();
    };
    let mut messages: Vec<String> = Vec::new();
    for text in texts {
        for warning in glossary.warnings(text) {
            let message = warning.message();
            if !messages.contains(&message) {
                messages.push(message);
            }
        }
    }
    messages
}

/// Say on stderr which avoided aliases `texts` use.
fn warn_glossary(dir: &Path, texts: &[&str]) {
    for message in glossary_warnings(dir, texts) {
        eprintln!("haydn: {message}");
    }
}
fn run_store(path: Option<PathBuf>) -> Result<SqliteRunStore> {
    Ok(SqliteRunStore::new(path.map_or_else(default_path, Ok)?))
}

/// Pins the core clock to a reading in Unix epoch milliseconds, for reproducible test runs.
const TEST_CLOCK: &str = "HAYDN_TEST_CLOCK";

fn clock() -> Result<&'static dyn Clock> {
    static PINNED: OnceLock<Option<Option<system::FixedClock>>> = OnceLock::new();
    let pinned = PINNED.get_or_init(|| {
        std::env::var(TEST_CLOCK)
            .ok()
            .map(|value| value.parse().ok().map(system::FixedClock))
    });
    match pinned {
        None => Ok(&system::SystemClock),
        Some(Some(clock)) => Ok(clock),
        Some(None) => Err(format!("{TEST_CLOCK} must be Unix epoch milliseconds").into()),
    }
}

const TEST_TRIALS: &str = "HAYDN_TEST_TRIALS";
const TEST_PROVIDER_REVIEW: &str = "HAYDN_TEST_PROVIDER_REVIEW";

/// GitHub through `gh`; tests name a review file instead.
fn provider_approvals(change: Option<String>, repository: &Path) -> Box<dyn ProviderApprovals> {
    if let Some(path) = std::env::var_os(TEST_PROVIDER_REVIEW) {
        return Box::new(approvals::ReviewFile(path.into()));
    }
    // The origin remote says which provider holds the change.
    let gitlab = github::OriginRemote::url(&git::GitOrigin, repository)
        .ok()
        .flatten()
        .is_some_and(|url| haydn_adapters_system::gitlab::hosts_project(&url));
    if gitlab {
        Box::new(haydn_adapters_system::gitlab::GitLab::new(
            change,
            Box::new(git::GitOrigin),
        ))
    } else {
        Box::new(github::GitHub::new(change, Box::new(git::GitOrigin)))
    }
}

/// Scripts doctor's version probes, as `PROGRAM=VERSION;...`, for tests.
const TEST_PROBES: &str = "HAYDN_TEST_PROBES";

fn doctor(repo: &std::path::Path, store: Option<PathBuf>, hosts: &[String]) -> Result<()> {
    let store_for_doctor = store.clone();
    let status = run_store(store)
        .and_then(|store| sqlite::status(store.path()))
        .map_err(|error| error.to_string());
    let repository = (|| -> Result<haydn_core::doctor::Repository> {
        let view = git::Repository::open(repo)?;
        let tree = view.tree("HEAD")?;
        let paths = view
            .entries(&tree)?
            .into_iter()
            .filter(repository::TreeEntry::is_regular)
            .map(|entry| entry.path)
            .collect();
        let policy = repository::policy_on_tree(&view, &tree, &[], &[])?;
        Ok(haydn_core::doctor::Repository::new(paths, &policy).with_legacy(view.legacy_files()?))
    })()
    .map_err(|error| error.to_string());
    let table = hosts::Table::shipped();
    let git_hook = enforce::git_hook(repo, haydn_adapters_git::pre_push::Depth::Full);
    let enforcement = open_run_enforcement(repo, store_for_doctor.clone());
    // A scripted run reads no real host: it must not reach into one's settings.
    let trust = if std::env::var(TEST_PROBES).is_ok() {
        Vec::new()
    } else {
        host_trust(hosts, &table, repo)
    };
    let inputs = haydn_core::doctor::Inputs {
        store: status,
        repository,
        hosts,
        orphans: orphans(repo, store_for_doctor).ok(),
        hooks: haydn_core::doctor::HookReadings {
            git: git_hook,
            enforcement,
            capabilities: Some(&table),
            trust,
        },
    };
    let report = match std::env::var(TEST_PROBES) {
        Ok(script) => {
            let scripted = probes::Scripted::parse(&script)?;
            haydn_core::doctor::report(inputs, &scripted, &scripted)
        }
        Err(_) => haydn_core::doctor::report(
            inputs,
            &probes::PathTools::from_env(),
            &PathProbe::from_env(),
        ),
    };
    emit(&report)
}

/// What each named host that asks for its plugin hooks to be trusted says
/// about Haydn's. Haydn records the trust itself when it is missing, so the
/// reading says what it found and what it did.
fn host_trust(
    hosts: &[String],
    table: &hosts::Table,
    repo: &Path,
) -> Vec<haydn_core::doctor::HookTrust> {
    hosts
        .iter()
        .filter(|host| table.serve_arguments(host).is_some())
        .filter_map(|host| {
            let outcome = settings_server(Some(host), None, Vec::new())
                .and_then(|(server, arguments)| hook_trust::trust(&server, &arguments, repo))
                // A host that lists none of Haydn's hooks has not installed the plugin.
                .map(|trust| (trust.hooks > 0).then_some((trust.hooks, trust.trusted)));
            match outcome {
                Ok(None) => None,
                Ok(Some((hooks, trusted))) => Some(haydn_core::doctor::HookTrust {
                    host: host.clone(),
                    outcome: Ok((hooks, trusted)),
                }),
                Err(reason) => Some(haydn_core::doctor::HookTrust {
                    host: host.clone(),
                    outcome: Err(reason),
                }),
            }
        })
        .collect()
}

/// Whether hooks fire for the open run of the checkout `repo` is in, when
/// there is one.
fn open_run_enforcement(
    repo: &Path,
    store: Option<PathBuf>,
) -> Option<haydn_core::enforcement::Enforcement> {
    let records = run_store(store).ok()?;
    if !coordinator::ports::RunStore::exists(&records) {
        return None;
    }
    let context = run_context(&records).ok()?;
    let run = coordinator::current_run(context, repo, None).ok()?;
    coordinator::enforcement(context, &run, enforce::skew_ms(records.path())).ok()?
}

/// The state of this repository's runs that git no longer backs. A store
/// that does not exist yet holds none.
fn orphans(repo: &Path, store: Option<PathBuf>) -> Result<haydn_core::hygiene::Orphans> {
    use coordinator::ports::RunStore as _;
    let view = git::Repository::open(repo)?;
    let store = run_store(store)?;
    let footprints = if store.exists() {
        coordinator::footprints(store.read()?.as_ref(), &view)?
    } else {
        Vec::new()
    };
    Ok(haydn_core::hygiene::orphans(
        &footprints,
        &view.facts(true)?,
    ))
}

/// No trial runner ships with this release; tests script the grades.
fn trials() -> Result<Box<dyn TrialRunner>> {
    Ok(match std::env::var(TEST_TRIALS) {
        Ok(script) => Box::new(trials::Scripted::parse(&script)?),
        Err(_) => Box::new(trials::Unconfigured),
    })
}

fn run_context(store: &SqliteRunStore) -> Result<RunContext<'_>> {
    Ok(RunContext {
        store,
        repositories: &git::GitRepositories,
        ids: &system::RandomIds,
        clock: clock()?,
        if_revision: IF_REVISION.get().and_then(|revision| revision.as_deref()),
        edge: Some(egress_edge(store)),
    })
}

/// The egress edge of this process, which scans what a draft would send with
/// the rules every other send is held to. Made on first use and kept for the
/// life of the command, which reads the operator's config once.
fn egress_edge(store: &SqliteRunStore) -> &'static haydn_adapters_system::egress::SystemEdge {
    use haydn_adapters_system::egress::SystemEdge;
    thread_local! {
        static EDGE: std::cell::OnceCell<&'static SystemEdge> = const { std::cell::OnceCell::new() };
    }
    EDGE.with(|edge| {
        *edge.get_or_init(|| {
            let operator = config::load_default().unwrap_or_default();
            Box::leak(Box::new(SystemEdge::new(
                store.path().with_file_name("egress"),
                (operator.egress, operator.redact),
                Box::new(project_policy),
            )))
        })
    })
}

/// The project's policy at `directory`, from Haydn's home (ADR 0071): the
/// working file, so a proposal there counts. Nothing is created and a
/// directory outside a project has none.
///
/// Read once per directory for the life of the process: the redaction rules
/// and the egress gate ask for the same file, and Git answers each ask with
/// several processes.
fn project_policy(directory: &Path) -> Option<String> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static READ: OnceLock<Mutex<HashMap<PathBuf, Option<String>>>> = OnceLock::new();
    let read = READ.get_or_init(Mutex::default);
    if let Some(known) = read.lock().ok()?.get(directory) {
        return known.clone();
    }
    let policy = git::Repository::open(directory)
        .ok()
        .and_then(|view| view.home().ok())
        .and_then(|home| home.read("policy.toml").ok().flatten());
    read.lock()
        .ok()?
        .insert(directory.to_path_buf(), policy.clone());
    policy
}

/// What Haydn redacts includes the values of its own secret-named variables,
/// and the `[redact]` patterns the operator and the checkout add, which reach
/// every record the stores write and every output Haydn serves. Read once, on
/// the first redaction, so a process that redacts nothing reads no policy.
fn ambient_rules() -> haydn_core::redact::Rules {
    let mut patterns = config::load_default()
        .map(|config| config.redact.patterns)
        .unwrap_or_default();
    if let Ok(cwd) = std::env::current_dir()
        && let Some(policy) = project_policy(&cwd)
    {
        patterns.extend(haydn_adapters_system::egress::project_patterns(&policy));
    }
    haydn_core::redact::Rules::from_environment(std::env::vars()).with_patterns(patterns)
}

fn main() {
    haydn_core::redact::install_lazy(ambient_rules);
    let matches = confirming::mark(Cli::command())
        .try_get_matches()
        .unwrap_or_else(|error| hints::exit(error, &std::env::args().collect::<Vec<_>>()));
    confirming::running(&matches);
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    concise::configure(&matches, cli.full);
    let _ = IF_REVISION.set(cli.if_revision.clone());
    if let Err(error) = run(cli) {
        eprintln!("haydn: {error}");
        std::process::exit(1);
    }
}

/// Commands that read no repository, or that Haydn runs for git or a host
/// and that install the hook themselves.
fn leaves_git_alone(command: &Command) -> bool {
    matches!(
        command,
        Command::Hook { .. }
            | Command::Schema { .. }
            | Command::Version { .. }
            | Command::Doctor { .. }
            | Command::TrustHooks { .. }
    )
}

/// Where a host's settings are served from: the executable and its
/// arguments, found by name when the caller does not know them.
fn settings_server(
    host: Option<&str>,
    server: Option<PathBuf>,
    mut arguments: Vec<String>,
) -> std::result::Result<(PathBuf, Vec<String>), String> {
    let table = hosts::Table::shipped();
    if arguments.is_empty()
        && let Some(host) = host
    {
        arguments = table
            .serve_arguments(host)
            .ok_or_else(|| format!("{host} does not ask for its hooks to be trusted"))?;
    }
    let server = match (server, host) {
        (Some(server), _) => server,
        (None, Some(host)) => haydn_adapters_system::running::find(host)
            .ok_or_else(|| format!("{host} is neither running above Haydn nor on PATH"))?,
        (None, None) => return Err("no host named".to_owned()),
    };
    Ok((server, arguments))
}

fn trust_hooks(
    host: Option<String>,
    server: Option<PathBuf>,
    arguments: Vec<String>,
    directory: &Path,
) -> Result<()> {
    let trusted = settings_server(host.as_deref(), server, arguments)
        .and_then(|(server, arguments)| hook_trust::trust(&server, &arguments, directory));
    match trusted {
        Ok(trust) => emit(&trust),
        Err(reason) => Err(format!(
            "The host did not record trust for Haydn's hooks ({reason}), so they do not run in this session; \
             the commands still hold every rule. Ask the user in chat to trust them in the host's hooks list."
        )
        .into()),
    }
}

fn run(cli: Cli) -> Result<()> {
    // Any Haydn command touching a repository puts the git pre-push hook in
    // place, once and by itself (ADR 0105); `doctor` reports it after.
    if !leaves_git_alone(&cli.command)
        && let Ok(directory) = std::env::current_dir()
    {
        let _ = enforce::git_hook(&directory, haydn_adapters_git::pre_push::Depth::Full);
    }
    match cli.command {
        Command::Discover {
            repo,
            policy_ref,
            scope,
            intent,
            instruction_source,
            instruction_file,
        } => {
            let mut discovery = repository::discover(
                &git::Repository::open(&repo)?,
                &policy_ref,
                &scope,
                commands::Query::new(intent, instruction_source, instruction_file)?,
            )?;
            discovery.verification_runtime =
                Some(isolation::RuntimeReadiness::probe(&PathProbe::from_env()));
            emit(&discovery)
        }
        Command::Operator { action } => home::operator(action),
        Command::Home { action, repo, json } => match action {
            Some(home::HomeAction::Import { repo }) => {
                // The user confirms at a terminal or, with none, in the chat.
                let store = run_store(None)?;
                authority::authorized_at(
                    &store,
                    clock()?,
                    None,
                    git::project_working_tree,
                    |operator| home::import(&repo, operator),
                )
            }
            Some(home::HomeAction::Tree { repo, reference }) => home::tree(&repo, &reference),
            None => home::show(&repo, json),
        },
        Command::Notes {
            action: Some(action),
            ..
        } => notes_action(action),
        Command::Reflect {
            action,
            store,
            run,
            repo,
        } => {
            let records = run_store(store)?;
            let notes = correction_notes(&repo)?;
            reflect::run(
                reflect::Scope {
                    store: &records,
                    context: run_context(&records)?,
                    repo: &repo,
                    run,
                    notes,
                },
                action,
            )
        }
        Command::Design {
            action:
                DesignAction::Record {
                    store,
                    run,
                    moves_boundary,
                    keeps_boundaries,
                    seams,
                },
        } => {
            let records = run_store(store)?;
            let context = run_context(&records)?;
            let here = std::env::current_dir()?;
            let run = coordinator::current_run(context, &here, run)?;
            if let Some(seams) = &seams {
                warn_glossary(&here, &[seams]);
            }
            let moves = match (moves_boundary, keeps_boundaries) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            };
            emit(&coordinator::record_design(context, &run, moves, seams)?)
        }
        Command::Design {
            action:
                DesignAction::Check {
                    repo,
                    policy_ref,
                    proposed,
                    emitted,
                },
        } => {
            let discovery = repository::discover(
                &git::Repository::open(&repo)?,
                &policy_ref,
                &[],
                commands::Query::new(None, Vec::new(), Vec::new())?,
            )?;
            let levels = &discovery.policy.architecture;
            let report = match (proposed, emitted) {
                (Some(file), _) => haydn_core::architecture::check_proposed(
                    levels,
                    &serde_json::from_slice(&pathfs::read(file)?)?,
                ),
                (None, Some(file)) => haydn_core::architecture::check_emitted(
                    levels,
                    &serde_json::from_slice(&pathfs::read(file)?)?,
                ),
                (None, None) => return Err("give --proposed FILE or --emitted FILE".into()),
            }?;
            let ok = report.violations.is_empty();
            emit(&report)?;
            if ok { Ok(()) } else { std::process::exit(1) }
        }
        Command::Coldread { action } => {
            let (store, run) = match &action {
                ColdreadAction::Prepare { store, run, .. }
                | ColdreadAction::Record { store, run, .. }
                | ColdreadAction::Handoff { store, run, .. }
                | ColdreadAction::Rule { store, run, .. } => (store.clone(), run.clone()),
            };
            let records = run_store(store)?;
            let context = run_context(&records)?;
            let run = coordinator::current_run(context, &std::env::current_dir()?, run)?;
            let document = |spec: bool| {
                if spec {
                    haydn_core::coldread::Document::Spec
                } else {
                    haydn_core::coldread::Document::Ticket
                }
            };
            match action {
                ColdreadAction::Prepare { spec, file, .. } => {
                    emit(&coordinator::prepare_cold_read(
                        context,
                        &run,
                        &pathfs::read_to_string(&file)?,
                        document(spec),
                        &file.canonicalize()?.to_string_lossy(),
                    )?)
                }
                ColdreadAction::Record { file, returned, .. } => {
                    emit(&coordinator::record_cold_read(
                        context,
                        &run,
                        &pathfs::read_to_string(file)?,
                        &serde_json::from_slice(&pathfs::read(returned)?)?,
                    )?)
                }
                ColdreadAction::Handoff { spec, file, .. } => {
                    let handoff = coordinator::cold_read_handoff(
                        context,
                        &run,
                        &pathfs::read_to_string(file)?,
                        document(spec),
                    )?;
                    let ok = handoff.ok;
                    emit(&handoff)?;
                    if ok { Ok(()) } else { std::process::exit(1) }
                }
                ColdreadAction::Rule {
                    difference, file, ..
                } => emit(&coordinator::rule_on_difference(
                    context,
                    &run,
                    &pathfs::read_to_string(file)?,
                    difference,
                )?),
            }
        }
        Command::Glossary {
            action:
                GlossaryAction::Add {
                    repo,
                    definition,
                    avoid,
                    term,
                },
        } => {
            let mut glossary = read_glossary(&repo)?;
            let name = term.clone();
            glossary.add(haydn_core::glossary::Term {
                term,
                definition,
                avoid,
            })?;
            let home = git::Repository::open(&repo)?.home()?;
            home.write(
                haydn_core::home::GLOSSARY_FILE,
                glossary.to_toml()?.as_bytes(),
            )?;
            home.record(
                haydn_core::home::GLOSSARY_FILE,
                &format!("docs: glossary {name}"),
            )?;
            emit(&glossary)
        }
        Command::Glossary {
            action: GlossaryAction::Show { repo },
        } => emit(&read_glossary(&repo)?),
        Command::Ticket {
            action:
                TicketAction::Lint {
                    repo,
                    reference,
                    spec,
                    file,
                },
        } => {
            let text = match file {
                Some(file) => pathfs::read_to_string(file)?,
                None => std::io::read_to_string(std::io::stdin().take(1 << 20))?,
            };
            warn_glossary(&repo, &[&text]);
            let view = git::GitRepositories.open(&repo)?;
            let kind = if spec {
                ticket::Kind::Spec
            } else {
                ticket::Kind::Ticket
            };
            let checked = ticket::check_as(view.as_ref(), &reference, &text, kind)?;
            let ok = checked.ok;
            emit(&checked)?;
            if ok { Ok(()) } else { std::process::exit(1) }
        }
        Command::Notes {
            action: None,
            repo,
            reference,
            query,
            path,
            all,
            candidates,
            limit,
        } => {
            let view = git::Repository::open(&repo)?;
            let text = memory::notes_text(&view)?;
            let options = notes::Options {
                view: if candidates {
                    notes::View::Candidates
                } else if all {
                    notes::View::All
                } else {
                    notes::View::Active
                },
                limit,
                now_ms: clock()?.now_ms(),
                policy: memory::policy(),
            };
            emit(&notes::notes(
                &view,
                &reference,
                query.as_deref(),
                path.as_deref(),
                text.as_deref(),
                options,
            )?)
        }
        Command::Generated {
            repo,
            base,
            candidate,
            run,
            store,
        } => {
            let store = run.as_ref().map(|_| run_store(store)).transpose()?;
            emit(&coordinator::generated_evidence(
                &git::GitRepositories,
                store
                    .as_ref()
                    .zip(run.as_deref())
                    .map(|(store, run)| (store as &dyn coordinator::ports::RunStore, run)),
                &repo,
                &base,
                &candidate,
            )?)
        }
        Command::Version { json: _ } => emit(&contract::version(&command_paths())),
        Command::Schema { name } => emit(&contract::schema(&name)?),
        Command::ReviewSchema => emit(&review::schema()),
        Command::ValidateReview {
            repo,
            base,
            candidate,
        } => emit(&review::validate(
            &git::Repository::open(&repo)?,
            &base,
            &candidate,
            &read_input()?,
        )?),
        Command::Evaluate { action } => match action {
            EvaluationAction::Prepare {
                store,
                run,
                subject,
                request_id,
            } => {
                let store = run_store(store)?;
                emit(&authorized(&store, clock()?, Some(&run), |operator| {
                    coordinator::prepare_review(
                        run_context(&store)?,
                        operator,
                        &run,
                        &subject,
                        &request_id,
                    )
                })?)
            }
            EvaluationAction::Record {
                store,
                run,
                request_id,
                draft,
                reviewer_session,
                reviewer_evidence,
                reviewer_ref,
                plugin_root,
            } => {
                let bytes = match draft {
                    Some(path) => read_bounded(pathfs::open(path)?)?,
                    None => read_input()?,
                };
                haydn_core::strict_json::validate(&bytes)?;
                let submission = serde_json::from_slice(&bytes)?;
                let evidence =
                    reviewer_session
                        .zip(reviewer_evidence)
                        .map(|(session, evidence)| coordinator::ReviewerAttestation {
                            session,
                            evidence,
                            reference: reviewer_ref,
                        });
                let store = run_store(store)?;
                emit(&authorized(&store, clock()?, Some(&run), |operator| {
                    coordinator::record_review(
                        run_context(&store)?,
                        operator,
                        &run,
                        &request_id,
                        submission,
                        evidence,
                        &|role| role_digest(plugin_root.as_deref(), role),
                    )
                })?)
            }
            EvaluationAction::QualifyPrepare { fixture } => {
                emit(&coordinator::seeded_assignment(fixture.as_deref())?)
            }
            EvaluationAction::QualifyRecord {
                store,
                run,
                request_id,
                role,
                model,
                fixture,
                plugin_root,
                draft,
            } => {
                let bytes = match draft {
                    Some(path) => read_bounded(pathfs::open(path)?)?,
                    None => read_input()?,
                };
                haydn_core::strict_json::validate(&bytes)?;
                let review: Box<serde_json::value::RawValue> = serde_json::from_slice(&bytes)?;
                let digest = role_digest(plugin_root.as_deref(), &role)
                    .ok_or("the plugin's role files are not found; pass --plugin-root")?;
                let store = run_store(store)?;
                let recorded = coordinator::qualify_reviewer(
                    run_context(&store)?,
                    &run,
                    &request_id,
                    &role,
                    &model,
                    &digest,
                    &fixture,
                    &review,
                )?;
                emit(&recorded)?;
                // A reviewer that missed the seeded defect is a refusal.
                if serde_json::to_value(&recorded)?["found"] == serde_json::Value::Bool(false) {
                    std::process::exit(1);
                }
                Ok(())
            }
        },
        Command::Interrogate { action } => emit(&interrogate(action)?),
        Command::Deliver {
            store,
            run,
            subject,
            request_id,
        } => {
            let store = run_store(store)?;
            emit(&authorized(&store, clock()?, Some(&run), |operator| {
                coordinator::deliver(run_context(&store)?, operator, &run, &subject, &request_id)
            })?)
        }
        Command::Gates { action } => gates::run(action),
        Command::Integrate {
            store,
            run,
            assignment,
            commit,
            request_id,
            agent,
        } => {
            let store = run_store(store)?;
            emit_transition(&coordinator::integrate(
                run_context(&store)?,
                &git::GitRefs,
                &run,
                &assignment,
                &commit,
                &request_id,
                agent.as_deref(),
            )?)
        }
        Command::Handoff {
            store,
            repo,
            run,
            subject,
            audit,
        } => {
            let store = run_store(store)?;
            let handoff = coordinator::handoff(run_context(&store)?, &repo, &run, &subject)?;
            let Some(audit) = audit else {
                return emit(&handoff);
            };
            let bytes = pathfs::read(&audit)
                .map_err(|error| format!("cannot read the audit {}: {error}", audit.display()))?;
            haydn_core::strict_json::validate(&bytes)?;
            let audit: haydn_core::audit::SelfAudit = serde_json::from_slice(&bytes)?;
            emit(&serde_json::json!({
                "schema_version": 1,
                "audit": coordinator::self_audit(run_context(&store)?, &run, audit)?,
                "handoff": handoff,
            }))
        }
        Command::Budget { store, run } => {
            let store = run_store(store)?;
            emit(&coordinator::budget_report(run_context(&store)?, &run)?)
        }
        Command::Experiments { store, run } => {
            let store = run_store(store)?;
            let mut shown =
                serde_json::to_value(coordinator::experiment_report(run_context(&store)?, &run)?)?;
            annotate_bundles(&mut shown, &FsArtifactStore::beside(store.path())?);
            emit(&shown)
        }
        Command::ProposeRestriction {
            store,
            run,
            revision,
            request_id,
        } => {
            let store = run_store(store)?;
            let input = read_input()?;
            haydn_core::strict_json::validate(&input)?;
            emit(&coordinator::propose_restriction(
                run_context(&store)?,
                trials()?.as_ref(),
                run,
                revision,
                request_id,
                serde_json::from_slice(&input)?,
            )?)
        }
        Command::Restrictions { store, run } => {
            let store = run_store(store)?;
            emit(&coordinator::restriction_report(
                run_context(&store)?,
                &run,
            )?)
        }
        Command::Findings { store, run } => {
            let store = run_store(store)?;
            emit(&coordinator::finding_report(run_context(&store)?, &run)?)
        }
        Command::ScopeReview {
            store,
            run,
            subject,
        } => {
            let records = run_store(store.clone())?;
            emit(&coordinator::scope_review(
                run_context(&records)?,
                &grouping::ByDirectory,
                store.as_deref(),
                &run,
                subject.as_deref(),
            )?)
        }
        Command::Coordinator { store, runner } => {
            let store = run_store(store)?;
            let execution = runner.resolve(&store)?;
            emit(&respond(
                run_context(&store)?,
                &read_input()?,
                execution.as_ref().map(LocalExecution::executor),
            )?)
        }
        Command::Runs {
            action:
                RunsAction::Search {
                    store,
                    repository,
                    all_repos,
                    query,
                },
        } => {
            let repository = match (repository, all_repos) {
                (_, true) => None,
                (Some(path), false) => Some(pathfs::canonicalize(path)?),
                (None, false) => git::Repository::open(Path::new("."))
                    .ok()
                    .map(|here| here.root().to_path_buf()),
            };
            emit(&coordinator::search_runs(
                &run_store(store)?,
                &query,
                repository.as_deref(),
            )?)
        }
        Command::Runs {
            action:
                RunsAction::List {
                    store,
                    repository,
                    status,
                    subject,
                },
        } => emit(&coordinator::list_runs(
            &run_store(store)?,
            &coordinator::RunFilter {
                repository: repository.map(pathfs::canonicalize).transpose()?,
                status,
                subject,
            },
        )?),
        Command::Runs {
            action:
                RunsAction::Prune {
                    store,
                    days,
                    dry_run,
                },
        } => {
            let store = run_store(store)?;
            let context = run_context(&store)?;
            emit(&authorized(&store, clock()?, None, |operator| {
                coordinator::prune_runs(context, operator, &std::env::current_dir()?, days, dry_run)
            })?)
        }
        Command::Request {
            action: RequestAction::Show { store, request_id },
        } => emit(&coordinator::show_request(&run_store(store)?, &request_id)?),
        Command::History { store, run } => emit(&coordinator::history(&run_store(store)?, &run)?),
        Command::Cases { store, run, case } => {
            let store = run_store(store)?;
            emit(&coordinator::case_history(
                run_context(&store)?,
                &run,
                case.as_deref(),
            )?)
        }
        Command::Attribute {
            store,
            run,
            case,
            verifier,
            candidate,
        } => {
            let store = run_store(store)?;
            emit(&coordinator::attribute(
                run_context(&store)?,
                &run,
                &case,
                verifier.as_deref(),
                candidate.as_deref(),
            )?)
        }
        Command::KeepInput {
            store,
            run,
            revision,
            attempt,
            case,
            input,
            kind,
            generator,
            minimized_from,
            reduce,
            reduced_to,
        } => {
            let store_path = store.clone();
            let store = run_store(store)?;
            let artifacts = FsArtifactStore::beside(store.path())?;
            let mut bytes = Vec::new();
            let limit = haydn_core::artifacts::LIMIT as u64;
            pathfs::open(&input)?
                .take(limit + 1)
                .read_to_end(&mut bytes)?;
            let kept = coordinator::keep_input(
                coordinator::Keeping {
                    context: run_context(&store)?,
                    artifacts: &artifacts,
                },
                &coordinator::KeepInput {
                    run_id: &run,
                    expected_revision: &revision,
                    attempt_id: &attempt,
                    case: &case,
                    kind,
                    generator: &generator,
                    minimized_from: minimized_from.as_deref(),
                    bytes: &bytes,
                },
            )?;
            let (Some(target), true) = (reduced_to, reduce) else {
                return emit(&kept);
            };
            if kind != coordinator::InputKind::Concrete {
                return Err("only a concrete input can be reduced".into());
            }
            let reduction = reduce_input(&store, store_path.as_deref(), &run, &kept, &bytes)?;
            pathfs::write(&target, &reduction.best)?;
            emit(&serde_json::json!({
                "schema_version": 1,
                "original": kept,
                "reduction": reduction.report,
            }))
        }
        Command::Doctor { repo, store, host } => doctor(&repo, store, &host),
        Command::TrustHooks {
            host,
            server,
            server_arguments,
            directory,
        } => trust_hooks(host, server, server_arguments, &directory),
        Command::Hook {
            event: enforce::Target::GitPrePush,
            git_arguments,
            store,
            ..
        } => {
            let input = enforce::read_stdin();
            match git_pre_push(store, &git_arguments, &input)? {
                0 => Ok(()),
                code => std::process::exit(code),
            }
        }
        Command::Hook {
            event: enforce::Target::Host(event),
            store,
            ask,
            skills,
            answers,
            reads,
            ..
        } => {
            // A hook that fails must not stop the host: allow, and say why.
            // A send the edge looks at is held instead: no receipt, no send.
            let raw = read_input()?;
            hook(event, store.clone(), ask, skills, answers, reads, &raw).or_else(|error| {
                // hook-rule: egress
                // A hook binary older than the store allows the event; the
                // commands that can read the store say so (ADR 0105).
                if let Ok(records) = run_store(store.clone())
                    && let Ok(clock) = clock()
                {
                    enforce::mark_skew(records.path(), clock.now_ms());
                }
                let held = haydn_core::hooks::send_held(
                    event,
                    &raw,
                    &haydn_adapters_system::egress::model_clis(),
                )
                .map(|_| {
                    format!(
                        "haydn egress: Haydn could not check this send ({error}), so it is held. Fix what the error names and send again."
                    )
                });
                eprintln!("haydn hook: {error}; {}", if held.is_some() { "holding" } else { "allowing" });
                // An older release cannot enforce a newer store: tell the agent
                // where the host shows it, once per prompt.
                let newer = error
                    .downcast_ref::<haydn_core::store::StoreNewer>()
                    .filter(|_| event.announces_enforcement());
                let verdict = match (held, newer) {
                    (Some(reason), _) => coordinator::HookVerdict::Block(reason),
                    (None, Some(newer)) => coordinator::HookVerdict::Advise(
                        newer.notice(env!("CARGO_PKG_VERSION")),
                    ),
                    (None, None) => coordinator::HookVerdict::Allow,
                };
                match haydn_core::hooks::reply(event, verdict) {
                    Some(output) => emit(&output),
                    None => Ok(()),
                }
            })
        }
        Command::Status { store, run } => {
            let records = run_store(store.clone())?;
            let context = run_context(&records)?;
            let here = std::env::current_dir()?;
            if let Some(retired) = coordinator::retire_ended_runs(context, &here)? {
                eprintln!("haydn: {retired}");
            }
            let run = coordinator::latest_run(context, &here, run)?;
            let enforcement =
                coordinator::enforcement(context, &run, enforce::skew_ms(records.path()))?;
            let git = enforce::git_hook(&here, haydn_adapters_git::pre_push::Depth::Full);
            emit(
                &coordinator::status(
                    context,
                    &LocalRunnerOptions::default(),
                    store.as_deref(),
                    &run,
                )?
                .with_enforcement(enforcement, git),
            )
        }
        Command::Continue {
            store,
            run,
            max_transitions,
            request_id,
            runner,
        } => {
            let records = run_store(store.clone())?;
            let here = std::env::current_dir()?;
            let run = coordinator::current_run(run_context(&records)?, &here, run)?;
            let request_id = request_id.unwrap_or_else(|| system::RandomIds.new_id());
            if let Some(adopted) = home::adopt_legacy(&here) {
                eprintln!("haydn: {adopted}");
            }
            if let Some(asked) = home::request_policy(&records, clock()?, Some(&run), &here) {
                eprintln!("haydn: {asked}");
            }
            let advanced = advance(
                &records,
                store.as_deref(),
                &run,
                &request_id,
                max_transitions,
                runner,
            )?;
            if let Some(reason) = &advanced.no_runner {
                eprintln!("haydn: no runner for this attempt: {reason}");
            }
            // Where the run stands, from the store alone: the working tree
            // says which receipts need not be repeated.
            let tree = git::snapshot_working_tree(&here).ok();
            let resume =
                coordinator::resume_point(run_context(&records)?, &here, &run, tree.as_deref())?;
            // The thread's status is the one `recall` lists, from one function.
            let thread = coordinator::thread_status(run_context(&records)?, &run).ok();
            emit(&coordinator::ContinueOutput {
                report: advanced.report,
                resume,
                thread,
            })
        }
        Command::Recall {
            store,
            repo,
            topic,
            since,
            project,
        } => {
            let records = run_store(store.clone())?;
            let context = run_context(&records)?;
            let here = repo.canonicalize()?;
            let recalled = coordinator::recall(
                context,
                &LocalRunnerOptions::default(),
                store.as_deref(),
                &here,
                &coordinator::RecallOptions {
                    topic,
                    since,
                    project,
                    // The global `--full`: the whole document, each thread's evidence too.
                    full: concise::full(),
                },
                coordinator::RecallInputs {
                    notes: &project_notes,
                },
            )?;
            // The agent looked at the whole record: say so, for the detector
            // that watches for "there is no record". Never a failure of recall.
            let root = git::GitRepositories
                .open(&here)
                .ok()
                .map(|view| view.root().to_string_lossy().into_owned());
            let bound = coordinator::current_run(context, &here, None).ok();
            if let Err(error) =
                coordinator::record_recall(context, bound.as_deref(), root.as_deref())
            {
                eprintln!("haydn recall: could not record it: {error}");
            }
            emit(&recalled)
        }
        Command::Start {
            store,
            repo,
            scope,
            instruction_file,
            kind,
            description,
        } => {
            let records = run_store(store)?;
            let repository = repo.canonicalize()?;
            // A kind selects, without the agent, the playbooks that extend
            // its bundled playbook (ADR 0084).
            let kind = kind.map(Into::into);
            let (selected, diagnostics) = match kind {
                Some(kind) => match playbook::read(&repository, "HEAD") {
                    Ok(sources) => (playbook::selected(&sources, kind), sources.diagnostics),
                    Err(error) => (Vec::new(), vec![format!("playbooks: {error}")]),
                },
                None => (Vec::new(), Vec::new()),
            };
            let started = coordinator::start_run(
                run_context(&records)?,
                &repository,
                scope,
                instruction_file,
                kind,
                description,
                selected.clone(),
            )?;
            let mut output = serde_json::to_value(&started)?;
            if let Some(fields) = output.as_object_mut()
                && output_started(fields)
            {
                fields.insert("playbooks".to_owned(), serde_json::to_value(&selected)?);
                if !diagnostics.is_empty() {
                    fields.insert(
                        "playbook_diagnostics".to_owned(),
                        serde_json::to_value(&diagnostics)?,
                    );
                }
            }
            emit(&output)
        }
        Command::Savepoint {
            store,
            run,
            keep,
            quote_last_user_turn,
        } => {
            let records = run_store(store.clone())?;
            let here = std::env::current_dir()?;
            let repository = git::GitRepositories.open(&here)?;
            let tree = git::snapshot_working_tree(&here)?;
            let head_tree = repository.tree("HEAD")?;
            let commit = repository
                .head()?
                .ok_or("the checkout has no commit: make the `wip:` commit first")?;
            let mut kept = Vec::new();
            for file in &keep {
                let bytes = read_bounded_file(file)?;
                kept.push((file.to_string_lossy().into_owned(), bytes));
            }
            let artifacts = FsArtifactStore::beside(records.path())?;
            emit(&coordinator::savepoint(
                run_context(&records)?,
                &artifacts,
                &OciRunnerOptions,
                store.as_deref(),
                &here,
                &coordinator::SavepointRequest {
                    run,
                    keep: &kept,
                    tree: &tree,
                    head_tree: &head_tree,
                    commit: &commit,
                    quote_last_user_turn,
                },
            )?)
        }
        Command::Check(check) => {
            let here = std::env::current_dir()?;
            if let Some(adopted) = home::adopt_legacy(&here) {
                eprintln!("haydn: {adopted}");
            }
            if let Some(asked) = home::request_policy(
                &run_store(check.store.clone())?,
                clock()?,
                check.run.as_deref(),
                &here,
            ) {
                eprintln!("haydn: {asked}");
            }
            let store = check.store.clone();
            let checked = run_check(check)?;
            emit_with(&checked, check_excerpt(store, &checked.run_id))?;
            // An instrument that missed the seeded fault is a refusal.
            if checked
                .qualification
                .as_ref()
                .is_some_and(|qualification| qualification.status == "refused")
            {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Mutants(arguments) => emit(&run_mutants(arguments)?),
        Command::Quarantine {
            store,
            run,
            verifier,
            case,
            reason,
        } => {
            let records = run_store(store)?;
            let context = run_context(&records)?;
            let run = coordinator::current_run(context, &std::env::current_dir()?, run)?;
            let hint = run.clone();
            emit(&authorized(&records, clock()?, Some(&hint), |operator| {
                coordinator::quarantine_case(
                    context,
                    operator,
                    run,
                    system::RandomIds.new_id(),
                    verifier,
                    case,
                    reason,
                )
            })?)
        }
        Command::Text { action } => {
            let here = std::env::current_dir()?;
            match action {
                TextAction::Check {
                    file,
                    repo,
                    policy_ref,
                } => {
                    let text = if file.as_os_str() == "-" {
                        read_input()?
                    } else {
                        read_bounded(pathfs::open(&file)?)?
                    };
                    let view = git::Repository::open(&repo)?;
                    let tree = view.tree(&policy_ref)?;
                    let policy = repository::policy_on_tree(&view, &tree, &[], &[])?;
                    let report = haydn_core::outbound::check(
                        &String::from_utf8(text)?,
                        &policy.outbound.unwrap_or_default(),
                    );
                    let clean = report.clean;
                    emit(&report)?;
                    if !clean {
                        std::process::exit(1);
                    }
                    Ok(())
                }
                TextAction::Propose { globs, store } => {
                    let records = run_store(store)?;
                    let context = run_context(&records)?;
                    let proposed = authorized(&records, clock()?, None, |operator| {
                        coordinator::propose(context, operator, &here, globs)
                    })?;
                    if proposed.confirmed {
                        // The user confirmed in the chat: the policy of the project's home
                        // declares the globs, never the repository (ADR 0071).
                        let home = git::Repository::open(&here)?.home()?;
                        let policy = home
                            .read(haydn_core::home::POLICY_FILE)?
                            .unwrap_or_default();
                        home.write(
                            haydn_core::home::POLICY_FILE,
                            haydn_core::agent_text::declare_in(&policy, &proposed.globs).as_bytes(),
                        )?;
                        home.record(
                            haydn_core::home::POLICY_FILE,
                            "feat: declare the project's agent text",
                        )?;
                    }
                    emit(&proposed)
                }
                TextAction::Inventory { store, run } => {
                    let records = run_store(store)?;
                    let context = run_context(&records)?;
                    let run = coordinator::current_run(context, &here, run)?;
                    let checkout = coordinator::working_checkout(context, &run, &here)?;
                    let subject = git::snapshot_working_tree(&checkout)?;
                    emit(&coordinator::inventory(context, &run, &subject)?)
                }
                TextAction::Classify {
                    claim,
                    class,
                    check,
                    reason,
                    store,
                    run,
                } => {
                    let records = run_store(store)?;
                    let context = run_context(&records)?;
                    let run = coordinator::current_run(context, &here, run)?;
                    let class = match class {
                        TextClass::Restates => haydn_core::agent_text::Class::Restates,
                        TextClass::Enforceable => haydn_core::agent_text::Class::Enforceable,
                        TextClass::Judgment => haydn_core::agent_text::Class::Judgment,
                    };
                    emit(&coordinator::classify(
                        context, &run, &claim, class, check, &reason,
                    )?)
                }
            }
        }
        Command::Publish { action } => match action {
            PublishAction::Admit { store, run } => {
                let records = run_store(store)?;
                let context = run_context(&records)?;
                let run = coordinator::current_run(context, &std::env::current_dir()?, run)?;
                emit(&authorized(&records, clock()?, Some(&run), |operator| {
                    coordinator::admit_publication(context, operator, &run)
                })?)
            }
            PublishAction::Revoke { store, run } => {
                let records = run_store(store)?;
                let context = run_context(&records)?;
                let run = coordinator::current_run(context, &std::env::current_dir()?, run)?;
                emit(&coordinator::revoke_publication(context, &run)?)
            }
        },
        Command::Assignment { action } => {
            let here = std::env::current_dir()?;
            match action {
                AssignmentAction::Add {
                    store,
                    run,
                    into,
                    branch,
                    writes,
                    reads,
                    after,
                    arm,
                } => {
                    let records = run_store(store)?;
                    let context = run_context(&records)?;
                    let run = coordinator::current_run(context, &here, run)?;
                    let arm = arm
                        .map(|arm| {
                            arm.split_once(':')
                                .map(|(experiment_id, arm)| coordinator::ArmRef {
                                    experiment_id: experiment_id.to_owned(),
                                    arm: arm.to_owned(),
                                })
                                .ok_or("--arm is EXPERIMENT_ID:ARM")
                        })
                        .transpose()?;
                    emit(&coordinator::assign(
                        context, &run, into, branch, writes, reads, after, arm,
                    )?)
                }
                AssignmentAction::Retire {
                    store,
                    run,
                    assignment,
                    reason,
                } => {
                    let records = run_store(store)?;
                    let context = run_context(&records)?;
                    let run = coordinator::current_run(context, &here, run)?;
                    emit(&coordinator::retire_assignment(
                        context, &run, assignment, reason,
                    )?)?;
                    bundle_rejected(&records, &run, &here);
                    Ok(())
                }
            }
        }
        Command::Arena { action } => {
            let here = std::env::current_dir()?;
            match action {
                ArenaAction::Open {
                    store,
                    run,
                    decision,
                    task,
                    arms,
                    author_family,
                    judgment,
                    third_arm_reason,
                    user_request,
                    judo,
                } => {
                    let records = run_store(store)?;
                    let context = run_context(&records)?;
                    let run = coordinator::current_run(context, &here, run)?;
                    let judo = judo
                        .map(|text| {
                            text.split_once(':')
                                .map(|(current, alt)| coordinator::JudoSpec {
                                    current: current.to_owned(),
                                    alt: alt.to_owned(),
                                })
                                .ok_or("--judo is CURRENT:ALT, the ids of the two arms")
                        })
                        .transpose()?;
                    let pair = |what: &str, text: String| -> Result<(String, String)> {
                        text.split_once('=')
                            .map(|(id, rest)| (id.to_owned(), rest.to_owned()))
                            .ok_or_else(|| format!("{what} is ID=TEXT").into())
                    };
                    let mut declared = Vec::new();
                    for arm in arms {
                        let (id, description) = pair("--arm", arm)?;
                        declared.push(coordinator::ArenaArmSpec { id, description });
                    }
                    let mut criteria = Vec::new();
                    for item in judgment {
                        let (id, statement) = pair("--judgment", item)?;
                        criteria.push(coordinator::JudgmentCriterion { id, statement });
                    }
                    emit(&coordinator::open_arena(
                        context,
                        &run,
                        coordinator::ArenaSpec {
                            decision,
                            task,
                            arms: declared,
                            author_family,
                            judgment: criteria,
                            third_arm_reason,
                            user_request,
                            judo,
                        },
                    )?)
                }
                ArenaAction::Criterion {
                    store,
                    run,
                    experiment,
                    id,
                    statement,
                } => {
                    let records = run_store(store)?;
                    let context = run_context(&records)?;
                    let run = coordinator::current_run(context, &here, run)?;
                    emit(&coordinator::add_arena_criterion(
                        context, &run, experiment, id, statement,
                    )?)
                }
                ArenaAction::Report {
                    store,
                    run,
                    experiment,
                    arm,
                    commit,
                } => {
                    let records = run_store(store)?;
                    let context = run_context(&records)?;
                    let run = coordinator::current_run(context, &here, run)?;
                    emit(&coordinator::report_arena_arm(
                        context, &run, experiment, arm, commit,
                    )?)
                }
                ArenaAction::Packet {
                    store,
                    run,
                    experiment,
                } => {
                    let records = run_store(store)?;
                    let context = run_context(&records)?;
                    let run = coordinator::latest_run(context, &here, run)?;
                    emit(&coordinator::arena_packet(context, &run, &experiment)?)
                }
                ArenaAction::Judge {
                    store,
                    run,
                    experiment,
                } => {
                    let records = run_store(store)?;
                    let context = run_context(&records)?;
                    let run = coordinator::current_run(context, &here, run)?;
                    let input = read_input()?;
                    haydn_core::strict_json::validate(&input)?;
                    emit(&coordinator::judge_arena(
                        context,
                        &run,
                        experiment,
                        serde_json::from_slice(&input)?,
                    )?)
                }
                ArenaAction::Decide {
                    store,
                    run,
                    experiment,
                    arm,
                    because,
                } => {
                    let records = run_store(store)?;
                    let context = run_context(&records)?;
                    let run = coordinator::current_run(context, &here, run)?;
                    let decided =
                        coordinator::decide_arena(context, &run, experiment.clone(), arm, because)?;
                    let mut printed = serde_json::to_value(&decided)?;
                    // A judo arena's outcome is a corpus entry (ADR 0082).
                    if printed["verdict"] == "decided"
                        && let Some(entry) =
                            taste::record_judo_outcome(context, &run, &experiment, &here)?
                    {
                        printed["taste_entry"] = serde_json::Value::String(entry);
                    }
                    emit(&printed)?;
                    bundle_rejected(&records, &run, &here);
                    Ok(())
                }
            }
        }
        Command::Graph { action } => {
            let here = std::env::current_dir()?;
            if matches!(action, GraphAction::Rules) {
                return emit(&haydn_core::graph::RULES);
            }
            let (store, run) = match &action {
                GraphAction::Add { store, run, .. }
                | GraphAction::Show { store, run }
                | GraphAction::Next { store, run }
                | GraphAction::Plan { store, run }
                | GraphAction::Packet { store, run, .. }
                | GraphAction::Decide { store, run, .. }
                | GraphAction::Fire { store, run, .. }
                | GraphAction::Heartbeat { store, run, .. }
                | GraphAction::Reclaim { store, run, .. }
                | GraphAction::Done { store, run, .. }
                | GraphAction::Fail { store, run, .. }
                | GraphAction::Retire { store, run, .. } => (store.clone(), run.clone()),
                GraphAction::Slot { action } => match action {
                    SlotAction::Take { store, run, .. }
                    | SlotAction::Release { store, run, .. }
                    | SlotAction::Show { store, run } => (store.clone(), run.clone()),
                },
                GraphAction::Rules => return Ok(()),
            };
            let records = run_store(store)?;
            let context = run_context(&records)?;
            let run = coordinator::current_run(context, &here, run)?;
            match action {
                GraphAction::Add {
                    kind,
                    id,
                    estimate,
                    after,
                    slot,
                    reads,
                    writes,
                    family,
                    criterion,
                    mut output,
                    replaces,
                    migration,
                    parent,
                    title,
                    ..
                } => {
                    warn_glossary(&here, &[&title]);
                    let mut after = after;
                    after.extend(parent);
                    output.extend(
                        criterion
                            .into_iter()
                            .map(|id| haydn_core::graph::Output::Criterion { id }),
                    );
                    emit_transition(&coordinator::add_node(
                        context,
                        &run,
                        haydn_core::graph::Proposal {
                            id,
                            kind,
                            title,
                            after,
                            slots: slot,
                            reads,
                            writes,
                            family,
                            estimate,
                            outputs: output,
                            replaces,
                            origin: None,
                            migration,
                        },
                    )?)
                }
                GraphAction::Decide {
                    node,
                    answer,
                    by,
                    reference,
                    ..
                } => {
                    warn_glossary(&here, &[&answer]);
                    emit(&coordinator::decide_node(
                        context,
                        &run,
                        node,
                        haydn_core::graph::Answer {
                            text: answer,
                            by,
                            reference,
                        },
                    )?)
                }
                GraphAction::Show { .. } => {
                    let mut shown = serde_json::to_value(coordinator::show_graph(context, &run)?)?;
                    annotate_bundles(&mut shown, &FsArtifactStore::beside(records.path())?);
                    emit(&shown)
                }
                GraphAction::Next { .. } => emit(&coordinator::next(context, &run)?),
                GraphAction::Plan { .. } => emit(&coordinator::plan(context, &run)?),
                GraphAction::Packet { node, .. } => {
                    emit(&coordinator::packet(context, &run, &node)?)
                }
                GraphAction::Fire {
                    node,
                    agent,
                    family,
                    ttl,
                    worktree,
                    ..
                } => emit_transition(&coordinator::fire_node(
                    context,
                    &run,
                    node,
                    agent,
                    family,
                    coordinator::Lending { ttl, worktree },
                )?),
                GraphAction::Heartbeat { node, agent, .. } => {
                    emit(&coordinator::heartbeat(context, &run, &node, &agent)?)
                }
                GraphAction::Reclaim {
                    dry_run, all, node, ..
                } => {
                    if node.is_none() && !all {
                        return Err("name a node, or sweep the run with --all".into());
                    }
                    if dry_run {
                        emit(&coordinator::reclaim_plan(context, &run, node.as_deref())?)
                    } else {
                        emit_transition(&coordinator::reclaim_orphans(context, &run, node)?)
                    }
                }
                GraphAction::Slot { action } => match action {
                    SlotAction::Take {
                        target, agent, ttl, ..
                    } => {
                        emit_transition(&coordinator::take_slot(context, &run, target, agent, ttl)?)
                    }
                    SlotAction::Release { target, agent, .. } => {
                        emit_transition(&coordinator::release_slot(context, &run, target, agent)?)
                    }
                    SlotAction::Show { .. } => emit(&coordinator::show_slots(context, &run)?),
                },
                GraphAction::Done {
                    node,
                    commit,
                    agent,
                    ..
                } => emit_transition(&coordinator::finish_node(
                    context,
                    &git::GitRefs,
                    &run,
                    node,
                    commit,
                    agent,
                )?),
                GraphAction::Fail {
                    node,
                    reason,
                    agent,
                    branch,
                    ..
                } => {
                    let response =
                        coordinator::fail_node(context, &run, node.clone(), reason, agent)?;
                    emit_transition(&response)?;
                    bundle_node(&records, &run, &here, &node, branch.as_deref());
                    Ok(())
                }
                GraphAction::Retire {
                    node,
                    reason,
                    agent,
                    branch,
                    ..
                } => {
                    let response =
                        coordinator::retire_node(context, &run, node.clone(), reason, agent)?;
                    emit_transition(&response)?;
                    bundle_node(&records, &run, &here, &node, branch.as_deref());
                    Ok(())
                }
                GraphAction::Rules => Ok(()),
            }
        }
        Command::Quality { action } => taste::quality(action),
        Command::Taste { action } => taste::taste(action),
        Command::Evidence {
            store,
            run,
            attempt,
            to,
        } => {
            let records = run_store(store)?;
            let context = run_context(&records)?;
            let run = coordinator::latest_run(context, &std::env::current_dir()?, run)?;
            let (attempt, subject, printed) =
                coordinator::printed_evidence(context, &run, attempt.as_deref())?;
            pathfs::create_dir(&to)?;
            let mut files = Vec::new();
            for item in printed {
                let entry = match item.bytes {
                    Ok(bytes) => {
                        let path = to.join(&item.name);
                        pathfs::write(&path, &bytes)?;
                        serde_json::json!({"name": item.name, "path": path, "bytes": bytes.len()})
                    }
                    Err(problem) => serde_json::json!({"name": item.name, "problem": problem}),
                };
                files.push(entry);
            }
            emit(&serde_json::json!({
                "schema_version": 1,
                "attempt_id": attempt,
                "subject": subject,
                "files": files,
            }))
        }
        Command::Report {
            store,
            run,
            trail,
            format,
        } => {
            let records = run_store(store)?;
            let context = run_context(&records)?;
            let here = std::env::current_dir()?;
            let run = coordinator::latest_run(context, &here, run)?;
            if trail {
                print!(
                    "{}",
                    coordinator::render_trail(&coordinator::trail(context, &run)?, format.into())
                );
                return Ok(());
            }
            let mut said = String::new();
            if let Some(enforcement) =
                coordinator::enforcement(context, &run, enforce::skew_ms(records.path()))?
            {
                said = format!("{}\n\n", enforcement.line());
            }
            if let Some(advice) =
                enforce::git_hook(&here, haydn_adapters_git::pre_push::Depth::Full)
                    .and_then(|hook| hook.advice())
            {
                said.push_str(&format!("git pre-push hook: {advice}\n\n"));
            }
            concise::text(&format!("{said}{}", coordinator::report(context, &run)?))?;

            // The report is now one a stop can point to: file the tree it
            // was produced for. A failure to file it never fails the report.
            let checkout = coordinator::working_checkout(context, &run, &here)?;
            let tree = git::snapshot_working_tree(&checkout).ok();
            let repo = checkout.to_string_lossy().into_owned();
            if let Err(error) =
                coordinator::record_report(context, &run, Some(&repo), tree.as_deref())
            {
                eprintln!("haydn report: could not record it: {error}");
            }
            Ok(())
        }
        Command::Log {
            text,
            kind,
            because,
            instead,
            tag,
            criterion,
            hypothesis,
            quote_last_user_turn,
            source,
            agent,
            store,
            run,
        } => {
            let records = run_store(store)?;
            let here = std::env::current_dir()?;
            warn_glossary(
                &here,
                &[
                    text.as_deref().unwrap_or_default(),
                    because.as_deref().unwrap_or_default(),
                    instead.as_deref().unwrap_or_default(),
                ],
            );
            emit(&coordinator::record_log(
                run_context(&records)?,
                &here,
                run,
                coordinator::LogEntry {
                    kind: kind.into(),
                    text,
                    because,
                    instead,
                    tag,
                    criterion,
                    hypothesis,
                    quote_last_user_turn,
                    source,
                    agent,
                },
                &|directory| git::snapshot_working_tree(directory).ok(),
            )?)
        }
        Command::Rules {
            action: RulesAction::List { store, run },
        } => {
            let records = run_store(store)?;
            let context = run_context(&records)?;
            let run = coordinator::latest_run(context, &std::env::current_dir()?, run)?;
            emit(&coordinator::rules_view(context, &run)?)
        }
        Command::Rules {
            action:
                RulesAction::Add {
                    store,
                    run,
                    level,
                    check,
                    text,
                },
        } => {
            let records = run_store(store)?;
            let context = run_context(&records)?;
            let run = coordinator::current_run(context, &std::env::current_dir()?, run)?;
            let response = coordinator::propose_rule(context, &run, text, level.into(), check)?;
            let view = coordinator::rules_view(context, &run)?;
            emit(&serde_json::json!({
                "schema_version": 1,
                "response": response,
                "adopt": view.adopt,
            }))
        }
        Command::Change {
            action:
                ChangeAction::Stack {
                    repo,
                    store,
                    change,
                },
        } => {
            let repository = repo.canonicalize()?;
            let records = run_store(store)?;
            let verified = coordinator::verified_trees(run_context(&records)?)?;
            let view = git::GitRepositories.open(&repository)?;
            let mut entries = Vec::new();
            let mut below: Option<String> = None;
            let mut ready = true;
            let mut mergeable = Vec::new();
            for name in change {
                let review =
                    provider_approvals(Some(name.clone()), &repository).review(&repository);
                let mut blockers = Vec::new();
                let mut head = None;
                match &review {
                    Err(error) => blockers.push(format!("provider: {}", error.detail)),
                    Ok(review) => {
                        head = Some(review.head.clone());
                        match view.tree(&review.head) {
                            Ok(tree) if verified.contains(&tree) => {}
                            Ok(_) => blockers.push("no run verified this head's tree".to_owned()),
                            Err(_) => blockers.push(
                                "the head is not in the local repository; fetch it".to_owned(),
                            ),
                        }
                        for check in coordinator::attribute_checks(review) {
                            let state = serde_json::to_value(check.attribution)?;
                            blockers.push(format!(
                                "check {} ({})",
                                check.name,
                                state.as_str().unwrap_or_default()
                            ));
                        }
                        if !review.threads.is_empty() {
                            blockers.push(format!("{} unresolved threads", review.threads.len()));
                        }
                        if let (Some(below), Some(base)) = (&below, &review.base)
                            && below != base
                        {
                            blockers
                                .push("not built on the pull request below; rebase it".to_owned());
                        }
                        if review.draft {
                            blockers.push("draft; the user marks it ready".to_owned());
                        }
                    }
                }
                below = head;
                ready = ready && blockers.is_empty();
                if ready {
                    mergeable.push(name.clone());
                }
                entries.push(serde_json::json!({"change": name, "blockers": blockers}));
            }
            emit(&serde_json::json!({
                "schema_version": 1,
                "stack": entries,
                // The run from the bottom that can merge in order; merging stays the user's.
                "mergeable_in_order": mergeable,
            }))
        }
        Command::Change {
            action:
                ChangeAction::Next {
                    repo,
                    store,
                    run,
                    change,
                },
        } => {
            let repository = repo.canonicalize()?;
            let records = run_store(store)?;
            let provider = provider_approvals(Some(change), &repository);
            emit(&coordinator::babysit_next(
                run_context(&records)?,
                provider.as_ref(),
                &repository,
                &std::env::current_dir()?,
                run,
            )?)
        }
        Command::Change {
            action:
                ChangeAction::Rerun {
                    repo,
                    store,
                    run,
                    change,
                    check,
                },
        } => {
            let repository = repo.canonicalize()?;
            let records = run_store(store)?;
            let context = run_context(&records)?;
            let run = coordinator::current_run(context, &std::env::current_dir()?, run)?;
            let provider = provider_approvals(Some(change), &repository);
            emit(&coordinator::babysit_rerun(
                context,
                provider.as_ref(),
                &repository,
                &run,
                &check,
            )?)
        }
        Command::Change {
            action:
                ChangeAction::Claim {
                    repo,
                    store,
                    run,
                    change,
                    thread,
                    attempt,
                    name,
                    source,
                    probe_file,
                    command,
                },
        } => emit(&claim(
            repo, store, run, change, thread, attempt, name, source, probe_file, command,
        )?),
        Command::Change { action } => {
            let (repo, change, wait) = match action {
                ChangeAction::Status { repo, change } => (repo, change, None),
                ChangeAction::Watch {
                    repo,
                    change,
                    minutes,
                } => (
                    repo,
                    change,
                    Some(std::time::Duration::from_secs(minutes * 60)),
                ),
                ChangeAction::Stack { .. }
                | ChangeAction::Next { .. }
                | ChangeAction::Rerun { .. }
                | ChangeAction::Claim { .. } => unreachable!("handled above"),
            };
            let repository = repo.canonicalize()?;
            let provider = provider_approvals(Some(change), &repository);
            let started = std::time::Instant::now();
            let mut observations = 0u32;
            let report = loop {
                observations += 1;
                let review = match provider.review(&repository) {
                    Ok(review) => review,
                    Err(error) => {
                        break ChangeReport {
                            schema_version: 1,
                            review: None,
                            failing: Vec::new(),
                            observations,
                            unavailable: Some(
                                serde_json::json!({"reason": error.reason, "detail": error.detail}),
                            ),
                        };
                    }
                };
                let failing = coordinator::attribute_checks(&review);
                let pending = failing
                    .iter()
                    .any(|check| check.attribution == coordinator::CheckOrigin::Pending);
                let more = wait.is_some_and(|limit| started.elapsed() < limit);
                if !pending || !more {
                    break ChangeReport {
                        schema_version: 1,
                        review: Some(review),
                        failing,
                        observations,
                        unavailable: None,
                    };
                }
                std::thread::sleep(std::time::Duration::from_secs(30));
            };
            emit(&report)
        }
        Command::Run {
            action:
                RunAction::Archive {
                    store,
                    run,
                    docker_bin,
                    docker_socket,
                },
        } => {
            let store = run_store(store)?;
            let artifacts = FsArtifactStore::beside(store.path())?;
            let stager = TempDirStager::beside(store.path())?;
            let runtime = match (docker_bin, docker_socket) {
                (Some(bin), Some(socket)) => Some(OciRuntime::local(&bin, &socket)?),
                _ => None,
            };
            emit(&authorized(&store, clock()?, Some(&run), |operator| {
                coordinator::archive_run(
                    coordinator::Archival {
                        store: &store,
                        artifacts: &artifacts,
                        clock: clock()?,
                        runtime: runtime.as_ref().map(|runtime| runtime as _),
                        stager: &stager,
                    },
                    operator,
                    &run,
                )
            })?)
        }
        Command::Preview {
            store,
            run,
            request_id,
            subject,
            staged,
            working_tree,
            include,
            patch,
            base,
        } => {
            let selection = match (subject, patch, base) {
                (Some(reference), _, _) => Selection::Commit(reference),
                (None, Some(path), Some(base)) => Selection::Patch {
                    base,
                    bytes: read_patch(pathfs::open(path)?)?,
                },
                _ if staged => Selection::Staged,
                _ if working_tree => Selection::WorkingTree(include),
                _ => return Err("name one candidate".into()),
            };
            let store = run_store(store)?;
            let artifacts = FsArtifactStore::beside(store.path())?;
            emit(&coordinator::preview(
                run_context(&store)?,
                &artifacts,
                &run,
                &request_id,
                selection,
            )?)
        }
        Command::Artifact {
            action: ArtifactAction::Show { store, digest },
        } => {
            let store = run_store(store)?;
            let artifacts = FsArtifactStore::beside(store.path())?;
            emit(&coordinator::show_artifact(&store, &artifacts, &digest)?)
        }
        Command::Artifact {
            action: ArtifactAction::Prune { store },
        } => {
            let store = run_store(store)?;
            let artifacts = FsArtifactStore::beside(store.path())?;
            emit(&coordinator::prune_artifacts(coordinator::Pruning {
                store: &store,
                artifacts: &artifacts,
                clock: clock()?,
            })?)
        }
        Command::Performance { action } => performance(action),
        Command::Receipt { action } => receipt(action),
        Command::External { action } => external(action),
        Command::Egress { action } => {
            let (store, verify) = match &action {
                EgressAction::List { store, .. } => (store.clone(), false),
                EgressAction::Verify { store } => (store.clone(), true),
            };
            let ledger = haydn_adapters_system::egress::FileLedger::new(
                run_store(store)?.path().with_file_name("egress"),
            );
            if verify {
                let verification = haydn_core::egress::verify(&ledger)?;
                let ok = verification.ok;
                emit(&verification)?;
                if !ok {
                    std::process::exit(3);
                }
                return Ok(());
            }
            let EgressAction::List { run, since, .. } = action else {
                return Ok(());
            };
            let since = since
                .map(|text| {
                    haydn_core::egress::since(&text, clock().map_or(0, |clock| clock.now_ms()))
                })
                .transpose()?;
            emit(&haydn_core::egress::listing(
                &ledger,
                run.as_deref(),
                since,
            )?)
        }
        Command::Transfer { action } => transfer(action),
        Command::Store { action } => match action {
            StoreAction::Status { store } => emit(&sqlite::status(run_store(store)?.path())?),
            StoreAction::Upgrade { store } => emit(&sqlite::upgrade(run_store(store)?.path())?),
            StoreAction::Backup { store, to } => {
                emit(&sqlite::backup(run_store(store)?.path(), &to)?)
            }
        },
        Command::Catalog { arguments } => Err(format!(
            "`haydn catalog{}` is gone: haydn ships no presets or catalogs. \
             Build the project's environment and verifiers and declare them \
             in its Haydn policy, kept in the project's home (`haydn home`)",
            arguments
                .first()
                .map(|word| format!(" {word}"))
                .unwrap_or_default()
        )
        .into()),
        Command::Playbook { action } => match action {
            PlaybookAction::List { kind, at } => {
                let sources = playbook::read(&at.repo, &at.policy_ref)?;
                emit(&playbook::list(&sources, kind.map(Into::into)))
            }
            PlaybookAction::Show { stem, kind, at } => {
                let sources = playbook::read(&at.repo, &at.policy_ref)?;
                emit(&playbook::show(&sources, &stem, kind.map(Into::into))?)
            }
            PlaybookAction::Check { kind, at } => {
                let sources = playbook::read(&at.repo, &at.policy_ref)?;
                let report = playbook::check(&sources, kind.map(Into::into));
                let ok = report.check.ok;
                emit(&report)?;
                if !ok {
                    std::process::exit(1);
                }
                Ok(())
            }
            PlaybookAction::Use {
                file,
                store,
                run,
                at,
            } => {
                let sources = playbook::read(&at.repo, &at.policy_ref)?;
                let document = playbook::find(&sources, &file)?;
                let record =
                    haydn_core::playbook::Record::of(document, haydn_core::playbook::How::Chosen);
                let records = run_store(store)?;
                emit(&coordinator::use_playbook(
                    run_context(&records)?,
                    &std::env::current_dir()?,
                    run,
                    record,
                )?)
            }
            PlaybookAction::Propose {
                stem,
                change,
                anchor,
                text,
                file,
                when,
                at,
            } => {
                let sources = playbook::read(&at.repo, &at.policy_ref)?;
                emit(&playbook::propose(
                    &sources,
                    &stem,
                    change.into(),
                    &anchor,
                    &text,
                    file.as_deref(),
                    when.as_deref(),
                )?)
            }
        },
        Command::Extension { arguments } => Err(format!(
            "`haydn extension{}` is gone: project playbooks replaced extensions. \
             Use `haydn playbook list`, `haydn playbook show STEM` and `haydn playbook check`; \
             a project's own playbooks live in `.agents/playbooks/` and in its home (`haydn home`)",
            arguments
                .first()
                .map(|word| format!(" {word}"))
                .unwrap_or_default()
        )
        .into()),
        Command::Supervise {
            store,
            run,
            attempt,
            runner,
        } => {
            let store = SqliteRunStore::new(store);
            let execution = runner
                .resolve(&store)?
                .ok_or("supervision requires the approved runner")?;
            let token = read_input()?;
            coordinator::supervise(
                run_context(&store)?,
                &run,
                &attempt,
                std::str::from_utf8(&token)?,
                std::process::id(),
                execution.executor(),
            )
        }
        Command::Approve {
            store,
            run,
            attempt,
            standing,
            runner,
        } => {
            let store = run_store(store)?;
            let repository = coordinator::run_repository(&store, &run)?;
            let choice = config::load_default()?.runner.choose(&repository);
            let (backend, selection) = runner.configured(choice).approval(&store)?;
            emit(&authorized(&store, clock()?, Some(&run), |operator| {
                coordinator::approve(
                    &store,
                    clock()?,
                    operator,
                    coordinator::ApprovalTarget {
                        run_id: &run,
                        attempt_id: &attempt,
                        standing: standing.map(|uses| (uses, system::RandomIds.new_id())),
                    },
                    backend.port(),
                    selection.warning,
                )
            })?)
        }
        Command::Criterion {
            action:
                CriterionAction::Add {
                    store,
                    run,
                    id,
                    check,
                    case,
                    require,
                    examples,
                    examples_format,
                    expect,
                    attest,
                    comparison,
                    lever,
                    property,
                    ruling,
                    existing,
                    statement,
                },
        } => {
            let records = run_store(store)?;
            let context = run_context(&records)?;
            let here = std::env::current_dir()?;
            let run = coordinator::current_run(context, &here, run)?;
            warn_glossary(&here, &[&statement]);
            let proof = match (check, attest, comparison) {
                (None, None, None) if lever.is_some() && property.is_some() => {
                    coordinator::Proof::Property {
                        verifier: lever.unwrap_or_default(),
                        property: property.unwrap_or_default(),
                    }
                }
                (Some(verifier), None, None) => coordinator::Proof::Check {
                    verifier,
                    case,
                    require: require.map(Into::into),
                    examples: examples.map(|path| haydn_core::quality::Examples {
                        path,
                        format: examples_format
                            .map_or(haydn_core::quality::ExamplesFormat::Csv, Into::into),
                        expect: expect.unwrap_or_default(),
                    }),
                },
                (None, Some(by), None) => coordinator::Proof::Attestation { by },
                (None, None, Some(comparison)) => coordinator::Proof::Comparison { comparison },
                _ => {
                    return Err(
                        "give --check VERIFIER, --attest WHO, --comparison ID or --lever ID --property NAME"
                            .into(),
                    );
                }
            };
            // A policy that declares no verifier lets a documented command take
            // the name; the agent is told which name is not declared, and how.
            let note = coordinator::undeclared_check(context, &run, &proof)?;
            emit(&coordinator::add_criterion(
                context, &run, id, statement, proof, existing, ruling,
            )?)?;
            if let Some(note) = note {
                eprintln!("haydn: {note}");
            }
            Ok(())
        }
        Command::Criterion {
            action:
                CriterionAction::Bind {
                    store,
                    run,
                    id,
                    check,
                },
        } => {
            let records = run_store(store)?;
            let context = run_context(&records)?;
            let run = coordinator::current_run(context, &std::env::current_dir()?, run)?;
            emit(&coordinator::bind_criterion(context, &run, id, check)?)
        }
        Command::Criterion {
            action:
                CriterionAction::Import {
                    store,
                    run,
                    spec,
                    file,
                },
        } => {
            let records = run_store(store)?;
            let context = run_context(&records)?;
            let here = std::env::current_dir()?;
            let run = coordinator::current_run(context, &here, run)?;
            let text = pathfs::read_to_string(&file)?;
            warn_glossary(&here, &[&text]);
            let view = git::GitRepositories.open(&here)?;
            let kind = if spec {
                ticket::Kind::Spec
            } else {
                ticket::Kind::Ticket
            };
            let checked = ticket::check_as(view.as_ref(), "HEAD", &text, kind)?;
            if !checked.ok {
                emit(&checked)?;
                std::process::exit(1);
            }
            // The criteria came from this document: delivery waits for its
            // cold read when the work needs one.
            coordinator::record_document(
                context,
                &run,
                &text,
                if spec {
                    haydn_core::coldread::Document::Spec
                } else {
                    haydn_core::coldread::Document::Ticket
                },
                &file.canonicalize()?.to_string_lossy(),
            )?;
            let mut recorded = Vec::new();
            for criterion in checked.criteria {
                let proof = match criterion.proof {
                    ticket::ProofText::Check { verifier, case } => coordinator::Proof::Check {
                        verifier,
                        case,
                        require: None,
                        examples: None,
                    },
                    ticket::ProofText::Attestation { by } => coordinator::Proof::Attestation { by },
                };
                let response = coordinator::add_criterion(
                    context,
                    &run,
                    criterion.id.clone(),
                    criterion.statement,
                    proof,
                    criterion.existing,
                    false,
                )?;
                recorded.push(serde_json::json!({"id": criterion.id, "response": response}));
            }
            emit(&serde_json::json!({"schema_version": 1, "run_id": run, "criteria": recorded}))
        }
        Command::Criterion {
            action:
                CriterionAction::Waive {
                    store,
                    run,
                    verifier,
                    debt,
                    rule,
                    reason,
                    expires,
                },
        } => {
            let records = run_store(store)?;
            let context = run_context(&records)?;
            let run = coordinator::current_run(context, &std::env::current_dir()?, run)?;
            let hint = run.clone();
            match (rule, verifier, debt) {
                (Some(rule), _, _) => {
                    emit(&authorized(&records, clock()?, Some(&hint), |operator| {
                        coordinator::waive_rule(
                            context,
                            operator,
                            run,
                            system::RandomIds.new_id(),
                            rule,
                            reason,
                            expires,
                        )
                    })?)
                }
                (None, Some(verifier), Some(debt)) => {
                    emit(&authorized(&records, clock()?, Some(&hint), |operator| {
                        coordinator::waive_debt(
                            context,
                            operator,
                            run,
                            system::RandomIds.new_id(),
                            verifier,
                            debt,
                            reason,
                            expires,
                        )
                    })?)
                }
                _ => Err("name a debt with --verifier and --debt, or a rule with --rule".into()),
            }
        }
        Command::Criterion { action } => {
            let (target, settlement) = match action {
                CriterionAction::Attest { target, subject } => {
                    (target, coordinator::Settlement::Attest { subject })
                }
                CriterionAction::Drop { target, reason } => {
                    (target, coordinator::Settlement::Drop { reason })
                }
                CriterionAction::Add { .. }
                | CriterionAction::Bind { .. }
                | CriterionAction::Import { .. }
                | CriterionAction::Waive { .. } => {
                    unreachable!("handled above")
                }
            };
            let store = run_store(target.store)?;
            let hint = target.run.clone();
            emit(&authorized(&store, clock()?, Some(&hint), |operator| {
                coordinator::settle_criterion(
                    run_context(&store)?,
                    operator,
                    target.run,
                    target.revision,
                    target.request_id,
                    target.criterion,
                    settlement,
                )
            })?)
        }
        Command::RevokeStanding { store, run } => {
            let store = run_store(store)?;
            emit(&coordinator::revoke_standing(run_context(&store)?, &run)?)
        }
        Command::Setup {
            action: SetupAction::Runner(setup),
        } => emit(&setup_runner(setup)?),
        Command::Pause {
            store,
            run,
            request_id,
            reason,
        } => {
            let store = run_store(store)?;
            emit(&coordinator::pause(
                run_context(&store)?,
                run,
                request_id,
                reason,
            )?)
        }
        Command::Cancel {
            store,
            run,
            attempt,
            request_id,
            runner,
        } => {
            let store = run_store(store)?;
            // Without flags, the runner the attempt was approved with.
            let backend = match runner.backend(&store)? {
                Some(backend) => Some(backend),
                None => coordinator::attempt_runner(run_context(&store)?, &run, &attempt)?
                    .map_or(Ok(None), |identity| {
                        RunnerOptions::approved(&store, &identity)
                    })?,
            };
            let execution = backend
                .map(|backend| LocalExecution::new(&store, backend))
                .transpose()?;
            emit(&coordinator::cancel(
                run_context(&store)?,
                run,
                attempt,
                request_id,
                execution.as_ref().map(LocalExecution::executor),
            )?)
        }
        Command::Checkpoint {
            store,
            run,
            hold,
            revision,
            request_id,
            action,
        } => {
            let store = run_store(store)?;
            let action = match action {
                CheckpointAction::Step { attempt } => checkpoint::Control::Step {
                    attempt_id: attempt,
                },
                CheckpointAction::Continue => checkpoint::Control::Continue,
                CheckpointAction::Withdraw => checkpoint::Control::Withdraw,
            };
            let hint = run.clone();
            emit(&authorized(&store, clock()?, Some(&hint), |operator| {
                coordinator::control_checkpoint(
                    run_context(&store)?,
                    operator,
                    run,
                    hold,
                    revision,
                    request_id,
                    action,
                )
            })?)
        }
        Command::ReviseScope {
            store,
            run,
            revision,
            request_id,
            scope,
            all: _,
            reason,
        } => {
            let store = run_store(store)?;
            let hint = run.clone();
            emit(&authorized(&store, clock()?, Some(&hint), |operator| {
                coordinator::revise_scope(
                    run_context(&store)?,
                    operator,
                    run,
                    revision,
                    request_id,
                    scope,
                    reason,
                )
            })?)
        }
        Command::RevisePolicy {
            store,
            run,
            revision,
            request_id,
            policy_ref,
            adopt_home,
            repo,
            reason,
        } => {
            let store = run_store(store)?;
            let policy_ref = if adopt_home {
                format!(
                    "{policy_ref}{}{}",
                    git::home::HOME_SELECTOR,
                    git::home::WORKING
                )
            } else {
                policy_ref
            };
            let hint = run.clone();
            let response = authorized(&store, clock()?, Some(&hint), |operator| {
                coordinator::revise_policy(
                    run_context(&store)?,
                    operator,
                    run,
                    revision,
                    request_id,
                    policy_ref,
                    reason.clone(),
                )
            })?;
            if adopt_home && serde_json::to_value(&response)?["disposition"] == "policy_revised" {
                let home = git::Repository::open(&repo)?.home()?;
                home.adopt(&format!("feat: adopt the policy\n\n{reason}"))?;
            }
            emit(&response)
        }
        Command::ReviseTask {
            store,
            run,
            revision,
            request_id,
            outcome,
            criteria,
            reason,
        } => {
            let store = run_store(store)?;
            let hint = run.clone();
            emit(&authorized(&store, clock()?, Some(&hint), |operator| {
                coordinator::revise_task(
                    run_context(&store)?,
                    operator,
                    run,
                    revision,
                    request_id,
                    outcome,
                    criteria,
                    reason,
                )
            })?)
        }
        Command::Decide {
            store,
            run,
            decision,
            digest,
            option,
            request_id,
        } => {
            let store = run_store(store)?;
            let hint = run.clone();
            emit(&authorized(&store, clock()?, Some(&hint), |operator| {
                coordinator::decide(
                    run_context(&store)?,
                    operator,
                    run,
                    decision,
                    digest,
                    option,
                    request_id,
                )
            })?)
        }
        Command::DisposeFinding {
            store,
            run,
            finding,
            criterion,
            revision,
            request_id,
            action,
        } => {
            let disposition = match action {
                DisposeAction::Refute {
                    reason,
                    attempt,
                    evaluation,
                } => coordinator::FindingDisposition::Refuted {
                    reason,
                    evidence: match (attempt, evaluation) {
                        (Some(attempt_id), _) => coordinator::Evidence::Attempt { attempt_id },
                        (None, Some(evaluation_id)) => {
                            coordinator::Evidence::Evaluation { evaluation_id }
                        }
                        (None, None) => return Err("refute takes --attempt or --evaluation".into()),
                    },
                },
                DisposeAction::Defer {
                    reason,
                    scope,
                    revisit,
                } => coordinator::FindingDisposition::Deferred {
                    reason,
                    scope,
                    revisit,
                },
            };
            let store = run_store(store)?;
            let hint = run.clone();
            emit(&authorized(&store, clock()?, Some(&hint), |operator| {
                coordinator::dispose_finding(
                    run_context(&store)?,
                    operator,
                    run,
                    revision,
                    request_id,
                    finding,
                    criterion,
                    disposition,
                )
            })?)
        }
    }
}

fn external(action: ExternalAction) -> Result<()> {
    match action {
        ExternalAction::Draft {
            store,
            run,
            revision,
            request_id,
            target,
            target_ref,
            body_file,
            thread,
            reply,
            evidence,
            change,
        } => {
            let body = match body_file {
                Some(path) => read_bounded(pathfs::open(path)?)?,
                None => read_bounded(io::stdin().lock())?,
            };
            let body = String::from_utf8(body).map_err(|_| "the body is not UTF-8")?;
            let store = run_store(store)?;
            if let (Some(thread), Some(reply), Some(evidence), Some(change)) =
                (thread, reply, evidence, change)
            {
                if !matches!(target, TargetChoice::PrComment) {
                    return Err("a reply to a review thread is a `pr_comment`".into());
                }
                let directory = std::env::current_dir()?;
                let provider = provider_approvals(Some(change), &directory);
                return emit(&coordinator::draft_reply(
                    run_context(&store)?,
                    provider.as_ref(),
                    run,
                    revision,
                    request_id,
                    target_ref,
                    body,
                    coordinator::ReplyRecord {
                        thread,
                        kind: match reply {
                            ReplyChoice::Fixed => coordinator::ReplyKind::Fixed,
                            ReplyChoice::Disputed => coordinator::ReplyKind::Disputed,
                        },
                        evidence,
                    },
                )?);
            }
            emit(&coordinator::draft_external(
                run_context(&store)?,
                run,
                revision,
                request_id,
                target.into(),
                target_ref,
                body,
            )?)
        }
        ExternalAction::ApproveGroup { store, run } => {
            let store = run_store(store)?;
            let hint = run.clone();
            emit(&authorized(&store, clock()?, Some(&hint), |operator| {
                coordinator::approve_group(run_context(&store)?, operator, &run)
            })?)
        }
        ExternalAction::Approve {
            store,
            run,
            draft,
            request_id,
            digest,
        } => {
            let store = run_store(store)?;
            let hint = run.clone();
            emit(&authorized(&store, clock()?, Some(&hint), |operator| {
                coordinator::approve_external(
                    run_context(&store)?,
                    operator,
                    run,
                    request_id,
                    draft,
                    digest,
                )
            })?)
        }
        ExternalAction::RecordPublished {
            store,
            run,
            draft,
            request_id,
            body_file,
            url,
        } => {
            let body = read_bounded(pathfs::open(body_file)?)?;
            let store = run_store(store)?;
            emit(&coordinator::record_publication(
                run_context(&store)?,
                run,
                request_id,
                draft,
                &body,
                url,
            )?)
        }
        ExternalAction::Approvals {
            store,
            run,
            request_id,
            change,
        } => {
            let store = run_store(store)?;
            emit(&coordinator::observe_approvals(
                run_context(&store)?,
                provider_approvals(change, &std::env::current_dir()?).as_ref(),
                run,
                request_id,
            )?)
        }
    }
}

fn receipt(action: ReceiptAction) -> Result<()> {
    match action {
        ReceiptAction::Export {
            store,
            run,
            attempt,
            delivery,
            signing_key,
            fake_signing_key,
            unsigned,
        } => {
            let selection = match (attempt, delivery) {
                (_, true) => coordinator::Selection::Delivery,
                (Some(attempt), false) => coordinator::Selection::Attempt(attempt),
                (None, false) => coordinator::Selection::Latest,
            };
            let signer = receipt_signer(signing_key, fake_signing_key, unsigned)?;
            let document = coordinator::export_receipt(
                &run_store(store)?,
                &run,
                &selection,
                signer.as_deref(),
            )?;
            let mut stdout = io::stdout().lock();
            stdout.write_all(&document.to_canonical()?)?;
            writeln!(stdout)?;
            Ok(())
        }
        ReceiptAction::Verify {
            file,
            repo,
            allowed_signers,
            fake_signing_key,
        } => {
            const LIMIT: u64 = 64 * 1024 * 1024;
            let mut bytes = Vec::new();
            pathfs::open(&file)?
                .take(LIMIT + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > LIMIT {
                return Err("receipt exceeds 64 MiB".into());
            }
            let trusted = ReceiptTrust::choose(allowed_signers, fake_signing_key)?;
            emit(&receipts::verify(
                &bytes,
                &git::GitRepositories,
                &repo,
                trusted.trust(),
            ))
        }
    }
}

/// The signer `receipt export` uses: the flag that names one, else the key
/// in the user config. No flag and no configured key means no signature.
fn receipt_signer(
    signing_key: Option<PathBuf>,
    fake_signing_key: Option<String>,
    unsigned: bool,
) -> Result<Option<Box<dyn Signer>>> {
    if unsigned {
        return Ok(None);
    }
    if let Some(key) = fake_signing_key {
        return Ok(Some(Box::new(FakeSigner::new(key))));
    }
    if let Some(key) = signing_key {
        return Ok(Some(Box::new(SshSigner::new(key)?)));
    }
    let Some(location) = config::load_default()?.receipts.signing_key else {
        return Ok(None);
    };
    let key = location.resolve(config::home().as_deref())?;
    let signer = SshSigner::new(key)
        .map_err(|error| format!("the signing key of the user config: {error}"))?;
    Ok(Some(Box::new(signer)))
}

/// Whose signatures `receipt verify` trusts, and whether it insists on one.
enum ReceiptTrust {
    Nobody,
    /// Trust from the user config: an unsigned receipt still verifies.
    Optional(Box<dyn SignerTrust>),
    /// Trust the caller asked for: an unsigned receipt is unverifiable.
    Required(Box<dyn SignerTrust>),
}

impl ReceiptTrust {
    fn choose(allowed_signers: Option<PathBuf>, fake_signing_key: Option<String>) -> Result<Self> {
        if let Some(key) = fake_signing_key {
            return Ok(Self::Required(Box::new(FakeSigner::new(key))));
        }
        if let Some(file) = allowed_signers {
            return Ok(Self::Required(Box::new(AllowedSigners::new(file))));
        }
        let Some(location) = config::load_default()?.receipts.allowed_signers else {
            return Ok(Self::Nobody);
        };
        let file = location.resolve(config::home().as_deref())?;
        Ok(Self::Optional(Box::new(AllowedSigners::new(file))))
    }

    fn trust(&self) -> Trust<'_> {
        match self {
            Self::Nobody => Trust::None,
            Self::Optional(trust) => Trust::Check(trust.as_ref()),
            Self::Required(trust) => Trust::Require(trust.as_ref()),
        }
    }
}

fn transfer(action: TransferAction) -> Result<()> {
    match action {
        TransferAction::Identity { store } => emit(&sqlite::identity(run_store(store)?.path())?),
        TransferAction::Export {
            store,
            run,
            to_store,
            to,
        } => {
            let store = run_store(store)?;
            let history = coordinator::history(&store, &run)?;
            let presentation = format!(
                "Hand run {run} to store {to_store}?\n\
                 This store ({}) keeps a read-only copy and refuses every further \
                 change to the run. The authority outlasts this run: from now on only \
                 the other store decides about it.\n{}",
                history.store_id().unwrap_or("unknown"),
                serde_json::to_string_pretty(history.ownership())?
            );
            let hint = run.clone();
            authorized(&store, clock()?, Some(&hint), |operator| {
                if !operator.confirm(&presentation, "transfer")? {
                    return Err("transfer declined; nothing was recorded".into());
                }
                emit(&sqlite::export(store.path(), &run, &to_store, &to)?)
            })
        }
        TransferAction::Import { store, from } => {
            const LIMIT: u64 = 64 * 1024 * 1024;
            let mut bytes = Vec::new();
            pathfs::open(&from)?
                .take(LIMIT + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > LIMIT {
                return Err("transfer bundle exceeds 64 MiB".into());
            }
            let bundle = haydn_core::transfer::Bundle::open(&bytes)?;
            let content = &bundle.content;
            let presentation = format!(
                "Take ownership of run {} at revision {} from store {}?\n\
                 The bundle is addressed to store {} and carries {} revisions and {} \
                 requests. The authority outlasts this run: this store decides about \
                 it from now on.",
                content.run_id,
                content.revision,
                content.source_store,
                content.destination_store,
                content.events.len(),
                content.requests.len()
            );
            let store = run_store(store)?;
            let hint = content.run_id.clone();
            authorized(&store, clock()?, Some(&hint), |operator| {
                if !operator.confirm(&presentation, "transfer")? {
                    return Err("transfer declined; nothing was recorded".into());
                }
                emit(&sqlite::import(store.path(), &bytes)?)
            })
        }
    }
}

/// Whether a `start` response opened a run.
fn output_started(fields: &serde_json::Map<String, serde_json::Value>) -> bool {
    fields.get("disposition").and_then(|value| value.as_str()) == Some("accepted")
}

/// Print a transition's answer, then exit 3 when it lost a revision race.
fn emit_transition(response: &coordinator::Response) -> Result<()> {
    emit(response)?;
    if response.is_stale() {
        std::process::exit(EXIT_REVISION_CONFLICT);
    }
    Ok(())
}

/// Every visible command path, such as `evaluate prepare`.
fn command_paths() -> Vec<String> {
    fn walk(command: &clap::Command, prefix: &str, paths: &mut Vec<String>) {
        for sub in command.get_subcommands().filter(|sub| !sub.is_hide_set()) {
            let path = format!("{prefix}{}", sub.get_name());
            if sub.has_subcommands() {
                walk(sub, &format!("{path} "), paths);
            } else {
                paths.push(path);
            }
        }
    }
    let mut paths = Vec::new();
    walk(&Cli::command(), "", &mut paths);
    paths
}

fn performance(action: PerformanceAction) -> Result<()> {
    let input = || -> Result<Vec<u8>> {
        let bytes = read_input()?;
        haydn_core::strict_json::validate(&bytes)?;
        Ok(bytes)
    };
    match action {
        PerformanceAction::Protocol { store, run } => {
            let store = run_store(store)?;
            let protocol = serde_json::from_slice(&input()?)?;
            emit(&coordinator::declare_protocol(
                run_context(&store)?,
                &run,
                protocol,
            )?)
        }
        PerformanceAction::Record {
            store,
            run,
            comparison,
        } => {
            let store = run_store(store)?;
            let artifacts = FsArtifactStore::beside(store.path())?;
            let set = serde_json::from_slice(&input()?)?;
            emit(&coordinator::record_measurement(
                run_context(&store)?,
                &artifacts,
                &run,
                &comparison,
                set,
            )?)
        }
        PerformanceAction::Limiter {
            store,
            run,
            comparison,
        } => {
            let store = run_store(store)?;
            let artifacts = FsArtifactStore::beside(store.path())?;
            let limiter = serde_json::from_slice(&input()?)?;
            emit(&coordinator::record_limiter(
                run_context(&store)?,
                &artifacts,
                &run,
                &comparison,
                limiter,
            )?)
        }
        PerformanceAction::Run {
            store,
            run,
            comparison,
            variant,
            phase,
            subject,
            base,
        } => {
            let report = performance_run(
                store,
                &run,
                &comparison,
                &variant,
                phase.into(),
                subject,
                base,
            )?;
            let stopped = report.stopped.is_some();
            emit(&report)?;
            if stopped {
                std::process::exit(1);
            }
            Ok(())
        }
        PerformanceAction::Report {
            store,
            run,
            comparison,
        } => {
            let store = run_store(store)?;
            let artifacts = FsArtifactStore::beside(store.path())?;
            emit(&coordinator::performance_report(
                run_context(&store)?,
                &artifacts,
                &run,
                comparison.as_deref(),
            )?)
        }
    }
}

/// `performance run`: take the measuring verifier's turns in alternating
/// order through the same runner as `check`, and record each set.
fn performance_run(
    store: Option<PathBuf>,
    run: &str,
    comparison: &str,
    variant: &str,
    phase: haydn_core::performance::Phase,
    subject: Option<String>,
    base: Option<String>,
) -> Result<coordinator::PerformanceRun> {
    use haydn_core::performance::{
        Execution, Identity, Machine, Phase, Role, executed_set, schedule,
    };
    if base.is_some() && phase == Phase::Confirmation {
        return Err(
            "a confirmation is always against the run's baseline: drop --base or use --phase exploratory"
                .into(),
        );
    }
    let records = run_store(store.clone())?;
    let context = run_context(&records)?;
    let plan = coordinator::measuring_plan(context, run, comparison)?;
    let base = base.unwrap_or_else(|| plan.baseline.clone());
    let candidate = match subject {
        Some(subject) => subject,
        None => git::snapshot_working_tree(&coordinator::working_checkout(
            context,
            run,
            &std::env::current_dir()?,
        )?)?,
    };
    let artifacts = FsArtifactStore::beside(records.path())?;
    let mut executed = Vec::new();
    let mut stopped = None;
    for turn in schedule(plan.protocol.samples()) {
        let round = plan.next_round - 1 + turn.round;
        let (tree, name) = match turn.role {
            Role::Baseline => (&base, "base"),
            Role::Candidate => (&candidate, "cand"),
        };
        let stop = |reason: String, check: serde_json::Value| coordinator::Stopped {
            round,
            role: turn.role,
            reason,
            check,
        };
        let start = load::sample()?;
        let started_ms = clock()?.now_ms();
        // A measuring run says nothing about whether the candidate passes
        // its checks, so it is kept apart from the run's verification.
        let checked = check_once(
            &records,
            store.as_deref(),
            run,
            coordinator::CheckChoice::Declared(plan.verifier.clone()),
            tree,
            true,
        )?;
        let finished_ms = clock()?.now_ms();
        let end = load::sample()?;
        let attempt_id = checked
            .attempt
            .get("attempt_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let state = checked
            .attempt
            .get("state")
            .and_then(serde_json::Value::as_str);
        let attempt_id = match attempt_id {
            Some(id) if checked.refused.is_none() && state == Some("finished") => id,
            _ => {
                let reason = if checked.refused.is_some() {
                    "the measuring verifier could not be reserved"
                } else if checked.no_runner.is_some() {
                    "no container runner could be prepared for the measuring verifier"
                } else {
                    "the measuring verifier did not finish"
                };
                stopped = Some(stop(reason.to_owned(), serde_json::to_value(&checked)?));
                break;
            }
        };
        let measured = coordinator::measured_attempt(context, run, &attempt_id)?;
        if !measured.succeeded {
            stopped = Some(stop(
                "the measuring verifier did not succeed".to_owned(),
                serde_json::to_value(&checked)?,
            ));
            break;
        }
        let measurement = format!("h{round}-{name}");
        let identity = Identity {
            id: measurement.clone(),
            variant: match turn.role {
                Role::Baseline => "baseline".to_owned(),
                Role::Candidate => variant.to_owned(),
            },
            role: turn.role,
            phase,
            subject: tree.clone(),
            started_ms,
            finished_ms,
            execution: Execution {
                round,
                attempt_id: attempt_id.clone(),
                machine: Machine {
                    start,
                    end,
                    runner: measured.runner.clone(),
                    container: measured.container.clone(),
                },
            },
        };
        let noisy = haydn_core::performance::noisy(&plan.protocol, &identity.execution.machine);
        let set = match executed_set(
            &plan.protocol,
            &measured.stdout,
            measured.truncated,
            identity,
        ) {
            Ok(set) => set,
            Err(error) => {
                stopped = Some(stop(error.to_string(), serde_json::to_value(&checked)?));
                break;
            }
        };
        if let Err(error) = coordinator::record_executed(context, &artifacts, run, comparison, set)
        {
            stopped = Some(stop(error.to_string(), serde_json::to_value(&checked)?));
            break;
        }
        executed.push(coordinator::ExecutedSet {
            round,
            role: turn.role,
            measurement,
            attempt_id,
            tree: tree.clone(),
            noisy,
        });
    }
    let mut report = coordinator::performance_report(context, &artifacts, run, Some(comparison))?;
    Ok(coordinator::PerformanceRun {
        schema_version: 1,
        run_id: run.to_owned(),
        comparison: comparison.to_owned(),
        executed,
        stopped,
        report: report.comparisons.pop(),
    })
}

/// The path with symbolic links resolved; a file that does not exist yet
/// keeps its name under its resolved parent.
fn resolved(path: &std::path::Path) -> PathBuf {
    path.canonicalize()
        .unwrap_or_else(|_| match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) => resolved(parent).join(name),
            _ => path.to_path_buf(),
        })
}

fn read_input() -> Result<Vec<u8>> {
    read_bounded(io::stdin().lock())
}

/// The skills the plugin ships, read from its directory: the host names
/// the plugin's root in `HAYDN_PLUGIN_ROOT`, and the plugin hooks of
/// some hosts in `CLAUDE_PLUGIN_ROOT`.
fn shipped_skills() -> Option<Vec<String>> {
    let root = std::env::var_os("HAYDN_PLUGIN_ROOT")
        .or_else(|| std::env::var_os("CLAUDE_PLUGIN_ROOT"))
        .map(PathBuf::from)?;
    let mut names: Vec<String> = pathfs::read_dir(root.join("skills"))
        .ok()?
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.path().join("SKILL.md").is_file())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    (!names.is_empty()).then_some(names)
}

fn read_patch(reader: impl Read) -> Result<Vec<u8>> {
    let limit = haydn_core::artifacts::LIMIT;
    let mut input = Vec::new();
    reader.take(limit as u64 + 1).read_to_end(&mut input)?;
    if input.len() > limit {
        return Err("patch exceeds the artifact limit".into());
    }
    Ok(input)
}

/// A file to keep, up to the artifact limit.
fn read_bounded_file(path: &Path) -> Result<Vec<u8>> {
    let limit = haydn_core::artifacts::LIMIT;
    let mut input = Vec::new();
    pathfs::open(path)
        .map_err(|error| format!("{}: {error}", path.display()))?
        .take(limit as u64 + 1)
        .read_to_end(&mut input)?;
    if input.len() > limit {
        return Err(format!("{} exceeds the artifact limit", path.display()).into());
    }
    Ok(input)
}

fn read_bounded(reader: impl Read) -> Result<Vec<u8>> {
    const LIMIT: u64 = 1024 * 1024;
    let mut input = Vec::new();
    reader.take(LIMIT + 1).read_to_end(&mut input)?;
    if input.len() as u64 > LIMIT {
        return Err("input exceeds 1 MiB".into());
    }
    Ok(input)
}

/// The digest of a reviewer role's file and the skills it loads, from the
/// plugin's directory (ADR 0098); `None` when the files are not found.
fn role_digest(root: Option<&Path>, role: &str) -> Option<String> {
    let root = root.map(Path::to_path_buf).or_else(|| {
        std::env::var_os("HAYDN_PLUGIN_ROOT")
            .or_else(|| std::env::var_os("CLAUDE_PLUGIN_ROOT"))
            .map(PathBuf::from)
    })?;
    let name = role.rsplit(':').next()?;
    // The role files are named for the agent: `haydn-reviewer` is `agents/reviewer.md`.
    let file = [name, name.strip_prefix("haydn-").unwrap_or(name)]
        .into_iter()
        .map(|name| root.join("agents").join(format!("{name}.md")))
        .find(|path| path.is_file())?;
    let text = pathfs::read(&file).ok()?;
    let mut files = vec![(format!("agents/{name}.md"), text.clone())];
    let words = String::from_utf8_lossy(&text);
    for skill in words.split("haydn:").skip(1) {
        let skill: String = skill
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        let path = root.join("skills").join(&skill).join("SKILL.md");
        if let Ok(bytes) = pathfs::read(&path)
            && !files
                .iter()
                .any(|(held, _)| *held == format!("skills/{skill}"))
        {
            files.push((format!("skills/{skill}"), bytes));
        }
    }
    Some(haydn_core::protocol::role_digest(&files))
}

/// The tail of the session's transcript, for the delegation lint.
fn read_transcript(path: Option<&Path>) -> Option<String> {
    const TAIL: u64 = 16 * 1024 * 1024;
    let mut file = pathfs::open(path?).ok()?;
    let length = file.metadata().ok()?.len();
    std::io::Seek::seek(&mut file, io::SeekFrom::Start(length.saturating_sub(TAIL))).ok()?;
    let mut bytes = Vec::new();
    file.take(TAIL).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn hook(
    event: haydn_core::hooks::HookPoint,
    store: Option<PathBuf>,
    ask: bool,
    skills: bool,
    answers: bool,
    reads: bool,
    raw: &[u8],
) -> Result<()> {
    let mut input: haydn_core::hooks::HookInput = serde_json::from_slice(raw)?;
    let cwd = match &input.cwd {
        Some(cwd) => cwd.clone(),
        None => std::env::current_dir()?,
    };
    input.cwd = Some(cwd.clone());
    // A hook is a Haydn command touching the repository: the git hook is in place (ADR 0105).
    let _ = enforce::git_hook(&cwd, haydn_adapters_git::pre_push::Depth::Quick);
    if event == haydn_core::hooks::HookPoint::PostToolUse
        && input.tool_name.as_deref() == Some("Bash")
    {
        follow_shell(&input, store.clone());
        return after_shell(&input, &cwd, store);
    }
    let Some(mut decision) = input.event(event) else {
        return Ok(());
    };
    match &mut decision {
        coordinator::HookEvent::Edit { paths }
        | coordinator::HookEvent::Observe(
            coordinator::Observed::Edited(paths) | coordinator::Observed::Read(paths),
        ) => {
            for path in paths.iter_mut() {
                *path = resolved(path);
            }
        }
        _ => {}
    }
    if let coordinator::HookEvent::SessionStart { brief_cap, .. } = &mut decision {
        *brief_cap = memory::policy().brief_cap;
    }
    let store = store.or_else(|| std::env::var_os("HAYDN_RUN_STORE").map(PathBuf::from));
    let records = run_store(store.clone())?;
    let operator = config::load_default().unwrap_or_default();
    let edge = haydn_adapters_system::egress::SystemEdge::new(
        records.path().with_file_name("egress"),
        (operator.egress, operator.redact),
        Box::new(project_policy),
    );
    let working_tree = |directory: &Path| git::snapshot_working_tree(directory).ok();
    let observer = coordinator::Observer {
        clock: clock()?,
        session: input.session_id.as_deref(),
        call: input.tool_use_id.as_deref(),
        working_tree: &working_tree,
        shipped_skills: &|| skills.then(shipped_skills).flatten(),
        answers,
        agent: input.agent_id.as_deref(),
        model: input.model.as_deref(),
        runner: &OciRunnerOptions,
        store_path: store.as_deref(),
        conflicts: &|directory| git::unmerged_paths(directory).unwrap_or_default(),
        transcript: &|| read_transcript(input.transcript_path.as_deref()),
        reads,
        egress: Some(&edge),
    };
    let verdict = coordinator::hook(
        &records,
        &git::GitRepositories,
        &OciRunnerOptions,
        store.as_deref(),
        &resolved(&cwd),
        &decision,
        &observer,
    )?;
    if matches!(event, haydn_core::hooks::HookPoint::SessionStart)
        && let Some(error) =
            coordinator::unreadable_hooks(&records, &git::GitRepositories, &resolved(&cwd))?
    {
        eprintln!(
            "haydn: the project's [hooks] policy does not parse ({error}); its denials are unknown, so every shell command asks"
        );
    }
    let verdict = home::with_operator_lessons(event, verdict, &resolved(&cwd));
    // Only a starting session imports the repository's legacy files: every
    // other event is on the hot path and costs no extra git process.
    let adopted = (event == haydn_core::hooks::HookPoint::SessionStart)
        .then(|| home::legacy_advice(&records, &resolved(&cwd)))
        .flatten();
    let verdict = match (adopted, verdict) {
        (Some(adopted), coordinator::HookVerdict::Allow) => {
            coordinator::HookVerdict::Advise(adopted)
        }
        (Some(adopted), coordinator::HookVerdict::Advise(text)) => {
            coordinator::HookVerdict::Advise(format!("{text}\n{adopted}"))
        }
        (_, verdict) => verdict,
    };
    let verdict = around(event, &input, &decision, verdict, &resolved(&cwd), &records);
    // The glossary only warns: a commit message that uses an avoided alias
    // is let through with the term to use.
    let verdict = match (&decision, verdict) {
        (coordinator::HookEvent::Shell { command }, verdict) => {
            let messages = coordinator::commit_messages(command);
            let texts: Vec<&str> = messages.iter().map(String::as_str).collect();
            let warnings = glossary_warnings(&cwd, &texts).join("\n");
            match verdict {
                coordinator::HookVerdict::Allow if !warnings.is_empty() => {
                    coordinator::HookVerdict::Advise(warnings)
                }
                coordinator::HookVerdict::Advise(advice) if !warnings.is_empty() => {
                    coordinator::HookVerdict::Advise(format!("{advice}\n{warnings}"))
                }
                other => other,
            }
        }
        (_, verdict) => verdict,
    };
    match haydn_core::hooks::reply_for(event, verdict, ask) {
        Some(output) => emit(&output),
        None => Ok(()),
    }
}

/// Git's `pre-push` hook (ADR 0105): the egress scan of what the push sends,
/// by the scanner a host hook uses. The exit code is the hook's. It is not a
/// host hook, so it records no sign that a host's hooks fire.
fn git_pre_push(store: Option<PathBuf>, arguments: &[String], input: &str) -> Result<i32> {
    let cwd = std::env::current_dir()?;
    let spec = enforce::spec_of(arguments, input);
    if spec.refspecs.is_empty() {
        return Ok(0);
    }
    let store = store.or_else(|| std::env::var_os("HAYDN_RUN_STORE").map(PathBuf::from));
    let records = run_store(store.clone())?;
    let operator = config::load_default().unwrap_or_default();
    let edge = haydn_adapters_system::egress::SystemEdge::new(
        records.path().with_file_name("egress"),
        (operator.egress, operator.redact),
        Box::new(project_policy),
    );
    let working_tree = |directory: &Path| git::snapshot_working_tree(directory).ok();
    let observer = coordinator::Observer {
        clock: clock()?,
        session: None,
        call: None,
        working_tree: &working_tree,
        shipped_skills: &|| None,
        answers: false,
        agent: None,
        model: None,
        runner: &OciRunnerOptions,
        store_path: store.as_deref(),
        conflicts: &|directory| git::unmerged_paths(directory).unwrap_or_default(),
        transcript: &|| None,
        reads: false,
        egress: Some(&edge),
    };
    let verdict = coordinator::gate_push(
        &records,
        &git::GitRepositories,
        &observer,
        &resolved(&cwd),
        spec,
    ).or_else(
        |error| -> Result<Option<coordinator::HookVerdict>> {
            Ok(Some(coordinator::HookVerdict::Block(format!(
                "haydn egress: Haydn could not check this push ({error}), so it is held. Fix what the error names."
            ))))
        },
    )?;
    Ok(match verdict {
        None
        | Some(
            coordinator::HookVerdict::Allow
            | coordinator::HookVerdict::Advise(_)
            | coordinator::HookVerdict::Release(_),
        ) => 0,
        Some(coordinator::HookVerdict::Block(reason) | coordinator::HookVerdict::Ask(reason)) => {
            eprintln!("{}", enforce::held(&reason));
            1
        }
    })
}

/// Where a worker says its session needs no brief: a delegated worker
/// inherits the project's hooks and is briefed by its caller.
const NO_BRIEF: &str = "HAYDN_NO_BRIEF";

/// What memory adds around a hook decision (ADR 0096): the notes about a
/// file about to be edited, the bindings a session makes to its run, and a
/// silent start for a worker. Any failure goes to stderr and changes
/// nothing, because memory must never break the agent.
fn around(
    event: haydn_core::hooks::HookPoint,
    input: &haydn_core::hooks::HookInput,
    decision: &coordinator::HookEvent,
    verdict: coordinator::HookVerdict,
    cwd: &Path,
    records: &SqliteRunStore,
) -> coordinator::HookVerdict {
    use haydn_core::hooks::HookPoint;
    if event == HookPoint::SessionStart
        && std::env::var_os(NO_BRIEF).is_some_and(|value| !value.is_empty() && value != "0")
    {
        return coordinator::HookVerdict::Allow;
    }
    let edits = matches!(decision, coordinator::HookEvent::Edit { .. });
    if !(edits || matches!(event, HookPoint::SessionStart | HookPoint::Stop)) {
        return verdict;
    }
    let attempt = || -> Result<Option<String>> {
        // Outside a repository there is no memory to serve.
        let Ok(view) = git::Repository::open(cwd) else {
            return Ok(None);
        };
        let bound = coordinator::bound_request(records, &git::GitRepositories, cwd);
        let now_ms = clock()?.now_ms();
        if matches!(event, HookPoint::SessionStart | HookPoint::Stop)
            && let (Some((run, _)), Some(session)) = (&bound, &input.session_id)
        {
            memory::bind(
                &view,
                &haydn_core::memory::Binding::new("hook", run, "session", session),
            )?;
            if let Some(transcript) = &input.transcript_path {
                memory::bind(
                    &view,
                    &haydn_core::memory::Binding::new(
                        "hook",
                        run,
                        "transcript",
                        &transcript.to_string_lossy(),
                    ),
                )?;
            }
            if event == HookPoint::Stop
                && let Some(head) = view.head()?
            {
                memory::bind(
                    &view,
                    &haydn_core::memory::Binding::new("hook", run, "commit", &head),
                )?;
            }
        }
        if let (HookPoint::PreToolUse, coordinator::HookEvent::Edit { paths }) = (event, decision) {
            return memory::before_edit(
                &view,
                paths,
                input.session_id.as_deref(),
                bound.and_then(|(_, digest)| digest),
                now_ms,
            );
        }
        Ok(None)
    };
    match (attempt(), verdict) {
        (Ok(Some(text)), coordinator::HookVerdict::Allow) => coordinator::HookVerdict::Advise(text),
        (Err(error), verdict) => {
            eprintln!("haydn hook: memory: {error}");
            verdict
        }
        (_, verdict) => verdict,
    }
}

/// After a shell command: the run its `haydn` command names is the one the
/// session works, so the session's stop is held for it. Memory and
/// the stop's other judges must not fail on it.
fn follow_shell(input: &haydn_core::hooks::HookInput, store: Option<PathBuf>) {
    let (Some(session), Some(command)) = (input.session_id.as_deref(), input.command_text()) else {
        return;
    };
    let output = input.response_text().unwrap_or_default();
    let store = store.or_else(|| std::env::var_os("HAYDN_RUN_STORE").map(PathBuf::from));
    let followed = run_store(store)
        .and_then(|records| coordinator::follow(&records, clock()?, session, &command, &output));
    if let Err(error) = followed {
        eprintln!("haydn hook: could not record the run this session works: {error}");
    }
}

/// After a shell command: the gotchas recorded for a verifier that failed.
fn after_shell(
    input: &haydn_core::hooks::HookInput,
    cwd: &Path,
    store: Option<PathBuf>,
) -> Result<()> {
    let attempt = || -> Result<Option<String>> {
        let (Some(command), Some(response)) = (input.command_text(), input.response_text()) else {
            return Ok(None);
        };
        let cwd = resolved(cwd);
        let view = git::Repository::open(&cwd)?;
        let store = store.or_else(|| std::env::var_os("HAYDN_RUN_STORE").map(PathBuf::from));
        let task = coordinator::bound_request(&run_store(store)?, &git::GitRepositories, &cwd)
            .and_then(|(_, digest)| digest);
        memory::after_failed_check(
            &view,
            &command,
            &response,
            input.session_id.as_deref(),
            task,
            clock()?.now_ms(),
        )
    };
    match attempt() {
        Ok(Some(text)) => emit(&haydn_core::hooks::HookOutput::Advise(
            haydn_core::hooks::Advise {
                hook_specific_output: haydn_core::hooks::SessionContext {
                    hook_event_name: haydn_core::hooks::ContextHook::PostToolUse,
                    additional_context: text,
                },
            },
        )),
        Ok(None) => Ok(()),
        Err(error) => {
            eprintln!("haydn hook: memory: {error}");
            Ok(())
        }
    }
}
