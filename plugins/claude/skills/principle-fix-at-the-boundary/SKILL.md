---
name: principle-fix-at-the-boundary
description: "Apply when a mistake recurs: a type, lint rule or check before a reminder."
user-invocable: false
---

# Fix recurring mistakes at their boundary

Prevent a recurring mistake with a type, a check or a verifier before you add a reminder.

**Why:** a reminder relies on someone reading it at the right moment; a check fails at that moment on its own.

**How:** load `haydn:prevent`. In order: remove the wrong path, make it a type or lint error that names the right route, add a behavior test, and write guidance only for judgment calls.
