---
name: measure
description: Use when a claim rests on a number - complexity, coverage, analyzer findings, test counts, speed. Cite a recorded check of a declared tool, not a reading.
---

# Measure with instruments

A claim about complexity, analyzer findings, tests or coverage cites the result of a recorded `scripts/haydn check VERIFIER` run, not a reading of the code. Haydn knows no language: the repository's own tools measure. `scripts/haydn` is in this skill's directory.

1. **Find the declared tool**: `scripts/haydn discover --repo . --policy-ref HEAD --intent TERM`, for example `--intent coverage` or `--intent lint`. The verifier is an ecosystem tool the repository declares: a complexity meter such as lizard, a linter or analyzer emitting SARIF, ast-grep or semgrep rules for structural questions, the test runner, a coverage tool.
2. **None declared?** Propose one: pick the tool the ecosystem already uses, add its configuration and a verifier, and say so in the report. When no such tool exists for the language, report the coverage gap instead of estimating.
3. **Measure both sides** under the same conditions: the same `check` on the baseline (`--subject`) and on the candidate. Quote the receipts, not your arithmetic on the code.
4. **Explain the number** (`haydn:principle-explain-the-number`): what limits it, that it measured the intended work, and what it does not cover. A lower complexity score where the decision moved into data or another owner is not a simplification.
5. **Speed, latency, throughput or cost**: declare the comparison first with `scripts/haydn performance protocol --run RUN_UUID`, record each measured set with `performance record`, and quote `scripts/haydn performance report --run RUN_UUID --comparison ID`, no stronger than its `claim` (`haydn:performance`).

Never state a number you did not observe on the tree you name.
