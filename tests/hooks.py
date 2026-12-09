"""`haydn hook` and gate enforcement modes.

Each host's pinned hook payloads (tests/fixtures/hooks) get their expected
decision from a fixture run, and `[gates]` modes change what holds.
"""

import hashlib
import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import tempfile
import unittest
import uuid

from conformance import Fixture, opening, request, review_args, schema_errors

FIXTURES = Path(__file__).parent / "fixtures" / "hooks"
TARGET = "refs/haydn-test/target"


def policy(extra="", review=False):
    return (
        "schema_version = 1\n"
        f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = ["unit"]\nindependent_review = {str(review).lower()}\n'
        '[[verifications]]\nid = "unit"\nstage = "verify"\n'
        'argv = ["/bin/sh", "test.sh"]\ncriterion = "CONTRIBUTING.md"\n' + extra
    )


HOOKS = "[hooks]\nscope_edits = true\nundelivered_commits = true\n"


class HookTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-hooks-")
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.schema = json.loads(self.fixture.cli("schema", "hook-output").stdout)

    def open(self, toml, files=None):
        self.baseline = self.fixture.tree({
            ".haydn.toml": toml,
            "CONTRIBUTING.md": "Run /bin/sh test.sh before delivery.\n",
            "test.sh": "true\n",
            "src/lib.rs": "fn a() {}\n",
            **(files or {}),
        })
        self.fixture.git("update-ref", TARGET, self.baseline)
        self.run = self.fixture.request(opening(self.baseline))["run_id"]

    def hook(self, event, payload, store=None, env=None):
        output = self.fixture.cli(
            "hook", event, *(["--store", store] if store else []),
            payload=json.dumps(payload), env=env,
        ).stdout
        if not output.strip():
            return "silent", None
        reply = json.loads(output)
        self.assertEqual(schema_errors(reply, self.schema), [], reply)
        if reply.get("decision") == "block":
            return "hold", reply["reason"]
        if reply.get("hookSpecificOutput", {}).get("hookEventName") in ("SessionStart", "PostToolUse") or (
                "additionalContext" in reply.get("hookSpecificOutput", {})):
            return "advise", reply["hookSpecificOutput"]["additionalContext"]
        if "hookSpecificOutput" in reply:
            self.assertEqual(reply["hookSpecificOutput"]["permissionDecision"], "deny")
            return "deny", reply["hookSpecificOutput"]["permissionDecisionReason"]
        self.assertEqual(reply, {"continue": True})
        return "proceed", None

    def cases(self, host):
        repo = str(self.fixture.repo)
        text = (FIXTURES / f"{host}.json").read_text(encoding="utf-8").replace("$REPO", repo)
        # Each host is its own session: one that was told something is not told again.
        text = text.replace('"session_id": "s1"', f'"session_id": "s1-{host}"')
        return json.loads(text)

    def stop(self, **env):
        return self.hook("stop", {"cwd": str(self.fixture.repo), "stop_hook_active": False},
                         self.fixture.store, env=env or None)

    def status(self):
        return json.loads(self.fixture.cli(
            "status", "--store", self.fixture.store, "--run", self.run).stdout)

    def submit(self, kind, **inputs):
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        return self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=revision, input={"kind": kind, **inputs},
        ))

    def test_each_host_payload_gets_its_decision(self):
        self.open(policy(HOOKS))
        for host in ("claude", "codex", "opencode", "omp"):
            for case in self.cases(host):
                with self.subTest(host=host, case=case["name"]):
                    decision, reason = self.hook(case["event"], case["payload"], self.fixture.store)
                    self.assertEqual(decision, case["expect"])
                    if decision in ("hold", "deny", "advise"):
                        self.assertIn(self.run, reason)

    def test_a_hold_names_the_agent_next_action(self):
        self.open(policy())
        decision, reason = self.stop()
        self.assertEqual(decision, "hold")
        self.assertIn("`unit` has not run on this candidate", reason)
        self.assertIn("`haydn check unit`", reason)
        self.assertNotIn("check VERIFIER", reason)

    def stop_reply(self, **fields):
        """The host's reply to a stop in one session, as the JSON the hook printed."""
        payload = {"cwd": str(self.fixture.repo), "stop_hook_active": False, "hook_event_name": "Stop",
                   "session_id": "s-holds", **fields}
        output = self.fixture.cli("hook", "stop", "--store", self.fixture.store,
                                  payload=json.dumps(payload)).stdout
        return json.loads(output) if output.strip() else {}

    def subagent_stop(self, agent, **fields):
        return self.stop_reply(hook_event_name="SubagentStop", agent_id=agent,
                               last_assistant_message="Report.", **fields)

    def test_a_hold_blocks_once_for_the_same_run_tree_and_next_action(self):
        # A run belongs to a branch of its own: the default branch binds none.
        self.fixture.git("symbolic-ref", "HEAD", "refs/heads/task/holds")
        self.open(policy())
        # With a commit the working tree can be read, and it moves with an edit.
        self.fixture.git("update-ref", "HEAD", self.fixture.git("commit-tree", self.fixture.git("write-tree"), "-m", "c"))
        first = self.stop_reply()
        self.assertEqual(first["decision"], "block", first)
        # The next turn stops with nothing changed: the same words are not said again as a block.
        again = self.stop_reply()
        self.assertNotIn("decision", again, again)
        self.assertEqual(again["continue"], True)
        self.assertIn("not ready to deliver", again["systemMessage"])
        # The person reads it: no command and no run id.
        self.assertNotIn("haydn ", again["systemMessage"].lower())
        self.assertNotIn("`", again["systemMessage"])
        # Said once as a release, then silent.
        self.assertEqual(self.stop_reply(), {"continue": True})
        # A tree that moved is a new situation: held once more.
        (self.fixture.repo / "src" / "lib.rs").write_text("fn moved() {}\n")
        self.assertEqual(self.stop_reply()["decision"], "block")
        self.assertNotIn("decision", self.stop_reply())

    def test_a_reserved_attempt_is_the_agents_next_step_and_holds_the_stop_once(self):
        self.open(policy())
        reserved = self.submit("reserve", verifier="unit", subject=self.baseline)
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        stop = self.stop_reply()
        self.assertEqual(stop["decision"], "block", stop)
        # The next action is a command the agent runs; nothing is put to the user.
        self.assertIn("haydn continue", stop["reason"])
        self.assertNotRegex(stop["reason"], r"(?i)ask the user|operator|approve ap-")
        again = self.stop_reply()
        self.assertNotIn("decision", again, again)
        self.assertEqual(again["continue"], True)
        self.assertEqual(self.stop_reply(), {"continue": True})

    def graph(self, *argv):
        return self.fixture.cli("graph", argv[0], "--store", self.fixture.store, "--run", self.run, *argv[1:])

    def test_a_subagent_is_never_held_by_the_runs_gates(self):
        self.open(policy())
        self.assertEqual(self.stop_reply()["decision"], "block")
        for _ in range(2):
            reply = self.subagent_stop("reader")
            self.assertEqual(reply, {"continue": True}, reply)
        # The parent's own hold was not spent by the subagent.
        self.assertNotIn("decision", self.stop_reply())

    def test_a_subagent_is_held_once_for_the_node_it_holds_the_lease_for(self):
        self.open(policy())
        self.graph("add", "--kind", "research", "--estimate", "1", "--id", "n1", "look")
        self.graph("fire", "n1", "--agent", "a1")
        reader = self.subagent_stop("a2")
        self.assertEqual(reader, {"continue": True}, reader)
        held = self.subagent_stop("a1")
        self.assertEqual(held["decision"], "block", held)
        self.assertIn("n1", held["reason"])
        self.assertIn("graph done n1 --agent a1", held["reason"])
        self.assertNotIn("decision", self.subagent_stop("a1"))
        # A node it finished is no obligation.
        self.graph("fire", "n1", "--agent", "a1")
        self.graph("fail", "n1", "gave up", "--agent", "a1")
        self.assertEqual(self.subagent_stop("a1"), {"continue": True})

    def test_a_hold_says_where_haydn_is_without_the_hosts_variable(self):
        """PROD subagent L169: a subagent without the skill read the host's hook command and
        called `${CLAUDE_PLUGIN_ROOT}/...`, which its shell does not set."""
        self.open(policy())
        _, reason = self.stop()
        self.assertNotIn("PLUGIN_ROOT", reason)
        self.assertIn("`haydn` is the `haydn` skill's `scripts/haydn`", reason)

    def test_a_payload_without_cwd_reads_the_process_directory(self):
        self.open(policy())
        decision, reason = self.hook("stop", {"stop_hook_active": False}, self.fixture.store)
        self.assertEqual(decision, "hold")
        self.assertIn(self.run, reason)

    def test_a_hook_that_fails_allows_and_says_why(self):
        for event, expected in (("stop", '{"continue":true}'), ("pre-tool-use", "")):
            result = self.fixture.cli("hook", event, "--store", self.fixture.store,
                                      payload="not json", check=False)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.strip().replace(" ", ""), expected)
            self.assertIn("haydn hook:", result.stderr)

    def test_without_a_store_or_run_or_hooks_every_event_is_allowed(self):
        cases = self.cases("claude")
        missing = str(self.fixture.repo.parent / "missing" / "runs.sqlite3")
        for case in cases:
            # An event that is recorded makes the store; the rest leave it alone.
            if case.get("records"):
                continue
            # The repository has no commit yet, so there is nothing to advise.
            expected = "proceed" if case["event"] == "stop" else "silent"
            self.assertEqual(self.hook(case["event"], case["payload"], missing)[0], expected)
            self.assertEqual(self.hook(case["event"], case["payload"],
                                       env={"HAYDN_RUN_STORE": missing})[0], expected)
        self.assertFalse(Path(missing).exists())
        self.open(policy(HOOKS))
        elsewhere = {"cwd": str(Path.home()), "stop_hook_active": False}
        self.assertEqual(self.hook("stop", elsewhere, self.fixture.store)[0], "proceed")
        self.assertEqual(self.stop(HAYDN_RUN_STORE=str(self.fixture.store))[0], "hold")

    def test_policy_turns_hooks_off(self):
        self.open(policy("[hooks]\nenabled = false\nscope_edits = true\nundelivered_commits = true\n"))
        for case in self.cases("claude"):
            expected = "proceed" if case["event"] == "stop" else "silent"
            self.assertEqual(self.hook(case["event"], case["payload"], self.fixture.store)[0], expected)

    def test_a_warning_gate_reports_without_holding_and_delivery_records_the_waiver(self):
        self.open(policy('[gates]\nverification = "warning"\n'))
        self.assertEqual(self.stop()[0], "proceed")
        warned = self.status()
        [warning] = warned["gate_warnings"]
        self.assertEqual((warning["gate"], warning["requirement"], warning["reason"]),
                         ("verification", "unit", "receipt_missing"))
        self.assertIn("No attempt ran this check", warning["hint"])
        candidate = self.fixture.tree({"src/lib.rs": "fn a() { b() }\n"})
        self.submit("reconcile_scope", subject=candidate)
        preview = self.fixture.request(request("inspect", run_id=self.run, delivery_subject=candidate))
        self.assertEqual(preview["disposition"], "delivery_ready", preview)
        self.assertEqual(preview["evidence"]["blockers"], [])
        self.assertEqual([w["requirement"] for w in preview["evidence"]["warnings"]], ["unit"])
        self.fixture.apply(("deliver", "--store", self.fixture.store, "--run", self.run,
                              "--subject", candidate, "--request-id", str(uuid.uuid4())))
        delivered = self.status()
        self.assertEqual([w["requirement"] for w in delivered["delivery_waivers"]], ["unit"])
        self.assertNotIn("gate_warnings", delivered)

    def test_a_scope_warning_does_not_hold_the_next_action(self):
        self.open(policy('[gates]\nscope = "warning"\nverification = "off"\n'))
        outside = self.fixture.tree({"docs/notes.md": "# Notes\n"})
        self.submit("reconcile_scope", subject=outside)
        report = self.status()
        self.assertNotEqual(report["next_action"]["action"], "resolve_scope")
        self.assertEqual([w["gate"] for w in report["gate_warnings"]], ["scope"])
        self.assertEqual(self.stop()[0], "proceed")

    def test_an_off_gate_is_dropped(self):
        self.open(policy('[gates]\nverification = "off"\n'))
        self.assertNotIn("gate_warnings", self.status())
        self.assertEqual(self.stop()[0], "proceed")

    def test_a_nested_policy_cannot_loosen_a_gate(self):
        nested = 'schema_version = 1\n[gates]\nverification = "off"\n'
        self.open(policy(), {"src/.haydn.toml": nested})
        self.assertEqual(self.stop()[0], "hold")
        self.assertNotIn("gate_warnings", self.status())


