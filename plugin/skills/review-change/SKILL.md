---
name: review-change
description: "Review a branch, diff or pull request - intent, weakened checks, risk, design - with findings at exact locations. Use to review or audit a change."
---

# Review a change

Done when each criterion has a verdict with evidence and every finding names its location, condition and effect. Edits nothing unless asked. `scripts/haydn` is in this skill's directory. When the session start says this project changes the `review-change` playbook, run `scripts/haydn playbook show review-change` and follow what it prints instead of the steps below. Steps are guidance, never a checklist to copy or skips to explain. Note what you observe with `scripts/haydn log "text"`.

1. **Fix the trees**: the base (`git merge-base BASE HEAD`) and the candidate commit; `git rev-parse COMMIT^{tree}` gives the tree IDs later commands take. Read the rules from the base: `scripts/haydn discover --repo . --policy-ref BASE`.
2. **State the intent** from the ticket and commits. Compare each required behavior with the run's criteria in `scripts/haydn status`: a requirement with no criterion is a finding. Group the changes (`git diff --stat BASE...HEAD`); a group nothing explains is a finding (`scope-review` in a run).
3. **Weakened checks first**: `scripts/haydn gates inventory --run RUN` lists relaxed gate values and bypasses and how much it inspected. Read the diff of tests, snapshots, fixtures, CI and lint configuration and the home's policy and environment files for the rest: skipped tests, loosened assertions, new suppressions. Each needs a reason tied to a requirement; one that remains is named as a weakening in the findings ([never-weaken-checks](references/principles.md#never-weaken-checks)).
4. **Then risk**: data and migration safety, concurrency and retries, trust boundaries (`haydn:security`), consumers and compatibility (`haydn:impact`), failure paths. Changed generated files: `scripts/haydn generated --repo . --base BASE_TREE --candidate CANDIDATE_TREE`.
5. **Then design**: read `scripts/haydn quality signals` (`haydn:taste`) for a missed co-change, scatter or a size crossing. An unneeded abstraction or file, a second implementation of a rule, or a responsibility in the wrong owner is a finding; correctness and security findings go through `haydn:interrogate`, not taste.
6. **Claims about complexity, analyzer findings, coverage or speed** cite a recorded check of a declared tool (`haydn:measure`, `haydn:performance`).
7. **Prove findings**: write the failing test in a temporary file and run `scripts/haydn check VERIFIER --probe-file LOCAL=PATH`, which leaves the checkout alone. For a consequential change, `haydn:interrogate`. An unproved concern is a hypothesis with the check that would settle it.
8. **Write and validate**: put each finding and coverage gap in the shape `scripts/haydn review-schema` prints, citing exact ranges, and send it on standard input to `scripts/haydn validate-review --repo . --base BASE_TREE --candidate CANDIDATE_TREE`. Fix each location it rejects, or move the finding to coverage gaps; never drop it silently.
9. **Independent review and findings** that hold delivery: `haydn:evaluate`.
10. **Report** findings by consequence. No style findings without a repository rule.

[Review cases](references/cases-review.md) cover large diffs, moved logic, errors, documentation and disagreeing findings.
