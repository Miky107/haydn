import json
import os
import subprocess
import tempfile
import unittest

from conformance import BINARY, Fixture, opening, request, schema_errors


POLICY = """schema_version = 1

[[verifications]]
id = "unit"
stage = "verify"
argv = ["/bin/sh", "test.sh"]
criterion = "CONTRIBUTING.md"

[[budgets]]
id = "policy-attempts"
unit = "attempts"
limit = 1
"""


class BudgetTests(unittest.TestCase):
    """Budgets and deadlines with the clock pinned per invocation through HAYDN_TEST_CLOCK."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.tree = self.fixture.tree({
            ".haydn.toml": POLICY, "CONTRIBUTING.md": "Verify with /bin/sh test.sh.\n",
            "test.sh": "true\n", "src/lib.rs": "fn a() {}\n",
        })

    def at(self, clock, *argv, payload=None, check=True):
        return subprocess.run(
            [BINARY, "--full", *argv], cwd=self.fixture.repo, input=payload, text=True,
            capture_output=True, check=check, timeout=90,
            env={**os.environ, "HAYDN_TEST_CLOCK": str(clock)},
        )

    def send(self, clock, payload):
        result = self.at(clock, "coordinator", "--store", self.fixture.store, payload=json.dumps(payload))
        return json.loads(result.stdout)

    def open(self, clock, budgets=(), deadlines=()):
        opened = opening(self.tree)
        opened["input"].update(budgets=list(budgets), deadlines=list(deadlines))
        return self.send(clock, opened)

    def reserve(self, clock, run):
        revision = self.send(clock, request("inspect", run_id=run))["revision"]
        return request("submit", run_id=run, expected_revision=revision,
                       input={"kind": "reserve", "verifier": "unit", "subject": self.tree})

    def report(self, clock, run):
        report = json.loads(self.at(clock, "budget", "--store", self.fixture.store, "--run", run).stdout)
        schema = json.loads(self.fixture.cli("schema", "budget-output").stdout)
        self.assertEqual(schema_errors(report, schema), [])
        return report

    def test_a_replayed_reservation_charges_the_shared_budgets_once(self):
        run = self.open(1_000, budgets=[
            {"id": "tokens", "unit": "tokens", "limit": 5_000},
            {"id": "unit-attempts", "unit": "attempts", "limit": 3, "verifier": "unit"},
        ])["run_id"]
        reserve = self.reserve(1_000, run)
        first = self.send(1_100, reserve)
        self.assertEqual(first["disposition"], "reserved", first)
        self.assertEqual(self.send(1_200, reserve), first)

        budgets = {budget["budget"]["id"]: budget for budget in self.report(1_300, run)["budgets"]}
        self.assertEqual(budgets["policy-attempts"]["source"], "policy")
        self.assertEqual(budgets["policy-attempts"]["enforcement"], "enforced")
        self.assertEqual(budgets["policy-attempts"]["usage"], {
            "state": "counted", "settled": 0, "outstanding": 1, "released": 0, "available": 0,
            "breached": False,
        })
        self.assertEqual(budgets["unit-attempts"]["charges"], [
            {"attempt_id": first["attempt_id"], "amount": 1, "state": "reserved"},
        ])
        self.assertEqual(budgets["tokens"]["enforcement"], "reported")
        self.assertEqual(budgets["tokens"]["usage"], {"state": "unknown"})
        self.assertEqual(budgets["tokens"]["charges"], [])

    def test_reported_usage_at_a_ceiling_holds_new_work(self):
        run = self.open(1_000, budgets=[{"id": "tokens", "unit": "tokens", "limit": 100}])["run_id"]
        usage = request("submit", run_id=run, expected_revision=None,
                        input={"kind": "report_usage", "unit": "tokens", "amount": 100})
        recorded = self.send(1_100, usage)
        self.assertEqual(recorded["disposition"], "usage_recorded", recorded)
        self.assertEqual(recorded["held_budget_ids"], ["tokens"])
        self.assertEqual(self.send(1_200, usage), recorded)

        tokens = {budget["budget"]["id"]: budget
                  for budget in self.report(1_300, run)["budgets"]}["tokens"]
        self.assertEqual(tokens["usage"], {
            "state": "reported", "reported": 100, "available": 0, "breached": False,
        })
        self.assertEqual([report["request_id"] for report in tokens["reports"]],
                         [usage["request_id"]])
        refused = self.send(1_400, self.reserve(1_400, run))
        self.assertEqual((refused["disposition"], refused["budget_id"]),
                         ("budget_exhausted", "tokens"), refused)
        status = json.loads(self.at(1_500, "status", "--store", self.fixture.store,
                                    "--run", run).stdout)
        self.assertEqual(status["next_action"]["action"], "budget_held", status)

    def test_an_exhausted_ceiling_refuses_reservation(self):
        run = self.open(1_000, budgets=[{"id": "none", "unit": "attempts", "limit": 0}])["run_id"]
        refused = self.send(1_000, self.reserve(1_000, run))
        self.assertEqual(refused["disposition"], "budget_exhausted", refused)
        self.assertEqual((refused["budget_id"], refused["limit"]), ("none", 0))
        self.assertEqual(self.send(1_000, request("inspect", run_id=run))["attempts"], [])

    def test_a_redeclared_policy_budget_rejects_the_open(self):
        rejected = self.open(1_000, budgets=[{"id": "policy-attempts", "unit": "attempts", "limit": 9}])
        self.assertEqual(rejected["disposition"], "rejected", rejected)

    def test_an_expired_launch_window_stays_expired_when_the_clock_steps_back(self):
        window = {"id": "window", "governs": "new_launches",
                  "limit": {"measure": "elapsed", "duration_ms": 500}}
        run = self.open(1_000, deadlines=[window])["run_id"]

        expired = self.send(1_500, self.reserve(1_500, run))
        self.assertEqual(expired["disposition"], "deadline_expired", expired)
        self.assertEqual((expired["deadline_ids"], expired["observed_at_ms"]), (["window"], 1_500))
        again = self.send(1_200, self.reserve(1_200, run))
        self.assertEqual(again["disposition"], "deadline_expired", again)

        report = self.report(1_200, run)
        self.assertEqual(report["observed_at_ms"], 1_200)
        self.assertEqual(report["deadlines"][0]["measured_from"], "run_opened")
        self.assertEqual(report["deadlines"][0]["subjects"], [{"expires_at_ms": 1_500, "state": "expired"}])
        self.assertEqual([observation["decision"] for observation in report["observations"]],
                         ["expired", "clock_discontinuity"])

    def test_a_clock_behind_the_last_reading_leaves_reservation_pending(self):
        window = {"id": "window", "governs": "new_launches",
                  "limit": {"measure": "calendar", "expires_at_ms": 9_000}}
        run = self.open(1_000, deadlines=[window])["run_id"]

        pending = self.send(900, self.reserve(900, run))
        self.assertEqual(pending["disposition"], "pending", pending)
        reserved = self.send(1_100, self.reserve(1_100, run))
        self.assertEqual(reserved["disposition"], "reserved", reserved)
        self.assertEqual(self.report(1_100, run)["deadlines"][0]["subjects"][0]["state"], "open")

    def test_an_unreadable_pinned_clock_is_an_error(self):
        result = self.at("soon", "coordinator", "--store", self.fixture.store,
                         payload=json.dumps(opening(self.tree)), check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("HAYDN_TEST_CLOCK", result.stderr)


if __name__ == "__main__":
    unittest.main()
