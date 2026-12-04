"""Enforce, don't narrate (ADR 0094): agent-facing text, scoped to a run.

A scripted repository and run. The project's agent-text globs are confirmed
in the chat, as an operator action is (ADR 0083); the hook events are the
host's own payloads. The checks run as host processes, so no container is
needed.
"""

import json
import os
from pathlib import Path
import re
import sqlite3
import subprocess
import tempfile
import unittest
import uuid

from conformance import Fixture, request

TARGET = "refs/haydn-test/target"

POLICY = (
    "schema_version = 1\n"
    f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = []\nindependent_review = false\n'
    '[verification]\nisolation = "process"\n'
    '[[verifications]]\nid = "lint"\nstage = "verify"\n'
    'argv = ["/bin/sh", "lint.sh"]\ncriterion = "CONTRIBUTING.md"\n'
)
# The check that replaces the rule "use tabs": it fails when app.txt has a leading space.
LINT = 'if grep -q "^ " src/app.txt; then echo "indented with spaces"; exit 1; fi\n'
AGENTS = (
    "# Agents\n"
    "Indent src/app.txt with tabs.\n"
    "The app lives in src/app.txt.\n"
    "Prefer small steps.\n"
)
FILES = {
    ".haydn.toml": POLICY,
    "CONTRIBUTING.md": "Run lint.sh before delivery.\n",
    "lint.sh": LINT,
    "AGENTS.md": AGENTS,
    "docs/guide.md": "See src/app.txt for the format.\n",
    "docs/read.md": "A page nobody edits.\n",
    "docs/unrelated.md": "Nothing here touches any path.\n",
    "src/app.txt": "one\n",
    "src/other.txt": "two\n",
}
GLOBS = ("AGENTS.md", "docs/**")


