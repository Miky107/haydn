"""Concise by default; detail by digest (ADR 0081).

A command prints its verdict, what blocks it and the next command; the whole
document needs `--full`, and a document over the budget is also kept as an
artifact whose digest the summary names. `check` shows the tail of a
verifier's output and the failures its report format names. A session is not
told twice what it was already told.

The cases that run a verifier in a container need a runner
(HAYDN_TEST_RUNNER, as for the other suites) and skip without one. The rest
run a verifier as a host process, which an operator approves at a terminal.
"""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest

from conformance import BINARY, Fixture, schema_errors
from report_gates import CASES, FIXTURE_FILES, RUNNER, ReportCase, policy as report_policy

TARGET = "refs/haydn-test/target"
NO_CONTAINERS = {"PATH": "/usr/bin:/bin"}
# The verifier prints a long scroll, then one failing line.
NOISY = "for i in $(seq 1 200); do echo noise line $i; done\necho 'FAIL: boom' >&2\nexit 1\n"


def policy(output=""):
    return (
        "schema_version = 1\n"
        f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = []\nindependent_review = false\n'
        '[verification]\nisolation = "process"\n'
        '[[verifications]]\nid = "probe"\nstage = "verify"\n'
        'argv = ["/bin/sh", "probe.sh"]\ncriterion = "CONTRIBUTING.md"\n'
        f"{output}"
    )


