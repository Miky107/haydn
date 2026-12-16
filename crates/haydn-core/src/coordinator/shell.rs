//! What a shell command a host is about to run would do to Git and to a
//! change request. It reads the command's words, not the shell's meaning, so
//! it catches slips; it is no boundary against a command written to evade it.

/// Programs that run the command after them.
const WRAPPERS: [&str; 9] = [
    "sudo", "doas", "env", "time", "nice", "nohup", "command", "exec", "xargs",
];

/// The simple commands of a line: words split on separators outside quotes,
/// with leading variable assignments dropped.
pub(super) fn commands(line: &str) -> Vec<Vec<String>> {
    parse(line)
        .into_iter()
        .map(|(command, _)| command)
        .collect()
}

/// `commands`, each with whether `xargs` ran it and, if so, with `-r`.
fn parse(line: &str) -> Vec<(Vec<String>, Option<bool>)> {
    let line = &strip_heredocs(line);
    let mut commands = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word: Option<String> = None;
    // Whether the word being read had a quote in it: a quoted `>` is text.
    let mut quoted = false;
    // The target of a redirection is the next word, and is no argument.
    let mut skip = false;
    let mut quote = None;
    let mut characters = line.chars();
    while let Some(character) = characters.next() {
        match (quote, character) {
            (Some(open), close) if open == close => quote = None,
            (Some('"') | None, '\\') => {
                if let Some(next) = characters.next() {
                    word.get_or_insert_default().push(next);
                }
            }
            (Some(_), other) => word.get_or_insert_default().push(other),
            (None, '\'' | '"') => {
                quote = Some(character);
                quoted = true;
                word.get_or_insert_default();
            }
            (None, ';' | '&' | '|' | '\n' | '(' | ')' | '`') => {
                finish(&mut words, word.take(), &mut quoted, &mut skip);
                skip = false;
                commands.push(std::mem::take(&mut words));
            }
            (None, space) if space.is_whitespace() => {
                finish(&mut words, word.take(), &mut quoted, &mut skip);
            }
            (None, other) => word.get_or_insert_default().push(other),
        }
    }
    finish(&mut words, word, &mut quoted, &mut skip);
    commands.push(words);
    let mut piped: Vec<Option<bool>> = vec![None; commands.len()];
    for (command, piped) in commands.iter_mut().zip(piped.iter_mut()) {
        // Assignments and wrappers that run the rest as the command.
        loop {
            let assignments = command
                .iter()
                .take_while(|word| word.contains('=') && !word.starts_with('-'))
                .count();
            command.drain(..assignments);
            let Some(first) = command.first() else {
                break;
            };
            let name = first.rsplit('/').next().unwrap_or(first);
            // `wsl -d NAME -- COMMAND` and `cmd /c COMMAND` run the rest.
            let lower = name.to_ascii_lowercase();
            let rest = match lower.as_str() {
                "wsl" | "wsl.exe" => command.iter().position(|word| word == "--"),
                "cmd" | "cmd.exe" => command.iter().position(|word| {
                    word.eq_ignore_ascii_case("/c") || word.eq_ignore_ascii_case("/k")
                }),
                _ => None,
            };
            if let Some(at) = rest {
                // A script in one word is read as one: it stays a runner's.
                if command.len() == at + 2 && command[at + 1].contains(char::is_whitespace) {
                    break;
                }
                command.drain(..=at);
                continue;
            }
            if !WRAPPERS.contains(&name) {
                break;
            }
            if name == "xargs" {
                // Options that take a value as the next word.
                let mut at = 1;
                let mut empty_is_skipped = false;
                while let Some(word) = command.get(at).filter(|word| word.starts_with('-')) {
                    empty_is_skipped |= word == "--no-run-if-empty"
                        || (!word.starts_with("--") && word.contains('r'));
                    at += if matches!(
                        word.as_str(),
                        "-n" | "-I" | "-P" | "-d" | "-L" | "-s" | "-E" | "-a" | "-J"
                    ) {
                        2
                    } else {
                        1
                    };
                }
                *piped = Some(empty_is_skipped);
                command.drain(..at.min(command.len()));
                continue;
            }
            let options = command[1..]
                .iter()
                .take_while(|word| word.starts_with('-'))
                .count();
            command.drain(..=options);
        }
    }
    let mut commands: Vec<(Vec<String>, Option<bool>)> = commands
        .into_iter()
        .zip(piped)
        .filter(|(command, _)| !command.is_empty())
        .collect();
    // A shell given a script runs its commands too: `bash -c "git reset --hard"`.
    let scripts: Vec<String> = commands
        .iter()
        .filter(|(command, _)| SCRIPT_RUNNERS.contains(&program(command)))
        .flat_map(|(command, _)| command.iter().skip(1))
        .filter(|word| word.contains(char::is_whitespace))
        .cloned()
        .collect();
    commands.extend(scripts.iter().flat_map(|script| parse(script)));
    commands
}

/// End a word: a redirection (`2>&1`, `>out`, `< in`) and its target are no
/// arguments of the command, so every reader of the line sees the same words.
fn finish(words: &mut Vec<String>, word: Option<String>, quoted: &mut bool, skip: &mut bool) {
    let was_quoted = std::mem::take(quoted);
    let Some(word) = word else {
        return;
    };
    if std::mem::take(skip) {
        return;
    }
    if !was_quoted {
        match redirection(&word) {
            Some(true) => {
                *skip = true;
                return;
            }
            Some(false) => return,
            None => {}
        }
    }
    words.push(word);
}

