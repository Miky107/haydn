//! A command that does not exist, named by the intent behind it.
//!
//! clap suggests the nearest spelling, which for `verifier list` is `preview`.
//! An agent that types a word like that means one of the few things below,
//! and each one is a command that exists (a test walks the command tree).

use clap::CommandFactory;
use clap::error::{ContextKind, ContextValue, ErrorKind};

struct Hint {
    /// The command the word follows; none for the top level.
    parent: Option<&'static str>,
    words: &'static [&'static str],
    /// The command that does it.
    target: &'static [&'static str],
    what: &'static str,
}

const HINTS: &[Hint] = &[
    Hint {
        parent: None,
        words: &["verifier", "verifiers", "list-verifiers"],
        target: &["status"],
        what: "lists the run's verifiers",
    },
    Hint {
        parent: Some("run"),
        words: &["close", "end", "finish", "complete", "done", "stop"],
        target: &["run", "archive"],
        what: "closes a settled run",
    },
    Hint {
        parent: None,
        words: &["close", "finish", "done"],
        target: &["run", "archive"],
        what: "closes a settled run",
    },
    Hint {
        parent: None,
        words: &["open", "begin", "init", "new"],
        target: &["start"],
        what: "opens a run for this checkout",
    },
    Hint {
        parent: None,
        words: &["list", "ls"],
        target: &["runs"],
        what: "lists the runs a store holds (`haydn status` shows this checkout's run)",
    },
];

/// The line that says which command does what `word` asked for, when
/// `word` follows `parent`.
fn tip(parent: Option<&str>, word: &str) -> Option<String> {
    HINTS
        .iter()
        .find(|hint| hint.parent == parent && hint.words.contains(&word))
        .map(|hint| format!("`haydn {}` {}", hint.target.join(" "), hint.what))
}

/// The top-level command named before the unknown `word`, when there is one.
fn parent_of<'a>(arguments: &'a [String], word: &str, root: &clap::Command) -> Option<&'a str> {
    let at = arguments.iter().position(|argument| argument == word)?;
    arguments[..at]
        .iter()
        .rev()
        .map(String::as_str)
        .find(|argument| root.find_subcommand(argument).is_some())
}

/// Print `error` and exit as clap does; an unknown subcommand with a known
/// intent says what to run instead of clap's nearest spelling.
pub fn exit(error: clap::Error, arguments: &[String]) -> ! {
    if error.kind() == ErrorKind::InvalidSubcommand
        && let Some(ContextValue::String(word)) = error.get(ContextKind::InvalidSubcommand)
        && let Some(tip) = tip(parent_of(arguments, word, &crate::Cli::command()), word)
    {
        let usage = match error.get(ContextKind::Usage) {
            Some(ContextValue::StyledStr(usage)) => format!("\n\n{usage}"),
            _ => String::new(),
        };
        eprintln!(
            "error: unrecognized subcommand '{word}'\n\n  tip: {tip}{usage}\n\nFor more information, try '--help'."
        );
        std::process::exit(2);
    }
    error.exit()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The command tree is large enough that a test thread's stack is not.
    fn with_root(check: impl FnOnce(&clap::Command) + Send) {
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(64 << 20)
                .spawn_scoped(scope, || check(&crate::Cli::command()))
                .expect("a thread")
                .join()
                .expect("the check passes");
        });
    }

    #[test]
    fn every_hint_names_a_command_that_exists() {
        with_root(|root| {
            for hint in HINTS {
                let mut command = root;
                for step in hint.target {
                    command = command.find_subcommand(step).unwrap_or_else(|| {
                        panic!("`haydn {}` does not exist", hint.target.join(" "))
                    });
                }
                if let Some(parent) = hint.parent {
                    assert!(root.find_subcommand(parent).is_some(), "{parent}");
                }
            }
        });
    }

    #[test]
    fn the_intents_agents_typed_map_to_their_commands() {
        assert_eq!(
            tip(None, "verifier").as_deref(),
            Some("`haydn status` lists the run's verifiers")
        );
        assert_eq!(
            tip(Some("run"), "close").as_deref(),
            Some("`haydn run archive` closes a settled run")
        );
        assert_eq!(tip(Some("run"), "archive"), None);
    }

    #[test]
    fn the_parent_is_the_command_named_before_the_unknown_word() {
        with_root(|root| {
            let arguments = |line: &str| line.split(' ').map(str::to_owned).collect::<Vec<_>>();
            let parent =
                |line: &str, word| parent_of(&arguments(line), word, root).map(str::to_owned);
            assert_eq!(parent("haydn run close", "close").as_deref(), Some("run"));
            assert_eq!(
                parent("haydn --full run --store x close", "close").as_deref(),
                Some("run")
            );
            assert_eq!(parent("haydn verifier list", "verifier"), None);
        });
    }
}
