---
name: review
description: "Judge a change, routed to the change, security and performance reviews. Use before merge or for an opinion on a diff (revisa, audita, seguridad, rendimiento)."
---

# Review

Review a candidate: a finding names an exact location, the condition that triggers it and its consequence. Edits nothing unless asked. The bar is the run's recorded criteria (`scripts/haydn status`). `scripts/haydn` is in this skill's directory; where it cannot run, do the step yourself and mark the evidence unrecorded.

## Triggers

- Before any action: research → [research-first](references/principles.md#research-first).
- A reversible choice → [state-assumptions](references/principles.md#state-assumptions); never ask.
- Tests, snapshots, expected outputs, CI or lint settings changed → [never-weaken-checks](references/principles.md#never-weaken-checks), their diff first.
- A finding is only suspected → `haydn:interrogate`.
- A claim about complexity, analyzers, tests or coverage → `haydn:measure`.
- A claim that consumers are unaffected → `haydn:impact`.
- Design quality or taste is in question, or working code looks heavier than needed → `haydn:taste`, then `haydn:judo`.
- The diff edits AGENTS.md, rules, skills or spec docs, or prose states a checkable rule → `haydn:enforce-not-prose`.
- A runtime value matters → `haydn:why`. A finding is about what a user sees → `haydn:environment`.
- No check covers a behavior, or the change touches concurrency or retries → `haydn:lever`, `haydn:drive` for an app, `haydn:formal` for a model.
- The run's policy requires an independent review, or the review is done → `haydn:evaluate`.
- Before reporting, every cited location passes `scripts/haydn validate-review`.
- Delegate only for its own context, permissions or independence: a `haydn-*` role, which differs in permissions and in what it must not see.

## Playbooks

Run `scripts/haydn playbook show STEM` and follow what it prints.

| The request | Skill |
| --- | --- |
| Review a branch, diff or pull request | `haydn:review-change` |
| Authentication, authorization, secrets, input handling, dependencies | `haydn:security` |
| Faster, cheaper, or a performance claim | `haydn:performance` |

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
- [research-first](references/principles.md#research-first): choosing an approach.
- [fix-at-the-boundary](references/principles.md#fix-at-the-boundary): a recurring mistake.

## Report

Write for the user in plain words: what changed, what is verified, what is still pending, and what is only inferred. Leave out ids, commands, receipts, skill and principle names and Haydn's internal names unless the user asks; an agent taking over gets them in a handoff.
