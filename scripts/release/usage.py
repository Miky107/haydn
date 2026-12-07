#!/usr/bin/env python3
"""How many sessions loaded each Haydn skill and playbook, read from the
transcripts the hosts keep on this machine.

    python3 scripts/release/usage.py [--since 30d|YYYY-MM-DD] [--json] [--home DIR]

A skill is loaded by a Claude Code `Skill` call, a `Read` of its `SKILL.md`, or
a Codex call that reads it. A playbook is opened by `haydn playbook show STEM`;
`haydn start --kind KIND` carries that kind's playbook in its own output, so it
is counted apart. Every count is sessions, not calls, and a skill or playbook
used twice in a session counts once. Skills the plugin ships and nobody loaded
are listed with 0. The window defaults to the last 30 days.

The hosts' directories and the names they give tools are read by
`evals/usage.py`, which this script reuses; the core knows none of them. The
script reports and never gates: it exits 0 whatever it finds.
"""
import argparse
import collections
import importlib.util
import json
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parent.parent.parent
SPEC = importlib.util.spec_from_file_location("usage", ROOT / "evals/usage.py")
usage = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(usage)

WINDOW = "30d"
# `start --kind` names a work kind; its bundled playbook has another stem.
KIND_STEM = {"perf": "performance"}


def report(home, since, claude_dir=None):
    """Sessions per skill and playbook, real work only, over transcripts changed at or after `since`."""
    home = Path(home)
    names = usage.skill_names()
    skills, shown, carried = collections.Counter(), collections.Counter(), collections.Counter()
    sessions = 0
    for _, store in usage.stores(home, Path(claude_dir) if claude_dir else home / ".claude"):
        if not store.is_dir():
            continue
        for path in sorted(store.rglob("*.jsonl")):
            if "subagents" in path.relative_to(store).parts or path.stat().st_mtime < since:
                continue
            session = usage.read_session(path, names)
            if session is None or usage.is_eval(path.relative_to(store), session["cwd"], usage.EVAL_MARKERS):
                continue
            sessions += 1
            skills.update(session["auto"])
            shown.update(session["playbooks"])
            carried.update(KIND_STEM.get(kind, kind) for kind in session["kinds"])
    return {
        "since": usage.datetime.datetime.fromtimestamp(since, usage.datetime.timezone.utc).isoformat(),
        "sessions": sessions,
        "skills": {name: skills[name] for name in sorted(names | set(skills))},
        "playbooks": dict(sorted(shown.items())),
        "playbooks_carried_by_start": dict(sorted(carried.items())),
    }


def render(result):
    lines = [f"since {result['since']} · {result['sessions']} sessions with tool calls",
             f"\nskills loaded ({sum(1 for n in result['skills'].values() if n)} of {len(result['skills'])})"]
    lines += [f"  {name:<24} {count}" for name, count in
              sorted(result["skills"].items(), key=lambda item: (-item[1], item[0]))]
    for title, key in (("playbooks opened with `playbook show`", "playbooks"),
                       ("playbooks carried by `start --kind`", "playbooks_carried_by_start")):
        lines.append(f"\n{title}")
        lines += [f"  {name:<24} {count}" for name, count in
                  sorted(result[key].items(), key=lambda item: (-item[1], item[0]))] or ["  none"]
    return "\n".join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--since", default=WINDOW, help="30d for the last 30 days (default), or a date such as 2026-11-27")
    parser.add_argument("--json", action="store_true", help="print one JSON document")
    parser.add_argument("--home", help="the directory holding the hosts' session directories (default: ~)")
    parser.add_argument("--claude-dir", help="Claude Code's configuration directory "
                                             "(default: CLAUDE_CONFIG_DIR, else HOME/.claude)")
    args = parser.parse_args(argv)
    home = Path(args.home) if args.home else Path.home()
    claude_dir = args.claude_dir or (None if args.home else os.environ.get("CLAUDE_CONFIG_DIR"))
    result = report(home, usage.parse_since(args.since), claude_dir)
    print(json.dumps(result, indent=2) if args.json else render(result))
    return 0


if __name__ == "__main__":
    sys.exit(main())