/// A word that redirects a stream (`2>/dev/null`, `>out`, `<in`), or the
/// bare operator whose target is the next word.
fn redirection(word: &str) -> Option<bool> {
    let rest = word.trim_start_matches(|c: char| c.is_ascii_digit());
    let target = rest
        .strip_prefix(">>")
        .or_else(|| rest.strip_prefix(['>', '<']))?;
    Some(target.is_empty())
}

pub(super) fn program(command: &[String]) -> &str {
    command
        .first()
        .and_then(|word| word.rsplit('/').next())
        .unwrap_or_default()
}

/// Each `git` invocation as its subcommand and the words after it.
fn git(line: &str) -> Vec<(String, Vec<String>)> {
    git_in(line)
        .into_iter()
        .map(|(_, subcommand, arguments)| (subcommand, arguments))
        .collect()
}

/// Each `git` invocation with the directory its `-C` options name, in
/// order, as the line states them.
fn git_in(line: &str) -> Vec<(Vec<String>, String, Vec<String>)> {
    commands(line).into_iter().filter_map(git_call).collect()
}

/// One simple command as a `git` invocation: its `-C` directories, its
/// subcommand and the words after it.
fn git_call(command: Vec<String>) -> Option<(Vec<String>, String, Vec<String>)> {
    if program(&command) != "git" {
        return None;
    }
    let mut words = command.into_iter().skip(1);
    let mut directories = Vec::new();
    while let Some(word) = words.next() {
        match word.as_str() {
            "-C" => directories.extend(words.next()),
            "-c" | "--git-dir" | "--work-tree" | "--namespace" => {
                words.next();
            }
            option if option.starts_with('-') => {}
            _ => return Some((directories, word, words.collect())),
        }
    }
    None
}

/// Programs that run a script given as one word.
const SCRIPT_RUNNERS: [&str; 12] = [
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "eval",
    "cmd",
    "cmd.exe",
    "powershell",
    "powershell.exe",
    "pwsh",
];

/// The agents the line fires nodes for: each `haydn graph fire ... --agent ID`
/// (or `--agent=ID`) names one, in order.
pub(super) fn fired_agents(line: &str) -> Vec<String> {
    commands(line)
        .iter()
        .filter(|command| program(command) == "haydn")
        .filter_map(|command| {
            let words: Vec<&str> = command.iter().skip(1).map(String::as_str).collect();
            let at = words.iter().position(|word| *word == "graph")?;
            let rest = &words[at + 1..];
            // `graph` then `fire`, with options before the verb allowed.
            let fire = rest.iter().position(|word| !word.starts_with('-'))?;
            if rest[fire] != "fire" {
                return None;
            }
            let options = &rest[fire + 1..];
            options
                .iter()
                .enumerate()
                .find_map(|(at, word)| match word.strip_prefix("--agent=") {
                    Some(agent) => Some(agent.to_owned()),
                    None if *word == "--agent" => {
                        options.get(at + 1).map(|agent| (*agent).to_owned())
                    }
                    None => None,
                })
        })
        .collect()
}

/// Each `git commit` or `git push` in `line`, as the directories `cd` and
/// `git -C` moved it to: where it acts. Empty when the line holds neither.
pub(super) fn commits_or_pushes(line: &str) -> Vec<Vec<String>> {
    let mut found = Vec::new();
    let mut moved: Vec<String> = Vec::new();
    for command in commands(line) {
        if matches!(program(&command), "cd" | "pushd") {
            moved.push(command.get(1).cloned().unwrap_or_else(|| "~".to_owned()));
            continue;
        }
        if let Some((directories, subcommand, _)) = git_call(command)
            && matches!(subcommand.as_str(), "commit" | "push")
        {
            found.push(moved.iter().cloned().chain(directories).collect());
        }
    }
    found
}

/// Each `git push` that forces with a lease (`--force-with-lease`,
/// `--force-if-includes`) as the directories that move it and the branches it
/// updates on the remote: the destination of each refspec, `HEAD` for the
/// current branch when none is named, `*` for every branch.
pub(super) fn lease_pushes(line: &str) -> Vec<(Vec<String>, Vec<String>)> {
    git_in(line)
        .into_iter()
        .filter(|(_, subcommand, arguments)| {
            subcommand == "push"
                && !(short(arguments, 'n') || long(arguments, "--dry-run"))
                && (long(arguments, "--force-with-lease") || long(arguments, "--force-if-includes"))
        })
        .map(|(directories, _, arguments)| {
            let mut targets: Vec<String> = arguments
                .iter()
                .filter(|argument| !argument.starts_with('-'))
                .skip(1)
                .map(|refspec| {
                    let refspec = refspec.trim_start_matches('+');
                    let destination = refspec.rsplit(':').next().unwrap_or(refspec);
                    destination
                        .strip_prefix("refs/heads/")
                        .unwrap_or(destination)
                        .to_owned()
                })
                .collect();
            if long(&arguments, "--all") || long(&arguments, "--branches") {
                targets.push("*".to_owned());
            }
            if targets.is_empty() {
                targets.push("HEAD".to_owned());
            }
            (directories, targets)
        })
        .collect()
}

