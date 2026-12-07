"""Text Haydn ships to the agent addresses the agent (DevX): the user never
runs a haydn command, and the one step only the user can do, signing in to
GitHub in a browser, is asked of them in the chat."""

import re
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parent.parent
AGENTS = (ROOT / "plugin" / "AGENTS.md").read_text(encoding="utf-8")


class AgentAddressedTests(unittest.TestCase):
    def test_agents_md_has_the_agent_run_every_command_and_name_what_weakens_the_checks(self):
        flat = " ".join(AGENTS.split())
        self.assertIn("is yours to run", flat)
        # Commands apply when the agent runs them (ADR 0106): no request is put to the user.
        self.assertNotIn("put it to the user in the chat", flat)
        self.assertIsNone(re.search(r"\bap-", flat))
        # A change that weakens how the work is judged is named in the report.
        self.assertIn("weaken", flat)
        # Marking ready and merging stay the user's: the agent leaves a draft and says so.
        self.assertIn("ready", flat)
        self.assertIn("merg", flat)
        for handed_over in ("show the exact command", "wait for the operator", "only the operator"):
            self.assertNotIn(handed_over, flat)

    def test_agents_md_never_hands_the_user_a_haydn_command(self):
        flat = " ".join(AGENTS.split())
        self.assertIsNone(re.search(r"\b(?:the )?(?:user|operator) (?:runs|should run|can run|adopts it with)\b", flat))
        self.assertIsNone(re.search(r"at an interactive terminal", flat))

    def test_the_gh_sign_in_is_named_in_the_report_and_never_asked_in_the_chat(self):
        cli = (ROOT / "plugin" / "references" / "cli.md").read_text(encoding="utf-8")
        self.assertNotIn("ask the user in the chat to sign in", cli)
        self.assertNotIn("only they can install `gh`", cli)


if __name__ == "__main__":
    unittest.main()
