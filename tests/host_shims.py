"""The omp and opencode hook shims, driven by fake hosts and a stub `haydn`.

The stub logs every `haydn hook` it is asked and prints a canned reply, so
each test reads how many hook processes a host event cost and what the host
was told. tests/hooks.py pins what the real `haydn hook` answers.
"""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest

HOSTS = Path(__file__).resolve().parent.parent / "plugin" / "hosts"
DRIVER = Path(__file__).resolve().parent / "fixtures" / "host_shims.mjs"
STORE = "/store/runs.sqlite3"
# `haydn hook EVENT [--store S]`, the reply picked by the event.
STUB = """#!/bin/sh
input=$(cat)
printf '%s\\t%s\\n' "$*" "$input" >> "$STUB_LOG"
case "$2" in
  stop) printf '%s' "$STUB_REPLY_STOP" ;;
  pre-tool-use) printf '%s' "$STUB_REPLY_PRE_TOOL_USE" ;;
  post-tool-use) printf '%s' "$STUB_REPLY_POST_TOOL_USE" ;;
  session-start) printf '%s' "$STUB_REPLY_SESSION_START" ;;
  user-prompt-submit) printf '%s' "$STUB_REPLY_USER_PROMPT_SUBMIT" ;;
esac
"""
DENY = "outside the scope"
HOLD = "verification test is missing"
ADVICE = "Hand the run off now."
NOTES = "Notes about src/a.rs: retries double."
DETECT = "Open a run."


def strips_types():
    node = shutil.which("node")
    if not node:
        return False
    version = subprocess.run([node, "--version"], capture_output=True, text=True).stdout
    return int(re.match(r"v(\d+)", version).group(1)) >= 24


def drive(host, shim, target):
    with tempfile.TemporaryDirectory() as folder:
        package = Path(folder) / host
        (package / "skills/haydn/scripts").mkdir(parents=True)
        stub = package / "skills/haydn/scripts/haydn"
        stub.write_text(STUB, encoding="utf-8")
        stub.chmod(0o755)
        (package / target).parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(HOSTS / shim, package / target)
        log = Path(folder) / "calls.log"
        log.write_text("")
        env = {**os.environ, "STUB_LOG": str(log), "HAYDN_RUN_STORE": STORE}
        result = subprocess.run(["node", str(DRIVER), str(package), host], env=env,
                                capture_output=True, text=True, timeout=60)
        if result.returncode:
            raise AssertionError(result.stderr)
        return json.loads(result.stdout)


def events(calls):
    return [call["argv"].split()[1] for call in calls]


def payloads(calls):
    return [call["payload"] for call in calls]


