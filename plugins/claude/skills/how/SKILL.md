---
name: how
description: "Use when asked how code works or where something happens, even if not asked to investigate. Trace the real path with Read and grep; cite file:line."
---

# How it works

Answer from the path the code actually takes, with file and line for each step, and mark what is inference. `scripts/haydn` is in this skill's directory.

1. **Find the entry point** the question is about: the route, command, handler, job or exported function. grep for its name, flag, URL or message. When the host has language-server tools, go to the definition and find references instead of guessing.
2. **Read the path, not the file**: from the entry through each condition to the effect (a write, a call, a response). Follow the configuration and feature flags that select the branch, and say which configuration you followed.
3. **Read what the team wrote**: `scripts/haydn notes --repo . --path PATH` for decisions and traps, and the tests that pin the behavior. A test is the cheapest true statement about behavior.
4. **When reading leaves two explanations**, observe instead of choosing. Run the test that exercises the path, or a debugger in batch mode or a logpoint, and record it with `scripts/haydn check NAME --source FILE -- COMMAND`. A runtime value is observed, never deduced.
5. **Answer first**, then the path as `path:line` steps, then the gaps: configurations not followed, code not read, observations not made. Name the commit you read (`git rev-parse HEAD`).

Delegate a wide question to a `haydn-investigator` with the question, the commit and the paths it may read. For why the code is this way, or why it behaves so, load `haydn:why`.
