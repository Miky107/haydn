//! `haydn doctor`: what the environment offers haydn and the repository's
//! verifiers. Every reading arrives through a port or as a value the
//! composition root gathered; the report itself is pure.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::gates::GateClass;
use crate::gates::GateMode;
use crate::hygiene::{Orphan, OrphanKind, Orphans};
use crate::isolation::{ContainerProbe, Isolation};
use crate::repository::RepositoryPolicy;
use crate::store::{Compatibility, StoreStatus};

const VERSION: u32 = 1;

/// Asks an installed program for its version.
pub trait Toolchains {
    /// The first line PROGRAM prints for ARGS, or why it printed none.
    fn version(&self, program: &str, args: &[&str]) -> std::result::Result<String, String>;
    /// Whether PROGRAM's own sign-in check, run with ARGS, passes; the
    /// error says why it did not. The answer is a verdict, never a credential.
    fn signed_in(&self, program: &str, args: &[&str]) -> std::result::Result<(), String>;
}

/// What the composition root read before the report.
pub struct Inputs<'a> {
    /// The store's status, or why it could not be read.
    pub store: std::result::Result<StoreStatus, String>,
    /// What the repository's HEAD tracks and asks for.
    pub repository: std::result::Result<Repository, String>,
    /// Host executables the plugin may run in.
    pub hosts: &'a [String],
    /// Haydn state whose git counterpart is gone, when it could be read
    /// (ADR 0103).
    pub orphans: Option<Orphans>,
    /// What the checkout shows of the hooks that protect a result (ADR 0105).
    pub hooks: HookReadings<'a>,
}

/// What the events of a host are, by executable and the version it printed:
/// the host's name in the capability table and the events it delivers.
pub trait Capabilities {
    fn of(&self, executable: &str, version: &str) -> Option<(String, Vec<String>)>;
}

/// What the commands read about hooks before the report.
#[derive(Default)]
pub struct HookReadings<'a> {
    /// Haydn's git `pre-push` hook for the checkout.
    pub git: Option<crate::enforcement::GitHook>,
    /// Whether the open run in the checkout has seen a host hook.
    pub enforcement: Option<crate::enforcement::Enforcement>,
    /// What each host delivers, for the hosts that answered.
    pub capabilities: Option<&'a dyn Capabilities>,
    /// What a host that asks for its plugin hooks to be trusted said about
    /// Haydn's, after Haydn recorded any trust that was missing.
    pub trust: Vec<HookTrust>,
}

/// One host's trust of Haydn's plugin hooks.
pub struct HookTrust {
    pub host: String,
    /// The hooks the host lists and how many Haydn trusted just now, or why
    /// the host could not be asked.
    pub outcome: std::result::Result<(usize, usize), String>,
}

/// The repository at HEAD, as far as the report needs it.
pub struct Repository {
    pub paths: Vec<String>,
    /// The isolation the root policy requires.
    pub isolation: Isolation,
    /// The command each verifier of the policy runs.
    pub verifiers: Vec<Vec<String>>,
    pub diagnostics: Vec<String>,
    /// How firmly the policy asks the provider for approvals, when it does.
    pub provider_approvals: Option<GateMode>,
    /// Files Haydn once read from the repository and no longer reads: its
    /// policy, environment and notes (ADR 0071).
    pub legacy: Vec<String>,
}

impl Repository {
    pub fn new(paths: Vec<String>, policy: &RepositoryPolicy) -> Self {
        Self {
            paths,
            isolation: policy
                .verification
                .map(|verification| verification.isolation)
                .unwrap_or_default(),
            verifiers: policy
                .verifications
                .iter()
                .map(|binding| binding.argv.clone())
                .collect(),
            diagnostics: policy.diagnostics.clone(),
            provider_approvals: policy
                .delivery
                .as_ref()
                .is_some_and(|delivery| {
                    delivery.external_approvals.is_some() || delivery.external_checks.is_some()
                })
                .then(|| policy.gates.mode(GateClass::ExternalApprovals))
                .filter(|mode| *mode != GateMode::Off),
            legacy: Vec::new(),
        }
    }

    /// The repository with the legacy files it still carries.
    pub fn with_legacy(mut self, legacy: Vec<String>) -> Self {
        self.legacy = legacy;
        self
    }
}

