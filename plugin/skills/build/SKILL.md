---
name: build
description: Entry point for changing code with evidence: routes each change to its playbook and to the checks that hold delivery. Use whenever code in a repository will change (agrega, arregla, corrige, cambia el código, responde los comentarios del PR, en paralelo).
---

# Build and fix

Make the smallest change that meets every criterion, and prove it. `scripts/haydn` is in this skill's directory; where it cannot run, do the step with your own tools and mark that evidence unrecorded.

## Non-negotiables

Trigger → the skill to load with the Skill tool before acting.

- Before the first edit: a task branch, `scripts/haydn start` unless a run is open, every criterion recorded → `haydn:red-green`.
- The change crosses a function or module boundary, or moves a contract → `haydn:design`.
- About to claim nothing uses something, or change a signature, default or output → `haydn:impact`.
- A claim about complexity, analyzer findings, tests or coverage cites a recorded `scripts/haydn check VERIFIER` run of a declared tool, not a reading → `haydn:measure`.
- A runtime value matters: observe it (debugger in batch mode, logpoint, test) and record it as a `check`; never deduce it → `haydn:why`.
- Two fixes sharing a premise failed: observe the premise next → `haydn:principle-new-fact-per-attempt`.
- The user corrects you, or a mistake recurs → `haydn:prevent`.
- A criterion about an endpoint, command or screen, or `no_runner` → `haydn:environment`.
- Earlier work may exist → `haydn:recall`.
- You think you are done → `haydn:evaluate`.

## Playbooks

First run `scripts/haydn extension list --repo . --policy-ref HEAD`; a team playbook that covers the request comes first.

| The request | Skill |
| --- | --- |
| Something fails, regressed or behaves wrongly | `haydn:bugfix` |
| New or changed behavior | `haydn:feature` |
| Restructure without changing behavior | `haydn:refactor` |
| Open a pull request, fix its CI, answer review comments | `haydn:ship` |
| Several tickets or slices, in parallel or unattended | `haydn:parallel` |
| The same mistake again | `haydn:prevent` |

Copy the playbook's steps into your task list and mark each with its evidence. When readings of the request give different results the repository does not settle, ask one question first. Runs and delivery are in `haydn:haydn`.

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
