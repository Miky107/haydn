---
name: plan
description: "Understanding code and deciding what to build: sends an investigation, research, design, shaping or ticket request to its specific skill, and covers a question none of them fits."
---

# Understand and plan

## Route

Before anything else, load the skill whose row matches the request or the moment, with the Skill tool, and follow it. Continue in this skill only when no row matches.

| The request or moment | Skill |
| --- | --- |
| How code works, or where something happens | `haydn:how` |
| Why code is so, or behaves so | `haydn:why` |
| A behavior or subsystem to understand end to end | `haydn:investigate` |
| An earlier run, decision or note may cover it | `haydn:recall` |
| Which library, approach or technique; sources that disagree; whether it exists already | `haydn:research` |
| A vague idea, or requirements to settle | `haydn:shape` |
| Design, plan, specify, split or write tickets | `haydn:ticket` |
| A design moves a contract, owner, boundary or data shape, or running something could settle a fork | `haydn:design` |
| Claiming nothing uses something, or sizing a change | `haydn:impact` |
| A claim about complexity, analyzers, tests or coverage | `haydn:measure` |
| A costly or disputed design | `haydn:interrogate` |
| Each acceptance criterion needs the check that would fail without it | `haydn:red-green` |

A request with several asks: route each ask by its row and carry out each; planning one part is not a reason to end the turn while the next step is yours.

## No row matches

Produce an answer, a design or tickets that rest on what the repository and its documents say. Change no product code; `haydn:build` does that. `scripts/haydn` is in this skill's directory; where it cannot run, do the step yourself and mark the evidence unrecorded.

## Report

Write for the user in plain words: what changed, what is verified, what is still pending, and what is only inferred. Leave out ids, commands, receipts, skill and principle names and Haydn's internal names unless the user asks; an agent taking over gets them in a handoff.
