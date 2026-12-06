---
name: principle-smallest-change
description: "Apply while editing: every changed line traces to a criterion; revert the rest."
user-invocable: false
---

# Smallest change that meets the criteria

Every group of changed lines traces to a requirement. An unexplained one is reverted or approved.

**Why:** unrelated edits hide the change under review, break things nobody asked to touch and make a failure harder to attribute.

**How:** read `git diff` before each commit and name the criterion behind each hunk. Keep formatting, renames and drive-by fixes out, or put them in their own commit with their own reason.
