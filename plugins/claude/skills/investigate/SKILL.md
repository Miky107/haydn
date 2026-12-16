---
name: investigate
description: "Investigate a behavior end to end - its real path, its history, the commit examined - marking inference. Use for a flow or subsystem question."
---

# Answer how or why

Done when the answer names the commit it examined and marks what is inference. Changes nothing. `scripts/haydn` is in this skill's directory. When the session start says this project changes the `investigate` playbook, run `scripts/haydn playbook show investigate` and follow what it prints instead of the steps below. Steps are guidance, never a checklist to copy or skips to explain. Note what you observe with `scripts/haydn log "text"`.

1. **Recall first** (`haydn:recall`): `scripts/haydn notes --repo . --path PATH` for the area and `scripts/haydn runs search WORDS` for earlier runs that met it. Name the commit you examine (`git rev-parse HEAD`) for each repository the question touches.
2. **Trace the real path** from the entry point through conditions to effects (`haydn:how`). Follow the configuration that selects behavior.
3. **For why** (`haydn:why`): the history of the lines with `git log -L`, the change requests they name with `gh pr view` or `scripts/haydn change status --change N`, and the decisions that cite the path. Quote what authors wrote; mark your reading as inference.
4. **Settle disputes with a run** when static reading leaves two explanations: a test, or a debugger in batch mode, recorded with `check`. A runtime value is observed, never deduced. When no check is authorized, name the check that would settle it.
5. **Answer first**, then the path with `path:line`, then the gaps.

**Delegating**: give each `haydn-investigator` the repository path, the commit, the question, the paths it may read, and what is already established. Its return is a claim until you check the cited lines.

**Which command tests this?** `scripts/haydn discover --repo . --policy-ref HEAD --scope PATH --intent test`.
