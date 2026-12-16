---
name: security
description: "Review a change's security - boundary, untrusted input, allow and deny cases, secrets, dependencies. Use for auth, permissions, secrets or input handling."
---

# Security of a change

Done when each affected rule has an observed allow case and deny case, or is reported unverified. `scripts/haydn` is in this skill's directory. When the session start says this project changes the `security` playbook, run `scripts/haydn playbook show security` and follow what it prints instead of the steps below. Steps are guidance, never a checklist to copy or skips to explain. Note what you observe with `scripts/haydn log "text"`.

1. **Name the boundary**: who calls, with which identity, on which resource, and which effect must be refused.
2. **Trace untrusted input** to where it is interpreted: queries, commands, paths, templates, deserializers, and model prompts and outputs (`haydn:how`).
3. **Check the effect, not the response.** A denied request must leave no state, job or output behind; include deferred work.
4. **Allow and deny** under matched conditions, through the real entry point, each recorded with `scripts/haydn check` (`haydn:environment` for a running application).
5. **Secrets and data**: nothing new in logs, errors, receipts or fixtures; no new destination for data unless the task needs it; the report names it. Follow what an error writes: the caller's answer, logs, stores, exports.
6. **Dependencies**: read the diff of the manifests and lockfiles (`git diff BASE -- LOCKFILE`). A new or re-sourced package needs a reason, its install behavior, and the advisories for the version selected, from the repository's own audit tool run through `check` when it declares one.
7. **Report** exploitable findings with the path and a bounded demonstration in the repository's own tests. Never probe a system you were not authorized to test.
