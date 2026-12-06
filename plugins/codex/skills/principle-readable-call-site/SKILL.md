---
name: principle-readable-call-site
description: "Apply when extracting or naming a function: judge it from its caller."
user-invocable: false
---

# Readable at the call site

Judge an extraction from its caller: does the name say what happens, and can a likely change be made in one place?

**Why:** code is read far more often from its callers than from its own body; an extraction that hides an effect or splits one change across files makes it harder to read.

**How:** read the call site aloud with only the name. If you must open the function to know whether it writes, retries or throws, rename or restructure it. Name the change you expect and count the places it would touch.
