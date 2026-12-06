"""evals/trajectories.py finds the signatures of this round's defects, and only in real output.

Each case is a minimal transcript line in the shape the host writes; the real
transcripts the signatures came from are read-only evidence kept outside the
repository (see the script's docstring for the qualification run).
"""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "evals" / "trajectories.py"
RUN = '{"run_id":"5f07d2dc-c6b6-4088-b4c7-1c631da4a79c","next_action":{"action":"select_verifier"}}'


def hook(event, text, *, blocking=False, command='"${CLAUDE_PLUGIN_ROOT}/skills/haydn/scripts/haydn" hook stop'):
    if blocking:
        return {"type": "attachment", "attachment": {
            "type": "hook_blocking_error", "hookEvent": event, "blockingError": {"blockingError": text}}}
    return {"type": "attachment", "attachment": {
        "type": "hook_success", "hookEvent": event, "stdout": text, "stderr": "", "command": command}}


def said(text):
    return {"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}}


def call(call_id, name, **input):
    return {"type": "assistant", "message": {"role": "assistant", "content": [
        {"type": "tool_use", "id": call_id, "name": name, "input": input}]}}


def result(call_id, text):
    return {"type": "user", "message": {"role": "user", "content": [
        {"type": "tool_result", "tool_use_id": call_id, "content": text}]}}


def audit(*entries, host="claude"):
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder) / "session.jsonl"
        path.write_text("".join(json.dumps(entry) + "\n" for entry in entries))
        run = subprocess.run([sys.executable, "-I", SCRIPT, "--json", "--show-clean", path],
                             capture_output=True, text=True, check=True)
        [session] = json.loads(run.stdout)["sessions"]
        return session["signatures"]


def tool(text, call_id="t", command="haydn status"):
    return [call(call_id, "Bash", command=command), result(call_id, text)]


