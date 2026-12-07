//! Who confirms an operator action (ADR 0083): the user at a terminal, or,
//! where the command has none, the user in the chat. A request waits for the
//! user's own answer, which only a host's hook can report.

use std::path::Path;

use crate::confirming;
use haydn_adapters_git as git;
use haydn_adapters_sqlite::SqliteRunStore;
use haydn_adapters_system::terminal::TerminalOperator;
use haydn_core::Result;
use haydn_core::coordinator::{
    self, ChatOperator,
    ports::{Choice, Clock, Operator, RunStore},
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

    /// A verdict on each item: typed at a terminal, or chosen in the chat
    /// from one multiple choice with an option for each item.
    fn choose(&self, heading: &str, items: &[Choice]) -> Result<Vec<Option<bool>>> {
        match self {
            Self::Terminal(operator) => operator.choose(heading, items),
            Self::Chat(operator) => operator.choose(heading, items),
        }
    }
}

impl Authority {
    /// A terminal when there is one; otherwise the chat, which asks the user
    /// and runs the command on their answer. Where no host reports answers
    /// the request stays pending: nothing is approved without one.
    fn open(
        store: &SqliteRunStore,
        clock: &dyn Clock,
        cwd: &Path,
        run: Option<&str>,
        working_tree: &dyn Fn(&Path) -> Option<String>,
    ) -> Result<Self> {
        let terminal = TerminalOperator;
        if terminal.require_available().is_ok() {
            return Ok(Self::Terminal(terminal));
        }
        let requests = if store.exists() {
            store.read()?.chat_approvals()?
        } else {
            Vec::new()
        };
        let checkout = git::GitRepositories
            .locate(cwd)
            .map(|located| located.root)
            .unwrap_or_else(|| cwd.to_path_buf());
        Ok(Self::Chat(ChatOperator::new(
            requests,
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
    authorized_at(store, clock, run, git::snapshot_working_tree, act)
}

/// [`authorized`] with the tree an approval binds to given: a command that
/// writes the project's home binds to the project's own tree, so one write
/// does not void the approvals of the next.
pub fn authorized_at<T>(
    store: &SqliteRunStore,
    clock: &dyn Clock,
    run: Option<&str>,
    working_tree: fn(&Path) -> Result<String>,
    act: impl FnOnce(&dyn Operator) -> Result<T>,
) -> Result<T> {
    let cwd = std::env::current_dir()?;
    let authority = Authority::open(store, clock, &cwd, run, &|directory| {
        working_tree(directory).ok()
    })?;
    let outcome = act(&confirming::Listed::new(confirming::current(), &authority));
    authority.settle(store, clock)?;
    outcome
}
