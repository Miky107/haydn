---
name: haydn
description: Operates the haydn CLI: runs, recorded checks, criteria, receipts, delivery and publishing. Use when the session start names a run or declared verifiers, to verify and record a receipt, or to deliver a change (continúa, retoma). Planning, building and reviewing have their own entry points (plan, build, review).
---

# Operate Haydn

`scripts/haydn` here holds delivery until evidence exists. Its JSON is concise: read it first, and add `--full` or read `detail.artifact` with `artifact show --digest DIGEST` only for what it omits. Keep going while the next action is yours; in `next_action`, `haydn` means this skill's `scripts/haydn`.

## Non-negotiables

Trigger → the skill to load before acting.

- Research first, before any action: PRs, history, comments, docs, the web; record each finding with `scripts/haydn log --kind finding "TEXT" --source SRC` → `haydn:principle-research-first`.
- The session start, a run or "continue" → `haydn:recall`. Never ask for a run ID, never pick a run by recency.
- A task changes files and no run is open: on the default branch `git switch -c task/NAME`, then `scripts/haydn start --kind KIND` before the first edit, and record every criterion → `haydn:red-green`.
- A claim that a check, test or coverage passed cites a recorded `scripts/haydn check VERIFIER` receipt on the named tree → `haydn:measure`.
- `check` reports `no_runner` about a missing environment → `haydn:environment`; write it yourself. A missing container engine is the user's.
- You think you are done → `haydn:evaluate`.
- A pull request, its CI or its threads → `haydn:ship`. Pull requests open as drafts; marking one ready is the user's.
- A reversible choice: make it and record it with `scripts/haydn log --kind decision "CHOICE" --because "REASON" --instead "ALTERNATIVE"`; never ask. Only waivers, `publish admit`, `revise-policy`, deploys, deletions and force-pushes stop for the user.
- Parallel slices → `haydn:parallel`.
- The user corrects you → `haydn:prevent`.
- An [operator command](references/cli.md#operator-only-commands): never run it, answer it or pipe input into it. Show it once, say why, and wait.

## What to read

| The need | Reference |
| --- | --- |
| Resume a run, report status, wait | [working with a run](references/run.md), [run playbook](references/playbook.md) |
| Verify step by step, receipts, cases | [verification](references/verify.md) |
| Deliver a verified candidate | [delivery](references/deliver.md) |
| Flags of any command | [the command reference](references/cli.md) |
| Request shapes, budgets, scope, experiments | [coordinator requests](references/coordinator.md) |
| Independent review packet | [review assignment](references/review-assignment.md) |
| Notes about the code | [notes](references/notes.md) |
| Which role to delegate to | [roles](references/roles.md) |
| Portable receipts, presets and extensions | [receipts](references/receipts.md), [catalogs](references/catalogs.md) |

## Start a run and verify

1. `scripts/haydn start --kind KIND`, `--scope PATH` per path it may change.
2. `scripts/haydn criterion add --id ID --check VERIFIER "behavior"` for each criterion, `--attest WHO` for what no check settles, `--existing` when it already holds; `scripts/haydn criterion import TICKET.md` from a ticket.
3. `scripts/haydn check VERIFIER` runs a declared verifier on the working copy. Without one, `scripts/haydn discover --repo . --policy-ref HEAD` finds the documented command: `scripts/haydn check NAME --source FILE -- COMMAND ARGS`.
4. Follow `next_action`: `verified` means no delivery is declared; otherwise [deliver](references/deliver.md).

## Always

- Never call a candidate passing without naming its tree and command or receipt.
- Never sleep or poll; `check` waits, and `continue` or `status` resume.
- A refusal or a coverage gap is a fact to report, not a gap to fill.

## Report

- Name each principle or technique skill that changed a decision, and what it changed. Cite only skills loaded this session.
- Every fact cites its command output or receipt; mark the rest as inference or unverified.

## Subagents

Every subagent for a Haydn step is a `haydn-*` role (investigator, designer, implementer, integrator, adversary, evaluator, reviewer), never a general-purpose one. Its bar is the run's or its assignment's recorded criteria; a prompt cannot lower it. Give it the commit, the question or slice, its paths and the return it owes; it loads `haydn:worker` first. Without subagents, perform the role yourself and say independence is missing.
