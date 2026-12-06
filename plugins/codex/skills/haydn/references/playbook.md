# Run playbook

One run, from a request to a delivered tree. Every step is a Haydn command; its JSON answer decides the next step. Never sleep, poll or `watch`; run `status` or `continue` instead.

## Start or resume

1. A run already exists: run `scripts/haydn status`, which finds the only run bound to this checkout and branch, and go to the loop. For any other, take its ID from the user; `scripts/haydn runs list` shows what the store holds, and an ambiguous choice is theirs.
2. A new task: on a task branch, run `scripts/haydn start --kind KIND` (`bugfix`, `feature`, `refactor`, `perf` or `oneliner "what it changes"`), with `--scope PATH` for each path the task may change. It opens a run on the committed policy, and the kind sets its delivery gates (`coordinator.md#work-kinds`).
3. Record the criteria with `scripts/haydn criterion add`, then run each check with `scripts/haydn check VERIFIER`. When the policy declares no verifier, `discover` shows the documented command and where it is documented: `scripts/haydn check NAME --source FILE -- COMMAND ARGS`.

## Loop

Run `scripts/haydn continue`. It launches and reconciles on its own and stops at the first `next_action` that needs someone. Then:

- `actor: agent`: run its `argv` with its `stdin`, exactly as written, replacing only an upper-case placeholder.
- A verifier to select or a check still missing: follow verification (`verify.md`).
- `interpret_receipt`: the latest attempt did not pass. Run its `inspect` once and read `receipt.outcome`. `command_failed` or `deadline_exceeded`: read the logs, fix the candidate and reserve the verifier again on the new tree. `launch_unavailable` or an outcome ending in `_before_start`: the command never ran; see the runner case below.
- `deliver`: the latest candidate passed every required check. Run the agent `handoff` command; it gives each check's `disposition`, and only `configured_cases_reported_pass`, or `command_succeeded_without_case_detail` for a verifier with no case report, satisfies delivery. Then follow delivery (`deliver.md`).
- `verified`: the latest candidate passed and the policy declares no delivery; report the tree and command, and stop.
- `delivered`: the candidate is delivered; report it and stop.
- A review missing, unverified or with findings: load `haydn:review-change`, and `haydn:evaluate` for an independent review. Settle each `finding:` hold with `scripts/haydn findings --run RUN_UUID` and a `dispose_finding` request.
- A `scope` hold: record `reconcile_scope` for the candidate, read `scripts/haydn scope-review --run RUN_UUID --subject TREE_ID`, and revert the run's own out-of-scope changes (settle scope and review findings (`coordinator.md#settle-scope-and-review-findings`)).
- `assignment_held`: retire the assignment with its reason and replan (parallel assignments (`coordinator.md#parallel-assignments`)).
- No hold left for the candidate: follow delivery (`deliver.md`).

After each step, run `check`, `continue` or `status`.

## Read the output

These fields answer most questions; run `scripts/haydn schema NAME` only for a field not named here.

- `status` and `continue`: `next_action.action` is the step; its `command` or `commands` give `actor`, `argv` and `stdin`. `holds` lists checkpoints and pauses, `open_findings` the findings that hold delivery, `gate_warnings` the unmet `warning` requirements that do not hold, `worktree` how the work drifted from the run's checkout, and `handoff` a limit that asks for a fresh session.
- A receipt (`receipt` in an attempt's `inspect` and in each `handoff --full` check): `outcome`, `isolation`, and `evidence` with `exit_code`, `stdout`, `stderr` and, for configured cases, `case_report`. A command that never ran has `evidence.detail` instead. `check` shows `tail` and `failures` instead of the whole streams; read a whole stream with `handoff --full` or `artifact show` only when they do not explain the failure.
- `handoff` and `preview` print `delivery.disposition` and `delivery.evidence.blockers` by default; add `--full` for each check's receipt and for `warnings`. `handoff`, `preview` and `deliver`: each check has a `disposition`; only `configured_cases_reported_pass`, or `command_succeeded_without_case_detail` for a verifier with no case report, meets delivery. `delivery_ready` or `delivery_pending` carries `evidence`, and a recorded delivery answers `local_delivery_recorded` with its `delivery_id`. In `evidence`, `blockers` hold and `warnings` do not; each names its `requirement`, its `reason` and a one-line `hint` on what the reason means and who acts. `verifier_attempts` lists the attempts delivery relies on, and `case_detail` says whether each reported `cases`, `outputs` or `none` beyond its exit.

## Stop and report

Stop and do nothing further when the following happens. Tell the person in one line the state, what is missing and who acts, with at most five bullets and no internal IDs; keep the run ID and candidate tree for the next agent:

- the next action needs the user's confirmation (`actor: operator`), including approve, resuming a pause, lifting a checkpoint, revising scope, task or policy, refuting or deferring a finding, and delivery. Run the command and put its request to the user in the chat (`cli.md#commands-the-user-confirms`); stop only while the answer is pending or the host cannot carry it;
- a budget or deadline is exhausted: `budget_held`, `budget_exhausted` or `deadline_expired`. Raising it is a policy revision (`revise-policy`) the user confirms in the chat;
- a gate blocks and you cannot act on it: `integration_held`, a refusal, or a missing runner image;
- the runner could not run the command (`launch_unavailable`, `command_failed` with exit 127, or a tool missing in the runner). Reserve one new attempt for the same tree, report the receipt's `detail`, and approve it with a runner that works (`approve`, which the user confirms in the chat). Never open the run again in another store or edit the environment to get around the runner;
- the command hit the [container limits]: killed by a signal, out of space in `/tmp`, or writing under `/repo`. No runner image lifts them, so do not try other images or rerun the command by hand. Report the receipt's `detail` and that the verifier needs a command that fits the limits or declared `[verifications.resources]`, which is a policy change (`revise-policy`);
- a check passed but stays `verifier_inputs_unavailable`: the case report names no verifier input the policy holds. Another attempt cannot change it; list `verifier_inputs` in its `[verifications.case_report]` or sets the gate mode (case coverage (`coordinator.md#inspect-configured-case-coverage`));
- `continue` stops with `repeated`: an outcome is still pending. Run it again later, never in a loop;
- the run is `transferred` (continue in the store that owns it) or `archived` (read-only).

You may pause a run, cancel an attempt and report usage at any time; see the command reference (`cli.md`).

[container limits]: coordinator.md
