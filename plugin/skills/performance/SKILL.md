---
name: performance
description: "Show a change is faster, cheaper or no worse with a declared, recorded comparison. Use for latency, throughput, memory, cost, or did this get faster."
---

# Performance

Done when a declared comparison gives a verdict that supports the claim, or the claim is withdrawn. `scripts/haydn` is in this skill's directory. When the session start says this project changes the `performance` playbook, run `scripts/haydn playbook show performance` and follow what it prints instead of the steps below. Steps are guidance, never a checklist to copy or skips to explain. Note what you observe with `scripts/haydn log "text"`. A stated multiplier is a target to pursue, not a claim or a gate (`haydn:red-green`). A change made for speed opens the run with `scripts/haydn start --kind perf`: delivery needs a baseline-versus-candidate measurement.

1. **Declare before measuring**: the outcome, the start and end of the timed work, the workload, how correct work is observed, the metric and the limit. Add each side's `tuning` (build profile, flags, pools, cache state; equal unless the configuration is what you compare), the `measuring` verifier whose stdout is one sample set, `changed_share_bp` (the share of the measured path the change touches) and, beside a micro measure, an `end_to_end` one. `scripts/haydn performance protocol --run RUN_UUID`.
2. **Let Haydn measure**: `scripts/haydn performance run --run RUN_UUID --comparison ID` runs baseline and candidate alternately, at least 5 each, and records every set with its receipt and the machine's load. Sets from `performance record` are yours, marked `executed_by: agent`; delivery that relies on a comparison needs Haydn's, unless the protocol is a rough estimate.
3. **Find the limiter apart from the measuring runs.** Profile or count work, then record one line and its evidence: `scripts/haydn performance limiter --run RUN_UUID --comparison ID`. A guess about the hot path is not evidence.
4. **Count failures too**: errors, timeouts and unsent work change what a latency means.
5. **Read the verdict**: `faster`, `slower`, `no measurable difference`, or `inconclusive` with every reason: no limiter, past the Amdahl bound (you measured something other than the work), missing counts, noisy sets only, agent-executed sets. Remove the reason and run again; do not argue it away. Read `relevance` for the change's share of the end-to-end path.
6. **Confirm the winner** with a fresh run (`--phase confirmation`) before claiming it.
7. **Quote** `scripts/haydn performance report --run RUN_UUID --comparison ID`, no stronger than its `verdict` and `claim` ([explain-the-number](references/principles.md#explain-the-number)).
8. **Weigh the cost**: a simpler candidate within the limits wins.

[Performance comparisons](references/cli.md#performance-comparisons) give the flags.
