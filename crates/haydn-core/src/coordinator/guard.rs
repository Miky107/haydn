//! The guard for commands that destroy work (ADR 0095). It is on in every
//! Git checkout and decides from what the checkout holds: a command that
//! discards nothing is allowed, and one that would discard work is refused
//! with what the agent does to keep it.
//!
//! It reads Git's plumbing through the repository port and the shell's
//! grammar, never a language. A path it cannot resolve to a place is not
//! excused.

use std::path::{Component, Path, PathBuf};

use super::hook::HookVerdict;
use super::shell::{
    Discard, Intent, assignments, discards, lease_pushes, literal_variables, scratch_variables,
};
use crate::repository::{AtRisk, RepositoryProvider};

/// Where a removal may happen without anyone losing work: the host's
/// temporary directories, with their links followed, and what `~` means.
pub(super) struct Scratch {
    pub directories: Vec<PathBuf>,
    pub home: Option<PathBuf>,
    /// Variables the command line sets to a plain word.
    pub literals: Vec<(String, String)>,
}

impl Scratch {
    pub(super) fn of(repositories: &dyn RepositoryProvider) -> Self {
        let places = repositories.places();
        Self {
            directories: places
                .temporary
                .iter()
                .map(|directory| repositories.real_path(directory))
                .collect(),
            home: places.home,
            literals: Vec::new(),
        }
    }
}

/// A command that would destroy work, and what.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Finding {
    pub what: &'static str,
    pub lost: String,
    pub instead: String,
}

/// The first thing `command` would destroy in `cwd`'s checkout or the one it
/// names, or `None` when it destroys nothing there.
pub(super) fn assess(
    repositories: &dyn RepositoryProvider,
    cwd: &Path,
    command: &str,
) -> Option<Finding> {
    let mut scratch = Scratch::of(repositories);
    scratch.literals = literal_variables(command);
    let scratch = &scratch;
    let variables = chained_scratch(command, scratch_variables(command));
    if let Some(finding) = leased_pushes(repositories, cwd, command, scratch) {
        return Some(finding);
    }
    discards(command).into_iter().find_map(|discard| {
        if let Intent::Remove { paths } = &discard.intent {
            if discard.xargs == Some(false) {
                return Some(Finding {
                    what: "xargs removing without -r",
                    lost: "whatever empty input leaves it removing: GNU xargs runs the command once with no operand".to_owned(),
                    instead: "Add `-r` (`--no-run-if-empty`): `xargs -r rm ...`. It is safe on BSD too.".to_owned(),
                });
            }
            let empty = paths
                .iter()
                .find_map(|path| may_be_empty(path, &scratch.literals, &variables));
            if let Some((path, name)) = empty {
                return Some(Finding {
                    what: "a removal through a variable that may be empty",
                    lost: format!("everything `{path}` becomes when `{name}` is empty or unset"),
                    instead: format!(
                        "Guard it so the command stops instead: `\"${{{name}:?}}/...\"`, or set `{name}=` to a plain word first."
                    ),
                });
            }
        }
        let finding = |lost: String| Finding {
            what: discard.intent.name(),
            lost,
            instead: discard.intent.instead().to_owned(),
        };
        lost(repositories, cwd, &discard, &variables, scratch).map(finding)
    })
}

/// The scratch variables of a line, with each one it sets from another
/// (`B=$T/build`, `B="${T:?}/build"`) while `from_mktemp` still reads it as
/// scratch.
fn chained_scratch(command: &str, mut variables: Vec<String>) -> Vec<String> {
    let assigned = assignments(command);
    loop {
        let more: Vec<String> = assigned
            .iter()
            .filter(|(name, value)| !variables.contains(name) && from_mktemp(value, &variables))
            .map(|(name, _)| name.clone())
            .collect();
        if more.is_empty() {
            return variables;
        }
        variables.extend(more);
    }
}

