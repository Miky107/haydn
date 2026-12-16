# Verify a candidate

A verification is evidence only when it names the command, the exact tree, and the observed result. Haydn runs the repository's own command as a host process in a scratch checkout, with the developer's toolchain, network and container socket (the default), or in an isolated container when the root policy or `--runtime container` asks, and records that receipt with its isolation level. Do not report a check as passed from a local run.

`scripts/haydn check VERIFIER` does steps 3 to 5 in one command: it snapshots the working copy (or takes `--subject TREE_ID`), reserves, approves where that is automatic, launches, waits and prints the outcome. Use the longer steps below for a replayed input, a checkpoint, or an operator's approval.

Keep the same store for the whole run. Exact request shapes are in coordinator requests (`coordinator.md`); flags are in the command reference (`cli.md`).

## 1. Pin the inputs

Establish the baseline, the policy ref that holds the approved rules, the candidate tree, and the authorized paths. Resolve a ref to its tree ID with `git rev-parse REF^{tree}`; the receipts of `check` record the tree each one ran on. Commit the candidate on its own branch, never on the delivery target or policy ref: moving those refs holds delivery with `target_changed` or `policy_changed`. That branch is the `task/NAME` you switched to when you started the run; stay on it until delivery, because returning to the default branch reports `default_branch`.

## 2. Find the repository's verifier

1. Run `scripts/haydn discover --repo . --policy-ref POLICY_TREE --scope PATH` for the affected paths. Add `--intent TERM` to narrow the search. Add `--instruction-source PATH` only for a Markdown guide that the task or the repository names.
2. Read the cited source (`git show POLICY_REF:PATH`). Confirm the command's working directory, setup, and conditions before you use it.
3. Prefer a declared verifier binding. Propose a new binding only from a command the repository already documents, quoting that source. Never invent a command.

## 3. Open or select the run

Use the run the user named. Otherwise open one with an `open` request to `scripts/haydn coordinator`. Copy the `instruction_files` list from the template exactly. Keep the returned run ID.

## 4. Reserve and get approval

1. Reserve the declared verifier by ID, or submit a `propose` request with the exact argument vector and criterion.
2. Inspect the run and note the subject tree, verifier, policy source, and command.
3. Read `status`. On `approve_automatically`, run its `continue` command: Haydn approves the attempt as a host process (or builds the container runner when the policy requires one), launches it and records the receipt. If `continue` says there is no runner, the policy or caller requires a container: follow the environment guide (`environment.md`). If the attempt is already `approved`, go to launch. Otherwise run `approve` (`cli.md#operator-commands`); it applies. `--runtime` takes `host` (the default), `container`, `process` or `auto`. Report any control the receipt's `enforcement` marks `not enforced`. A `--runtime process` run sees only `/usr/local/bin:/usr/bin:/bin:/opt/homebrew/bin`: if a receipt shows exit 127 and `command not found`, report that the program is outside that `PATH`; it is not a failure of the change. Run `setup runner --tool NAME` once, so that program's directory is searched from the next approval on.

Each reservation charges the run's `attempts` budgets. Report the tokens or cost you observed with a `report_usage` request, and read the state with `scripts/haydn budget --run RUN_UUID`. On `budget_exhausted`, `deadline_expired` or `budget_held`, stop and report it; raising a limit is a policy revision that applies; name it in the report (budgets and deadlines (`coordinator.md#budgets-and-deadlines`)).

## 5. Launch and read the receipt

1. Arm a checkpoint first if the user asked for one or a concrete condition warrants a pause. Record the reason.
2. Submit `launch` with a fresh request ID. On `checkpoint_held`, show the hold and continue it with `checkpoint`.
3. Inspect the run. If the outcome is unknown, `reconcile` the original attempt ID. To wait for a running attempt, run `scripts/haydn continue` or `scripts/haydn status` and follow its `next_action`; never sleep or poll. Never start a second attempt to replace an unknown one.
4. For a `generated.ID` verifier, the receipt shows the regenerated outputs. Run `generated --base BASE_TREE --candidate CANDIDATE_TREE --run RUN_UUID --store PATH` to compare them with the candidate. `regenerated_outputs_differ` names each output that is stale, missing, or not produced by the generator; with `regions` markers it also compares each `PATH#region-N`, and `regions_not_reported` means the manifest lacked those region digests. Fix the sources or generator and regenerate; do not edit the outputs by hand.
5. If the binding declares a case report, inspect with `verification_subject` to read per-case statuses. Run `scripts/haydn cases --run RUN_UUID` for each case's history. Before you say the candidate broke a case, run `scripts/haydn attribute --run RUN_UUID --case NAME` and follow its `needed` step. Keep the input behind an observed failure with `keep-input`. Replay a minimized input by reserving with its digest as `input` and check that `cases` reports it `reproduced`.

