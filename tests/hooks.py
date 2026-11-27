"""`haydn hook` and gate enforcement modes.

Each host's pinned hook payloads (tests/fixtures/hooks) get their expected
decision from a fixture run, and `[gates]` modes change what holds.
"""

import json
from pathlib import Path
import tempfile
import unittest
import uuid

from conformance import Fixture, opening, request, schema_errors

FIXTURES = Path(__file__).parent / "fixtures" / "hooks"
TARGET = "refs/haydn-test/target"


def policy(extra=""):
    return (
        "schema_version = 1\n"
        f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = ["unit"]\nindependent_review = false\n'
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
        if reply.get("hookSpecificOutput", {}).get("hookEventName") == "SessionStart":
            return "advise", reply["hookSpecificOutput"]["additionalContext"]
        if "hookSpecificOutput" in reply:
            self.assertEqual(reply["hookSpecificOutput"]["permissionDecision"], "deny")
            return "deny", reply["hookSpecificOutput"]["permissionDecisionReason"]
        self.assertEqual(reply, {"continue": True})
        return "proceed", None

    def cases(self, host):
        repo = str(self.fixture.repo)
        text = (FIXTURES / f"{host}.json").read_text(encoding="utf-8").replace("$REPO", repo)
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
        self.assertIn("verification unit (receipt_missing)", reason)
        self.assertIn("then run the `haydn` skill's `check VERIFIER`", reason)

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
        self.fixture.confirm(("deliver", "--store", self.fixture.store, "--run", self.run,
                              "--subject", candidate, "--request-id", str(uuid.uuid4())), "deliver")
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


if __name__ == "__main__":
    unittest.main()
