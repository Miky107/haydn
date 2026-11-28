---
name: haydn
description: Operates the haydn command-line tool - runs, recorded verification, delivery and exact facts about Git trees. Use when the session start names a Haydn run or declared verifiers, when the user says continue or resume (continúa, retoma), names a run, asks to verify and record a receipt, check a candidate, deliver or ship a change, or asks what changed between trees or what applies. Not needed to answer a general question, and planning, building and reviewing have their own skills (plan, build, review) that call this one.
---

# Operate Haydn

`scripts/haydn` here records facts and holds delivery until evidence exists. Output is JSON.

## Find the work in progress first

Never ask the user for a run ID or to repeat setup.

1. The session start may name an open run for this checkout and branch. When it says that run is the only one and the request concerns it, run `scripts/haydn status` and follow its `next_action` ([working with a run](references/run.md)).
2. When it lists several runs, or runs of another branch, ask which one. Never pick by directory or recency.
3. When it said nothing and the request refers to earlier work, run `scripts/haydn runs list` and ask.

Keep going while the next action is yours. In `next_action`, `haydn` means this skill's `scripts/haydn`.

## Use a command before you reason

Take facts from commands: `discover` for rules and verifiers, `review` for what changed between trees, `read-source` for a file on a tree. [The command reference](references/cli.md) lists them all.

## Start a run and verify

When a task changes files and no run is open, start one before you edit; without it nothing is recorded or guarded. No request JSON is needed.

1. When `git branch --show-current` names the default branch, run `git switch -c task/NAME` and stay there until delivery.
2. `scripts/haydn start` (add `--scope PATH` for each path the task may change).
3. Record every ticket, document or user criterion: `scripts/haydn criterion add --id ID --check VERIFIER "behavior"`, or `--attest WHO` for what no check settles; `--existing` when it already holds.
4. `scripts/haydn check VERIFIER` runs a declared verifier on the working copy and returns its outcome. Without one, find the documented command with `discover` and run `scripts/haydn check NAME --source FILE -- COMMAND ARGS`. A new criterion needs the same command to fail before your change and pass after it: run `check` first.
5. Follow `next_action`; `verified` means no delivery is declared, otherwise [deliver](references/deliver.md). Report a change as verified only from a receipt.

## Do not make the user set things up

With a container runtime, `check` and `continue` approve, launch and record by themselves; do not ask the operator to approve. On `no_runner` about a missing environment, [write the environment](references/environment.md) yourself and try again.

Ask the operator only when `next_action` names them. Show the command once, say why it is theirs, and wait. Merging and pushing stay theirs.

## Always

- Report status as one line (state, what is missing, who acts), without internal IDs.
- Never call a candidate passing without naming the tree and command, or the receipt.
- Never sleep or poll; `check` waits, and `continue` or `status` resume.
- Never run, answer or pipe input into an [operator command](references/cli.md#operator-only-commands).
- A refusal or a coverage gap is a fact to report, not a gap to fill.