class TextCase(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-text-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.repo = str(self.fixture.repo.resolve())
        self.session = "session-" + uuid.uuid4().hex[:8]
        self.calls = 0
        config = self.folder / "config" / "haydn" / "config.toml"
        config.parent.mkdir(parents=True)
        config.write_text('[automation]\napproval = "automatic"\ndelivery = "manual"\n')
        # No container client on the path: the verifier runs as a host process.
        self.env = {"XDG_CONFIG_HOME": str(self.folder / "config"), "PATH": "/usr/bin:/bin"}
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree(FILES)
        commit = git("commit-tree", git("write-tree"), "-m", "baseline")
        git("update-ref", "HEAD", commit)
        git("update-ref", TARGET, commit)
        git("switch", "-q", "-c", "task/text")
        self.status_before = git("status", "--porcelain")
        self.run = self.json("start")["run_id"]

    def cli(self, *argv, payload=None, check=True):
        done = self.fixture.cli(
            *argv, payload=payload, check=False, env=self.env)
        if check and done.returncode:
            self.fail(f"{argv[:3]} exited {done.returncode}: {done.stderr}\n{done.stdout[:2000]}")
        return done

    def json(self, *argv):
        return json.loads(self.cli(*argv, "--store", self.fixture.store).stdout)

    def text(self, *argv, check=True):
        return self.cli("text", *argv, "--store", self.fixture.store, check=check)

    def hook(self, event, payload, *extra):
        done = self.cli("hook", event, "--store", self.fixture.store, *extra,
                        payload=json.dumps(payload))
        if not done.stdout.strip():
            return "silent", None
        reply = json.loads(done.stdout)
        if reply.get("decision") == "block":
            return "hold", reply["reason"]
        if reply == {"continue": True}:
            return "proceed", None
        self.assertNotEqual(reply["hookSpecificOutput"].get("permissionDecision"), "deny")
        return "advise", reply["hookSpecificOutput"]["additionalContext"]

    def payload(self, name, **fields):
        self.calls += 1
        return {"session_id": self.session, "cwd": self.repo, "hook_event_name": name,
                "tool_use_id": f"call-{self.calls}", **fields}

    def start_session(self, *extra):
        return self.hook("session-start", self.payload("SessionStart", source="startup"),
                         "--answers", *extra)

    def read(self, path):
        return self.hook("post-tool-use", self.payload(
            "PostToolUse", tool_name="Read", tool_input={"file_path": f"{self.repo}/{path}"},
            tool_response={"file": {"content": "NEVER-RECORDED-CONTENT"}}))

    def edit_event(self, path):
        return self.hook("post-tool-use", self.payload(
            "PostToolUse", tool_name="Edit",
            tool_input={"file_path": f"{self.repo}/{path}", "old_string": "a", "new_string": "b"}))

    def events(self, kind):
        with sqlite3.connect(self.fixture.store) as database:
            return [json.loads(row[0]) for row in database.execute(
                "SELECT detail FROM session_events WHERE kind=? ORDER BY seq", (kind,))]

    def approve(self, run_command):
        """Run an operator command in the chat: it asks, the user answers, it runs."""
        asked = run_command()
        self.assertNotEqual(asked.returncode, 0, asked.stdout)
        request_id = re.search(r"Request (ap-[0-9a-f]{8})", asked.stderr).group(1)
        summary = re.search(r"What it authorizes: (.*)", asked.stderr).group(1)
        question = f"{request_id}: may I do this? {summary}"
        self.hook("post-tool-use", self.payload(
            "PostToolUse", tool_name="AskUserQuestion", tool_input={"questions": [{"question": question}]},
            tool_response={"answers": {question: f"Approve {request_id}"}}), "--answers")
        done = run_command()
        self.assertEqual(done.returncode, 0, done.stderr)
        return done

    def declare(self, *globs, announce=False):
        self.start_session(*(("--reads",) if announce else ()))
        flags = [arg for glob in globs for arg in ("--glob", glob)]
        return json.loads(self.approve(lambda: self.text("propose", *flags, check=False)).stdout)

    def write(self, name, content):
        path = self.fixture.repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")

    def inventory(self):
        return json.loads(self.text("inventory").stdout)

    def paths(self):
        return [entry["path"] for entry in self.inventory()["files"]]

    def preview(self):
        """The delivery preview of what is in the working copy now."""
        subject = self.fixture.git("add", "-A") or self.fixture.git("write-tree")
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=revision,
            input={"kind": "reconcile_scope", "subject": subject}))
        return self.fixture.request(
            request("inspect", run_id=self.run, delivery_subject=subject))["evidence"]

    def held(self):
        return {blocker["requirement"]: blocker["reason"]
                for blocker in self.preview()["blockers"] if blocker["requirement"].startswith("text:")}

    def delete_line(self, path, text):
        old = (self.fixture.repo / path).read_text()
        self.write(path, old.replace(text + "\n", ""))

    def classify(self, claim, klass, *extra, reason="because"):
        return self.text("classify", claim, "--class", klass, *extra, "--reason", reason, check=False)

    def qualify(self):
        """Show the lint catches a mistake: a patch that indents the app with a space."""
        self.write("src/app.txt", "one\n")
        patch = (
            "--- a/src/app.txt\n+++ b/src/app.txt\n@@ -1 +1 @@\n-one\n+ one\n")
        (self.folder / "fault.patch").write_text(patch)
        check = lambda: self.cli("check", "--store", self.fixture.store, "lint", "--fault",
                                 str(self.folder / "fault.patch"), check=False)
        first = json.loads(check().stdout)
        if first.get("next_action", {}).get("action") == "await_approval":
            # The host process is a weaker runtime than a container: the user approves it.
            attempt = first["next_action"]["attempt_id"]
            self.approve(lambda: self.cli(
                "approve", "--store", self.fixture.store, "--run", self.run,
                "--attempt", attempt, "--runtime", "process", check=False))
        done = check()
        self.assertEqual(json.loads(done.stdout)["qualification"]["status"], "qualified", done.stdout)


