---
name: principle-never-weaken-checks
description: "Apply when a test, assertion, snapshot, timeout or suppression is loosened to pass."
user-invocable: false
---

# Never weaken a check to pass it

A deleted or skipped test, a rewritten expectation, a raised timeout or a new suppression is a change to explain, tied to an approved requirement.

**Why:** weakening the check is the cheapest way to make red turn green, and it removes the evidence the criterion depends on.

**How:** read `git diff BASE -- PATH` for test files, snapshots, expected outputs, fixtures, CI configuration and lint settings. Look for skip markers, loosened assertions, new suppressions and raised limits. Each needs a reason tied to a requirement; for what must stay, check against the old expectation.
