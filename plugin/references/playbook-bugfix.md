# Playbook: fix a defect

Done when the failure is reproduced on the baseline, gone on the candidate, and its cause is shown.

1. **State the failure**: expected, actual, conditions, and the tree where it happens.
2. **Reproduce it** with the repository's verifier on the baseline tree. If it does not fail there, narrow conditions or instrument until it does. Keep the input with `scripts/haydn keep-input` when a case reports it. Do not fix what you have not seen fail; if it cannot be reproduced, report that.
3. **Find the cause.** `scripts/haydn runs search WORDS` shows whether an earlier run met this failure and what it found. List the hypotheses that survive the evidence. For each step pick the observation that removes the most, using `read-source`, `structural` and the history of the failing lines. Keep the refuted ones.
4. **Name the first wrong place**, not the symptom. A guard is a fix only when the state it handles is legitimate.
5. **Add the regression test** and see it fail for that cause before the fix. In a run, [record it as a criterion](coordinator.md#acceptance-criteria) so delivery waits for it.
6. **Fix at the owner**, with nothing the evidence does not justify. Revert changes made for refuted hypotheses.
7. **Verify** on the candidate. For intermittent failures compare baseline and candidate with `scripts/haydn attribute`; one passing retry proves nothing.
8. **Look for siblings**: the same wrong assumption elsewhere, and affected consumers. Report them; widen scope only with approval.
9. **If two fixes sharing an assumption failed**, stop fixing and test the assumption.
10. **Report** cause, fix, failing-then-passing evidence, and what remains uncertain. Record the cause as a [note](notes.md) when the code does not show why.
