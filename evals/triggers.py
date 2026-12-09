#!/usr/bin/env python3
"""Does each skill trigger on its own requests, and stay quiet on near misses?

    python3 scripts/package.py claude
    python3 evals/triggers.py [--skill NAME]... [--runs 3] [--model MODEL]
        [--real-env] [--jobs 4] [--max-tools 6] [--json FILE]
        [--host claude|omp] [--package DIR] [--effort LEVEL]

evals/triggers.json gives, for every skill except the internal ones, queries
that should load it and near misses that should not. Each query runs `claude
-p` RUNS times in a fresh scratch repository with the packaged plugin, and the
run counts as triggered when the Skill tool loads `haydn:NAME` among the first
MAX_TOOLS tool calls; the session is stopped there, so a run costs one or two
model turns. A skill passes at a trigger rate of at least 80 % on its should
queries and at most 10 % on its should-not queries.

A router's should query also passes when the session loads any skill the
router's packaged SKILL.md names (its family), since a router sends a request
to its playbook; a leaf's should query needs that exact leaf, and every
should-not query is exact. Each miss lists the skills the wrong runs loaded
instead, so a built-in such as code-review shows up as a competitor.

--real-env keeps the user's own settings and plugins, so the skill competes
with everything else the user has installed, as in a real session; the
installed Haydn plugin is disabled so that only the packaged one answers.
Without it the session reads no user or project settings.

--host omp runs `omp -p --mode json` instead (python3 scripts/package.py omp
first; --package defaults to dist/omp/haydn). Oh My Pi loads a skill when the
model reads `skill://NAME`, so that read is the load, and the session is
stopped at MAX_TOOLS tool calls as for Claude. The package is loaded with
`-e`, and the scratch repository carries `.omp/plugin-overrides.json`, which
disables the installed Haydn plugin for that project only, plus a --config
overlay that ignores the flat `haydn-*` skills an `agents` install adds, so
only the packaged Haydn answers; the user's own omp configuration, models and
other extensions are read, never written. Without --real-env the session
loads nothing but the packaged skills (`--no-skills --skill DIR`, no
extensions, rules or context files). --model picks the omp model; by default
it is omp's own configured default, and the report names the models seen.

This spends tokens. routing.py is the free, lexical check that CI runs.
"""

import argparse
from concurrent.futures import ThreadPoolExecutor
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parent.parent
PACKAGES = {"claude": ROOT / "dist/claude/haydn", "omp": ROOT / "dist/omp/haydn"}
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


def omp_skills_called(lines, max_tools):
    """The skills an `omp --mode json` session loaded among its first
    `max_tools` tool calls, and whether the stream reached that limit. Oh My Pi
    loads a skill when the model reads `skill://NAME[/...]` (or the skill's
    SKILL.md by path); the tool calls are the `toolCall` blocks of a finished
    assistant message."""
    called, tools = [], 0
    for line in lines:
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if not isinstance(event, dict) or event.get("type") != "message_end":
            continue
        message = event.get("message")
        if not isinstance(message, dict) or message.get("role") != "assistant":
            continue
        for block in message.get("content") or []:
            if not isinstance(block, dict) or block.get("type") != "toolCall":
                continue
            tools += 1
            arguments = block.get("arguments")
            path = arguments.get("path") if isinstance(arguments, dict) else None
            if block.get("name") == "read" and isinstance(path, str):
                found = (re.match(r"skill://([^/:\s]+)", path)
                         or re.search(r"(?:^|/)skills/([a-z0-9-]+)/SKILL\.md", path))
                if found:
                    called.append(found.group(1))
            if tools >= max_tools:
                return called, True
    return called, False


def omp_models(lines):
    """The `provider/model` pairs the assistant messages of an omp stream name."""
    models = set()
    for line in lines:
        try:
            event = json.loads(line)
        except ValueError:
            continue
        message = event.get("message") if isinstance(event, dict) else None
        if isinstance(message, dict) and message.get("role") == "assistant" and message.get("model"):
            models.add(f"{message.get('provider', '?')}/{message['model']}")
    return models


