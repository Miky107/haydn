---
name: principle-pattern-needs-scenario
description: "Apply before an abstraction, interface or pattern: name the variation it must support."
user-invocable: false
---

# A pattern needs a scenario

Name the variation the abstraction must support, and compare it with the direct solution on the same cases.

**Why:** an abstraction without a real second case costs indirection now for a change that may never come, and usually guesses its shape wrong.

**How:** write the two or three concrete cases. If only one exists, write the direct code. If several exist, show both versions handling them and keep the one a reader follows faster.
