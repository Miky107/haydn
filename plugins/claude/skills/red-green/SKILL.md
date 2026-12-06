---
name: red-green
description: "Use before writing code for a behavior, even if not asked for TDD. Record the criterion, see its check fail on the baseline, then make it pass."
---

# Red, then green

A criterion holds delivery only when it is recorded and its check shows the change: the same command fails before and passes after. `scripts/haydn` is in this skill's directory.

1. **Open the run** in a Git repository with a commit: on the default branch, `git switch -c task/NAME`; then `scripts/haydn start --kind KIND` (`bugfix`, `feature`, `refactor`, `perf`, or `oneliner "what it changes"` for one file and ten lines; `--scope PATH` for each path the task may change), unless the session names an open run.
2. **Record each criterion** before editing. From a ticket or specification: `scripts/haydn criterion import TICKET.md`. Otherwise `scripts/haydn criterion add --id ID --check VERIFIER "behavior"`; add `--existing` for behavior that already holds and must stay, or use `--attest WHO` for what no check settles.
3. **Make the check observe the criterion.** A criterion about an endpoint, command or screen needs an application check (`haydn:environment`), not a unit test; an instrument you build for it is a lever (`haydn:lever`). Derive the expected value from the contract, never from the code under test.
4. **Red**: write the test and run `scripts/haydn check VERIFIER`. Without a declared verifier, run `scripts/haydn check NAME --source FILE -- COMMAND ARGS` with a command the repository documents in FILE; `scripts/haydn discover --repo . --policy-ref HEAD --intent test` finds it. See it fail for the expected reason; a test that passes, or fails for another reason, proves nothing yet.
5. **Green**: implement the smallest slice and run the same `check`. Its output is the evidence, so do not also run the command by hand. One slice at a time.
6. **Hypothesis** before each unit of work: `scripts/haydn log --kind hypothesis "X improves Y" [--criterion ID]`. The next receipts close it: kept when the check moved toward green, otherwise it must resolve, by reverting the work or `scripts/haydn log --kind decision "why" --because "reason" --hypothesis ID`. Delivery waits for each.
7. **Strength**: `scripts/haydn mutants VERIFIER` breaks each line the change adds and runs the check on it. A mutant in `survived` names logic no case covers: add the case and run it again. A mutant that does not build, times out or follows a failing unmutated copy is counted apart, never as killed. A pass over few sites is weak (`weak: N sites`). Resolve every survivor: add a case, declare it equivalent with `scripts/haydn log --kind decision "ID why" --because "reason"`, or delete the dead code; survivors stay open across runs until you do.
8. **Honest green**: no cases, fewer than the base, or a failing case that passes on the rerun is `no_evidence` or `flaky_case`, never green; a missing binary or a hang is `environment_cause` or `check_hung`, not a failure of the change. A `--select` run never satisfies a criterion; run the verifier whole. A case-level report (metrics `cases`, JUnit) is how Haydn counts cases; without one the receipt reads "case count unknown". An LCOV report holds the added lines to 80% (`patch_coverage`), and only `criterion waive` waives it. To qualify an instrument beyond a fault, add `--control clean` (must pass), `--tool-error` (must fail when its inputs are emptied) or `--below-threshold PATCH`.

A claim about tests or coverage cites these receipts, never a reading of the code. On `no_runner`, load `haydn:environment`.
