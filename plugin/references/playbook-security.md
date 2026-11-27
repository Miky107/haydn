# Playbook: security of a change

Done when each affected rule has an observed allow and deny case, or is reported unverified.

1. **Name the boundary**: who calls, with which identity, on which resource, and which effect must be refused.
2. **Trace untrusted input** to where it is interpreted: queries, commands, paths, templates, deserializers, and model prompts and outputs.
3. **Check the effect, not the response.** A denied request must leave no state, job or output behind; include deferred work.
4. **Allow and deny** under matched conditions, through the real entry point.
5. **Secrets and data**: nothing new in logs, errors, receipts or fixtures; no new destination for data without approval.
6. **Dependencies**: `scripts/haydn packages --repo . --base TREE --candidate CANDIDATE`; a new or re-sourced package needs a reason and its install behavior.
7. **Report** exploitable findings with the path and a bounded demonstration in the repository's own tests. Never probe a system you were not authorized to test.
