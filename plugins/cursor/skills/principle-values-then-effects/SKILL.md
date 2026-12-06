---
name: principle-values-then-effects
description: "Apply when logic mixes decisions with reads and writes: decide with values, act at the edge."
user-invocable: false
---

# Decide with values, act at the edge

Prefer a decision that is repeatable from explicit inputs, with its effects applied by their current owner.

**Why:** a decision tangled with I/O can only be tested by staging the world, and moving it silently changes when reads and writes happen.

**How:** when you move a read or write, check that reads still happen when they must, that the order of effects is kept, and what happens after a failure halfway. Test the decision directly with values; test the edge with the real effect.