def omp_failed(lines):
    """Whether an omp session produced no answer to count: no assistant
    message ended, or one ended with an error (a provider refusal or limit)."""
    ended = False
    for line in lines:
        try:
            event = json.loads(line)
        except ValueError:
            continue
        message = event.get("message") if isinstance(event, dict) else None
        if (isinstance(event, dict) and event.get("type") == "message_end" and isinstance(message, dict)
                and message.get("role") == "assistant"):
            ended = True
            if message.get("stopReason") == "error" or message.get("errorMessage"):
                return True
    return not ended


def skill_name(called):
    """`haydn:NAME` or `NAME` as the plugin's own skill NAME; None for a skill
    of another plugin."""
    plugin, sep, name = called.partition(":")
    if not sep:
        return called
    return name if plugin == PLUGIN else None


def family(skill, package):
    """The skills whose loading answers a should query for `skill`: the skill
    itself and, for a router, every skill its packaged SKILL.md names as
    `haydn:NAME` (`haydn-NAME` on a flat host, `skill://NAME` in Oh My Pi)."""
    names = {skill}
    manifest = tomllib.loads((ROOT / "plugin/skills.toml").read_text())["skills"]
    if manifest.get(skill, {}).get("type") != "router":
        return names
    text = (package / "skills" / skill / "SKILL.md").read_text(encoding="utf-8")
    for name in re.findall(rf"(?:{PLUGIN}[:-]|skill://)([a-z][a-z0-9-]*)", text):
        if (package / "skills" / name / "SKILL.md").is_file():
            names.add(name)
    return names


def triggered(called, skill, accepted=None):
    accepted = accepted or {skill}
    return any(skill_name(item) in accepted for item in called)


def summarize(results):
    """Per skill: the trigger rate on should and should-not queries, and
    whether it passes. `results` holds (skill, kind, query, [bool per run]) and
    optionally, as a fifth item, the skills each run loaded; a miss then names
    the skills the wrong runs loaded, with how often."""
    report = {}
    for skill, kind, query, runs, *loaded in results:
        entry = report.setdefault(skill, {"should": [0, 0], "should_not": [0, 0], "misses": []})
        entry[kind][0] += sum(runs)
        entry[kind][1] += len(runs)
        wrong = sum(runs) if kind == "should_not" else len(runs) - sum(runs)
        if wrong:
            miss = {"kind": kind, "query": query, "wrong": wrong, "runs": len(runs)}
            if loaded:
                instead = {}
                for hit, called in zip(runs, loaded[0]):
                    if hit == (kind == "should_not"):
                        for name in called or ["(none)"]:
                            instead[name] = instead.get(name, 0) + 1
                miss["loaded"] = dict(sorted(instead.items()))
            entry["misses"].append(miss)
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
    if args.effort:
        argv += ["--effort", args.effort]
    return argv


def omp_command(query, args, overlay):
    """`omp -p` with machine-readable events. The packaged Haydn is loaded with
    -e; `overlay` is the --config file that hides the other installed copies."""
    argv = ["omp", "-p", "--mode", "json", "--no-session", "--no-title", "--config", str(overlay),
            "--max-time", str(args.max_time)]
    if args.real_env:
        argv += ["-e", str(args.package)]
    else:
        argv += ["--no-skills", "--no-extensions", "--no-rules", "--no-context-files", "--no-lsp"]
        for skill in sorted((args.package / "skills").iterdir()):
            argv += ["--skill", str(skill)]
    if args.model:
        argv += ["--model", args.model]
    return argv + [query]


