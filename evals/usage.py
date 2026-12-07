#!/usr/bin/env python3
"""How agents use Haydn in their own sessions, read from the transcripts each
host keeps.

    python3 evals/usage.py [--since 14d|YYYY-MM-DD] [--json] [--haydn BINARY]

For each host (Claude Code, omp, Codex) and each kind of session (real work,
or Haydn's own evals under a `haydn-eval-` directory), it counts sessions that
called at least one tool, the Haydn skills they loaded on their own or because
the user typed the command, the Haydn commands they ran, the fact commands
and `evaluate` among them, and their subagents by type. With `--haydn` it
also counts the runs in the store by state.

Counts are sessions, not calls: a session that ran `check` five times counts
once for `check`. A command counts only where `haydn` stands in command
position, so a commit message or quoted text that names it does not; a
command reached through a shell variable is not counted.
"""
import argparse
import collections
import datetime
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parent.parent
EVAL_MARKERS = ("haydn-eval-",)
FACTS = {"structural", "surface", "dependencies", "mentions", "similar", "complexity", "trace",
         "read-source", "packages", "runs", "notes", "mutants", "attribute", "impact", "environment"}
SHELLS = {"bash", "exec_command", "shell", "local_shell"}
EDITS = {"edit", "write", "multiedit", "notebookedit", "apply_patch"}
# Subagent types reported by name; any other plugin's agents are counted together
# so that a report never names a third-party or private plugin.
BUILT_IN_AGENTS = {"general-purpose", "Explore", "Plan", "fork", "(default)"}
IN_COMMAND_POSITION = r"(?:^|[;&|(\n`]|\$\()\s*(?:\w+=\S*[ \t]+)*(?:[^\s=]*/)?haydn[ \t]+"
COMMAND = re.compile(IN_COMMAND_POSITION + r"([a-z][a-z-]*)")
PLAYBOOK = re.compile(IN_COMMAND_POSITION + r"playbook[ \t]+show[ \t]+([a-z][a-z-]*)")
START_KIND = re.compile(IN_COMMAND_POSITION + r"start\b[^;&|\n]*--kind[ \t]+([a-z]+)")
SHELL_STRING = re.compile(r"\b(?:ba|z)?sh\s+-\w*c\s+['\"]")
SKILL_FILE = re.compile(r"haydn[^\s\"']*/skills/([a-z][a-z-]*)/SKILL\.md")
SKILL_URL = re.compile(r"^skill://([a-z][a-z-]*)")
# Codex drives its tools from a JavaScript `exec` tool: tools.exec_command({cmd: "..."}).
EXEC_CALL = re.compile(r"tools\.(\w+)\(")
JS_COMMAND = re.compile(r"""\{\s*["']?cmd["']?\s*:\s*("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|`[^`]*`)""")
TYPED = re.compile(r"<command-name>/?haydn[:-]([a-z][a-z-]*)</command-name>|^\s*/haydn[:-]([a-z][a-z-]*)")


def skill_names():
    return {path.name for path in (ROOT / "plugin/skills").iterdir() if (path / "SKILL.md").is_file()}


def haydn_skill(name, names):
    """The Haydn skill a host names `name`, or None."""
    for prefix in ("haydn:", "haydn-"):
        if name.startswith(prefix):
            rest = name[len(prefix):]
            return rest if rest in names else None
    return None


def commands(text):
    """Haydn subcommands that `text`, a shell command line, runs."""
    return COMMAND.findall(SHELL_STRING.sub(";", text))


def playbooks(text):
    """The playbook stems that `text` opens with `playbook show`, and the work
    kinds it starts a run for (whose output carries that kind's playbook)."""
    flat = SHELL_STRING.sub(";", text)
    return PLAYBOOK.findall(flat), START_KIND.findall(flat)


def js_string(literal):
    if literal.startswith('"'):
        try:
            return json.loads(literal)
        except ValueError:
            pass
    return literal[1:-1].replace("\\'", "'")


def exec_calls(script):
    """The tool calls a Codex `exec` script makes."""
    for match in EXEC_CALL.finditer(script):
        command = JS_COMMAND.match(script, match.end())
        yield match.group(1), {"cmd": js_string(command.group(1))} if command else {}


def tool_calls(record):
    """(name, arguments) for each tool call in a transcript record."""
    message = record.get("message") if isinstance(record.get("message"), dict) else {}
    content = message.get("content")
    for block in content if isinstance(content, list) else []:
        if isinstance(block, dict) and block.get("type") in ("tool_use", "toolCall"):
            yield block.get("name", ""), block.get("input", block.get("arguments")) or {}
    payload = record.get("payload")
    if isinstance(payload, dict) and payload.get("type") in ("function_call", "custom_tool_call"):
        arguments = payload.get("arguments", payload.get("input", ""))
        if payload.get("name") == "exec" and isinstance(arguments, str):
            yield "exec", {"script": arguments}
            yield from exec_calls(arguments)
            return
        try:
            arguments = json.loads(arguments) if isinstance(arguments, str) else arguments
        except ValueError:
            arguments = {"command": arguments}
        yield payload.get("name", ""), arguments


