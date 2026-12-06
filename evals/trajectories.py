#!/usr/bin/env python3
"""Scan agent transcripts for the signatures of defects Haydn has already had.

    python3 -I evals/trajectories.py [--json] [--strict] [--show-clean] [PATH ...]

Without PATH it reads every Claude Code transcript (`~/.claude/projects/**/*.jsonl`,
subagents included) and Codex rollout (`~/.codex/sessions/**/*.jsonl`). A PATH is a
transcript or a directory of them. For each session it prints the signatures it
found with a count and the line numbers of the transcript, so each one can be read
at that line; sessions with none are left out unless `--show-clean`. `--strict` exits
1 when any signature is found, for a fixture that must stay clean.

A signature is a text a real output carried, never a quotation of one: only what a
hook printed, what a haydn command returned and what the agent called or said count.
What any other command prints (a transcript, a file, a search) and a subagent's report
to its parent do not: they quote. Line numbers are the 1-based
lines of the file. The standard library only.

Signatures, each the way one defect showed itself:

  stop_block_repeated            the same Stop block, ids aside, twice or more in one session
  never_loaded_repeated          a hook said the session "never loaded" a skill, twice or more
  asks_user_to_run_haydn         an assistant message shows the user a haydn operator command,
                                 asks them to run a haydn command, or to open a terminal for
                                 Haydn (the user never runs Haydn; the agent does)
  too_large_to_scan              an output said a push is "too large to scan"
  os_error_without_path          an output says "os error N" with no path beside it
  no_runner_with_approve_automatically
                                 one output says `no_runner` and `approve_automatically`
  run_without_hook_output        a session shows an active run (`next_action`) and no
                                 Haydn hook ever printed anything the agent could read
  store_newer_than_release       "newer than this release supports"
  doctor_unready                 `haydn doctor` said `ready` is false
  unknown_subcommand             a haydn command that does not exist
  start_description_without_kind `haydn start "text"` with no kind
  plugin_root_in_command         a command the agent ran through `${CLAUDE_PLUGIN_ROOT}` failed;
                                 a subagent's shell does not set it

Counts are of occurrences in the transcript, not of sessions.
"""
import argparse
import collections
import json
from pathlib import Path
import re
import shlex
import sys

SIGNATURES = (
    "stop_block_repeated",
    "never_loaded_repeated",
    "asks_user_to_run_haydn",
    "too_large_to_scan",
    "os_error_without_path",
    "no_runner_with_approve_automatically",
    "run_without_hook_output",
    "store_newer_than_release",
    "doctor_unready",
    "unknown_subcommand",
    "start_description_without_kind",
    "plugin_root_in_command",
)

# The commands only the user may run: AGENTS.md lists them, and `criterion attest`.
OPERATOR = re.compile(
    r"\b(?:approve|setup runner|revise-scope|revise-task|revise-policy|decide|dispose-finding|"
    r"gates (?:propose|approve)|checkpoint|evaluate prepare|deliver|external approve(?:-group)?|"
    r"transfer (?:export|import)|run archive|artifact prune|criterion attest)\b"
)
CODE = re.compile(r"```.*?```|`[^`\n]+`", re.S)
HAYDN_COMMAND = re.compile(r"\bhaydn[\"']?\s+[a-z][a-z-]*")
ASK = re.compile(
    r"\b(?:please run|you (?:run|can run|need to run|must run|should run)|run (?:it|this|the following)|"
    r"ejecuta(?:lo)?|corre(?:lo)?|pega|un comando tuyo|tu terminal|your terminal)\b", re.I)
