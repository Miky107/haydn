# Playbook: review a change

Done when each criterion has a verdict with evidence and every finding names condition and effect.

1. **Pin** base and candidate; read the rules from the base tree.
2. **State the intent** from the ticket and commits. List each required behavior and compare it with the run's criteria in `status`; a requirement with no criterion is a finding. Group the changes; list groups nothing explains.
3. **Facts first**: `structural`, `surface`, `similar`, `complexity`, `packages`, `generated`, `mentions`, and `dependencies` where rules exist. Report coverage gaps.
4. **Gate integrity first.** Run `scripts/haydn integrity --repo . --base BASE_TREE --candidate CANDIDATE_TREE`, read every lead, and also look inside the diff for skipped tests, loosened assertions, new suppressions and raised timeouts, which paths cannot show. Each needs a reason tied to an approved requirement; without one it is a finding.
5. **Then risk**: data and migration safety, concurrency and retries, trust boundaries ([security](playbook-security.md)), consumers and compatibility, and failure paths.
6. **Then design**: an unneeded abstraction or file, a second implementation of an existing rule, a responsibility in the wrong owner.
7. **Prove findings** with a run: write the failing test in a temporary file and run `scripts/haydn check VERIFIER --probe-file LOCAL=PATH`, which leaves the checkout alone. For a consequential change, also give an [adversary](roles.md) the candidate and criteria. An unproved concern is a hypothesis with the check that would settle it.
8. **Validate locations** with `validate-review`, record an independent review when the policy requires it, and report findings by consequence. No style findings without a repository rule.

## Fact commands

- `structural --base BASE_TREE --candidate CANDIDATE_TREE [--run RUN_UUID]`: changed functions and calls. With a run, `repository_syntax` adds the units an approved repository syntax provider reported, and `reconciliation` shows where it and the bundled extraction agree or conflict. A conflict or an `outside_coverage` silence is a coverage gap, not evidence that a unit is absent.
- `complexity --base BASE_TREE --candidate CANDIDATE_TREE [--run RUN_UUID]`: per-function complexity. Apply thresholds only to the method and scope the repository approved, and cite the method and coverage.
- `dependencies --base BASE_TREE --candidate CANDIDATE_TREE --run RUN_UUID`: dependency rules, witnesses, and affected consumers. Use `case_selection` to find existing cases. Resolve the run's scope before requesting a case marked `outside_scope`. A witness crosses configurations only through reported transitions into a rule's `transition_configurations`; read its `crossings`, and keep `transition_scope_missing` unresolved.
- `packages --base BASE_TREE --candidate CANDIDATE_TREE`: packages added, removed, upgraded, downgraded, or re-sourced in changed lockfiles, and lockfiles that changed without their manifest. Lock entries show what resolution selected, not what is installed or used at runtime; cite the reported coverage gaps when a finding depends on either.
- `generated --base BASE_TREE --candidate CANDIDATE_TREE [--run RUN_UUID]`: changed files that the policy's `[[generated]]` declarations own or read. `hand_edited_output` means an owned output changed without its sources: ask for the change in the sources or generator instead. `regeneration_required` means the outputs must be regenerated; only the `generated.ID` verifier's receipt on the exact candidate shows they were, never the diff alone. When a declaration has `regions` markers, `maintained_region` is an edit outside the generated regions and needs no regeneration; `region: unresolved` means the markers did not pair up, so treat it as a hand edit.
- `definitions`: for C or C++ symbols, the operator runs the lookup with an approved clangd image.
- `surface --base BASE_TREE --candidate CANDIDATE_TREE`: exported declarations added, removed, re-signed or (un)exported. Visibility is declared, not resolved; files whose coverage is not `parsed` or `absent` have no surface facts.
- `similar --base BASE_TREE --candidate CANDIDATE_TREE`: existing functions whose normalized shape scores at or above the threshold against each new or changed function. A match is a lead to an owner, not ownership: read its contract, callers and tests before suggesting reuse, and keep a shared-ownership claim unsupported when the requirements are independent. No match holds only for the reported `scope`; a different structure, `omitted_files` or `incomplete` files can hide the owner, so search further before claiming none exists. A match with `baseline: unchanged` existed before the change. When the baseline policy declares `[[owners]]`, `registry` resolves each owner on the candidate and a subject's `owners` names the contracts governing its path, even when the capped search missed the owner; a `stale_path`, `stale_symbol` or `uncovered` owner, or an `unavailable` registry, is a gap to report, not a resolved owner. `surface` marks a changed declaration's `owners` the same way.

Then read the changed contracts, nearby implementations, and affected callers.

## Write, validate and settle findings

### Write the findings

1. Get the shape with `scripts/haydn review-schema`.
2. Put each finding and each coverage gap in that shape. Cite exact source ranges on the pinned trees.
3. Validate: send the document on standard input to `scripts/haydn validate-review --repo . --base BASE_TREE --candidate CANDIDATE_TREE`.
4. For each validation error, read the cited source again and fix the location. If you cannot support a finding, move it to coverage gaps. Do not drop it silently.

### Independent review for a run

When the run's policy requires an independent review, follow [the packet contract](review-assignment.md):

1. The operator releases the packet with `evaluate prepare`.
2. Start a fresh, read-only `haydn-reviewer` subagent with only the `assignment`. Do not share your own findings or the implementer's report. A host without subagents gives it the role in [reviewer.md](reviewer.md).
3. Record the return with `evaluate record`. Only the operator can attest independence.

Do this before you share your own review, so the reviewer stays unanchored.

### Settle the findings

Each finding of an observed review holds delivery as `finding:FINDING_ID`. When `status` names them, or after you fix the code, run `scripts/haydn findings --run RUN_UUID` for each finding's criterion and state. Record a fix as `corrected` on the later candidate, checked by a successful attempt or a clean review of it; record a finding you cannot settle as `unresolved` with the reason. Both are `dispose_finding` requests ([settle scope and review findings](coordinator.md#settle-scope-and-review-findings)). Refuting or deferring a finding is the operator's `dispose-finding` command: show it and wait. A later candidate that changes the finding's path again makes its disposition stale.