@unittest.skipUnless(strips_types(), "needs node 24 or later to run the TypeScript shims")
class OmpShimTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.seen = drive("omp", "omp/index.ts", "index.ts")

    def test_a_tool_call_runs_one_hook_even_when_the_extension_loads_twice(self):
        seen = self.seen["tool call denied"]
        self.assertEqual(seen["results"], [{"block": True, "reason": DENY}] * 2)
        [call] = seen["calls"]
        self.assertEqual(call["argv"], f"hook pre-tool-use --store {STORE}")
        self.assertEqual(call["payload"], {
            "cwd": "/work", "hook_event_name": "PreToolUse", "session_id": "s1",
            "tool_name": "Bash", "tool_input": {"command": "git push"}})

    def test_edits_and_writes_pass_their_path_and_other_tools_are_not_asked(self):
        seen = self.seen["tool inputs"]
        self.assertEqual([(p["tool_name"], p["tool_input"]["file_path"]) for p in payloads(seen["calls"])],
                         [("Edit", "src/a.rs"), ("Write", "src/b.rs")])
        self.assertEqual(seen["results"], [None] * 6)

    def test_the_notes_about_a_file_about_to_be_edited_ride_the_next_turn_once(self):
        seen = self.seen["edit notes"]
        self.assertEqual(seen["results"], [None, None])
        self.assertEqual(events(seen["calls"]), ["pre-tool-use"])
        self.assertEqual(seen["sent"], [{
            "message": {"customType": "haydn-detect", "content": NOTES, "display": True},
            "options": {"deliverAs": "nextTurn"}}])

    def test_a_subagent_tool_call_is_guarded(self):
        self.assertEqual(events(self.seen["subagent tool call"]["calls"]), ["pre-tool-use"])
        self.assertEqual(self.seen["subagent tool call"]["results"][0], {"block": True, "reason": DENY})

    def test_a_main_agent_stop_runs_one_hook_and_a_hold_blocks_it(self):
        seen = self.seen["stop held"]
        for key in ("first", "again", "active"):
            self.assertEqual(seen[key], [{"decision": "block", "reason": HOLD}] * 2)
        self.assertEqual([p["stop_hook_active"] for p in payloads(seen["calls"])], [False, False, True])
        self.assertEqual(events(seen["calls"]), ["stop"] * 3)

    def test_an_allowed_stop_returns_nothing(self):
        seen = self.seen["stop allowed"]
        self.assertEqual(seen["results"], [None, None])
        self.assertEqual(events(seen["calls"]), ["stop"])

    def test_a_subagent_stop_runs_no_hook(self):
        self.assertEqual(self.seen["subagent stop"], {"results": [None, None], "calls": []})

    def test_a_session_start_runs_one_hook_and_the_advice_rides_the_next_turn(self):
        seen = self.seen["session start advises"]
        [call] = seen["first"]["calls"]
        self.assertEqual(call["payload"], {"cwd": "/work", "hook_event_name": "SessionStart",
                                            "session_id": "s4", "source": "startup"})
        self.assertEqual(seen["first"]["sent"], [{
            "message": {"customType": "haydn-handoff", "content": ADVICE, "display": True},
            "options": {"deliverAs": "nextTurn"}}])
        self.assertEqual(seen["repeat"], {"calls": [], "sent": []})
        self.assertEqual(len(seen["later"]["calls"]), 1)
        self.assertEqual(len(seen["later"]["sent"]), 1)

    def test_a_subagent_start_runs_no_hook(self):
        self.assertEqual(self.seen["subagent session start"], {"calls": [], "sent": []})

    def test_a_compaction_runs_one_hook_per_compaction_entry(self):
        seen = self.seen["compaction"]
        self.assertEqual([p["source"] for p in payloads(seen["first"])], ["compact"])
        self.assertEqual(seen["repeat"], [])
        self.assertEqual([p["source"] for p in payloads(seen["second"])], ["compact"])
        self.assertEqual(seen["subagent"], [])

    def test_a_hook_that_fails_or_prints_nothing_lets_the_host_continue(self):
        seen = self.seen["failures allow"]
        self.assertEqual((seen["garbled"], seen["silent"]), ([None, None], [None, None]))
        self.assertEqual(events(seen["calls"]), ["pre-tool-use", "stop"])

    def test_a_finished_edit_or_skill_read_is_recorded_and_the_reply_rides_back(self):
        seen = self.seen["finished edits and skill reads"]
        self.assertEqual(events(seen["calls"]), ["post-tool-use"] * 2)
        edit, skill = payloads(seen["calls"])
        self.assertEqual((edit["tool_name"], edit["tool_use_id"], edit["tool_input"]), ("Edit", "r1", {"file_path": "src/a.rs"}))
        self.assertEqual((skill["tool_name"], skill["tool_input"]), ("Skill", {"skill": "haydn-build"}))
        # Both copies of the extension see each result, and only the first asks haydn.
        self.assertEqual(seen["results"][:4], [{"additionalContext": DETECT}] * 4)
        self.assertEqual(seen["results"][4:], [None] * 4)

    def test_a_delegation_is_recorded_and_what_is_said_rides_the_next_turn(self):
        seen = self.seen["a delegation"]
        [call] = seen["calls"]
        self.assertEqual(call["argv"], f"hook pre-tool-use --store {STORE}")
        self.assertEqual(call["payload"]["tool_name"], "Agent")
        self.assertEqual(call["payload"]["tool_input"]["subagent_type"], "task")
        self.assertEqual(call["payload"]["tool_input"]["description"], "Review it")
        # The task's text is the subagent prompt: the packet hash and the model reach haydn (ADR 0098).
        self.assertEqual(call["payload"]["tool_input"]["prompt"], "Review the packet. haydn-packet sha256:" + "a" * 64)
        self.assertEqual(call["payload"]["tool_input"]["model"], "opus")
        self.assertEqual(seen["results"], [None, None])
        self.assertEqual(seen["sent"], [{
            "message": {"customType": "haydn-detect", "content": "Open a run.", "display": True},
            "options": {"deliverAs": "nextTurn"}}])

    def test_every_interactive_prompt_of_the_main_agent_reaches_the_hook(self):
        seen = self.seen["the user types"]
        self.assertEqual([call["argv"] for call in seen["calls"]],
                         [f"hook user-prompt-submit --store {STORE}"] * 3)
        first, second, third = payloads(seen["calls"])
        self.assertEqual(first, {"cwd": "/work", "hook_event_name": "UserPromptSubmit",
                                 "session_id": "s11", "prompt": "approve ap-1a2b3c4d"})
        # Not the rpc input or the subagent's: only the user's own turns.
        self.assertEqual([second["prompt"], third["prompt"]], ["please continue", "x" * 300 + " ap-1a2b3c4d"])
        self.assertEqual(len(seen["sent"]), 3)

    def test_a_session_start_says_the_host_reports_answers(self):
        [call] = self.seen["session start advises"]["first"]["calls"]
        self.assertEqual(call["argv"], f"hook session-start --store {STORE} --answers")

    def test_a_stop_says_it_reports_skill_loads_and_passes_the_last_reply(self):
        [call] = self.seen["a stop carries the reply"]["calls"]
        self.assertEqual(call["argv"], f"hook stop --store {STORE} --skills")
        self.assertEqual(call["payload"]["last_assistant_message"], "I used haydn:build.")


