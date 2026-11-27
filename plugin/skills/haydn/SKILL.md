---
name: haydn
description: Routes engineering work through a verified playbook (feature, bug fix, refactor, investigation, technical tickets, review, performance, security) and starts, continues and inspects Haydn runs. Use before editing files in a repository that has a .haydn.toml, when asked to build, fix, refactor, plan or ticket a change, when the session start names an open Haydn run, when the user says continue or resume (continúa, retoma), names a run, or asks what changed, what applies, or what is verified for a Git tree.
---

# Start or continue a Haydn run

Haydn is a command-line tool that answers engineering questions with recorded facts: which rules apply to a tree, what changed between two trees, which verifier ran on which exact content, and what remains before delivery. Every command prints JSON. Call it through `scripts/haydn` in this skill's directory.

## First, find the work in progress

Do this before you read code, plan or edit. The user should never have to give you a run ID or repeat setup.

1. The session start may name an open run for this checkout and branch. When it says that run is the only one and the request concerns it, run `scripts/haydn continue --run RUN_UUID --request-id NEW_UUID --max-transitions 10` and follow the returned `next_action`.
2. When it lists several runs, or runs of another branch, ask the user which one. Never pick by directory or recency.
3. When it says the repository declares verifiers and has no run, and the task changes files, [start a run](#start-a-run).
4. When the session start said nothing and the request refers to earlier work, run `scripts/haydn runs list` and ask the user to choose.

After each step, keep going while the next action is yours. Stop only for the operator, a refusal, or a finished task.

## Choose the playbook

Read the one that matches before you act, copy its steps into your task list, and mark each with its evidence or why it does not apply. A task that fits several starts with the first row that matches.

| The request | Playbook |
| --- | --- |
| Something fails, regressed or behaves wrongly | [bug fix](references/playbook-bugfix.md) |
| Plan, specify, split or write tickets; "how should we build" | [design and tickets](references/playbook-ticket.md) |
| New or changed behavior | [feature](references/playbook-feature.md) |
| Restructure without changing behavior | [refactor](references/playbook-refactor.md) |
| How or why something works | [investigation](references/playbook-investigate.md) |
| Review a branch, diff or pull request | [review](references/playbook-review.md) |
| Faster, cheaper, or a performance claim | [performance](references/playbook-performance.md) |
| Authentication, authorization, secrets, input handling, dependencies | [security](references/playbook-security.md) |
| The same mistake again, or a correction to remember | [prevent it](references/playbook-prevent.md) |

[Principles](references/principles.md) apply to every playbook. [Roles](references/roles.md) say when to delegate and what each helper returns. A question that needs no change needs no run.

## Use a command before you reason

When a question has a Haydn command, run the command and use its answer. Do not reconstruct the answer from memory, from file listings, or from the conversation.

| You need to know | Run |
| --- | --- |
| What state a run is in for a candidate | `handoff --repo . --run RUN_UUID --subject TREE_ID` |
| What to run next for a run | `status --run RUN_UUID` |
| Take a run's own launch and reconcile steps | `continue --run RUN_UUID --request-id NEW_UUID --max-transitions N` |
| Which rules and verifiers apply | `discover --repo . --policy-ref REF` |
| What the playbooks of a pinned extension say | `extension list --repo . --policy-ref REF`, then `extension show ID --repo . --policy-ref REF` ([catalogs](references/catalogs.md)) |
| What changed, pinned to tree IDs | `review --repo . --base REF --candidate REF` |
| Which functions and calls changed | `structural --repo . --base TREE_ID --candidate TREE_ID` |
| Which locked packages changed | `packages --repo . --base TREE_ID --candidate TREE_ID` |
| What a file says on an exact tree | `read-source --repo . --tree TREE_ID --path PATH` |
| Which restrictions were proposed, and was each adopted | `restrictions --run RUN_UUID` |

The full catalog, identities, and error handling are in [the command reference](references/cli.md). Read it before your first state-changing request.

## Start a run

When the user asks you to make or check a change with Haydn and names no run, start one before you edit. Without a run, Haydn records nothing and the repository's `[hooks]` guards stay off.

1. Run `scripts/haydn discover --repo . --policy-ref HEAD` and note the required verifiers.
2. When `git branch --show-current` names the repository's default branch, run `git switch -c task/NAME` before you edit, and stay on that branch until delivery. Do not do the work on the default branch.
3. Open the run with an `open` request to `scripts/haydn coordinator` ([coordinator requests](references/coordinator.md)). Scope it to the paths the task needs. Keep the returned run ID.
4. Make the change, then follow the `verify` skill and the run's `next_action` below. Report the change as verified only from a receipt, and commit only when the run allows it.

## Do not make the user set things up

With a container runtime, Haydn approves a reserved attempt and records a delivery by itself. After you reserve a verifier, run `continue`; do not ask the operator to approve.

When `continue` says the attempt has no runner, [write the environment](references/environment.md) yourself and try again. Ask the operator only when `next_action` names them, which happens when:

- no container runtime responds, so the check would run on their machine;
- the policy or their config keeps approval or delivery manual;
- the candidate wrote or changed `.haydn/`, so they confirm delivery after reviewing it;
- the change leaves the run's scope, or needs a policy change.

Then show the command once, say why it is theirs, and wait. Merging and pushing stay theirs.

## Resume a run

Follow [the run playbook](references/playbook.md) from start to delivery.

1. Get the run ID from the user or from the latest output. If it is ambiguous, ask. Do not pick the most recent run on your own; `scripts/haydn runs list` shows the runs a store holds so the user can choose. Use `--store FILE.sqlite3` if the run used a non-default store; a new store must be a `.sqlite3` file.
2. Run `scripts/haydn status --run RUN_UUID`, or `scripts/haydn continue --run RUN_UUID --request-id NEW_UUID --max-transitions N` to take the run's own launch and reconcile steps first. Follow its `next_action` as described below.
3. For one exact candidate tree, `scripts/haydn handoff --repo . --run RUN_UUID --subject TREE_ID` adds context: recorded verifications, evaluations, delivery status, scope revision, and outstanding attempts. Each receipt names the tree it applies to. A receipt for another tree is not evidence for this one. `scripts/haydn preview --run RUN_UUID --request-id UUID --working-tree` (or `--staged`, `--subject TREE_ID`, `--patch FILE --base TREE_ID`) shows which checks an uncommitted candidate would still need, without running them.
4. `scripts/haydn request show --request-id UUID` recovers a lost response; `scripts/haydn artifact show --digest sha256:HEX` reads an archived artifact.
5. Report what is still pending as described in [Report status to people](#report-status-to-people). Keep the run ID, candidate tree and evidence IDs for the next agent or a handoff.

## Report status to people

Write a status for a person as one line that says the state, what is missing, and who acts next, followed by at most five bullets. Leave out internal identifiers such as run, attempt, request and evidence UUIDs and raw shas; name the candidate by its branch or change instead. Give the identifiers only to another agent, or when the person asks for them.

Never call a candidate green, passing or verified without naming the exact tree and the command that ran on it, or the receipt that records it. A run on another tree, a local run, or an earlier answer is not that evidence; say that the check is pending instead.

## Never wait by sleeping

When you would wait for a run to move on, never sleep, sleep in a loop, poll on a timer, or use `watch`. Run `scripts/haydn continue --run RUN_UUID --request-id NEW_UUID --max-transitions N` or `scripts/haydn status --run RUN_UUID`, and follow the `next_action`:

- `actor: agent`: run `argv` with `stdin` as the request, exactly as written. Its request ID is already filled in; replace only an upper-case placeholder such as `VERIFIER_ID` with the value it names.
- `actor: operator`: show the command and wait for the operator to report the result. Then run `status` again.
- `transferred`: continue in the store that owns the run.
- `archived`: the run is read-only; report it and take no further step.

`continue` launches and reconciles on its own, at most N steps, and stops at the first action that needs you or the operator. Its `stop` says why. `repeated` means a step changed nothing, such as an observation still pending: report it and run `continue` again later; never retry in a loop. `continue` never approves, resumes, or lifts a checkpoint.

`status` reports the same next action for the same records. Its `lease` is advisory: an `expired` lease means no change was recorded for a while. Report it; it does not stop you.

## Operator decisions stay with the operator

Commands that ask for confirmation at an interactive terminal, and `artifact prune`, are the operator's; [the command reference](references/cli.md#operator-only-commands) lists them. Do not run them yourself, answer their prompts, or pipe input into them. Show the exact command and wait for the operator to report the result.

A plugin install does not put `haydn` on the operator's `PATH`. When you show an operator command, replace its leading `haydn` with the absolute path of this skill's `scripts/haydn`, and keep `--store` if the run uses one.

You may still `pause` a run, `cancel` an attempt, read `history`, and report usage with `report_usage` yourself. Assign parallel work with `assign`, `integrate` its commit, and `retire_assignment` when `status` reports `assignment_held` ([parallel assignments](references/coordinator.md#parallel-assignments)).

## Comment or update a ticket only through a draft

Before you post a pull request comment, an issue comment or a ticket update, record its exact body with `scripts/haydn external draft` and show the operator the `external approve` command that `status` lists. Publish only after approval, with your own tools and the exact approved body, then record the URL with `external record-published` ([the command reference](references/cli.md#run-state)). Never publish a draft twice. Never put a credential in a draft: haydn refuses it. When the policy requires provider approvals, run `external approvals --change OWNER/REPO#N` after you push the candidate and after each review; only approvals on the current head count. It reads GitHub through `gh`; on `provider_unavailable`, tell the operator the `reason` instead of retrying.

## Propose a restriction for a recurring error

When the same error recurs, propose the restriction that would prevent it with `scripts/haydn propose-restriction` ([coordinator requests](references/coordinator.md#propose-a-restriction)). The proposal is advisory. Never adopt it yourself: show the operator the `revise-policy` command for its candidate policy and wait.

## When Haydn cannot answer

A refusal, an unsupported language, or a missing provider is a fact to report, not a gap to fill. Say which command refused and why, keep the requirement visible as pending, and continue only with what the evidence supports.

## Other skills

- `design`: decide how to make a change.
- `investigate`: understand code or find the cause of a failure.
- `verify`: run a repository verifier on an exact tree.
- `review`: review a candidate against its baseline.
- `deliver`: record delivery of a verified, reviewed candidate.