class SignatureTests(unittest.TestCase):
    def test_a_stop_block_repeated_ids_aside_is_one_signature_but_a_single_block_is_not(self):
        block = "haydn run 5f07d2dc-c6b6-4088-b4c7-1c631da4a79c has unmet delivery gates: verification unit (tree {})"
        self.assertEqual(audit(hook("Stop", block.format("a6ccdd1"), blocking=True)), {})
        self.assertEqual(
            audit(hook("Stop", block.format("a6ccdd1"), blocking=True), said("again"),
                  hook("Stop", block.format("8f92b42"), blocking=True))["stop_block_repeated"],
            [1, 3])

    def test_never_loaded_twice(self):
        text = "Your reply names `haydn:shape` but this session never loaded them."
        signatures = audit(hook("Stop", text, blocking=True), hook("Stop", text + "!", blocking=True))
        self.assertEqual(signatures["never_loaded_repeated"], [1, 2])

    def test_an_os_error_names_a_path_or_it_is_a_signature(self):
        self.assertEqual(audit(*tool('"detail": "File exists (os error 17)"}, "argv": ["sh", ".haydn/a.sh"]'))
                         ["os_error_without_path"], [2])
        self.assertEqual(audit(*tool("rg: src/tools/rustc.rs: No such file or directory (os error 2)")), {})
        self.assertEqual(audit(*tool("could not write /tmp/x/ETH Zurich.svg: File exists (os error 17)")), {})

    def test_an_assistant_message_that_shows_the_user_an_operator_command(self):
        asking = audit(said("Run this: `haydn revise-policy --run R --revision 57`"))
        self.assertEqual(asking["asks_user_to_run_haydn"], [1])
        terminal = audit(said("Abre una terminal y ejecuta haydn."))
        self.assertEqual(terminal["asks_user_to_run_haydn"], [1])
        ran = audit(said("Please run `haydn status --run R` and paste what it prints."))
        self.assertEqual(ran["asks_user_to_run_haydn"], [1])
        self.assertEqual(audit(said("I ran `haydn status --run R`; the run is clean.")), {})
        # A command the agent runs itself, and a mention without a command, are not asks.
        self.assertEqual(audit(call("c", "Bash", command="haydn approve --run R")), {})
        self.assertEqual(audit(said("Haydn has a checkpoint command; I used `haydn check unit`.")), {})

    def test_only_real_output_counts_not_a_subagents_report(self):
        text = "haydn egress: the push is too large to scan; split it"
        self.assertEqual(audit(*tool(text))["too_large_to_scan"], [2])
        report = [call("a", "Agent", prompt="x"), result("a", f"It said: {text}")]
        self.assertEqual(audit(*report), {})
        self.assertEqual(audit(said(text)), {})

    def test_text_quoted_inside_another_commands_output_is_not_counted(self):
        # PROD L2603: a script that read a transcript printed what it quoted.
        quoted = "File exists (os error 17); the push is too large to scan; ready: false"
        printing = f'{{"ready": false}} {quoted} newer than this release supports'
        self.assertEqual(audit(*tool(printing, command="python3 - transcript.jsonl")), {})
        self.assertEqual(audit(*tool(printing, command="cat notes.md")), {})
        counted = audit(*tool(printing, command='H="x/scripts/haydn"; "$H" status'))
        self.assertEqual(sorted(counted), ["doctor_unready", "os_error_without_path",
                                           "store_newer_than_release", "too_large_to_scan"])

    def test_no_runner_beside_approve_automatically(self):
        both = '{"reason":"no_runner","next_action":{"action":"approve_automatically"}}'
        self.assertEqual(audit(*tool(both))["no_runner_with_approve_automatically"], [2])
        self.assertEqual(audit(*tool('{"reason":"no_runner"}')), {})
        text = 'haydn: no runner for this attempt: candidate defines no environment\n' + both.replace('"reason":"no_runner",', '')
        self.assertEqual(audit(*tool(text))["no_runner_with_approve_automatically"], [2])
        quoted = audit(*tool(text, command="git show HEAD:notes.md | rg 'haydn continue'"))
        self.assertEqual(quoted, {})

    def test_an_active_run_whose_hooks_never_said_anything(self):
        self.assertEqual(audit(*tool(RUN))["run_without_hook_output"], [2])
        silent = hook("Stop", '{"continue":true}')
        self.assertEqual(audit(silent, *tool(RUN))["run_without_hook_output"], [3])
        heard = hook("Stop", "haydn run R has unmet delivery gates", blocking=True)
        self.assertEqual(audit(heard, *tool(RUN)).get("run_without_hook_output"), None)

    def test_a_store_newer_than_the_release(self):
        text = "haydn hook: run store format 20 is newer than this release supports (12); allowing"
        signatures = audit({"type": "attachment", "attachment": {
            "type": "hook_success", "hookEvent": "PreToolUse", "stdout": "", "stderr": text,
            "command": '"x/haydn" hook pre-tool-use'}})
        self.assertEqual(signatures["store_newer_than_release"], [1])

    def test_the_cli_papercuts_and_an_unready_doctor(self):
        self.assertEqual(audit(*tool("error: unrecognized subcommand 'verifier'\n\nUsage: haydn"))
                         ["unknown_subcommand"], [2])
        self.assertEqual(audit(*tool('{"reason":"a description goes with a kind; run `haydn start`"}'))
                         ["start_description_without_kind"], [2])
        self.assertEqual(audit(*tool('{"command":"doctor","ready":false,"schema_version":1}'))
                         ["doctor_unready"], [2])
        self.assertEqual(audit(*tool('{"command":"doctor","ready":true}')), {})

    def test_a_command_through_the_hosts_variable_that_failed(self):
        command = '"${CLAUDE_PLUGIN_ROOT}/skills/haydn/scripts/haydn" status'
        failed = [call("p", "Bash", command=command), result("p", "Exit code 1")]
        self.assertEqual(audit(*failed)["plugin_root_in_command"], [2])
        worked = [call("p", "Bash", command=command), result("p", '{"status":"ok"}')]
        self.assertEqual(audit(*worked), {})

    def test_a_codex_rollout_is_read_from_its_command_executions(self):
        def execution(output, command=("zsh", "-lc", "haydn doctor")):
            return {"type": "event_msg", "payload": {"type": "item_completed", "item": {
                "type": "CommandExecution", "command": list(command), "aggregated_output": output}}}

        meta = {"type": "session_meta", "payload": {"id": "s"}}
        signatures = audit(meta, execution('{"ready":false}'), execution(RUN))
        self.assertEqual(signatures["doctor_unready"], [2])
        self.assertEqual(signatures["run_without_hook_output"], [3])
        stored_hook = {"type": "event_msg", "payload": {"type": "item_completed", "item": {
            "type": "HookPrompt", "fragments": [
                {"hookRunId": "stop:17:/cache/haydn-local/haydn/0.8.1/hooks/hooks.json",
                 "text": "Haydn run: no report was produced for the current tree."}]}}}
        self.assertNotIn("run_without_hook_output", audit(meta, execution(RUN), stored_hook))
        stored_hook["payload"]["item"]["fragments"][0]["hookRunId"] = "stop:17:/cache/other/hooks/hooks.json"
        self.assertIn("run_without_hook_output", audit(meta, execution(RUN), stored_hook))

    def test_the_command_lists_lines_and_strict_fails_on_a_signature(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "s.jsonl"
            path.write_text(json.dumps(call("t", "Bash", command="haydn doctor")) + "\n"
                            + json.dumps(result("t", '"ready": false')) + "\n"
                            + json.dumps(call("u", "Bash", command="haydn doctor")) + "\n"
                            + json.dumps(result("u", '{"ready":false}')) + "\n")
            plain = subprocess.run([sys.executable, "-I", SCRIPT, folder], capture_output=True, text=True)
            self.assertEqual(plain.returncode, 0)
            self.assertIn("doctor_unready", plain.stdout)
            self.assertIn("L2 L4", plain.stdout)
            self.assertIn("1 of 1 sessions show a signature", plain.stdout)
            strict = subprocess.run([sys.executable, "-I", SCRIPT, "--strict", folder], capture_output=True)
            self.assertEqual(strict.returncode, 1)


if __name__ == "__main__":
    unittest.main()
