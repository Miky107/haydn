"""A fresh checkout of the base commit, outside every repository.

The agent gets a clone with no remote, no other branch and no object the base
does not reach, so it cannot fetch the fix. Nothing is written into the source
repository: `git clone` only reads it.
"""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from . import home

GIT_ENV = {"GIT_TERMINAL_PROMPT": "0", "GIT_CONFIG_NOSYSTEM": "1", "GIT_OPTIONAL_LOCKS": "0"}


class WorktreeError(RuntimeError):
    pass


def git(directory, *args, check=True):
    process = subprocess.run(["git", "-C", str(directory), *args], capture_output=True, text=True,
                             env={**os.environ, **GIT_ENV})
    if check and process.returncode:
        raise WorktreeError(f"git {' '.join(args)}: {process.stderr.strip() or process.stdout.strip()}")
    return process.stdout


def work_root(parent=None):
    """A new directory for throwaway worktrees."""
    return Path(tempfile.mkdtemp(prefix="haydn-effect-", dir=parent)).resolve()


def shallow(source, base, destination):
    """Only the base commit, fetched by hash: no history, no other ref, no later fix."""
    destination.mkdir(parents=True)
    url = f"file://{source}" if Path(source).exists() else source
    git(destination, "init", "-q")
    git(destination, "fetch", "-q", "--depth", "1", url, base)
    git(destination, "checkout", "-q", "--detach", "FETCH_HEAD")
    (destination / ".git" / "FETCH_HEAD").unlink(missing_ok=True)


def clone(source, base, destination):
    """A full clone cut down to the base commit, for a host that will not serve a commit by hash."""
    process = subprocess.run(["git", "clone", "-q", "--no-checkout", "--no-hardlinks", source, str(destination)],
                             capture_output=True, text=True, env={**os.environ, **GIT_ENV})
    if process.returncode:
        raise WorktreeError(f"clone of {source} failed: {process.stderr.strip()}")
    git(destination, "checkout", "-q", "--detach", base)
    for ref in git(destination, "for-each-ref", "--format=%(refname)").split():
        git(destination, "update-ref", "-d", ref)
    git(destination, "remote", "remove", "origin", check=False)
    git(destination, "reflog", "expire", "--expire=now", "--all")
    git(destination, "gc", "-q", "--prune=now")


def prepare(source, base, root, name):
    """A detached checkout of `base` at `root/name`, cut off from its source."""
    source = str(Path(source).resolve()) if Path(source).exists() else source
    destination = Path(root) / name
    if Path(source).exists() and home.inside(destination, source):
        raise WorktreeError(f"the worktree {destination} would sit inside the repository {source}")
    try:
        shallow(source, base, destination)
    except WorktreeError:
        shutil.rmtree(destination, ignore_errors=True)
        clone(source, base, destination)
    return destination


def head(worktree):
    return git(worktree, "rev-parse", "HEAD").strip()


def remove(path):
    shutil.rmtree(path, ignore_errors=True)
