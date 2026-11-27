---
name: design
description: Develops a design decision for a repository change from its existing architecture, rules and primary sources before code is written. Use when the user asks how to build, structure or change something, wants a new repository or tool designed, or asks for an ADR.
---

# Develop a design decision

A design is only as good as the facts it rests on. Establish the facts with Haydn first, then reason about the options.

Follow the [design and tickets playbook](references/playbook-ticket.md) when the outcome is a decision or tickets.

## 1. Establish what applies

Run these commands first, once for each repository the change touches. A new repository with no commit has no tree to pin: say so, take the rules from the repositories it must fit with, and run `discover` on it after its first commit.

1. Pin the baseline: `scripts/haydn review --repo . --base BASE_REF --candidate BASE_REF` returns its tree ID. Use that tree ID from here on.
2. Run `scripts/haydn discover --repo . --policy-ref BASE_TREE --scope PATH` for each area the change touches. Add `--intent TERM` (for example `test`, `lint`, `build`) to narrow the search.
3. Read each cited rule and instruction with `scripts/haydn read-source --repo . --tree BASE_TREE --path PATH`. Quote the rule you rely on. A rule you did not read does not constrain the design, and a rule you only remember is not evidence.

## 2. Map the affected code

- Find where comparable changes already live. Read the code; prefer existing patterns over new ones.
- Trace the consumers of every contract the change touches: callers, wire and stored formats, configuration, tests.
- For C or C++ symbols, the operator can resolve definitions with `definitions` (see `scripts/haydn definitions --help`).

## 3. Settle open questions with evidence

For each factual question that could change the choice, check in this order: existing code and tests, project documentation, upstream primary sources. Record what you checked and what follows. When only an experiment can settle a question and the task allows it, record a bounded experiment in a run (see [design experiments](../../references/coordinator.md#design-experiments)) and run its attempts yourself. Otherwise say what the experiment needs instead of guessing the result.

## 4. Compare options

Present the smallest feasible change and the meaningful alternatives. For each, state placement, dependencies, compatibility, which rules it satisfies, and which consumers change. Ground examples in this repository. When the user is choosing, present one material decision at a time and recommend one option.

## 5. Record the decision

Preserve the user's choices and the unresolved prerequisites. If an assumption needs a consequential decision, stop there and say what can continue without it. Write or update an ADR when the repository keeps them or the user asks.

The design is ready when every rule it relies on is cited from the pinned tree and every affected consumer is named. Implementation then continues with the `verify` skill.
