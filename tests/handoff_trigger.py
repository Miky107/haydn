"""The root policy's `[handoff]` limits: the session-start hook counts the
host's context compactions per run, and once a limit is reached `status`
and the hook recommend `haydn handoff`."""

import json
from pathlib import Path
import tempfile
import unittest

from conformance import Fixture, opening, request, schema_errors

TARGET = "refs/haydn-test/target"


def policy(handoff):
    return (
        "schema_version = 1\n"
        f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = ["unit"]\nindependent_review = false\n'
        '[[verifications]]\nid = "unit"\nstage = "verify"\n'
        'argv = ["/bin/sh", "test.sh"]\ncriterion = "CONTRIBUTING.md"\n'
        "[handoff]\n" + handoff
    )


class HandoffTriggerTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-handoff-")
        self.addCleanup(folder.cleanup)
        self.directory = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.hook_schema = json.loads(self.fixture.cli("schema", "hook-output").stdout)
        self.status_schema = json.loads(self.fixture.cli("schema", "status-output").stdout)

    def open(self, handoff):
        self.tree = self.fixture.tree({
            ".haydn.toml": policy(handoff),
            "CONTRIBUTING.md": "Run /bin/sh test.sh before delivery.\n",
            "test.sh": "true\n",
        })
        self.fixture.git("update-ref", TARGET, self.tree)
        self.run = self.fixture.request(opening(self.tree))["run_id"]

    def session(self, source, store=None, at=None):
        payload = {"session_id": "s1", "cwd": str(self.fixture.repo),
                   "hook_event_name": "SessionStart", "source": source}
        output = self.fixture.cli("hook", "session-start", "--store", store or self.fixture.store,
                                  payload=json.dumps(payload),
                                  env=None if at is None else {"HAYDN_TEST_CLOCK": str(at)}).stdout
        if not output.strip():
            return None
        reply = json.loads(output)
        self.assertEqual(schema_errors(reply, self.hook_schema), [], reply)
        context = reply["hookSpecificOutput"]
        self.assertEqual(context["hookEventName"], "SessionStart")
        # The hook also names the open run; these cases look for the handoff advice.
        notice = f"Haydn run {self.run} is open for this checkout and branch"
        advice = [line for line in context["additionalContext"].split("\n")
                  if not line.startswith(notice)]
        return "\n".join(advice) if advice else None

    def status(self, store=None):
        report = json.loads(self.fixture.cli(
            "status", "--store", store or self.fixture.store, "--run", self.run).stdout)
        self.assertEqual(schema_errors(report, self.status_schema), [], report)
        return report.get("handoff")

    def reserve(self):
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        self.fixture.request(request("submit", run_id=self.run, expected_revision=revision, input={
            "kind": "reserve", "verifier": "unit", "subject": self.tree}))

    def test_compactions_past_the_limit_recommend_a_handoff(self):
        self.open("after_compactions = 2\n")
        self.assertIsNone(self.session("startup"))
        self.assertIsNone(self.session("compact", at=1_000_000))
        self.assertIsNone(self.status())
        advice = self.session("compact", at=1_100_000)
        self.assertIn(self.run, advice)
        self.assertIn("2 context compactions", advice)
        self.assertEqual(self.status(), {"reason": "compactions", "count": 2, "limit": 2})
        # A session that resumes is not told again what it was told at the compaction.
        self.assertIsNone(self.session("resume"))
        self.reserve()
        argv = self.status()["argv"]
        self.assertEqual(argv[:2], ["haydn", "handoff"])
        self.assertEqual(argv[-2:], ["--subject", self.tree])
        self.assertIn(" ".join(argv), self.session("startup"))

    def test_a_transferred_run_keeps_the_compactions_it_counted(self):
        self.open("after_compactions = 3\n")
        self.session("compact", at=1_000_000)
        self.session("compact", at=1_010_000)
        self.assertIsNone(self.status())
        other = self.directory / "other" / "runs.sqlite3"
        destination = json.loads(self.fixture.cli("transfer", "identity", "--store", other).stdout)["store_id"]
        bundle = self.directory / "run.bundle"
        self.fixture.confirm(("transfer", "export", "--store", self.fixture.store, "--run", self.run,
                              "--to-store", destination, "--to", bundle), "transfer")
        self.fixture.confirm(("transfer", "import", "--store", other, "--from", bundle), "transfer")

        self.assertIsNone(self.status(other))
        advice = self.session("compact", other, at=1_020_000)
        self.assertIn("3 context compactions", advice)
        self.assertEqual(self.status(other), {"reason": "compactions", "count": 3, "limit": 3})

        # The run comes back with the compaction it gained, not counted twice.
        returned = self.directory / "back.bundle"
        source = json.loads(self.fixture.cli("transfer", "identity", "--store", self.fixture.store).stdout)
        self.fixture.confirm(("transfer", "export", "--store", other, "--run", self.run,
                              "--to-store", source["store_id"], "--to", returned), "transfer")
        self.fixture.confirm(("transfer", "import", "--store", self.fixture.store, "--from", returned),
                             "transfer")
        self.assertEqual(self.status(), {"reason": "compactions", "count": 3, "limit": 3})

    def test_a_compaction_reported_twice_counts_once(self):
        self.open("after_compactions = 2\n")
        self.assertIsNone(self.session("compact", at=1_000_000))
        self.assertIsNone(self.session("compact", at=1_000_400))
        self.assertIsNone(self.status())
        self.assertIsNotNone(self.session("compact", at=1_006_000))
        self.assertEqual(self.status(), {"reason": "compactions", "count": 2, "limit": 2})

    def test_attempts_past_the_limit_recommend_a_handoff(self):
        self.open("after_attempts = 1\n")
        self.assertIsNone(self.status())
        self.reserve()
        handoff = self.status()
        self.assertEqual((handoff["reason"], handoff["count"], handoff["limit"]), ("attempts", 1, 1))
        self.assertIn("1 attempt,", self.session("startup"))

    def test_a_nested_policy_cannot_declare_handoff(self):
        tree = self.fixture.tree({
            ".haydn.toml": "schema_version = 1\n",
            "web/.haydn.toml": "schema_version = 1\n[handoff]\nafter_compactions = 1\n",
        })
        discovery = json.loads(self.fixture.cli("discover", "--repo", ".", "--policy-ref", tree).stdout)
        self.assertTrue(any("handoff" in line for line in discovery["diagnostics"]), discovery)

    def test_an_unknown_handoff_key_is_rejected(self):
        tree = self.fixture.tree({".haydn.toml": "schema_version = 1\n[handoff]\nafter_turns = 3\n"})
        discovery = json.loads(self.fixture.cli("discover", "--repo", ".", "--policy-ref", tree).stdout)
        self.assertTrue(any("unknown field `after_turns`" in line for line in discovery["diagnostics"]),
                        discovery)


if __name__ == "__main__":
    unittest.main()
