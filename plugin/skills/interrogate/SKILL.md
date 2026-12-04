---
name: interrogate
description: Use for a consequential change, a disputed design or a claim you doubt, even if not asked. Adversaries try to break it; only a failing probe counts.
---

# Interrogate a candidate

A concern counts only when a run shows it. `scripts/haydn` is in this skill's directory.

1. **Build the packet**: the candidate (the working copy or a commit), the criteria, the verifier to run and the paths in scope. Leave out your reasoning and the implementer's report.
2. **Send two `haydn-adversary` subagents** with the same packet, on different models when the host lets you choose. Each tries to break the candidate and proves each break with a probe.
3. **A probe** is a failing test in a temporary file, run with `scripts/haydn check VERIFIER --probe-file LOCAL=PATH`. It runs on the candidate plus that file, leaves the checkout alone, and is recorded as a probe, never as evidence about the change.
4. **Weigh the returns**: a break counts only when its probe fails on the candidate. Two models agreeing proves nothing; one proven break outweighs both. An unproved concern is a hypothesis with the check that would settle it.
5. **Act**: fix a proven break at its cause (`haydn:bugfix`) and keep its probe as a regression test. Report refuted attacks and untested hypotheses.

On a host without subagents, run the attack yourself and say that independence is missing.
