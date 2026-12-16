"""The Haydn home is the one owner of the environment (ADR 0071), and the agent is told so.

0.7.0 answered `no_runner` with "add .haydn/Containerfile" (a repository path it ignored)
while the skill said the home, and offered `approve_automatically` for the same attempt.
A fake container client on PATH makes automatic approval available without a container engine.
"""

import json
import os
from pathlib import Path
import re
import stat
import subprocess
import unittest
import uuid

from conformance import docker_argv, request
from continuity import ContinuityCase, policy

ROOT = Path(__file__).resolve().parent.parent


class EnvironmentOwner(ContinuityCase):
    def setUp(self):
        super().setUp()
        # A container client that answers is all automatic approval needs to be offered.
        engine = self.folder / "engine"
        engine.mkdir()
        client = engine / "docker"
        client.write_text(
            '#!/bin/sh\ncase "$1" in version) exit 0;; context) echo "unix://%s";; esac\n'
            % (engine / "s"))
        client.chmod(client.stat().st_mode | stat.S_IXUSR)
        self.env = {**self.env, "PATH": f"{engine}:/usr/bin:/bin"}
        self.configure("")
        self.commit(policy(extra='[verification]\nisolation = "container"\n'))
        self.branch("task/env")
        self.home = self.fixture.home()

    def continued(self, run):
        return self.fixture.cli(
            "continue", "--store", self.fixture.store, "--run", run,
            "--request-id", str(uuid.uuid4()), "--max-transitions", "10", env=self.env)

    def test_an_attempt_with_no_environment_is_never_offered_for_approval(self):
        run = self.open()
        self.reserve(run)
        action = self.status(run)["next_action"]
        self.assertEqual(action["action"], "define_environment", action)
        self.assertEqual(action["home"], str(self.home))
        self.assertIn(str(self.home), action["reason"])
        self.assertNotIn(".haydn/Containerfile", action["reason"])
        self.assertEqual(action["command"]["actor"], "agent")
        self.assertEqual(action["command"]["argv"][1], "check")
        result = self.continued(run)
        report = json.loads(result.stdout)
        self.assertEqual(report["next_action"]["action"], "define_environment", report)
        self.assertEqual(report["transitions"], [])
        self.assertIn(str(self.home), result.stderr)
        self.assertNotIn(".haydn/Containerfile", result.stderr)
        self.assertEqual(self.status(run)["current_attempt"]["disposition"], "reserved")

    def test_once_the_home_defines_the_environment_the_attempt_is_approved_by_continue(self):
        self.fixture.write_home("Containerfile", "FROM scratch\n")
        self.fixture.adopt_home()
        run = self.open()
        self.reserve(run)
        self.assertEqual(self.status(run)["next_action"]["action"], "approve_automatically")

    def test_a_legacy_containerfile_moves_into_a_home_that_has_none(self):
        legacy = self.fixture.repo / ".haydn" / "Containerfile"
        legacy.parent.mkdir()
        legacy.write_text("FROM legacy\n")
        self.fixture.git("add", "-f", ".haydn/Containerfile")
        advice = self.advice()
        self.assertIn(str(self.home), advice)
        self.assertIn(".haydn/Containerfile to Containerfile", advice)
        self.assertEqual((self.home / "Containerfile").read_text(), "FROM legacy\n")
        self.assertTrue(legacy.exists(), "nothing is deleted from the repository")
        author = subprocess.check_output(
            ["/usr/bin/git", "-C", self.home, "log", "-1", "--format=%an"], text=True).strip()
        self.assertEqual(author, "Haydn")
        self.assertNotIn("moved", self.advice() or "", "it is said once")
        # The environment the home now holds is the one the attempt sees.
        run = self.open()
        self.reserve(run)
        self.assertEqual(self.status(run)["next_action"]["action"], "approve_automatically")

    def test_a_legacy_file_the_home_already_has_differently_is_not_overwritten(self):
        self.fixture.write_home("Containerfile", "FROM home\n")
        legacy = self.fixture.repo / ".haydn" / "Containerfile"
        legacy.parent.mkdir()
        legacy.write_text("FROM legacy\n")
        self.fixture.git("add", "-f", ".haydn/Containerfile")
        advice = self.advice()
        self.assertEqual((self.home / "Containerfile").read_text(), "FROM home\n")
        self.assertIn("differs", advice)
        self.assertIn(str(self.home), advice)

    def test_the_shipped_text_adopts_when_the_command_runs(self):
        """`revise-policy --adopt-home` applies when the agent runs it (ADR 0106); the prose never sends it to the chat."""
        for name in ("references/coordinator.md", "references/environment.md"):
            text = (ROOT / "plugin" / name).read_text(encoding="utf-8")
            adopting = [line for line in text.splitlines() if "--adopt-home" in line]
            self.assertTrue(adopting, name)
            for line in adopting:
                self.assertIn("adopts", line, f"{name}: {line}")
                self.assertNotIn("chat", line, f"{name}: {line}")

    def test_no_shipped_text_puts_the_environment_in_the_repository(self):
        """The no_runner message and the skill agree because neither names a repository path."""
        offenders = []
        for path in sorted((ROOT / "plugin").rglob("*.md")):
            text = path.read_text(encoding="utf-8")
            for found in re.finditer(r"\.haydn/(Containerfile|Dockerfile|environment\.toml)", text):
                offenders.append(f"{path.relative_to(ROOT)}: {found.group(0)}")
        self.assertEqual(offenders, [])
        skill = (ROOT / "plugin/skills/environment/SKILL.md").read_text(encoding="utf-8")
        self.assertIn("scripts/haydn home", skill)


