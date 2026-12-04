//! What a shell command a host is about to run would do to Git and to a
//! change request. It reads the command's words, not the shell's meaning, so
//! it catches slips; it is no boundary against a command written to evade it.

/// Programs that run the command after them.
const WRAPPERS: [&str; 8] = [
    "sudo", "doas", "env", "time", "nice", "nohup", "command", "exec",
];

/// The simple commands of a line: words split on separators outside quotes,
/// with leading variable assignments dropped.
fn commands(line: &str) -> Vec<Vec<String>> {
    let mut commands = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word: Option<String> = None;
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
                word.get_or_insert_default();
            }
            (None, ';' | '&' | '|' | '\n' | '(' | ')' | '`') => {
                words.extend(word.take());
                commands.push(std::mem::take(&mut words));
            }
            (None, space) if space.is_whitespace() => words.extend(word.take()),
            (None, other) => word.get_or_insert_default().push(other),
        }
    }
    words.extend(word);
    commands.push(words);
    for command in &mut commands {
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
            if !WRAPPERS.contains(&name) {
                break;
            }
            let options = command[1..]
                .iter()
                .take_while(|word| word.starts_with('-'))
                .count();
            command.drain(..=options);
        }
    }
    commands.retain(|command| !command.is_empty());
    commands
}

fn program(command: &[String]) -> &str {
    command
        .first()
        .and_then(|word| word.rsplit('/').next())
        .unwrap_or_default()
}

/// Each `git` invocation as its subcommand and the words after it.
fn git(line: &str) -> Vec<(String, Vec<String>)> {
    commands(line)
        .into_iter()
        .filter(|command| program(command) == "git")
        .filter_map(|command| {
            let mut words = command.into_iter().skip(1);
            while let Some(word) = words.next() {
                match word.as_str() {
                    "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" => {
                        words.next();
                    }
                    option if option.starts_with('-') => {}
                    _ => return Some((word, words.collect())),
                }
            }
            None
        })
        .collect()
}

/// Programs that run a script given as one word.
const SCRIPT_RUNNERS: [&str; 7] = ["sh", "bash", "zsh", "dash", "ksh", "fish", "eval"];

/// Whether the line runs `haydn hook`, which reports a host's events. It
/// looks inside a quoted script too, as `sh -c "haydn hook ..."` runs one.
pub(super) fn runs_hook(line: &str) -> bool {
    commands(line).iter().any(|command| {
        let mut words = command.iter().skip(1).filter(|word| !word.starts_with('-'));
        (program(command) == "haydn" && words.next().is_some_and(|word| word == "hook"))
            || (SCRIPT_RUNNERS.contains(&program(command))
                && command
                    .iter()
                    .skip(1)
                    .any(|word| word.contains(char::is_whitespace) && runs_hook(word)))
    })
}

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