NO_CONTAINERS = {**os.environ, "PATH": "/usr/bin:/bin"}
ROLES = Path(__file__).parent.parent / "plugin" / "agents"


class GuardTests(unittest.TestCase):
    """The guard for commands that destroy work (ADR 0095)."""

    setUp = HookTests.setUp
    open = HookTests.open

    def shell(self, command, store=True):
        payload = {"cwd": str(self.fixture.repo), "hook_event_name": "PreToolUse",
                   "tool_name": "Bash", "tool_input": {"command": command}}
        argv = ["hook", "pre-tool-use", *(["--store", self.fixture.store] if store else [])]
        out = self.fixture.cli(*argv, payload=json.dumps(payload)).stdout
        if not out.strip():
            return "allow", None
        reply = json.loads(out)["hookSpecificOutput"]
        return reply["permissionDecision"], reply["permissionDecisionReason"]

    def test_the_guard_needs_no_run_and_reads_the_tree(self):
        (self.fixture.repo / "notes.txt").write_text("work\n", encoding="utf-8")
        self.assertFalse(self.fixture.store.exists())
        decision, why = self.shell("git clean -fd")
        self.assertEqual(decision, "deny", why)
        self.assertIn("untracked", why)
        # The denial says what the agent does to keep the work safe, and asks the user nothing.
        self.assertNotRegex(why, r"(?i)confirm|ask the user")
        self.assertEqual(self.shell("git clean -nd")[0], "allow")
        self.assertEqual(self.shell("rm -rf notes.txt")[0], "deny")
        self.assertEqual(self.shell("D=$(mktemp -d) && rm -rf \"$D\"")[0], "allow")
        # A path that starts with a variable that may be empty is denied.
        decision, why = self.shell("rm -rf \"$OUT/\"")
        self.assertEqual(decision, "deny", why)
        self.assertIn("${OUT:?}", why)
        self.assertEqual(self.shell("find . -name x | xargs rm")[0], "deny")
        self.assertEqual(self.shell("find . -name x | xargs -r rm")[0], "allow")
        self.assertEqual(self.shell("git push --force origin x")[0], "deny")
        (self.fixture.repo / "notes.txt").unlink()
        self.assertEqual(self.shell("git clean -fd")[0], "allow")
        self.assertFalse(self.fixture.store.exists())

    def test_a_run_changes_nothing_about_what_the_tree_allows(self):
        self.open(policy())
        (self.fixture.repo / "notes.txt").write_text("work\n", encoding="utf-8")
        # What a bound run always denied stays denied while there is work to lose.
        decision, why = self.shell("git clean -fd")
        self.assertEqual((decision, "Keep the work first" in why), ("deny", True), why)
        self.assertEqual(self.shell("rm -rf notes.txt")[0], "deny")
        (self.fixture.repo / "notes.txt").unlink()
        self.assertEqual(self.shell("git clean -fd")[0], "allow")
        self.assertEqual(self.shell("git push -f")[0], "deny")

    def test_the_project_can_only_add(self):
        self.open(policy(
            '[hooks]\ndeny_commands = [{ command = "git push", reason = "PROJECT-PUSH" },'
            ' { command = "git reset --hard", reason = "PROJECT-RESET" },'
            ' { command = "make deploy", reason = "PROJECT-DEPLOY" }]\n'))
        # A built-in denial keeps its own words and verdict.
        decision, why = self.shell("git push --force origin x")
        self.assertEqual(decision, "deny")
        self.assertIn("can lose work", why)
        self.assertNotIn("PROJECT-PUSH", why)
        # A project pattern denies what the tree would have allowed.
        decision, why = self.shell("git reset --hard")
        self.assertEqual((decision, "PROJECT-RESET" in why), ("deny", True), why)
        self.assertEqual(self.shell("sudo make deploy")[0], "deny")
        # It cannot excuse what a built-in rule decides.
        (self.fixture.repo / "notes.txt").write_text("work\n", encoding="utf-8")
        self.assertEqual(self.shell("git clean -fd")[0], "deny")
        self.assertEqual(self.shell("rm -rf notes.txt")[0], "deny")
        self.assertEqual(self.shell("git status")[0], "allow")

    def test_a_hooks_table_that_does_not_parse_keeps_the_guard_and_denies_everything(self):
        self.open(policy('[hooks]\ndeny_commands = "not a list"\n'))
        for command in ("git status", "make deploy", "ls"):
            decision, why = self.shell(command)
            self.assertEqual(decision, "deny", command)
            self.assertIn("does not parse", why)
        # The built-in guard still speaks first.
        self.assertIn("can lose work", self.shell("git push -f")[1])
        payload = {"cwd": str(self.fixture.repo), "hook_event_name": "SessionStart", "source": "startup"}
        started = self.fixture.cli("hook", "session-start", "--store", self.fixture.store,
                                   payload=json.dumps(payload))
        self.assertIn("does not parse", started.stderr)
        self.assertEqual(started.stdout.count("does not parse"), 1)
        # What it says matches what the guard does: it denies, it does not ask.
        self.assertNotIn("command asks", started.stderr + started.stdout)
        self.assertIn("is denied", started.stderr)
        self.assertIn("denies every shell command", started.stdout)
        # A readable table restores the usual behaviour.
        other = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-hooks-")
        self.addCleanup(other.cleanup)
        self.fixture = Fixture(other.name)
        self.open(policy('[hooks]\ndeny_commands = []\n'))
        self.assertEqual(self.shell("git status")[0], "allow")

    def test_only_the_operators_switch_turns_the_guard_off_for_a_run(self):
        self.open(policy("[hooks]\ndestructive_commands = false\n"))
        (self.fixture.repo / "notes.txt").write_text("work\n", encoding="utf-8")
        self.assertEqual(self.shell("git clean -fd")[0], "allow")
        self.assertEqual(self.shell("git worktree remove --force ../x")[0], "allow")


