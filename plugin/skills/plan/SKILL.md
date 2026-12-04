---
name: plan
description: Entry point for understanding code and deciding what to build: routes to explanations, research, shaping and tickets. Use before an open-approach change or when nothing will be edited (diseña, planifica, define una idea, qué librería, compara opciones, documentación, historia).
---

# Understand and plan

Produce an answer, a design or tickets that rest on what the repository and its documents say. Changes no product code; `haydn:build` does that. `scripts/haydn` is in this skill's directory. Where it cannot run (no Git repository, no commit), do the step with your own tools and mark that evidence as unrecorded.

## Non-negotiables

Trigger → the skill to load before acting.

- Research first, before any action: PRs, history, comments, docs, the web; record each finding with `scripts/haydn log --kind finding "TEXT" --source SRC` → `haydn:principle-research-first`.
- A reversible choice, including how to read the request: make it and record it with `scripts/haydn log --kind decision "CHOICE" --because "REASON" --instead "ALTERNATIVE"`; never ask. Only waivers, `publish admit`, `revise-policy`, deploys, deletions and force-pushes stop for the user.
- How code works or where something happens → `haydn:how`.
- Why code is the way it is, or why it behaves so → `haydn:why`. A runtime value is observed with a debugger in batch mode, a logpoint or a test, never deduced.
- An earlier run, decision or note may cover it → `haydn:recall`.
- A design moves a contract, owner, boundary or data shape, or a fork running something could settle → `haydn:design`.
- You are about to claim nothing uses something, or size a change → `haydn:impact`.
- A claim about complexity, analyzer findings, tests or coverage cites a recorded `scripts/haydn check VERIFIER` run of a tool the repository declares → `haydn:measure`.
- A costly or disputed design → `haydn:interrogate`.
- Each acceptance criterion names the check that would fail without it → `haydn:red-green`.
- An open question is a graph node, never a line in prose: `scripts/haydn graph add --kind decision [--parent ID] "QUESTION"`. Ask `graph next`'s `decisions` one at a time and answer with `graph decide --by ruling|record|operator`. What `graph plan` reports in fog is not planned; never size or start it.
- A published or shared interface with consumers to move: expand, migrate each consumer, then contract (`graph add --kind expand|migrate|contract --migration ID`); contract cannot fire early.
- A design that moves a boundary: `scripts/haydn design record --moves-boundary --seams WHERE` before any criterion, show the seams to the user, propose its edges as data and run `scripts/haydn design check --proposed FILE`.

## Playbooks

Before following one, `scripts/haydn playbook show STEM` prints it with the team's changes applied; follow that. A team playbook of its own that fits the request: `playbook list`, then `playbook use FILE`.

| The request | Skill |
| --- | --- |
| How or why something works | `haydn:investigate` |
| Which library, approach or technique; sources that disagree; does it exist already | `haydn:research` |
| A vague idea, "what should we build", requirements to settle | `haydn:shape` |
| Design, plan, specify, split or write tickets | `haydn:ticket` |

Load the playbook; its steps are guidance, never copied. Comment on or update a ticket only through a draft the operator approves, as `haydn:haydn` describes.

## Principles

Read the leaf skill before applying a principle; apply the one that can change a decision. A repository rule always wins.

- `haydn:principle-state-assumptions`: a request read two ways.
- `haydn:principle-subtract-first`: before adding code.
- `haydn:principle-one-owner`: a rule that lives elsewhere.
- `haydn:principle-name-the-data`: types before flow.
- `haydn:principle-values-then-effects`: decisions mixed with effects.
- `haydn:principle-pattern-needs-scenario`: before an abstraction.
- `haydn:principle-readable-call-site`: naming an extraction.
- `haydn:principle-smallest-change`: every line has a criterion.
- `haydn:principle-preserve-consumers`: changing what others use.
- `haydn:principle-migrate-then-delete`: replacing your own route.
- `haydn:principle-real-artifact`: before saying it works.
- `haydn:principle-test-can-fail`: trusting a test.
- `haydn:principle-never-weaken-checks`: a check loosened.
- `haydn:principle-explain-the-number`: quoting a measurement.
- `haydn:principle-unknown-is-a-result`: what is unverified.
- `haydn:principle-research-first`: choosing an approach.
- `haydn:principle-new-fact-per-attempt`: two failed fixes, one premise.
- `haydn:principle-fix-at-the-boundary`: a recurring mistake.

## Report

- Name each principle or technique skill that changed a decision, and what it changed. Cite only skills loaded this session.
- Every fact cites its command output or receipt; mark the rest as inference or unverified.

## Subagents

Every subagent for a Haydn step is a `haydn-*` role (investigator, designer, implementer, adversary, evaluator, reviewer), never a general-purpose one. Its bar is the recorded criteria; a prompt cannot lower it. Give it the commit, the question or slice, its paths and the return it owes; it loads `haydn:worker` first. Without subagents, perform the role yourself and say that independence is missing.
