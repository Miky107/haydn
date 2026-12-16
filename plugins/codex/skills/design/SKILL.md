---
name: design
description: "Use when a change crosses a function or module boundary or moves a contract, owner or data shape. Compare two designs on the same scenarios first."
---

# Design before editing

Done when the chosen design names its contracts, owners and the scenarios that will verify it, and the rejected alternative says why. `scripts/haydn` is in this skill's directory.

1. **Read the rules** that bind it: `scripts/haydn discover --repo . --policy-ref HEAD --scope PATH`, then read each cited rule. A rule you only remember is not evidence.
2. **Write the scenarios**: event, conditions, expected response, and the check that would observe it. Include compatibility, migration and rollback where a scenario depends on them.
3. **Find the owner** of each rule the change touches ([one-owner](references/principles.md#one-owner)) and the consumers it affects (`haydn:impact`).
4. **Compare at least two shapes** on the same scenarios: contracts, ownership, boundaries, what each hides, which dependency each adds, the cost to reverse. Prefer the direct solution unless a named variation needs more ([pattern-needs-scenario](references/principles.md#pattern-needs-scenario), [name-the-data](references/principles.md#name-the-data)). Keep decisions apart from effects ([values-then-effects](references/principles.md#values-then-effects)).
5. **A fork you could settle by running something gets a prototype, never a question** (`haydn:arena`). **Several plausible whole implementations?** Compete them in an arena, two by default, never asking the user to pick blind.
6. **Costly or hard to reverse?** Get an independent proposal from a `haydn-designer` with the same criteria and constraints, then challenge the winner with `haydn:interrogate`; the report discloses the decision.
7. **Only an experiment can decide?** Run a bounded one: the decision, the alternatives under the same conditions, a control and a limit on effort ([design experiments](references/coordinator.md#design-experiments)).
8. **Record** the decision, the rejected options and the open assumptions; propose an ADR when the choice persists.

[Design cases](references/cases-design.md) cover common situations. The scenarios become the criteria the implementation must meet (`haydn:red-green`).
