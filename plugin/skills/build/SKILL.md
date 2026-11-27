---
name: build
description: Changes code through evidence-first playbooks - features, bug fixes, refactors and stopping repeated mistakes - with a failing check before the change and acceptance criteria that hold delivery. Use when asked to implement, add, change, fix, debug, refactor or clean up code, or to stop a mistake from happening again (implementa, agrega, arregla, corrige, refactoriza).
---

# Build and fix

Make the smallest change that meets every criterion, and prove it.

These steps are yours to follow with or without the tool. Where a step names a `scripts/haydn` command and it cannot run (not a Git repository, no commit, no executable), do the step with your own tools and mark that evidence as unrecorded.

Before choosing, run `scripts/haydn extension list --repo . --policy-ref HEAD`; a team playbook that covers the request comes first, read with `extension show`.

| The request | Playbook |
| --- | --- |
| Something fails, regressed or behaves wrongly | [bug fix](references/playbook-bugfix.md) |
| New or changed behavior | [feature](references/playbook-feature.md) |
| Restructure without changing behavior | [refactor](references/playbook-refactor.md) |
| The same mistake again, or a correction to remember | [prevent it](references/playbook-prevent.md) |

Read the matching playbook before you act, copy its steps into your task list, and mark each with its evidence or why it does not apply. [Principles](references/principles.md) apply to all of them; [roles](references/roles.md) say when to delegate.

When files change in a Git repository, the haydn skill starts or continues the run that records the evidence.