def user_text(record):
    message = record.get("message") if isinstance(record.get("message"), dict) else {}
    if record.get("type") != "user" and message.get("role") != "user":
        return ""
    content = message.get("content")
    if isinstance(content, str):
        return content
    return "\n".join(block.get("text", "") for block in content or []
                     if isinstance(block, dict) and block.get("type") in ("text", "input_text"))


def shell_text(arguments):
    if not isinstance(arguments, dict):
        return str(arguments)
    parts = [arguments.get(key) for key in ("command", "cmd")]
    return "\n".join(" ".join(part) if isinstance(part, list) else part for part in parts if part)


def cwd_of(record):
    for holder in (record, record.get("payload")):
        if isinstance(holder, dict) and isinstance(holder.get("cwd"), str):
            return holder["cwd"]
    return None


def read_session(path, names):
    """What one transcript shows, or None when it called no tool."""
    session = {"tools": 0, "cwd": None, "auto": set(), "typed": set(), "commands": set(),
               "subagents": collections.Counter(), "edits": 0, "playbooks": set(), "kinds": set()}
    with open(path, encoding="utf-8", errors="replace") as lines:
        for line in lines:
            try:
                record = json.loads(line)
            except ValueError:
                continue
            if not isinstance(record, dict):
                continue
            session["cwd"] = session["cwd"] or cwd_of(record)
            for match in TYPED.finditer(user_text(record)):
                name = match.group(1) or match.group(2)
                if name in names:
                    session["typed"].add(name)
            for name, arguments in tool_calls(record):
                session["tools"] += 1
                lowered = name.lower()
                raw = json.dumps(arguments) if not isinstance(arguments, str) else arguments
                if name == "Skill" and isinstance(arguments, dict):
                    skill = haydn_skill(str(arguments.get("skill", "")), names)
                    if skill:
                        session["auto"].add(skill)
                if lowered == "read" and isinstance(arguments, dict):
                    found = SKILL_URL.match(str(arguments.get("path", "")))
                    if found and (found.group(1) in names or haydn_skill(found.group(1), names)):
                        session["auto"].add(haydn_skill(found.group(1), names) or found.group(1))
                session["auto"].update(skill for skill in SKILL_FILE.findall(raw) if skill in names)
                if lowered in SHELLS:
                    session["commands"].update(commands(shell_text(arguments)))
                    shown, kinds = playbooks(shell_text(arguments))
                    session["playbooks"].update(shown)
                    session["kinds"].update(kinds)
                if name in ("Agent", "Task", "spawn_agent") and isinstance(arguments, dict):
                    kind = arguments.get("subagent_type") or arguments.get("agent_type") or "(default)"
                    session["subagents"][kind] += 1
                if lowered in EDITS:
                    session["edits"] += 1
    return session if session["tools"] else None


def stores(home, claude_dir):
    yield "claude", claude_dir / "projects"
    yield "omp", home / ".omp/agent/sessions"
    yield "codex", home / ".codex/sessions"


def is_eval(path, cwd, markers):
    return any(marker in str(path) or marker in (cwd or "") for marker in markers)


def empty():
    return {"sessions": 0, "skill_sessions": 0, "autonomous_skill_sessions": 0, "typed_skill_sessions": 0,
            "skills": {}, "command_sessions": 0, "commands": {}, "fact_sessions": 0, "evaluate_sessions": 0,
            "editing_sessions": 0, "subagents": {"haydn": 0, "other": 0, "by_type": {}}}


def add(totals, session):
    totals["sessions"] += 1
    typed, auto = session["typed"], session["auto"]
    totals["skill_sessions"] += bool(typed or auto)
    totals["autonomous_skill_sessions"] += bool(auto and not typed)
    totals["typed_skill_sessions"] += bool(typed)
    for skill in typed | auto:
        counts = totals["skills"].setdefault(skill, {"autonomous": 0, "typed": 0})
        counts["typed" if skill in typed else "autonomous"] += 1
    totals["command_sessions"] += bool(session["commands"])
    for command in session["commands"]:
        totals["commands"][command] = totals["commands"].get(command, 0) + 1
    totals["fact_sessions"] += bool(session["commands"] & FACTS)
    totals["evaluate_sessions"] += "evaluate" in session["commands"]
    totals["editing_sessions"] += bool(session["edits"])
    roles = totals["subagents"]
    for kind, count in session["subagents"].items():
        roles["haydn" if "haydn" in kind else "other"] += count
        named = kind if "haydn" in kind or kind in BUILT_IN_AGENTS else "(other plugins)"
        roles["by_type"][named] = roles["by_type"].get(named, 0) + count


