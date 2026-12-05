# Haydn plugin

This package gives a coding agent the `haydn` command and the skills that tell it when to call it. Haydn answers engineering questions with facts computed from exact Git trees: which rules and verifiers a repository declares, what changed, what a verifier observed, and whether a candidate meets its delivery requirements.

## Skills

| Skill | Kind | Use it to |
| :--- | :--- | :--- |
| `haydn`, `plan`, `build`, `review` | Routers | Enter an area of work: each lists its non-negotiable triggers, routes a request to its playbook, indexes the principles and states the report contract. |
| `bugfix`, `feature`, `refactor`, `investigate`, `research`, `shape`, `ticket`, `review-change`, `security`, `performance` | Playbooks | Follow the numbered method for one kind of request. |
| `how`, `why`, `impact`, `design`, `interrogate`, `evaluate`, `red-green`, `measure`, `prevent`, `recall`, `parallel`, `ship`, `environment`, `lever`, `drive`, `formal` | Techniques | Apply one technique on its own trigger, even when nobody asked for it. |
| `principle-*` | Principles | Apply one engineering principle when it can change a decision; the model loads them, the slash menu does not show them. |
| `worker` | Internal | Give every Haydn role the operator rules and the return contract. |

`skills.toml` lists every skill and its kind. A skill names another as `haydn:NAME`; the package renders that as `haydn-NAME` for hosts that install skills into one shared directory (OpenCode, `.agents/skills`) and as `skill://NAME` for Oh My Pi. Every role loads `haydn:worker` first; `haydn-reviewer` runs independent reviews from a released packet.

## Layout

- `skills/NAME/SKILL.md`: the skill. A skill that calls Haydn carries `scripts/haydn`, and each carries the references it links.
- `agents/`: the roles, in the host's native format.
- `skills/NAME/scripts/install.sh`: downloads the release executables for this plugin's version, checked against `scripts/SHA256SUMS` when the package carries it.
- `libexec/`: the Haydn executables, only in packages built from source.
- `AGENTS.md`: a section to add to a repository's `AGENTS.md` for agents that cannot load skills. It is not part of any package.

Skills call Haydn through `scripts/haydn`, which also passes the coding-agent instruction file names (`AGENTS.md`, `CLAUDE.md`, `CLAUDE.local.md`, `GEMINI.md`) to `discover`. The wrapper uses, in order: `HAYDN_BIN`; `libexec/haydn`; the release cache in `${HAYDN_HOME:-~/.local/share/haydn}/VERSION/bin`; `haydn` on `PATH` when it reports this version; and otherwise runs `install.sh` once to fill the cache. `install.sh` also links `${XDG_BIN_HOME:-~/.local/bin}/haydn` to the cached version, so operator commands run as `haydn` in a terminal, and the wrapper re-points that link when the plugin moves to a new version. It never replaces a `haydn` that is not its own link, never edits shell profiles, and `HAYDN_NO_LINK=1` turns linking off. Hook calls never download or link.

## Operator commands

`approve`, `revise-scope`, `revise-task`, `revise-policy`, `decide`, `dispose-finding`, `gates propose`, `gates approve`, `checkpoint`, `evaluate prepare`, an attested `evaluate record`, `deliver`, `external approve` and `external approve-group` ask for confirmation at an interactive terminal. The skills show you the exact command and wait; run it yourself. `haydn` in your terminal is the link above; without it, run the wrapper `skills/haydn/scripts/haydn` by its absolute path.

An agent may record a restriction proposal with `propose-restriction` when an error recurs. Proposals are advisory; `restrictions` lists them, and you adopt one by running `revise-policy` on its candidate policy.

Verification runs best in a local Docker or Podman container with an approved runner image that already contains the repository's toolchain. Docker is recommended, not required: `approve --runtime process` (or `auto` when no container client responds) runs the verifier as a host process in a scratch checkout, with a warning, and the receipt records that weaker isolation. A root policy can demand containers with `[verification] isolation = "container"`. Run state lives in `~/.local/state/haydn` unless you pass `--store`.
