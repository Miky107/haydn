use std::io::{self, Read, Write};
use std::path::PathBuf;

use clap::{Args, CommandFactory, Parser, Subcommand};
use haydn::adapters::{analysis, git, lsp, system, terminal::TerminalOperator};
use haydn::adapters::{
    oci::{OciBackend, OciCli},
    sqlite::{SqliteRunStore, default_path},
    staging::TempDirStager,
    supervisor::ProcessSupervisor,
};
use haydn::analysis::definitions::{self, DefinitionSide, Occurrence};
use haydn::coordinator::{
    ports::{Executor, Operator, RunContext},
    respond,
};
use serde_json::{Value, json};

use haydn::repository::{self, RepositoryView};
use haydn::{Result, checkpoint, commands, contract, coordinator, review};

#[derive(Parser)]
#[command(version, about = "Repository engineering workflows")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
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
    /// Inspect an identified Git diff without executing external diff drivers.
    Review {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        base: String,
        #[arg(long)]
        candidate: String,
    },
    /// Compare changed Git files through the bundled structural provider.
    Structural {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        base: String,
        #[arg(long)]
        candidate: String,
    },
    /// Compare definitions at named source positions in two exact Git trees.
    Definitions {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        base: String,
        #[arg(long)]
        candidate: String,
        /// Repository-relative source path in the baseline.
        #[arg(long)]
        path: String,
        /// Candidate source path when it differs from the baseline path.
        #[arg(long)]
        candidate_path: Option<String>,
        /// Zero-based UTF-8 byte offset in the baseline file.
        #[arg(long)]
        base_byte: usize,
        /// Zero-based UTF-8 byte offset in the candidate file.
        #[arg(long)]
        candidate_byte: usize,
        /// Additional tracked source or header to expose on both sides. Repeat as needed.
        #[arg(long)]
        context: Vec<String>,
        #[arg(long, value_enum)]
        language: lsp::Language,
        /// Tracked Clang compilation database path on both selected trees.
        #[arg(long)]
        compile_db: Option<String>,
        /// Absolute repository root recorded by the database producer.
        #[arg(long, requires = "compile_db")]
        compile_root: Option<PathBuf>,
        /// Absolute executable path inside the selected local runner image.
        #[arg(long)]
        clangd_bin: String,
        /// Parent directory for temporary snapshots. It must be shared with the local Docker daemon.
        #[arg(long)]
        scratch_dir: Option<PathBuf>,
        #[command(flatten)]
        runner: RunnerOptions,
    },
    /// Compare per-function complexity using applicable repository receipts or bundled meters.
    Complexity {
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
    /// Compare repository dependency graphs recorded for two exact Git trees.
    Dependencies {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        base: String,
        #[arg(long)]
        candidate: String,
        #[arg(long)]
        run: String,
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        full: bool,
    },
    /// Read an exact repository source from an identified Git tree.
    ReadSource {
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        #[arg(long)]
        tree: String,
        #[arg(long)]
        path: String,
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
    },
    /// Read a versioned JSON request from stdin.
    Coordinator {
        #[arg(long)]
        store: Option<PathBuf>,
        #[command(flatten)]
        runner: RunnerOptions,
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
    /// Authorize one exact reservation at an interactive local terminal.
    Approve {
        #[arg(long)]
        store: Option<PathBuf>,
        #[arg(long)]
        run: String,
        #[arg(long)]
        attempt: String,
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
    },
}

/// The local execution adapters, wired once per invocation.
struct LocalExecution {
    backend: OciBackend,
    stager: TempDirStager,
    supervisor: ProcessSupervisor,
}

impl LocalExecution {
    fn new(store: &SqliteRunStore, cli: OciCli) -> Result<Self> {
        let supervisor = ProcessSupervisor::new(store.path(), cli.cli_args());
        Ok(Self {
            stager: TempDirStager::beside(store.path())?,
            backend: OciBackend::new(cli),
            supervisor,
        })
    }

    fn executor(&self) -> Executor<'_> {
        Executor {
            backend: &self.backend,
            stager: &self.stager,
            supervisor: &self.supervisor,
        }
    }
}

#[derive(Args)]
struct RunnerOptions {
    #[arg(long, requires_all = ["docker_socket", "runner_image"])]
    docker_bin: Option<PathBuf>,
    #[arg(long, requires_all = ["docker_bin", "runner_image"])]
    docker_socket: Option<PathBuf>,
    #[arg(long, requires_all = ["docker_bin", "docker_socket"])]
    runner_image: Option<String>,
}

