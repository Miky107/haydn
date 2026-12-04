"""Refuse a task that cannot detect a fix.

The control is a no-op run: the base commit, untouched, scored by the same
function that scores a real run. If the hidden test passes there, nothing the
agent does can show an effect.
"""
from dataclasses import dataclass, field

from . import score, worktree


@dataclass
class Validation:
    ok: bool
    reason: str = ""
    base_exit: int = None
    base_passing: list = field(default_factory=list)   # regression tests that pass on the base
    head: str = ""


def validate(task, root):
    directory = worktree.prepare(task.repo, task.base, root, f"validate-{task.id}")
    try:
        head = worktree.head(directory)
        result = score.score(task, directory, head)
        if result.fixed:
            return Validation(False, "the hidden test passes on the base with no change, so it cannot detect a fix",
                              result.hidden_exit, [], head)
        if result.hidden_exit in {126, 127, None}:
            return Validation(False, f"the hidden test cannot run on the base (exit {result.hidden_exit}): "
                              f"{result.output.strip()[-200:]}", result.hidden_exit, [], head)
        if task.noop_expect_exit is not None and result.hidden_exit != task.noop_expect_exit:
            return Validation(False, f"the hidden test exits {result.hidden_exit} on the base, "
                              f"not the expected {task.noop_expect_exit}", result.hidden_exit, [], head)
        missing = [" ".join(command) for command in map(list, task.regression_tests)
                   if list(command) not in result.regression_passing]
        if missing:
            return Validation(False, f"regression tests fail on the base: {missing}", result.hidden_exit, [], head)
        return Validation(True, "", result.hidden_exit, result.regression_passing, head)
    finally:
        worktree.remove(directory)