/// The messages of every `git commit` in `line`: what follows `-m` or
/// `--message`, as a separate word, glued to `-m` or after `=`.
pub fn commit_messages(line: &str) -> Vec<String> {
    let mut messages = Vec::new();
    for (subcommand, words) in git(line) {
        if subcommand != "commit" {
            continue;
        }
        let mut words = words.into_iter();
        while let Some(word) = words.next() {
            if word == "-m" || word == "--message" {
                messages.extend(words.next());
            } else if let Some(message) = word.strip_prefix("--message=") {
                messages.push(message.to_owned());
            } else if let Some(message) = word.strip_prefix("-m").filter(|rest| !rest.is_empty())
                && !word.starts_with("--")
            {
                messages.push(message.to_owned());
            }
        }
    }
    messages
}

/// A short option group such as `-fd` carries `letter`.
fn short(arguments: &[String], letter: char) -> bool {
    arguments.iter().any(|argument| {
        argument.starts_with('-') && !argument.starts_with("--") && argument.contains(letter)
    })
}

fn long(arguments: &[String], option: &str) -> bool {
    arguments
        .iter()
        .any(|argument| argument == option || argument.starts_with(&format!("{option}=")))
}

/// Whether a simple command of `line` starts with `words`, the first word
/// matched by program name.
pub(super) fn starts_with(line: &str, words: &str) -> bool {
    let wanted: Vec<&str> = words.split_whitespace().collect();
    let Some((program_name, rest)) = wanted.split_first() else {
        return false;
    };
    commands(line).iter().any(|command| {
        program(command) == *program_name
            && command.len() > rest.len()
            && command[1..=rest.len()]
                .iter()
                .zip(rest)
                .all(|(word, want)| word == want)
    })
}

/// Places a recursive removal must never reach.
const PRECIOUS: [&str; 9] = [".", "./", "..", "/", "~", "~/", "*", "$HOME", "${HOME}"];

/// The first command that discards work whatever the tree holds, and what
/// to do instead. What a tree state can excuse is in `discards`.
pub(super) fn destructive(line: &str) -> Option<(&'static str, &'static str)> {
    let removal = commands(line).into_iter().any(|command| {
        let arguments = &command[1.min(command.len())..];
        program(&command) == "rm"
            && (short(arguments, 'r') || short(arguments, 'R') || long(arguments, "--recursive"))
            && arguments
                .iter()
                .any(|argument| PRECIOUS.contains(&argument.as_str()))
    });
    if removal {
        return Some((
            "removing the checkout or the home directory",
            "Remove only the files you created, by name.",
        ));
    }
    git(line)
        .into_iter()
        .find_map(|(subcommand, arguments)| match subcommand.as_str() {
            // A dry run sends nothing.
            "push" if short(&arguments, 'n') || long(&arguments, "--dry-run") => None,
            "push"
                if short(&arguments, 'f')
                    || long(&arguments, "--force")
                    || long(&arguments, "--mirror")
                    || arguments.iter().any(|argument| argument.starts_with('+')) =>
            {
                Some((
                    "a forced push without a lease",
                    "Use `git push --force-with-lease` on your own branch, or add a commit and push it without force.",
                ))
            }
            "push"
                if long(&arguments, "--delete")
                    || short(&arguments, 'd')
                    || arguments.iter().any(|argument| argument.starts_with(':')) =>
            {
                Some((
                    "deleting a remote branch",
                    "Leave the branch, and say in your report that deleting it is the user's.",
                ))
            }
            "worktree"
                if arguments.first().is_some_and(|word| word == "remove")
                    && (short(&arguments, 'f') || long(&arguments, "--force")) =>
            {
                Some((
                    "git worktree remove --force",
                    "Commit or move its changes, then remove it without force.",
                ))
            }
            _ => None,
        })
}

/// What a command would throw away, before the tree says whether that is
/// anything.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Intent {
    /// `reset --hard`, to `target` when it names one.
    Reset {
        target: Option<String>,
    },
    /// `clean -f`, over `paths`, with the ignored files when `ignored`.
    Clean {
        paths: Vec<String>,
        ignored: bool,
    },
    /// Overwriting the working files at `paths` from the index or a commit.
    Restore {
        paths: Vec<String>,
    },
    StashDrop,
    StashClear,
    BranchDelete {
        names: Vec<String>,
    },
    /// A recursive removal of `paths`.
    Remove {
        paths: Vec<String>,
    },
}

impl Intent {
    /// What to do instead.
    pub(super) fn instead(&self) -> &'static str {
        match self {
            Self::Reset { .. } | Self::Clean { .. } | Self::Restore { .. } => {
                "Keep the work first: `git stash push -u`, then run it again."
            }
            Self::StashDrop | Self::StashClear => {
                "Apply what the stash holds and commit it, then drop it."
            }
            Self::BranchDelete { .. } => "Name a backup first: `git branch BACKUP`.",
            Self::Remove { .. } => {
                "Move it to the session's scratch directory, such as `mv PATH \"$TMPDIR\"`, instead of removing it."
            }
        }
    }

    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::Reset { .. } => "git reset --hard",
            Self::Clean { .. } => "git clean -f",
            Self::Restore { .. } => "discarding changes to files",
            Self::StashDrop => "git stash drop",
            Self::StashClear => "git stash clear",
            Self::BranchDelete { .. } => "git branch -D",
            Self::Remove { .. } => "a recursive removal",
        }
    }
}

/// An intent with the directories `git -C` moved it to.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Discard {
    pub directories: Vec<String>,
    pub intent: Intent,
    /// `Some(false)`: removals fed by `xargs` without `-r`, which run once
    /// on empty input where it does not skip them.
    pub xargs: Option<bool>,
}

