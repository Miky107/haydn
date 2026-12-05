"""A command that does not exist says which one does what was meant.

The intents are the ones agents typed in real sessions (CODEX L104 `verifier
list`, PROD L2972 `run close`); each hint names a command that exists, which
the unit test over the command tree also holds.
"""

import subprocess
import unittest

from conformance import BINARY


def refused(*argv):
    result = subprocess.run([BINARY, *argv], capture_output=True, text=True, timeout=30)
    assert result.returncode != 0, argv
    return result.stderr


class HintTests(unittest.TestCase):
    def test_listing_verifiers_points_at_status(self):
        stderr = refused("verifier", "list")
        self.assertIn("`haydn status` lists the run's verifiers", stderr)
        self.assertNotIn("preview", stderr)

    def test_closing_a_run_points_at_run_archive(self):
        stderr = refused("run", "close")
        self.assertIn("`haydn run archive` closes a settled run", stderr)
        self.assertIn("Usage: haydn run", stderr)

    def test_an_unknown_word_without_an_intent_keeps_the_nearest_spelling(self):
        self.assertIn("a similar subcommand exists: 'archive'", refused("run", "archivee"))


if __name__ == "__main__":
    unittest.main()
