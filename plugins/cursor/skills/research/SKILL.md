---
name: research
description: "Choose a library, approach or technique from primary sources, or settle which of two sources is right. Use before adding a dependency."
---

# Research before choosing

Done when the choice rests on cited sources, and what is still assumed has the check that would settle it. `scripts/haydn` is in this skill's directory. When the session start says this project changes the `research` playbook, run `scripts/haydn playbook show research` and follow what it prints instead of the steps below. Steps are guidance, never a checklist to copy or skips to explain. Note what you observe with `scripts/haydn log "text"`.

1. **Check whether anything needs building.** The outcome may already exist: find the supported entry point, run it and compare it with the request. If it meets the request, report it with the commit and stop; carry into design only what it cannot meet.
2. **Local first**: the code and its tests, its history (`git log -L`, `haydn:why`), `scripts/haydn runs search WORDS` for earlier runs that tried something similar and what failed, the notes, and the repository's decisions. Cite `path:line`.
3. **Primary sources** for anything outside the repository: the documentation for the version in use (read it from the lockfile), the specification, the dependency's source code. A blog post or an answer is a lead, not a source.
4. **Name each source's claim and its scope**: version, configuration, conditions. A mock shows how the caller handles a simulated answer; the provider's documentation shows what it promises; only a run of the real thing shows what it does.
5. **When sources disagree**, find the case that tells them apart and run it with `check`, or keep the claim unresolved and say which observation would settle it. Never pick the convenient one.
6. **When only an experiment can decide**, run a [bounded experiment](references/coordinator.md#design-experiments): the decision, the alternatives under the same conditions, a control and a limit on effort.
7. **Report** what each source established, the decision it supports and the assumptions still open. Record a durable finding with `scripts/haydn notes add --id ID --kind decision --path PATH -- "finding"`.