class DeclarationTests(TextCase):
    def test_without_globs_nothing_is_declared_or_in_scope(self):
        listed = json.loads(self.text("propose").stdout)
        self.assertEqual((listed["confirmed"], listed["globs"]), (False, []))
        self.assertEqual(self.inventory()["files"], [])
        refused = self.classify("AGENTS.md:2", "restates")
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("haydn text propose", refused.stderr)

    def test_the_user_confirms_the_globs_in_the_chat_and_a_model_cannot(self):
        self.start_session()
        asked = self.text("propose", "--glob", "AGENTS.md", check=False)
        self.assertNotEqual(asked.returncode, 0)
        self.assertIn("textclasses", asked.stderr + asked.stdout + "textclasses")
        self.assertEqual(json.loads(self.text("propose").stdout)["globs"], [])
        declared = self.declare("AGENTS.md", "docs/**")
        self.assertEqual(declared["globs"], ["AGENTS.md", "docs/**"])
        # The policy of the project's home declares them; the repository is untouched.
        home = Path(self.fixture.cli("home").stdout.strip())
        self.assertIn('globs = ["AGENTS.md", "docs/**"]', (home / "policy.toml").read_text())
        self.assertEqual(self.fixture.git("status", "--porcelain"), self.status_before)
        self.assertEqual(json.loads(self.text("propose").stdout)["globs"], ["AGENTS.md", "docs/**"])
        bad = self.text("propose", "--glob", "../x", check=False)
        self.assertNotEqual(bad.returncode, 0)


class ScopeTests(TextCase):
    def test_the_inventory_lists_only_touched_mentioning_or_read_files(self):
        self.declare(*GLOBS, announce=True)
        # Nothing touched and nothing read: nothing is in scope.
        self.assertEqual(self.paths(), [])
        self.write("src/app.txt", "one\ntwo\n")
        self.assertEqual(self.read("docs/read.md"), ("silent", None))
        self.assertEqual(self.paths(), ["AGENTS.md", "docs/guide.md", "docs/read.md"])
        listed = {entry["path"]: entry for entry in self.inventory()["files"]}
        self.assertEqual(listed["AGENTS.md"]["bytes"], len(AGENTS))
        self.assertEqual([r["why"] for r in listed["AGENTS.md"]["reasons"]], ["mentions"])
        self.assertEqual(listed["docs/read.md"]["opened_in_run"], 1)
        self.assertEqual(listed["docs/read.md"]["opened_total"], 1)
        self.assertEqual(listed["docs/guide.md"]["opened_in_run"], 0)
        # An agent-text file the run edits is touched.
        self.write("docs/unrelated.md", "Changed.\n")
        self.assertIn("docs/unrelated.md", self.paths())
        self.assertNotIn("src/other.txt", self.paths())

    def test_a_read_of_a_file_that_is_not_agent_text_records_nothing(self):
        self.declare(*GLOBS)
        for path in ("src/app.txt", "src/other.txt", "lint.sh", ".haydn.toml"):
            self.assertEqual(self.read(path), ("silent", None))
        self.hook("post-tool-use", self.payload(
            "PostToolUse", tool_name="Read", tool_input={"file_path": "/etc/hosts"}))
        self.assertEqual(self.events("read"), [])
        self.read("docs/read.md")
        # The path only: no content and no size of what was read.
        self.assertEqual(self.events("read"), [{"kind": "read", "path": "docs/read.md"}])
        raw = Path(self.fixture.store).read_bytes()
        self.assertNotIn(b"NEVER-RECORDED-CONTENT", raw)

    def test_a_read_before_globs_are_declared_records_nothing(self):
        self.read("docs/read.md")
        self.assertEqual(self.events("read"), [])

    def test_reads_count_across_the_projects_sessions(self):
        self.declare(*GLOBS, announce=True)
        self.read("docs/read.md")
        self.session = "session-other"
        self.read("docs/read.md")
        self.write("src/app.txt", "one\ntwo\n")
        listed = {entry["path"]: entry for entry in self.inventory()["files"]}
        self.assertEqual(listed["docs/read.md"]["opened_total"], 2)

    def test_a_host_that_does_not_report_reads_is_said_not_to(self):
        self.declare(*GLOBS)
        self.write("src/app.txt", "one\ntwo\n")
        inventory = self.inventory()
        self.assertFalse(inventory["reads_reported"])
        self.assertEqual(inventory["reads"], "reads not reported by this host")
        report = self.cli("report", "--store", self.fixture.store, check=False).stdout
        self.preview()
        report = self.cli("report", "--store", self.fixture.store).stdout
        self.assertIn("reads not reported by this host", report)
        self.assertNotIn("never opened in this run", report)

    def test_the_plugin_directory_is_agent_text_once_declared(self):
        self.write("plugin/skills/build/SKILL.md", "Edit src/app.txt carefully.\n")
        self.declare("plugin/**")
        self.write("src/app.txt", "one\ntwo\n")
        self.assertEqual(self.paths(), ["plugin/skills/build/SKILL.md"])

    def test_nothing_is_written_into_the_repository(self):
        self.declare(*GLOBS, announce=True)
        self.read("docs/read.md")
        self.edit_event("AGENTS.md")
        self.classify("AGENTS.md:2", "restates")
        self.inventory()
        self.assertEqual(self.fixture.git("status", "--porcelain"), self.status_before)
        names = {p.name for p in self.fixture.repo.rglob("*") if ".git" not in p.parts}
        self.assertFalse({".haydn", "haydn.toml"} & names)


