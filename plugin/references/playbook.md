# Run playbook

One run, from a request to a delivered tree. Every step is a Haydn command; its JSON answer decides the next step. Never sleep, poll or `watch`; run `status` or `continue` instead.

## Start or resume

1. A run already exists: take its ID from the session start when it names the only run for this checkout and branch, or from the user. Run `scripts/haydn status --run RUN_UUID` and go to the loop. If the run ID is ambiguous, ask; `scripts/haydn runs list` shows what the store holds.
2. A new task: run `scripts/haydn version`, then `scripts/haydn discover --repo . --policy-ref REF` for the rules and verifiers that apply.
3. Pin the content: `scripts/haydn review --repo . --base REF --candidate REF` resolves both refs to tree IDs. Use tree IDs from here on.
4. Open the run with an `open` request to `scripts/haydn coordinator` ([coordinator requests](coordinator.md)) and keep its run ID.

## Loop

Run `scripts/haydn continue --run RUN_UUID --request-id NEW_UUID --max-transitions N`. It launches and reconciles on its own and stops at the first `next_action` that needs someone. Then:

- `actor: agent`: run its `argv` with its `stdin`, exactly as written, replacing only an upper-case placeholder.
- A verifier to select or a check still missing: follow [verification](verify.md).
- `interpret_receipt`: the latest attempt did not pass. Run its `inspect` once and read `receipt.outcome`. `command_failed` or `deadline_exceeded`: read the logs, fix the candidate and reserve the verifier again on the new tree. `launch_unavailable` or an outcome ending in `_before_start`: the command never ran; see the runner case below.
- `deliver`: the latest candidate passed every required check. Run the agent `handoff` command; it gives each check's `disposition`, and only `configured_cases_reported_pass`, or `command_succeeded_without_case_detail` for a verifier with no case report, satisfies delivery. Then follow [delivery](deliver.md).
- `delivered`: the candidate is delivered; report it and stop.
- A review missing, unverified or with findings: follow the [review playbook](playbook-review.md). Settle each `finding:` hold with `scripts/haydn findings --run RUN_UUID` and a `dispose_finding` request.
- A `scope` hold: record `reconcile_scope` for the candidate, read `scripts/haydn scope-review --run RUN_UUID --subject TREE_ID`, and revert the run's own out-of-scope changes ([settle scope and review findings](coordinator.md#settle-scope-and-review-findings)).
- `assignment_held`: retire the assignment with its reason and replan ([parallel assignments](coordinator.md#parallel-assignments)).
- No hold left for the candidate: follow [delivery](deliver.md).

After each step, run `continue` again with a fresh request ID, or `status`.

## Read the output

These fields answer most questions; run `scripts/haydn schema NAME` only for a field not named here.

- `status` and `continue`: `next_action.action` is the step; its `command` or `commands` give `actor`, `argv` and `stdin`. `holds` lists checkpoints and pauses, `open_findings` the findings that hold delivery, `gate_warnings` the unmet `warning` requirements that do not hold, `worktree` how the work drifted from the run's checkout, and `handoff` a limit that asks for a fresh session.
- A receipt (`receipt` in an attempt's `inspect` and in each `handoff` check): `outcome`, `isolation`, and `evidence` with `exit_code`, `stdout`, `stderr` and, for configured cases, `case_report`. A command that never ran has `evidence.detail` instead.
- `handoff`, `preview` and `deliver`: each check has a `disposition`; only `configured_cases_reported_pass`, or `command_succeeded_without_case_detail` for a verifier with no case report, meets delivery. `delivery_ready` or `delivery_pending` carries `evidence`, and a recorded delivery answers `local_delivery_recorded` with its `delivery_id`. In `evidence`, `blockers` hold and `warnings` do not; each names its `requirement`, its `reason` and a one-line `hint` on what the reason means and who acts. `verifier_attempts` lists the attempts delivery relies on, and `case_detail` says whether each reported `cases`, `outputs` or `none` beyond its exit.

## Stop and report

Stop and do nothing further when the following happens. Tell the person in one line the state, what is missing and who acts, with at most five bullets and no internal IDs; keep the run ID and candidate tree for the next agent:

- the next action is the operator's (`actor: operator`), including approve, resuming a pause, lifting a checkpoint, revising scope, task or policy, refuting or deferring a finding, and delivery. Show the exact command and wait for the operator to report the result ([operator-only commands](cli.md#operator-only-commands));
- a budget or deadline is exhausted: `budget_held`, `budget_exhausted` or `deadline_expired`. Raising it is the operator's decision;
- a gate blocks and you cannot act on it: `integration_held`, a refusal, or a missing runner image;
- the runner could not run the command (`launch_unavailable`, `command_failed` with exit 127, or a tool missing in the runner). Reserve one new attempt for the same tree, report the receipt's `detail`, and let the operator approve it with a runner that works. Never open the run again in another store or edit the environment to get around the runner;
- the command hit the [container limits](coordinator.md): killed by a signal, out of space in `/tmp`, or writing under `/repo`. No runner image lifts them, so do not try other images or rerun the command by hand. Report the receipt's `detail` and that the verifier needs a command that fits the limits or declared `[verifications.resources]`, which is a policy change for the operator;
- a check passed but stays `verifier_inputs_unavailable`: the case report names no verifier input the policy holds. Another attempt cannot change it; the operator lists `verifier_inputs` in its `[verifications.case_report]` or sets the gate mode ([case coverage](coordinator.md#inspect-configured-case-coverage));
- `continue` stops with `repeated`: an outcome is still pending. Run it again later, never in a loop;
- the run is `transferred` (continue in the store that owns it) or `archived` (read-only).

You may pause a run, cancel an attempt and report usage at any time; see [the command reference](cli.md).