/// A push that forces with a lease is the agent's to make on its own branch;
/// it is refused on the repository's default branch, on `main` and `master`,
/// and where the branch cannot be told.
fn leased_pushes(
    repositories: &dyn RepositoryProvider,
    cwd: &Path,
    command: &str,
    scratch: &Scratch,
) -> Option<Finding> {
    lease_pushes(command).into_iter().find_map(|(moved, targets)| {
        let checkout = acts_in(repositories, cwd, &moved, scratch)
            .and_then(|directory| root_of(repositories, &directory))
            .and_then(|root| repositories.open(&root).ok())
            .and_then(|view| view.checkout().ok().flatten());
        let protected = |name: &str| {
            name == "*"
                || name == "main"
                || name == "master"
                || checkout
                    .as_ref()
                    .is_some_and(|c| c.default_branch.as_deref() == Some(name))
        };
        let refused = targets.iter().any(|target| match target.as_str() {
            "HEAD" => checkout
                .as_ref()
                .and_then(|c| c.branch.as_deref())
                .is_none_or(protected),
            name => protected(name),
        });
        refused.then(|| Finding {
            what: "a forced push to the default branch",
            lost: "the commits the branch holds that the push does not".to_owned(),
            instead: "Force only your own task branch, with `--force-with-lease`; add a commit to the default branch instead.".to_owned(),
        })
    })
}

/// The variable a path starts with, when it may be empty: one the command
/// line does not set to a plain word or to `mktemp`, and does not guard with
/// `${NAME:?}` or a default. `$HOME` is read as the shell reads it.
fn may_be_empty(
    path: &str,
    literals: &[(String, String)],
    variables: &[String],
) -> Option<(String, String)> {
    if from_mktemp(path, variables) {
        return None;
    }
    let word = expand(path, literals);
    let rest = word.strip_prefix('$')?;
    let (inner, braced) = match rest.strip_prefix('{') {
        Some(braced) => (braced.split('}').next()?, true),
        None => (rest, false),
    };
    let name: String = inner
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    let after = &inner[name.len()..];
    let guarded = braced
        && (after.starts_with(":?")
            || after.starts_with('?')
            || (after.starts_with(":-") && after.len() > 2)
            || (after.starts_with('-') && after.len() > 1));
    // `mktemp` made the variable's directory, so it is not empty.
    (!name.is_empty() && name != "HOME" && !guarded && !variables.contains(&name))
        .then_some((word, name))
}

/// Where a command acts: `cwd` moved by each directory a line states for it,
/// in order (`cd DIR`, `git -C DIR`). `None` when one names no place Haydn can
/// read.
pub(super) fn acts_in(
    repositories: &dyn RepositoryProvider,
    cwd: &Path,
    moved: &[String],
    scratch: &Scratch,
) -> Option<PathBuf> {
    let mut directory = cwd.to_path_buf();
    for word in moved {
        match resolve(
            repositories,
            word,
            &directory,
            scratch.home.as_deref(),
            &scratch.literals,
        ) {
            Resolved::Path(path) => directory = path,
            Resolved::Unresolved => return None,
        }
    }
    Some(directory)
}

/// What one discarding command would destroy.
fn lost(
    repositories: &dyn RepositoryProvider,
    cwd: &Path,
    discard: &Discard,
    variables: &[String],
    scratch: &Scratch,
) -> Option<String> {
    let Some(directory) = acts_in(repositories, cwd, &discard.directories, scratch) else {
        return Some("a directory Haydn cannot resolve".to_owned());
    };
    if let Intent::Remove { paths } = &discard.intent {
        return paths
            .iter()
            .find_map(|path| removal(repositories, &directory, path, variables, scratch));
    }
    let root = root_of(repositories, &directory)?;
    let relative = |paths: &[String]| -> Vec<String> {
        paths
            .iter()
            .filter_map(|path| {
                match resolve(
                    repositories,
                    path,
                    &directory,
                    scratch.home.as_deref(),
                    &scratch.literals,
                ) {
                    Resolved::Path(path) => path.strip_prefix(&root).ok().map(slash),
                    Resolved::Unresolved => Some(String::new()),
                }
            })
            .collect()
    };
    let risks: Vec<AtRisk> = match &discard.intent {
        Intent::Reset { target } => {
            let mut risks = vec![AtRisk::Uncommitted { paths: Vec::new() }];
            risks.extend(
                target
                    .iter()
                    .filter(|target| target.as_str() != "HEAD")
                    .map(|target| AtRisk::Rewound {
                        target: target.clone(),
                    }),
            );
            risks
        }
        Intent::Clean { paths, ignored } => vec![AtRisk::Untracked {
            paths: relative(paths),
            ignored: *ignored,
        }],
        Intent::Restore { paths } => vec![AtRisk::Uncommitted {
            paths: relative(paths),
        }],
        Intent::StashDrop | Intent::StashClear => vec![AtRisk::Stash],
        Intent::BranchDelete { names } => names
            .iter()
            .map(|branch| AtRisk::Unmerged {
                branch: branch.clone(),
            })
            .collect(),
        Intent::Remove { .. } => return None,
    };
    let view = repositories.open(&root).ok()?;
    ask(view.as_ref(), &risks)
}