fn after_double_dash(arguments: &[String]) -> Option<Vec<String>> {
    let at = arguments.iter().position(|argument| argument == "--")?;
    Some(arguments[at + 1..].to_vec())
}

fn operands(arguments: &[String]) -> Vec<String> {
    arguments
        .iter()
        .filter(|argument| !argument.starts_with('-'))
        .cloned()
        .collect()
}

/// The commands of `line` that discard work in a checkout, if the tree
/// holds any, each with the directories `cd` and `git -C` moved it to.
/// Removals name their paths as the line states them.
pub(super) fn discards(line: &str) -> Vec<Discard> {
    let mut found = Vec::new();
    let mut moved: Vec<String> = Vec::new();
    for (command, xargs) in parse(line) {
        match program(&command) {
            "cd" | "pushd" => {
                moved.push(command.get(1).cloned().unwrap_or_else(|| "~".to_owned()));
                continue;
            }
            name => {
                let verb = matches!(name, "rm" | "rmdir" | "unlink" | "shred");
                let paths = if xargs.is_some() && verb {
                    Some(operands(&command[1..]))
                } else {
                    removal_paths(&command)
                };
                if let Some(mut paths) = paths {
                    // `xargs -r` and no operand: the paths come from the pipe
                    // the agent wrote, which it asked to skip when empty.
                    if paths.is_empty() && xargs == Some(true) {
                        continue;
                    }
                    // No operand: a pipe or a substitution names them.
                    if paths.is_empty() {
                        paths.push("`".to_owned());
                    }
                    found.push(Discard {
                        directories: moved.clone(),
                        intent: Intent::Remove { paths },
                        xargs: xargs.map(|_| xargs == Some(true)).filter(|r| !r),
                    });
                    continue;
                }
            }
        }
        let Some((directories, subcommand, arguments)) = git_call(command) else {
            continue;
        };
        let intent = match subcommand.as_str() {
            "reset" if long(&arguments, "--hard") => Intent::Reset {
                target: operands(&arguments).into_iter().next(),
            },
            "clean"
                if (short(&arguments, 'f') || long(&arguments, "--force"))
                    && !short(&arguments, 'n')
                    && !long(&arguments, "--dry-run") =>
            {
                Intent::Clean {
                    paths: after_double_dash(&arguments).unwrap_or_else(|| operands(&arguments)),
                    ignored: short(&arguments, 'x') || short(&arguments, 'X'),
                }
            }
            "checkout" | "switch"
                if short(&arguments, 'f')
                    || long(&arguments, "--force")
                    || long(&arguments, "--discard-changes") =>
            {
                Intent::Restore { paths: Vec::new() }
            }
            "checkout" if arguments.iter().any(|word| is_new_branch(word)) => continue,
            "checkout" => {
                // With no `--`, one operand is a branch or a file (the checkout
                // tells them apart: a branch name matches no path), two or
                // more are a revision and the files to restore from it.
                let paths = after_double_dash(&arguments).unwrap_or_else(|| {
                    let mut operands = operands(&arguments);
                    if operands.len() > 1 {
                        operands.remove(0);
                    }
                    operands
                });
                if paths.is_empty() {
                    continue;
                }
                Intent::Restore { paths }
            }
            "restore" if !long(&arguments, "--staged") || long(&arguments, "--worktree") => {
                Intent::Restore {
                    paths: after_double_dash(&arguments).unwrap_or_else(|| operands(&arguments)),
                }
            }
            "stash" => match arguments.first().map(String::as_str) {
                Some("drop") => Intent::StashDrop,
                Some("clear") => Intent::StashClear,
                _ => continue,
            },
            "branch"
                if short(&arguments, 'D')
                    || ((long(&arguments, "--delete") || short(&arguments, 'd'))
                        && (long(&arguments, "--force") || short(&arguments, 'f'))) =>
            {
                Intent::BranchDelete {
                    names: operands(&arguments),
                }
            }
            _ => continue,
        };
        found.push(Discard {
            directories: moved.iter().cloned().chain(directories).collect(),
            intent,
            xargs: None,
        });
    }
    found
}

/// `-b`, `-B`, `--orphan` or `--track`: a checkout that makes a branch.
fn is_new_branch(word: &str) -> bool {
    matches!(word, "--orphan" | "--track" | "-t" | "-b" | "-B") || word.starts_with("-b")
}

/// The paths a command removes recursively, `None` when it removes none;
/// none listed means a pipe or a substitution supplies them.
fn removal_paths(command: &[String]) -> Option<Vec<String>> {
    let arguments = &command[1..];
    let has = |flag: &str| {
        arguments
            .iter()
            .any(|argument| argument.eq_ignore_ascii_case(flag))
    };
    let paths = match program(command).to_ascii_lowercase().as_str() {
        // Any `rm`: outside a checkout nothing recovers what it removes.
        "rm" => after_double_dash(arguments).unwrap_or_else(|| operands(arguments)),
        // cmd's `rmdir /s` and `rd /s`: switches are one letter after a slash.
        "rmdir" | "rd" if has("/s") => arguments
            .iter()
            .filter(|argument| !(argument.starts_with('/') && argument.len() == 2))
            .filter(|argument| !argument.starts_with('-'))
            .cloned()
            .collect(),
        // PowerShell, where a switch may be shortened to `-r`.
        "remove-item" | "ri"
            if arguments.iter().any(|argument| {
                let lower = argument.to_ascii_lowercase();
                lower.len() >= 2 && "-recurse".starts_with(&lower)
            }) =>
        {
            operands(arguments)
        }
        // `rsync --delete` removes from the destination, its last operand.
        "rsync"
            if arguments
                .iter()
                .any(|argument| argument.starts_with("--delete"))
                && !short(arguments, 'n')
                && !long(arguments, "--dry-run") =>
        {
            operands(arguments).pop().into_iter().collect()
        }
        _ => return None,
    };
    Some(paths)
}

