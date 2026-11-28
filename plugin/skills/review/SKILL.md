---
name: review
description: Reviews a change, branch, diff or pull request for intent, weakened checks, risk, design, security and performance, with findings tied to exact locations. Use when asked to review, audit, check a PR, assess security or performance, or measure whether something got faster (revisa, audita, seguridad, rendimiento). Reports findings and edits nothing unless asked.
---

# Review

A finding names an exact location, the condition that triggers it and its consequence.

These steps are yours to follow with or without the tool. Where a step names a `scripts/haydn` command and it cannot run (not a Git repository, no commit, no executable), do the step with your own tools and mark that evidence as unrecorded.

`scripts/haydn` is in this skill's own directory. Before choosing, run `scripts/haydn extension list --repo . --policy-ref HEAD`; a team playbook that covers the request comes first, read with `extension show`.

| The request | Playbook |
| --- | --- |
| Review a branch, diff or pull request | [review](references/playbook-review.md) |
| Authentication, authorization, secrets, input handling, dependencies | [security](references/playbook-security.md) |
| Faster, cheaper, or a performance claim | [performance](references/playbook-performance.md) |

Follow the matching playbook before you act: it is a section of this skill (also a file under `references/`). Copy its steps into your task list, and mark each with its evidence or why it does not apply. [Review cases](references/cases-review.md) say what to do in common situations and which command gives each fact. [Principles](references/principles.md) apply to all of them; [roles](references/roles.md) say when to delegate.

When a finding is about what a user sees, [check the running application](references/app-checks.md) instead of inferring it.

For a run that requires independent review, follow the packet contract in the review playbook.
