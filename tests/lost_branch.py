"""A run whose branch no longer exists is not open work (ADR 0103).

CONG, 0.7.0: two runs were left open on a deleted branch; the next session start listed them
among 21 open runs and said "Do not pick one yourself". Haydn now cancels such a run by
itself, deletes nothing, and tells the agent once.
"""

import json
import sqlite3
import subprocess
import unittest

from continuity import ContinuityCase


class LostBranch(ContinuityCase):
    def setUp(self):
        super().setUp()
        self.commit()

    def run_on(self, branch):
        self.branch(branch)
        return self.open()

    def delete(self, *branches):
        self.fixture.git("switch", "-q", "main")
        for branch in branches:
            self.fixture.git("branch", "-D", branch)

    def test_runs_left_on_a_deleted_branch_are_cancelled_and_reported_once(self):
        first, second = self.run_on("task/one"), None
        self.fixture.git("switch", "-q", "main")
        second = self.run_on("task/two")
        self.delete("task/one", "task/two")
        advice = self.advice()
        self.assertNotIn("Do not pick one yourself", advice)
        self.assertIn("cancelled 2 runs whose branch no longer exists", advice)
        for run in (first, second):
            self.assertIn(run[:8], advice)
        self.assertIn("Nothing was deleted", advice)
        self.assertNotIn("cancelled", self.advice() or "", "it is said once")
        for run in (first, second):
            status = self.status(run)
            self.assertEqual(status["status"], "cancelled")
            self.assertIn("no longer exists", status["cancelled"]["reason"])

    def test_a_run_on_a_branch_that_exists_is_left_alone(self):
        live = self.run_on("task/live")
        self.fixture.git("switch", "-q", "main")
        gone = self.run_on("task/gone")
        self.delete("task/gone")
        advice = self.advice()
        self.assertIn(gone[:8], advice)
        self.assertIn("cancelled 1 run whose", advice)
        self.assertNotIn(live[:8], advice.split("cancelled")[1].split("Nothing")[0])
        self.assertEqual(self.status(live)["status"], "select_verifier")

    def test_status_cancels_a_run_whose_branch_was_deleted_during_the_session(self):
        run = self.run_on("task/mid")
        self.delete("task/mid")
        result = subprocess.run(
            [str(__import__("conformance").BINARY), "status", "--store", str(self.fixture.store),
             "--run", run],
            cwd=self.fixture.repo, capture_output=True, text=True, env=self.env, check=True)
        self.assertIn("cancelled 1 run", result.stderr)
        self.assertEqual(json.loads(result.stdout)["status"], "cancelled")

    def test_a_verified_run_whose_branch_is_gone_is_archived_keeping_its_outputs(self):
        self.commit(toml=(
            'schema_version = 1\n[[verifications]]\nid = "unit"\nstage = "verify"\n'
            'argv = ["/bin/sh", "test.sh"]\ncriterion = "CONTRIBUTING.md"\n'))
        self.branch("task/done")
        run = self.open()
        self.approve(run, self.reserve(run), "--runtime", "process")
        self.assertEqual(self.finish(run)["current_attempt"]["outcome"], "command_succeeded")
        self.assertEqual(self.status(run)["status"], "verified")
        self.delete("task/done")
        advice = self.advice()
        self.assertIn("archived 1 run whose branch no longer exists", advice)
        self.assertIn(run[:8], advice)
        self.assertEqual(self.status(run)["status"], "archived")
        listed = json.loads(self.fixture.cli(
            "runs", "list", "--store", self.fixture.store, env=self.env).stdout)["runs"]
        closed = next(item for item in listed if item["run_id"] == run)["closed"]
        self.assertIn("task/done no longer exists", closed)
        with sqlite3.connect(self.fixture.store) as database:
            kept = database.execute(
                "SELECT count(*) FROM artifact_references WHERE run_id=?", (run,)).fetchone()[0]
        self.assertGreater(kept, 0, "the archive keeps the run's outputs")
        self.assertNotIn("archived", self.advice() or "", "it is said once")


if __name__ == "__main__":
    unittest.main()