/// What `haydn doctor` reports.
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct DoctorReport {
    pub schema_version: u32,
    /// No item is `missing`. A toolchain only a build file calls for, and
    /// that no verifier runs, is a `warning`.
    pub ready: bool,
    /// The items that keep the repository from being ready.
    pub missing: Vec<Missing>,
    pub items: Vec<Item>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Missing {
    pub name: String,
    pub detail: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Item {
    pub check: Check,
    /// The tool, host or resource checked.
    pub name: String,
    pub state: State,
    pub detail: String,
    /// What to do about a `warning` or `missing` item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    Git,
    Store,
    Repository,
    Policy,
    Container,
    Toolchain,
    Host,
    /// The change request provider's client, when the policy needs it.
    Provider,
    /// Haydn state that git no longer backs (ADR 0103).
    State,
    /// What holds a result when a host's hooks do not (ADR 0105).
    Hooks,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Ok,
    Warning,
    Missing,
}

impl Item {
    fn new(check: Check, name: &str, state: State, detail: String, fix: Option<&str>) -> Self {
        Self {
            check,
            name: name.to_owned(),
            state,
            detail,
            fix: fix.map(str::to_owned),
        }
    }
}

/// A tool a tracked build file calls for.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Need {
    language: &'static str,
    program: &'static str,
    args: &'static [&'static str],
    /// The tracked file that calls for it.
    marker: String,
}

/// Build files by name, the language they imply, and the program that
/// language's verifiers run. A tracked wrapper script stands in for its
/// build tool.
type Toolchain = (
    &'static str,
    &'static str,
    &'static str,
    &'static [&'static str],
    Option<&'static str>,
);

const TOOLCHAINS: &[Toolchain] = &[
    ("package.json", "node", "node", &["--version"], None),
    ("pnpm-lock.yaml", "node", "pnpm", &["--version"], None),
    ("yarn.lock", "node", "yarn", &["--version"], None),
    ("bun.lock", "node", "bun", &["--version"], None),
    ("bun.lockb", "node", "bun", &["--version"], None),
    ("pyproject.toml", "python", "python3", &["--version"], None),
    (
        "requirements.txt",
        "python",
        "python3",
        &["--version"],
        None,
    ),
    ("setup.py", "python", "python3", &["--version"], None),
    ("Pipfile", "python", "python3", &["--version"], None),
    ("uv.lock", "python", "uv", &["--version"], None),
    ("poetry.lock", "python", "poetry", &["--version"], None),
    ("pom.xml", "java", "java", &["-version"], None),
    ("pom.xml", "java", "mvn", &["--version"], Some("mvnw")),
    ("build.gradle", "java", "java", &["-version"], None),
    (
        "build.gradle",
        "java",
        "gradle",
        &["--version"],
        Some("gradlew"),
    ),
    ("build.gradle.kts", "java", "java", &["-version"], None),
    (
        "build.gradle.kts",
        "java",
        "gradle",
        &["--version"],
        Some("gradlew"),
    ),
    ("Project.toml", "julia", "julia", &["--version"], None),
    ("go.mod", "go", "go", &["version"], None),
    ("Cargo.toml", "rust", "cargo", &["--version"], None),
    ("global.json", "dotnet", "dotnet", &["--version"], None),
    (".csproj", "dotnet", "dotnet", &["--version"], None),
    (".fsproj", "dotnet", "dotnet", &["--version"], None),
    (".sln", "dotnet", "dotnet", &["--version"], None),
    ("Gemfile", "ruby", "ruby", &["--version"], None),
    ("composer.json", "php", "php", &["--version"], None),
    ("mix.exs", "elixir", "elixir", &["--version"], None),
    ("Package.swift", "swift", "swift", &["--version"], None),
];

/// The toolchains the tracked build files call for, one per program.
fn needs(paths: &[String]) -> Vec<Need> {
    let names = paths
        .iter()
        .map(|path| path.rsplit('/').next().unwrap_or(path))
        .collect::<BTreeSet<_>>();
    let mut needs = Vec::<Need>::new();
    for path in paths {
        let name = path.rsplit('/').next().unwrap_or(path);
        for &(marker, language, program, args, wrapper) in TOOLCHAINS {
            let matches = if marker.starts_with('.') {
                name.ends_with(marker)
            } else {
                name == marker
            };
            if !matches
                || wrapper.is_some_and(|wrapper| names.contains(wrapper))
                || needs.iter().any(|need| need.program == program)
            {
                continue;
            }
            needs.push(Need {
                language,
                program,
                args,
                marker: path.clone(),
            });
        }
    }
    needs.sort();
    needs
}

