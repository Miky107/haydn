---
name: plan
description: Entry point for understanding code and deciding what to build: routes to how and why answers, research, shaping and technical tickets. Use before a change whose approach is open, or when nothing will be edited (diseña, planifica, define una idea, qué librería, compara opciones, documentación, historia).
---

# Understand and plan

Produce an answer, a design or tickets that rest on what the repository and its documents say. Changes no product code; `haydn:build` does that. `scripts/haydn` is in this skill's directory. Where it cannot run (no Git repository, no commit), do the step with your own tools and mark that evidence as unrecorded.

## Non-negotiables

Each line is a trigger and the skill to load with the Skill tool before acting on it.

- How code works or where something happens → `haydn:how`.
- Why code is the way it is, or why it behaves so → `haydn:why`. A runtime value is observed with a debugger in batch mode, a logpoint or a test, never deduced.
- An earlier run, decision or note may cover it → `haydn:recall`.
- A design moves a contract, owner, boundary or data shape → `haydn:design`.
- You are about to claim nothing uses something, or size a change → `haydn:impact`.
- A claim about complexity, analyzer findings, tests or coverage cites a recorded `scripts/haydn check VERIFIER` run of a tool the repository declares → `haydn:measure`.
- A costly or disputed design → `haydn:interrogate`.
- Each acceptance criterion names the check that would fail without it → `haydn:red-green`.

## Playbooks

Before choosing, run `scripts/haydn extension list --repo . --policy-ref HEAD`; a team playbook that covers the request comes first (`extension show`).

| The request | Skill |
| --- | --- |
| How or why something works | `haydn:investigate` |
| Which library, approach or technique; sources that disagree; does it exist already | `haydn:research` |
| A vague idea, "what should we build", requirements to settle | `haydn:shape` |
| Design, plan, specify, split or write tickets | `haydn:ticket` |

Load the playbook, copy its steps into your task list, and mark each with its evidence or why it does not apply. Comment on or update a ticket only through a draft the operator approves, as `haydn:haydn` describes.

## Principles

Read the leaf skill before applying a principle; apply the one that can change a decision. A repository rule always wins.

- `haydn:principle-state-assumptions`: readings that give different results.
- `haydn:principle-subtract-first`: before adding a file, module or dependency.
- `haydn:principle-one-owner`: a rule that already lives somewhere.
- `haydn:principle-name-the-data`: types and invalid states first.
- `haydn:principle-values-then-effects`: decisions mixed with effects.
- `haydn:principle-pattern-needs-scenario`: before an abstraction.
- `haydn:principle-readable-call-site`: extracting or naming a function.
- `haydn:principle-smallest-change`: every changed line has a criterion.
- `haydn:principle-preserve-consumers`: changing what others use.
- `haydn:principle-migrate-then-delete`: replacing a route you own.
- `haydn:principle-real-artifact`: before saying it works.
- `haydn:principle-test-can-fail`: adding or trusting a test.
- `haydn:principle-never-weaken-checks`: a check loosened.
- `haydn:principle-explain-the-number`: before quoting a measurement.
- `haydn:principle-unknown-is-a-result`: what is unverified.
- `haydn:principle-research-first`: before choosing an approach.
- `haydn:principle-new-fact-per-attempt`: two failed fixes, one premise.
- `haydn:principle-fix-at-the-boundary`: a mistake that recurs.

## Report

- Name each principle or technique skill that changed a decision, and what it changed. Cite only skills loaded this session.
- Every fact cites its command output or receipt; mark the rest as inference or unverified.

## Subagents

Every subagent for a Haydn step is a `haydn-*` role, never a general-purpose one: `haydn-investigator`, `haydn-designer`, `haydn-implementer`, `haydn-adversary`, `haydn-evaluator` or `haydn-reviewer`. Give it a task packet (the commit, the question or slice, the criteria, the paths it may read and write, the return it owes); it loads `haydn:worker` first. Without subagents, perform the role yourself and say that independence is missing.
