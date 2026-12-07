---
name: formal
description: "Use when a flow, retry, state machine or concurrency risk is worth a model, or to draw its states or a statechart. State rules, check them."
---

# Model a flow, state the rules, chart the breaks

Never mandatory: use it where a bug costs most and tests reach least. `scripts/haydn` is in this skill's directory; the formats and examples are in [properties](references/properties.md).

1. **Write each rule in the reader's words**, one line each, and have them agree to it. Give it a name (`no-lost-update`). Never weaken a rule to make it hold; a weaker rule is a decision to log.
2. **Pick the tool** the repository or ecosystem uses: TLA+ with TLC, Lean, an SMT solver, property tests on the real code ([research-first](references/principles.md#research-first)). Haydn ships none: install it into the runner environment (`haydn:environment`). The tool computes the graph and violations; you write the labels.
3. **Register it** as a lever (`haydn:lever`): `lever = { kind = "formal", covers = ["CODE/THE/MODEL/ABSTRACTS"], properties = ["no-lost-update"], chart = "states.mmd" }` with a `report` format. Files go under `levers/ID/` in the project's home (the run sees `.haydn/levers/ID/`). Removing or renaming a property is a policy change: log a decision naming it, and adopt the policy with `revise-policy`.
4. **Print one status per property** as JUnit, SARIF or metrics. A property the report skips, bounds or omits is `unchecked`: unverified, never green. Print each broken property's counterexample, and the chart, between evidence markers on stderr.
5. **Hold delivery on each rule**: `scripts/haydn criterion add --id ID --lever LEVER --property NAME "statement"`. When the user stated or approved the rule, log it with `haydn log --kind ruling --quote-last-user-turn` and add `--ruling`: the criterion links that ruling and the report quotes it.
6. **Qualify each property**: `scripts/haydn check LEVER --fault PATCH`, a patch that breaks it. The model must go red; a property no patch breaks is a tautology.
7. **Each counterexample becomes a code test.** A broken property adds "the code reproduces counterexample DIGEST of NAME". Write a verifier on the real code that fails on the baseline, bind it with `scripts/haydn criterion bind --id ID --check VERIFIER` (never the model), then fix the code. A model fix does not fix code: when a property turns green and only the lever's files changed, log `haydn log --kind decision "NAME was wrong" --because "why"`.
8. **Draw the chart for the reader**: their words for the states, the states that break a rule marked, the shortest path to each violation. Haydn stores it and `scripts/haydn report` links it.

Report each rule's status, each counterexample and its code test, the chart, the faults caught, what the model leaves out (sizes, fairness, abstractions) and what stayed unchecked.
