"""Effect evaluation: does Haydn improve an agent's work, measured against controls?

The harness is a maintainer tool. See README.md (evals) and ADR 0091. Nothing in
this package calls a model except `ClaudeRunner`, which only the `effect run`
command reaches.
"""