## 6. Compare performance

When the task asks whether a change is faster, slower, or no worse, declare the comparison with `scripts/haydn performance protocol --run RUN_UUID` before taking any measurement. Publish each measured set with `scripts/haydn performance record --run RUN_UUID --comparison ID`, then quote `scripts/haydn performance report --run RUN_UUID --comparison ID`. Keep the baseline and candidates under the same declared conditions. Report pending criteria with their reasons, and state no stronger result than the report's `claim`. See performance comparisons (`cli.md#performance-comparisons`).

## 7. Report

State which command ran, on which tree, with which exit status, and which cases passed, failed, or were skipped. Coverage comes only from attributable observations. A missing required verifier stays visible as pending.

Recover a lost response by replaying the same request ID with the identical payload.

## Levers

A verifier that declares `lever = { kind, covers }` is an instrument built for the work (`haydn:lever`). `check` records the digest of the paths `covers` selects and of the lever's own files, kept in the project's home as `levers/ID/` (a run sees them as `.haydn/levers/ID/`); `check ID --fault PATCH` stores the digest it qualified. A candidate with other bytes there reads `lever_stale` and holds the criterion until the same `--fault` command qualifies it again; a lever never qualified reads `lever_unqualified`. A driver (`kind = "driver"`) also needs a reviewer's `matches` verdict on its captured evidence (`lever_verdict_missing`, `lever_verdict_mismatch`, `lever_verdict_unclear`).

A receipt says what was proven. A check that ran no case or fewer than the base is `no_evidence`; a case that failed and then passed on the rerun is FLAKY (`flaky_case`) and quarantine it with `haydn quarantine`, which applies; the report names it; a missing binary, an unreachable network or a full disk is a cause `environment` (`environment_cause`), proven by `launch` or inferred from `output`; a verifier silent and idle past `hang_seconds` is `hung`. A verifier without a case-level report is labelled "case count unknown". `check VERIFIER --select CASE...` narrows the run through the verifier's `select`, and a narrowed receipt never meets a criterion (`criterion_narrowed`). For `feature` and `bugfix`, `--fault PATCH` with a null-implementation patch must fail every new case. Qualify an instrument with `--fault`, `--control PATCH|clean`, `--tool-error` and `--below-threshold PATCH`; the qualification lists the cases that ran. An `lcov` report must cover 80% of the lines the change adds (`lcov:patch`), waivable with `criterion waive`, which applies and is named in the report. `mutants` runs the unmutated copy first: a mutant counts as killed only when that copy passed, and non-compiling, timed-out and invalid mutants are counted apart.

## Host-process runs

`approve --runtime host` (the default) runs the verifier as a host process in a scratch checkout with your environment, `PATH`, network and container socket, so Testcontainers or a Terraform provider work; `--runtime process` runs it with a scrubbed environment and a warning. The receipt records the weaker isolation, and a root policy can demand containers with `[verification] isolation = "container"`. The `--runtime process` run gets CPU time up to the deadline, open files, a process allowance, memory (`memory_mib`, 256 by default; Linux only) and no network (`unshare` on Linux, `sandbox-exec` on macOS); the host runtime keeps only the CPU time and open files. The receipt lists each as `enforcement`, and says `not enforced` with the reason for any it could not apply. A `--runtime process` run has a scratch `HOME` and `PATH=/usr/local/bin:/usr/bin:/bin:/opt/homebrew/bin` after the directories saved with `setup runner --tool` or `--path`; a verifier whose program is elsewhere exits 127.