class ConciseCase(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-concise-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        config = self.folder / "config" / "haydn"
        config.mkdir(parents=True)
        (config / "config.toml").write_text(
            '[automation]\napproval = "manual"\ndelivery = "manual"\n', encoding="utf-8")
        self.env = {**NO_CONTAINERS, "XDG_CONFIG_HOME": str(self.folder / "config")}
        self.store = self.fixture.store

    def open(self, output=""):
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({
            ".haydn.toml": policy(output), "CONTRIBUTING.md": "Run probe.sh.\n",
            "probe.sh": NOISY,
        })
        commit = git("commit-tree", git("write-tree"), "-m", "baseline")
        git("update-ref", "HEAD", commit)
        git("update-ref", TARGET, commit)
        git("switch", "-q", "-c", "task/concise")
        self.run = self.json("start", "--store", self.store, full=True)["run_id"]

    def cli(self, *argv, full=False, **options):
        done = self.fixture.cli(*argv, check=False, env={**self.env, **options.pop("env", {})},
                                full=full, **options)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout

    def json(self, *argv, full=False, **options):
        return json.loads(self.cli(*argv, full=full, **options))

    def finish_a_check(self):
        """Run the failing verifier as a host process, approved at a terminal."""
        reserved = self.json("check", "--store", self.store, "probe")
        attempt = reserved["attempt"]["attempt_id"]
        self.fixture.apply(
            ("approve", "--store", self.store, "--run", self.run, "--attempt", attempt,
             "--runtime", "process"), env={**os.environ, **self.env})
        self.cli("continue", "--store", self.store, "--run", self.run, "--runtime", "process")
        return attempt

    def schema(self, name):
        return json.loads(self.cli("schema", name))


class SummaryTests(ConciseCase):
    def test_a_command_prints_its_summary_by_default_and_the_document_with_full(self):
        self.open()
        self.finish_a_check()
        argv = ("status", "--store", self.store, "--run", self.run)
        summary = self.json(*argv)
        full = self.json(*argv, full=True)
        self.assertIs(summary["summary"], True)
        self.assertEqual(summary["command"], "status")
        self.assertEqual(summary["run_id"], self.run)
        self.assertEqual(summary["status"], "interpret_receipt")
        self.assertEqual(summary["next_action"]["action"], "interpret_receipt")
        self.assertEqual(summary["current_attempt"]["outcome"], "command_failed")
        # What it leaves out is named, not silently gone.
        self.assertIn("lease", summary["omitted"])
        self.assertNotIn("lease", summary)
        self.assertEqual(summary["counts"], {"open_findings": 0, "previews": 0})
        self.assertLess(len(json.dumps(summary)), len(json.dumps(full)))
        # The whole document has no marker and fits the full schema.
        self.assertNotIn("summary", full)
        self.assertIn("lease", full)
        self.assertEqual(schema_errors(full, self.schema("status-output")), [])
        self.assertEqual(schema_errors(summary, self.schema("status-summary")), [])

    def test_a_command_not_summarized_prints_as_it_always_did(self):
        self.open()
        default = self.cli("start", "--store", self.store)
        self.assertEqual(default, self.cli("start", "--store", self.store, full=True))
        self.assertNotIn("summary", json.loads(default))
        self.assertEqual(self.cli("schema", "status-output"),
                         self.cli("schema", "status-output", full=True))

    def test_full_is_the_document_the_command_printed_before(self):
        baseline = os.environ.get("HAYDN_BASELINE_BINARY")
        if not baseline:
            self.skipTest("set HAYDN_BASELINE_BINARY to a build without the concise layer")
        self.open()
        self.finish_a_check()
        for argv in (("history", "--run", self.run), ("cases", "--run", self.run),
                     ("budget", "--run", self.run), ("findings", "--run", self.run),
                     ("handoff", "--repo", str(self.fixture.repo), "--run", self.run,
                      "--subject", "HEAD")):
            with self.subTest(argv=argv[0]):
                old = subprocess.run(
                    [baseline, *argv, "--store", self.store], cwd=self.fixture.repo, text=True,
                    capture_output=True, check=True, env={**os.environ, **self.env}).stdout
                new = self.cli(*argv, "--store", self.store, full=True)
                self.assertEqual(new, old)

    def test_every_summary_schema_describes_a_real_summary(self):
        self.open()
        self.finish_a_check()
        listed = {item["command"]: item["name"]
                  for item in json.loads(self.cli("version"))["summaries"]}
        self.assertIn("status", listed)
        self.assertEqual(listed["status"], "status-summary")
        for command, name in listed.items():
            self.assertEqual(self.schema(name)["properties"]["command"], {"const": command})


class DetailTests(ConciseCase):
    def handoff(self, full=False):
        return self.cli("handoff", "--store", self.store, "--repo", str(self.fixture.repo),
                        "--run", self.run, "--subject", "HEAD", full=full)

    def test_a_document_over_the_budget_is_kept_by_digest(self):
        self.open()
        self.finish_a_check()
        whole = self.handoff(full=True)
        summary = json.loads(self.handoff())
        self.assertGreater(len(whole), 4096)
        detail = summary["detail"]
        self.assertEqual(detail["bytes"], len(whole.rstrip("\n").encode()))
        self.assertRegex(detail["artifact"], r"^sha256:[0-9a-f]{64}$")
        self.assertLess(len(json.dumps(summary)), 2048)
        # The digest reads back the very document `--full` prints.
        shown = self.json("artifact", "show", "--store", self.store, "--digest", detail["artifact"],
                          full=True)
        self.assertEqual(shown["availability"], "available")
        self.assertEqual(shown["content"] + "\n", whole)
        self.assertEqual(shown["media_type"], "application/json")
        self.assertEqual([ref["role"] for ref in shown["references"]], ["output"])
        # The same document keeps one artifact, however often it is asked for.
        self.assertEqual(json.loads(self.handoff())["detail"], detail)
        # --full prints no pointer: it is the document.
        self.assertNotIn("detail", json.loads(whole))

    def test_an_output_artifact_is_reclaimed_by_retention(self):
        self.open()
        self.finish_a_check()
        digest = json.loads(self.handoff())["detail"]["artifact"]
        # No run holds it: it expires from its publication, not with the run.
        self.assertEqual(self.json("artifact", "prune", "--store", self.store)["expired"], [])
        later = str(int((time.time() + 400 * 24 * 3600) * 1000))
        pruned = self.json("artifact", "prune", "--store", self.store,
                           env={"HAYDN_TEST_CLOCK": later})
        self.assertEqual([item["digest"] for item in pruned["expired"]], [digest])
        shown = self.json("artifact", "show", "--store", self.store, "--digest", digest)
        self.assertEqual(shown["availability"], "expired")

    def test_a_document_within_the_budget_names_no_artifact(self):
        self.open()
        self.finish_a_check()
        summary = self.json("status", "--store", self.store, "--run", self.run)
        self.assertNotIn("detail", summary)

    def test_the_policy_sets_the_budget(self):
        self.open("[output]\nbudget_bytes = 100000\n")
        self.finish_a_check()
        self.assertNotIn("detail", json.loads(self.handoff()))
        self.assertIs(json.loads(self.handoff())["summary"], True)

    def test_a_budget_out_of_range_is_a_policy_diagnostic(self):
        self.open("[output]\nbudget_bytes = 3\n")
        found = self.json("discover", "--repo", str(self.fixture.repo), "--policy-ref", "HEAD")
        self.assertTrue(any("budget_bytes" in line for line in found["diagnostics"]), found)
        self.assertEqual(found.get("output"), None)

    def test_a_report_keeps_the_head_of_each_section_and_full_keeps_all(self):
        self.open()
        self.finish_a_check()
        text = self.cli("report", "--store", self.store)
        whole = self.cli("report", "--store", self.store, full=True)
        self.assertIn("## Verification", whole)
        # A short report loses nothing, so it prints unchanged.
        self.assertEqual(text, whole)


class CheckTests(ConciseCase):
    def test_a_reserved_check_summary_names_its_next_command(self):
        self.open()
        reserved = self.json("check", "--store", self.store, "probe")
        self.assertIs(reserved["summary"], True)
        self.assertEqual(reserved["attempt"]["state"], "reserved")
        # With a container engine answering, the agent defines the environment; without one it
        # approves the host process runtime. Either is a command of the agent's own.
        action = reserved["next_action"]
        self.assertIn(action["action"], ("define_environment", "await_approval"))
        self.assertEqual(reserved["stop"], {"reason": "needs_agent"})
        self.assertTrue(action["command"]["argv"], action)
        whole = self.json("check", "--store", self.store, "probe", full=True)
        self.assertNotIn("summary", whole)
        self.assertIn("stdout_tail", whole["attempt"])


@unittest.skipUnless(RUNNER, "requires a local container runner")
class VerifierOutputTests(ReportCase):
    """A verifier that runs in a container, approved by the operator's config."""

    def open(self, verifiers, output="", files=None):
        self.configure("manual")
        self.commit(report_policy(verifiers, output), files={**FIXTURE_FILES, **(files or {})})
        return json.loads(self.fixture.cli(
            "start", "--store", self.fixture.store, env=self.env).stdout)["run_id"]

    def check(self, verifier, full=False):
        done = self.fixture.cli("check", "--store", self.fixture.store, verifier,
                                check=False, env=self.env, full=full)
        self.assertTrue(done.stdout, done.stderr)
        return json.loads(done.stdout)

    def test_check_shows_the_tail_not_the_whole_output(self):
        verifier = ("noisy", "noisy.sh", None)
        self.open([verifier], files={"noisy.sh": NOISY})
        checked = self.check("noisy")
        stdout = checked["tail"]["stdout"]
        self.assertTrue(stdout.startswith("… 160 earlier lines in the receipt\n"), stdout[:80])
        self.assertTrue(stdout.endswith("noise line 200\n"))
        self.assertIn("noise line 161", stdout)
        self.assertNotIn("noise line 160\n", stdout)
        self.assertEqual(checked["tail"]["stderr"], "FAIL: boom\n")
        self.assertEqual(checked["attempt"]["outcome"], "command_failed")
        # The receipt keeps everything for whoever needs it.
        full = self.check("noisy", full=True)
        self.assertIn("noise line 200", full["attempt"]["stdout_tail"])

    def test_the_policy_sets_the_tail(self):
        verifier = ("noisy", "noisy.sh", None)
        self.open([verifier], "[output]\nverifier_tail_lines = 5\n", files={"noisy.sh": NOISY})
        stdout = self.check("noisy")["tail"]["stdout"]
        self.assertTrue(stdout.startswith("… 195 earlier lines"), stdout[:60])
        self.assertEqual(stdout.count("noise line"), 5)

    def test_check_adds_the_failures_its_report_format_names(self):
        self.open([CASES], files={"cases.txt": "alpha pass\nbeta fail\ngamma pass\nzed fail\n"})
        checked = self.check("cases")
        self.assertEqual(checked["failures"], ["suite::beta", "suite::zed"])
        # They come from the declared format, so a long output hides none.
        self.assertIn("tail", checked)


class InjectionTests(ConciseCase):
    def session(self, source="startup", session="s1"):
        payload = {"session_id": session, "cwd": str(self.fixture.repo),
                   "hook_event_name": "SessionStart", "source": source}
        out = self.cli("hook", "session-start", "--store", self.store, payload=json.dumps(payload))
        if not out.strip():
            return None
        return json.loads(out)["hookSpecificOutput"]["additionalContext"]

    def delegate(self, session="s1", description="Review the diff for regressions"):
        payload = {"session_id": session, "cwd": str(self.fixture.repo),
                   "hook_event_name": "PreToolUse", "tool_name": "Agent",
                   "tool_input": {"subagent_type": "general-purpose",
                                  "model": "opus",
                                  "description": description}}
        out = self.cli("hook", "pre-tool-use", "--store", self.store, payload=json.dumps(payload))
        if not out.strip():
            return None
        return json.loads(out)["hookSpecificOutput"]["additionalContext"]

    def test_a_session_is_not_told_twice_what_it_was_told(self):
        self.open()
        first = self.session()
        self.assertIn(self.run, first)
        self.assertIsNone(self.session("resume"))
        self.assertIsNone(self.session("startup"))
        # Another session is told.
        self.assertEqual(self.session(session="s2"), first)

    def test_the_session_start_names_no_router(self):
        self.open()
        first = self.session()
        self.assertIn("most specific Haydn skill whose description matches", first)
        for router in ("`build`", "`plan`", "`review`", "haydn:build", "haydn:plan", "haydn:review"):
            self.assertNotIn(router, first)

    def test_a_compacted_session_hears_it_again(self):
        self.open()
        first = self.session()
        self.assertIsNone(self.session("resume"))
        self.assertEqual(self.session("compact"), first)
        self.assertIsNone(self.session("resume"))

    def test_the_same_delegation_advice_is_given_once_per_session(self):
        self.open()
        first = self.delegate()
        self.assertIn("haydn-reviewer", first)
        # Whatever the description says, the advice is not repeated; another session hears it.
        self.assertIsNone(self.delegate(description="Audit the change"))
        self.assertIsNone(self.delegate(description="Fix the parser"))
        self.assertEqual(self.delegate(session="s2"), first)


if __name__ == "__main__":
    unittest.main()
