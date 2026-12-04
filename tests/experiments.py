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
"""

BOUNDED = "8 bytes per read"
UNRESTRICTED = "unrestricted read"


def protocol(**changes):
    declared = {
        "decision": "How the digest reader consumes its input",
        "question": "Does a whole-input read stay within the read limit?",
        "distinguishing_observation": "The largest read the fixture records",
        "conditions": [BOUNDED],
        "arms": [
            {"id": "whole", "role": "alternative", "description": "Read the whole input"},
            {"id": "incremental", "role": "alternative", "description": "Read in chunks"},
            {"id": "control", "role": "control", "description": "Whole read, no limit",
             "conditions": [UNRESTRICTED]},
        ],
        "effects": {"kind": "scratch", "paths": ["target/experiment"]},
        "budgets": [{"id": "tries", "unit": "attempts", "limit": 4}],
        "stop_condition": "Both alternatives are observed under the limit",
        "cleanup": "Remove target/experiment",
    }
    declared.update(changes)
    return declared


def observation(outcome, conditions=(BOUNDED,), **changes):
    observed = {"outcome": outcome, "observed": f"The fixture reported {outcome}",
                "conditions": list(conditions)}
    observed.update(changes)
    return observed


class ExperimentTests(unittest.TestCase):
    """Bounded design experiments with the clock pinned per invocation."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.tree = self.fixture.tree({
            ".haydn.toml": POLICY, "CONTRIBUTING.md": "Verify with /bin/sh test.sh.\n",
            "test.sh": "true\n", "src/lib.rs": "fn a() {}\n",
        })

    def at(self, clock, *argv, payload=None):
        return subprocess.run(
            [BINARY, "--full", *argv], cwd=self.fixture.repo, input=payload, text=True,
            capture_output=True, check=True, timeout=90,
            env={**os.environ, "HAYDN_TEST_CLOCK": str(clock)},
        )

    def send(self, clock, payload):
        result = self.at(clock, "coordinator", "--store", self.fixture.store, payload=json.dumps(payload))
        return json.loads(result.stdout)

    def open_run(self, clock=1_000, deadlines=()):
        opened = opening(self.tree)
        opened["input"]["deadlines"] = list(deadlines)
        return self.send(clock, opened)["run_id"]

    def submit(self, clock, run, **input):
        revision = self.send(clock, request("inspect", run_id=run))["revision"]
        return self.send(clock, request("submit", run_id=run, expected_revision=revision, input=input))

    def experiment(self, run, clock=1_000, **changes):
        opened = self.submit(clock, run, kind="open_experiment", protocol=protocol(**changes))
        self.assertEqual(opened["disposition"], "experiment_opened", opened)
        return opened["experiment_id"]

    def admit(self, clock, run, experiment, arm):
        return self.submit(clock, run, kind="admit_experiment_attempt", experiment_id=experiment, arm=arm)

    def record(self, clock, run, experiment, attempt, observed):
        return self.submit(clock, run, kind="record_experiment_attempt", experiment_id=experiment,
                           attempt_id=attempt, observation=observed)

    def observe(self, clock, run, experiment, arm, observed):
        admitted = self.admit(clock, run, experiment, arm)
        self.assertEqual(admitted["disposition"], "experiment_attempt_admitted", admitted)
        recorded = self.record(clock, run, experiment, admitted["attempt_id"], observed)
        self.assertEqual(recorded["disposition"], "experiment_attempt_recorded", recorded)
        return recorded

    def conclude(self, clock, run, experiment, **conclusion):
        return self.submit(clock, run, kind="conclude_experiment", experiment_id=experiment,
                           conclusion={"finding": "The incremental reader stays within the limit",
                                       **conclusion})

    def report(self, clock, run):
        report = json.loads(self.at(clock, "experiments", "--store", self.fixture.store, "--run", run).stdout)
        schema = json.loads(self.fixture.cli("schema", "experiments-output").stdout)
        self.assertEqual(schema_errors(report, schema), [])
        return report

    def test_alternatives_and_control_compare_under_their_conditions(self):
        run = self.open_run()
        experiment = self.experiment(run)
        whole = self.observe(1_100, run, experiment, "whole", observation("violated"))
        incremental = self.observe(1_200, run, experiment, "incremental", observation("satisfied"))
        control = self.observe(1_300, run, experiment, "control",
                               observation("satisfied", conditions=[UNRESTRICTED]))
        self.assertTrue(whole["qualifying"] and incremental["qualifying"] and control["qualifying"])

        concluded = self.conclude(1_400, run, experiment, preferred_arm="incremental",
                                  basis=[{"source": "attempt", "attempt_id": incremental["attempt_id"]},
                                         {"source": "attempt", "attempt_id": whole["attempt_id"]}],
                                  pending_criteria=["Production memory limit"])
        self.assertEqual(concluded["disposition"], "experiment_concluded", concluded)

        status = self.report(1_500, run)["experiments"][0]
        self.assertEqual(status["state"], "concluded")
        self.assertEqual(status["integration"], "pending_approval")
        comparison = status["comparison"]
        self.assertTrue(comparison["comparable"])
        self.assertEqual(comparison["control"], "exercised")
        self.assertEqual({arm["arm"]: arm["status"] for arm in comparison["arms"]},
                         {"whole": "violates", "incremental": "satisfies", "control": "satisfies"})
        self.assertEqual(status["budgets"][0]["usage"], {
            "state": "counted", "settled": 3, "outstanding": 0, "released": 0, "available": 1,
            "breached": False,
        })
        self.assertEqual(self.send(1_500, request("inspect", run_id=run))["attempts"], [])

    def test_an_attempt_under_other_conditions_does_not_qualify(self):
        run = self.open_run()
        experiment = self.experiment(run)
        recorded = self.observe(1_100, run, experiment, "whole",
                                observation("satisfied", conditions=[UNRESTRICTED]))
        self.assertEqual((recorded["comparable"], recorded["qualifying"]), (False, False))
        refused = self.conclude(1_200, run, experiment, preferred_arm="whole",
                                basis=[{"source": "attempt", "attempt_id": recorded["attempt_id"]}])
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertFalse(self.report(1_200, run)["experiments"][0]["comparison"]["comparable"])

    def test_shared_effects_are_not_admitted_and_the_question_stays_open(self):
        run = self.open_run()
        refused = self.submit(1_000, run, kind="open_experiment",
                              protocol=protocol(effects={"kind": "shared", "description": "The team bucket"}))
        self.assertEqual(refused["disposition"], "experiment_not_admitted", refused)
        self.assertEqual(refused["reason"], {"reason": "shared_effects", "description": "The team bucket"})
        admitted = self.admit(1_100, run, refused["experiment_id"], "whole")
        self.assertEqual(admitted["disposition"], "conflict", admitted)

        local = self.experiment(run, effects={"kind": "read_only"})
        recorded = self.observe(1_200, run, local, "whole", observation("satisfied"))
        self.assertTrue(recorded["qualifying"], recorded)
        status = self.report(1_300, run)["experiments"]
        self.assertEqual([item["state"] for item in status], ["not_admitted", "open"])

    def test_an_unbounded_protocol_is_rejected(self):
        run = self.open_run()
        rejected = self.submit(1_000, run, kind="open_experiment", protocol=protocol(budgets=[]))
        self.assertEqual(rejected["disposition"], "rejected", rejected)

    def test_an_exhausted_attempts_ceiling_stops_admission(self):
        run = self.open_run()
        experiment = self.experiment(run, budgets=[{"id": "tries", "unit": "attempts", "limit": 1}])
        self.observe(1_100, run, experiment, "whole", observation("satisfied"))
        stopped = self.admit(1_200, run, experiment, "incremental")
        self.assertEqual(stopped["disposition"], "experiment_stopped", stopped)
        self.assertEqual(stopped["stop"], {"reason": "budget_exhausted", "budget_id": "tries",
                                           "limit": 1, "used": 1})
        again = self.admit(1_300, run, experiment, "incremental")
        self.assertEqual(again["disposition"], "conflict", again)

    def test_a_time_limit_stops_admission_and_keeps_partial_observations(self):
        window = {"id": "window", "governs": "new_launches",
                  "limit": {"measure": "elapsed", "duration_ms": 500}}
        work = {"id": "work", "governs": "running_work",
                "limit": {"measure": "elapsed", "duration_ms": 100}}
        run = self.open_run()
        experiment = self.experiment(run, budgets=[], deadlines=[window, work])
        admitted = self.admit(1_100, run, experiment, "whole")
        late = self.record(1_300, run, experiment, admitted["attempt_id"], observation(
            "stopped", effects=[{"id": "tmp", "description": "target/experiment/big.bin"}]))
        self.assertEqual(late["disposition"], "experiment_attempt_recorded", late)
        self.assertEqual((late["stopped_by"], late["qualifying"]), (["work"], False))

        stopped = self.admit(1_500, run, experiment, "incremental")
        self.assertEqual(stopped["disposition"], "experiment_stopped", stopped)
        self.assertEqual(stopped["stop"], {"reason": "deadline_expired", "deadline_ids": ["window"],
                                           "observed_at_ms": 1_500})

        status = self.report(1_600, run)["experiments"][0]
        self.assertEqual(status["attempts"][0]["observation"]["outcome"], "stopped")
        self.assertEqual(status["comparison"]["arms"][0]["status"], "stopped")
        deadlines = {deadline["id"]: deadline for deadline in status["deadlines"]}
        self.assertEqual(deadlines["window"]["subjects"], [{"expires_at_ms": 1_500, "state": "expired"}])
        self.assertEqual(deadlines["work"]["measured_from"], "attempt_admitted")
        self.assertEqual(deadlines["work"]["subjects"][0]["state"], "expired")

        pending = self.conclude(1_700, run, experiment, basis=[])
        self.assertEqual(pending["disposition"], "pending", pending)
        reconciled = self.submit(1_700, run, kind="reconcile_experiment_effect", experiment_id=experiment,
                                 effect_id="tmp", outcome={"outcome": "removed"})
        self.assertEqual(reconciled["disposition"], "experiment_effect_reconciled", reconciled)
        self.assertEqual(reconciled["state"], {"state": "removed"})
        concluded = self.conclude(1_800, run, experiment, basis=[],
                                  unresolved=["The whole read was stopped before it finished"])
        self.assertEqual(concluded["disposition"], "experiment_concluded", concluded)

    def test_an_expired_run_launch_window_refuses_new_experiments(self):
        window = {"id": "window", "governs": "new_launches",
                  "limit": {"measure": "calendar", "expires_at_ms": 1_200}}
        run = self.open_run(deadlines=[window])
        refused = self.submit(1_300, run, kind="open_experiment", protocol=protocol())
        self.assertEqual(refused["disposition"], "experiment_not_admitted", refused)
        self.assertEqual(refused["reason"], {"reason": "run_deadline_expired", "deadline_ids": ["window"],
                                             "observed_at_ms": 1_300})

    def test_a_write_outside_the_grant_stops_the_experiment(self):
        run = self.open_run()
        experiment = self.experiment(run, effects={"kind": "read_only"})
        recorded = self.observe(1_100, run, experiment, "whole",
                                observation("satisfied", writes=["src/lib.rs"]))
        self.assertEqual(recorded["outside_grant"], ["src/lib.rs"])
        self.assertFalse(recorded["qualifying"])
        self.assertEqual(recorded["stop"], {"reason": "outside_grant", "attempt_id": recorded["attempt_id"],
                                            "writes": ["src/lib.rs"]})

        scratch = self.experiment(run)
        inside = self.observe(1_200, run, scratch, "whole",
                              observation("satisfied", writes=["target/experiment/out.bin"]))
        self.assertTrue(inside["qualifying"], inside)
        escape = self.observe(1_300, run, scratch, "incremental",
                              observation("satisfied", writes=["target/experiment/../../src/lib.rs"]))
        self.assertEqual(escape["outside_grant"], ["target/experiment/../../src/lib.rs"])

    def test_a_setup_failure_leaves_feasibility_unresolved(self):
        run = self.open_run()
        experiment = self.experiment(run)
        self.observe(1_100, run, experiment, "whole", observation("setup_failure"))
        self.observe(1_200, run, experiment, "control",
                     observation("violated", conditions=[UNRESTRICTED]))
        comparison = self.report(1_300, run)["experiments"][0]["comparison"]
        statuses = {arm["arm"]: arm["status"] for arm in comparison["arms"]}
        self.assertEqual(statuses, {"whole": "feasibility_unresolved", "incremental": "not_observed",
                                    "control": "violates"})
        self.assertEqual(comparison["control"], "exercised")

    def test_a_preferred_arm_needs_support_from_the_basis(self):
        run = self.open_run()
        experiment = self.experiment(run)
        violated = self.observe(1_100, run, experiment, "whole", observation("violated"))
        unsupported = self.conclude(1_200, run, experiment, preferred_arm="whole",
                                    basis=[{"source": "attempt", "attempt_id": violated["attempt_id"]}])
        self.assertEqual(unsupported["disposition"], "rejected", unsupported)
        control = self.conclude(1_200, run, experiment, preferred_arm="control", basis=[])
        self.assertEqual(control["disposition"], "rejected", control)
        unknown = self.conclude(1_200, run, experiment, basis=[{"source": "check", "attempt_id": "missing"}])
        self.assertEqual(unknown["disposition"], "rejected", unknown)

    def test_a_clock_behind_the_last_reading_leaves_admission_pending(self):
        window = {"id": "window", "governs": "new_launches",
                  "limit": {"measure": "calendar", "expires_at_ms": 9_000}}
        run = self.open_run()
        experiment = self.experiment(run, budgets=[], deadlines=[window])
        pending = self.admit(900, run, experiment, "whole")
        self.assertEqual(pending["disposition"], "pending", pending)
        admitted = self.admit(1_100, run, experiment, "whole")
        self.assertEqual(admitted["disposition"], "experiment_attempt_admitted", admitted)
        status = self.report(1_100, run)["experiments"][0]
        self.assertEqual(status["deadlines"][0]["subjects"][0]["state"], "open")


if __name__ == "__main__":
    unittest.main()
