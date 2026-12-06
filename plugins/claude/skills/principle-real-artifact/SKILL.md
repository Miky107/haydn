---
name: principle-real-artifact
description: "Apply before saying it works: observe the real artifact, not that it compiles, a mock or your report."
user-invocable: false
---

# Prove it on the real artifact

"It compiles", a mock, or your own report is not the observation a criterion asks for.

**Why:** most "done" claims that turn out wrong were true of something nearby: the unit, the mock, the old build.

**How:** run the check that observes what the criterion says, on the candidate, recorded with `check VERIFIER` (`haydn:red-green`). A criterion about an endpoint, command or screen needs an application check (`haydn:environment`), not a unit test.
