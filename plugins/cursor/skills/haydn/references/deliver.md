# Deliver a local candidate

Delivery is a recorded decision about one exact tree. Haydn checks that the required verifications and reviews exist for that tree and records it. Haydn asks the user nothing; a delivery over a weakening (a waiver, a dropped criterion, a relaxed gate) is recorded and named in the report. Use the same store as verification and review.

## 1. Check readiness

Run `scripts/haydn status --run RUN_UUID` and follow its `next_action` (the run playbook (`playbook.md`)). Settle what it names before delivery:

- **Scope:** record `reconcile_scope` for the candidate, then read `scripts/haydn scope-review --run RUN_UUID --subject TREE_ID`. Revert the run's own out-of-scope changes, or run the `revise-scope` command it names. Never revert the user's existing work.
- **Findings:** list them with `scripts/haydn findings --run RUN_UUID`, and record each as corrected or unresolved with `dispose_finding` (settle scope and review findings (`coordinator.md#settle-scope-and-review-findings`)). Refute or defer one with `dispose_finding`, which applies; the report names it.
- **Worktree:** `default_branch` or `branch_changed` under `worktree` is yours to clear: switch the checkout back to the run's branch, or to a branch of its own if the run opened on the default branch, then read `status` again.
- **Criteria:** `status` lists each one's `state`. Meet a `criterion_unverified` or `criterion_never_failed` one with the verifier; a `criterion_repro_failing` one, or a `repro-` one `criterion_unverified`, comes from an interrogation: fix the cause, then `scripts/haydn interrogate verify`; run `criterion attest` for a `criterion_unattested` one; it applies. Before delivery, reread the ticket and add any requirement that has no criterion.
- **Missing evidence:** route to the verification (`verify.md`) or review (`haydn:review-change`) steps.
- **Refs:** `target_changed` or `policy_changed` after you committed the candidate on the target or policy ref: move your commit to its own branch and restore the ref to the run's baseline commit. If someone else moved it, stop and report.

Then run `scripts/haydn handoff --repo . --run RUN_UUID --subject TREE_ID` for the exact candidate. Its `delivery` is `delivery_ready` or `delivery_pending`; the concise result lists the blockers, and `--full` (or `detail.artifact` with `artifact show`) adds the receipts.

- **Pending:** tell the user what each outstanding requirement still needs, in plain words: "no independent review yet", not `review_independence_unverified`. Do not argue that a requirement is satisfied by other evidence. `verifier_inputs_unavailable` means the verifier's case report names no input the policy holds (case coverage (`coordinator.md#inspect-configured-case-coverage`)); tell the user that the check's inputs are not set up, since only a policy change clears it. A verifier without a case report counts on a clean exit; say that it passed without per-case detail.
- **Ready:** continue.

## 2. Compare the evidence

Compare the referenced verifier receipts and the independent review with the implementer's own claims. Keep disagreements and coverage gaps visible in your report; readiness does not erase them.

## 3. Deliver

Run the command; it applies:

```sh
scripts/haydn deliver --run RUN_UUID --subject TREE_ID --request-id REQUEST_UUID
```

See `cli.md#operator-commands`. Haydn rechecks the target and policy refs and may refuse if they moved.

## 4. Report

Tell the user what was delivered and what verified it, in plain words; keep the delivered tree, the verifier attempts and the review assignment from the receipt for a handoff. Recover a lost delivery response with `scripts/haydn request show --request-id REQUEST_UUID`. A claim about current readiness needs a fresh `status` and `handoff`. Never call the candidate green or passing unless a receipt records the check passing on that exact tree; otherwise say the check is pending. Name each weakening the run carries and its reason: a run with one is not plain "verified".
