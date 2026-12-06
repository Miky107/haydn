---
name: principle-one-owner
description: "Apply when a rule already lives somewhere: extend that owner, never add a second."
user-invocable: false
---

# One owner per rule

Find where the decision is already made and extend that owner. A new unit needs a responsibility of its own or a real consumer.

**Why:** two owners of one rule disagree sooner or later, and a fix lands in only one of them.

**How:** search for where the value is computed or checked (grep, the host's go-to-definition and find-references), not where it is used. Name the owner in your design. If you still add a unit, say what it hides and which dependency it adds.