def run_once(query, args, repo, overlay=None):
    """The skills one session loaded before its first MAX_TOOLS tool calls."""
    omp = args.host == "omp"
    read = omp_skills_called if omp else skills_called
    process = subprocess.Popen(omp_command(query, args, overlay) if omp else command(query, args),
                               cwd=repo, stdin=subprocess.DEVNULL,
                               stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    lines = []
    try:
        for line in process.stdout:
            lines.append(line)
            called, done = read(lines, args.max_tools)
            if done:
                break
    finally:
        process.kill()
        process.wait()
    if omp:
        args.models.update(omp_models(lines))
        args.sessions[0] += 1
        args.sessions[1] += omp_failed(lines)
    return read(lines, args.max_tools)[0]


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


def omp_overlay(directory, repo):
    """What keeps the installed Haydn out of an omp session without touching
    the user's omp configuration: the project's plugin override disables the
    installed plugin for this scratch repository only, and the --config overlay
    ignores the flat `haydn-*` skills (and the entry skill's namespaced
    duplicate) that an `agents` install leaves in ~/.agents/skills."""
    (repo / ".omp").mkdir()
    (repo / ".omp/plugin-overrides.json").write_text(json.dumps({"disabled": ["haydn-omp"]}) + "\n")
    overlay = Path(directory) / "omp-overlay.yml"
    overlay.write_text('skills:\n  ignoredSkills:\n    - "haydn-*"\n    - "agents/haydn"\n')
    return overlay


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--skill", action="append", help="only these skills (repeatable)")
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--model")
    parser.add_argument("--effort", help="claude only: the session's effort level (low, medium, high, ...)")
    parser.add_argument("--real-env", action="store_true", help="keep the user's settings and plugins")
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--max-tools", type=int, default=6)
    parser.add_argument("--host", choices=sorted(PACKAGES), default="claude",
                        help="the agent CLI that runs the sessions (default claude)")
    parser.add_argument("--max-time", type=int, default=120, help="omp only: seconds before a session is stopped")
    parser.add_argument("--package", type=Path, help="the packaged plugin (default dist/HOST/haydn)")
    parser.add_argument("--json", type=Path, help="write the full report here")
    args = parser.parse_args()
    args.package = (args.package or PACKAGES[args.host]).resolve()
    args.models = set()
    args.sessions = [0, 0]  # omp sessions run, and those that failed to answer
    if not (args.package / "skills").is_dir():
        sys.exit(f"package the plugin first: python3 scripts/package.py {args.host}")
    cases = json.loads(CASES.read_text(encoding="utf-8"))
    unknown = sorted(set(args.skill or []) - set(cases))
    if unknown:
        sys.exit(f"no trigger cases for {unknown}")
    work = [(skill, kind, query) for skill in (args.skill or sorted(cases))
            for kind in ("should", "should_not") for query in cases[skill][kind]]
    with tempfile.TemporaryDirectory(prefix="haydn-triggers-") as directory:
        repo = scratch_repository(directory)
        overlay = omp_overlay(directory, repo) if args.host == "omp" else None

        def evaluate(item):
            skill, kind, query = item
            loaded = [run_once(query, args, repo, overlay) for _ in range(args.runs)]
            accepted = family(skill, args.package) if kind == "should" else None
            return skill, kind, query, [triggered(called, skill, accepted) for called in loaded], loaded

        with ThreadPoolExecutor(max_workers=args.jobs) as pool:
            results = list(pool.map(evaluate, work))
    report = summarize(results)
    if args.json:
        run = {"host": args.host, "package": str(args.package), "runs": args.runs,
               "real_env": args.real_env, "models": sorted(args.models),
               "sessions": args.sessions[0], "failed_sessions": args.sessions[1]}
        args.json.write_text(json.dumps({"_run": run, **report}, indent=2, ensure_ascii=False) + "\n")
    failed = [skill for skill, entry in report.items() if not entry["pass"]]
    for skill, entry in sorted(report.items()):
        print(f"{'ok  ' if entry['pass'] else 'FAIL'} {skill}: should {entry['should_rate']:.0%}, "
              f"should-not {entry['should_not_rate']:.0%}")
        for miss in entry["misses"]:
            instead = ", ".join(f"{name} {count}" for name, count in miss.get("loaded", {}).items())
            print(f"       {miss['kind']}: {miss['query']!r} wrong {miss['wrong']}/{miss['runs']}"
                  + (f" (loaded: {instead})" if instead else ""))
    if args.models:
        print("models: " + ", ".join(sorted(args.models)))
        print(f"sessions: {args.sessions[0]}, failed to answer: {args.sessions[1]}")
    print(f"triggers: {len(report) - len(failed)}/{len(report)} skills pass")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
