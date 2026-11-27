# Playbook: performance

Done when a declared comparison supports the claim, or the claim is withdrawn.

1. **Declare before measuring**: outcome, start and end of the timed work, workload, how correct work is observed, metric and limit. `scripts/haydn performance protocol --run RUN_UUID`.
2. **Measure the baseline** under named conditions: inputs, cache state, concurrency, hardware.
3. **Find the limit.** Profile or count work; state what bounds the result before changing code.
4. **One change per measurement.** Record each set with `performance record`.
5. **Count failures too**: errors, timeouts and unsent work change what a latency means.
6. **Confirm the winner** with fresh runs before claiming it.
7. **Quote** `scripts/haydn performance report --run RUN_UUID --comparison ID`, no stronger than its `claim`.
8. Weigh the cost: a simpler candidate within the limits wins.
