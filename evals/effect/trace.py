"""Read a `claude -p --output-format stream-json` trace.

A run is scored only when its trace is complete: a successful terminal result,
no permission denials, and a result for every tool call. This is the rule of
addyosmani/agent-skills' execution-status.js, which treats a zero exit status
as insufficient. A run stopped by its budget cap is incomplete with
`capped=True`; it is recorded, never scored.
"""
import json
from dataclasses import dataclass

PLUGIN = "haydn"


@dataclass(frozen=True)
class Completeness:
    complete: bool
    reason: str = ""
    capped: bool = False


def events(lines):
    parsed = []
    for line in lines:
        if not line.strip():
            continue
        try:
            parsed.append(json.loads(line))
        except ValueError:
            return None
    return parsed


def completeness(lines):
    parsed = events(lines)
    if parsed is None:
        return Completeness(False, "invalid execution JSON")
    if any(not isinstance(event, dict) for event in parsed):
        return Completeness(False, "invalid execution event")
    turns = [event for event in parsed if event.get("type") in ("assistant", "user", "result")]
    final = turns[-1] if turns else None
    if final is None or final.get("type") != "result":
        return Completeness(False, "missing successful terminal result")
    if final.get("subtype") == "error_max_budget_usd":
        return Completeness(False, "budget cap reached", capped=True)
    if final.get("subtype") != "success" or final.get("is_error") is not False:
        return Completeness(False, "missing successful terminal result")
    denials = final.get("permission_denials")
    if denials is not None and not isinstance(denials, list):
        return Completeness(False, "invalid permission denials")
    if denials:
        return Completeness(False, "permission denied")
    pending, seen = set(), set()
    for event in turns:
        if event["type"] == "result":
            continue
        message = event.get("message")
        if not isinstance(message, dict):
            return Completeness(False, "invalid message")
        content = message.get("content")
        if event["type"] == "user" and isinstance(content, str):
            continue
        if not isinstance(content, list):
            return Completeness(False, "invalid message content")
        for block in content:
            if not isinstance(block, dict):
                return Completeness(False, "invalid message content")
            if event["type"] == "assistant" and block.get("type") == "tool_use":
                identifier = block.get("id")
                if not isinstance(identifier, str) or not identifier or identifier in seen:
                    return Completeness(False, "invalid tool call id")
                seen.add(identifier)
                pending.add(identifier)
            if event["type"] == "user" and block.get("type") == "tool_result":
                if block.get("tool_use_id") not in pending:
                    return Completeness(False, "unmatched tool result")
                pending.discard(block["tool_use_id"])
    return Completeness(False, "missing tool result") if pending else Completeness(True)


def cost(lines):
    """`total_cost_usd` of the terminal result, or None when the runner reports none."""
    parsed = events(lines) or []
    for event in reversed(parsed):
        if isinstance(event, dict) and event.get("type") == "result":
            value = event.get("total_cost_usd")
            return float(value) if isinstance(value, (int, float)) and not isinstance(value, bool) else None
    return None


def skills(lines):
    """Haydn skills the session loaded with the Skill tool, in order."""
    loaded = []
    for event in events(lines) or []:
        if not isinstance(event, dict) or event.get("type") != "assistant":
            continue
        content = (event.get("message") or {}).get("content")
        for block in content if isinstance(content, list) else []:
            if isinstance(block, dict) and block.get("type") == "tool_use" and block.get("name") == "Skill":
                name = (block.get("input") or {}).get("skill")
                if isinstance(name, str) and name.startswith(PLUGIN + ":"):
                    loaded.append(name.split(":", 1)[1])
    return loaded


def stream(*, tools=1, result="success", denials=(), dangling=False, cost_usd=None, skill_names=()):
    """A synthetic stream-json session, for the fake runner and for tests."""
    lines = [json.dumps({"type": "system", "subtype": "init"})]
    for index in range(tools):
        identifier = f"tool-{index}"
        block = {"type": "tool_use", "id": identifier, "name": "Bash", "input": {"command": "true"}}
        if index < len(skill_names):
            block = {"type": "tool_use", "id": identifier, "name": "Skill", "input": {"skill": f"{PLUGIN}:{skill_names[index]}"}}
        lines.append(json.dumps({"type": "assistant", "message": {"content": [block]}}))
        if not (dangling and index == tools - 1):
            lines.append(json.dumps({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": identifier, "content": "ok"}]}}))
    if result is not None:
        final = {"type": "result", "subtype": result, "is_error": result != "success",
                 "permission_denials": list(denials)}
        if cost_usd is not None:
            final["total_cost_usd"] = cost_usd
        lines.append(json.dumps(final))
    return lines
