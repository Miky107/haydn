"""One file per task, written by the user.

    id = "cart-total"                 # the file stem
    repo = "https://example.invalid/cart.git"   # a URL or a local path
    base = "3f2a9c1"                  # the commit the agent starts from
    prompt = "total([5, 7]) returns 7 and should return 12."
    hidden_test = ["python3", "-m", "unittest", "-q", "hidden_cart"]
    # optional
    hidden_files = { "hidden_cart.py" = "..." }   # written only when scoring
    regression_tests = [["python3", "-m", "unittest", "-q", "test_cart"]]
    noop_expect_exit = 1              # the exit the hidden test must give on the base
    test_globs = ["tests/**"]         # what counts as a test file; has a default
    timeout_seconds = 600             # per hidden or regression command

The hidden test never reaches the agent: its files are written after the run,
and the prompt may not name its command or its files. A task whose hidden test
passes on the unmodified base cannot detect a fix and is refused.
"""
from dataclasses import dataclass
import re
import tomllib
from pathlib import Path

from . import home

KEYS = {"id", "repo", "base", "prompt", "hidden_test", "hidden_files", "regression_tests",
        "noop_expect_exit", "test_globs", "timeout_seconds"}
REQUIRED = ("id", "repo", "base", "prompt", "hidden_test")
ID = re.compile(r"^[a-z0-9][a-z0-9._-]*$")
COMMIT = re.compile(r"^[0-9a-f]{7,40}$")
# A shell that could not find or start the command, or a timeout.
BROKEN_EXITS = {126, 127, None}


class TaskError(ValueError):
    pass


@dataclass(frozen=True)
class Task:
    id: str
    repo: str
    base: str
    prompt: str
    hidden_test: tuple
    hidden_files: tuple = ()          # ((path, text), ...)
    regression_tests: tuple = ()      # (argv, ...)
    noop_expect_exit: int = None
    test_globs: tuple = ()
    timeout_seconds: int = 600


def argv(value, field):
    if not (isinstance(value, list) and value and all(isinstance(part, str) and part for part in value)):
        raise TaskError(f"{field} must be a non-empty list of strings")
    return tuple(value)


def parse(text, stem=None):
    """The task a TOML document describes, or `TaskError` naming every problem."""
    try:
        data = tomllib.loads(text)
    except tomllib.TOMLDecodeError as error:
        raise TaskError(f"not valid TOML: {error}")
    problems = [f"missing {key}" for key in REQUIRED if key not in data]
    problems += [f"unknown key {key}" for key in sorted(set(data) - KEYS)]
    if problems:
        raise TaskError("; ".join(problems))
    for key in ("id", "repo", "base", "prompt"):
        if not isinstance(data[key], str) or not data[key].strip():
            problems.append(f"{key} must be a non-empty string")
    if problems:
        raise TaskError("; ".join(problems))
    if not ID.match(data["id"]):
        problems.append("id must be lowercase letters, digits, dots, dashes or underscores")
    if stem is not None and data["id"] != stem:
        problems.append(f"id {data['id']!r} must equal the file name {stem!r}")
    if not COMMIT.match(data["base"]):
        problems.append("base must be a commit hash (7 to 40 hex digits), not a branch name")
    try:
        hidden_test = argv(data["hidden_test"], "hidden_test")
        regression = tuple(argv(item, "regression_tests entry") for item in data.get("regression_tests", []))
    except TaskError as error:
        raise TaskError("; ".join(problems + [str(error)]))
    files = data.get("hidden_files", {})
    if not isinstance(files, dict) or not all(isinstance(k, str) and isinstance(v, str) for k, v in files.items()):
        problems.append("hidden_files must map relative paths to text")
        files = {}
    for path in files:
        parts = Path(path).parts
        if Path(path).is_absolute() or ".." in parts or not parts:
            problems.append(f"hidden_files path {path!r} must be relative and inside the repository")
    expect = data.get("noop_expect_exit")
    if expect is not None and (not isinstance(expect, int) or isinstance(expect, bool) or expect == 0
                               or expect in BROKEN_EXITS):
        problems.append("noop_expect_exit must be a failing exit status the test itself gives (not 0, 126 or 127)")
    globs = data.get("test_globs", [])
    if not (isinstance(globs, list) and all(isinstance(item, str) for item in globs)):
        problems.append("test_globs must be a list of strings")
    timeout = data.get("timeout_seconds", 600)
    if not isinstance(timeout, int) or isinstance(timeout, bool) or not 1 <= timeout <= 7200:
        problems.append("timeout_seconds must be between 1 and 7200")
    # The prompt is what the agent reads: it may not carry the hidden test.
    prompt = data["prompt"]
    if " ".join(hidden_test) in prompt:
        problems.append("the prompt shows the hidden test command")
    problems += [f"the prompt names the hidden file {path!r}" for path in files if path in prompt]
    if problems:
        raise TaskError("; ".join(problems))
    return Task(data["id"], data["repo"], data["base"], prompt, hidden_test, tuple(sorted(files.items())),
                regression, expect, tuple(globs), timeout)


def load(path):
    path = Path(path)
    try:
        return parse(path.read_text(encoding="utf-8"), path.stem)
    except TaskError as error:
        raise TaskError(f"{path.name}: {error}")


def load_all(directory):
    """Every `*.toml` task in `directory`, by file name. An empty directory is an error."""
    paths = sorted(Path(directory).glob("*.toml"))
    if not paths:
        raise TaskError(f"no task files (*.toml) in {directory}")
    return [load(path) for path in paths]


def task_set_hash(directory):
    """The hash of the task files themselves, so editing one changes the set."""
    return home.digest_files((path.name, path.read_bytes()) for path in Path(directory).glob("*.toml"))