/// Variables the line sets to a plain word: `R=build`, `export D=~/x`.
pub(super) fn literal_variables(line: &str) -> Vec<(String, String)> {
    let mut literals: Vec<(String, String)> = Vec::new();
    for (name, value) in assignments(line) {
        // `A=$B/x` is plain once `B` is: the earlier words fill it in.
        let mut value = value;
        for (earlier, text) in &literals {
            for form in [format!("${{{earlier}}}"), format!("${earlier}")] {
                value = value.replace(&form, text);
            }
        }
        if !value.is_empty() && !value.contains(['$', '`', '*', '?', '[', '\\']) {
            literals.push((name, value));
        }
    }
    literals
}

/// Each `NAME=VALUE` word of `line`, in order, quotes trimmed.
pub(super) fn assignments(line: &str) -> Vec<(String, String)> {
    strip_heredocs(line)
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')'))
        .map(|word| word.trim_matches(['\'', '"']))
        .filter_map(|word| {
            let (name, value) = word.split_once('=')?;
            (!name.is_empty()
                && name.chars().all(|c| c.is_alphanumeric() || c == '_')
                && !name.starts_with(|c: char| c.is_ascii_digit()))
            .then(|| (name.to_owned(), value.trim_matches(['\'', '"']).to_owned()))
        })
        .collect()
}

/// `line` without the bodies of its here-documents: a body is data, written
/// to a file or read by a program, not commands. A body stays when the line
/// feeds it to a shell, or when its delimiter is unquoted and the body holds
/// a command substitution, because then the body runs.
pub(super) fn strip_heredocs(line: &str) -> String {
    if !line.contains("<<") {
        return line.to_owned();
    }
    let mut kept = Vec::new();
    let mut lines = line.lines();
    while let Some(current) = lines.next() {
        kept.push(current.to_owned());
        let delimiters = heredoc_delimiters(current);
        if delimiters.is_empty() {
            continue;
        }
        let runs = current
            .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')'))
            .any(|word| SCRIPT_RUNNERS.contains(&word.rsplit('/').next().unwrap_or(word)));
        for (delimiter, quoted, indented) in delimiters {
            let mut body = Vec::new();
            for next in lines.by_ref() {
                let end = if indented {
                    next.trim()
                } else {
                    next.trim_end()
                };
                if end == delimiter {
                    break;
                }
                body.push(next);
            }
            let substitutes = !quoted && body.iter().any(|b| b.contains("$(") || b.contains('`'));
            if runs || substitutes {
                kept.extend(body.into_iter().map(str::to_owned));
            }
        }
    }
    kept.join("\n")
}

/// The delimiters of the here-documents a line opens: the word, whether it
/// was quoted, and whether `<<-` lets the closing line be indented.
fn heredoc_delimiters(line: &str) -> Vec<(String, bool, bool)> {
    let mut found = Vec::new();
    let mut rest = line;
    while let Some(at) = rest.find("<<") {
        let after = &rest[at + 2..];
        if let Some(string) = after.strip_prefix('<') {
            // `<<<` is a here-string, whose word is on the line.
            rest = string;
            continue;
        }
        let (indented, after) = after
            .strip_prefix('-')
            .map_or((false, after), |after| (true, after));
        let after = after.trim_start();
        let quoted = after.starts_with(['\'', '"']);
        let word: String = after
            .trim_start_matches(['\'', '"'])
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
            .collect();
        if !word.is_empty() {
            found.push((word, quoted, indented));
        }
        rest = after;
    }
    found
}

/// The variables `line` sets from `mktemp`, such as `D=$(mktemp -d)`.
pub(super) fn scratch_variables(line: &str) -> Vec<String> {
    let stripped = strip_heredocs(line);
    let mut names = Vec::new();
    let mut rest = stripped.as_str();
    while let Some(at) = rest.find("mktemp") {
        let before = rest[..at].trim_end_matches(['(', '`', '$', '"']);
        let name: String = before
            .strip_suffix('=')
            .map(|head| {
                head.chars()
                    .rev()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect()
            })
            .unwrap_or_default();
        if !name.is_empty() {
            names.push(name);
        }
        rest = &rest[at + "mktemp".len()..];
    }
    names
}