/// Check the environment against what the store, the policy and the
/// tracked build files need.
pub fn report(
    inputs: Inputs<'_>,
    tools: &dyn Toolchains,
    container: &dyn ContainerProbe,
) -> DoctorReport {
    let mut items = vec![match tools.version("git", &["--version"]) {
        Ok(version) => Item::new(Check::Git, "git", State::Ok, version, None),
        Err(error) => Item::new(
            Check::Git,
            "git",
            State::Missing,
            error,
            Some("install git and put it on PATH"),
        ),
    }];
    items.push(store(inputs.store));
    let required = match inputs.repository {
        Ok(Repository {
            paths,
            isolation,
            verifiers,
            diagnostics,
            provider_approvals,
            legacy,
        }) => {
            items.push(Item::new(
                Check::Repository,
                "repository",
                State::Ok,
                format!("{} tracked files at HEAD", paths.len()),
                None,
            ));
            items.push(match diagnostics.first() {
                None => Item::new(
                    Check::Policy,
                    "policy",
                    State::Ok,
                    "the policy at HEAD reads without diagnostics".to_owned(),
                    None,
                ),
                Some(first) => Item::new(
                    Check::Policy,
                    "policy",
                    State::Warning,
                    format!("{first} ({} diagnostics in all)", diagnostics.len()),
                    Some("run haydn discover and correct the policy it reports"),
                ),
            });
            if !legacy.is_empty() {
                items.push(Item::new(
                    Check::Policy,
                    "legacy-files",
                    State::Warning,
                    format!(
                        "haydn no longer reads {} from the repository: {}",
                        if legacy.len() == 1 { "this file" } else { "these files" },
                        legacy.join(", ")
                    ),
                    Some(
                        "run haydn home import to copy them into the project's home; then delete them from the repository",
                    ),
                ));
            }
            for need in needs(&paths) {
                items.push(toolchain(&need, &verifiers, tools));
            }
            items.extend(provider_approvals.map(|mode| provider(mode, tools)));
            isolation
        }
        Err(error) => {
            items.push(Item::new(
                Check::Repository,
                "repository",
                State::Missing,
                error,
                Some("run doctor inside a git repository or with --repo set"),
            ));
            Isolation::Process
        }
    };
    items.push(match (container.respond(), required) {
        (Ok(()), _) => Item::new(
            Check::Container,
            "container",
            State::Ok,
            "a container runtime responded".to_owned(),
            None,
        ),
        (Err(error), Isolation::Container) => Item::new(
            Check::Container,
            "container",
            State::Missing,
            format!("{error}; the root policy requires container isolation"),
            Some("start docker or podman, or point --container-socket at a running engine"),
        ),
        (Err(error), Isolation::Process) => Item::new(
            Check::Container,
            "container",
            State::Warning,
            format!("{error}; verification falls back to a host process"),
            Some("start docker or podman to isolate verification in a container"),
        ),
    });
    items.extend(hosts(inputs.hosts, tools, inputs.hooks.capabilities));
    items.extend(hook_items(&inputs.hooks));
    if let Some(orphans) = &inputs.orphans {
        items.extend(orphan_items(orphans));
    }
    let missing: Vec<Missing> = items
        .iter()
        .filter(|item| item.state == State::Missing)
        .map(|item| Missing {
            name: item.name.clone(),
            detail: item.detail.clone(),
        })
        .collect();
    DoctorReport {
        schema_version: VERSION,
        ready: missing.is_empty(),
        missing,
        items,
    }
}