class DetectorTests(unittest.TestCase):
    """The events hooks record and the detectors that judge them (ADR 0070)."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-detect-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.repo = str(self.fixture.repo.resolve())
        self.session = "session-" + uuid.uuid4().hex[:8]
        self.calls = 0
        self.plugin = self.folder / "plugin"
        for skill in ("build", "review", "haydn"):
            (self.plugin / "skills" / skill).mkdir(parents=True)
            (self.plugin / "skills" / skill / "SKILL.md").write_text("---\nname: x\n---\n")
        self.env = {"CLAUDE_PLUGIN_ROOT": str(self.plugin)}

    # A repository with one commit on `main`, a policy declaring `unit`, and
    # optionally a task branch with an open run.
    def commit(self, script="true\n", gates="", review=False):
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({
            ".haydn.toml": policy(gates, review), "CONTRIBUTING.md": "Run /bin/sh test.sh before delivery.\n",
            "test.sh": script, "src/lib.rs": "fn a() {}\n",
        })
        commit = git("commit-tree", git("write-tree"), "-m", "baseline")
        git("update-ref", "HEAD", commit)
        git("update-ref", TARGET, commit)

    def open_run(self, branch="task/detect", review=False, kind=None):
        # The run's own gates are off, so a stop reaches the detectors.
        self.commit(gates='[gates]\nverification = "off"\ncriteria = "off"\n', review=review)
        self.fixture.git("switch", "-q", "-c", branch)
        opened = opening("HEAD")
        opened["input"]["scope"] = []
        if kind:
            opened["input"]["work_kind"] = kind
            if kind == "oneliner":
                opened["input"]["description"] = "typo in the error message"
        self.run = self.fixture.request(opened)["run_id"]
        return self.run

    def hook(self, event, payload, extra=(), env=None):
        result = self.fixture.cli("hook", event, "--store", self.fixture.store, *extra,
                                  payload=json.dumps(payload), env={**self.env, **(env or {})})
        if not result.stdout.strip():
            return "silent", None
        reply = json.loads(result.stdout)
        if reply.get("decision") == "block":
            return "hold", reply["reason"]
        if reply == {"continue": True}:
            return "proceed", None
        return "advise", reply["hookSpecificOutput"]["additionalContext"]

    def payload(self, name, **fields):
        self.calls += 1
        return {"session_id": self.session, "cwd": self.repo, "hook_event_name": name,
                "tool_use_id": f"call-{self.calls}", **fields}

    def edit(self, path, content="SECRET-CONTENT"):
        return self.hook("post-tool-use", self.payload(
            "PostToolUse", tool_name="Edit",
            tool_input={"file_path": f"{self.repo}/{path}", "old_string": content, "new_string": content}))

    def stop(self, reply="Done.", **fields):
        return self.hook("stop", self.payload("Stop", stop_hook_active=False,
                                              last_assistant_message=reply, **fields), ("--skills",))

    def delegate(self, **tool_input):
        return self.hook("pre-tool-use", self.payload("PreToolUse", tool_name="Agent", tool_input=tool_input))

    def rows(self, kind=None):
        with sqlite3.connect(self.fixture.store) as database:
            query = "SELECT session, key, run_id, repo, kind, detail, tree FROM session_events"
            return database.execute(query + (" WHERE kind=? ORDER BY seq" if kind else " ORDER BY seq"),
                                    (kind,) if kind else ()).fetchall()

    def check(self, subject, script_exit):
        """Reserve, approve and run the `unit` check on a tree with a host process."""
        inspect = request("inspect", run_id=self.run)
        reserved = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=self.fixture.request(inspect)["revision"],
            input={"kind": "reserve", "verifier": "unit", "subject": subject}))
        attempt = reserved["attempt_id"]
        self.fixture.apply(("approve", "--store", self.fixture.store, "--run", self.run,
                            "--attempt", attempt, "--runtime", "process"), env=NO_CONTAINERS)
        launched = json.loads(self.fixture.cli(
            "coordinator", "--store", self.fixture.store, "--runtime", "process",
            payload=json.dumps(request("launch", run_id=self.run, attempt_id=attempt)),
            env=NO_CONTAINERS).stdout)
        self.assertEqual(launched["disposition"], "launch_claimed", launched)
        return attempt

    def criterion(self, name, existing=False):
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        reply = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=revision,
            input={"kind": "add_criterion", "criterion_id": name, "statement": f"behavior {name}",
                   "proof": {"kind": "check", "verifier": "unit"}, "existing_behavior": existing}))
        self.assertEqual(reply["disposition"], "criterion_recorded", reply)

    # Events

    def test_an_edit_records_its_paths_once_and_never_its_content(self):
        self.commit()
        payload = self.payload("PostToolUse", tool_name="Write", tool_input={
            "file_path": f"{self.repo}/src/lib.rs", "content": "SECRET-CONTENT"})
        for _ in range(2):
            self.assertEqual(self.hook("post-tool-use", payload)[0], "silent")
        [row] = self.rows("edit")
        self.assertEqual((row[0], row[2], row[3]), (self.session, None, self.repo))
        self.assertEqual(json.loads(row[5]), {"kind": "edit", "paths": ["src/lib.rs"]})
        dump = "\n".join(sqlite3.connect(self.fixture.store).iterdump())
        self.assertNotIn("SECRET-CONTENT", dump)
        # A path outside the repository is not recorded.
        outside = self.payload("PostToolUse", tool_name="Edit", tool_input={"file_path": "/tmp/elsewhere.txt"})
        self.hook("post-tool-use", outside)
        self.assertEqual(len(self.rows("edit")), 1)

    def test_a_multi_edit_and_a_patch_record_every_path(self):
        self.commit()
        patch = "*** Begin Patch\n*** Update File: src/lib.rs\n*** Add File: docs/new.md\n*** End Patch\n"
        self.hook("post-tool-use", self.payload("PostToolUse", tool_name="apply_patch",
                                                tool_input={"command": patch}))
        self.assertEqual(json.loads(self.rows("edit")[0][5])["paths"], ["src/lib.rs", "docs/new.md"])

    def test_a_loaded_skill_is_recorded_by_name(self):
        self.commit()
        self.hook("post-tool-use", self.payload("PostToolUse", tool_name="Skill",
                                                tool_input={"skill": "haydn:build", "args": "SECRET-ARGS"}))
        [row] = self.rows("skill")
        self.assertEqual(json.loads(row[5]), {"kind": "skill", "name": "haydn:build"})
        self.assertNotIn("SECRET-ARGS", json.dumps(self.rows()))

    def test_a_delegated_agent_is_recorded_by_type_without_its_prompt(self):
        self.commit()
        self.delegate(subagent_type="Explore", description="look", prompt="SECRET-PROMPT")
        self.delegate(description="no type", prompt="SECRET-PROMPT")
        details = [json.loads(row[5]) for row in self.rows("agent")]
        self.assertEqual(details, [{"kind": "agent", "subagent_type": "Explore", "call": "call-1", "prompt_reported": True},
                                   {"kind": "agent", "call": "call-2", "prompt_reported": True}])
        self.assertNotIn("SECRET-PROMPT", json.dumps(self.rows()))

    def test_a_stop_is_recorded_with_the_tree_and_never_the_reply(self):
        self.commit()
        self.edit("src/lib.rs")
        self.assertEqual(self.stop("SECRET-REPLY")[0], "proceed")
        [row] = self.rows("stop")
        self.assertEqual(row[6], self.fixture.pinned(self.fixture.git("rev-parse", "HEAD^{tree}")))
        self.assertNotIn("SECRET-REPLY", json.dumps(self.rows()))

    def test_a_subagent_stop_is_not_recorded_or_judged(self):
        self.commit()
        self.edit("src/lib.rs")
        self.hook("stop", self.payload("SubagentStop", stop_hook_active=False, agent_id="a1",
                                       last_assistant_message="Used haydn:build."), ("--skills",))
        self.assertEqual(self.rows("stop"), [])

    def test_a_report_records_the_tree_it_was_produced_for(self):
        self.open_run()
        self.fixture.cli("report", "--store", self.fixture.store)
        [row] = self.rows("report")
        self.assertEqual((row[0], row[2]), ("", self.run))
        self.assertEqual(row[6], self.fixture.pinned(self.fixture.git("rev-parse", "HEAD^{tree}")))

    def test_recording_never_fails_the_host(self):
        self.commit()
        blocked = self.folder / "file"
        blocked.write_text("not a directory")
        for store in (blocked / "runs.sqlite3", self.folder / "missing" / "dir" / "store"):
            result = self.fixture.cli("hook", "post-tool-use", "--store", store, check=False,
                                      payload=json.dumps(self.payload("PostToolUse", tool_name="Edit",
                                                         tool_input={"file_path": f"{self.repo}/a.rs"})))
            self.assertEqual((result.returncode, result.stdout.strip()), (0, ""), result.stderr)
        result = self.fixture.cli("hook", "post-tool-use", "--store", self.fixture.store,
                                  payload="not json", check=False)
        self.assertEqual((result.returncode, result.stdout.strip()), (0, ""), result.stderr)

    # Detectors

    def test_edits_to_two_files_without_a_run_ask_for_one_once(self):
        self.commit()
        self.assertEqual(self.edit("src/lib.rs")[0], "silent")
        self.assertEqual(self.edit("src/lib.rs")[0], "silent")
        decision, text = self.edit("README.md")
        self.assertEqual(decision, "advise")
        self.assertIn("haydn start", text)
        self.assertIn("haydn criterion add", text)
        self.assertEqual(self.edit("docs/more.md")[0], "silent")

    def test_edits_under_a_run_or_outside_a_repository_do_not_ask_for_one(self):
        self.open_run()
        self.assertEqual([self.edit("src/lib.rs")[0], self.edit("README.md")[0]], ["silent", "silent"])
        elsewhere = self.folder / "plain"
        elsewhere.mkdir()
        for name in ("a.txt", "b.txt"):
            payload = self.payload("PostToolUse", cwd=str(elsewhere), tool_name="Edit",
                                   tool_input={"file_path": str(elsewhere / name)})
            self.assertEqual(self.hook("post-tool-use", payload)[0], "silent")

    def home_write(self, name, tool="Write"):
        path = str(self.fixture.home() / name)
        result = self.fixture.cli(
            "hook", "pre-tool-use", "--store", self.fixture.store, env=self.env,
            payload=json.dumps(self.payload("PreToolUse", tool_name=tool, tool_input={"file_path": path})))
        return json.loads(result.stdout) if result.stdout.strip() else None

    def test_a_projects_policy_is_edited_only_as_a_proposal_of_a_run(self):
        self.commit()
        for tool in ("Write", "Edit", "MultiEdit"):
            denied = self.home_write("policy.toml", tool)["hookSpecificOutput"]
            self.assertEqual(denied["permissionDecision"], "deny", tool)
            self.assertIn("haydn start", denied["permissionDecisionReason"])
        nested = self.home_write("scopes/crates/a/policy.toml")["hookSpecificOutput"]
        self.assertEqual(nested["permissionDecision"], "deny")
        # What is not policy stays writable: notes, the environment, a lever's files.
        for name in ("notes.toml", "environment.toml", "Containerfile", "levers/guard/check.sh"):
            self.assertIsNone(self.home_write(name), name)
        # Under a run the edit is a proposal the operator adopts.
        self.open_run()
        self.assertIsNone(self.home_write("policy.toml"))

    def test_a_policy_that_turns_hooks_off_keeps_the_detector_quiet(self):
        self.commit()
        self.fixture.tree({".haydn.toml": policy("[hooks]\nenabled = false\n")})
        git = self.fixture.git
        git("update-ref", "HEAD", git("commit-tree", git("write-tree"), "-p", "HEAD", "-m", "off"))
        self.edit("src/lib.rs")
        self.assertEqual(self.edit("README.md")[0], "silent")

    def test_the_first_edit_of_a_run_that_changes_code_says_to_research_first_once(self):
        self.open_run(kind="bugfix")
        decision, text = self.edit("src/lib.rs")
        self.assertEqual(decision, "advise")
        self.assertIn("research first: PRs, history, comments, docs, web", text)
        self.assertIn("haydn log --kind finding --source", text)
        self.assertEqual(self.edit("src/lib.rs")[0], "silent")

    def test_a_sourced_finding_a_oneliner_or_no_kind_keep_the_research_detector_quiet(self):
        self.open_run(kind="feature")
        self.fixture.cli("log", "the retry lives in the client", "--kind", "finding",
                         "--source", "src/lib.rs:1", "--store", self.fixture.store)
        self.assertEqual(self.edit("src/lib.rs")[0], "silent")
        self.open_run(branch="task/one", kind="oneliner")
        self.assertEqual(self.edit("src/lib.rs")[0], "silent")
        self.open_run(branch="task/plain")
        self.assertEqual(self.edit("src/lib.rs")[0], "silent")

    def test_a_correction_said_twice_injects_prevent_naming_both(self):
        self.open_run()
        env = {"XDG_STATE_HOME": str(self.folder / "state-home")}
        for note, path in (("c1", "src"), ("c2", "src/lib.rs")):
            self.fixture.cli("notes", "add", "--store", self.fixture.store, "--id", note,
                             "--kind", "correction", "--path", path, "Never build the path by hand.",
                             env=env)
            if note == "c1":
                self.assertEqual(self.edit("src/lib.rs")[0], "silent")
        decision, text = self.edit("src/lib.rs")
        self.assertEqual(decision, "advise")
        for expected in ("`c1`", "`c2`", "haydn:prevent", "--fault-from"):
            self.assertIn(expected, text)
        self.assertEqual(self.edit("src/lib.rs")[0], "silent")

    def test_a_third_edit_after_two_failures_with_edits_between_attacks_the_premise(self):
        self.open_run()
        self.criterion("C1")
        # Failing script: the check fails every time.
        self.fixture.tree({"test.sh": "exit 1\n"})
        failing = self.fixture.git("write-tree")
        first = self.check(failing, 1)
        self.edit("src/lib.rs")
        second_tree = self.fixture.tree({"src/lib.rs": "fn b() {}\n"})
        second = self.check(second_tree, 1)
        decision, text = self.edit("src/lib.rs")
        self.assertEqual(decision, "advise")
        self.assertIn(first, text)
        self.assertIn(second, text)
        self.assertIn("C1", text)
        self.assertIn("assumed", text)
        self.assertEqual(self.edit("src/lib.rs")[0], "silent")

    def test_one_failure_or_edits_that_all_follow_it_do_not_attack_the_premise(self):
        self.open_run()
        self.criterion("C1")
        self.fixture.tree({"test.sh": "exit 1\n"})
        self.check(self.fixture.git("write-tree"), 1)
        self.assertEqual(self.edit("src/lib.rs")[0], "silent")
        self.assertEqual(self.edit("src/lib.rs")[0], "silent")

    def continued(self):
        """What `continue` prints for the run bound to this checkout."""
        return json.loads(self.fixture.cli("continue", "--store", self.fixture.store).stdout)

    def test_two_failed_attempts_with_nothing_learned_make_continue_carry_the_new_fact_rule_once(self):
        self.open_run()
        self.criterion("C1")
        self.fixture.tree({"test.sh": "exit 1\n"})
        self.check(self.fixture.git("write-tree"), 1)
        self.assertNotIn("guidance", self.continued())
        self.check(self.fixture.tree({"src/lib.rs": "fn b() {}\n"}), 1)
        told = self.continued()["guidance"]
        self.assertEqual(len(told), 1, told)
        self.assertIn("A repeated attempt needs a new fact", told[0])
        self.assertNotIn("guidance", self.continued(), "a condition is told once for the run")
        self.assertNotIn("guidance", json.loads(self.fixture.cli(
            "status", "--store", self.fixture.store).stdout))

    def test_a_finding_between_two_failed_attempts_is_a_new_fact_and_continue_says_nothing(self):
        self.open_run()
        self.criterion("C1")
        self.fixture.tree({"test.sh": "exit 1\n"})
        self.check(self.fixture.git("write-tree"), 1)
        self.fixture.cli("log", "the value is 3 at the call", "--kind", "finding",
                         "--source", "src/lib.rs:1", "--store", self.fixture.store)
        self.check(self.fixture.tree({"src/lib.rs": "fn b() {}\n"}), 1)
        self.assertNotIn("guidance", self.continued())

    def test_a_recorded_target_makes_the_next_output_name_the_arena_once(self):
        self.open_run()
        self.assertNotIn("guidance", self.continued())
        self.fixture.cli("log", "p95 under 200 ms", "--tag", "target", "--store", self.fixture.store)
        told = json.loads(self.fixture.cli("status", "--store", self.fixture.store).stdout)["guidance"]
        self.assertEqual(len(told), 1, told)
        self.assertIn("haydn:arena", told[0])
        self.assertNotIn("guidance", self.continued())

    def met_run(self):
        """A run whose only criterion is met on the candidate, with no evaluation."""
        self.open_run()
        self.criterion("C1", existing=True)
        self.check(self.fixture.git("rev-parse", "HEAD^{tree}"), 0)
        self.fixture.cli("report", "--store", self.fixture.store)

    def test_a_stop_with_every_criterion_met_and_no_evaluation_holds_once(self):
        self.met_run()
        self.edit("src/lib.rs")
        decision, reason = self.stop()
        self.assertEqual(decision, "hold", reason)
        self.assertIn("haydn evaluate prepare --run " + self.run, reason)
        self.assertIn("haydn-evaluator", reason)
        self.assertEqual(self.stop()[0], "proceed")

    def test_a_stop_without_a_report_for_the_current_tree_holds_once(self):
        self.open_run()
        self.criterion("C1")
        (self.fixture.repo / "src" / "lib.rs").write_text("fn changed() {}\n")
        decision, reason = self.stop()
        self.assertEqual(decision, "hold", reason)
        self.assertIn("haydn report --run " + self.run, reason)
        self.assertEqual(self.stop()[0], "proceed")

    def test_a_report_for_the_current_tree_lets_a_stop_through(self):
        self.open_run()
        self.criterion("C1")
        (self.fixture.repo / "src" / "lib.rs").write_text("fn changed() {}\n")
        self.fixture.cli("report", "--store", self.fixture.store)
        self.assertEqual(self.stop()[0], "proceed")
        (self.fixture.repo / "src" / "lib.rs").write_text("fn changed_again() {}\n")
        self.assertEqual(self.stop()[0], "hold")

    def test_a_reply_citing_a_skill_never_loaded_holds_once_and_lists_it(self):
        self.commit()
        self.edit("src/lib.rs")
        reply = "I followed `haydn:build` and haydn-review; see crates/haydn-core and haydn-nothing."
        decision, reason = self.stop(reply)
        self.assertEqual(decision, "hold", reason)
        self.assertIn("`haydn:build`", reason)
        self.assertIn("`haydn-review`", reason)
        self.assertNotIn("haydn-core", reason)
        self.assertNotIn("haydn-nothing", reason)
        self.assertEqual(self.stop(reply)[0], "proceed")

    def test_a_reply_can_discuss_a_skill_without_claiming_to_have_used_it(self):
        self.commit()
        self.edit("src/lib.rs")
        self.assertEqual(self.stop("Haydn ships `haydn:build` and `haydn:review`.")[0], "proceed")

    def test_a_loaded_skill_may_be_cited_under_either_spelling(self):
        self.commit()
        self.hook("post-tool-use", self.payload("PostToolUse", tool_name="Skill",
                                                tool_input={"skill": "haydn:build"}))
        self.hook("post-tool-use", self.payload("PostToolUse", tool_name="Skill",
                                                tool_input={"skill": "review"}))
        self.assertEqual(self.stop("I used haydn-build and haydn:review.")[0], "proceed")

    def test_a_skill_named_again_is_not_held_again_whatever_the_tree(self):
        self.commit()
        self.edit("src/lib.rs")
        reply = "I followed haydn:build."
        self.assertEqual(self.stop(reply)[0], "hold")
        (self.fixture.repo / "src" / "lib.rs").write_text("fn moved() {}\n")
        self.assertEqual(self.stop(reply)[0], "proceed")
        # Another skill is its own first mention, and the held one is not named again.
        decision, reason = self.stop("I followed haydn:build and haydn:review.")
        self.assertEqual(decision, "hold", reason)
        self.assertIn("`haydn:review`", reason)
        self.assertNotIn("`haydn:build`", reason)

    def test_a_hold_is_once_when_the_working_tree_cannot_be_read(self):
        bare = self.folder / "bare.git"
        subprocess.run(["/usr/bin/git", "init", "-q", "--bare", bare], check=True)
        # The session has done something the store knows of; the tree is what cannot be read.
        self.hook("post-tool-use", self.payload("PostToolUse", tool_name="Skill", cwd=str(bare),
                                                tool_input={"skill": "haydn:review"}))
        reply = "I followed haydn:build."
        self.assertEqual(self.stop(reply, cwd=str(bare))[0], "hold")
        self.assertEqual(self.stop(reply, cwd=str(bare))[0], "proceed")

    def test_without_the_skills_flag_nothing_is_said_about_skills(self):
        self.commit()
        self.edit("src/lib.rs")
        decision, _ = self.hook("stop", self.payload("Stop", stop_hook_active=False,
                                                     last_assistant_message="Used haydn:build."))
        self.assertEqual(decision, "proceed")

    def test_a_delegation_without_a_haydn_role_under_a_run_names_the_role(self):
        self.open_run()
        decision, text = self.delegate(subagent_type="general-purpose", description="Review the diff")
        self.assertEqual(decision, "advise")
        self.assertIn("`haydn-reviewer`", text)
        self.assertEqual(self.delegate(description="Fix the parser")[1].count("`haydn-implementer`"), 1)
        self.assertEqual(self.delegate(subagent_type="haydn-reviewer", model="opus", description="Review")[0], "silent")
        self.assertEqual(self.delegate(subagent_type="Explore", description="Find")[0], "silent")
        for role in ("haydn-reviewer", "haydn-implementer", "haydn-investigator",
                     "haydn-designer", "haydn-evaluator", "haydn-adversary", "haydn-integrator"):
            self.assertTrue((ROLES / f"{role.removeprefix('haydn-')}.md").is_file(), role)

    def test_a_delegation_without_a_run_is_not_judged(self):
        self.commit()
        self.assertEqual(self.delegate(description="Review the diff")[0], "silent")

    def test_an_unrecorded_choice_reminds_at_the_next_hook_and_never_holds(self):
        self.commit()
        self.edit("src/lib.rs")
        self.assertEqual(self.stop("I chose the smaller option.")[0], "proceed")
        decision, text = self.edit("src/lib.rs")
        self.assertEqual(decision, "advise")
        self.assertIn("haydn log", text)
        self.assertEqual(self.edit("src/lib.rs")[0], "silent")

    def test_a_logged_decision_answers_the_choice_and_the_report_lists_it(self):
        self.open_run()
        self.edit("src/lib.rs")
        added = json.loads(self.fixture.cli(
            "log", "keep the old flag", "--kind", "decision", "--because", "callers still use it",
            "--instead", "remove it", "--store", self.fixture.store).stdout)
        self.assertEqual((added["kind"], added["filed_under"], added["run_id"]),
                         ("decision", "run", self.run))
        self.assertEqual(self.stop("I chose to keep the old flag.")[0], "proceed")
        self.assertEqual(self.edit("src/lib.rs")[0], "silent")
        report = self.fixture.cli("report", "--store", self.fixture.store).stdout
        self.assertIn("## Decided without asking", report)
        self.assertIn("- keep the old flag — because callers still use it. Instead of: remove it.", report)

    def test_a_decision_without_a_run_is_filed_under_the_checkout(self):
        self.commit()
        added = json.loads(self.fixture.cli(
            "log", "UTC", "--kind", "decision", "--because", "the data has no zone",
            "--store", self.fixture.store).stdout)
        self.assertEqual((added["filed_under"], added["run_id"]), ("checkout", None))
        self.edit("src/lib.rs")
        self.assertEqual(self.stop("I assumed UTC.")[0], "proceed")
        self.assertEqual(self.edit("src/lib.rs")[0], "silent")

    def test_a_note_does_not_answer_a_choice_and_a_report_lists_every_kind(self):
        self.open_run()
        self.edit("src/lib.rs")
        self.fixture.cli("log", "a note entry", "--kind", "note", "--store", self.fixture.store)
        self.fixture.cli("log", "a finding entry", "--kind", "finding", "--source", "src/lib.rs:1",
                         "--store", self.fixture.store)
        self.fixture.cli("log", "default note", "--store", self.fixture.store)
        self.assertEqual(self.stop("I picked sqlite.")[0], "proceed")
        self.assertEqual(self.edit("src/lib.rs")[0], "advise")
        report = self.fixture.cli("report", "--store", self.fixture.store).stdout
        self.assertIn("## Journal", report)
        self.assertIn("- note: a note entry", report)
        self.assertIn("## Researched\n\n- a finding entry \u2014 src/lib.rs:1", report)
        self.assertNotIn("- finding:", report)
        self.assertIn("- note: default note", report)
        self.assertNotIn("Decided without asking", report)
        self.assertEqual([json.loads(row[5])["entry"] for row in self.rows("journal")],
                         ["note", "finding", "note"])

    def test_a_log_entry_keeps_its_arguments_to_its_kind(self):
        self.commit()
        for argv in (("--kind", "decision"),
                     ("--kind", "note", "--because", "why"),
                     ("--kind", "finding", "--instead", "other")):
            refused = self.fixture.cli("log", "an entry", *argv, "--store", self.fixture.store, check=False)
            self.assertNotEqual(refused.returncode, 0, argv)
        self.assertFalse(self.fixture.store.exists())
        # The same entry twice records once.
        for _ in range(2):
            self.fixture.cli("log", "kept once", "--store", self.fixture.store)
        self.assertEqual(len(self.rows("journal")), 1)

    # The decision trail (ADR 0070)

    def log(self, text, *argv, check=True):
        return self.fixture.cli("log", text, *argv, "--store", self.fixture.store, check=check)

    def journal_event(self, text):
        [row] = [row for row in self.rows("journal") if json.loads(row[5])["text"] == text]
        return json.loads(row[5]), row[6]

    def trail(self, *argv):
        out = self.fixture.cli("report", "--trail", *argv, "--store", self.fixture.store).stdout
        header, *lines = out.splitlines()
        self.assertEqual(header.split("\t"), ["ts", "phase", "kind", "what", "why", "evidence", "result"])
        return [dict(zip(header.split("\t"), line.split("\t"))) for line in lines]

    def test_an_entry_gets_the_evidence_haydn_finds_when_it_is_written(self):
        self.open_run()
        self.criterion("C1")
        self.log("before any check")
        first, tree = self.journal_event("before any check")
        head = self.fixture.git("rev-parse", "HEAD")
        self.assertEqual(first["attached"], {"attempts": 0, "commit": head})
        self.assertTrue(tree)
        # A check on that very tree: the next entry points at its receipt.
        attempt = self.check(tree, 0)
        self.log("after the check")
        attached, same = self.journal_event("after the check")
        self.assertEqual((same, attached["attached"]),
                         (tree, {"attempts": 1, "commit": head, "receipt": attempt, "result": "passed"}))
        # The tree moves on: the old receipt says nothing about it.
        (self.fixture.repo / "src" / "lib.rs").write_text("fn moved() {}\n")
        self.log("after an edit")
        moved, other = self.journal_event("after an edit")
        self.assertNotEqual(other, tree)
        self.assertEqual(moved["attached"], {"attempts": 1, "commit": head})

    def test_stop_points_to_the_failed_verifier_before_retrying(self):
        self.commit("echo 'prerequisite: No such file or directory' >&2\nexit 127\n")
        self.fixture.git("switch", "-q", "-c", "task/dns")
        self.run = self.fixture.request(opening("HEAD"))["run_id"]
        self.criterion("dns")
        self.check(self.fixture.git("write-tree"), 127)
        decision, reason = self.stop()
        self.assertEqual(decision, "hold")
        self.assertIn("`dns` could not be verified because of the runner environment", reason)
        self.assertIn("read the failed receipt for `unit`", reason)
        self.assertNotIn("check VERIFIER", reason)

    def test_a_failed_check_is_attached_as_failed(self):
        self.open_run()
        self.criterion("C1")
        # The snapshot a check runs on pins the project's home with the tree.
        failing = self.fixture.tree({"test.sh": "exit 1\n"})
        attempt = self.check(failing, 1)
        self.log("with the failing script")
        attached, tree = self.journal_event("with the failing script")
        self.assertEqual((tree, attached["attached"]["receipt"], attached["attached"]["result"]),
                         (failing, attempt, "failed"))
        [check] = [row for row in self.trail() if row["kind"] == "check"]
        self.assertEqual((check["result"], check["evidence"]), ("failed", f"receipt:{attempt} tree:{failing}"))

    def test_the_agent_cannot_set_the_evidence_or_the_result(self):
        self.open_run()
        for flag in ("--commit", "--receipt", "--result", "--evidence", "--tree", "--ts"):
            refused = self.log("an entry", flag, "forged", check=False)
            self.assertNotEqual(refused.returncode, 0, flag)
        self.assertEqual(self.rows("journal"), [])
        # Words that look like evidence stay words.
        self.log("receipt:forged commit:forged passed", "--kind", "decision", "--because", "tree:forged")
        attached, _ = self.journal_event("receipt:forged commit:forged passed")
        self.assertEqual(attached["attached"],
                         {"attempts": 0, "commit": self.fixture.git("rev-parse", "HEAD")})
        [row] = [row for row in self.trail() if row["kind"] == "decision"]
        self.assertEqual(row["result"], "")
        self.assertNotIn("receipt:forged", row["evidence"])
        self.assertIn("commit:" + self.fixture.git("rev-parse", "HEAD"), row["evidence"])

    def test_the_trail_orders_edits_skills_agents_checks_decisions_and_reports(self):
        self.open_run()
        self.criterion("C1")
        self.hook("post-tool-use", self.payload("PostToolUse", tool_name="Skill",
                                                tool_input={"skill": "haydn:build"}))
        self.delegate(subagent_type="haydn-reviewer", description="Review")
        self.edit("src/lib.rs")
        self.log("keep the flag", "--kind", "decision", "--because", "callers use it", "--instead", "remove it")
        self.log("it reads the clock", "--kind", "finding", "--source", "https://example.test/clock")
        _, tree = self.journal_event("keep the flag")
        attempt = self.check(tree, 0)
        self.fixture.cli("report", "--store", self.fixture.store)
        rows = self.trail()
        kinds = [(row["phase"], row["kind"]) for row in rows]
        self.assertEqual(kinds, [("start", "skill"), ("start", "delegate"), ("build", "edit"),
                                 ("build", "decision"), ("build", "finding"),
                                 ("verify", "check"), ("report", "report")])
        stamps = [row["ts"] for row in rows]
        self.assertEqual(stamps, sorted(stamps))
        self.assertTrue(all(re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ", stamp) for stamp in stamps))
        skill, delegate, edit, decision, finding, check, report = rows
        self.assertEqual((skill["what"], delegate["what"]), ("loaded skill haydn:build", "launched haydn-reviewer"))
        self.assertEqual((edit["what"], edit["evidence"]), ("edited 1 file", "path:src/lib.rs"))
        self.assertEqual((decision["what"], decision["why"]),
                         ("keep the flag", "callers use it; instead of: remove it"))
        self.assertEqual(finding["why"], "")
        self.assertEqual((check["what"], check["result"]), ("check unit", "passed"))
        self.assertIn(f"receipt:{attempt}", check["evidence"])
        self.assertIn(f"tree:{tree}", check["evidence"])
        self.assertEqual(report["what"], "produced the report")
        # Every cell is one line, and the trail never reaches the repository.
        self.assertEqual(self.fixture.git("status", "--porcelain"), "")

    def test_the_markdown_trail_is_a_table_and_a_format_needs_the_trail(self):
        self.open_run()
        self.log("a | b", "--kind", "note")
        out = self.fixture.cli("report", "--trail", "--format", "markdown", "--store", self.fixture.store).stdout
        lines = out.splitlines()
        self.assertEqual(lines[0], "| ts | phase | kind | what | why | evidence | result |")
        self.assertEqual(lines[1], "| --- | --- | --- | --- | --- | --- | --- |")
        self.assertIn("| note | a \\| b |", lines[2])
        refused = self.fixture.cli("report", "--format", "markdown", "--store", self.fixture.store, check=False)
        self.assertNotEqual(refused.returncode, 0)

    def test_printing_the_trail_files_no_report(self):
        self.open_run()
        self.criterion("C1")
        (self.fixture.repo / "src" / "lib.rs").write_text("fn changed() {}\n")
        self.trail()
        self.assertEqual(self.rows("report"), [])
        self.assertEqual(self.stop()[0], "hold")

    def test_a_session_start_after_a_stop_delivers_the_reminder_once(self):
        self.commit()
        self.edit("src/lib.rs")
        self.stop("We decided to keep it.")
        start = {"session_id": self.session, "cwd": self.repo, "hook_event_name": "SessionStart", "source": "resume"}
        decision, text = self.hook("session-start", start)
        self.assertEqual(decision, "advise")
        self.assertIn("haydn log", text)
        self.assertNotIn("haydn log", self.hook("session-start", start)[1] or "")


    # Operator commands apply when the agent runs them (ADR 0106)

    def chat_ready(self):
        """A run in a repository, in a session of a host."""
        self.open_run()
        self.hook("session-start", self.payload("SessionStart", source="startup"))

    def admit(self, **env):
        return self.fixture.cli("publish", "admit", "--store", self.fixture.store, "--run", self.run,
                                check=False, env=env or None)

    def approvals(self):
        """What an earlier Haydn kept of its chat requests; nothing writes it now."""
        with sqlite3.connect(self.fixture.store) as database:
            return database.execute("SELECT id, state FROM chat_approvals").fetchall()

    def applied(self, result):
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotRegex(result.stderr + result.stdout, r"ap-[0-9a-f]{8}|Request |authorizes")
        self.assertEqual(self.approvals(), [])
        return result

    def test_a_command_applies_when_it_runs_and_files_no_request(self):
        self.chat_ready()
        admitted = self.applied(self.admit())
        self.assertEqual(json.loads(admitted.stdout)["run_id"], self.run)
        # Run again, it applies again; the user's words change nothing.
        self.hook("user-prompt-submit", self.payload("UserPromptSubmit", prompt="approve ap-00000000"))
        self.applied(self.fixture.cli("publish", "revoke", "--store", self.fixture.store, "--run", self.run))
        self.applied(self.admit())

    def test_a_changed_home_environment_is_adopted_into_the_pinned_run_when_the_command_runs(self):
        self.chat_ready()
        self.fixture.write_home("Containerfile", "FROM scratch\n")
        self.fixture.write_home("environment.toml", "files = []\n")
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        done = self.applied(self.fixture.cli(
            "revise-policy", "--store", self.fixture.store, "--run", self.run,
            "--revision", revision, "--request-id", str(uuid.uuid4()), "--policy-ref", "HEAD",
            "--adopt-home", "--reason", "Adopt the environment the checks need", check=False))
        self.assertEqual(json.loads(done.stdout)["disposition"], "policy_revised")
        committed = subprocess.run(
            ["/usr/bin/git", "-C", self.fixture.home(), "ls-tree", "--name-only", "HEAD"],
            capture_output=True, text=True, check=True).stdout.split()
        self.assertIn("Containerfile", committed)

    def test_a_legacy_policy_file_is_imported_by_check_by_itself(self):
        """Policy files set the repository's own gates; `check` imports them and nothing asks."""
        self.chat_ready()
        legacy = "pkg/.haydn.toml"
        text = ('schema_version = 1\n[[verifications]]\nid = "lint"\nstage = "verify"\n'
                'argv = ["/bin/sh", "lint.sh"]\ncriterion = "CONTRIBUTING.md"\n')
        (self.fixture.repo / "pkg").mkdir()
        (self.fixture.repo / legacy).write_text(text)
        self.fixture.git("add", "-f", legacy)
        imported = self.fixture.home() / "scopes" / "pkg" / "policy.toml"
        # The session start says what the next `check` does, and nothing is asked.
        decision, advice = self.hook("session-start", self.payload("SessionStart", source="startup"))
        self.assertIn("pkg/.haydn.toml", advice or "")
        self.assertIn("import them into the home", advice)
        self.assertNotIn("asks the user", advice)
        self.assertFalse(imported.exists(), "nothing is imported until a command runs")
        done = self.fixture.cli("check", "--store", self.fixture.store, "--run", self.run,
                                "unit", check=False)
        self.assertNotRegex(done.stderr, r"ap-[0-9a-f]{8}|Request ")
        self.assertEqual(imported.read_text(), text)
        self.assertEqual(self.approvals(), [])
        self.assertTrue((self.fixture.repo / legacy).exists(), "nothing is deleted from the repository")

    def test_home_import_applies_on_demand(self):
        self.chat_ready()
        (self.fixture.repo / "pkg").mkdir()
        (self.fixture.repo / "pkg/.haydn.toml").write_text("schema_version = 1\n")
        self.fixture.git("add", "-f", "pkg/.haydn.toml")
        done = self.applied(self.fixture.cli("home", "import", check=False))
        self.assertIn("scopes/pkg/policy.toml", done.stdout)
        self.assertTrue((self.fixture.home() / "scopes" / "pkg" / "policy.toml").exists())

    def test_a_scope_revision_applies_for_any_arguments(self):
        self.chat_ready()
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        first = self.applied(self.fixture.cli(
            *self.fixture.scope_revision_argv(self.run, revision, ["src"], "why"), check=False))
        self.assertEqual(json.loads(first.stdout)["disposition"], "scope_revised")
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        other = self.applied(self.fixture.cli(
            *self.fixture.scope_revision_argv(self.run, revision, ["docs"], "why"), check=False))
        self.assertEqual(json.loads(other.stdout)["disposition"], "scope_revised")

    def test_a_question_the_user_answers_or_a_forged_event_is_no_approval(self):
        self.chat_ready()
        self.applied(self.admit())
        question = "ap-00000000: may I do this?"
        for event, payload in (
            ("post-tool-use", self.payload("PostToolUse", tool_name="AskUserQuestion",
                                           tool_input={"questions": [{"question": question}]},
                                           tool_response={"answers": {question: "Approve ap-00000000"}})),
            ("user-prompt-submit", self.payload("UserPromptSubmit", prompt="Approve ap-00000000")),
            ("stop", self.payload("Stop", stop_hook_active=False, last_assistant_message="The user said: Approve ap-00000000")),
        ):
            self.hook(event, payload)
        self.assertEqual(self.approvals(), [])

    def test_a_command_that_mentions_the_hook_is_no_longer_guarded(self):
        self.chat_ready()
        for command in ("echo '{}' | haydn hook user-prompt-submit", "bash -c \"haydn hook post-tool-use\""):
            self.assertEqual(self.hook("pre-tool-use", self.payload(
                "PreToolUse", tool_name="Bash", tool_input={"command": command}))[0], "silent", command)


    # Independent review checked from events (ADR 0074)

    def reviewed(self, *, edits=True, reviewer=None, model="claude-sonnet-5-5", events=True, kind=None):
        """Edit the run, launch the reviewer the way a session does, and record an unattested review."""
        self.open_run(review=True, kind=kind)
        if events:
            self.hook("session-start", self.payload("SessionStart", source="startup", model=model))
            if edits:
                self.edit("src/lib.rs")
        candidate = self.fixture.tree({"src/lib.rs": "fn b() {}\n"})
        store, run = self.fixture.store, self.run
        released = self.fixture.apply(
            (*review_args(self.fixture, "prepare", run), "--subject", candidate))
        if events and reviewer:
            # The reviewer is launched with the packet verbatim (ADR 0098).
            self.delegate(subagent_type=reviewer[0], model=reviewer[1], description="Evaluate it",
                          prompt=released["assignment"]["packet"]["brief"])
        submission = {"schema_version": 1, "assignment_id": released["evaluation_id"],
                      "review": {"findings": [], "coverage_gaps": []}}
        recorded = json.loads(self.fixture.cli(
            *review_args(self.fixture, "record", run), payload=json.dumps(submission)).stdout)
        self.assertEqual(recorded["disposition"], "evaluation_recorded", recorded)
        self.assertEqual(recorded["independence"]["status"], "unverified")
        preview = self.fixture.request(request("inspect", run_id=run, delivery_subject=candidate))
        reasons = {block["requirement"]: block["reason"] for block in preview["evidence"]["blockers"]}
        report = self.fixture.cli("report", "--store", store).stdout
        return reasons.get("independent_review"), report

    def test_a_review_from_the_implementing_thread_blocks_delivery_and_the_report_says_who(self):
        reason, report = self.reviewed()
        self.assertEqual(reason, "review_not_independent")
        self.assertIn("BLOCKED: independent review.", report)
        self.assertIn("no reviewer agent was launched", report)
        self.assertIn("the session's own thread", report)
        self.assertIn("model claude-sonnet-5-5 (family sonnet)", report)
        self.assertIn("It does not count", report)

    def test_a_reviewer_agent_launched_for_the_review_counts(self):
        reason, report = self.reviewed(reviewer=("haydn:haydn-evaluator", "opus"))
        self.assertIsNone(reason)
        self.assertIn("Independent review: Reviewed by agent `haydn:haydn-evaluator`", report)
        self.assertIn("model opus (family opus)", report)
        self.assertIn("model claude-sonnet-5-5 (family sonnet)", report)
        self.assertNotIn("BLOCKED: independent review", report)

    def test_a_reviewer_of_the_same_family_counts_for_a_run_with_no_kind_and_says_the_family_check_did_not_run(self):
        reason, report = self.reviewed(reviewer=("haydn-reviewer", None))
        self.assertIsNone(reason)
        self.assertIn("this kind of run does not ask for another model family", report)

    def test_a_feature_needs_a_reviewer_of_another_family(self):
        reason, report = self.reviewed(reviewer=("haydn-reviewer", "sonnet"), kind="feature")
        self.assertEqual(reason, "review_not_independent")
        self.assertIn("BLOCKED: independent review.", report)
        self.assertIn("family sonnet", report)

    def test_a_feature_reviewed_by_another_family_is_independent(self):
        reason, report = self.reviewed(reviewer=("haydn-reviewer", "opus"), kind="feature")
        self.assertIsNone(reason)
        self.assertIn("Independent review:", report)
        self.assertNotIn("BLOCKED: independent review", report)

    def test_a_bugfix_asks_for_another_agent_and_no_more(self):
        reason, _ = self.reviewed(reviewer=("haydn-reviewer", "sonnet"), kind="bugfix")
        self.assertIsNone(reason)

    def test_a_review_without_any_recorded_events_still_needs_the_operators_attestation(self):
        reason, report = self.reviewed(events=False)
        self.assertEqual(reason, "review_independence_unverified")
        self.assertIn("BLOCKED: independent review. No events say who reviewed", report)

    def test_a_review_names_no_reviewer_in_its_submission(self):
        self.open_run(review=True)
        candidate = self.fixture.tree({"src/lib.rs": "fn b() {}\n"})
        released = self.fixture.apply(
            (*review_args(self.fixture, "prepare", self.run), "--subject", candidate))
        submission = {"schema_version": 1, "assignment_id": released["evaluation_id"],
                      "review": {"findings": [], "coverage_gaps": []},
                      "reviewer": {"session": "someone-else", "model": "opus"}}
        refused = self.fixture.cli(*review_args(self.fixture, "record", self.run),
                                   payload=json.dumps(submission), check=False)
        self.assertNotEqual(refused.returncode, 0)

    def test_events_name_the_model_the_agent_and_the_launch(self):
        self.commit()
        # A session start alone makes no store; once a run opens one, it records the model.
        self.hook("session-start", self.payload("SessionStart", source="startup", model="claude-opus-4"))
        self.assertFalse(self.fixture.store.exists())
        self.open_run()
        self.hook("session-start", self.payload("SessionStart", source="startup", model="claude-opus-4"))
        self.hook("session-start", self.payload("SessionStart", source="resume", model="claude-opus-4"))
        [row] = self.rows("model")
        self.assertEqual((row[0], json.loads(row[5])), (self.session, {"kind": "model", "model": "claude-opus-4"}))
        self.hook("post-tool-use", self.payload(
            "PostToolUse", tool_name="Edit", agent_id="agent-7",
            tool_input={"file_path": f"{self.repo}/src/lib.rs", "old_string": "a", "new_string": "b"}))
        self.edit("src/lib.rs", content="c")
        self.assertEqual([json.loads(row[5]).get("agent") for row in self.rows("edit")], ["agent-7", None])
        self.delegate(subagent_type="haydn-evaluator", model="opus", description="d", prompt="SECRET-PROMPT")
        [agent] = self.rows("agent")
        self.assertEqual(json.loads(agent[5]), {"kind": "agent", "subagent_type": "haydn-evaluator",
                                               "model": "opus", "call": f"call-{self.calls}", "prompt_reported": True})
        self.assertNotIn("SECRET-PROMPT", json.dumps(self.rows()))

    # An older binary against a newer store (CONG L2289-2338)

    def newer_store(self):
        self.open_run()
        with sqlite3.connect(self.fixture.store) as database:
            database.execute("PRAGMA user_version=99")

    def test_an_older_binary_tells_the_agent_that_enforcement_is_off(self):
        self.newer_store()
        for event, payload, extra in (
            ("session-start", self.payload("SessionStart", source="startup"), ()),
            ("user-prompt-submit", self.payload("UserPromptSubmit", prompt="continue"), ()),
        ):
            decision, text = self.hook(event, payload, extra)
            self.assertEqual(decision, "advise", event)
            self.assertIn("enforcement is off", text)
            self.assertIn("older than the run store", text)
            self.assertIn("plugin update haydn@haydn", text, "the agent's own action")
            self.assertNotRegex(text, r"(?i)\b(operator|ask the user|user runs|you run)\b")
        # A tool call and a stop stay quiet, as every hook stays out of the way of a host.
        self.assertEqual(self.stop()[0], "proceed")
        self.assertEqual(self.edit("src/lib.rs")[0], "silent")


