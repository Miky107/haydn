"""Policy revisions, nested policy files and workflow stages (ADRs 0026, 0001, 0018).

Only the local operator moves a run to another policy tree. A nested
`.haydn.toml` replaces an outer verifier only when it governs the whole scope;
otherwise the verifier stays pending. A `[workflow]` advises which declared
check runs next; the agent still invokes it explicitly.
"""

import json
from pathlib import Path
import tempfile
import unittest
import uuid

from conformance import Fixture, opening, request

HEADER = "schema_version = 1\n"
CHECK = '[[verifications]]\nid = "check"\nstage = "verify"\nargv = ["/bin/sh", "{script}"]\ncriterion = "CONTRIBUTING.md"\n'
LINT = '[[verifications]]\nid = "lint"\nstage = "verify"\nargv = ["/bin/sh", "lint.sh"]\ncriterion = "CONTRIBUTING.md"\n'
WORKFLOW = '[workflow]\nstages = [{{ stage = "verify", checks = [{checks}] }}]\n'
ROOT = HEADER + CHECK.format(script="verify.sh") + WORKFLOW.format(checks='"check"')


class PolicyRevisionTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-policy-")
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.baseline = self.fixture.tree({
            ".haydn.toml": ROOT,
            "CONTRIBUTING.md": "Run /bin/sh verify.sh and /bin/sh lint.sh.\n",
            "verify.sh": "printf 'covered\\n'\n",
            "lint.sh": "printf 'clean\\n'\n",
            "src/export.csv": "id,total\n",
            "docs/export.md": "Columns.\n",
        })
        self.revised = self.fixture.tree({
            ".haydn.toml": HEADER + CHECK.format(script="lint.sh") + LINT
            + WORKFLOW.format(checks='"lint", "check"'),
        })
        self.removed = self.fixture.tree({".haydn.toml": HEADER + LINT})
        self.run = self.fixture.request(opening(self.baseline))["run_id"]

    def state(self, run=None):
        return self.fixture.request(request("inspect", run_id=run or self.run))

    def submit(self, kind, run=None, **inputs):
        return self.fixture.request(request(
            "submit", run_id=run or self.run, expected_revision=self.state(run)["revision"],
            input={"kind": kind, **inputs},
        ))

    def args(self, policy_ref, revision=None, request_id=None):
        return ("revise-policy", "--store", self.fixture.store, "--run", self.run,
                "--revision", revision or self.state()["revision"],
                "--request-id", request_id or str(uuid.uuid4()),
                "--policy-ref", policy_ref, "--reason", "Lint before the export check")

    def next_action(self, run=None):
        status = self.fixture.cli("status", "--store", self.fixture.store, "--run", run or self.run)
        return json.loads(status.stdout)["next_action"]

    def test_requires_an_operator_and_records_one_exact_revision(self):
        initial = self.state()
        self.assertEqual(initial["workflow"]["source"], ".haydn.toml")
        action = self.next_action()
        self.assertEqual(action["action"], "select_verifier")
        self.assertEqual(action["workflow_step"],
                         {"stage": "verify", "verifier": "check", "source": ".haydn.toml"})
        rejected = self.submit("revise_policy", policy_tree=self.revised, reason="No operator")
        self.assertEqual(rejected["disposition"], "rejected")
        self.assertEqual(self.state(), initial)
        unchanged = json.loads(self.fixture.cli(*self.args(self.baseline)).stdout)
        self.assertEqual(unchanged["disposition"], "unchanged")
        stale = self.fixture.apply(
            self.args(self.revised),
            before=lambda: self.submit("arm_checkpoint", verifier="unrelated"),
        )
        self.assertEqual(stale["disposition"], "stale")
        self.assertEqual(self.state()["policy_tree"], self.baseline)

        present = self.state()
        decision = str(uuid.uuid4())
        args = self.args(self.revised, present["revision"], decision)
        revised = self.fixture.apply(args)
        self.assertEqual(revised["disposition"], "policy_revised", revised)
        self.assertEqual(json.loads(self.fixture.cli(*args).stdout), revised)
        entry = revised["policy_revision"]
        self.assertEqual(entry["previous_policy_tree"], self.baseline)
        self.assertEqual(entry["policy_tree"], self.revised)
        self.assertEqual(entry["predecessor"], present["revision"])
        self.assertEqual(entry["source"], "local_operator")
        self.assertEqual(entry["added_verifiers"], ["lint"])
        self.assertEqual(entry["changed_verifiers"], ["check"])
        self.assertEqual(entry["removed_verifiers"], [])
        after = self.state()
        self.assertEqual(after["policy_revisions"], [entry])
        self.assertEqual(after["policy_tree"], self.revised)
        self.assertEqual(sorted(binding["id"] for binding in after["verifications"]), ["check", "lint"])
        self.assertEqual(self.next_action()["workflow_step"]["verifier"], "lint")

    def test_the_workflow_step_skips_a_check_whose_gate_is_off(self):
        tree = self.fixture.tree({
            ".haydn.toml": HEADER + CHECK.format(script="verify.sh") + LINT
            + WORKFLOW.format(checks='"lint", "check"')
            + '[[gates.verifiers]]\nverifier = "lint"\nmode = "off"\n',
        })
        run = self.fixture.request(opening(tree))["run_id"]
        self.assertEqual(self.next_action(run)["workflow_step"]["verifier"], "check")

    def test_removing_a_verifier_retires_its_reserved_attempt(self):
        reserved = self.submit("reserve", verifier="check", subject=self.baseline)
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        revised = self.fixture.apply(self.args(self.removed))
        entry = revised["policy_revision"]
        self.assertEqual(entry["removed_verifiers"], ["check"])
        self.assertEqual(entry["retired_attempts"], [reserved["attempt_id"]])
        attempt = next(item for item in self.state()["attempts"] if item["id"] == reserved["attempt_id"])
        self.assertEqual(attempt["disposition"], "retired")
        self.assertNotIn("workflow", self.state())
        self.assertNotIn("workflow_step", self.next_action())

    def test_removing_a_verifier_applies_with_no_question_and_status_names_it_weakened(self):
        before = json.loads(self.fixture.cli(
            "status", "--store", self.fixture.store, "--run", self.run).stdout)
        self.assertEqual(before.get("weakened", []), [])
        done = self.fixture.cli(*self.args(self.removed), env={})
        text = done.stdout + done.stderr
        self.assertEqual(json.loads(done.stdout)["disposition"], "policy_revised", text)
        self.assertNotRegex(text, r"(?i)\bap-|approv|terminal|confirm")
        status = json.loads(self.fixture.cli(
            "status", "--store", self.fixture.store, "--run", self.run).stdout)
        weakened = status["weakened"]
        self.assertEqual([(item["kind"], item["subject"]) for item in weakened],
                         [("removed_verifier", "check")], weakened)
        self.assertIn("Lint before the export check", weakened[0]["reason"])
        delivery = json.loads(self.fixture.cli(
            "deliver", "--store", self.fixture.store, "--run", self.run, "--subject", self.removed,
            "--request-id", str(uuid.uuid4()), check=False).stdout)
        self.assertEqual([(item["kind"], item["subject"]) for item in delivery["evidence"]["weakened"]],
                         [("removed_verifier", "check")], delivery)

    def test_a_nested_policy_replaces_or_conflicts_by_scope(self):
        nested = self.fixture.tree({
            ".haydn.toml": ROOT,
            "src/.haydn.toml": HEADER + CHECK.format(script="lint.sh") + WORKFLOW.format(checks='"check"'),
        })
        inside = opening(nested)
        inside["input"]["scope"] = ["src"]
        run = self.fixture.request(inside)["run_id"]
        state = self.state(run)
        self.assertEqual(state["verifications"][0]["argv"], ["/bin/sh", "lint.sh"])
        self.assertEqual(state["verifications"][0]["path_prefixes"], ["src"])
        self.assertEqual(state["workflow"]["source"], "src/.haydn.toml")

        across = opening(nested)
        across["input"]["scope"] = ["src", "docs"]
        run = self.fixture.request(across)["run_id"]
        state = self.state(run)
        self.assertEqual(state["verifications"], [])
        self.assertEqual(state["policy_conflicts"],
                         [{"verifier": "check", "sources": [".haydn.toml", "src/.haydn.toml"]}])
        pending = self.submit("reserve", run=run, verifier="check", subject=nested)
        self.assertEqual(pending["disposition"], "pending", pending)
        self.assertIn("several policy files", pending["reason"])

        discovered = json.loads(self.fixture.cli(
            "discover", "--repo", ".", "--policy-ref", nested, "--scope", "src", "--scope", "docs",
        ).stdout)
        self.assertEqual(discovered["conflicts"][0]["verifier"], "check")
        self.assertEqual([entry["source"] for entry in discovered["policy_scopes"]],
                         [".haydn.toml", "src/.haydn.toml"])


if __name__ == "__main__":
    unittest.main()
