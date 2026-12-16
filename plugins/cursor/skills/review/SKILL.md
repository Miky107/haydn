---
name: review
description: "Judging a change: sends a diff, security or performance review to its specific skill, and covers a review none of them fits."
---

# Review

## Route

Before anything else, load the skill whose row matches the request or the moment, with the Skill tool, and follow it. Continue in this skill only when no row matches.

| The request or moment | Skill |
| --- | --- |
| Review a branch, diff or pull request | `haydn:review-change` |
| Authentication, authorization, secrets, input handling, dependencies | `haydn:security` |
| Faster, cheaper, or a performance claim | `haydn:performance` |
| A finding is only suspected | `haydn:interrogate` |
| A claim about complexity, analyzers, tests or coverage | `haydn:measure` |
| A claim that consumers are unaffected | `haydn:impact` |
| Design quality or taste is in question, or working code looks heavier than needed | `haydn:taste`, then `haydn:judo` |
| The diff edits AGENTS.md, rules, skills or spec docs, or prose states a checkable rule | `haydn:enforce-not-prose` |
| A runtime value matters | `haydn:why` |
| A finding is about what a user sees | `haydn:environment` |
| No check covers a behavior | `haydn:lever`, `haydn:drive` for an app |
| The change touches concurrency or retries | `haydn:formal` |
| The run's policy requires an independent review, or the review is done | `haydn:evaluate` |

## No row matches

Review a candidate: a finding names an exact location, the condition that triggers it and its consequence. Edit nothing unless asked. The bar is the run's recorded criteria (`scripts/haydn status`). Before reporting, every cited location passes `scripts/haydn validate-review`. `scripts/haydn` is in this skill's directory; where it cannot run, do the step yourself and mark the evidence unrecorded.

## Report

Write for the user in plain words: what changed, what is verified, what is still pending, and what is only inferred. Leave out ids, commands, receipts, skill and principle names and Haydn's internal names unless the user asks; an agent taking over gets them in a handoff.
