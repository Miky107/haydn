---
name: bugfix
description: "Fix a defect - reproduce it failing, observe the cause, add a regression test, fix at the owner. Use for a crash, regression, wrong output or failing test."
---

# Fix a defect

Done when the failure is reproduced on the baseline, gone on the candidate, and its cause is observed, not deduced. `scripts/haydn` is in this skill's directory. When the session start says this project changes the `bugfix` playbook, run `scripts/haydn playbook show bugfix` and follow what it prints instead of the steps below. Steps are guidance, never a checklist to copy or skips to explain. Note what you observe with `scripts/haydn log "text"`. Open the run with `scripts/haydn start --kind bugfix`: delivery needs a criterion whose check failed on the base tree and passes on the candidate.

1. **State the failure**: expected, actual, conditions, and the commit where it happens.
2. **Reproduce it** with the repository's verifier on the baseline: `scripts/haydn check VERIFIER --subject BASE_TREE`. If it does not fail, narrow the conditions or instrument until it does. Keep the input with `scripts/haydn keep-input` when a case reports it, and shrink it with `--reduce`. Do not fix what you have not seen fail; if it cannot be reproduced, report that.
3. **Look for earlier work**: `scripts/haydn runs search WORDS` and the notes on the failing paths (`haydn:recall`). Research before acting; delivery needs a sourced finding ([research-first](references/principles.md#research-first)).
4. **Find the cause.** List the hypotheses the evidence allows, and at each step make the observation that removes the most: read the path (`haydn:how`), the history of the failing lines (`haydn:why`), and runtime values seen with a debugger in batch mode, a logpoint or a test, never deduced; tag every temporary log `[DEBUG-ID]`, since delivery refuses while one remains. Record the reproducible observation as a `check`. Keep the refuted hypotheses; they tell the next person what is ruled out.
5. **Name the first wrong place**, not the symptom. A guard is a fix only when the state it handles is legitimate.
6. **Add the regression test** and see it fail for that cause before the fix; record it as a criterion so delivery waits for it (`haydn:red-green`), failing also under a null-implementation `--fault PATCH`.
7. **Fix at the owner**, with nothing the evidence does not justify ([smallest-change](references/principles.md#smallest-change)). Revert changes made for refuted hypotheses.
8. **Verify** with the same `check` on the candidate. For an intermittent failure, compare candidate and baseline with `scripts/haydn attribute --case NAME`; one passing retry proves nothing, and a case that passes on `check`'s rerun is FLAKY, not green.
9. **Look for siblings**: the same wrong assumption elsewhere, and affected consumers (`haydn:impact`). Report them; widen scope only by `revise-scope`.
10. **Two fixes sharing a premise failed?** Stop fixing: the next action observes that premise with a debugger or an instrumented check ([new-fact-per-attempt](references/principles.md#new-fact-per-attempt)).
11. **Report** the cause, the fix, the failing-then-passing receipts and what stays uncertain, after `haydn:evaluate`. Record the cause with `scripts/haydn notes add --id ID --kind trap --path PATH -- "cause"` when the code does not show it.

[Change cases](references/cases-change.md) cover retries, configurations, releases and changed tests.