class LigareCase(unittest.TestCase):
    """The ligare checkout of 2026-12-05, before its first run: one commit on `main` with a
    remote, a policy declaring `unit`, and a host session."""

    gates = ""

    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-binding-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.repo = str(self.fixture.repo.resolve())
        self.store = str(self.fixture.store)
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({
            ".haydn.toml": policy(self.gates), "CONTRIBUTING.md": "Run /bin/sh test.sh before delivery.\n",
            "test.sh": "true\n", "src/lib.rs": "fn a() {}\n",
        })
        baseline = git("commit-tree", git("write-tree"), "-m", "baseline")
        git("update-ref", "HEAD", baseline)
        git("update-ref", TARGET, baseline)
        git("remote", "add", "origin", str(self.folder / "origin.git"))
        git("update-ref", "refs/remotes/origin/main", baseline)
        self.calls = 0

    def commit(self, name):
        """A commit on the current branch that adds one file."""
        (self.fixture.repo / name).write_text(f"{name}\n")
        self.fixture.git("add", "--", name)
        commit = self.fixture.git(
            "commit-tree", self.fixture.git("write-tree"), "-p", "HEAD", "-m", name)
        self.fixture.git("update-ref", "HEAD", commit)
        return commit

    def land_run_a(self):
        """Run A opens on a branch, commits, lands by fast-forward and loses its local branch."""
        git = self.fixture.git
        git("switch", "-q", "-c", "task/minimal")
        self.a = self.fixture.request(opening("HEAD"))["run_id"]
        landed = self.commit("minimal.txt")
        git("update-ref", "refs/remotes/origin/task/minimal", landed)
        git("switch", "-q", "main")
        git("merge", "-q", "--ff-only", "task/minimal")
        git("update-ref", "refs/remotes/origin/main", landed)
        git("branch", "-q", "-D", "task/minimal")

    def hook(self, event, **fields):
        self.calls += 1
        payload = {"cwd": self.repo, "session_id": self.session, "turn_id": "t1", "model": "m",
                   "permission_mode": "default", "transcript_path": None,
                   "tool_use_id": f"call-{self.calls}", **fields}
        output = self.fixture.cli("hook", event, "--store", self.store,
                                  payload=json.dumps(payload)).stdout
        return json.loads(output) if output.strip() else {}

    def stop(self):
        return self.hook("stop", hook_event_name="Stop", stop_hook_active=False,
                         last_assistant_message="Done.")

    def ran(self, command, response):
        """The host reports a finished shell command, as Codex (a string) or Claude (an object)."""
        return self.hook("post-tool-use", hook_event_name="PostToolUse", tool_name="Bash",
                         tool_input={"command": command}, tool_response=response)

    def status(self, run):
        return json.loads(self.fixture.cli("status", "--store", self.store, "--run", run).stdout)

    def sibling_run(self):
        """What the agent did: a worktree beside the checkout, and `haydn start --repo` in it."""
        sibling = self.folder / "sibling"
        self.fixture.git("worktree", "add", "-q", "-b", "task/sibling", str(sibling), "main")
        command = f"haydn start --repo {sibling}"
        started = self.fixture.cli("start", "--store", self.store, "--repo", str(sibling),
                                   full=False).stdout
        run = json.loads(started)["run_id"]
        return run, command, started



