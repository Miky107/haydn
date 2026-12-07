"""The usage report counts what agents did with Haydn in their own sessions,
from the transcripts each host keeps, and keeps Haydn's own evals apart.
"""

import importlib.util
import io
import json
import os
from contextlib import redirect_stdout
from pathlib import Path
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parent.parent
SPEC = importlib.util.spec_from_file_location("usage", ROOT / "evals/usage.py")
usage = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(usage)
RELEASE = importlib.util.spec_from_file_location("release_usage", ROOT / "scripts/release/usage.py")
release = importlib.util.module_from_spec(RELEASE)
RELEASE.loader.exec_module(release)


def claude_tool(name, **arguments):
    return {"type": "assistant", "message": {"role": "assistant", "content": [
        {"type": "tool_use", "id": "t", "name": name, "input": arguments}]}}


def claude_typed(command):
    return {"type": "user", "message": {"role": "user",
                                        "content": f"<command-name>{command}</command-name>\n<command-args>x</command-args>"}}


def omp_tool(name, **arguments):
    return {"type": "message", "message": {"role": "assistant", "content": [
        {"type": "toolCall", "id": "t", "name": name, "arguments": arguments}]}}


def codex_shell(command):
    return {"type": "response_item", "payload": {
        "type": "function_call", "name": "exec_command", "arguments": json.dumps({"cmd": command})}}