/// The first loss among `risks`. A checkout that cannot say loses.
fn ask(view: &dyn crate::repository::RepositoryView, risks: &[AtRisk]) -> Option<String> {
    risks.iter().find_map(|risk| match view.work_at_risk(risk) {
        Ok(lost) => lost,
        Err(error) => Some(format!("work Haydn could not read ({error})")),
    })
}

/// What removing `path` would destroy.
fn removal(
    repositories: &dyn RepositoryProvider,
    directory: &Path,
    path: &str,
    variables: &[String],
    scratch: &Scratch,
) -> Option<String> {
    if from_mktemp(path, variables) {
        return None;
    }
    let resolved = match resolve(
        repositories,
        path,
        directory,
        scratch.home.as_deref(),
        &scratch.literals,
    ) {
        Resolved::Path(resolved) => resolved,
        // A variable the shell stops on when empty names no place Haydn can
        // read, and nothing it was set to on the line points at one.
        Resolved::Unresolved if guarded_by_shell(path) => return None,
        Resolved::Unresolved => {
            return Some(format!(
                "what `{path}` names, which Haydn cannot resolve to a place (a variable, a substitution, a pipe or a Windows path)"
            ));
        }
    };
    let here = root_of(repositories, directory);
    let inside = here
        .as_deref()
        .is_some_and(|root| resolved.starts_with(root));
    if !inside
        && scratch
            .directories
            .iter()
            .any(|temporary| resolved.starts_with(temporary))
    {
        return None;
    }
    // Outside every checkout nothing recovers it, and only scratch is excused.
    let Some(root) = root_of(repositories, &resolved) else {
        return Some(format!(
            "`{path}`, outside every Git checkout, where nothing can recover it"
        ));
    };
    let relative = resolved.strip_prefix(&root).map(slash).unwrap_or_default();
    // The repository's own history is work that exists, whatever the tree says.
    if Path::new(&relative).starts_with(".git") {
        return Some("the repository's history".to_owned());
    }
    let view = repositories.open(&root).ok()?;
    ask(
        view.as_ref(),
        &[
            AtRisk::Uncommitted {
                paths: vec![relative.clone()],
            },
            AtRisk::Untracked {
                paths: vec![relative],
                ignored: false,
            },
        ],
    )
}

/// Whether `path` starts at a directory `mktemp` made in the same command.
fn from_mktemp(path: &str, variables: &[String]) -> bool {
    if path.starts_with("$(mktemp") || path.starts_with("`mktemp") {
        return !path.contains("..");
    }
    let Some(name) = path.strip_prefix('$') else {
        return false;
    };
    let (name, rest) = match name.strip_prefix('{') {
        Some(braced) => match braced.split_once('}') {
            // `${NAME:?message}` stops the shell when NAME is empty.
            Some((inner, rest)) => (
                inner
                    .split_once(":?")
                    .or_else(|| inner.split_once('?'))
                    .map_or(inner, |(name, _)| name),
                rest,
            ),
            None => return false,
        },
        None => {
            let end = name
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(name.len());
            name.split_at(end)
        }
    };
    variables.iter().any(|variable| variable == name)
        && (rest.is_empty() || rest.starts_with('/'))
        && !rest.contains("..")
}

/// `word` with the variables the line itself sets to a plain word filled in:
/// `$R`, `${R}` and `${R:?}`.
fn expand(word: &str, literals: &[(String, String)]) -> String {
    let mut word = word.to_owned();
    for (name, value) in literals {
        // `${NAME:?message}` and `${NAME?message}` read as `${NAME}`.
        for opener in [format!("${{{name}:?"), format!("${{{name}?")] {
            while let Some(at) = word.find(&opener) {
                let Some(close) = word[at..].find('}') else {
                    break;
                };
                word.replace_range(at..=at + close, value);
            }
        }
        for form in [
            format!("${{{name}:?}}"),
            format!("${{{name}}}"),
            format!("${name}"),
        ] {
            let at = word.find(&form);
            let boundary = at.is_some_and(|at| {
                !form.ends_with(|c: char| c.is_alphanumeric() || c == '_')
                    || !word[at + form.len()..]
                        .starts_with(|c: char| c.is_alphanumeric() || c == '_')
            });
            if boundary {
                word = word.replace(&form, value);
            }
        }
    }
    word
}

