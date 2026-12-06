---
name: principle-new-fact-per-attempt
description: "Apply after two failed fixes on one premise: stop and observe the premise."
user-invocable: false
---

# A repeated attempt needs a new fact

If two fixes that share one assumption failed, the next action observes that assumption. It is not a third fix.

**Why:** a third attempt on the same premise usually fails for the same reason, and each failure makes the premise feel more certain.

**How:** write down what both attempts assumed. Observe it: a debugger in batch mode, a logpoint, or a test that prints the value, recorded with `check`. For an intermittent case, `attribute` compares candidate and baseline under matched conditions. Only a new fact justifies the next fix.