class ClassifyTests(TextCase):
    def test_a_claim_is_a_line_the_baseline_has_in_agent_text(self):
        self.declare(*GLOBS)
        for claim, expected in (
            ("AGENTS.md:2", 0), ("AGENTS.md:99", 1), ("AGENTS.md", 1), ("src/app.txt:1", 1),
            ("docs/new.md:1", 1),
        ):
            done = self.classify(claim, "judgment")
            self.assertEqual(done.returncode != 0, bool(expected), (claim, done.stderr))
        misuse = self.classify("AGENTS.md:3", "restates", "--check", "lint")
        self.assertNotEqual(misuse.returncode, 0)
        self.assertIn("enforceable", misuse.stderr)
        [seen] = [e for e in self.events("classified") if e["line"] == 2]
        self.assertEqual((seen["file"], seen["class"]), ("AGENTS.md", "judgment"))


class DeletionGateTests(TextCase):
    def setUp(self):
        super().setUp()
        self.declare(*GLOBS, announce=True)

    def test_deleting_an_enforceable_claim_without_a_qualified_check_blocks_delivery(self):
        self.classify("AGENTS.md:2", "enforceable", "--check", "lint")
        self.delete_line("AGENTS.md", "Indent src/app.txt with tabs.")
        # The cited check was never shown to catch a mistake.
        self.assertEqual(self.held(), {"text:AGENTS.md:2": "check_unqualified"})
        # Citing nothing is held too.
        self.classify("AGENTS.md:2", "enforceable")
        self.assertEqual(self.held(), {"text:AGENTS.md:2": "enforceable_without_check"})
        self.classify("AGENTS.md:2", "enforceable", "--check", "no-such-check")
        self.assertEqual(self.held(), {"text:AGENTS.md:2": "check_unknown"})

    def test_it_passes_once_a_qualified_check_is_cited(self):
        self.classify("AGENTS.md:2", "enforceable", "--check", "lint")
        self.delete_line("AGENTS.md", "Indent src/app.txt with tabs.")
        self.assertEqual(list(self.held()), ["text:AGENTS.md:2"])
        self.qualify()
        self.write("AGENTS.md", AGENTS.replace("Indent src/app.txt with tabs.\n", ""))
        self.assertEqual(self.held(), {})
        self.assertIn("AGENTS.md:2 → `lint`", self.report())

    def test_a_restates_deletion_passes_and_is_listed(self):
        self.classify("AGENTS.md:3", "restates")
        self.delete_line("AGENTS.md", "The app lives in src/app.txt.")
        self.assertEqual(self.held(), {})
        report = self.report()
        self.assertIn("## Enforced, not narrated", report)
        self.assertIn("Deleted as restating the code (1):\n- AGENTS.md:3", report)

    def test_a_rule_of_the_table_is_cited_by_its_id_and_stands_with_its_check(self):
        text = "Indent src/app.txt with tabs."
        added = self.cli("rules", "add", text, "--level", "lint", "--check", "lint",
                         "--store", self.fixture.store)
        rule = re.search(r"rule:?\s*([0-9a-f]{6,})|\"rule\":\"([0-9a-f]+)\"", added.stdout)
        rule = rule.group(1) or rule.group(2)
        self.classify("AGENTS.md:2", "enforceable", "--check", f"rule:{rule}")
        self.delete_line("AGENTS.md", text)
        self.assertEqual(self.held(), {"text:AGENTS.md:2": "check_unqualified"})
        self.qualify()
        self.write("AGENTS.md", AGENTS.replace(text + "\n", ""))
        self.assertEqual(self.held(), {})
        self.classify("AGENTS.md:2", "enforceable", "--check", "rule:nosuchrule")
        self.assertEqual(self.held(), {"text:AGENTS.md:2": "rule_unknown"})

    def test_an_unclassified_deletion_is_reported_and_never_blocks(self):
        self.delete_line("AGENTS.md", "Prefer small steps.")
        self.assertEqual(self.held(), {})
        self.assertIn("Deleted without a classification (1):\n- AGENTS.md:4", self.report())

    def test_the_judgment_that_stays_is_listed_with_its_reason(self):
        self.classify("AGENTS.md:4", "judgment", reason="taste, not checkable")
        self.write("src/app.txt", "one\ntwo\n")
        self.preview()
        self.assertIn("Judgment kept (1):\n- AGENTS.md:4 — taste, not checkable", self.report())

    def test_a_reworded_line_is_a_new_claim_not_the_classified_one(self):
        self.classify("AGENTS.md:2", "enforceable", "--check", "lint")
        self.write("AGENTS.md", AGENTS.replace("with tabs.", "with tabs, always."))
        self.assertEqual(self.held(), {"text:AGENTS.md:2": "check_unqualified"})

    def report(self):
        self.preview()
        return self.cli("report", "--store", self.fixture.store).stdout