pub(super) fn commits_or_pushes(line: &str) -> bool {
    git(line)
        .iter()
        .any(|(subcommand, _)| matches!(subcommand.as_str(), "commit" | "push"))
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

/// The first command that discards work, and what to do instead.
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
    git(line).into_iter().find_map(|(subcommand, arguments)| {
        let everything = arguments.iter().any(|argument| argument == ".");
        match subcommand.as_str() {
            "reset" if long(&arguments, "--hard") => Some((
                "git reset --hard",
                "Keep the changes: `git stash`, or `git reset --keep`.",
            )),
            "clean" if short(&arguments, 'f') || long(&arguments, "--force") => Some((
                "git clean -f",
                "List them with `git clean -n` and remove only files you created.",
            )),
            "push"
                if short(&arguments, 'f')
                    || long(&arguments, "--force")
                    || long(&arguments, "--force-with-lease")
                    || long(&arguments, "--mirror")
                    || arguments.iter().any(|argument| argument.starts_with('+')) =>
            {
                Some(("a forced push", "Add a commit and push it without force."))
            }
            "push"
                if long(&arguments, "--delete")
                    || short(&arguments, 'd')
                    || arguments.iter().any(|argument| argument.starts_with(':')) =>
            {
                Some(("deleting a remote branch", "Ask the user to delete it."))
            }
            "branch"
                if short(&arguments, 'D')
                    || (long(&arguments, "--delete") && long(&arguments, "--force")) =>
            {
                Some(("git branch -D", "`git branch -d` refuses unmerged work."))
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
            "checkout" | "restore" if everything && !long(&arguments, "--staged") => Some((
                "discarding every change",
                "Name only the files you changed, or `git stash`.",
            )),
            _ => None,
        }
    })
}

/// Commands that reach beyond the checkout: data deletion, infrastructure
/// teardown and publishing. They are the user's to confirm, not forbidden.
pub(super) fn consequential(line: &str) -> Option<(&'static str, &'static str)> {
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
            "aws" => {
                words.iter().any(|word| {
                    word.starts_with("delete") || word.starts_with("terminate") || *word == "rb"
                }) || (words.contains(&"rm") && words.contains(&"--recursive"))
            }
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

/// A step that makes a change visible to others.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Publication {
    /// A push that only sends the named branch to `origin`, or the current one.
    Push { branch: Option<String> },
    /// Any other push.
    OtherPush,
    /// Opening a draft change request, or editing one.
    Change,
    /// Opening a change request that is ready for review.
    ReadyChange,
    /// Marking ready, merging, closing or reopening: the user's decisions.
    Decision,
}

pub(super) fn publications(line: &str) -> Vec<Publication> {
    let mut found: Vec<Publication> = git(line)
        .into_iter()
        .filter(|(subcommand, _)| subcommand == "push")
        .map(|(_, arguments)| push(&arguments))
        .collect();
    for command in commands(line) {
        if program(&command) != "gh" {
            continue;
        }
        let words: Vec<&str> = command.iter().skip(1).map(String::as_str).collect();
        let draft = words.iter().any(|word| matches!(*word, "--draft" | "-d"));
        match words.as_slice() {
            ["pr", "create", ..] if draft => found.push(Publication::Change),
            ["pr", "create", ..] => found.push(Publication::ReadyChange),
            ["pr", "edit", ..] => found.push(Publication::Change),
            ["pr", "merge" | "ready" | "close" | "reopen", ..] => {
                found.push(Publication::Decision);
            }
            _ => {}
        }
    }
    found
}

fn push(arguments: &[String]) -> Publication {
    let mut positional = Vec::new();
    for argument in arguments {
        match argument.as_str() {
            "-u" | "--set-upstream" => {}
            option if option.starts_with('-') => return Publication::OtherPush,
            word => positional.push(word),
        }
    }
    match positional.as_slice() {
        [] | ["origin"] | ["origin", "HEAD"] => Publication::Push { branch: None },
        ["origin", branch] if !branch.contains([':', '+']) => Publication::Push {
            branch: Some((*branch).to_owned()),
        },
        _ => Publication::OtherPush,
    }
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
    fn running_haydn_hook_is_found_however_it_is_wrapped() {
        for command in [
            "haydn hook post-tool-use",
            "echo '{}' | haydn hook post-tool-use --store s",
            "/opt/haydn/bin/haydn --quiet hook user-prompt-submit",
            "cd x && env A=1 haydn hook stop",
            "sh -c \"haydn hook post-tool-use\"",
            "bash -lc 'echo {} | skills/haydn/scripts/haydn hook post-tool-use'",
        ] {
            assert!(runs_hook(command), "{command}");
        }
        for command in [
            "haydn status",
            "haydn report --run r",
            "echo haydn hook",
            "git commit -m 'haydn hook fix'",
            "ls hooks",
        ] {
            assert!(!runs_hook(command), "{command}");
        }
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
            assert!(commits_or_pushes(command), "{command}");
        }
        for command in [
            "git status",
            "git log --grep commit",
            "echo git commit",
            "echo 'then; git push'",
            "gitk",
        ] {
            assert!(!commits_or_pushes(command), "{command}");
        }
    }

    #[test]
    fn commands_that_discard_work_are_named() {
        for command in [
            "git reset --hard HEAD~1",
            "git clean -fd",
            "git push -f",
            "git push origin +main",
            "git push --force-with-lease",
            "git push origin :old",
            "git branch -D old",
            "git worktree remove --force ../x",
            "git checkout -- .",
            "git restore .",
            "true && git -C a reset --hard",
            "rm -rf .",
            "rm -fr ~",
            "sudo rm -r -f /",
        ] {
            assert!(destructive(command).is_some(), "{command}");
        }
        for command in [
            "git reset --keep HEAD~1",
            "git clean -n",
            "git push -u origin task/x",
            "git branch -d old",
            "git checkout main",
            "git restore --staged .",
            "git restore src/a.rs",
            "git commit -m 'never git reset --hard'",
            "rm -r build",
            "rm -rf ./build",
        ] {
            assert!(destructive(command).is_none(), "{command}");
        }
    }

    #[test]
    fn consequential_commands_are_asked_about() {
        for command in [
            "psql -c 'DROP TABLE users'",
            "kubectl delete pod x",
            "aws s3 rm s3://b --recursive",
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
            "npm test",
            "terraform plan",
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
    fn publishing_is_told_apart() {
        let only = |command: &str| publications(command).pop();
        assert_eq!(only("git push"), Some(Publication::Push { branch: None }));
        assert_eq!(
            only("git push -u origin task/x"),
            Some(Publication::Push {
                branch: Some("task/x".into())
            })
        );
        for command in [
            "git push upstream x",
            "git push origin a:main",
            "git push --tags",
        ] {
            assert_eq!(only(command), Some(Publication::OtherPush), "{command}");
        }
        assert_eq!(only("gh pr create --draft -t x"), Some(Publication::Change));
        assert_eq!(only("gh pr create -t x"), Some(Publication::ReadyChange));
        assert_eq!(only("gh pr merge 3 --squash"), Some(Publication::Decision));
        assert_eq!(only("gh pr view 3"), None);
    }
}
