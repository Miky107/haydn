---
name: deliver
description: Check that an exact candidate tree meets its run's delivery requirements and have the operator record delivery. Use when the user asks whether a change is ready to ship or merge, or asks to deliver a Haydn run.
---

# Deliver a local candidate

Delivery is a recorded decision about one exact tree. Haydn checks that the required verifications and reviews exist for that tree; the operator confirms. Use the same store as verification and review.

## 1. Inspect readiness

Send an `inspect` request with `delivery_subject` set to the candidate tree to `scripts/haydn coordinator` ([coordinator requests](references/coordinator.md)).

- **Pending:** report each outstanding requirement exactly as Haydn names it, for example a missing verifier or `review_independence_unverified`. Route to the `verify` or `review` skill. Settle `finding:` and `scope` holds as `status` directs ([settle scope and review findings](references/coordinator.md#settle-scope-and-review-findings)). Do not argue that a requirement is satisfied by other evidence.
- **Ready:** continue.

## 2. Compare the evidence

Compare the referenced verifier receipts and the independent review with the implementer's own claims. Keep disagreements and coverage gaps visible in your report; readiness does not erase them.

## 3. Operator confirmation

Show the operator the exact command and wait:

```sh
scripts/haydn deliver --run RUN_UUID --subject TREE_ID --request-id REQUEST_UUID
```

This is operator-only. Haydn rechecks the target and policy refs after confirmation and may refuse if they moved.

## 4. Report

Report the delivered tree, the verifier attempts, and the review assignment from the receipt. Recover a lost delivery response by inspecting the run with the same request ID. A claim about current readiness needs a fresh inspection.
