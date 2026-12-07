---
name: why
description: "Use when asking why code is the way it is or why it behaves so. History from git log -L, blame and PRs; runtime by observing, never deducing."
---

# Why it is so, or why it does that

Two questions: why the code was written so (history), and why it behaves so at runtime (observation). Neither is answered by guessing from the code. `scripts/haydn` is in this skill's directory.

## Why it was written so

1. `git log -L FIRST,LAST:PATH` for the lines in question, or `git log --follow -- PATH` for the file. `git blame -w -C PATH` when lines moved.
2. Read each commit message and the change request it names: `gh pr view N --comments`, or `scripts/haydn change status --change N` for its threads and checks.
3. Read the notes (`scripts/haydn notes --repo . --path PATH`) and the decisions or ADRs that cite the path: grep the documentation for the file and symbol names.
4. Quote what the authors wrote, and mark your reading of it as inference. No recorded reason is a result: say so.

## Why it behaves so

1. Reproduce it with a check that fails.
2. Observe the value that decides the behavior: a debugger in batch mode (a script of breakpoints and prints, run without interaction), a logpoint, or a test that asserts or prints it. Explore interactively with the host's tools if that helps; the observation you rely on is the reproducible one, recorded with `scripts/haydn check NAME --source FILE -- COMMAND`.
3. Never state a runtime value you did not observe. When two fixes based on one premise failed, observe that premise next ([new-fact-per-attempt](references/principles.md#new-fact-per-attempt)).

Report the answer, the commits or receipts it rests on, and what stays inference.
