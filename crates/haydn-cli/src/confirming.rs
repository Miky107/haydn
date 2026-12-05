//! The commands that ask the user to confirm (ADR 0083): the one list the
//! `--help` of each command and the command reference
//! (`plugin/references/cli.md`) are checked against. The agent runs each
//! of them; the user answers in the chat, or at a terminal.

use clap::Command;

/// The commands whose action needs the user's confirmation, as clap names
/// them. A command that confirms only in some forms (an attested review)
/// is here too.
pub const COMMANDS: &[&str] = &[
    "approve",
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