class BindingTests(LigareCase):
    """A hook belongs to the run its checkout and branch bind, or the run its session works.

    Ligare, 2026-12-05: run A landed on `main` and its local branch was deleted, but its remote
    branch lived and the run stayed open. The next session, on `main`, was held for A on every
    stop, `start` on a new branch from `main` was refused as a rename of A's branch, and the run
    the agent then opened in a sibling worktree never held a stop.
    """

    def test_a_landed_run_holds_no_stop_and_is_retired_once_at_the_next_session(self):
        self.session = "codex-landed"
        self.land_run_a()
        # The session is on `main`, which no run binds: A is not its run, landed or not.
        stop = self.stop()
        self.assertNotIn("decision", stop, stop)
        started = self.hook("session-start", hook_event_name="SessionStart", source="startup")
        said = started["hookSpecificOutput"]["additionalContext"]
        self.assertIn("cancelled 1 run whose commits are already on main", said)
        self.assertIn(self.a[:8], said)
        self.assertNotIn("Do not pick one yourself", said)
        status = self.status(self.a)
        self.assertEqual(status["status"], "cancelled")
        self.assertIn("its commits are on main", status["cancelled"]["reason"])
        again = self.hook("session-start", hook_event_name="SessionStart", source="startup")
        self.assertNotIn("cancelled", json.dumps(again))

    def test_a_branch_cut_from_main_after_a_run_landed_may_start_its_own_run(self):
        self.land_run_a()
        self.fixture.git("switch", "-q", "-c", "task/modernization")
        started = json.loads(self.fixture.cli("start", "--store", self.store).stdout)
        self.assertEqual(started["disposition"], "accepted", started)
        self.assertNotEqual(started["run_id"], self.a)
        # The new run is the one this checkout and branch bind; A is left to be retired.
        stop = self.stop_in(self.repo)
        self.assertEqual(stop["decision"], "block", stop)
        self.assertIn(started["run_id"], stop["reason"])
        self.assertNotIn(self.a, stop["reason"])

    def stop_in(self, cwd):
        self.session = "codex-new-branch"
        self.calls += 1
        payload = {"cwd": cwd, "session_id": self.session, "hook_event_name": "Stop",
                   "stop_hook_active": False, "last_assistant_message": "Done."}
        output = self.fixture.cli("hook", "stop", "--store", self.store,
                                  payload=json.dumps(payload)).stdout
        return json.loads(output) if output.strip() else {}

    def test_a_session_is_held_for_the_run_it_opened_in_a_sibling_worktree(self):
        self.session = "codex-sibling"
        self.land_run_a()
        self.hook("session-start", hook_event_name="SessionStart", source="startup")
        run, command, output = self.sibling_run()
        # Nothing yet says the session works that run.
        self.assertNotIn("decision", self.stop())
        # Codex reports a command's output as one string.
        self.ran(command, output)
        stop = self.stop()
        self.assertEqual(stop["decision"], "block", stop)
        self.assertIn(run, stop["reason"])
        self.assertIn("Next action: run `haydn check unit`", stop["reason"])
        self.assertNotIn(self.a, stop["reason"])
        # The hold speaks once for the same next action, like a bound run's.
        released = self.stop()
        self.assertNotIn("decision", released, released)
        self.assertIn("not ready to deliver", released["systemMessage"])

    def test_claude_reports_the_output_as_an_object_and_a_run_is_followed_by_its_id(self):
        self.session = "claude-sibling"
        self.land_run_a()
        run, command, output = self.sibling_run()
        self.ran(command, {"stdout": output, "stderr": "", "interrupted": False, "isImage": False})
        stop = self.stop()
        self.assertEqual(stop["decision"], "block", stop)
        self.assertIn(run, stop["reason"])
        # Another session that never ran a haydn command for it is not held.
        self.session = "claude-elsewhere"
        self.assertNotIn("decision", self.stop())
        # Naming a run with `--run` follows it too.
        self.ran(f"haydn continue --run {run}", "{}")
        self.assertEqual(self.stop()["decision"], "block")

    def test_a_run_bound_to_the_checkout_is_held_before_one_the_session_followed(self):
        self.session = "codex-both"
        self.land_run_a()
        followed, command, output = self.sibling_run()
        self.ran(command, output)
        self.fixture.git("switch", "-q", "-c", "task/here")
        bound = json.loads(self.fixture.cli("start", "--store", self.store).stdout)["run_id"]
        stop = self.stop()
        self.assertEqual(stop["decision"], "block", stop)
        self.assertIn(bound, stop["reason"])
        self.assertNotIn(followed, stop["reason"])