/// `word` with a leading `${HOME:?message}` or `${HOME?message}` read as
/// `${HOME}`.
fn guarded_home(word: &str) -> String {
    for opener in ["${HOME:?", "${HOME?"] {
        if let Some(rest) = word.strip_prefix(opener)
            && let Some((_, after)) = rest.split_once('}')
        {
            return format!("${{HOME}}{after}");
        }
    }
    word.to_owned()
}

/// Whether `path` starts with a variable the shell stops on when it is empty,
/// `${NAME:?message}` or `${NAME?message}`, with no other variable after it.
fn guarded_by_shell(path: &str) -> bool {
    let Some(braced) = path.strip_prefix("${") else {
        return false;
    };
    let Some((inner, after)) = braced.split_once('}') else {
        return false;
    };
    let name: String = inner
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    let guard = &inner[name.len()..];
    !name.is_empty()
        && (guard.starts_with(":?") || guard.starts_with('?'))
        && !after.contains(['$', '`'])
        && !after.contains("..")
}

enum Resolved {
    Path(PathBuf),
    /// The word holds a variable or substitution it cannot read.
    Unresolved,
}

/// The place a path word names, as the command line states it: `~`, `.`
/// and `..` resolved, a glob cut back to the directory before it, links
/// followed for the part that exists.
fn resolve(
    repositories: &dyn RepositoryProvider,
    word: &str,
    cwd: &Path,
    home: Option<&Path>,
    literals: &[(String, String)],
) -> Resolved {
    let word = &expand(word, literals);
    // `$HOME` is the one variable the hook can read as the shell does.
    let word = &guarded_home(word);
    let word = &match (word.strip_prefix("${HOME}"), word.strip_prefix("$HOME")) {
        (Some(rest), _) | (_, Some(rest)) if rest.is_empty() || rest.starts_with('/') => {
            format!("~{rest}")
        }
        _ => word.to_owned(),
    };
    // A Windows path (a drive, a backslash) names nothing on this host.
    let drive = word
        .as_bytes()
        .get(..2)
        .is_some_and(|start| start[0].is_ascii_alphabetic() && start[1] == b':');
    if word.contains(['$', '`', '\\']) || drive {
        return Resolved::Unresolved;
    }
    let joined = match word.strip_prefix('~') {
        Some("") => home.map(Path::to_path_buf),
        Some(rest) if rest.starts_with('/') => home.map(|home| home.join(&rest[1..])),
        Some(_) => None,
        None => Some(cwd.join(word)),
    };
    let Some(joined) = joined else {
        return Resolved::Unresolved;
    };
    let mut path = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::ParentDir => {
                path.pop();
            }
            Component::CurDir => {}
            Component::Normal(name) if name.to_string_lossy().contains(['*', '?', '[']) => break,
            other => path.push(other),
        }
    }
    Resolved::Path(repositories.real_path(&path))
}