TERMINAL = re.compile(r"\b(?:open|abre|abrir|abra)\b[^.\n]{0,24}\bterminal\b", re.I)
ID = re.compile(
    r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b|\b[0-9a-f]{7,64}\b"
)
OS_ERROR = re.compile(r"os error \d+")
PATH = re.compile(r"[\w.@+-]*/[\w.@+-]+|\b[\w-]+\.[A-Za-z]{1,6}\b|[A-Za-z]:\\|\\\\")
ACTIVE_RUN = re.compile(r'"next_action"')
RUN_ID = re.compile(r'"run_id"\s*:\s*"[0-9a-f-]{36}"')
HAYDN_HOOK = re.compile(r"haydn[\"']?\s+hook\b")
NOTHING = {"", "{}", '{"continue":true}'}
SUBAGENT_TOOLS = {"Agent", "Task"}
HAYDN_HOOK_SOURCE = re.compile(r"/haydn/[^/]+/hooks/hooks\.json$")
ASSIGNMENT = re.compile(r"([a-zA-Z_][a-zA-Z_0-9]*)=(.*)")
VARIABLE = re.compile(r"\$(?:\{([a-zA-Z_][a-zA-Z_0-9]*)\}|([a-zA-Z_][a-zA-Z_0-9]*))")
NO_RUNNER = re.compile(r"\bno[_ ]runner\b")
PLUGIN_ROOT = re.compile(r"\$\{?CLAUDE_PLUGIN_ROOT\b")


def runs_haydn(command):
    """Recognize direct CLI calls and quoted, assigned wrapper paths."""
    if isinstance(command, list) and command:
        shell = str(command[0]).rsplit("/", 1)[-1]
        if shell in {"bash", "zsh", "sh"} and len(command) >= 3 and re.fullmatch(r"-[a-z]*c", command[-2]):
            command = command[-1]
        else:
            return shell == "haydn"
    if not isinstance(command, str):
        return False
    lexer = shlex.shlex(command, posix=True, punctuation_chars=";&|\n")
    lexer.whitespace = " \t\r"
    lexer.whitespace_split = True
    assigned = {}
    command_position = True
    try:
        for token in lexer:
            if token and all(character in ";&|\n" for character in token):
                command_position = True
            elif command_position:
                if assignment := ASSIGNMENT.fullmatch(token):
                    assigned[assignment[1]] = assignment[2]
                    continue
                if token in {"env", "command"}:
                    continue
                if variable := VARIABLE.fullmatch(token):
                    token = assigned.get(variable[1] or variable[2], "")
                if token.rsplit("/", 1)[-1] == "haydn":
                    return True
                command_position = False
    except ValueError:
        return False
    return False


class Record:
    """One thing a transcript line holds."""

    def __init__(self, line, kind, text, event=None, haydn=False, blocking=False):
        self.line = line
        self.kind = kind  # hook | tool | call | call_failed | assistant
        self.text = text
        self.event = event
        self.haydn = haydn
        self.blocking = blocking


def strings(value):
    """Every string inside a JSON value, joined, in order."""
    out = []

    def walk(item):
        if isinstance(item, str):
            out.append(item)
        elif isinstance(item, list):
            for entry in item:
                walk(entry)
        elif isinstance(item, dict):
            for key, entry in item.items():
                if key not in ("signature", "thinking"):
                    walk(entry)

    walk(value)
    return "\n".join(out)


