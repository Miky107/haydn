"""Text Haydn ships to the agent addresses the agent (DevX): the user never
runs a haydn command, and the one step only the user can do, signing in to
GitHub in a browser, is asked of them in the chat."""

import re
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parent.parent
AGENTS = (ROOT / "plugin" / "AGENTS.md").read_text(encoding="utf-8")


class AgentAddressedTests(unittest.TestCase):
    def test_agents_md_has_the_agent_run_operator_commands_and_ask_in_the_chat(self):
        flat = " ".join(AGENTS.split())
        self.assertIn("is yours to run", flat)
        self.assertIn("put it to the user in the chat", flat)
        for handed_over in ("show the exact command", "wait for the operator", "only the operator"):
            self.assertNotIn(handed_over, flat)

    def test_agents_md_never_hands_the_user_a_haydn_command(self):
        flat = " ".join(AGENTS.split())
        self.assertIsNone(re.search(r"\b(?:the )?(?:user|operator) (?:runs|should run|can run|adopts it with)\b", flat))
        self.assertIsNone(re.search(r"at an interactive terminal", flat))

    def test_the_gh_sign_in_is_asked_of_the_user_in_the_chat(self):
        cli = (ROOT / "plugin" / "references" / "cli.md").read_text(encoding="utf-8")
        self.assertIn("ask the user in the chat to sign in with `gh auth login`", cli)
        self.assertNotIn("only they can install `gh`", cli)


if __name__ == "__main__":
    unittest.main()