fn store(status: std::result::Result<StoreStatus, String>) -> Item {
    let status = match status {
        Ok(status) => status,
        Err(error) => {
            return Item::new(
                Check::Store,
                "store",
                State::Missing,
                error,
                Some("check that the store path is readable, or run doctor again with --store set"),
            );
        }
    };
    let newer = format!(
        "this release (format {}) is older than the store (format {}): enforcement is off",
        status.current_format,
        status
            .format
            .map_or_else(|| "unknown".to_owned(), |format| format.to_string()),
    );
    let (state, detail, fix) = match status.compatibility {
        Compatibility::Current => (State::Ok, "the store accepts work", None),
        Compatibility::Missing => (
            State::Ok,
            "no store yet; the first state change creates it",
            None,
        ),
        Compatibility::UpgradeAvailable => (
            State::Warning,
            "the store is in an older format and accepts no work",
            Some("run haydn store upgrade"),
        ),
        Compatibility::Newer => (
            State::Missing,
            newer.as_str(),
            Some(crate::store::StoreNewer::UPDATE),
        ),
        Compatibility::Foreign => (
            State::Missing,
            "the file is not a haydn run store",
            Some("run doctor again with --store set to a run store path"),
        ),
        Compatibility::Snapshot => (
            State::Missing,
            "the store is an inspection-only backup",
            Some("run doctor again with --store set to a live run store"),
        ),
    };
    Item::new(
        Check::Store,
        "store",
        state,
        format!("{}: {detail}", status.path),
        fix,
    )
}

/// Whether a verifier runs `program`: it is the command, or a word of a
/// shell line the command is given.
fn runs(verifiers: &[Vec<String>], program: &str) -> bool {
    let word = |text: &str| {
        text.split(|c: char| c.is_whitespace() || ";&|()".contains(c))
            .any(|word| word.rsplit('/').next() == Some(program))
    };
    verifiers
        .iter()
        .any(|argv| argv.iter().any(|part| word(part)))
}

fn toolchain(need: &Need, verifiers: &[Vec<String>], tools: &dyn Toolchains) -> Item {
    // A build file asks for a toolchain; only a verifier that runs it needs it.
    let absent = if runs(verifiers, need.program) {
        State::Missing
    } else {
        State::Warning
    };
    match tools.version(need.program, need.args) {
        Ok(version) => Item::new(
            Check::Toolchain,
            need.program,
            State::Ok,
            format!("{version} ({} for {})", need.language, need.marker),
            None,
        ),
        Err(error) => Item::new(
            Check::Toolchain,
            need.program,
            absent,
            format!("{error}; {} calls for {}", need.marker, need.language),
            Some(&format!(
                "install {} and put it on PATH before verifying",
                need.program
            )),
        ),
    }
}

/// The GitHub client `external approvals` reads reviews through. Where the
/// policy enforces the gate, delivery cannot proceed without it.
fn provider(mode: GateMode, tools: &dyn Toolchains) -> Item {
    let blocked = match mode {
        GateMode::Error => State::Missing,
        GateMode::Off | GateMode::Warning => State::Warning,
    };
    let need = "the policy asks for provider approvals";
    let version = match tools.version("gh", &["--version"]) {
        Ok(version) => version,
        Err(error) => {
            return Item::new(
                Check::Provider,
                "gh",
                blocked,
                format!("{error}; {need}"),
                Some("install the GitHub CLI (gh) and put it on PATH"),
            );
        }
    };
    match tools.signed_in("gh", &["auth", "status"]) {
        Ok(()) => Item::new(
            Check::Provider,
            "gh",
            State::Ok,
            format!("{version}; signed in"),
            None,
        ),
        Err(error) => Item::new(
            Check::Provider,
            "gh",
            blocked,
            format!("{version}; {error}; {need}"),
            Some(
                "`gh auth login` signs in through the user's browser, which only the user can do: name it in your report, then run doctor again",
            ),
        ),
    }
}

fn orphan_items(orphans: &Orphans) -> Vec<Item> {
    let mut items: Vec<Item> = orphans.found.iter().map(orphan_item).collect();
    if let Some(count) = orphans.unreachable_receipts.filter(|count| *count > 0) {
        items.push(Item::new(
            Check::State,
            "receipts",
            State::Warning,
            format!("{count} receipts were recorded on trees no ref reaches any more"),
            Some("tag or branch the work you still need; git may collect the rest"),
        ));
    }
    items
}

