---
name: plan
description: "Decide what to build and understand code before editing: design, research, shaping, tickets (diseña, planifica, define una idea, qué librería, compara opciones, documentación, historia)."
---

# Understand and plan

Produce an answer, a design or tickets that rest on what the repository and its documents say. Changes no product code; `haydn:build` does that. `scripts/haydn` is in this skill's directory; where it cannot run, do the step yourself and mark the evidence unrecorded.

## Triggers

- Before any action: research → `haydn:principle-research-first`.
- A reversible choice → `haydn:principle-state-assumptions`; never ask.
- How code works or where something happens → `haydn:how`. Why it is so or behaves so → `haydn:why`.
- An earlier run, decision or note may cover it → `haydn:recall`.
- A design moves a contract, owner, boundary or data shape, or running something could settle a fork → `haydn:design`.
- Claiming nothing uses something, or sizing a change → `haydn:impact`.
- A claim about complexity, analyzers, tests or coverage → `haydn:measure`.
- A costly or disputed design → `haydn:interrogate`.
- Each acceptance criterion needs the check that would fail without it → `haydn:red-green`.
- A request with several asks: route each ask to its skill and carry out each; planning one part is not a reason to end the turn while the next step is yours.
- A subagent is a `haydn-*` role that loads `haydn:worker`, never a general-purpose one.

## Playbooks

Run `scripts/haydn playbook show STEM` and follow what it prints.

| The request | Skill |
| --- | --- |
| How or why something works | `haydn:investigate` |
| Which library, approach or technique; sources that disagree; does it exist already | `haydn:research` |
| A vague idea, "what should we build", requirements to settle | `haydn:shape` |
| Design, plan, specify, split or write tickets | `haydn:ticket` |

## Principles

Apply the principle that can change a decision; its skill says how. A repository rule wins.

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
- `haydn:principle-explain-the-number`: quoting a measurement.
- `haydn:principle-unknown-is-a-result`: what is unverified.
- `haydn:principle-research-first`: choosing an approach.

## Report

Name each principle or technique skill that changed a decision, and what it changed; cite only skills loaded this session. Every fact cites its command output or receipt; mark the rest as inference or unverified.
