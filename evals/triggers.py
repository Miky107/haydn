#!/usr/bin/env python3
"""Does each skill trigger on its own requests, and stay quiet on near misses?

    python3 scripts/package.py claude
    python3 evals/triggers.py [--skill NAME]... [--runs 3] [--model MODEL]
        [--real-env] [--jobs 4] [--max-tools 3] [--json FILE]

evals/triggers.json gives, for every skill except the internal ones, queries
that should load it and near misses that should not. Each query runs `claude
-p` RUNS times in a fresh scratch repository with the packaged plugin, and the
run counts as triggered when the Skill tool loads `haydn:NAME` among the first
MAX_TOOLS tool calls; the session is stopped there, so a run costs one or two
model turns. A skill passes at a trigger rate of at least 80 % on its should
queries and at most 10 % on its should-not queries.

--real-env keeps the user's own settings and plugins, so the skill competes
with everything else the user has installed, as in a real session; the
installed Haydn plugin is disabled so that only the packaged one answers.
Without it the session reads no user or project settings.

This spends tokens. routing.py is the free, lexical check that CI runs.
"""

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent.parent
PACKAGE = ROOT / "dist/claude/haydn"
CASES = ROOT / "evals/triggers.json"
PLUGIN = "haydn"
SHOULD_RATE = 0.8
SHOULD_NOT_RATE = 0.1


def skills_called(lines, max_tools):
    """The skills a stream-json session loaded with the Skill tool among its
    first `max_tools` tool calls, and whether the stream reached that limit.
    Lines that are not JSON events are ignored."""
    called, tools = [], 0
    for line in lines:
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if not isinstance(event, dict) or event.get("type") != "assistant":
            continue
        for block in event.get("message", {}).get("content", []):
            if not isinstance(block, dict) or block.get("type") != "tool_use":
                continue
            tools += 1
            if block.get("name") == "Skill":
                skill = (block.get("input") or {}).get("skill")
                if isinstance(skill, str):
                    called.append(skill)
            if tools >= max_tools:
                return called, True
    return called, False


def skill_name(called):
    """`haydn:NAME` or `NAME` as the plugin's own skill NAME; None for a skill
    of another plugin."""
    plugin, sep, name = called.partition(":")
    if not sep:
        return called
    return name if plugin == PLUGIN else None


def triggered(called, skill):
    return any(skill_name(item) == skill for item in called)


def summarize(results):
    """Per skill: the trigger rate on should and should-not queries, and
    whether it passes. `results` holds (skill, kind, query, [bool per run])."""
    report = {}
    for skill, kind, query, runs in results:
        entry = report.setdefault(skill, {"should": [0, 0], "should_not": [0, 0], "misses": []})
        entry[kind][0] += sum(runs)
        entry[kind][1] += len(runs)
        wrong = sum(runs) if kind == "should_not" else len(runs) - sum(runs)
        if wrong:
            entry["misses"].append({"kind": kind, "query": query, "wrong": wrong, "runs": len(runs)})
    for skill, entry in report.items():
        hits, total = entry.pop("should")
        entry["should_rate"] = hits / total if total else None
        hits, total = entry.pop("should_not")
        entry["should_not_rate"] = hits / total if total else None
        entry["pass"] = ((entry["should_rate"] is None or entry["should_rate"] >= SHOULD_RATE)
                         and (entry["should_not_rate"] is None or entry["should_not_rate"] <= SHOULD_NOT_RATE))
    return report


def command(query, args):
    argv = ["claude", "-p", query, "--output-format", "stream-json", "--verbose",
            "--plugin-dir", str(args.package), "--no-session-persistence",
            "--settings", json.dumps({"enabledPlugins": {f"{PLUGIN}@{PLUGIN}": False}})]
    if not args.real_env:
        argv += ["--setting-sources", "project"]
    if args.model:
        argv += ["--model", args.model]
    return argv


def run_once(query, args, repo):
    """The skills one session loaded before its first MAX_TOOLS tool calls."""
    process = subprocess.Popen(command(query, args), cwd=repo, stdin=subprocess.DEVNULL,
                               stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    lines = []
    try:
        for line in process.stdout:
            lines.append(line)
            called, done = skills_called(lines, args.max_tools)
            if done:
                break
    finally:
        process.kill()
        process.wait()
    return skills_called(lines, args.max_tools)[0]


def scratch_repository(directory):
    """A small repository the session runs in, so requests about 'this code'
    meet a real checkout rather than the eval's own tree."""
    repo = Path(directory) / "app"
    repo.mkdir()
    (repo / "README.md").write_text("# app\n\nA small service. Run the tests with `python3 -m unittest`.\n")
    (repo / "app.py").write_text("def total(items, discount=0):\n    return sum(items) - discount\n")
    git = lambda *a: subprocess.check_output(["git", "-C", repo, *a], text=True).strip()
    git("init", "-q", "-b", "main")
    git("add", "-A")
    git("update-ref", "refs/heads/main", git("commit-tree", git("write-tree"), "-m", "baseline"))
    return repo


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--skill", action="append", help="only these skills (repeatable)")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--model")
    parser.add_argument("--real-env", action="store_true", help="keep the user's settings and plugins")
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--max-tools", type=int, default=3)
    parser.add_argument("--package", type=Path, default=PACKAGE)
    parser.add_argument("--json", type=Path, help="write the full report here")
    args = parser.parse_args()
    if not (args.package / "skills").is_dir():
        sys.exit("package the plugin first: python3 scripts/package.py claude")
    cases = json.loads(CASES.read_text(encoding="utf-8"))
    unknown = sorted(set(args.skill or []) - set(cases))
    if unknown:
        sys.exit(f"no trigger cases for {unknown}")
    work = [(skill, kind, query) for skill in (args.skill or sorted(cases))
            for kind in ("should", "should_not") for query in cases[skill][kind]]
    with tempfile.TemporaryDirectory(prefix="haydn-triggers-") as directory:
        repo = scratch_repository(directory)

        def evaluate(item):
            skill, kind, query = item
            runs = [triggered(run_once(query, args, repo), skill) for _ in range(args.runs)]
            return skill, kind, query, runs

        with ThreadPoolExecutor(max_workers=args.jobs) as pool:
            results = list(pool.map(evaluate, work))
    report = summarize(results)
    if args.json:
        args.json.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
    failed = [skill for skill, entry in report.items() if not entry["pass"]]
    for skill, entry in sorted(report.items()):
        print(f"{'ok  ' if entry['pass'] else 'FAIL'} {skill}: should {entry['should_rate']:.0%}, "
              f"should-not {entry['should_not_rate']:.0%}")
        for miss in entry["misses"]:
            print(f"       {miss['kind']}: {miss['query']!r} wrong {miss['wrong']}/{miss['runs']}")
    print(f"triggers: {len(report) - len(failed)}/{len(report)} skills pass")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
