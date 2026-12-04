"""Where the harness keeps its files, and the hashes the preregistration binds.

Plans, runs, reports, judge records and built arms live in Haydn's home, never
in a repository. Every write goes through `write_atomic`, which refuses a path
outside the roots it is given.
"""
import hashlib
import json
import os
from pathlib import Path

HARNESS = Path(__file__).resolve().parent


def home():
    """`$HAYDN_EFFECT_HOME`, else `$XDG_STATE_HOME/haydn/effect`, else
    `~/.local/state/haydn/effect`."""
    explicit = os.environ.get("HAYDN_EFFECT_HOME")
    if explicit:
        root = Path(explicit)
    else:
        state = os.environ.get("XDG_STATE_HOME")
        base = Path(state) if state else Path(os.environ.get("HOME", "")) / ".local/state"
        root = base / "haydn" / "effect"
    if not root.is_absolute():
        raise SystemExit("the effect home must be an absolute path")
    return root


def canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def sha256_text(text):
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def digest_files(files):
    """sha256 over (relative path, content) pairs, in path order."""
    digest = hashlib.sha256()
    for relative, data in sorted(files):
        digest.update(relative.encode("utf-8") + b"\0" + data + b"\0")
    return digest.hexdigest()


def tree_hash(root):
    """The hash of every regular file under `root` by relative path."""
    root = Path(root)
    return digest_files((path.relative_to(root).as_posix(), path.read_bytes())
                        for path in root.rglob("*") if path.is_file() and not path.is_symlink())


def analyzer_hash(root=None):
    """sha256 over the harness files in path order: the code that decides what a
    result means. Caches are not part of it."""
    root = Path(root or HARNESS)
    return digest_files((path.relative_to(root).as_posix(), path.read_bytes())
                        for path in root.rglob("*")
                        if path.is_file() and "__pycache__" not in path.parts)


def inside(path, root):
    path, root = Path(os.path.realpath(path)), Path(os.path.realpath(root))
    return path == root or root in path.parents


def write_atomic(path, text, roots):
    """Write `text` to `path` through a temporary file, only inside `roots`."""
    path = Path(path)
    if not any(inside(path, root) for root in roots):
        raise PermissionError(f"refusing to write outside the effect home and its worktrees: {path}")
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + ".tmp")
    temporary.write_text(text, encoding="utf-8")
    os.replace(temporary, path)


def write_json(path, value, roots):
    write_atomic(path, json.dumps(value, indent=2, sort_keys=True, ensure_ascii=False) + "\n", roots)