impl RunnerOptions {
    fn resolve(self, store: &SqliteRunStore) -> Result<Option<LocalExecution>> {
        self.runtime()?
            .map(|cli| LocalExecution::new(store, cli))
            .transpose()
    }

    fn runtime(self) -> Result<Option<OciCli>> {
        match (self.docker_bin, self.docker_socket, self.runner_image) {
            (Some(bin), Some(socket), Some(image)) => {
                Ok(Some(OciCli::local(&bin, &socket, image)?))
            }
            (None, None, None) => Ok(None),
            _ => Err("runner requires a Docker executable, socket, and image ID".into()),
        }
    }
}

fn run_store(path: Option<PathBuf>) -> Result<SqliteRunStore> {
    Ok(SqliteRunStore::new(path.map_or_else(default_path, Ok)?))
}

fn run_context(store: &SqliteRunStore) -> RunContext<'_> {
    RunContext {
        store,
        repositories: &git::GitRepositories,
        ids: &system::RandomIds,
    }
}

fn main() {
    if let Err(error) = run(Cli::parse()) {
        eprintln!("haydn: {error}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    let result: Value = match cli.command {
        Command::Discover {
            repo,
            policy_ref,
            scope,
            intent,
            instruction_source,
            instruction_file,
        } => serde_json::to_value(repository::discover(
            &git::Repository::open(&repo)?,
            &policy_ref,
            &scope,
            commands::Query::new(intent, instruction_source, instruction_file)?,
        )?)?,
        Command::Review {
            repo,
            base,
            candidate,
        } => {
            let repo = git::Repository::open(&repo)?;
            let base = repo.tree(&base)?;
            let candidate = repo.tree(&candidate)?;
            json!({
                "schema_version": 1,
                "repository": repo.root(),
                "base": base,
                "candidate": candidate,
                "changes": repo.changes(&base, &candidate)?,
                "method": "git-tree-diff",
            })
        }
        Command::Structural {
            repo,
            base,
            candidate,
        } => coordinator::compare_references(
            analysis::providers(),
            &git::Repository::open(&repo)?,
            &base,
            &candidate,
            coordinator::Metrics::None,
        )?,
        Command::Definitions {
            repo,
            base,
            candidate,
            path,
            candidate_path,
            base_byte,
            candidate_byte,
            context,
            language,
            compile_db,
            compile_root,
            clangd_bin,
            scratch_dir,
            runner,
        } => {
            let candidate_path = candidate_path.as_deref().unwrap_or(&path);
            if context.len() > definitions::MAX_CONTEXT_FILES {
                return Err("definition comparison accepts up to 16 context files".into());
            }
            for path in context
                .iter()
                .map(String::as_str)
                .chain([path.as_str(), candidate_path])
            {
                repository::validate_path(path)?;
            }
            let runtime = runner
                .runtime()?
                .ok_or("definition comparison requires a local runner image")?;
            let scratch = scratch_dir
                .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
                .ok_or("definition comparison requires a shared scratch directory")?;
            let provider = lsp::Clangd::new(runtime, clangd_bin, language, scratch)?;
            let repository = git::Repository::open(&repo)?;
            let database = compile_db.as_deref().map(|path| {
                let root = compile_root.as_deref().unwrap_or(repository.root());
                (path, root)
            });
            let before = Occurrence {
                tree: &repository.tree(&base)?,
                path: &path,
                byte: base_byte,
            };
            let after = Occurrence {
                tree: &repository.tree(&candidate)?,
                path: candidate_path,
                byte: candidate_byte,
            };
            let before_provider = provider.configure(&repository, before, database);
            let after_provider = provider.configure(&repository, after, database);
            let binding = json!({"repository": repository.root(), "baseline": before,
                "candidate": after, "context": context, "provider": provider.binding(),
                "compile_database": database, "baseline_configuration": before_provider.binding(),
                "candidate_configuration": after_provider.binding()});
            let presentation = format!("Approve one local definition comparison?\n{binding:#}");
            if TerminalOperator.confirm(&presentation, "analyze")? {
                definitions::compare(
                    &repository,
                    repository.root(),
                    DefinitionSide {
                        occurrence: before,
                        provider: &before_provider,
                    },
                    DefinitionSide {
                        occurrence: after,
                        provider: &after_provider,
                    },
                    &context,
                )?
            } else {
                json!({"schema_version": 1, "comparison": "cancelled"})
            }
        }
        Command::Complexity {
            repo,
            base,
            candidate,
            run,
            store,
        } => {
            let repository = git::Repository::open(&repo)?;
            let store = run.as_ref().map(|_| run_store(store)).transpose()?;
            let metrics = match (&store, &run) {
                (Some(store), Some(run)) => coordinator::Metrics::Run { store, run },
                _ => coordinator::Metrics::Bundled,
            };
            coordinator::compare_references(
                analysis::providers(),
                &repository,
                &base,
                &candidate,
                metrics,
            )?
        }
        Command::Dependencies {
            repo,
            base,
            candidate,
            run,
            store,
            full,
        } => coordinator::dependency_evidence(
            run_context(&run_store(store)?),
            &run,
            &repo,
            &base,
            &candidate,
            full,
        )?,
        Command::ReadSource { repo, tree, path } => {
            let repo = git::Repository::open(&repo)?;
            let tree = repo.tree(&tree)?;
            json!({
                "schema_version": 1,
                "content": repo.policy_file(&tree, &path)?,
                "tree": tree,
                "path": path,
            })
        }
        Command::Version { json: _ } => contract::version(&command_paths()),
        Command::Schema { name } => contract::schema(&name)?,
        Command::ReviewSchema => review::schema()?,
        Command::ValidateReview {
            repo,
            base,
            candidate,
        } => review::validate(
            &git::Repository::open(&repo)?,
            &base,
            &candidate,
            &read_input()?,
        )?,
        Command::Evaluate { action } => match action {
            EvaluationAction::Prepare {
                store,
                run,
                subject,
                request_id,
            } => coordinator::prepare_review(
                run_context(&run_store(store)?),
                &TerminalOperator,
                &run,
                &subject,
                &request_id,
            )?,
            EvaluationAction::Record {
                store,
                run,
                request_id,
                draft,
                reviewer_session,
                reviewer_evidence,
                reviewer_ref,
            } => {
                let bytes = match draft {
                    Some(path) => read_bounded(std::fs::File::open(path)?)?,
                    None => read_input()?,
                };
                let submission = serde_json::from_slice(&bytes)?;
                let evidence =
                    reviewer_session
                        .zip(reviewer_evidence)
                        .map(|(session, evidence)| coordinator::ReviewerAttestation {
                            session,
                            evidence,
                            reference: reviewer_ref,
                        });
                coordinator::record_review(
                    run_context(&run_store(store)?),
                    &TerminalOperator,
                    &run,
                    &request_id,
                    submission,
                    evidence,
                )?
            }
        },
        Command::Deliver {
            store,
            run,
            subject,
            request_id,
        } => {
            let store = run_store(store)?;
            coordinator::deliver(
                run_context(&store),
                &TerminalOperator,
                &run,
                &subject,
                &request_id,
            )?
        }
        Command::Handoff {
            store,
            repo,
            run,
            subject,
        } => {
            let store = run_store(store)?;
            coordinator::handoff(run_context(&store), &repo, &run, &subject)?
        }
        Command::Coordinator { store, runner } => {
            let store = run_store(store)?;
            let execution = runner.resolve(&store)?;
            respond(
                run_context(&store),
                &read_input()?,
                execution.as_ref().map(LocalExecution::executor),
            )?
        }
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
            return coordinator::supervise(
                run_context(&store),
                &run,
                &attempt,
                std::str::from_utf8(&token)?,
                std::process::id(),
                execution.executor(),
            );
        }
        Command::Approve {
            store,
            run,
            attempt,
            runner,
        } => {
            let store = run_store(store)?;
            let backend = OciBackend::new(
                runner
                    .runtime()?
                    .ok_or("approval requires a local runner")?,
            );
            coordinator::approve(&store, &TerminalOperator, &run, &attempt, &backend)?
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
            coordinator::control_checkpoint(
                run_context(&store),
                &TerminalOperator,
                run,
                hold,
                revision,
                request_id,
                action,
            )?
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
            coordinator::revise_scope(
                run_context(&store),
                &TerminalOperator,
                run,
                revision,
                request_id,
                scope,
                reason,
            )?
        }
    };
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, &result)?;
    writeln!(stdout)?;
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

fn read_input() -> Result<Vec<u8>> {
    read_bounded(io::stdin().lock())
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
