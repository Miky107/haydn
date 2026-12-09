---
name: build
description: "Changing code: sends a bug fix, feature, refactor or pull request to its specific skill, and covers a change none of them fits."
---

# Build and fix

## Route

Before anything else, load the skill whose row matches the request or the moment, with the Skill tool, and follow it. Continue in this skill only when no row matches.

| The request or moment | Skill |
| --- | --- |
| Something fails, regressed or behaves wrongly | `haydn:bugfix` |
| New or changed behavior | `haydn:feature` |
| Restructure without changing behavior | `haydn:refactor` |
| Several tickets or slices, in parallel or unattended | `haydn:parallel` |
| A pull request to open, its CI to fix, its comments to answer | `haydn:ship` |
| Before the first edit: a branch, a run, every criterion recorded | `haydn:red-green` |
| The change crosses a function or module boundary, or moves a contract | `haydn:design` |
| Competing whole implementations | `haydn:arena` |
| Claiming nothing uses something, or changing a signature, default or output | `haydn:impact` |
| A claim about complexity, analyzers, tests or coverage | `haydn:measure` |
| A runtime value matters | `haydn:why` |
| The user corrects you, or a mistake recurs | `haydn:prevent` |
| A criterion about an endpoint, command or screen, or `no_runner` | `haydn:environment` |
| You think you are done | `haydn:evaluate` |
| The run ends, or the user says reflect | `haydn:reflect` |
| Earlier work to resume | `haydn:recall` |
| Runs, checks, receipts and delivery | `haydn:haydn` |

A request with several asks: route each ask by its row and carry out each; finishing one is not a reason to end the turn while the next step is yours.

## No row matches

Make the smallest change that meets every criterion, and prove it. The bar is the recorded criteria (`scripts/haydn status`), never the kickoff text. `scripts/haydn` is in this skill's directory; where it cannot run, do the step yourself and mark the evidence unrecorded.

## Report

Write for the user in plain words: what changed, what is verified, what is still pending, and what is only inferred. Leave out ids, commands, receipts, skill and principle names and Haydn's internal names unless the user asks; an agent taking over gets them in a handoff.
