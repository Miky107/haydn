---
name: principle-subtract-first
description: "Apply before adding a file, module, interface or dependency: show no existing owner can do it."
user-invocable: false
---

# Subtract first

Before you add a file, module, interface or dependency, show that existing code cannot do the job. Remove dead code and duplicate routes the change would otherwise carry.

**Why:** every addition is code someone must read, test and keep consistent; a second route for one rule drifts from the first.

**How:** grep for the rule's names, error messages and data types; read the closest match, its callers and its tests before writing a new one. A structural search (an ast-grep or semgrep rule) finds code of the same shape when names differ. A match is a lead, not proof of shared ownership: requirements that only look alike stay separate.
