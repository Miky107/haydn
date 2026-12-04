---
name: evaluate
description: Use when you think the work is done, before the final report. An independent haydn-evaluator, or a released review packet, judges each criterion.
---

# Evaluate before reporting

Your own report is a claim. Done means an independent pass judged each criterion against evidence. `scripts/haydn` is in this skill's directory.

1. **Check the run**: `scripts/haydn status` lists criteria, holds and the next action. Every criterion needs a receipt on the candidate tree; one without stays pending.
2. **Independent first pass**: start a `haydn-evaluator` subagent with the criteria, the baseline and candidate commits, the paths in scope and the checks Haydn recorded. Do not give it your report, plan or reasoning until it returns its first pass. Then compare the passes: where they disagree, the check that settles it runs next.
3. **The run's policy requires an independent review?** Follow [the packet contract](references/review-assignment.md). The operator releases the packet with `evaluate prepare`. A fresh, read-only `haydn-reviewer` gets only the `assignment`; hosts without subagents give it the role in [reviewer.md](references/reviewer.md). Record the return with `scripts/haydn evaluate record`. Do this before you share your own review, so the reviewer stays unanchored. Only the operator attests independence.
4. **Settle findings**: `scripts/haydn findings --run RUN_UUID` lists each finding and its state. Fix it and record it `corrected` on the later candidate, or `unresolved` with the reason ([settle findings](references/coordinator.md#settle-scope-and-review-findings)). Refuting or deferring one is the operator's `dispose-finding`.
5. **Report** from `scripts/haydn report` (add `--full` for the text you paste or quote): what was verified on which tree, what is open, and who acts.

A host without subagents runs the pass itself and says that independence is missing.