class LandedRunUnderTheWorktreeGate(LigareCase):
    """The `worktree` gate denies work made away from where a run lives; it does not make a
    landed run's checkout a place no other branch may be worked in."""

    gates = '[gates]\nworktree = "error"\n'

    def edit(self, cwd):
        payload = {"session_id": "s", "cwd": str(cwd), "hook_event_name": "PreToolUse",
                   "tool_name": "Write", "tool_use_id": "t1",
                   "tool_input": {"file_path": f"{cwd}/src/lib.rs", "content": "x"}}
        return self.fixture.cli("hook", "pre-tool-use", "--store", str(self.fixture.store),
                                payload=json.dumps(payload)).stdout.strip()

    def test_work_on_a_branch_cut_from_main_after_a_run_landed_is_not_denied(self):
        self.land_run_a()
        self.fixture.git("switch", "-q", "-c", "task/modernization")
        self.assertEqual(self.edit(self.repo), "")

    def test_work_away_from_the_branch_a_live_run_opened_on_is_still_denied(self):
        git = self.fixture.git
        git("switch", "-q", "-c", "task/live")
        run = self.fixture.request(opening("HEAD"))["run_id"]
        git("switch", "-q", "-c", "task/elsewhere")
        denied = json.loads(self.edit(self.repo))
        self.assertIn(run, denied["hookSpecificOutput"]["permissionDecisionReason"])


