---
name: review
description: "Judge a change, routed to the change, security and performance reviews. Use before merge or for an opinion on a diff (revisa, audita, seguridad, rendimiento)."
---

# Review

Review a candidate: a finding names an exact location, the condition that triggers it and its consequence. Edits nothing unless asked. The bar is the run's recorded criteria (`scripts/haydn status`). `scripts/haydn` is in this skill's directory; where it cannot run, do the step yourself and mark the evidence unrecorded.

## Triggers

- Before any action: research → `haydn:principle-research-first`.
- A reversible choice → `haydn:principle-state-assumptions`; never ask.
- Tests, snapshots, expected outputs, CI or lint settings changed → `haydn:principle-never-weaken-checks`, their diff first.
- A finding is only suspected → `haydn:interrogate`.
- A claim about complexity, analyzers, tests or coverage → `haydn:measure`.
- A claim that consumers are unaffected → `haydn:impact`.
- Design quality or taste is in question, or working code looks heavier than needed → `haydn:taste`, then `haydn:judo`.
- The diff edits AGENTS.md, rules, skills or spec docs, or prose states a checkable rule → `haydn:enforce-not-prose`.
- A runtime value matters → `haydn:why`. A finding is about what a user sees → `haydn:environment`.
- No check covers a behavior, or the change touches concurrency or retries → `haydn:lever`, `haydn:drive` for an app, `haydn:formal` for a model.
- The run's policy requires an independent review, or the review is done → `haydn:evaluate`.
- Before reporting, every cited location passes `scripts/haydn validate-review`.
- A subagent is a `haydn-*` role that loads `haydn:worker`, never a general-purpose one.

## Playbooks

Run `scripts/haydn playbook show STEM` and follow what it prints.

| The request | Skill |
| --- | --- |
| Review a branch, diff or pull request | `haydn:review-change` |
| Authentication, authorization, secrets, input handling, dependencies | `haydn:security` |
| Faster, cheaper, or a performance claim | `haydn:performance` |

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
- `haydn:principle-real-artifact`: before saying it works.
- `haydn:principle-test-can-fail`: trusting a test.
- `haydn:principle-never-weaken-checks`: a check loosened.
- `haydn:principle-explain-the-number`: quoting a measurement.
- `haydn:principle-unknown-is-a-result`: what is unverified.
- `haydn:principle-research-first`: choosing an approach.
- `haydn:principle-fix-at-the-boundary`: a recurring mistake.

## Report

Name each principle or technique skill that changed a decision, and what it changed; cite only skills loaded this session. Every fact cites its command output or receipt; mark the rest as inference or unverified.