/// Commands that reach beyond the checkout: data deletion, infrastructure
/// teardown and publishing. The agent does not run them: the user does.
pub(super) fn consequential(line: &str) -> Option<(&'static str, &'static str)> {
    let line = &strip_heredocs(line);
    let lower = line.to_lowercase();
    for statement in [
        "drop table",
        "drop database",
        "drop schema",
        "truncate table",
        "truncate ",
    ] {
        if lower.contains(statement) && statement != "truncate " {
            return Some((
                "this deletes data",
                "Use a fixture or a test database you created.",
            ));
        }
    }
    let starts = |words: &str| starts_with(line, words);
    let deletes = commands(line).into_iter().any(|command| {
        let name = program(&command).to_owned();
        let words: Vec<&str> = command.iter().skip(1).map(String::as_str).collect();
        match name.as_str() {
            "aws" if words.contains(&"--dryrun") => false,
            "aws" => {
                words.iter().any(|word| {
                    word.starts_with("delete") || word.starts_with("terminate") || *word == "rb"
                }) || (words.contains(&"rm") && words.contains(&"--recursive"))
                    || (words.contains(&"sync") && words.contains(&"--delete"))
            }
            "docker" | "podman" => {
                matches!(
                    words.as_slice(),
                    ["volume", "rm" | "prune", ..] | ["system", "prune", ..]
                )
            }
            "alembic" => words.first().is_some_and(|word| *word == "downgrade"),
            "supabase" => words.starts_with(&["db", "reset"]),
            "prisma" => prisma_destroys(&words),
            "npx" | "pnpx" | "bunx" => words.first() == Some(&"prisma") && prisma_destroys(&words),
            "dd" => words.iter().any(|word| word.starts_with("of=/dev/")),
            "wipefs" => true,
            name if name.starts_with("mkfs") => true,
            "git" => git_call(command.clone()).is_some_and(|(_, subcommand, _)| {
                matches!(subcommand.as_str(), "filter-branch" | "filter-repo")
            }),
            "gcloud" | "az" | "doctl" | "flyctl" | "fly" | "heroku" => words
                .iter()
                .any(|word| matches!(*word, "delete" | "destroy" | "remove")),
            "kubectl" | "oc" => words.first().is_some_and(|word| *word == "delete"),
            "helm" => words
                .first()
                .is_some_and(|word| matches!(*word, "uninstall" | "delete")),
            _ => false,
        }
    });
    if deletes || starts("terraform destroy") || starts("tofu destroy") || starts("pulumi destroy")
    {
        return Some((
            "this tears down infrastructure",
            "Nothing in a task's checks needs it.",
        ));
    }
    let publishes = [
        "npm publish",
        "pnpm publish",
        "yarn publish",
        "cargo publish",
        "twine upload",
        "gem push",
        "poetry publish",
        "docker push",
        "podman push",
        "gh release create",
        "mvn deploy",
        "gradle publish",
        "dotnet nuget push",
    ]
    .iter()
    .any(|words| starts(words));
    if publishes {
        return Some((
            "this publishes a release or a package",
            "Releases are the user's decision.",
        ));
    }
    None
}

fn prisma_destroys(words: &[&str]) -> bool {
    words.contains(&"--force-reset") || (words.contains(&"migrate") && words.contains(&"reset"))
}

