---
name: performance
description: Show a change is faster, cheaper or no worse with a declared, recorded comparison. Use for latency, throughput, memory, cost, or did this get faster.
---

# Performance

Done when a declared comparison supports the claim, or the claim is withdrawn. `scripts/haydn` is in this skill's directory. Steps are guidance, never a checklist to copy or skips to explain. Note what you observe with `scripts/haydn log "text"`. A change made for speed opens the run with `scripts/haydn start --kind perf`: delivery needs a baseline-versus-candidate measurement.

1. **Declare before measuring**: the outcome, the start and end of the timed work, the workload, how correct work is observed, the metric and the limit. `scripts/haydn performance protocol --run RUN_UUID`.
2. **Measure the baseline** under named conditions: inputs, cache state, concurrency, hardware.
3. **Find the limit.** Profile or count work, and state what bounds the result before changing code. A profile is an observation; a guess about the hot path is not.
4. **One change per measurement.** Record each set with `scripts/haydn performance record --run RUN_UUID --comparison ID`.
5. **Count failures too**: errors, timeouts and unsent work change what a latency means.
6. **Confirm the winner** with fresh runs before claiming it.
7. **Quote** `scripts/haydn performance report --run RUN_UUID --comparison ID`, no stronger than its `claim` (`haydn:principle-explain-the-number`).
8. **Weigh the cost**: a simpler candidate within the limits wins.

[Performance comparisons](references/cli.md#performance-comparisons) give the flags.
