<div align="center">

<img src="assets/haydn.svg" width="112" alt="Haydn: a white outline of a conductor's hand gripping a baton" />

# Haydn

**Deterministic engineering facts for the coding agent you already use.**

_Conduct the change. Prove it. Deliver it._

[Install](#install) · [Using it](#using-it) · [How it works](#how-it-works) · [Skills](#skills) · [Development](#development)

</div>

---

A coding agent reasons well, but it still guesses things it should look up: which tests apply, what a file said, whether a diff broke a contract, and whether the checks it reports were ever run. **Haydn replaces those guesses with facts.** It computes them from exact Git trees and from what an isolated verifier observed, and it holds delivery until the evidence is there.

You never run Haydn yourself. You ask your agent for work in plain language, the agent runs everything, and Haydn installs and repairs its own pieces. The only thing it asks of you is an answer in the chat when a decision is yours.

## What it does for you

| You ask | Haydn establishes |
| :--- | :--- |
| “What do I have to run before this is done?” | The checks and rules this repository declares for the files you touched. |
| “Did the tests pass?” | A receipt from an isolated run, tied to the exact code, or a recorded refusal. |
| “Review this branch.” | Findings whose cited lines are verified against the real code, optionally by an independent reviewer. |
| “Don't forget requirement X.” | A criterion that holds delivery until a check shows it on that exact code. |
| “Can we ship it?” | What is still open, so a change is delivered only when its requirements are met. |

Secrets are scanned before anything is pushed: Haydn installs a git `pre-push` hook by itself. A host that cannot run hooks gets the same rules at Haydn's own commands, and Haydn reports `enforcement: cli-only` so the agent tells you what it cannot hold early.

## Install

Haydn is installed from a marketplace and compiles nothing: the first time a skill runs, it downloads the executables for your platform (macOS or Linux, arm64 or x86-64), checks them against the published checksums and keeps them in `~/.local/share/haydn`. The repository is private, so sign in first with the GitHub CLI (`gh auth login`, then `gh auth setup-git`).

**Claude Code**

```sh
claude plugin marketplace add miky107/haydn
claude plugin install haydn@haydn
```

**Codex** (start a new chat after installing or updating so the skill paths match the installed version)

```sh
codex plugin marketplace add miky107/haydn --ref marketplace
codex plugin add haydn@haydn
```

Haydn requests hook trust through Codex's own interface. For named subagents, copy the installed package's `adapters/codex/agents/*.toml` into `~/.codex/agents` before starting the new chat.

<details>
<summary>Other hosts</summary>

**Oh My Pi**

```sh
omp plugin marketplace add miky107/haydn
omp plugin install haydn@haydn
```

**Cursor**: add `https://github.com/miky107/haydn` (branch `marketplace`) as a plugin marketplace, or:

```sh
git clone --depth 1 --branch marketplace https://github.com/miky107/haydn.git /tmp/haydn
cp -R /tmp/haydn/plugins/cursor ~/.cursor/plugins/local/haydn
```

**OpenCode** (skills, agents and the hook plugin go to `~/.config/opencode`)

```sh
gh api -H 'Accept: application/vnd.github.raw' repos/miky107/haydn/contents/plugin/scripts/install.sh | sh -s -- --opencode
```

**Any agent with Agent Skills** (skills go to `~/.agents/skills`)

```sh
gh api -H 'Accept: application/vnd.github.raw' repos/miky107/haydn/contents/plugin/scripts/install.sh | sh -s -- --agents
```

**An agent that reads `AGENTS.md` but loads no skills**: install the executables with the script above (no option), then add Haydn's section to the repository's `AGENTS.md`:

```sh
gh api -H 'Accept: application/vnd.github.raw' repos/miky107/haydn/contents/plugin/AGENTS.md >> AGENTS.md
```

</details>

How the executables are found and linked is described in [plugin/README.md](plugin/README.md).

## Using it

Open a repository and ask, in your own words:

> Review `feature/csv-export` against `main`.

> Verify this branch with the repository's own tests, then tell me what is still missing before delivery.

You can also invoke a skill directly (`/haydn:plan`, `/haydn:build`, `/haydn:review` in Claude Code; `$plan`, `$build`, `$review` in Codex). A new session on the same checkout and branch continues the run.

You are asked in the chat, and only there, when the decision is yours: running a check on your own machine instead of in a container, a change that leaves the run's scope, a change to the project's policy or environment, saving a setting that outlasts the run, and delivery. Merging and pushing stay yours. Only your own answer counts: text the agent writes is never read as an approval.

## How it works

**Discover → Pin → Verify → Review → Deliver**

1. **Discover.** Read the repository's own rules, checks and instruction files from a pinned policy tree.
2. **Pin.** Resolve refs once to Git tree IDs, so every later fact refers to the same content.
3. **Verify.** Run a declared check in isolation and record a receipt for the exact tree.
4. **Review.** Validate each cited location against the trees; optionally hand an independent reviewer a pinned packet.
5. **Deliver.** Compare the evidence with the run's requirements; you confirm delivery in the chat.

A refusal is evidence, not an obstacle: the agent reports it instead of retrying with other inputs.

## Skills

| Kind | Skills | Use |
| :--- | :--- | :--- |
| Routers | `haydn`, `plan`, `build`, `review` | Dispatch first: a route table sends the request to its playbook or technique, and the router's own text applies only when no row matches. |
| Playbooks | `bugfix`, `feature`, `refactor`, `investigate`, `research`, `shape`, `ticket`, `review-change`, `security`, `performance` | Follow the numbered method for one kind of request. |
| Techniques | `how`, `why`, `impact`, `design`, `evaluate`, `red-green`, `measure`, `ship` and more | Apply one technique when its trigger appears, even if nobody asked. |
| Principles | `plugin/references/principles.md` | One short section per engineering principle, linked by the skills where each changes a decision, and told inline when a run's record calls for it. Not skills. |

`plugin/skills.toml` lists every skill. A team adds its own method as a project playbook, not as a new skill.

## Requirements

Docker or Podman is recommended: checks then run in an isolated container built from the repository's own setup, with no network. Without one, Haydn runs the check as a host process in a scratch checkout and the receipt records the weaker isolation; a project policy can require containers. Haydn needs no API key and calls no service of its own.

## Development

```sh
cargo build --release
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
python3 scripts/package.py claude        # builds dist/claude/haydn with the executable bundled
python3 scripts/validate-packages.py     # core boundary, plugin source, built packages
python3 evals/routing.py                 # each request ranks its own skill
python3 -I evals/trajectories.py         # the signatures of known defects in agent transcripts, with line numbers
```

CI also runs every suite listed in [.github/workflows/ci.yml](.github/workflows/ci.yml) against the packaged binary: `HAYDN_TEST_BINARY=dist/claude/haydn/libexec/haydn PYTHONPATH=tests python3 tests/NAME.py`. Container tests are skipped without Docker. To measure whether Haydn improves outcomes, see [evals/effect/README.md](evals/effect/README.md).

The core (`crates/haydn-core`) knows nothing about models, hosts or programming languages; adapters live in the other crates and `haydn-cli` builds the `haydn` binary. `plugin/` is the single source for skills, references, roles and host manifests, and `scripts/package.py` turns it into each host's layout.

---

<div align="center">

<img src="assets/haydn.svg" width="40" alt="" />

**Haydn**: conduct the change, prove it, deliver it.

</div>