class Transcripts(unittest.TestCase):
    """A home directory the hosts' transcripts are written into."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="haydn-usage-")
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name)

    def write(self, relative, records, age_days=0):
        path = self.home / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("".join(json.dumps(record) + "\n" for record in records))
        moment = time.time() - age_days * 86400
        os.utime(path, (moment, moment))
        return path


class UsageReportTests(Transcripts):
    def report(self, **options):
        return usage.report(self.home, **options)

    def test_counts_skills_commands_facts_and_roles_per_host(self):
        self.write(".claude/projects/-work-shop/a.jsonl", [
            {"type": "user", "cwd": "/work/shop", "message": {"role": "user", "content": "fix the cart"}},
            claude_tool("Skill", skill="haydn:build"),
            claude_tool("Bash", command="scripts/haydn start && scripts/haydn check unit"),
            claude_tool("Bash", command="cd /work/shop && /x/skills/build/scripts/haydn structural --base A --candidate B"),
            claude_tool("Agent", subagent_type="haydn:haydn-evaluator", prompt="judge"),
            claude_tool("Agent", subagent_type="general-purpose", prompt="look"),
            claude_tool("Agent", subagent_type="acme-private:ticket-reviewer", prompt="look"),
            claude_tool("Edit", file_path="/work/shop/cart.py"),
        ])
        self.write(".claude/projects/-work-shop/b.jsonl", [
            claude_typed("/haydn:review"),
            claude_tool("Read", file_path="/work/shop/cart.py"),
            claude_tool("Bash", command="haydn evaluate prepare --run R"),
        ])
        self.write(".omp/agent/sessions/-work-shop/c.jsonl", [
            {"type": "session", "cwd": "/work/shop"},
            omp_tool("read", path="skill://plan"),
            omp_tool("bash", command="scripts/haydn trace --path cart.py"),
        ])
        self.write(".codex/sessions/2026/12/01/d.jsonl", [
            {"type": "session_meta", "payload": {"cwd": "/work/shop"}},
            codex_shell("cat /plugins/haydn/skills/review/SKILL.md"),
            codex_shell("bash -lc 'haydn read-source --tree T --path cart.py'"),
            {"type": "response_item", "payload": {"type": "function_call", "name": "shell",
                                                  "arguments": "haydn status --run R"}},
        ])

        real = self.report()["hosts"]
        claude = real["claude"]["real"]
        self.assertEqual(claude["sessions"], 2)
        self.assertEqual(claude["skill_sessions"], 2)
        self.assertEqual(claude["autonomous_skill_sessions"], 1)
        self.assertEqual(claude["typed_skill_sessions"], 1)
        self.assertEqual(claude["skills"]["build"], {"autonomous": 1, "typed": 0})
        self.assertEqual(claude["skills"]["review"], {"autonomous": 0, "typed": 1})
        self.assertEqual(claude["command_sessions"], 2)
        self.assertEqual(claude["commands"], {"check": 1, "evaluate": 1, "start": 1, "structural": 1})
        self.assertEqual(claude["fact_sessions"], 1)
        self.assertEqual(claude["evaluate_sessions"], 1)
        self.assertEqual(claude["subagents"], {"haydn": 1, "other": 2, "by_type": {
            "(other plugins)": 1, "general-purpose": 1, "haydn:haydn-evaluator": 1}})
        self.assertEqual(claude["editing_sessions"], 1)

        omp = real["omp"]["real"]
        self.assertEqual(omp["skills"]["plan"], {"autonomous": 1, "typed": 0})
        self.assertEqual(omp["commands"], {"trace": 1})
        self.assertEqual(omp["fact_sessions"], 1)

        codex = real["codex"]["real"]
        self.assertEqual(codex["skills"]["review"], {"autonomous": 1, "typed": 0})
        self.assertEqual(codex["commands"], {"read-source": 1, "status": 1})

    def test_codex_shell_and_edits_inside_its_exec_tool_are_read(self):
        script = ('const r = await tools.exec_command({cmd:"/p/skills/haydn/scripts/haydn trace --path \\"a b.py\\"",'
                  '"max_output_tokens":1000});\n'
                  "text(await tools.exec_command({cmd:'cat /p/haydn/skills/plan/SKILL.md'}));\n"
                  "await tools.apply_patch({input:`*** Begin Patch`});")
        self.write(".codex/sessions/2026/12/02/e.jsonl", [
            {"type": "session_meta", "payload": {"cwd": "/work/shop"}},
            {"type": "response_item", "payload": {"type": "custom_tool_call", "name": "exec", "input": script}},
            {"type": "response_item", "payload": {"type": "function_call", "name": "spawn_agent",
                                                  "arguments": json.dumps({"task_name": "t", "message": "m"})}},
        ])
        codex = self.report()["hosts"]["codex"]["real"]
        self.assertEqual(codex["commands"], {"trace": 1})
        self.assertEqual(codex["skills"], {"plan": {"autonomous": 1, "typed": 0}})
        self.assertEqual(codex["editing_sessions"], 1)
        self.assertEqual(codex["subagents"], {"haydn": 0, "other": 1, "by_type": {"(default)": 1}})

    def test_only_haydn_skills_count_and_a_typed_session_is_not_autonomous(self):
        self.write(".claude/projects/-work-shop/a.jsonl", [
            claude_tool("Skill", skill="verify"),
            claude_tool("Skill", skill="superpowers:brainstorming"),
            claude_tool("Skill", skill="haydn:nonexistent"),
        ])
        self.write(".claude/projects/-work-shop/b.jsonl", [
            claude_typed("/haydn:plan"),
            claude_typed("/haydn:nonexistent"),
            claude_tool("Skill", skill="haydn:build"),
        ])
        self.write(".claude/projects/-work-shop/c.jsonl", [
            {"type": "user", "message": {"role": "user", "content": "/haydn:review only a question"}},
        ])
        self.write(".omp/agent/sessions/-work-shop/d.jsonl", [
            omp_tool("read", path="skill://f4ult"),
            omp_tool("read", path="skill://haydn-review/SKILL.md"),
        ])
        real = self.report()["hosts"]["claude"]["real"]
        self.assertEqual(real["sessions"], 2)
        self.assertEqual(real["skills"], {"build": {"autonomous": 1, "typed": 0},
                                          "plan": {"autonomous": 0, "typed": 1}})
        self.assertEqual(real["skill_sessions"], 1)
        self.assertEqual(real["autonomous_skill_sessions"], 0)
        self.assertEqual(real["typed_skill_sessions"], 1)
        omp = self.report()["hosts"]["omp"]["real"]
        self.assertEqual(omp["skills"], {"review": {"autonomous": 1, "typed": 0}})

    def test_subagent_transcripts_are_not_sessions_of_their_own(self):
        self.write(".claude/projects/-work-shop/s1.jsonl", [claude_tool("Agent", subagent_type="Explore")])
        self.write(".claude/projects/-work-shop/s1/subagents/agent-1.jsonl", [
            claude_tool("Skill", skill="haydn:plan")])
        real = self.report()["hosts"]["claude"]["real"]
        self.assertEqual(real["sessions"], 1)
        self.assertEqual(real["skills"], {})

    def test_haydn_eval_sessions_are_reported_apart(self):
        self.write(".claude/projects/-home-u--cache-haydn-eval-bugfix-x1-repo/a.jsonl", [
            claude_tool("Skill", skill="haydn:build"),
            claude_tool("Bash", command="scripts/haydn start"),
        ])
        self.write(".omp/agent/sessions/-tmp/b.jsonl", [
            {"type": "session", "cwd": "/home/u/.cache/haydn-eval-review-y2/repo"},
            omp_tool("bash", command="scripts/haydn review --base A --candidate A"),
        ])
        self.write(".claude/projects/-work-shop/c.jsonl", [claude_tool("Read", file_path="x")])

        hosts = self.report()["hosts"]
        self.assertEqual(hosts["claude"]["real"]["sessions"], 1)
        self.assertEqual(hosts["claude"]["real"]["skill_sessions"], 0)
        self.assertEqual(hosts["claude"]["real"]["commands"], {})
        self.assertEqual(hosts["claude"]["eval"]["sessions"], 1)
        self.assertEqual(hosts["claude"]["eval"]["commands"], {"start": 1})
        self.assertEqual(hosts["omp"]["eval"]["commands"], {"review": 1})
        self.assertNotIn("real", hosts["omp"])

    def test_a_haydn_word_outside_command_position_is_not_a_command(self):
        self.write(".claude/projects/-work-shop/a.jsonl", [
            claude_tool("Bash", command="git commit -m 'make haydn check faster'"),
            claude_tool("Bash", command="echo haydn so it is; grep -n 'haydn trace' README.md"),
            claude_tool("Bash", command="ls && HAYDN_HOME=/h haydn status --run R | head"),
            claude_tool("Bash", command="H=/x/skills/build/scripts/haydn\ncat >> test_cart.py <<'EOF'\nx\nEOF"),
            claude_tool("Write", file_path="/n.md", content="run haydn start first"),
        ])
        real = self.report()["hosts"]["claude"]["real"]
        self.assertEqual(real["commands"], {"status": 1})

    def test_since_drops_older_sessions_and_json_prints_one_document(self):
        self.write(".claude/projects/-work-shop/new.jsonl", [claude_tool("Skill", skill="haydn:plan")])
        self.write(".claude/projects/-work-shop/old.jsonl", [claude_tool("Skill", skill="haydn:build")], age_days=30)

        recent = self.report(since=time.time() - 7 * 86400)["hosts"]["claude"]["real"]
        self.assertEqual(recent["sessions"], 1)
        self.assertEqual(set(recent["skills"]), {"plan"})

        out = io.StringIO()
        with redirect_stdout(out):
            usage.main(["--home", str(self.home), "--since", "7d", "--json"])
        document = json.loads(out.getvalue())
        self.assertEqual(document["hosts"]["claude"]["real"], recent)

    def test_runs_are_counted_by_state_from_the_haydn_binary(self):
        binary = self.home / "bin/haydn"
        binary.parent.mkdir()
        runs = {"runs": [{"run_id": "a", "status": "select_verifier"}, {"run_id": "b", "status": "select_verifier"},
                         {"run_id": "c", "status": "verified"}]}
        binary.write_text(f"[ \"$1 $2\" = 'runs list' ] && echo '{json.dumps(runs)}'\n")
        self.assertEqual(self.report(haydn=f"sh {binary}")["runs"], {"select_verifier": 2, "verified": 1})
        self.assertNotIn("runs", self.report())

    def test_claude_config_dir_moves_the_claude_transcripts(self):
        self.write("profile/projects/-work-shop/a.jsonl", [claude_tool("Skill", skill="haydn:plan")])
        found = usage.report(self.home, claude_dir=self.home / "profile")["hosts"]["claude"]["real"]
        self.assertEqual(found["skills"]["plan"], {"autonomous": 1, "typed": 0})


class ReleaseUsageTests(Transcripts):
    """scripts/release/usage.py: sessions per skill and playbook over a window."""

    def sessions(self, **options):
        return release.report(self.home, since=time.time() - 30 * 86400, **options)

    def test_a_skill_or_playbook_counts_once_per_session_whichever_way_it_was_opened(self):
        self.write(".claude/projects/-work-shop/a.jsonl", [
            claude_tool("Skill", skill="haydn:build"),
            claude_tool("Skill", skill="haydn:build"),
            claude_tool("Read", file_path="/p/plugins/cache/haydn/haydn/0.9.0/skills/plan/SKILL.md"),
            claude_tool("Bash", command="scripts/haydn playbook show bugfix && scripts/haydn playbook show bugfix"),
            claude_tool("Bash", command="scripts/haydn start --kind perf --scope src"),
        ])
        self.write(".claude/projects/-work-shop/b.jsonl", [
            claude_tool("Skill", skill="haydn:build"),
            claude_tool("Bash", command="haydn playbook show bugfix --kind feature"),
        ])
        self.write(".codex/sessions/2026/12/01/c.jsonl", [
            {"type": "session_meta", "payload": {"cwd": "/work/shop"}},
            codex_shell("cat /plugins/haydn/skills/plan/SKILL.md"),
            codex_shell("bash -lc 'haydn start --kind bugfix'"),
        ])
        found = self.sessions()
        self.assertEqual(found["sessions"], 3)
        self.assertEqual((found["skills"]["build"], found["skills"]["plan"]), (2, 2))
        self.assertEqual(found["skills"]["review"], 0, "a shipped skill nobody loaded is listed")
        self.assertEqual(found["playbooks"], {"bugfix": 2})
        self.assertEqual(found["playbooks_carried_by_start"], {"bugfix": 1, "performance": 1})

    def test_the_window_defaults_to_thirty_days_and_evals_and_other_plugins_do_not_count(self):
        self.write(".claude/projects/-work-shop/new.jsonl", [claude_tool("Skill", skill="haydn:plan")], age_days=29)
        self.write(".claude/projects/-work-shop/old.jsonl", [claude_tool("Skill", skill="haydn:build")], age_days=31)
        self.write(".claude/projects/-tmp-haydn-eval-x/e.jsonl", [claude_tool("Skill", skill="haydn:review")])
        self.write(".claude/projects/-work-shop/other.jsonl", [claude_tool("Skill", skill="acme:plan")])
        found = self.sessions()
        self.assertEqual({name: n for name, n in found["skills"].items() if n}, {"plan": 1})

        out = io.StringIO()
        with redirect_stdout(out):
            code = release.main(["--home", str(self.home), "--json"])
        self.assertEqual(code, 0, "it reports and never gates")
        self.assertEqual(json.loads(out.getvalue())["skills"]["plan"], 1)
        with redirect_stdout(io.StringIO()) as text:
            self.assertEqual(release.main(["--home", str(self.home / "nothing")]), 0)
        self.assertIn("0 sessions", text.getvalue())


if __name__ == "__main__":
    unittest.main()
