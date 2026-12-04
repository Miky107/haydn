---
name: judo
description: Use when working code looks heavier than needed: compete a simpler formulation against it as a judo arena, judged in both orders by an independent judge.
---

# Code judo

Use the weight of the existing code to throw it: keep what works, and look for the formulation where the special case disappears. Done when one arm is the base and the outcome is on record. `scripts/haydn` is in this skill's directory; `haydn:arena` covers the arms and `haydn:taste` the standard.

1. **Name the special case** in a sentence, and the principle it strains (`haydn:taste`). No such sentence, no judo.
2. **Open** with the implementation that exists as one arm and the alternative as the other:
   `scripts/haydn arena open --decision D --task T --arm current=EXISTS --arm alt=SIMPLER --author-family F --judo current:alt`.
   Exactly two arms; the task is the request, never "make it simpler".
3. **Both arms meet every criterion.** Each arm runs `scripts/haydn check VERIFIER` for every verifier; an arm that fails a criterion is out before anyone judges. Report each with `scripts/haydn arena report`.
4. **Read the simplicity delta**: lines changed, units, summed decision counts and special cases, from the metric reports. It is reported, never a verdict. An arm with no reports has no delta; say so.
5. **Judge both orders.** `scripts/haydn taste judge prepare --experiment E` prints the request, the criteria, the taste rubric and the two diffs in A/B and again in B/A, never the trajectory. Give it to a judge of another model family than the author's, and send what it returns to `scripts/haydn taste judge record --experiment E`. Disagreeing orders are a tie, and a tie keeps the current implementation. Never self-judge.
6. **Read the judge's standing.** An uncalibrated judge (`haydn:taste`) cannot adopt the alternative alone: the simplicity delta must also show it no worse on every measure and better on one.
7. **Decide**: `scripts/haydn arena decide --experiment E --arm ARM --because "..."`. Adopt, reject or reframe is recorded, and an adopt or reject becomes a corpus entry for the next judgment. A reframe means the task was under-specified: rewrite it.
8. **Integrate** the chosen arm (`haydn:parallel`) and report the delta, the standing and the outcome, with what the judge could not see.