@unittest.skipUnless(os.environ.get("HAYDN_TEST_RUNNER"), "requires a local Docker runner")
class BaseFollowsTheHome(ContinuityCase):
    """A run's base is measured in the environment its candidates are (owner decision).

    The base moves to the home's environment when that changed, so a comparison never mixes
    environments and old receipts of the base stop counting; other home edits leave it alone.
    """

    def containerfile(self, label):
        return f"FROM haydn-test-base:local\nLABEL version={label}\n"

    def setUp(self):
        super().setUp()
        runner = json.loads(os.environ["HAYDN_TEST_RUNNER"])
        image = dict(zip(runner[::2], runner[1::2]))["--runner-image"]
        # A local tag, so the build needs no registry.
        subprocess.check_call([*docker_argv(runner), "tag", image, "haydn-test-base:local"])
        self.configure("")
        self.commit()
        self.branch("task/env")
        self.fixture.write_home("Containerfile", self.containerfile(1))
        self.fixture.adopt_home()
        self.run_id = self.open()

    def inspect(self):
        return self.fixture.request(request("inspect", run_id=self.run_id))

    def file(self, tree, name):
        return self.fixture.git("cat-file", "blob", f"{tree}:{name}")

    def check(self, *argv):
        return self.fixture.cli(
            "check", "--store", self.fixture.store, "--run", self.run_id, "unit", *argv,
            check=False, env=self.env)

    def test_the_base_and_a_candidate_are_both_checked_in_the_new_environment(self):
        # The base is measured in the environment the run began with.
        old_base = self.inspect()["baseline"]
        self.assertEqual(json.loads(self.check("--subject", old_base).stdout)["attempt"]["state"],
                         "finished")
        before = self.inspect()["attempts"][-1]["environment"]["definition"]
        # The home's environment changes mid-run.
        self.fixture.write_home("Containerfile", self.containerfile(2))
        (self.fixture.repo / "feature.txt").write_text("the change\n")
        candidate = self.check()
        self.assertIn("measures the run's base again", candidate.stderr)
        base = self.inspect()["baseline"]
        self.assertNotEqual(base, old_base, "the base did not follow the home's environment")
        measured = self.check("--subject", base)
        for done in (candidate, measured):
            self.assertNotIn("environment_cause", done.stdout)
            self.assertEqual(json.loads(done.stdout)["attempt"]["outcome"], "command_succeeded")
        attempts = self.inspect()["attempts"]
        candidate_attempt, base_attempt = attempts[-2], attempts[-1]
        self.assertEqual(base_attempt["subject"], base)
        self.assertNotEqual(candidate_attempt["subject"], base)
        # Both ran in the new identity, and the old receipt is of the old one.
        self.assertEqual(
            candidate_attempt["environment"]["definition"],
            base_attempt["environment"]["definition"])
        self.assertNotEqual(base_attempt["environment"]["definition"], before)
        self.assertIn("version=2", self.file(base_attempt["subject"], ".haydn/Containerfile"))
        self.assertEqual(
            self.file(base_attempt["subject"], ".haydn/home"),
            self.file(candidate_attempt["subject"], ".haydn/home"))
        # The base moving to the new environment is no change of the delivery target.
        previewed = self.fixture.request(request(
            "inspect", run_id=self.run_id, delivery_subject=candidate_attempt["subject"]))
        self.assertNotIn("target", {b["requirement"] for b in previewed["evidence"]["blockers"]})

    def test_it_is_said_once_and_a_home_edit_that_is_no_environment_leaves_the_base(self):
        self.fixture.write_home("Containerfile", self.containerfile(2))
        self.assertIn("measures the run's base again", self.check().stderr)
        moved = self.inspect()["baseline"]
        self.assertNotIn("measures the run's base again", self.check().stderr)
        self.fixture.write_home("levers/note.txt", "not the environment\n")
        self.assertNotIn("measures the run's base again", self.check().stderr)
        self.assertEqual(self.inspect()["baseline"], moved)


if __name__ == "__main__":
    unittest.main()
