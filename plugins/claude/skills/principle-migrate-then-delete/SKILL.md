---
name: principle-migrate-then-delete
description: "Apply when replacing a route you own: move every caller, then delete the old one."
user-invocable: false
---

# Migrate callers, then delete

When you own both the old and the new route, move every caller and delete the old route in the same change.

**Why:** an old route left "for now" becomes a second owner of the rule (`haydn:principle-one-owner`) and keeps attracting new callers.

**How:** find the callers (`haydn:impact`), migrate them, then run the same consumer query and record zero results with `check` before deleting. For a published route, deprecate and migrate instead, with the user's approval.
