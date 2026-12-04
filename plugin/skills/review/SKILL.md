---
name: review
description: Entry point for judging a change: routes to the change, security and performance reviews, with findings at exact locations. Use before merge or for an opinion on a diff (revisa, audita, seguridad, rendimiento).
---

# Review

Review a candidate: a finding names an exact location, the condition that triggers it and its consequence. Edits nothing unless asked. `scripts/haydn` is in this skill's directory. Where it cannot run, do the step with your own tools and mark that evidence as unrecorded.

## Non-negotiables

Trigger → the skill to load before acting.

- Research first, before any action: PRs, history, comments, docs, the web; record each finding with `scripts/haydn log --kind finding "TEXT" --source SRC` → `haydn:principle-research-first`.
- The bar is the run's recorded criteria (`scripts/haydn status`); with none, a touched unit that ends above its bar and no better than on base, by checks with declared reports, is a finding.
- Tests, snapshots, expected outputs, CI or lint settings changed → `haydn:principle-never-weaken-checks`, their diff first.
- A finding is only suspected: prove it with `scripts/haydn check VERIFIER --probe-file LOCAL=PATH`, or report it as a hypothesis → `haydn:interrogate`.
- A claim about complexity, analyzer findings, tests or coverage cites a recorded `scripts/haydn check VERIFIER` run of a tool the repository declares → `haydn:measure`. A pass labeled `weak: N sites`, or an open survivor in `scripts/haydn report`, is not strength.
- A claim that consumers are unaffected → `haydn:impact`.
- Design quality or taste is in question, or working code looks heavier than needed → `haydn:taste`, then `haydn:judo` to compete a simpler formulation.
- The diff edits AGENTS.md, rules, skills or spec docs, or prose states a checkable rule → `haydn:enforce-not-prose`.
- A runtime value matters: observe it, never deduce it → `haydn:why`.
- A finding is about what a user sees → `haydn:environment`, an application check.
- No check covers a behavior, or the change touches concurrency or retries → build an instrument: `haydn:lever`, `haydn:drive` for an app, `haydn:formal` for a model.
- The run's policy requires an independent review, or the review is done → `haydn:evaluate`. A released packet goes to the reviewer verbatim: Haydn checks its hash against the launch, and a paraphrased or trimmed brief is not independent.
- Before reporting, every cited location passes `scripts/haydn validate-review`.

## Playbooks

Before following one, `scripts/haydn playbook show STEM` prints it with the team's changes applied; follow that. A team playbook of its own that fits the request: `playbook list`, then `playbook use FILE`.

| The request | Skill |
| --- | --- |
| Review a branch, diff or pull request | `haydn:review-change` |
| Authentication, authorization, secrets, input handling, dependencies | `haydn:security` |
| Faster, cheaper, or a performance claim | `haydn:performance` |

Load the playbook; its steps are guidance, never copied.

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
