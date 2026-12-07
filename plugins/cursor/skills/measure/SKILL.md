---
name: measure
description: "Use when a claim rests on a number - complexity, coverage, analyzer findings, test counts, speed. Cite a recorded check, not a reading."
---

# Measure with instruments

A claim about complexity, analyzer findings, tests or coverage cites the result of a recorded `scripts/haydn check VERIFIER` run, not a reading of the code. Haydn knows no language: the repository's own tools measure. `scripts/haydn` is in this skill's directory.

1. **Find the declared tool**: `scripts/haydn discover --repo . --policy-ref HEAD --intent TERM`, for example `--intent coverage` or `--intent lint`. The verifier is an ecosystem tool the repository declares: a complexity meter such as lizard, a linter or analyzer emitting SARIF, ast-grep or semgrep rules for structural questions, the test runner, a coverage tool.
2. **None declared?** Propose one: pick the tool the ecosystem already uses, add its configuration and a verifier, and say so in the report. When no such tool exists for the language, report the coverage gap instead of estimating.
3. **Measure both sides** under the same conditions: the same `check` on the baseline (`--subject`) and on the candidate. Quote the receipts, not your arithmetic on the code.
4. **Explain the number** ([explain-the-number](references/principles.md#explain-the-number)): what limits it, that it measured the intended work, and what it does not cover. A lower complexity score where the decision moved into data or another owner is not a simplification.
5. **Speed, latency, throughput or cost**: declare first with `scripts/haydn performance protocol --run RUN_UUID`: the measuring verifier, each side's `tuning`, and `changed_share_bp` when you can say it. Then `scripts/haydn performance run --run RUN_UUID --comparison ID` runs both trees alternately and records each set with its receipt and the machine's load. Profile apart from those runs, and record the limiter with `scripts/haydn performance limiter --run RUN_UUID --comparison ID`. Quote the `verdict` of `performance report` and nothing stronger: a number with no limiter is inconclusive (`haydn:performance`).

Numbers compare only under one key (budget, environment, evaluator, model); `not comparable` is no evidence. `status` tiers each verifier: run the `quick` ones while iterating; delivery needs them all.

Never state a number you did not observe on the tree you name.
