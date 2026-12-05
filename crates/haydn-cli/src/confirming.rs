//! The commands that ask the user to confirm (ADR 0083): the one list the
//! `--help` of each command and the command reference
//! (`plugin/references/cli.md`) are checked against. The agent runs each
//! of them; the user answers in the chat, or at a terminal.

use std::sync::OnceLock;

use clap::Command;
use haydn_core::Result;
use haydn_core::coordinator::ports::{Choice, Operator};

/// The commands whose action needs the user's confirmation, as clap names
/// them. A command that confirms only in some forms (an attested review, `notes add --over-budget`, a `check` that finds
/// legacy policy files the home lacks)
/// is here too.
pub const COMMANDS: &[&str] = &[
    "approve",
    "check",
    "checkpoint continue",
    "checkpoint step",
    "checkpoint withdraw",
    "criterion attest",
    "criterion drop",
    "criterion waive",
    "decide",
    "deliver",
    "dispose-finding defer",
    "dispose-finding refute",
    "evaluate prepare",
    "evaluate record",
    "external approve",
    "external approve-group",
    "gates approve",
    "gates propose",
    "home import",
    "interrogate record",
    "interrogate verdict",
    "notes add",
    "publish admit",
    "quarantine",
    "reflect apply",
    "revise-policy",
    "revise-scope",
    "revise-task",
    "run archive",
    "runs prune",
    "setup runner",
    "text propose",
    "transfer export",
    "transfer import",
];

static RUNNING: OnceLock<String> = OnceLock::new();

/// Name the command this process runs, from the leaf of what clap parsed,
/// such as `setup runner`.
pub fn running(matches: &clap::ArgMatches) {
    let mut words = Vec::new();
    let mut at = matches;
    while let Some((name, next)) = at.subcommand() {
        words.push(name);
        at = next;
    }
    let _ = RUNNING.set(words.join(" "));
}

/// The command this process runs, once [`running`] has named it.
pub fn current() -> &'static str {
    RUNNING.get().map_or("", String::as_str)
}

/// An operator that confirms only for a command of [`COMMANDS`]. Every
/// confirmation of a command goes through one, so a command that asks the
/// user but is missing from the list cannot confirm at all: it fails the
/// first time anyone runs it, until the list (and the reference that is
/// checked against it) names it.
pub struct Listed<'a> {
    list: &'a [&'a str],
    command: &'a str,
    inner: &'a dyn Operator,
}

impl<'a> Listed<'a> {
    pub fn new(command: &'a str, inner: &'a dyn Operator) -> Self {
        Self::among(COMMANDS, command, inner)
    }

    fn among(list: &'a [&'a str], command: &'a str, inner: &'a dyn Operator) -> Self {
        Self {
            list,
            command,
            inner,
        }
    }

    fn require_listed(&self) -> Result<()> {
        if self.list.contains(&self.command) {
            return Ok(());
        }
        Err(format!(
            "`haydn {}` asks for the user's confirmation but is not in COMMANDS of crates/haydn-cli/src/confirming.rs, so it cannot ask; add it there and to the table of plugin/references/cli.md",
            self.command
        )
        .into())
    }
}

impl Operator for Listed<'_> {
    fn require_available(&self) -> Result<()> {
        self.inner.require_available()
    }

    fn confirm(&self, presentation: &str, word: &str) -> Result<bool> {
        self.require_listed()?;
        self.inner.confirm(presentation, word)
    }

    fn choose(&self, heading: &str, items: &[Choice]) -> Result<Vec<Option<bool>>> {
        self.require_listed()?;
        self.inner.choose(heading, items)
    }
}

/// What each of them says at the end of its `--help`.
const HELP: &str = "Needs the user's confirmation. Run it yourself: where the host reports the user's answers it refuses with a request to put to the user in the chat, and the same command runs once they approve.";

/// `command` with the note on each command of [`COMMANDS`].
pub fn mark(mut command: Command) -> Command {
    for path in COMMANDS {
        let words: Vec<&str> = path.split(' ').collect();
        command = mark_at(command, &words);
    }
    command
}

