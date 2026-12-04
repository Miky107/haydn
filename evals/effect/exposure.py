"""Did Haydn run in a full-arm session?

Haydn's own store answers whether a run started and how many checks ran
(`haydn runs list --store FILE` reports each run's attempts); the trace says
which Haydn skills loaded. A session that did none of these did not exercise
Haydn: it is reported as "not exercised", never as a loss.
"""
import json
import subprocess

from . import trace


def list_runs(haydn, store, timeout=60):
    """The `runs` array of `haydn runs list --store STORE`, or None when it cannot be read."""
    try:
        process = subprocess.run([str(haydn), "runs", "list", "--store", str(store)], capture_output=True,
                                 text=True, timeout=timeout, stdin=subprocess.DEVNULL)
        return json.loads(process.stdout)["runs"] if process.returncode == 0 else None
    except (OSError, ValueError, KeyError, subprocess.TimeoutExpired):
        return None


def measure(lines, runs):
    """started: a run exists in the store; checks: attempts across them;
    skills: Haydn skills loaded. `runs` None means the store was unreadable."""
    runs = runs or []
    checks = sum(int(run.get("attempts") or 0) for run in runs if isinstance(run, dict))
    loaded = trace.skills(lines)
    return {"started": bool(runs), "runs": len(runs), "checks": checks, "skills": loaded,
            "exercised": bool(runs) or checks > 0 or bool(loaded)}
