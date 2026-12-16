"""Where the suites make their scratch places, and how a killed run is cleaned up.

Every suite makes its places here, never under $HOME: a test killed half way
leaves `target/haydn-test-places/pPID-NAME` behind, and the next run that imports
this module removes every place whose owner is gone or that is older than
`MAX_AGE`. `cargo clean` removes the whole directory with `target/`.

The directory lives in the checkout, so it is neither a temporary place (which
the guard treats as scratch) nor the home directory itself, and a container
engine that shares the checkout shares it too.
"""

import os
from pathlib import Path
import shutil
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent / "target" / "haydn-test-places"
# A Unix socket path holds about a hundred bytes: `ROOT` is too long for one in a deep
# checkout, so sockets get a short place under the system's temporary directory, which
# the same sweep cleans.
SHORT = Path(tempfile.gettempdir()) / f"haydn-test-places-{os.getuid()}"
MAX_AGE = 3 * 60 * 60


def _owner_alive(name):
    """Whether the process a place names still runs. A name that names none has no owner."""
    if not (name.startswith("p") and "-" in name and name[1:name.index("-")].isdigit()):
        return False
    try:
        os.kill(int(name[1:name.index("-")]), 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        pass
    return True


def sweep(now=None, root=None):
    """Remove the places of earlier runs; return their names."""
    if root is None:
        return [*sweep(now, ROOT), *sweep(now, SHORT)]
    now = time.time() if now is None else now
    removed = []
    if not root.is_dir():
        return removed
    for place in root.iterdir():
        try:
            old = now - place.lstat().st_mtime > MAX_AGE
            if old or not _owner_alive(place.name):
                shutil.rmtree(place, ignore_errors=True) if place.is_dir() and not place.is_symlink() \
                    else place.unlink(missing_ok=True)
                removed.append(place.name)
        except OSError:
            continue
    return removed


def temporary(prefix="haydn-"):
    """A `TemporaryDirectory` under `target/haydn-test-places`, named after this process."""
    ROOT.mkdir(parents=True, exist_ok=True)
    return tempfile.TemporaryDirectory(dir=ROOT, prefix=f"p{os.getpid()}-{prefix}")


def short(prefix="sock-"):
    """Like `temporary`, for a place whose paths must stay short, such as a socket's."""
    SHORT.mkdir(parents=True, exist_ok=True)
    return tempfile.TemporaryDirectory(dir=SHORT, prefix=f"p{os.getpid()}-{prefix}")


def socket_path(case, name="runner.sock"):
    """A path short enough to bind a Unix socket to, removed when `case` ends."""
    place = short()
    case.addCleanup(place.cleanup)
    return Path(place.name) / name


sweep()
