---
name: build
description: Changes code through evidence-first playbooks - features, bug fixes, refactors and stopping repeated mistakes - with a failing check before the change and acceptance criteria that hold delivery. Use when asked to implement, add, change, fix, debug, refactor or clean up code, open a pull request or fix its CI and review comments, or to stop a mistake from happening again or to work several tickets in parallel (implementa, agrega, arregla, corrige, refactoriza, responde los comentarios del PR, tickets en paralelo, parallel).
---

# Build and fix

Make the smallest change that meets every criterion, and prove it.

These steps are yours to follow with or without the tool. Where a step names a `scripts/haydn` command and it cannot run (not a Git repository, no commit, no executable), do the step with your own tools and mark that evidence as unrecorded.

`scripts/haydn` is in this skill's own directory.

## Record before you edit

First, when the request can be read in ways that give different results (to what precision? which users? what on failure?) and the code, tests and documents do not settle it, ask one question with your recommendation and wait. Do not choose for the user and mention it afterwards.

In a Git repository with a commit, whether or not it configures Haydn, do this before the first edit:

1. On the default branch, `git switch -c task/NAME`.
2. `scripts/haydn start`, unless the session start names an open run.
3. `scripts/haydn criterion import TICKET.md` when there is a ticket or specification; otherwise `scripts/haydn criterion add --id ID --check VERIFIER "behavior"` for each required behavior. The check must observe what the criterion says: a criterion about an endpoint, a command or a screen needs [an application check](references/app-checks.md), not a unit test.
4. Write the failing check and run it: `scripts/haydn check VERIFIER`. Without a declared verifier: `scripts/haydn check NAME --source FILE -- COMMAND ARGS`, with a command the repository documents in FILE.

On `no_runner`, do what it says: a missing [environment](references/environment.md) is yours to write; a missing container engine is the user's. When the user corrects you, record it with `scripts/haydn notes add --kind correction`; when it names `earlier_corrections`, follow prevent it. Run the same `check` after the change; its output is your evidence, so do not also run the command by hand. The haydn skill covers delivery and every refusal.

## Prove it as its user sees it

When a criterion is about a request, a command or a screen, [check the running application](references/app-checks.md).

## Choose a playbook

Before choosing, run `scripts/haydn extension list --repo . --policy-ref HEAD`; a team playbook that covers the request comes first, read with `extension show`.

| The request | Playbook |
| --- | --- |
| Something fails, regressed or behaves wrongly | [bug fix](references/playbook-bugfix.md) |
| New or changed behavior | [feature](references/playbook-feature.md) |
| Restructure without changing behavior | [refactor](references/playbook-refactor.md) |
| Open a pull request, fix its CI, answer review comments | [ship](references/playbook-ship.md) |
| Several tickets or slices, in parallel or unattended | [several slices](references/playbook-orchestrate.md) |
| The same mistake again, or a correction to remember | [prevent it](references/playbook-prevent.md) |

Follow the matching playbook before you act: it is a section of this skill (also a file under `references/`). Copy its steps into your task list, and mark each with its evidence or why it does not apply. [Change cases](references/cases-change.md) cover situations inside any playbook: preserved behavior, consumers, configurations, retries, releases, changed tests. [Principles](references/principles.md) apply to all of them; [roles](references/roles.md) say when to delegate.