def ordered(value):
    if isinstance(value, dict):
        return {key: ordered(value[key]) for key in sorted(value)}
    return value


def runs_by_state(haydn):
    listed = json.loads(subprocess.run([*shlex.split(haydn), "runs", "list"], capture_output=True, text=True,
                                       check=True).stdout)
    return dict(sorted(collections.Counter(run.get("status", "unknown") for run in listed["runs"]).items()))


def report(home, since=None, claude_dir=None, markers=EVAL_MARKERS, haydn=None):
    """Counts per host and kind of session, for transcripts changed at or after `since`."""
    home = Path(home)
    names = skill_names()
    hosts = {}
    for host, store in stores(home, Path(claude_dir) if claude_dir else home / ".claude"):
        if not store.is_dir():
            continue
        for path in sorted(store.rglob("*.jsonl")):
            if "subagents" in path.relative_to(store).parts:
                continue
            if since is not None and path.stat().st_mtime < since:
                continue
            session = read_session(path, names)
            if session is None:
                continue
            kind = "eval" if is_eval(path.relative_to(store), session["cwd"], markers) else "real"
            add(hosts.setdefault(host, {}).setdefault(kind, empty()), session)
    result = {"since": since and datetime.datetime.fromtimestamp(since, datetime.timezone.utc).isoformat(),
              "hosts": ordered(hosts)}
    if haydn:
        result["runs"] = runs_by_state(haydn)
    return result


def parse_since(text):
    if text.endswith("d") and text[:-1].isdigit():
        return time.time() - int(text[:-1]) * 86400
    return datetime.datetime.fromisoformat(text).replace(tzinfo=datetime.timezone.utc).timestamp()


def rate(part, whole):
    return f"{part}/{whole} ({100 * part / whole:.0f}%)" if whole else f"{part}/0"


def render(result):
    lines = [f"since {result['since'] or 'the first transcript'}"]
    for host, kinds in result["hosts"].items():
        for kind, t in kinds.items():
            whole = t["sessions"]
            roles = t["subagents"]
            lines += [f"\n{host} · {kind} · {whole} sessions with tool calls",
                      f"  loads a Haydn skill        {rate(t['skill_sessions'], whole)}",
                      f"    on its own               {rate(t['autonomous_skill_sessions'], whole)}",
                      f"    typed by the user        {rate(t['typed_skill_sessions'], whole)}",
                      f"  edits files                {rate(t['editing_sessions'], whole)}",
                      f"  runs a Haydn command       {rate(t['command_sessions'], whole)}",
                      f"  runs a fact command        {rate(t['fact_sessions'], whole)}",
                      f"  runs evaluate              {rate(t['evaluate_sessions'], whole)}",
                      f"  subagents: haydn roles {roles['haydn']}, other {roles['other']}"]
            for skill, counts in sorted(t["skills"].items(), key=lambda item: -sum(item[1].values())):
                lines.append(f"  skill {skill:<22} on its own {counts['autonomous']}, typed {counts['typed']}")
            for command, count in sorted(t["commands"].items(), key=lambda item: -item[1]):
                lines.append(f"  command {command:<20} {count}")
    if "runs" in result:
        lines.append("\nruns by state: " + ", ".join(f"{state} {n}" for state, n in result["runs"].items()))
    return "\n".join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--since", help="14d for the last 14 days, or a date such as 2026-11-27")
    parser.add_argument("--json", action="store_true", help="print one JSON document")
    parser.add_argument("--home", help="the directory holding .claude, .omp and .codex (default: ~)")
    parser.add_argument("--claude-dir", help="Claude Code's configuration directory "
                                             "(default: CLAUDE_CONFIG_DIR, else HOME/.claude)")
    parser.add_argument("--haydn", help="the haydn command whose runs are counted by state, such as 'haydn' or 'sh scripts/haydn'")
    args = parser.parse_args(argv)
    home = Path(args.home) if args.home else Path.home()
    claude_dir = args.claude_dir or (None if args.home else os.environ.get("CLAUDE_CONFIG_DIR"))
    result = report(home, since=parse_since(args.since) if args.since else None,
                    claude_dir=claude_dir, haydn=args.haydn)
    print(json.dumps(result, indent=2) if args.json else render(result))


if __name__ == "__main__":
    sys.exit(main())
