# Review cases

Each case: when it applies, what to do, and the command that gives the fact.

- **The diff is large or mixed.** Group changes by purpose and list groups no requirement explains (`scope-review` in a run); one unexplained group is a finding.
- **A second implementation of a rule.** Search for code of the same shape (grep for names and messages, or an ast-grep or semgrep rule); compare both routes before calling it duplication, and check that reuse fits the caller's contract.
- **Logic moved, so complexity dropped.** Trace each decision from the same caller before and after: it stayed, moved to another owner, or moved into data. A complexity meter's number, recorded with `check`, does not show where the decision went.
- **Readability.** Judge from the caller: does the name say what happens, and could a likely change be made in one place?
- **Access control.** Check who may do what through the real entry point, allowed and denied, not only the policy text (`haydn:security`).
- **Errors and logs.** Follow what an error writes: the caller's answer, logs, stores, exports. Secrets and personal data must not reach a destination that may not hold them.
- **External checks.** `change status` gives each check, its producer and whether it also fails on the base; only the producer the policy names counts.
- **Dependencies changed.** Read the diff of the manifests and lockfiles for versions and sources; check installation, build and runtime effects and the advisories for the versions selected.
- **A performance concern.** Name the work that changed and the smallest check that tells the alternatives apart; a latency claim needs repeated comparable measurements (`haydn:performance`).
- **Documentation.** grep the documentation for the changed files and names; check each example and claim against the product, and fix the owning document.
- **Findings disagree.** Compare subject, inputs and how each was observed; run the case that decides it, or keep both with their scope.
- **A finding is only suspected.** Make it fail: a test, a request, a mutant. Unproved, it is a hypothesis with the check that would settle it.