@unittest.skipUnless(strips_types(), "needs node 24 or later to run the TypeScript shims")
class OpencodeShimTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.seen = drive("opencode", "opencode/haydn.ts", "plugins/haydn.ts")

    def test_one_default_export_serves_both_plugin_generations(self):
        self.assertEqual(self.seen["exports"], {"id": "haydn", "generations": ["function", "function"]})

    def test_a_denied_tool_call_throws_and_runs_one_hook_per_call(self):
        seen = self.seen["tool call denied"]
        self.assertEqual(seen["results"], [DENY, DENY])
        [call] = seen["calls"]
        self.assertEqual(call["argv"], f"hook pre-tool-use --store {STORE}")
        self.assertEqual(call["payload"], {
            "cwd": "/work", "hook_event_name": "PreToolUse", "session_id": "ses_t1",
            "tool_name": "Bash", "tool_input": {"command": "git push"}})

    def test_edits_and_writes_pass_their_path_and_other_tools_are_not_asked(self):
        seen = self.seen["tool inputs"]
        self.assertEqual([(p["tool_name"], p["tool_input"]["file_path"]) for p in payloads(seen["calls"])],
                         [("Edit", "src/a.rs"), ("Write", "src/b.rs")])
        self.assertEqual(seen["results"], ["allowed"] * 3)

    def test_the_notes_about_a_file_about_to_be_edited_are_said_once_and_the_edit_goes_on(self):
        seen = self.seen["edit notes"]
        self.assertEqual(seen["results"], ["allowed", "allowed"])
        self.assertEqual(events(seen["calls"]), ["pre-tool-use"])
        self.assertEqual(seen["said"], [{"sessionID": "ses_t1", "text": NOTES, "metadata": {"source": "haydn"}}])

    def test_the_first_generation_says_the_notes_about_a_file_before_its_edit(self):
        seen = self.seen["v1 edit notes"]
        self.assertEqual(seen["results"], ["allowed", "allowed"])
        self.assertEqual(seen["said"], [{"id": "ses_v7", "noReply": True, "text": NOTES}])

    def test_finished_edits_and_skill_loads_are_recorded_and_a_delegation_is_judged(self):
        seen = self.seen["finished edits, skills and delegations"]
        self.assertEqual(events(seen["recorded"]["calls"]), ["post-tool-use"] * 2)
        edit, skill = payloads(seen["recorded"]["calls"])
        self.assertEqual((edit["tool_name"], edit["tool_use_id"], edit["tool_input"]["file_path"]), ("Edit", "f1", "src/a.rs"))
        self.assertEqual((skill["tool_name"], skill["tool_input"]), ("Skill", {"skill": "haydn-build"}))
        self.assertEqual([item["text"] for item in seen["recorded"]["said"]], [DETECT] * 2)
        [call] = seen["delegated"]["calls"]
        self.assertEqual((call["payload"]["tool_name"], call["payload"]["tool_input"]),
                         ("Agent", {"subagent_type": "general", "description": "Review it", "model": "opus",
                          "prompt": "haydn-packet sha256:" + "b" * 64}))
        self.assertEqual([item["text"] for item in seen["delegated"]["said"]], [DETECT])

    def test_the_first_generation_records_finished_edits_and_skill_loads(self):
        seen = self.seen["v1 finished edits and skills"]
        self.assertEqual(events(seen["calls"]), ["post-tool-use"] * 2)
        patch, skill = payloads(seen["calls"])
        self.assertEqual((patch["tool_name"], patch["tool_use_id"]), ("apply_patch", "v5"))
        self.assertEqual(skill["tool_input"], {"skill": "haydn-review"})
        self.assertEqual(len(seen["said"]), 2)

    def test_a_child_session_is_guarded_and_an_unknown_one_uses_the_plugin_directory(self):
        self.assertEqual(self.seen["child tool call"]["results"], [DENY])
        self.assertEqual(payloads(self.seen["unknown session"]["calls"])[0]["cwd"], "/fallback")

    def test_the_first_prompt_of_a_main_session_starts_it_once(self):
        seen = self.seen["first prompt starts a session"]
        [call] = seen["first"]["calls"]
        self.assertEqual(call["payload"]["source"], "startup")
        self.assertEqual(seen["first"]["said"], [
            {"sessionID": "ses_p1", "text": ADVICE, "metadata": {"source": "haydn"}}])
        self.assertEqual(seen["second"], {"calls": [], "said": []})
        self.assertEqual(seen["child"], {"calls": [], "said": []})

    def test_idle_holds_once_per_event_and_the_second_stop_is_marked_active(self):
        steps = [(s["label"], s["calls"], s["said"]) for s in self.seen["idle holds and releases"]["held"]]
        self.assertEqual(steps, [
            ("first idle holds", [False], [HOLD]),
            ("repeat inside the window", [], []),
            ("held again, now active", [True], [HOLD]),
            ("released", [True], []),
            ("fresh after release", [False], []),
        ])

    def test_a_new_prompt_clears_the_hold(self):
        self.assertEqual(self.seen["prompt clears the hold"]["calls"], [False])

    def test_a_child_session_going_idle_runs_no_hook(self):
        self.assertEqual(self.seen["child idle"], {"calls": [], "said": []})

    def test_a_compaction_runs_one_hook_per_window_and_only_for_main_sessions(self):
        seen = self.seen["compaction"]
        self.assertEqual(seen["started"], [])
        self.assertEqual([p["source"] for p in payloads(seen["first"])], ["compact"])
        self.assertEqual(seen["repeat"], [])
        self.assertEqual([p["source"] for p in payloads(seen["later"])], ["compact"])
        self.assertEqual(seen["child"], [])
        self.assertEqual(self.seen["disposed"]["calls"], [])

    def test_the_1x_generation_reports_every_text_the_user_typed_and_says_it_reports_answers(self):
        seen = self.seen["v1 the user types"]
        # Not the synthetic text or the blank one; every other text, long or not.
        self.assertEqual([call["argv"] for call in seen["calls"]], [f"hook user-prompt-submit --store {STORE}"] * 4)
        self.assertEqual([call["payload"]["prompt"] for call in seen["calls"]],
                         ["approve ap-1a2b3c4d", "please continue", "x" * 300 + " ap-1a2b3c4d", "deny ap-1a2b3c4d"])
        self.assertEqual(len(seen["said"]), 4)
        [start] = self.seen["v1 session created"]["first"]["calls"]
        self.assertEqual(start["argv"], f"hook session-start --store {STORE} --answers")
        # The second generation has no such hook yet, so it never says it does.
        [second] = self.seen["first prompt starts a session"]["first"]["calls"]
        self.assertEqual(second["argv"], f"hook session-start --store {STORE}")

    def test_an_answered_question_is_recorded_as_an_ask_user_question_answer(self):
        seen = self.seen["v1 questions answered"]
        # Once per request; never an unknown request or a child session's.
        [call] = seen["calls"]
        self.assertEqual(call["argv"], f"hook post-tool-use --store {STORE}")
        self.assertEqual(call["payload"], {
            "cwd": "/work", "hook_event_name": "PostToolUse", "session_id": "ses_v8",
            "tool_name": "AskUserQuestion", "tool_use_id": "q1",
            "tool_input": {"questions": [{"question": "Which color?"}, {"question": "Which size?"}]},
            "tool_response": {"answers": {"Which color?": ["Blue"], "Which size?": ["S", "M"]}}})
        self.assertEqual(len(seen["said"]), 1)

    def test_the_1x_generation_runs_the_same_hooks(self):
        seen = self.seen["v1 tool call denied"]
        self.assertEqual((seen["results"], len(seen["calls"])), ([DENY, DENY], 1))
        created = self.seen["v1 session created"]
        self.assertEqual(events(created["first"]["calls"]), ["session-start"])
        self.assertEqual(created["first"]["said"], [{"id": "ses_v2", "noReply": True, "text": ADVICE}])
        self.assertEqual(created["child"], {"calls": [], "said": []})
        idle = self.seen["v1 idle and compaction"]
        self.assertEqual(idle["held"], {"calls": [False], "said": [
            {"id": "ses_v4", "noReply": False, "text": HOLD}]})
        self.assertEqual([p["source"] for p in payloads(idle["compaction"])], ["compact"])


if __name__ == "__main__":
    unittest.main()
