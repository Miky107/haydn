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

from continuity import ContinuityCase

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
        self.commit()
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

    def test_the_shipped_text_adopts_through_the_chat_as_the_command_does(self):
        """tests/hooks.py shows `revise-policy --adopt-home` asking in the chat; the prose must say so."""
        for name in ("references/coordinator.md", "references/environment.md"):
            text = (ROOT / "plugin" / name).read_text(encoding="utf-8")
            adopting = [line for line in text.splitlines() if "--adopt-home" in line]
            self.assertTrue(adopting, name)
            for line in adopting:
                self.assertIn("chat", line, f"{name}: {line}")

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


if __name__ == "__main__":
    unittest.main()
