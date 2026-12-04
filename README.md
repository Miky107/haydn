<div align="center">

<img src="assets/haydn.svg" width="112" alt="Haydn: a white outline of a conductor's hand gripping a baton" />

# Haydn

**Deterministic engineering facts for the coding agent you already use.**

_Conduct the change. Prove it. Deliver it._

[Getting started](#getting-started) · [How it works](#how-it-works) · [Workflows](#workflows) · [Development](#development)

</div>

---

A coding agent reasons well, but it still infers many things it should look up. It guesses which tests apply, recalls a file from an earlier read, judges whether a diff touched a contract, and reports a verification it never ran. **Haydn replaces those guesses with commands that return facts.**

Haydn is a local CLI plus a plugin. The CLI computes answers from exact Git trees: the rules and verifiers a repository declares, what changed between two trees, which functions and callers a change affects, what an isolated verifier observed, and whether a candidate meets its delivery requirements. The plugin's skills tell the agent when to call each command. The model keeps the judgment, and Haydn supplies the evidence.

The core knows nothing about models or hosts. One plugin source is packaged for Claude Code, Codex, Cursor, OpenCode, Oh My Pi, and any agent that reads `.agents/skills`.

## See it in practice

| Your request | What Haydn establishes |
| :--- | :--- |
| “What do I have to run before this is done?” | The verifiers and rules this repository declares for the touched paths, read from the pinned policy tree. |
| “Review this branch.” | Tree IDs for base and candidate, the changed functions and callers, and review findings whose cited lines are checked against those trees. |
| “Did the tests pass?” | A receipt from an approved runner in an isolated container, tied to the exact candidate tree, or a recorded refusal. |
| “Is this getting more complex?” | Per-function complexity changes between two trees, with coverage gaps for unsupported languages. |
| “Did this change weaken a test?” | Every change between the two trees that touches what verifies it: tests, expected outputs, policy, pipeline and environment. |
| “Don't forget requirement X.” | An acceptance criterion on the run, which holds delivery until a check or a person shows it on that exact tree. |
| “Get an independent review.” | A pinned packet for a fresh reviewer that has none of the implementer's reasoning, validated on return. |
| “Can we ship it?” | The delivery requirements still open for that candidate, so the operator records delivery only when they are met. |

> **The agent decides what to do. Haydn decides what is true.**

## How it works

<div align="center">

**Discover → Pin → Verify → Review → Deliver**

</div>

1. **Discover.** Read the repository's own rules, verifiers, and instruction files from a pinned policy tree.
2. **Pin.** Resolve refs once to Git tree IDs, so every later fact refers to the same content.
3. **Verify.** Reserve a declared verifier. The operator approves the runner, and Haydn launches it in isolation and records a receipt.
4. **Review.** Compute structural and complexity facts, write findings, and validate each cited location against the trees. Optionally hand a released packet to an independent reviewer.
5. **Deliver.** Compare the evidence with the run's requirements. The operator records delivery at an interactive terminal.

Every command prints one JSON document. A refusal is evidence, not an obstacle: the skills tell the agent to report it, not to retry with different inputs. Decisions that grant authority, such as approving a runner, revising scope, attesting a review, or delivering, are operator commands that ask for confirmation at a terminal. The agent shows you the exact command and waits.

## Workflows

| Skill | Kind | Use it to |
| :--- | :--- | :--- |
| `haydn`, `plan`, `build`, `review` | Routers | Enter an area of work: each lists its non-negotiable triggers, routes a request to its playbook, indexes the principles and states the report contract. |
| `bugfix`, `feature`, `refactor`, `investigate`, `research`, `shape`, `ticket`, `review-change`, `security`, `performance` | Playbooks | Follow the numbered method for one kind of request. |
| `how`, `why`, `impact`, `design`, `interrogate`, `evaluate`, `red-green`, `measure`, `prevent`, `recall`, `parallel`, `ship`, `environment` | Techniques | Apply one technique on its own trigger, even when nobody asked for it. |
| `principle-*` | Principles | Apply one engineering principle when it can change a decision; the model loads them, the slash menu does not show them. |
| `worker` | Internal | Give every Haydn role the operator rules and the return contract. |

`plugin/skills.toml` lists every skill with its kind; `scripts/validate-packages.py` holds each to its budget and checks that every skill a document names exists ([ADR 0067](docs/adr/0067-routers-and-leaf-skills.md)). A team adds its own method as a pinned extension, not as a new skill. Hosts that install all skills into one directory (OpenCode and `.agents/skills`) name them `haydn`, `haydn-plan`, `haydn-bugfix` and so on.

### Try asking

> Use Haydn to review `feature/csv-export` against `main`. Pin both trees and cite only locations that validate.

Or:

> Use Haydn to verify this branch with the repository's own test command, then tell me what is still missing before delivery.

## Getting started

Install Haydn from its marketplace. Nothing is compiled on your machine: the
first time a skill runs, its `scripts/haydn` wrapper downloads the executables
for your platform (macOS or Linux, arm64 or x86-64) from the GitHub release
that matches the plugin version. It checks the archive against the SHA256SUMS
published with the plugin and keeps it in `~/.local/share/haydn/VERSION/`.

The repository is private, so installing needs an account with access to it.
Sign in with the GitHub CLI (`gh auth login`, then `gh auth setup-git` so that
`git` can clone over HTTPS). The commands below and the first download use that
sign-in.

### Claude Code

```sh
claude plugin marketplace add miguelcsx/haydn
claude plugin install haydn@haydn
```

Invoke `/haydn:haydn`, `/haydn:plan`, `/haydn:build` or `/haydn:review`, or ask in plain language.

### Codex

```sh
codex plugin marketplace add miguelcsx/haydn --ref marketplace
codex plugin add haydn@haydn
```

Start a new chat and invoke `$haydn`, `$plan`, `$build` or `$review`.

### Oh My Pi

```sh
omp plugin marketplace add miguelcsx/haydn
omp plugin install haydn@haydn
```

Oh My Pi installs the same package as Claude Code. Its extension adds a
`/haydn` command that runs any Haydn command with its arguments unchanged,
for example `/haydn status --run RUN_UUID`.

### Cursor

Add `https://github.com/miguelcsx/haydn` on the `marketplace` branch as a
plugin marketplace, or install the package locally:

```sh
git clone --depth 1 --branch marketplace https://github.com/miguelcsx/haydn.git /tmp/haydn
cp -R /tmp/haydn/plugins/cursor ~/.cursor/plugins/local/haydn
```

### OpenCode

```sh
gh api -H 'Accept: application/vnd.github.raw' repos/miguelcsx/haydn/contents/plugin/scripts/install.sh | sh -s -- --opencode
```

This installs the executables and puts the skills and the `haydn-reviewer`
agent in `~/.config/opencode`.

### Any agent with Agent Skills

```sh
gh api -H 'Accept: application/vnd.github.raw' repos/miguelcsx/haydn/contents/plugin/scripts/install.sh | sh -s -- --agents
```

The skills land in `~/.agents/skills`.

### Agents without skills

For an agent that reads `AGENTS.md` but cannot load skills, install the
executables with `--link` (below) and add Haydn's section to the
repository's `AGENTS.md`:

```sh
gh api -H 'Accept: application/vnd.github.raw' repos/miguelcsx/haydn/contents/plugin/AGENTS.md >> AGENTS.md
```

The section names the read-only commands, points the agent at
`haydn version --json` for the rest, and keeps operator commands at the
terminal. It is shorter than the skills and does not replace them.

### Executables only

The same script installs just the executables into
`${HAYDN_HOME:-${XDG_DATA_HOME:-~/.local/share}/haydn}/VERSION/bin` and links
`${XDG_BIN_HOME:-~/.local/bin}/haydn` to that version:

```sh
gh api -H 'Accept: application/vnd.github.raw' repos/miguelcsx/haydn/contents/plugin/scripts/install.sh | sh
```

`--link DIR` links `DIR/haydn` instead, and `--no-link` (or `HAYDN_NO_LINK=1`)
links nothing. A `haydn` that is not Haydn's own link, such as a `cargo
install` or a development build, is left in place with a warning. When the
directory is not on your `PATH`, the script prints the line to add to your
shell profile once; it never edits that profile.

Set `HAYDN_BIN` to make every skill use another `haydn` executable.

### From source

You need Rust (edition 2024) and Go 1.27.4 for the bundled complexity
providers. `scripts/package.py HOST` builds a package with the executables in
`libexec/`, which the wrapper prefers over any download:

```sh
python3 scripts/package.py claude      # claude, codex, cursor, opencode, omp, agents
claude --plugin-dir dist/claude/haydn
```

Without Go, build the executables yourself and pass the directory that holds
`haydn`, `haydn-structural`, `haydn-complexity` and `haydn-go-complexity`
with `--binaries DIR`.

`python3 scripts/package.py marketplace` writes the tree that the release
workflow publishes on the `marketplace` branch.

### Everyday use

There is nothing to configure when a container runtime is running. Ask for
work in a repository:

1. At session start the agent is told which run is open, or to open one before
   it changes files.
2. It runs the repository's check in an image built from `.haydn/Dockerfile`.
   When the repository has none, the agent writes it from the repository's own
   build setup.
3. Haydn approves the container run and records delivery by itself. It asks you
   when the check would run on your machine, when the change writes or modifies
   `.haydn/`, or when it leaves the run's scope. Merging and pushing stay yours.
4. A new session on the same checkout and branch continues the run.

To confirm things yourself, set `approval = "manual"` under `[verification]`,
`confirmation = "manual"` under `[delivery]`, or `[automation]` in
`~/.config/haydn/config.toml`.

### Operator commands

Approvals, resumes and checkpoints run in your terminal, and the agent shows
them as `haydn ...`. The first time a skill runs Haydn, the plugin downloads
the release and links `${XDG_BIN_HOME:-~/.local/bin}/haydn` to it; a new plugin
version re-points that link. If `~/.local/bin` is not on your `PATH`, Haydn
says so once with the line to add. When the link cannot be made (you set
`HAYDN_NO_LINK=1`, another `haydn` is already there, or the package bundles
its executables in `libexec/`), call the plugin's wrapper,
`skills/haydn/scripts/haydn`, by its absolute path, with `--store` if the run
uses one.

### Requirements at run time

Verification runs best in a local Docker or Podman container with an approved runner image that already contains the repository's toolchain. Docker is recommended, not required: `approve --runtime process` (or `auto` when no container client responds) runs the verifier as a host process in a scratch checkout, with a warning, and the receipt records that weaker isolation. A host process also runs under what limits the platform can apply: CPU time up to the deadline, open files, a process allowance, memory (`memory_mib`, 256 MiB by default; Linux only, because macOS does not enforce it) and no network (`unshare` on Linux, `sandbox-exec` on macOS). The receipt lists each as `enforcement` and says `not enforced`, with the reason, for any it could not apply. A host process gets a scratch `HOME` and only `PATH=/usr/local/bin:/usr/bin:/bin:/opt/homebrew/bin`, after the directories you name with `setup runner --tool` or `--path`; a verifier whose program is elsewhere exits 127, and the approval prompt shows the `PATH`. A root policy can demand containers with `[verification] isolation = "container"`. Run state lives in `~/.local/state/haydn/runs.sqlite3` unless you pass `--store FILE.sqlite3`. After installing a release that changes the store format, run `haydn store upgrade`; `haydn store backup --to PATH` writes an inspection-only copy. The core calls no network service and needs no API key; only the plugin wrapper downloads the release, once per version, and `external approvals` runs the GitHub CLI (`gh`, with its own sign-in) to read a pull request's reviews. Haydn never reads a token and never writes to GitHub.

## What's inside

| Component | Purpose |
| :--- | :--- |
| **Core** (`crates/`) | Hexagonal Rust workspace. `haydn-core` and `haydn-analysis` hold discovery, pinning, review facts, run state, and verification behind ports, with no knowledge of models or hosts. Adapters (system, SQLite, Git, OCI runtimes, providers) live in the `haydn-adapters-*` crates; `haydn-cli` wires them into the binaries. |
| **Providers** (`providers/`) | Structural facts (tree-sitter), complexity for Rust, C-family, and Go, and C/C++ definitions through an approved clangd image. |
| **Plugin** (`plugin/`) | The single source for skills, shared references, the reviewer role, the `scripts/haydn` wrapper, and the host manifests. |
| **Packaging** (`scripts/package.py`) | One host table that turns the plugin source into each host's layout. |
| **Design** (`docs/`) | Architecture, workflows, tool contracts, security, validation, and the ADRs. |

## Development

```sh
cargo build --release
cargo test
cargo clippy --all-targets -- -D warnings
python3 scripts/package.py claude             # bundles haydn with its complexity providers
python3 scripts/validate-packages.py          # core boundary, plugin source, built packages
python3 evals/routing.py                      # each request ranks its own skill
python3 evals/behavior.py                     # real sessions graded from tool calls; spends tokens
python3 evals/usage.py --since 14d            # how your own agent sessions used Haydn
for suite in conformance discovery structural complexity dependencies scope_revisions definitions repository_metrics usage_report; do
  HAYDN_TEST_BINARY=dist/claude/haydn/libexec/haydn PYTHONPATH=tests python3 tests/$suite.py
done
```

The suites use the packaged binary because the complexity tests need the providers installed next to it. Tests that launch container verifiers need Docker and a runner (`HAYDN_TEST_RUNNER`) and are skipped without one; `tests/process_runner.py` needs neither; `tests/host_handoff.py` drives installed hosts. See [validation](docs/validation.md).

`validate-packages.py` fails if the core names a coding agent or model vendor, if `haydn-core` or `haydn-analysis` touches the filesystem, processes, or an adapter, or depends on an adapter crate, the CLI, SQLite, or temporary files, if a skill calls a command the CLI does not have, or if two host packages differ in anything but their layout. With Claude Code installed, also run `claude plugin validate dist/claude/haydn`.

Start with the [design overview](docs/README.md), [ADR 0051 · Harness-neutral host contract](docs/adr/0051-harness-neutral-host-contract.md), and [ADR 0052 · Hexagonal core](docs/adr/0052-hexagonal-core-and-composition-root.md).

---

<div align="center">

<img src="assets/haydn.svg" width="40" alt="" />

**Haydn**: conduct the change, prove it, deliver it.

</div>
