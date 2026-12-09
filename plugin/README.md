# Haydn plugin

This package gives a coding agent the `haydn` command and the skills that tell it when to call it. Haydn answers engineering questions with facts computed from exact Git trees: which rules and verifiers a repository declares, what changed, what a verifier observed, and whether a candidate meets its delivery requirements.

## Skills

| Skill | Kind | Use it to |
| :--- | :--- | :--- |
| `haydn`, `plan`, `build`, `review` | Routers | Dispatchers: each opens with a route table that sends the request to its playbook or technique through the Skill tool, and applies its own text only when no row matches. |
| `bugfix`, `feature`, `refactor`, `investigate`, `research`, `shape`, `ticket`, `review-change`, `security`, `performance` | Playbooks | Follow the numbered method for one kind of request. |
| `how`, `why`, `impact`, `design`, `interrogate`, `evaluate`, `red-green`, `measure`, `prevent`, `recall`, `parallel`, `ship`, `environment`, `lever`, `drive`, `formal` | Techniques | Apply one technique on its own trigger, even when nobody asked for it. |
| `worker` | Internal | Give every Haydn role the operator rules and the return contract. |

`skills.toml` lists every skill and its kind. The engineering principles are not skills: each is a section of `references/principles.md`, which the leaf skills and `worker` link and which Haydn's triggers quote when a run's record calls for one. A skill names another as `haydn:NAME`; the package renders that as `haydn-NAME` for hosts that install skills into one shared directory (OpenCode, `.agents/skills`) and as `skill://NAME` for Oh My Pi. Every role loads `haydn:worker` first; `haydn-reviewer` runs independent reviews from a released packet.

## Layout

- `skills/NAME/SKILL.md`: the skill. A skill that calls Haydn carries `scripts/haydn`, and each carries the references it links.
- `agents/`: the roles, in the host's native format.
- `skills/NAME/scripts/install.sh`: downloads the release executables for this plugin's version, checked against `scripts/SHA256SUMS` when the package carries it.
- `libexec/`: the Haydn executables, only in packages built from source.
- `AGENTS.md`: a section to add to a repository's `AGENTS.md` for agents that cannot load skills. It is not part of any package.

Skills call Haydn through `scripts/haydn`, which also passes the coding-agent instruction file names (`AGENTS.md`, `CLAUDE.md`, `CLAUDE.local.md`, `GEMINI.md`) to `discover`. The wrapper uses, in order: `HAYDN_BIN`; `libexec/haydn`; the release cache in `${HAYDN_HOME:-~/.local/share/haydn}/VERSION/bin`; `haydn` on `PATH` when it reports this version; and otherwise runs `install.sh` once to fill the cache. `install.sh` also links `${XDG_BIN_HOME:-~/.local/bin}/haydn` to the cached version, so `haydn` resolves for every process the agent starts, and the wrapper re-points that link when the plugin moves to a new version. It never replaces a `haydn` that is not its own link, never edits shell profiles, and `HAYDN_NO_LINK=1` turns linking off. Hook calls never download or link.

## Operator commands

`approve`, `revise-scope`, `deliver` and the others `haydn COMMAND --help` lists are run by the agent and apply: Haydn asks the user nothing. A change that weakens how the work is judged applies too and is disclosed in status, delivery and the report. Marking a change ready, merging, closing and reopening stay the user's. Without the link above, the agent runs the wrapper `skills/haydn/scripts/haydn` by its absolute path.

## Settings

`~/.config/haydn/config.toml` holds the user's settings. Haydn asks the user nothing: it approves a container run, records a delivery that meets its policy and applies every operator command the agent runs. Run state lives in `~/.local/state/haydn/runs.sqlite3` unless the agent passes `--store`.
