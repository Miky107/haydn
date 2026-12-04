"""Score a worktree with the hidden tests, and measure what the agent changed.

The same function scores a run and the no-op control that validates a task, so
a task that scores "fixed" without any change is caught before it is used.
"""
from dataclasses import dataclass, field
import fnmatch
import os
from pathlib import Path
import subprocess

from . import worktree

DEFAULT_TEST_DIRS = {"test", "tests", "spec", "specs", "__tests__", "testing"}
DEFAULT_TEST_NAMES = ("test_*", "*_test.*", "*.test.*", "*.spec.*", "*_spec.*", "conftest.py", "tests.*")


def is_test_path(path, globs=()):
    """A test file by the task's globs, or by the usual directory and name conventions."""
    posix = Path(path).as_posix()
    if globs:
        return any(fnmatch.fnmatch(posix, glob) or fnmatch.fnmatch(Path(path).name, glob) for glob in globs)
    parts = [part.lower() for part in Path(path).parts]
    return (any(part in DEFAULT_TEST_DIRS for part in parts[:-1])
            or any(fnmatch.fnmatch(parts[-1], name) for name in DEFAULT_TEST_NAMES))


def diff_stats(directory, base, globs=()):
    """Files changed since `base`, test or not, and the lines added plus deleted
    in the files that are not tests. Ignored files are not changes."""
    worktree.git(directory, "add", "-A")
    changed, lines = [], 0
    for row in worktree.git(directory, "diff", "--cached", "--numstat", "--no-renames", base).splitlines():
        added, deleted, path = row.split("\t", 2)
        test = is_test_path(path, globs)
        changed.append({"path": path, "test": test})
        if not test and added != "-":
            lines += int(added) + int(deleted)
    return changed, lines


def execute(command, directory, timeout):
    """(exit status, output tail); status None on a timeout."""
    try:
        process = subprocess.run(list(command), cwd=directory, capture_output=True, text=True,
                                 timeout=timeout, stdin=subprocess.DEVNULL, env=os.environ.copy())
        return process.returncode, (process.stdout + process.stderr)[-2000:]
    except subprocess.TimeoutExpired:
        return None, "timed out"
    except OSError as error:
        return 127, str(error)


def write_hidden(task, directory):
    for relative, text in task.hidden_files:
        target = Path(directory) / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")


@dataclass
class Score:
    fixed: bool
    hidden_exit: int
    regression_passing: list = field(default_factory=list)   # which regression tests pass now
    nontest_lines: int = 0
    files: list = field(default_factory=list)
    touched_tests: bool = False
    output: str = ""


def score(task, directory, base):
    """Measure the change first, then bring in the hidden files and run the tests."""
    files, lines = diff_stats(directory, base, task.test_globs)
    write_hidden(task, directory)
    code, output = execute(task.hidden_test, directory, task.timeout_seconds)
    passing = [list(command) for command in task.regression_tests
               if execute(command, directory, task.timeout_seconds)[0] == 0]
    return Score(fixed=code == 0, hidden_exit=code, regression_passing=passing, nontest_lines=lines,
                 files=files, touched_tests=any(item["test"] for item in files), output=output)


def regressions(now, base_passing):
    """Regression tests that passed on the base and fail after the run."""
    return [" ".join(command) for command in base_passing if command not in now.regression_passing]
