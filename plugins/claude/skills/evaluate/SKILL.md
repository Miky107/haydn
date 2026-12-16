---
name: evaluate
description: "Use when you think the work is done, before the final report. An independent haydn-evaluator, or a released review packet, judges each criterion."
---

# Evaluate before reporting

Your own report is a claim. Done means an independent pass judged each criterion against evidence. `scripts/haydn` is in this skill's directory.

1. **Check the run**: `scripts/haydn status` lists criteria, holds and the next action. Every criterion needs a receipt on the candidate tree; one without stays pending.
2. **Independent first pass**: start a `haydn-evaluator` subagent with the criteria, the baseline and candidate commits, the paths in scope and the checks Haydn recorded. Do not give it your report, plan or reasoning until it returns its first pass. Then compare the passes: where they disagree, the check that settles it runs next.
3. **The run's policy requires an independent review?** Follow [the packet contract](references/review-assignment.md). Release the packet with `evaluate prepare`. A fresh, read-only `haydn-reviewer` gets only the `assignment`; hosts without subagents give it the role in [reviewer.md](references/reviewer.md). Record the return with `scripts/haydn evaluate record`. Do this before you share your own review, so the reviewer stays unanchored. Only `evaluate record` attests independence.
   - Pass the packet verbatim, with its `brief` hash and the model set; never paraphrase, trim or add history; the packet, not the brief, keeps the reviewer independent.
   - Only a finding with a demonstrable effect (failing check, broken behavior, data loss) blocks; the rest are notes and start no round. A finding leaves or loses severity only through `haydn log --kind decision` naming its id.
   - Resolve each cannot-verify item with a decision that names it, logged after a check that passes, or leave it to the user's `dispose-finding`; never guess it.
   - Re-reviews mark every previous finding. Three rounds, or a blocker that persists after a fix: stop and report the findings, attempts and trees. Rounds 4 and 5 need the operator's `continue` (it applies), a fresh implementer and a stronger model.
4. **Settle findings**: `scripts/haydn findings --run RUN_UUID` lists each finding and its state. Fix it and record it `corrected` on the later candidate, or `unresolved` with the reason ([settle findings](references/coordinator.md#settle-scope-and-review-findings)). Refuting or deferring one is the operator's `dispose-finding`.
5. **Report** from `scripts/haydn report` (add `--full` for the text you paste or quote): what was verified on which tree, what is open, and who acts. Say it works only of the real artifact ([real-artifact](references/principles.md#real-artifact)); list what is unverified ([unknown-is-a-result](references/principles.md#unknown-is-a-result)).

A host without subagents runs the pass itself and says that independence is missing.
