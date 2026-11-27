# Playbook: review a change

Done when each criterion has a verdict with evidence and every finding names condition and effect.

1. **Pin** base and candidate; read the rules from the base tree.
2. **State the intent** from the ticket and commits. Group the changes; list groups nothing explains.
3. **Facts first**: `structural`, `surface`, `similar`, `complexity`, `packages`, `generated`, and `dependencies` where rules exist. Report coverage gaps.
4. **Gate integrity first.** Look for removed or skipped tests, rewritten expectations, loosened assertions, new suppressions, raised timeouts, and changes to CI, verifiers or `.haydn/`. Each needs a reason tied to an approved requirement.
5. **Then risk**: data and migration safety, concurrency and retries, trust boundaries ([security](playbook-security.md)), consumers and compatibility, and failure paths.
6. **Then design**: an unneeded abstraction or file, a second implementation of an existing rule, a responsibility in the wrong owner.
7. **Prove findings** with a run when one is cheap and authorized; an unproved concern is a hypothesis with the check that would settle it.
8. **Validate locations** with `validate-review`, record an independent review when the policy requires it, and report findings by consequence. No style findings without a repository rule.
