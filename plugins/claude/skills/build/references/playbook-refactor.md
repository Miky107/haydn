# Playbook: refactor

Done when behavior is shown unchanged and the structure is better for a named reader or change.

1. **Say what improves**: the change that becomes local, or what a caller no longer needs to know. No such statement, no refactor.
2. **Pin behavior** before editing: find the checks that cover it and run them on the baseline. Add characterization tests for observables nothing covers, and see them pass on the baseline.
3. **Find the consumers**: `structural`, `surface` and `dependencies`, including published interfaces.
4. **Subtract first.** Remove dead code and duplicate routes the change would otherwise carry.
5. **Move in verifiable steps.** Each step builds and passes before the next. Keep behavior changes out; when one is required, separate it so each can be attributed.
6. **Measure**: `scripts/haydn complexity --repo . --base TREE --candidate CANDIDATE`. A lower number is not the goal; check that decisions did not just move out of sight.
7. **Expectations stay.** A rewritten assertion or snapshot means behavior changed; treat it as one.
8. **Verify and review** the final candidate, then report what got simpler and what the evidence covers.