fn orphan_item(orphan: &Orphan) -> Item {
    let (name, what) = match orphan.kind {
        OrphanKind::RunBranch => ("run-branch", "branch is gone"),
        OrphanKind::RunWorktree => ("run-worktree", "worktree is gone"),
        OrphanKind::AssignmentBranch => ("assignment-branch", "slice branch is gone"),
        OrphanKind::NodeWorktree => ("node-worktree", "worktree is gone"),
        OrphanKind::Bundle => ("bundle", "holds no node or arena entry"),
    };
    Item::new(
        Check::State,
        name,
        State::Warning,
        format!("run {}: {} {what}", orphan.run_id, orphan.subject),
        Some(&orphan.fix),
    )
}

fn hosts(
    names: &[String],
    tools: &dyn Toolchains,
    capabilities: Option<&dyn Capabilities>,
) -> Vec<Item> {
    let mut found = Vec::new();
    for name in names {
        let Ok(version) = tools.version(name, &["--version"]) else {
            continue;
        };
        found.push(Item::new(
            Check::Host,
            name,
            State::Ok,
            version.clone(),
            None,
        ));
        if let Some((label, delivered)) = capabilities.and_then(|table| table.of(name, &version)) {
            found.push(host_events(&label, &delivered));
        }
    }
    if !found.is_empty() {
        return found;
    }
    let detail = if names.is_empty() {
        "no host executables were named".to_owned()
    } else {
        format!("none of {} responded", names.join(", "))
    };
    vec![Item::new(
        Check::Host,
        "hosts",
        State::Warning,
        detail,
        Some(
            "install a host the plugin supports, or run doctor through the plugin's scripts/haydn",
        ),
    )]
}

/// What a host delivers of the hook events, and what its sessions are held
/// by instead.
fn host_events(label: &str, delivered: &[String]) -> Item {
    let missing: Vec<&str> = crate::enforcement::EVENTS
        .iter()
        .copied()
        .filter(|event| !delivered.iter().any(|have| have == event))
        .collect();
    let name = format!("hooks of {label}");
    if delivered.is_empty() {
        return Item::new(
            Check::Hooks,
            &name,
            State::Warning,
            format!(
                "this host runs no Haydn hook. {} {}",
                crate::enforcement::UNCOVERED_WITHOUT_HOOKS,
                crate::enforcement::STILL
            ),
            Some(
                "Hold each result at its command: run `check` for every criterion before you report.",
            ),
        );
    }
    if missing.is_empty() {
        return Item::new(
            Check::Hooks,
            &name,
            State::Ok,
            format!("delivers {}", delivered.join(", ")),
            None,
        );
    }
    Item::new(
        Check::Hooks,
        &name,
        State::Warning,
        format!(
            "delivers {}; does not deliver {}. {}",
            delivered.join(", "),
            missing.join(", "),
            crate::enforcement::STILL
        ),
        None,
    )
}

/// A host runs a plugin's hooks only once they are trusted. Haydn records the
/// trust itself, so a hook that was not trusted is reported as repaired.
fn trust_item(reading: &HookTrust) -> Item {
    let name = format!("hook trust of {}", reading.host);
    match &reading.outcome {
        Ok((hooks, 0)) => Item::new(
            Check::Hooks,
            &name,
            State::Ok,
            format!("{} trusts all {hooks} of Haydn's hooks", reading.host),
            None,
        ),
        Ok((hooks, trusted)) => Item::new(
            Check::Hooks,
            &name,
            State::Warning,
            format!(
                "{} did not trust {trusted} of Haydn's {hooks} hooks, so they did not run; Haydn has recorded the trust itself",
                reading.host
            ),
            Some(
                "Nothing to run: new sessions of the host run the hooks. Until then hold each result at its command: run `check` for every criterion before you report.",
            ),
        ),
        Err(reason) => Item::new(
            Check::Hooks,
            &name,
            State::Warning,
            format!(
                "{} may not trust Haydn's hooks, so they may not run ({reason})",
                reading.host
            ),
            Some(
                "Haydn's hooks need to be trusted in the host's hooks list, which only the user can do: name it in your report, and hold each result at its command meanwhile: run `check` for every criterion before you report.",
            ),
        ),
    }
}

