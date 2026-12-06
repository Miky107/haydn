---
name: principle-test-can-fail
description: "Apply when adding or trusting a test: see it fail for the right reason first."
user-invocable: false
---

# A test must be able to fail

See a test fail for the expected reason on the baseline, or against a deliberate fault, before you trust it. Never derive the expected value with the code under test.

**Why:** a test that cannot fail reports success whatever the code does.

**How:** follow `haydn:red-green`: the same `check` fails before the change and passes after it. For changed logic, `mutants VERIFIER` breaks each added line; a surviving mutant names logic no case covers.
