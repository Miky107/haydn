---
name: haydn
description: Operates the haydn CLI: runs, recorded checks, criteria, receipts, delivery and publishing. Use when the session start names a run or declared verifiers, to verify and record a receipt, or to deliver a change (continúa, retoma). Planning, building and reviewing have their own entry points (plan, build, review).
---

# Operate Haydn

`scripts/haydn` here records facts and holds delivery until evidence exists. Every command prints one JSON document. Keep going while the next action is yours; in `next_action`, `haydn` means this skill's `scripts/haydn`.

## Non-negotiables

Each line is a trigger and the skill or reference to load before acting on it.

- The session start, a run or "continue" → `haydn:recall`. Never ask for a run ID, never pick a run by recency.
- A task changes files and no run is open: on the default branch `git switch -c task/NAME`, then `scripts/haydn start` before the first edit, and record every criterion → `haydn:red-green`.
- A claim that a check, test or coverage passed cites a recorded `scripts/haydn check VERIFIER` receipt on the named tree → `haydn:measure`.
- `check` reports `no_runner` about a missing environment → `haydn:environment`; write it yourself. A missing container engine is the user's.
- You think you are done → `haydn:evaluate`.
- A pull request, its CI or its threads → `haydn:ship`.
- Parallel slices → `haydn:parallel`.
- The user corrects you → `haydn:prevent`.
- An operator command (one that asks for confirmation at a terminal, listed in [the command reference](references/cli.md#operator-only-commands)): never run it, answer it or pipe input into it. Show it once, say why it is the operator's, and wait.

## What to read

| The need | Reference |
| --- | --- |
| Resume a run, report status, wait without sleeping | [working with a run](references/run.md), [run playbook](references/playbook.md) |
| Verify a candidate step by step, receipts, cases | [verification](references/verify.md) |
| Deliver a verified candidate | [delivery](references/deliver.md) |
| Flags of any command | [the command reference](references/cli.md) |
| Request shapes, criteria, budgets, scope, experiments, assignments | [coordinator requests](references/coordinator.md) |
| Independent review packet | [review assignment](references/review-assignment.md) |
| Notes about the code | [notes](references/notes.md) |
| Which role to delegate to | [roles](references/roles.md) |
| Portable receipts, presets and extensions | [receipts](references/receipts.md), [catalogs](references/catalogs.md) |

## Start a run and verify

1. `scripts/haydn start` (add `--scope PATH` for each path the task may change). No request JSON is needed.
2. `scripts/haydn criterion add --id ID --check VERIFIER "behavior"` for each criterion, `--attest WHO` for what no check settles, `--existing` when it already holds; `scripts/haydn criterion import TICKET.md` from a ticket.
3. `scripts/haydn check VERIFIER` runs a declared verifier on the working copy. Without one, `scripts/haydn discover --repo . --policy-ref HEAD` finds the documented command: `scripts/haydn check NAME --source FILE -- COMMAND ARGS`.
4. Follow `next_action`: `verified` means no delivery is declared; otherwise [deliver](references/deliver.md). With a container runtime, `check` and `continue` approve, launch and record by themselves.

## Always

- Never call a candidate passing without naming the tree and command, or the receipt.
- Never sleep or poll; `check` waits, and `continue` or `status` resume.
- A refusal or a coverage gap is a fact to report, not a gap to fill.

## Report

- Name each principle or technique skill that changed a decision, and what it changed. Cite only skills loaded this session.
- Every fact cites its command output or receipt; mark the rest as inference or unverified.

## Subagents

Every subagent for a Haydn step is a `haydn-*` role, never a general-purpose one: `haydn-investigator`, `haydn-designer`, `haydn-implementer`, `haydn-adversary`, `haydn-evaluator` or `haydn-reviewer`. Give it a task packet (the commit, the question or slice, the criteria, the paths it may read and write, the return it owes); it loads `haydn:worker` first. Without subagents, perform the role yourself and say that independence is missing.
