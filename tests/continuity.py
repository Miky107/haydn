"""Using Haydn again and again: what a new session is told (ADR 0055), and
what the operator confirms once (ADR 0056, the `[runner]` config).
"""

import json
import os
from pathlib import Path
import tempfile
import unittest
import uuid

from conformance import Fixture, opening, request

TARGET = "refs/haydn-test/target"
RUNNER = os.environ.get("HAYDN_TEST_RUNNER")


def policy(argv='["/bin/sh", "test.sh"]', extra=""):
    return (
        "schema_version = 1\n"
        f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = ["unit"]\nindependent_review = false\n'
        '[[verifications]]\nid = "unit"\nstage = "verify"\n'
        f'argv = {argv}\ncriterion = "CONTRIBUTING.md"\n' + extra
    )


class ContinuityCase(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-continuity-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.env = {**os.environ, "XDG_CONFIG_HOME": str(self.folder / "config")}

    def commit(self, toml=None, script="true\n"):
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({
            ".haydn.toml": toml or policy(),
            "CONTRIBUTING.md": "Run the unit check before delivery.\n",
            "test.sh": script,
        })
        commit = git("commit-tree", git("write-tree"), "-m", "baseline")
        git("update-ref", "HEAD", commit)
        git("update-ref", TARGET, commit)
        return git("rev-parse", "HEAD^{tree}")

    def branch(self, name):
        self.fixture.git("switch", "-q", "-c", name)

    def open(self):
        opened = opening("HEAD")
        opened["input"]["scope"] = []
        return self.fixture.request(opened)["run_id"]

    def advice(self, store=None):
        output = self.fixture.cli(
            "hook", "session-start", "--store", store or self.fixture.store,
            payload=json.dumps({"cwd": str(self.fixture.repo), "source": "startup"}),
            env=self.env,
        ).stdout
        if not output.strip():
            return None
        return json.loads(output)["hookSpecificOutput"]["additionalContext"]

    def status(self, run):
        return json.loads(self.fixture.cli(
            "status", "--store", self.fixture.store, "--run", run, env=self.env).stdout)

    def reserve(self, run, subject="HEAD"):
        revision = self.fixture.request(request("inspect", run_id=run))["revision"]
        reply = self.fixture.request(request(
            "submit", run_id=run, expected_revision=revision,
            input={"kind": "reserve", "verifier": "unit", "subject": subject},
        ))
        self.assertEqual(reply["disposition"], "reserved", reply)
        return reply["attempt_id"]

    def approve(self, run, attempt, *flags):
        return self.fixture.confirm(
            ("approve", "--store", self.fixture.store, "--run", run, "--attempt", attempt, *flags),
            "approve", env=self.env,
        )

    def finish(self, run):
        """Take the next action until the latest attempt has a receipt."""
        for _ in range(20):
            report = json.loads(self.fixture.cli(
                "continue", "--store", self.fixture.store, "--run", run,
                "--request-id", str(uuid.uuid4()), "--max-transitions", "10", env=self.env).stdout)
            if self.status(run)["current_attempt"]["disposition"] == "finished":
                return self.status(run)
        self.fail(report)


class SessionStartTests(ContinuityCase):
    def test_a_repository_with_verifiers_and_no_run_asks_for_one(self):
        self.commit()
        missing = self.folder / "none" / "runs.sqlite3"
        for store in (missing, None):
            advice = self.advice(store)
            self.assertIn("no run is open", advice)
            self.assertIn("unit", advice)
        self.assertFalse(missing.exists())

    def test_hooks_turned_off_say_nothing(self):
        self.commit(policy(extra="[hooks]\nenabled = false\n"))
        self.assertIsNone(self.advice())

    def test_the_only_run_of_this_branch_is_continued(self):
        self.commit()
        self.branch("task/one")
        run = self.open()
        advice = self.advice()
        self.assertIn(f"continue --store {self.fixture.store} --run {run}", advice)
        self.assertIn("`select_verifier`", advice)
        self.assertIn("without asking for its ID", advice)

    def test_two_runs_of_a_branch_are_the_users_choice(self):
        self.commit()
        self.branch("task/one")
        runs = [self.open(), self.open()]
        advice = self.advice()
        for run in runs:
            self.assertIn(run, advice)
        self.assertIn("Do not pick one yourself", advice)
        self.assertNotIn("without asking", advice)

    def test_a_run_of_another_branch_is_only_listed(self):
        self.commit()
        self.branch("task/one")
        run = self.open()
        self.branch("task/two")
        advice = self.advice()
        self.assertIn(run, advice)
        self.assertIn("Do not pick one yourself", advice)

    def test_the_default_branch_binds_nothing(self):
        self.commit()
        self.fixture.git("symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main")
        self.open()
        self.assertIn("Do not pick one yourself", self.advice())


class RunnerConfigTests(ContinuityCase):
    def setup_runner(self, *flags):
        return self.fixture.confirm(("setup", "runner", *flags), "save", env=self.env)

    def test_a_toolchain_the_operator_names_is_found_by_a_host_process(self):
        tools = self.folder / "tools"
        tools.mkdir()
        tool = tools / "haydn-test-tool"
        tool.write_text("#!/bin/sh\necho found\n", encoding="utf-8")
        tool.chmod(0o755)
        self.commit(policy(), script="haydn-test-tool\n")
        self.branch("task/tool")
        saved = self.setup_runner("--path", str(tools))
        self.assertEqual(saved["runner"]["path"], [str(tools)])
        run = self.open()
        approved = self.approve(run, self.reserve(run), "--runtime", "process")
        self.assertEqual(approved["runner"], f"process:host+{tools}")
        report = self.finish(run)
        self.assertEqual(report["current_attempt"]["outcome"], "command_succeeded", report)

    def test_settings_for_one_repository_leave_the_default(self):
        self.commit()
        self.setup_runner("--path", "/opt/default")
        saved = self.setup_runner("--repo", str(self.fixture.repo), "--tool", "git")
        self.assertEqual(saved["runner"]["path"], ["/opt/default"])
        [entry] = saved["runner"]["repository"]
        self.assertEqual(entry["root"], str(self.fixture.repo.resolve()))

    def test_a_host_process_gets_no_standing_approval(self):
        self.commit()
        self.branch("task/one")
        run = self.open()
        attempt = self.reserve(run)
        refused = self.fixture.cli(
            "approve", "--store", self.fixture.store, "--run", run, "--attempt", attempt,
            "--runtime", "process", "--standing", "3", check=False, env=self.env)
        self.assertNotEqual(refused.returncode, 0)
        self.assertEqual(self.status(run)["current_attempt"]["disposition"], "reserved")


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class ContainerContinuityTests(ContinuityCase):
    def test_one_approval_carries_a_task_through_new_candidates(self):
        runner = json.loads(RUNNER)
        options = dict(zip(runner[::2], runner[1::2]))
        self.commit(script="exit 1\n")
        self.branch("task/fix")
        self.fixture.confirm(
            ("setup", "runner", "--docker-bin", options["--docker-bin"],
             "--docker-socket", options["--docker-socket"], "--image", options["--runner-image"]),
            "save", env=self.env)
        run = self.open()
        first = self.reserve(run)
        command = self.status(run)["next_action"]["command"]["argv"]
        self.assertNotIn("--docker-bin", command)
        self.approve(run, first, "--standing", "2")
        self.assertEqual(self.finish(run)["current_attempt"]["outcome"], "command_failed")

        # The agent fixes the candidate; no confirmation is asked again.
        fixed = self.fixture.tree({"test.sh": "true\n"})
        self.reserve(run, fixed)
        status = self.status(run)
        self.assertEqual(status["current_attempt"]["disposition"], "approved", status)
        self.assertTrue(status["current_attempt"]["standing_approval"])
        self.assertEqual(status["standing_approvals"][0]["remaining"], 1)
        done = self.finish(run)
        self.assertEqual(done["current_attempt"]["outcome"], "command_succeeded", done)
        self.assertEqual(done["next_action"]["action"], "deliver")
        self.assertIn("without asking", self.advice())

        revoked = json.loads(self.fixture.cli(
            "revoke-standing", "--store", self.fixture.store, "--run", run).stdout)
        self.assertEqual(len(revoked["revoked"]), 1)
        self.reserve(run, fixed)
        self.assertEqual(self.status(run)["current_attempt"]["disposition"], "reserved")


if __name__ == "__main__":
    unittest.main()
