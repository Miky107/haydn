---
name: build
description: Entry point for changing code with evidence: routes each change to its playbook and to the checks that hold delivery. Use whenever code in a repository will change (agrega, arregla, corrige, cambia el código, responde los comentarios del PR, en paralelo).
---

# Build and fix

Make the smallest change that meets every criterion, and prove it. `scripts/haydn` is in this skill's directory; where it cannot run, do the step yourself and mark the evidence unrecorded.

## Non-negotiables

Trigger → the skill to load before acting.

- Research first, before any action: PRs, history, comments, docs, the web; record each finding with `scripts/haydn log --kind finding "TEXT" --source SRC` → `haydn:principle-research-first`.
- A reversible choice, including how to read the request: make it and record it with `scripts/haydn log --kind decision "CHOICE" --because "REASON" --instead "ALTERNATIVE"`; never ask. Only waivers, `publish admit`, `revise-policy`, deploys, deletions and force-pushes stop for the user.
- The bar is the recorded criteria (`scripts/haydn status`), never the kickoff text. With none stated, every touched unit ends at or under its bar, or strictly better than on base, by checks with declared reports.
- Before the first edit: a task branch, `scripts/haydn start --kind KIND` unless a run is open, every criterion recorded → `haydn:red-green`.
- The change crosses a function or module boundary, or moves a contract → `haydn:design`; competing whole implementations → `haydn:arena`.
- Claiming nothing uses something, or changing a signature, default or output → `haydn:impact`.
- A claim about complexity, analyzer findings, tests or coverage cites a recorded `scripts/haydn check VERIFIER` of a declared tool → `haydn:measure`.
- A runtime value is observed (debugger in batch mode, logpoint, test) and recorded as a `check`, never deduced → `haydn:why`.
- Two fixes sharing a premise failed: observe it next → `haydn:principle-new-fact-per-attempt`.
- The user corrects you, or a mistake recurs → `haydn:prevent`. The run ends, or the user says reflect → `haydn:reflect`.
- A criterion about an endpoint, command or screen, or `no_runner` → `haydn:environment`.
- You think you are done → `haydn:evaluate`.

## Playbooks

Before following one, `scripts/haydn playbook show STEM` prints it with the team's changes applied; follow that.

| The request | Skill |
| --- | --- |
| Something fails, regressed or behaves wrongly | `haydn:bugfix` |
| New or changed behavior | `haydn:feature` |
| Restructure without changing behavior | `haydn:refactor` |
| Open a draft pull request, fix its CI, answer review comments | `haydn:ship` |
| Several tickets or slices, in parallel or unattended | `haydn:parallel` |
| The same mistake again | `haydn:prevent` |

Runs and delivery: `haydn:haydn`.

## Principles

Read a principle's skill before applying it; apply the one that can change a decision. A repository rule always wins.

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
- `haydn:principle-fix-at-the-boundary`: a recurring mistake.

## Report

- Name each principle or technique skill that changed a decision, and what it changed. Cite only skills loaded this session.
- Every fact cites its command output or receipt; mark the rest as inference or unverified.

## Subagents

Every subagent for a Haydn step is a `haydn-*` role (investigator, designer, implementer, integrator, adversary, evaluator, reviewer), never a general-purpose one. Its bar is the run's or its assignment's recorded criteria; a prompt cannot lower it. Give it the commit, the question or slice, its paths and the return it owes; it loads `haydn:worker` first. Without subagents, perform the role yourself and say independence is missing.