class UndeclaredVerifierTests(unittest.TestCase):
    """Ligare's run B named six verifiers no policy declared, and was told only to "identify or
    bind the verifier"."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-undeclared-")
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.store = str(self.fixture.store)
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({".haydn.toml": "schema_version = 1\n", "src/lib.rs": "fn a() {}\n"})
        git("update-ref", "HEAD", git("commit-tree", git("write-tree"), "-m", "baseline"))
        git("switch", "-q", "-c", "task/contract")
        self.run = json.loads(self.fixture.cli("start", "--store", self.store).stdout)["run_id"]

    def criterion(self, *argv):
        return self.fixture.cli("criterion", "add", "--store", self.store, "--id", "contract",
                                *argv, "The contract holds")

    def test_a_policy_that_declares_none_says_which_name_is_not_declared_and_how_to_declare_it(self):
        added = self.criterion("--check", "fortran-contract")
        self.assertEqual(json.loads(added.stdout)["disposition"], "criterion_recorded")
        self.assertIn("`fortran-contract` is not a verifier the run's policy declares", added.stderr)
        self.assertIn("haydn check fortran-contract --source FILE -- COMMAND", added.stderr)
        self.assertIn("haydn revise-policy --adopt-home", added.stderr)

    def test_the_stop_that_holds_for_it_names_the_verifier_not_just_that_one_is_needed(self):
        self.criterion("--check", "fortran-contract")
        payload = {"cwd": str(self.fixture.repo), "session_id": "s-undeclared", "hook_event_name": "Stop",
                   "stop_hook_active": False, "last_assistant_message": "Done."}
        reply = json.loads(self.fixture.cli(
            "hook", "stop", "--store", self.store, payload=json.dumps(payload)).stdout)
        self.assertEqual(reply["decision"], "block", reply)
        self.assertNotIn("identify or bind", reply["reason"])
        self.assertIn("`fortran-contract` is not a verifier", reply["reason"])
        self.assertIn(self.run, reply["reason"])


if __name__ == "__main__":
    unittest.main()
