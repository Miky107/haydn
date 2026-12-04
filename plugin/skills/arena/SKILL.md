---
name: arena
description: Use for a costly design fork: prototype what running something settles, or compete arms judged by receipts and an independent judge.
---

# Competing designs

Done when one arm is the base, integrated, with both rankings and the reason on record. Never ask the user what an experiment can answer. `scripts/haydn` is in this skill's directory.

## Prototype

A fork that running something can settle (a layout, a behavior, a timing) gets a throwaway prototype, not a question and not an arena. Build the variants in a scratch directory outside the repository, with no run, gates or tests, and observe them: output, timings, screenshots. Keep only the decision, then delete the directory:

```
scripts/haydn log --kind decision "chose X" --because "observed ..." --instead "Y"
```

## Arena

For whole implementations that receipts alone cannot choose.

1. **Two arms.** A third needs `--third-arm-reason`; more only when the user asks, quoted in `--user-request`.
2. **Rubric first.** The recorded criteria and the verifiers' declared reports are in it. Add up to four `--judgment ID=STATEMENT` for what no instrument measures (readability at the call site, boundary placement). After an arm reports, Haydn refuses new items.
3. **Open**: `scripts/haydn arena open --decision D --task T --arm ID=APPROACH --arm ID=APPROACH --author-family F`.
4. **One worktree per arm**: `scripts/haydn assignment add --into task/NAME --branch B --writes PATH --arm EXPERIMENT_ID:ARM`. One `haydn-implementer` each, same task text, no sight of the others, running `scripts/haydn check VERIFIER` for every verifier.
5. **Report each arm**: `scripts/haydn arena report --experiment E --arm ID --commit C`. It snapshots the filter and deltas, so verify first; report again until judged.
6. **Judge.** A model family other than the arms' author. With none available, stop and say independence is missing; never self-judge. Check each arm out under a neutral name, give the judge `scripts/haydn arena packet --experiment E` and those directories, and record its scores with `scripts/haydn arena judge --experiment E < scores.json`.
7. **Read** `scripts/haydn experiments --run R`: per arm the filter, deltas and scores, both rankings, the `verdict`.
   - `choose`, rankings agree: `scripts/haydn arena decide --experiment E --arm TOP`.
   - `choose`, they disagree: pick an arm that passed the filter, log why it overrides the other ranking as in Prototype (`--kind decision`), then `scripts/haydn arena decide --arm ARM --because "REASON"`.
   - `no_arm_passes`: fix the arms, report again.
   - `reframe`: the task was under-specified; rewrite it and open a new arena.
8. **Integrate** the chosen arm with `scripts/haydn integrate` (`haydn:parallel`); `decide` retires the rest. Port grafts by hand and `check` again. Fields: [competing arms](references/coordinator.md#competing-arms).
