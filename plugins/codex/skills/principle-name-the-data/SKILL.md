---
name: principle-name-the-data
description: "Apply when designing a function or type: state the data and invalid states before control flow."
user-invocable: false
---

# Name the data first

State the types and the invalid states before you write the control flow. Make the wrong call fail at the boundary that claims to prevent it.

**Why:** control flow written before the data is fixed handles states that should not exist and misses ones that do.

**How:** name one wrong call that matters. Check whether existing types or validation already stop it. Compare the smallest representation that does, and add a test that the wrong call is refused (`haydn:red-green`).