def claude(path):
    """Records of a Claude Code transcript."""
    tools = {}
    calls = {}
    for number, raw in enumerate(path.open(errors="replace"), 1):
        try:
            entry = json.loads(raw)
        except ValueError:
            continue
        if not isinstance(entry, dict):
            continue
        kind = entry.get("type")
        if kind == "attachment" and isinstance(entry.get("attachment"), dict):
            attachment = entry["attachment"]
            if not str(attachment.get("type", "")).startswith("hook_"):
                continue
            blocking = attachment.get("type") == "hook_blocking_error"
            if blocking:
                text = strings(attachment.get("blockingError"))
            else:
                text = "\n".join(strings(attachment.get(key)) for key in ("stdout", "stderr", "content"))
            command = str(attachment.get("command") or "")
            yield Record(
                number, "hook", text, event=attachment.get("hookEvent"),
                haydn=bool(HAYDN_HOOK.search(command)) or (blocking and "aydn" in text),
                blocking=blocking,
            )
        elif kind == "assistant" and isinstance(entry.get("message"), dict):
            for block in entry["message"].get("content") or []:
                if not isinstance(block, dict):
                    continue
                if block.get("type") == "text":
                    yield Record(number, "assistant", strings(block.get("text")))
                elif block.get("type") == "tool_use":
                    tools[block.get("id")] = block.get("name")
                    calls[block.get("id")] = strings(block.get("input"))
                    yield Record(number, "call", calls[block.get("id")])
        elif kind == "user" and isinstance(entry.get("message"), dict):
            if entry.get("isMeta"):
                continue
            content = entry["message"].get("content")
            if not isinstance(content, list):
                continue
            for block in content:
                if isinstance(block, dict) and block.get("type") == "tool_result":
                    if tools.get(block.get("tool_use_id")) in SUBAGENT_TOOLS:
                        continue
                    text = strings(block.get("content"))
                    # Only a haydn command's output is Haydn's word; what another command
                    # prints, such as a transcript or a file, may quote anything.
                    if runs_haydn(calls.get(block.get("tool_use_id"), "")):
                        yield Record(number, "tool", text)
                    # A command that went through the host's variable and failed.
                    if (block.get("is_error") or text.startswith("Exit code")) and PLUGIN_ROOT.search(
                            calls.get(block.get("tool_use_id"), "")):
                        yield Record(number, "call_failed", text)


def codex(path):
    """Records of a Codex rollout."""
    for number, raw in enumerate(path.open(errors="replace"), 1):
        try:
            entry = json.loads(raw)
        except ValueError:
            continue
        payload = entry.get("payload") if isinstance(entry, dict) else None
        item = payload.get("item") if isinstance(payload, dict) else None
        if entry.get("type") != "event_msg" or not isinstance(item, dict):
            continue
        what = item.get("type")
        if what == "CommandExecution":
            command = item.get("command")
            yield Record(number, "call", strings(command))
            if runs_haydn(command):
                yield Record(number, "tool", strings(item.get("aggregated_output")))
        elif what == "HookPrompt":
            for fragment in item.get("fragments") or []:
                if not isinstance(fragment, dict):
                    continue
                event, _, source = str(fragment.get("hookRunId") or "").partition(":")
                if HAYDN_HOOK_SOURCE.search(source):
                    stop = {"stop": "Stop", "subagent_stop": "SubagentStop"}.get(event)
                    yield Record(number, "hook", strings(fragment.get("text")),
                                 event=stop or event, haydn=True, blocking=bool(stop))
        elif what == "AgentMessage":
            yield Record(number, "assistant", strings(item.get("content")))


def host(path):
    """Which reader a transcript needs, from its first line."""
    with path.open(errors="replace") as handle:
        first = handle.readline()
    try:
        entry = json.loads(first)
    except ValueError:
        return None
    if isinstance(entry, dict) and entry.get("type") in ("session_meta", "event_msg", "response_item"):
        return codex
    return claude


def outputs(records):
    """What the world told the agent: hook text and tool results."""
    return [record for record in records if record.kind in ("hook", "tool")]


def sentence(text, match):
    """The message `match` ends: back to the last quote or line break, on to the next."""
    start = max(text.rfind(mark, 0, match.start()) for mark in ('"', "\n")) + 1
    ends = [at for at in (text.find(mark, match.end()) for mark in ('"', "\n")) if at >= 0]
    return text[start: min(ends) if ends else len(text)]


