---
name: build
description: "Change code with evidence, routed to its playbook and the checks that hold delivery. Use whenever code will change (agrega, arregla, corrige, cambia el código, responde los comentarios del PR, en paralelo)."
---

# Build and fix

Make the smallest change that meets every criterion, and prove it. The bar is the recorded criteria (`scripts/haydn status`), never the kickoff text. `scripts/haydn` is in this skill's directory; where it cannot run, do the step yourself and mark the evidence unrecorded.

## Triggers

- Before any action: research → [research-first](references/principles.md#research-first).
- A reversible choice → [state-assumptions](references/principles.md#state-assumptions); never ask.
- Before the first edit: a task branch, a run, every criterion recorded → `haydn:red-green`.
- The change crosses a function or module boundary, or moves a contract → `haydn:design`; competing whole implementations → `haydn:arena`.
- Claiming nothing uses something, or changing a signature, default or output → `haydn:impact`.
- A claim about complexity, analyzers, tests or coverage → `haydn:measure`.
- A runtime value matters → `haydn:why`. Two fixes sharing a premise failed → [new-fact-per-attempt](references/principles.md#new-fact-per-attempt).
- The user corrects you or a mistake recurs → `haydn:prevent`. The run ends or the user says reflect → `haydn:reflect`.
- A criterion about an endpoint, command or screen, or `no_runner` → `haydn:environment`.
- You think you are done → `haydn:evaluate`.
- A request with several asks: route each ask to its skill and carry out each; finishing one part is not a reason to end the turn while the next step is yours. A goal the evidence may not reach is pursued, not gated → `haydn:red-green`.
- Delegate only for its own context, permissions or independence: a `haydn-*` role, which differs in permissions and in what it must not see.

## Playbooks

Run `scripts/haydn playbook show STEM` and follow what it prints.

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

Apply the principle that can change a decision; its section says how. A repository rule wins.

- [state-assumptions](references/principles.md#state-assumptions): a request read two ways.
- [subtract-first](references/principles.md#subtract-first): before adding code.
- [one-owner](references/principles.md#one-owner): a rule that lives elsewhere.
- [name-the-data](references/principles.md#name-the-data): types before flow.
- [values-then-effects](references/principles.md#values-then-effects): decisions mixed with effects.
- [pattern-needs-scenario](references/principles.md#pattern-needs-scenario): before an abstraction.
- [readable-call-site](references/principles.md#readable-call-site): naming an extraction.
- [smallest-change](references/principles.md#smallest-change): every line has a criterion.
- [preserve-consumers](references/principles.md#preserve-consumers): changing what others use.
- [migrate-then-delete](references/principles.md#migrate-then-delete): replacing your own route.
- [real-artifact](references/principles.md#real-artifact): before saying it works.
- [test-can-fail](references/principles.md#test-can-fail): trusting a test.
- [never-weaken-checks](references/principles.md#never-weaken-checks): a check loosened.
- [explain-the-number](references/principles.md#explain-the-number): quoting a measurement.
- [unknown-is-a-result](references/principles.md#unknown-is-a-result): what is unverified.
- [new-fact-per-attempt](references/principles.md#new-fact-per-attempt): two failed fixes, one premise.
- [fix-at-the-boundary](references/principles.md#fix-at-the-boundary): a recurring mistake.

## Report

Write for the user in plain words: what changed, what is verified, what is still pending, and what is only inferred. Leave out ids, commands, receipts, skill and principle names and Haydn's internal names unless the user asks; an agent taking over gets them in a handoff.