fn slash(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The root of the checkout holding `path`, from its nearest existing
/// directory; `None` outside every checkout.
pub(super) fn root_of(repositories: &dyn RepositoryProvider, path: &Path) -> Option<PathBuf> {
    let directory = repositories.nearest_directory(path)?;
    if let Some(located) = repositories.locate(&directory) {
        return Some(repositories.real_path(&located.root));
    }
    repositories
        .open(&directory)
        .ok()
        .map(|view| repositories.real_path(view.root()))
}

/// The verdict for `finding`: a denial that says what the agent does to keep
/// the work safe.
/// hook-rule: destructive-command
pub(super) fn verdict(finding: &Finding, run: Option<&str>) -> HookVerdict {
    let prefix = run.map_or_else(String::new, |id| format!("haydn run {id}: "));
    HookVerdict::Block(format!(
        "{prefix}{} would destroy {}. {}",
        finding.what, finding.lost, finding.instead
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::{RepositoryView, SnapshotReader};

    #[test]
    fn a_mktemp_variable_is_scratch_and_an_unknown_one_is_not() {
        let variables = scratch_variables("D=$(mktemp -d) && rm -rf \"$D/x\"");
        assert_eq!(variables, ["D"]);
        for scratch in ["$D", "${D}", "$D/build", "${D}/a/b", "$(mktemp -d)"] {
            assert!(from_mktemp(scratch, &variables), "{scratch}");
        }
        for other in ["$E", "$D/../x", "${D}x", "$DD", "build"] {
            assert!(!from_mktemp(other, &variables), "{other}");
        }
        assert!(scratch_variables("rm -rf $D").is_empty());
    }

    #[test]
    fn a_guarded_scratch_variable_and_its_chain_are_scratch() {
        let variables = vec!["D".to_owned()];
        for scratch in ["${D:?}", "${D:?}/build", "${D:?unset}/a", "${D?}"] {
            assert!(from_mktemp(scratch, &variables), "{scratch}");
        }
        let line = "T=$(mktemp -d); B=$T/build; C=\"${B:?}/x\"; E=$OTHER/y";
        let chained = chained_scratch(line, scratch_variables(line));
        assert_eq!(chained, ["T", "B", "C"]);
    }

    #[test]
    fn a_guarded_variable_is_read_as_the_shell_reads_it() {
        let literals = vec![("D".to_owned(), ".".to_owned())];
        assert_eq!(expand("${D:?}", &literals), ".");
        assert_eq!(expand("${D:?gone}/x", &literals), "./x");
        assert_eq!(expand("${E:?}", &literals), "${E:?}");
        assert_eq!(guarded_home("${HOME:?}/x"), "${HOME}/x");
        assert!(guarded_by_shell("${T:?}"));
        assert!(guarded_by_shell("${T:?msg}/build"));
        assert!(!guarded_by_shell("${T}"));
        assert!(!guarded_by_shell("${T:?}/../x"));
        assert!(!guarded_by_shell("$T"));
    }

    #[test]
    fn paths_resolve_as_the_line_states_them() {
        let home = Path::new("/nowhere-home/a");
        let at = |word| match resolve(&Links, word, Path::new("/w/r"), Some(home), &[]) {
            Resolved::Path(path) => Some(path),
            Resolved::Unresolved => None,
        };
        assert_eq!(at("x/../y"), Some(PathBuf::from("/w/r/y")));
        assert_eq!(at("~/q"), Some(PathBuf::from("/nowhere-home/a/q")));
        assert_eq!(at("out/*.o"), Some(PathBuf::from("/w/r/out")));
        assert_eq!(at("$HOME/x"), Some(PathBuf::from("/nowhere-home/a/x")));
        assert_eq!(at("${HOME}"), Some(PathBuf::from("/nowhere-home/a")));
        assert_eq!(at("$HOMEX/x"), None);
        assert_eq!(at("$OTHER/x"), None);
        assert_eq!(at("D:\\My Documents\\x"), None);
        assert_eq!(at("C:/Users"), None);
        assert_eq!(at("\"`pwd`\""), None);
        assert_eq!(at("~other/x"), None);
    }

    #[test]
    fn the_projects_policy_has_no_way_to_name_an_exception() {
        use crate::gates::HookPolicy;
        for key in [
            "allow_commands = [\"git clean\"]",
            "allow = [\"rm -rf\"]",
            "scratch = [\"/data\"]",
        ] {
            assert!(toml::from_str::<HookPolicy>(key).is_err(), "{key}");
        }
        let added: HookPolicy =
            toml::from_str("deny_commands = [{ command = \"git reset --hard\", reason = \"no\" }]")
                .unwrap();
        // What a project adds is a denial; the built-in switch stays on.
        assert!(added.destructive_commands);
        assert_eq!(added.deny_commands.len(), 1);
    }

    #[test]
    fn a_variable_the_line_sets_to_a_plain_word_is_read() {
        let set = [("R".to_owned(), "build".to_owned())];
        assert_eq!(expand("\"${R:?}/x\"", &set), "\"build/x\"");
        assert_eq!(expand("$R/x", &set), "build/x");
        assert_eq!(expand("$RR/x", &set), "$RR/x");
        assert_eq!(expand("$Q", &set), "$Q");
        let untracked = vec![AtRisk::Untracked {
            paths: vec!["build".into()],
            ignored: false,
        }];
        assert!(judge(untracked.clone(), "R=build; rm -rf \"$R\"").is_some());
        assert!(judge(untracked, "R=/scratch/w; rm -rf \"$R\"").is_none());
    }

    #[test]
    fn a_path_that_starts_with_a_variable_that_may_be_empty_is_denied() {
        let set = [("R".to_owned(), "build".to_owned())];
        let may = |word| may_be_empty(word, &set, &["T".to_owned()]).map(|(_, name)| name);
        for word in ["$DIR/", "${DIR}/x", "$DIR/*", "$DIR", "${DIR:x}/a", "$1/x"] {
            assert!(may(word).is_some(), "{word}");
        }
        for word in [
            "${DIR:?}/",
            "${DIR:?unset}/x",
            "${DIR:-/tmp/x}/y",
            "$R/x",
            "${R}",
            "${R:?}/y",
            "$T/a",
            "$HOME/x",
            "${HOME}",
            "build/$DIR",
            "$(pwd)/x",
            "plain",
        ] {
            assert!(may(word).is_none(), "{word}");
        }
        for command in [
            "rm -rf \"$DIR/\"",
            "rm -rf $DIR/*",
            "rsync -a --delete src/ $D/",
        ] {
            let found = judge(Vec::new(), command).unwrap();
            assert!(
                is_empty_variable(&found) && found.instead.contains("${"),
                "{command}"
            );
            assert!(matches!(verdict(&found, None), HookVerdict::Block(_)));
        }
        // The shell stops on an empty guarded variable, so it names no place
        // to lose; it is judged only once the line says what it is.
        assert!(judge(Vec::new(), "rm -rf \"${DIR:?}/\"").is_none());
        assert!(judge(Vec::new(), "DIR=build; rm -rf \"$DIR/\"").is_none());
        assert!(
            judge(Vec::new(), "DIR=; rm -rf \"$DIR/\"")
                .is_some_and(|found| is_empty_variable(&found))
        );
    }

    /// The removal through a variable that may be empty, which no tree state excuses.
    fn is_empty_variable(found: &Finding) -> bool {
        found.what == "a removal through a variable that may be empty"
    }

    #[test]
    fn xargs_without_r_is_denied_and_with_r_is_the_safe_form() {
        for command in [
            "find . -name x | xargs rm -rf",
            "find . | xargs -0 rm",
            "ls | xargs -n 1 rm -f",
            "ls | sudo xargs rmdir",
        ] {
            let found = judge(Vec::new(), command).unwrap();
            assert!(
                !is_empty_variable(&found) && found.instead.contains("xargs -r"),
                "{command}"
            );
        }
        for command in [
            "find . -name x | xargs -r rm -rf",
            "find . | xargs --no-run-if-empty rm",
            "find . -print0 | xargs -0r rm",
            "ls | xargs echo",
        ] {
            assert!(judge(Vec::new(), command).is_none(), "{command}");
        }
    }

    #[test]
    fn the_verdict_is_always_a_denial_that_says_how_to_keep_the_work() {
        let finding = Finding {
            what: "git reset --hard",
            lost: "2 tracked files with uncommitted changes".into(),
            instead: "Keep the work first: `git stash push -u`, then run it again.".to_owned(),
        };
        for run in [Some("r1"), None] {
            assert!(matches!(
                verdict(&finding, run),
                HookVerdict::Block(said)
                    if said.contains("would destroy 2 tracked files")
                        && said.contains("git stash push -u")
                        && !said.to_lowercase().contains("confirm")
            ));
        }
    }

    /// A checkout whose answers a test sets.
    struct Checkout {
        root: PathBuf,
        loses: Vec<AtRisk>,
    }

    impl SnapshotReader for Checkout {
        fn text_sources(
            &self,
            _: &str,
            _: &[&str],
        ) -> crate::Result<Vec<(String, Option<String>)>> {
            Ok(Vec::new())
        }
    }

    impl RepositoryView for Checkout {
        fn root(&self) -> &Path {
            &self.root
        }
        fn tree(&self, _: &str) -> crate::Result<String> {
            Err("x".into())
        }
        fn entries(&self, _: &str) -> crate::Result<Vec<crate::repository::TreeEntry>> {
            Ok(Vec::new())
        }
        fn blob(&self, _: &str, _: usize) -> crate::Result<Vec<u8>> {
            Ok(Vec::new())
        }
        fn check_ref_name(&self, _: &str) -> crate::Result<()> {
            Ok(())
        }
        fn changes(&self, _: &str, _: &str) -> crate::Result<Vec<crate::repository::Change>> {
            Ok(Vec::new())
        }
        fn materialize(&self, _: &str, _: &Path) -> crate::Result<()> {
            Ok(())
        }
        fn work_at_risk(&self, risk: &AtRisk) -> crate::Result<Option<String>> {
            Ok(self.loses.contains(risk).then(|| "something".to_owned()))
        }
    }

    struct Provider {
        root: PathBuf,
        loses: Vec<AtRisk>,
    }

    /// A provider that follows no links and opens nothing.
    struct Links;

    impl RepositoryProvider for Links {
        fn open(&self, _: &Path) -> crate::Result<Box<dyn RepositoryView>> {
            Err("not a checkout".into())
        }
    }

    impl RepositoryProvider for Provider {
        fn places(&self) -> crate::repository::Places {
            crate::repository::Places {
                temporary: vec![PathBuf::from("/scratch")],
                home: Some(PathBuf::from("/home/a")),
            }
        }

        fn open(&self, path: &Path) -> crate::Result<Box<dyn RepositoryView>> {
            if path.starts_with(&self.root) {
                Ok(Box::new(Checkout {
                    root: self.root.clone(),
                    loses: self.loses.clone(),
                }))
            } else {
                Err("not a checkout".into())
            }
        }
    }

    fn judge(loses: Vec<AtRisk>, command: &str) -> Option<Finding> {
        let root = PathBuf::from("/work/repo");
        let provider = Provider {
            root: root.clone(),
            loses,
        };
        assess(&provider, &root, command)
    }

    #[test]
    fn the_tree_state_decides_a_command_that_discards_work() {
        let dirty = vec![AtRisk::Uncommitted { paths: Vec::new() }];
        assert!(judge(Vec::new(), "git reset --hard").is_none());
        assert!(judge(dirty.clone(), "git reset --hard").is_some());
        assert!(judge(Vec::new(), "sudo git reset --hard HEAD").is_none());
        assert!(judge(dirty, "sudo env X=1 git reset --hard HEAD").is_some());
        let stash = vec![AtRisk::Stash];
        assert!(judge(Vec::new(), "git stash drop").is_none());
        assert!(judge(stash, "git stash clear").is_some());
        let unmerged = vec![AtRisk::Unmerged {
            branch: "topic".into(),
        }];
        assert!(judge(unmerged.clone(), "git branch -D other").is_none());
        assert!(judge(unmerged, "git branch -D topic").is_some());
        let rewound = vec![AtRisk::Rewound {
            target: "origin/main".into(),
        }];
        assert!(judge(rewound, "git reset --hard origin/main").is_some());
        let untracked = vec![AtRisk::Untracked {
            paths: Vec::new(),
            ignored: false,
        }];
        assert!(judge(untracked.clone(), "git clean -fd").is_some());
        assert!(judge(untracked.clone(), "git clean -n").is_none());
        assert!(
            judge(untracked, "git clean -fdx").is_none(),
            "-x also asks about ignored files"
        );
    }

    #[test]
    fn a_removal_is_excused_in_scratch_and_asked_about_where_it_loses() {
        let untracked = vec![AtRisk::Untracked {
            paths: vec!["dist".into()],
            ignored: false,
        }];
        let finding = judge(untracked.clone(), "rm -rf dist").unwrap();
        assert!(finding.lost.contains("something"));
        assert!(judge(Vec::new(), "rm -rf dist").is_none());
        // Resolved scratch, outside the checkout.
        let outside = "rm -rf /scratch/work";
        assert!(judge(untracked.clone(), outside).is_none());
        // Made by mktemp in the same command.
        assert!(judge(untracked.clone(), "D=$(mktemp -d) && rm -rf \"$D/dist\"").is_none());
        // A variable it cannot read is not excused.
        assert!(judge(Vec::new(), "rm -rf \"$OUT/dist\"").is_some());
        assert!(judge(Vec::new(), "D=$(mktemp -d); rm -rf \"$E\"").is_some());
        // Outside every checkout, and not scratch.
        // Outside every checkout only scratch is excused.
        assert!(judge(untracked.clone(), "rm -rf /var/elsewhere/x").is_some());
        assert!(judge(untracked.clone(), "rm -f /home/a/f").is_some());
        assert!(judge(untracked, "rm -rf ~/.config ~/.aws").is_some());
    }
}
