---
name: plan
description: Understands code and decides what to build - investigates how and why something works, designs changes, and writes or splits technical tickets with observable acceptance criteria. Use when asked how or why something works, how we should design or add support for something, to plan, specify, estimate scope, write or review a ticket or issue to choose a library, approach or technique, or which of two sources is right (documentation, mocks), or to settle a vague idea about what to build (investiga, diseña, planifica, define una idea, qué librería, compara opciones, documentación, ticket, historia), or before a change whose approach is open. Changes no product code; use build for that.
---

# Understand and plan

Produce an answer, a design or tickets that rest on what the repository and its documents actually say.

These steps are yours to follow with or without the tool. Where a step names a `scripts/haydn` command and it cannot run (not a Git repository, no commit, no executable), do the step with your own tools and mark that evidence as unrecorded.

`scripts/haydn` is in this skill's own directory. Before choosing, run `scripts/haydn extension list --repo . --policy-ref HEAD`; a team playbook that covers the request comes first, read with `extension show`.

| The request | Playbook |
| --- | --- |
| How or why something works | [investigation](references/playbook-investigate.md) |
| Which library, approach or technique; sources that disagree; does it already exist | [research](references/playbook-research.md) |
| A vague idea, "what should we build", requirements to settle | [shape](references/playbook-shape.md) |
| Design, plan, specify, split or write tickets | [design and tickets](references/playbook-ticket.md) |

Follow the matching playbook before you act: it is a section of this skill (also a file under `references/`). Copy its steps into your task list, and mark each with its evidence or why it does not apply. [Design cases](references/cases-design.md) say what to do in common situations and which command gives each fact. [Principles](references/principles.md) apply to all of them; [roles](references/roles.md) say when to delegate.

Comment on or update a ticket only through a draft the operator approves, as the haydn skill describes.