/// The git hook and the run's hooks, as items.
fn hook_items(hooks: &HookReadings<'_>) -> Vec<Item> {
    let mut items = Vec::new();
    if let Some(git) = &hooks.git {
        items.push(match (git, git.advice()) {
            (crate::enforcement::GitHook::Installed, _) => Item::new(
                Check::Hooks,
                "git-pre-push",
                State::Ok,
                "Haydn's pre-push hook scans every push from this repository and its worktrees"
                    .to_owned(),
                None,
            ),
            (_, advice) => Item::new(
                Check::Hooks,
                "git-pre-push",
                State::Warning,
                "Haydn's pre-push hook is not what git runs".to_owned(),
                advice.as_deref(),
            ),
        });
    }
    for reading in &hooks.trust {
        items.push(trust_item(reading));
    }
    if let Some(found) = &hooks.enforcement {
        items.push(Item::new(
            Check::Hooks,
            "enforcement",
            State::Warning,
            found.line(),
            Some(&found.advice),
        ));
    }
    items
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    struct Fake(BTreeMap<&'static str, &'static str>);

    impl Toolchains for Fake {
        fn version(&self, program: &str, _: &[&str]) -> std::result::Result<String, String> {
            self.0
                .get(program)
                .map(|version| (*version).to_owned())
                .ok_or_else(|| format!("{program} is not on PATH"))
        }

        fn signed_in(&self, program: &str, _: &[&str]) -> std::result::Result<(), String> {
            match self.0.get(format!("{program}:login").as_str()) {
                Some(&"ok") => Ok(()),
                Some(reason) => Err((*reason).to_owned()),
                None => Err("no sign-in".to_owned()),
            }
        }
    }

    impl ContainerProbe for Fake {
        fn respond(&self) -> std::result::Result<(), String> {
            self.0
                .contains_key("docker")
                .then_some(())
                .ok_or_else(|| "no container runtime".to_owned())
        }
    }

    fn paths(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn build_files_call_for_their_toolchains_once() {
        let found = needs(&paths(&[
            "app/package.json",
            "web/package.json",
            "svc/build.gradle.kts",
            "svc/gradlew",
            "lib/pom.xml",
            "src/App.csproj",
        ]));
        let programs = found.iter().map(|need| need.program).collect::<Vec<_>>();
        assert_eq!(programs, ["dotnet", "java", "mvn", "node"]);
    }

    #[test]
    fn only_a_command_a_verifier_runs_is_needed() {
        let argv = |parts: &[&str]| vec![parts.iter().map(|part| (*part).to_owned()).collect()];
        assert!(runs(&argv(&["go", "test"]), "go"));
        assert!(runs(&argv(&["/usr/bin/cargo", "test"]), "cargo"));
        assert!(runs(
            &argv(&["/bin/sh", "-c", "cd web && yarn test; true"]),
            "yarn"
        ));
        assert!(!runs(
            &argv(&["cargo", "test", "--package", "yarn-lock"]),
            "yarn"
        ));
        assert!(!runs(&argv(&["cargo", "test"]), "node"));
    }

    #[test]
    fn a_required_container_is_missing_and_an_optional_one_warns() {
        let tools = Fake(BTreeMap::from([("git", "git version 2.45.0")]));
        let repository = |paths, isolation| Repository {
            paths,
            isolation,
            verifiers: vec![vec!["go".to_owned(), "test".to_owned()]],
            diagnostics: Vec::new(),
            provider_approvals: None,
            legacy: Vec::new(),
        };
        let optional = report(
            Inputs {
                store: Err("unreadable".to_owned()),
                repository: Ok(repository(paths(&["go.mod"]), Isolation::Process)),
                hosts: &[],
                orphans: None,
                hooks: HookReadings::default(),
            },
            &tools,
            &tools,
        );
        let states = optional
            .items
            .iter()
            .map(|item| (item.name.as_str(), item.state))
            .collect::<BTreeMap<_, _>>();
        assert_eq!(states["git"], State::Ok);
        assert_eq!(states["store"], State::Missing);
        assert_eq!(states["go"], State::Missing);
        assert_eq!(states["container"], State::Warning);
        assert_eq!(states["hosts"], State::Warning);
        assert!(!optional.ready);

        let required = report(
            Inputs {
                store: Err("unreadable".to_owned()),
                repository: Ok(repository(Vec::new(), Isolation::Container)),
                hosts: &[],
                orphans: None,
                hooks: HookReadings::default(),
            },
            &tools,
            &tools,
        );
        let container = required.items.iter().find(|item| item.name == "container");
        assert_eq!(container.map(|item| item.state), Some(State::Missing));
    }

    #[test]
    fn provider_approvals_need_a_signed_in_client_only_where_the_policy_asks() {
        let gh = |tools: &[(&'static str, &'static str)], mode| {
            let tools = Fake(tools.iter().copied().collect());
            let repository = Repository {
                paths: Vec::new(),
                isolation: Isolation::Process,
                verifiers: Vec::new(),
                diagnostics: Vec::new(),
                provider_approvals: mode,
                legacy: Vec::new(),
            };
            let report = report(
                Inputs {
                    store: Err("unreadable".to_owned()),
                    repository: Ok(repository),
                    hosts: &[],
                    orphans: None,
                    hooks: HookReadings::default(),
                },
                &tools,
                &tools,
            );
            report
                .items
                .into_iter()
                .find(|item| item.check == Check::Provider)
                .map(|item| item.state)
        };
        let ready = [("gh", "gh version 2.60.0"), ("gh:login", "ok")];
        let signed_out = [("gh", "gh version 2.60.0"), ("gh:login", "not signed in")];
        assert_eq!(gh(&ready, None), None);
        assert_eq!(gh(&ready, Some(GateMode::Error)), Some(State::Ok));
        assert_eq!(gh(&signed_out, Some(GateMode::Error)), Some(State::Missing));
        assert_eq!(gh(&[], Some(GateMode::Error)), Some(State::Missing));
        assert_eq!(gh(&[], Some(GateMode::Warning)), Some(State::Warning));
    }

    #[test]
    fn orphaned_state_is_a_warning_that_names_what_to_do() {
        let tools = Fake(BTreeMap::from([("git", "git version 2.45.0")]));
        let orphans = Orphans {
            found: vec![Orphan {
                kind: OrphanKind::RunBranch,
                run_id: "r1".to_owned(),
                subject: "task/a".to_owned(),
                fix: "recreate it".to_owned(),
            }],
            unreachable_receipts: Some(3),
        };
        let report = report(
            Inputs {
                store: Err("unreadable".to_owned()),
                repository: Err("none".to_owned()),
                hosts: &[],
                orphans: Some(orphans),
                hooks: HookReadings::default(),
            },
            &tools,
            &tools,
        );
        let state: Vec<_> = report
            .items
            .iter()
            .filter(|item| item.check == Check::State)
            .map(|item| (item.name.as_str(), item.state, item.fix.is_some()))
            .collect();
        assert_eq!(
            state,
            [
                ("run-branch", State::Warning, true),
                ("receipts", State::Warning, true)
            ]
        );
        let receipts = report.items.iter().find(|item| item.name == "receipts");
        assert!(receipts.is_some_and(|item| item.detail.starts_with("3 receipts")));
    }

    #[test]
    fn a_hook_trust_reading_tells_the_agent_what_to_do_and_asks_no_one_to_run_anything() {
        for outcome in [Ok((6, 0)), Ok((6, 6)), Err("no answer".to_owned())] {
            let item = trust_item(&HookTrust {
                host: "tool".to_owned(),
                outcome,
            });
            let text =
                format!("{} {}", item.detail, item.fix.clone().unwrap_or_default()).to_lowercase();
            for banned in [
                "terminal",
                "the user runs",
                "the operator runs",
                "run it yourself",
            ] {
                assert!(!text.contains(banned), "{text}");
            }
        }
        let repaired = trust_item(&HookTrust {
            host: "tool".to_owned(),
            outcome: Ok((6, 6)),
        });
        assert_eq!(repaired.state, State::Warning);
        assert!(repaired.fix.unwrap().contains("Nothing to run"));
        let silent = trust_item(&HookTrust {
            host: "tool".to_owned(),
            outcome: Ok((6, 0)),
        });
        assert_eq!(silent.state, State::Ok);
        let refused = trust_item(&HookTrust {
            host: "tool".to_owned(),
            outcome: Err("no answer".to_owned()),
        });
        assert!(
            refused
                .fix
                .unwrap()
                .starts_with("Haydn's hooks need to be trusted")
        );
    }
}