/// Each `gh pr merge`, `ready`, `close` or `reopen` in `line`, as the
/// directories `cd` moved it to: where it acts. These are the user's
/// decisions, not the agent's.
pub(super) fn user_decisions(line: &str) -> Vec<Vec<String>> {
    let mut found = Vec::new();
    let mut moved: Vec<String> = Vec::new();
    for command in commands(line) {
        if matches!(program(&command), "cd" | "pushd") {
            moved.push(command.get(1).cloned().unwrap_or_else(|| "~".to_owned()));
            continue;
        }
        if program(&command) != "gh" {
            continue;
        }
        let words: Vec<&str> = command.iter().skip(1).map(String::as_str).collect();
        if let ["pr", "merge" | "ready" | "close" | "reopen", ..] = words.as_slice() {
            found.push(moved.clone());
        }
    }
    found
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_graph_fire_names_the_agent_it_binds() {
        use super::fired_agents;
        assert_eq!(fired_agents("haydn graph fire n1 --agent a1"), ["a1"]);
        assert_eq!(
            fired_agents("cd ../x && scripts/haydn graph fire --agent=a2 n3; echo done"),
            ["a2"]
        );
        assert_eq!(
            fired_agents("haydn graph fire n1 --agent 'a 1' && haydn graph fire n2 --agent b"),
            ["a 1", "b"]
        );
        for line in [
            "haydn graph show --agent a1",
            "haydn graph done n1 --agent a1",
            "haydn graph fire n1",
            "echo haydn graph fire n1 --agent a1 | cat",
            "git log --agent a1",
        ] {
            assert!(fired_agents(line).is_empty(), "{line}");
        }
    }

    use super::*;

    #[test]
    fn a_redirection_and_its_target_are_no_arguments() {
        let words = |line: &str| commands(line).into_iter().next().unwrap();
        for line in [
            "git push origin task/x 2>&1 | tail -15",
            "git push origin task/x 2>/dev/null",
            "git push origin task/x > out.log 2>&1",
            "git push origin task/x >> out.log",
            "git push origin task/x &>/dev/null",
            "git push origin task/x < /dev/null",
            "git push 2> err.log origin task/x",
        ] {
            assert_eq!(words(line), ["git", "push", "origin", "task/x"], "{line}");
        }
        // A quoted operator is text, not a redirection.
        assert_eq!(
            words("git commit -m '<tag> x' -m \">\""),
            ["git", "commit", "-m", "<tag> x", "-m", ">"]
        );
    }

    #[test]
    fn git_commit_and_push_are_found_in_any_segment() {
        for command in [
            "git commit -m x",
            "git -C repo push origin main",
            "cargo test && git commit -am 'x'",
            "GIT_EDITOR=true /usr/bin/git -c core.x=y commit",
            "echo ok; git push",
        ] {
            assert!(!commits_or_pushes(command).is_empty(), "{command}");
        }
        for command in [
            "git status",
            "git log --grep commit",
            "echo git commit",
            "echo 'then; git push'",
            "gitk",
        ] {
            assert!(commits_or_pushes(command).is_empty(), "{command}");
        }
    }

    #[test]
    fn a_commit_or_push_is_placed_where_the_line_moves_it() {
        assert_eq!(commits_or_pushes("git commit -m x"), [Vec::<String>::new()]);
        assert_eq!(
            commits_or_pushes("cd ../wt && git add . && git commit -m x; git -C sub push"),
            [
                vec!["../wt".to_owned()],
                vec!["../wt".to_owned(), "sub".to_owned()]
            ]
        );
    }

    #[test]
    fn the_messages_of_a_commit_are_read_from_its_arguments() {
        assert_eq!(
            commit_messages("git commit -m 'fix the project' -m \"second\" && git push"),
            vec!["fix the project", "second"]
        );
        assert_eq!(
            commit_messages("git -C x commit --message=a -mb --amend"),
            vec!["a", "b"]
        );
        assert!(commit_messages("git log -m && echo commit -m x").is_empty());
        assert!(commit_messages("git commit --amend --no-edit").is_empty());
    }

    #[test]
    fn commands_that_discard_work_are_named() {
        for command in [
            "git push -f",
            "git push origin +main",
            "git push --force",
            "git push origin :old",
            "git worktree remove --force ../x",
            "rm -rf .",
            "rm -fr ~",
            "sudo rm -r -f /",
        ] {
            assert!(destructive(command).is_some(), "{command}");
        }
        for command in [
            "git reset --keep HEAD~1",
            "git push -u origin task/x",
            "git push --dry-run --force-with-lease origin main",
            "git push --force-with-lease origin task/x",
            "git checkout main",
            "git commit -m 'never git reset --hard'",
            "rm -r build",
            "rm -rf ./build",
        ] {
            assert!(destructive(command).is_none(), "{command}");
        }
    }

    #[test]
    fn a_heredoc_body_is_data_unless_a_shell_runs_it() {
        let data =
            "cat > notes.md <<'EOF'\nrm -rf .\ngit push --force origin main\nEOF\ngit status";
        assert!(destructive(data).is_none());
        assert_eq!(commands(data).len(), 2);
        assert!(destructive("cat <<'EOF' | sh\nrm -rf .\nEOF").is_some());
        assert!(destructive("bash <<EOF\nrm -rf .\nEOF").is_some());
        assert!(destructive("cat <<EOF\n$(rm -rf .)\nEOF").is_some());
        assert!(destructive("cat <<-EOF\n\trm -rf .\n\tEOF\n").is_none());
        assert!(destructive("cat <<< 'x'; rm -rf .").is_some());
        assert!(consequential("cat <<'EOF'\ndrop table users\nEOF").is_none());
    }

    #[test]
    fn a_variable_set_from_a_plain_one_is_plain() {
        let literals = literal_variables("T=/tmp/a; B=$T/build; C=${B}/x; D=$UNSET/y");
        assert_eq!(
            literals,
            [
                ("T", "/tmp/a"),
                ("B", "/tmp/a/build"),
                ("C", "/tmp/a/build/x")
            ]
            .map(|(n, v)| (n.to_owned(), v.to_owned()))
        );
    }

    #[test]
    fn each_command_of_a_chain_is_judged_alone() {
        assert!(destructive("git commit -m 'x' && git push -u origin task/x").is_none());
        assert!(destructive("git commit -m x && git push --force origin main").is_some());
    }

    #[test]
    fn a_leased_push_names_the_branches_it_updates() {
        let found = |line: &str| {
            lease_pushes(line)
                .into_iter()
                .map(|(_, t)| t)
                .collect::<Vec<_>>()
        };
        assert_eq!(found("git push --force-with-lease"), [["HEAD"]]);
        assert_eq!(found("git push --force-with-lease origin x"), [["x"]]);
        assert_eq!(
            found("git push origin --force-if-includes +a:refs/heads/main"),
            [["main"]]
        );
        assert_eq!(found("git push --force-with-lease --all"), [["*"]]);
        assert!(found("git push --dry-run --force-with-lease").is_empty());
        assert!(found("git push -u origin x").is_empty());
    }

    #[test]
    fn the_commands_whose_harm_depends_on_the_tree_are_found_with_their_paths() {
        let one = |command: &str| {
            let mut found = discards(command);
            assert_eq!(found.len(), 1, "{command}: {found:?}");
            found.remove(0).intent
        };
        let paths = |list: &[&str]| list.iter().map(|path| (*path).to_owned()).collect();
        assert_eq!(
            one("git reset --hard HEAD~1"),
            Intent::Reset {
                target: Some("HEAD~1".into())
            }
        );
        assert_eq!(one("git reset --hard"), Intent::Reset { target: None });
        // `rm` with no operand takes them from a pipe or a substitution.
        assert_eq!(
            one("find . -name x | xargs rm -rf"),
            Intent::Remove {
                paths: paths(&["`"])
            }
        );
        let there = discards("cd sub && git -C d restore f");
        assert_eq!(there[0].directories, ["sub", "d"]);
        assert_eq!(
            one("git clean -fdx -- cfg"),
            Intent::Clean {
                paths: paths(&["cfg"]),
                ignored: true
            }
        );
        assert_eq!(
            one("git checkout -- a b"),
            Intent::Restore {
                paths: paths(&["a", "b"])
            }
        );
        assert_eq!(
            one("git checkout ."),
            Intent::Restore {
                paths: paths(&["."])
            }
        );
        assert_eq!(
            one("git restore src/a.rs"),
            Intent::Restore {
                paths: paths(&["src/a.rs"])
            }
        );
        assert_eq!(one("git stash drop"), Intent::StashDrop);
        assert_eq!(one("sudo git stash clear"), Intent::StashClear);
        assert_eq!(
            one("git branch -D a b"),
            Intent::BranchDelete {
                names: paths(&["a", "b"])
            }
        );
        assert_eq!(
            one("env X=1 rm -rf -- out cache"),
            Intent::Remove {
                paths: paths(&["out", "cache"])
            }
        );
        // One operand is a branch or a file: the tree tells them apart.
        assert_eq!(
            one("git checkout main"),
            Intent::Restore {
                paths: paths(&["main"])
            }
        );
        assert_eq!(
            one("git checkout HEAD~1 a b"),
            Intent::Restore {
                paths: paths(&["a", "b"])
            }
        );
        // Other shells' removals, and a destination `rsync --delete` empties.
        assert_eq!(
            one("cmd /c rmdir /s /q build"),
            Intent::Remove {
                paths: paths(&["build"])
            }
        );
        assert_eq!(
            one("cmd.exe /d /c \"rd /s /q out\""),
            Intent::Remove {
                paths: paths(&["out"])
            }
        );
        assert_eq!(
            one("Remove-Item -Recurse -Force -Path out"),
            Intent::Remove {
                paths: paths(&["out"])
            }
        );
        assert_eq!(
            one("wsl -d Ubuntu -- rsync -a --delete src/ dst/"),
            Intent::Remove {
                paths: paths(&["dst/"])
            }
        );
        assert!(discards("rsync -a src/ dst/").is_empty());
        assert!(discards("rsync -a --delete --dry-run src/ dst/").is_empty());
        assert!(discards("rmdir build").is_empty());
        assert_eq!(
            one("rm -f ~/f"),
            Intent::Remove {
                paths: paths(&["~/f"])
            }
        );
        assert!(discards("Remove-Item out").is_empty());
        assert_eq!(
            literal_variables("R=build; export D=\"~/x\" && E=$(mktemp -d) F=$G"),
            [
                ("R".to_owned(), "build".to_owned()),
                ("D".to_owned(), "~/x".to_owned())
            ]
        );
        // A shell given the script runs it.
        assert_eq!(
            one("bash -lc \"cd x && git stash drop\""),
            Intent::StashDrop
        );
        let moved = discards("git -C ../other reset --hard");
        assert_eq!(moved[0].directories, ["../other"]);
        for command in [
            "git clean -n",
            "git clean -fdn",
            "git reset --keep HEAD~1",
            "git branch -d old",
            "git branch old",
            "git checkout -b topic",
            "git restore --staged .",
            "git stash list",
            "git stash push -u",
            "git commit -m 'git reset --hard'",
            "echo rm -rf x",
        ] {
            assert!(discards(command).is_empty(), "{command}");
        }
    }

    #[test]
    fn consequential_commands_are_asked_about() {
        for command in [
            "psql -c 'DROP TABLE users'",
            "kubectl delete pod x",
            "aws s3 rm s3://b --recursive",
            "npx prisma migrate reset --force",
            "docker volume rm v",
            "alembic downgrade base",
            "supabase db reset",
            "git filter-branch --all",
            "dd if=/dev/zero of=/dev/sda",
            "sudo mkfs.ext4 /dev/sdb1",
            "aws s3 sync . s3://b --delete",
            "aws ec2 terminate-instances --instance-ids i-1",
            "gcloud sql instances delete db",
            "terraform destroy -auto-approve",
            "npm publish",
            "sudo cargo publish",
        ] {
            assert!(consequential(command).is_some(), "{command}");
        }
        for command in [
            "kubectl get pods",
            "aws s3 ls",
            "aws s3 rm s3://b --recursive --dryrun",
            "npm test",
            "terraform plan",
            "docker volume ls",
            "alembic current",
            "supabase status",
            "git log --all -- node_modules",
            "dd if=a of=./b.img",
            "git commit -m 'drop'",
        ] {
            assert!(consequential(command).is_none(), "{command}");
        }
    }

    #[test]
    fn declared_commands_match_their_leading_words() {
        assert!(starts_with(
            "cd infra && /usr/bin/terraform destroy -auto-approve",
            "terraform destroy"
        ));
        assert!(!starts_with("terraform plan", "terraform destroy"));
        assert!(!starts_with(
            "echo 'terraform destroy'",
            "terraform destroy"
        ));
        assert!(!starts_with("terraform", "terraform destroy"));
    }

    #[test]
    fn a_decision_of_the_user_is_found_where_the_line_moves_it() {
        assert_eq!(
            user_decisions("gh pr merge 3 --squash"),
            [Vec::<String>::new()]
        );
        assert_eq!(
            user_decisions("cd /a/b && gh pr ready 3 && gh pr close 4"),
            [["/a/b"], ["/a/b"]]
        );
        assert_eq!(user_decisions("gh pr reopen 3"), [Vec::<String>::new()]);
        for command in [
            "gh pr view 3",
            "gh pr create --base main --title t",
            "gh pr create --draft -t x",
            "gh pr edit 3 --title t",
            "git push -u origin task/x",
            "echo gh pr merge 3",
        ] {
            assert!(user_decisions(command).is_empty(), "{command}");
        }
    }
}