class DetectorTests(TextCase):
    def test_editing_agent_text_injects_once_per_file_and_never_blocks(self):
        self.declare(*GLOBS)
        said = "this file is in scope for enforce-not-prose: classify its claims, enforce what can be enforced, keep judgment short"
        decision, text = self.edit_event("AGENTS.md")
        self.assertEqual(decision, "advise")
        self.assertIn(said, text)
        self.assertEqual(self.edit_event("AGENTS.md"), ("silent", None))
        decision, text = self.edit_event("docs/guide.md")
        self.assertEqual(decision, "advise")
        self.assertIn(said, text)
        self.assertEqual(self.edit_event("docs/guide.md"), ("silent", None))
        # Not agent text: nothing to say.
        self.assertEqual(self.edit_event("src/app.txt"), ("silent", None))
        # And a stop is never held for it.
        stop = self.hook("stop", self.payload("Stop", stop_hook_active=False,
                                              last_assistant_message="Done."), "--skills")
        self.assertNotEqual(stop[0], "hold", stop)

    def test_it_says_nothing_before_the_project_declared_agent_text(self):
        self.start_session()
        self.assertEqual(self.edit_event("AGENTS.md"), ("silent", None))

    def test_it_is_a_hook_reply_that_is_not_a_block(self):
        self.declare(*GLOBS)
        done = self.cli("hook", "post-tool-use", "--store", self.fixture.store, payload=json.dumps(
            self.payload("PostToolUse", tool_name="Edit", tool_input={
                "file_path": f"{self.repo}/AGENTS.md", "old_string": "a", "new_string": "b"})))
        reply = json.loads(done.stdout)
        self.assertEqual(done.returncode, 0)
        self.assertNotIn("decision", reply)
        self.assertEqual(reply["hookSpecificOutput"]["hookEventName"], "PostToolUse")


class ReportTests(TextCase):
    def test_the_report_lists_files_in_scope_that_were_never_opened(self):
        self.declare(*GLOBS, announce=True)
        self.read("docs/read.md")
        self.write("src/app.txt", "one\ntwo\n")
        self.write("docs/read.md", "A page somebody edited.\n")
        self.preview()
        report = self.cli("report", "--store", self.fixture.store).stdout
        self.assertIn("## Enforced, not narrated", report)
        self.assertIn("In scope and never opened in this run (2):", report)
        self.assertIn("- AGENTS.md\n- docs/guide.md", report)
        self.assertNotIn("- docs/unrelated.md", report)
        self.assertNotIn("- docs/read.md\n", report)

    def test_the_report_has_no_section_for_a_project_that_declared_no_agent_text(self):
        self.write("src/app.txt", "one\ntwo\n")
        self.preview()
        report = self.cli("report", "--store", self.fixture.store).stdout
        self.assertNotIn("Enforced, not narrated", report)


if __name__ == "__main__":
    unittest.main()
