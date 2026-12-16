---
name: refactor
description: "Restructure code without changing behavior - pin behavior first, move in verified steps. Use to refactor, clean up, extract, rename or simplify code."
---

# Refactor

Done when behavior is shown unchanged and the structure is better for a named reader or change. `scripts/haydn` is in this skill's directory. When the session start says this project changes the `refactor` playbook, run `scripts/haydn playbook show refactor` and follow what it prints instead of the steps below. Steps are guidance, never a checklist to copy or skips to explain. Note what you observe with `scripts/haydn log "text"`. Open the run with `scripts/haydn start --kind refactor`: delivery needs the same checks to pass on the base tree and the candidate, no changed JUnit outcome, and the boy-scout gate.

1. **Say what improves**: the change that becomes local, or what a caller no longer needs to know. No such statement, no refactor. Research before acting ([research-first](references/principles.md#research-first)).
2. **Pin behavior** before editing: find the checks that cover it and run them on the baseline with `scripts/haydn check VERIFIER`. Add characterization tests for observables nothing covers and see them pass on the baseline; record them as `--existing` criteria (`haydn:red-green`).
3. **Find the consumers** of everything you will move or rename, including published interfaces (`haydn:impact`).
4. **Subtract first.** Remove dead code and duplicate routes the change would otherwise carry ([subtract-first](references/principles.md#subtract-first)); a route you replace is deleted once its callers move ([migrate-then-delete](references/principles.md#migrate-then-delete)).
5. **Move in verifiable steps.** Each step builds and passes before the next. Name an extraction from its call site ([readable-call-site](references/principles.md#readable-call-site)). Keep behavior changes out; when one is required, separate it so each can be attributed.
6. **Measure** with the repository's complexity meter or analyzer through `check`, on both sides (`haydn:measure`). A lower number is not the goal: trace each decision from the same caller and check that it did not just move out of sight. A duplication tool prints the `duplicates` pairs format (`report = { format = "duplicates" }`), so only a new pair on your lines blocks.
   `scripts/haydn quality signals` shows a co-change missed or decisions scattered over units (`haydn:taste`); a simpler formulation worth competing is `haydn:judo`. Correctness and security concerns go through `haydn:interrogate`.
7. **Expectations stay.** A rewritten assertion or snapshot means behavior changed; treat it as one ([never-weaken-checks](references/principles.md#never-weaken-checks)).
8. **Verify and evaluate** the final candidate (`haydn:evaluate`), then report what got simpler and what the evidence covers.

[Change cases](references/cases-change.md) cover mixed refactors and behavior changes.
