---
name: haydn
description: Operates the haydn command-line tool - runs, recorded verification, delivery and exact facts about Git trees. Use when the session start names a Haydn run or declared verifiers, when the user says continue or resume (continúa, retoma), names a run, asks to verify and record a receipt, check a candidate, deliver or ship a change, or asks what changed between trees or what applies. Not needed to answer a general question, and planning, building and reviewing have their own skills (plan, build, review) that call this one.
---

# Operate Haydn

`scripts/haydn` in this directory records facts and holds delivery until evidence exists. Every command prints JSON.

## Find the work in progress first

Never ask the user for a run ID or to repeat setup.

1. The session start may name an open run for this checkout and branch. When it says that run is the only one and the request concerns it, run `scripts/haydn continue --run RUN_UUID --request-id NEW_UUID --max-transitions 10` and follow the returned `next_action` ([working with a run](references/run.md)).
2. When it lists several runs, or runs of another branch, ask which one. Never pick by directory or recency.
3. When it said nothing and the request refers to earlier work, run `scripts/haydn runs list` and ask.

Keep going while the next action is yours.

## Use a command before you reason

| You need to know | Run |
| --- | --- |
| Which rules and verifiers apply | `discover --repo . --policy-ref REF` |
| What changed, pinned to tree IDs | `review --repo . --base REF --candidate REF` |
| What a file says on an exact tree | `read-source --repo . --tree TREE_ID --path PATH` |
| What state a run is in, and what is next | `status --run RUN_UUID` |
| Every other command and its flags | [the command reference](references/cli.md) |

## Start a run

When a task changes files and names no run, start one before you edit. Without a run, Haydn records nothing and the repository's `[hooks]` guards stay off.

1. Run `scripts/haydn discover --repo . --policy-ref HEAD` and note the verifiers.
2. When `git branch --show-current` names the default branch, run `git switch -c task/NAME` and stay there until delivery.
3. Open the run with an `open` request to `scripts/haydn coordinator` ([coordinator requests](references/coordinator.md)), scoped to the paths the task needs.
4. Record [every acceptance criterion](references/coordinator.md#acceptance-criteria) the ticket, documents or user require. What is only in a conversation does not hold delivery.
5. [Verify](references/verify.md), then follow `next_action` to [delivery](references/deliver.md). Report a change as verified only from a receipt.

## Do not make the user set things up

With a container runtime, Haydn approves a reserved attempt and records a delivery by itself. After you reserve a verifier, run `continue`; do not ask the operator to approve. When `continue` says the attempt has no runner, [write the environment](references/environment.md) yourself and try again.

Ask the operator only when `next_action` names them. Show the command once, say why it is theirs, and wait. Merging and pushing stay theirs.

## Always

- Report status as one line (state, what is missing, who acts), without internal IDs.
- Never call a candidate passing without naming the tree and command, or the receipt.
- Never sleep or poll; run `continue` or `status`.
- Never run, answer or pipe input into an [operator command](references/cli.md#operator-only-commands).
- A refusal or a coverage gap is a fact to report, not a gap to fill.