fn mark_at(command: Command, words: &[&str]) -> Command {
    match words {
        [] => command.after_help(HELP),
        [name, rest @ ..] => command.mut_subcommand(*name, |sub| mark_at(sub, rest)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory as _;

    /// The command tree is deep, and a test thread's stack is small.
    fn on_a_big_stack(test: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(test)
            .unwrap()
            .join()
            .unwrap();
    }

    fn tree() -> Command {
        mark(crate::Cli::command())
    }

    fn find<'a>(command: &'a Command, path: &str) -> Option<&'a Command> {
        path.split(' ')
            .try_fold(command, |command, word| command.find_subcommand(word))
    }

    struct Yes;

    impl Operator for Yes {
        fn require_available(&self) -> Result<()> {
            Ok(())
        }
        fn confirm(&self, _: &str, _: &str) -> Result<bool> {
            Ok(true)
        }
        fn choose(&self, _: &str, items: &[Choice]) -> Result<Vec<Option<bool>>> {
            Ok(items.iter().map(|_| Some(true)).collect())
        }
    }

    #[test]
    fn a_command_missing_from_the_list_cannot_ask_and_a_listed_one_can() {
        let items = [Choice {
            label: "a".into(),
            text: "b".into(),
        }];
        for (at, path) in COMMANDS.iter().enumerate() {
            let listed = Listed::new(path, &Yes);
            assert!(listed.confirm("go", "go").unwrap(), "{path}");
            assert!(listed.choose("go", &items).is_ok(), "{path}");
            // The same command with its entry removed from the list.
            let mut without = COMMANDS.to_vec();
            without.remove(at);
            let unlisted = Listed::among(&without, path, &Yes);
            let error = unlisted.confirm("go", "go").unwrap_err().to_string();
            assert!(error.contains("confirming.rs"), "{error}");
            assert!(unlisted.choose("go", &items).is_err(), "{path}");
        }
        assert!(Listed::new("", &Yes).confirm("go", "go").is_err());
    }

    #[test]
    fn every_listed_command_exists_and_says_it_needs_the_user() {
        on_a_big_stack(listed_commands_exist);
    }

    fn listed_commands_exist() {
        let tree = tree();
        for path in COMMANDS {
            let command = find(&tree, path).unwrap_or_else(|| panic!("{path} is not a command"));
            assert!(!command.has_subcommands(), "{path} is a group");
            assert_eq!(
                command.get_after_help().map(ToString::to_string).as_deref(),
                Some(HELP),
                "{path}"
            );
        }
    }

    /// The commands the reference's table names: the words of each code
    /// span in its command column that lead to a command.
    fn documented() -> Vec<String> {
        let text = include_str!("../../../plugin/references/cli.md");
        let section = text
            .split("\n## ")
            .find(|part| part.starts_with("Commands the user confirms"))
            .expect("cli.md has the section `Commands the user confirms`");
        let table = section
            .lines()
            .filter(|line| line.starts_with("| ") && line.contains('`'));
        let tree = tree();
        let mut found = Vec::new();
        for row in table {
            let cell = row.split('|').nth(2).unwrap_or_default();
            for span in cell.split('`').skip(1).step_by(2) {
                let mut path = String::new();
                for word in span.split(' ') {
                    let next = if path.is_empty() {
                        word.to_owned()
                    } else {
                        format!("{path} {word}")
                    };
                    match find(&tree, &next) {
                        Some(_) => path = next,
                        None => break,
                    }
                }
                // A span of options, such as `--file FILE`, names none.
                if !path.is_empty() {
                    found.push(path);
                }
            }
        }
        found
    }

    #[test]
    fn the_reference_lists_exactly_these_commands() {
        on_a_big_stack(reference_lists_them);
    }

    fn reference_lists_them() {
        let documented = documented();
        let tree = tree();
        for path in COMMANDS {
            let covered = documented.iter().any(|doc| {
                doc == path
                    || (find(&tree, doc).is_some_and(Command::has_subcommands)
                        && path.starts_with(&format!("{doc} ")))
            });
            assert!(covered, "cli.md does not list `{path}`");
        }
        for doc in &documented {
            let listed = COMMANDS
                .iter()
                .any(|path| path == doc || path.starts_with(&format!("{doc} ")));
            assert!(
                listed,
                "cli.md lists `{doc}`, which asks for no confirmation"
            );
        }
    }
}