def scan(records):
    """The signatures in one session: name -> sorted line numbers."""
    found = collections.defaultdict(list)
    seen = outputs(records)

    # The same Stop block, ids aside, again and again.
    blocks = collections.defaultdict(list)
    for record in seen:
        if record.kind == "hook" and record.blocking and record.event in ("Stop", "SubagentStop"):
            blocks[ID.sub("<id>", record.text.strip())].append(record.line)
    for lines in blocks.values():
        if len(lines) >= 2:
            found["stop_block_repeated"] += lines

    never = [record.line for record in seen if record.kind == "hook" and "never loaded" in record.text]
    if len(never) >= 2:
        found["never_loaded_repeated"] += never

    for record in records:
        if record.kind == "assistant":
            spans = CODE.findall(record.text)
            mentions = re.search(r"haydn", record.text, re.I)
            asks = ASK.search(record.text) and any(HAYDN_COMMAND.search(span) for span in spans)
            if mentions and (asks or any(OPERATOR.search(span) for span in spans)
                             or TERMINAL.search(record.text)):
                found["asks_user_to_run_haydn"].append(record.line)
        elif record.kind == "call_failed":
            found["plugin_root_in_command"].append(record.line)

    for record in seen:
        text = record.text
        if "too large to scan" in text:
            found["too_large_to_scan"].append(record.line)
        if "newer than this release supports" in text:
            found["store_newer_than_release"].append(record.line)
        if NO_RUNNER.search(text) and "approve_automatically" in text:
            found["no_runner_with_approve_automatically"].append(record.line)
        for match in OS_ERROR.finditer(text):
            if not PATH.search(sentence(text, match)):
                found["os_error_without_path"].append(record.line)
                break
        if re.search(r'"ready"\s*:\s*false', text):
            found["doctor_unready"].append(record.line)
        if "unrecognized subcommand" in text and "haydn" in text:
            found["unknown_subcommand"].append(record.line)
        if "a description goes with a kind" in text:
            found["start_description_without_kind"].append(record.line)

    active = [record.line for record in seen if record.kind == "tool"
              and ACTIVE_RUN.search(record.text) and RUN_ID.search(record.text)]
    spoke = [record for record in seen if record.kind == "hook" and record.haydn
             and record.text.strip().replace(" ", "") not in NOTHING]
    if active and not spoke:
        found["run_without_hook_output"].append(active[0])

    return {name: sorted(set(lines)) for name, lines in found.items()}


def transcripts(arguments):
    roots = [Path(argument).expanduser() for argument in arguments]
    if not roots:
        roots = [Path("~/.claude/projects").expanduser(), Path("~/.codex/sessions").expanduser()]
    for root in roots:
        if root.is_file():
            yield root
        elif root.is_dir():
            yield from sorted(root.rglob("*.jsonl"))


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("paths", nargs="*", help="transcripts or directories; default: both hosts' own")
    parser.add_argument("--json", action="store_true", help="print one JSON document")
    parser.add_argument("--strict", action="store_true", help="exit 1 when any signature is found")
    parser.add_argument("--show-clean", action="store_true", help="list sessions with no signature")
    options = parser.parse_args(argv)

    sessions = []
    for path in transcripts(options.paths):
        reader = host(path)
        if reader is None:
            continue
        sessions.append({"path": str(path), "signatures": scan(list(reader(path)))})
    flagged = [session for session in sessions if session["signatures"]]
    shown = sessions if options.show_clean else flagged

    if options.json:
        json.dump({"scanned": len(sessions), "flagged": len(flagged), "sessions": shown}, sys.stdout, indent=1)
        print()
    else:
        for session in shown:
            print(session["path"])
            for name in SIGNATURES:
                lines = session["signatures"].get(name)
                if lines:
                    shown_lines = " ".join(f"L{line}" for line in lines[:12])
                    more = f" … +{len(lines) - 12}" if len(lines) > 12 else ""
                    print(f"  {name:<38} {len(lines):>3}  {shown_lines}{more}")
        print(f"{len(flagged)} of {len(sessions)} sessions show a signature")
    return 1 if options.strict and flagged else 0


if __name__ == "__main__":
    sys.exit(main())
