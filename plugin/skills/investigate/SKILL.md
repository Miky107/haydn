---
name: investigate
description: Explains unfamiliar code and finds the cause of failures using facts recorded about exact Git trees. Use when the user asks how something works, how systems connect, why a test or build fails, or what a change affected.
---

# Investigate code or a failure

Investigation goes wrong when a guess is treated as a finding. Pin the content, collect facts with Haydn, and keep hypotheses separate from observations.

For a failure, follow the [bug fix playbook](references/playbook-bugfix.md); for how or why, the [investigation playbook](references/playbook-investigate.md).

## Start with these commands

Run them before you read source files or delegate. Without them nothing ties your answer to a version of the code.

For **each** repository the question touches, from its directory:

1. `scripts/haydn review --repo . --base HEAD --candidate HEAD` returns its tree ID.
2. `scripts/haydn discover --repo . --policy-ref TREE_ID` returns its rules and verifiers.

When you delegate, give each helper the repository path, the tree ID, and `read-source` and `structural` as the commands to use. If a command refuses (no commit yet, not a Git repository), report the refusal, continue by reading files, and mark those findings as unpinned.

## 1. Pin what you are looking at

Resolve each ref once to a tree ID with `scripts/haydn review --repo . --base GOOD_REF --candidate BAD_REF`. For a single tree, pass the same ref twice. Use the tree IDs from then on, so every fact refers to the same content even if the working copy changes.

## 2. Collect facts

| Question | Command |
| --- | --- |
| What changed between a good and a bad tree? | `review` (files) and `structural` (functions and calls) |
| Did complexity move where the failure is? | `complexity --base TREE --candidate TREE` |
| Which dependency rules or consumers are affected? | `dependencies --base TREE --candidate TREE --run RUN_UUID` |
| Did a locked package version or source change? | `packages --base TREE --candidate TREE` |
| Which command does the repository use to test this? | `discover --policy-ref TREE --scope PATH --intent test` |
| What does the file say on that tree? | `read-source --tree TREE --path PATH` |

All commands take `--repo .`. See [the command reference](references/cli.md) for flags.

`structural` covers Go, Java, JavaScript, Python, Rust, and TypeScript. For other languages it reports a coverage gap; read the source instead and say that the structural fact is missing.

## 3. Reproduce with the repository's own verifier

Find the verifier with `discover`, then run it on the exact tree through the `verify` skill. A receipt shows the command, the tree, and the exit status. A local run you did not record is a hint, not evidence.

## 4. Reason from the facts

1. Write the hypothesis as a claim about a specific location on a specific tree.
2. Name the fact that would confirm or refute it, and get that fact with a command.
3. Keep refuted hypotheses in your report; they tell the next person what is ruled out.

## 5. Report

Open with the tree ID of every repository you examined, or say which one you could not pin and why. State the cause only when a fact supports it, with the tree ID and source range. Otherwise report the leading hypothesis, the evidence for and against it, and the next fact to collect.
