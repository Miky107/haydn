//! Who confirms an operator action (ADR 0083): the user at a terminal, or,
//! where the command has none and a host announced that it reports the
//! user's replies, the user in the chat.

use std::path::Path;

use haydn_adapters_git as git;
use haydn_adapters_sqlite::SqliteRunStore;
use haydn_adapters_system::terminal::TerminalOperator;
use haydn_core::Result;
use haydn_core::coordinator::{
    self, ChatOperator,
    ports::{Clock, Operator, RunStore},
};
use haydn_core::repository::RepositoryProvider as _;

pub enum Authority {
    Terminal(TerminalOperator),
    Chat(ChatOperator),
}

impl Operator for Authority {
    fn require_available(&self) -> Result<()> {
        match self {
            Self::Terminal(operator) => operator.require_available(),
            Self::Chat(operator) => operator.require_available(),
        }
    }

    fn confirm(&self, presentation: &str, word: &str) -> Result<bool> {
        match self {
            Self::Terminal(operator) => operator.confirm(presentation, word),
            Self::Chat(operator) => operator.confirm(presentation, word),
        }
    }

    /// At a terminal the operator names the replies to approve. In the chat
    /// one answer covers the whole presentation, so it is all or nothing;
    /// approving some replies there is `external approve` for each.
    fn choose(&self, presentation: &str, count: usize) -> Result<Vec<usize>> {
        match self {
            Self::Terminal(operator) => operator.choose(presentation, count),
            Self::Chat(operator) => Ok(if operator.confirm(presentation, "approve")? {
                (0..count).collect()
            } else {
                Vec::new()
            }),
        }
    }
}

impl Authority {
    /// A terminal when there is one. Otherwise the chat, if a host
    /// announced that it reports replies for this checkout; else the
    /// terminal operator, which refuses for want of one.
    fn open(
        store: &SqliteRunStore,
        clock: &dyn Clock,
        cwd: &Path,
        run: Option<&str>,
        working_tree: &dyn Fn(&Path) -> Option<String>,
    ) -> Result<Self> {
        let terminal = TerminalOperator;
        if terminal.require_available().is_ok() || !store.exists() {
            return Ok(Self::Terminal(terminal));
        }
        let records = store.read()?;
        if !coordinator::answers_reported(records.as_ref(), &git::GitRepositories, clock, cwd) {
            return Ok(Self::Terminal(terminal));
        }
        let checkout = git::GitRepositories
            .locate(cwd)
            .map(|located| located.root)
            .unwrap_or_else(|| cwd.to_path_buf());
        Ok(Self::Chat(ChatOperator::new(
            records.chat_approvals()?,
            checkout.to_string_lossy().into_owned(),
            working_tree(cwd).unwrap_or_default(),
            run.map(str::to_owned),
            clock,
        )))
    }

    /// Store the requests made and the approvals spent.
    fn settle(&self, store: &SqliteRunStore, clock: &dyn Clock) -> Result<()> {
        match self {
            Self::Terminal(_) => Ok(()),
            Self::Chat(operator) => {
                coordinator::settle_chat_approvals(store, clock, &operator.changes())
            }
        }
    }
}

/// Run `act` with the operator that can confirm for it, then store what
/// the chat operator decided, whether `act` succeeded or not.
pub fn authorized<T>(
    store: &SqliteRunStore,
    clock: &dyn Clock,
    run: Option<&str>,
    act: impl FnOnce(&dyn Operator) -> Result<T>,
) -> Result<T> {
    let cwd = std::env::current_dir()?;
    let authority = Authority::open(store, clock, &cwd, run, &|directory| {
        git::snapshot_working_tree(directory).ok()
    })?;
    let outcome = act(&authority);
    authority.settle(store, clock)?;
    outcome
}
