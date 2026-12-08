---
name: plan
description: "Decide what to build and understand code before editing: design, research, shaping, tickets (diseña, planifica, define una idea, qué librería, compara opciones, documentación, historia)."
---

# Understand and plan

Produce an answer, a design or tickets that rest on what the repository and its documents say. Changes no product code; `haydn:build` does that. `scripts/haydn` is in this skill's directory; where it cannot run, do the step yourself and mark the evidence unrecorded.

## Triggers

- Before any action: research → [research-first](references/principles.md#research-first).
- A reversible choice → [state-assumptions](references/principles.md#state-assumptions); never ask.
- How code works or where something happens → `haydn:how`. Why it is so or behaves so → `haydn:why`.
- An earlier run, decision or note may cover it → `haydn:recall`.
- A design moves a contract, owner, boundary or data shape, or running something could settle a fork → `haydn:design`.
- Claiming nothing uses something, or sizing a change → `haydn:impact`.
- A claim about complexity, analyzers, tests or coverage → `haydn:measure`.
- A costly or disputed design → `haydn:interrogate`.
- Each acceptance criterion needs the check that would fail without it → `haydn:red-green`.
- A request with several asks: route each ask to its skill and carry out each; planning one part is not a reason to end the turn while the next step is yours.
- Delegate only for its own context, permissions or independence: a `haydn-*` role, which differs in permissions and in what it must not see.

## Playbooks

Run `scripts/haydn playbook show STEM` and follow what it prints.

| The request | Skill |
| --- | --- |
| How or why something works | `haydn:investigate` |
| Which library, approach or technique; sources that disagree; does it exist already | `haydn:research` |
| A vague idea, "what should we build", requirements to settle | `haydn:shape` |
| Design, plan, specify, split or write tickets | `haydn:ticket` |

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
- [explain-the-number](references/principles.md#explain-the-number): quoting a measurement.
- [unknown-is-a-result](references/principles.md#unknown-is-a-result): what is unverified.
- [research-first](references/principles.md#research-first): choosing an approach.

## Report

Write for the user in plain words: what changed, what is verified, what is still pending, and what is only inferred. Leave out ids, commands, receipts, skill and principle names and Haydn's internal names unless the user asks; an agent taking over gets them in a handoff.
