"""Text Haydn ships to the agent addresses the agent (DevX): the user never
runs a haydn command, and the one step only the user can do, signing in to
GitHub in a browser, is asked of them in the chat."""

import re
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parent.parent
AGENTS = (ROOT / "plugin" / "AGENTS.md").read_text(encoding="utf-8")

# "operator" is the agent: an operator command is one the agent runs and that
# applies. These phrases make it a person who decides, approves or must be told.
PERSON_OPERATOR = re.compile(
    r"\b(?:only (?:by )?the operator|(?:wait|waits|waiting) for the operator"
    r"|(?:to|for) the operator\b(?!'s| command)|the operator(?:'s (?:decision|reason|call)"
    r"| (?:asks|reviews|provides|saw|would|decides|approves|changes))"
    r"|an operator (?:changes|decides|reviews))",
    re.IGNORECASE,
)
# The agent finds the run itself; it never has the user supply an ID.
ASKS_FOR_A_RUN = re.compile(
    r"\b(?:take|takes|get|gets|ask for|asks for)\b[^.]{0,30}\bID from the user\b|\bso the user can choose\b"
    r"|\ban ambiguous choice is theirs\b|\bIf it is ambiguous, ask\b",
    re.IGNORECASE,
)
# A role is delegated to for a reason (permissions, independence, its own
# context), never because a general-purpose agent is forbidden.
FORBIDS_GENERAL_PURPOSE = re.compile(r"\bnever a general-purpose one\b", re.IGNORECASE)


def shipped_markdown():
    plugin = ROOT / "plugin"
    for path in sorted(plugin.rglob("*.md")):
        if not path.is_symlink():
            yield path.relative_to(ROOT), " ".join(path.read_text(encoding="utf-8").split())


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

    def test_operator_never_means_a_person_who_decides(self):
        for text in (
            "Raising the limit is the operator's decision.",
            "waivable only by the operator",
            "so report it to the operator.",
            "a policy change for the operator",
            "upgrade only when the operator asks",
            "The operator reviews that file.",
            "use what the operator provides",
            "after an operator changes the hold",
        ):
            self.assertTrue(PERSON_OPERATOR.search(text), text)
        for text in (
            "An operator command is yours to run; it applies.",
            "`status` names the operator's `decide` commands.",
            "Keep it in the operator's memory.",
            "Run the command for the operator command list.",
        ):
            self.assertIsNone(PERSON_OPERATOR.search(text), text)
        found = [f"{path}: {m.group(0)}" for path, text in shipped_markdown() for m in PERSON_OPERATOR.finditer(text)]
        self.assertEqual(found, [])

    def test_the_agent_never_asks_the_user_for_a_run_id(self):
        for text in (
            "Take that ID from the user or from the latest output.",
            "take its ID from the user; `runs list` shows what the store holds",
            "so the user can choose",
            "If it is ambiguous, ask.",
        ):
            self.assertTrue(ASKS_FOR_A_RUN.search(text), text)
        self.assertIsNone(ASKS_FOR_A_RUN.search("Never ask for a run ID."))
        found = [str(path) for path, text in shipped_markdown() if ASKS_FOR_A_RUN.search(text)]
        self.assertEqual(found, [])

    def test_no_role_is_mandated_by_forbidding_a_general_purpose_agent(self):
        self.assertTrue(FORBIDS_GENERAL_PURPOSE.search("loads `haydn:worker`, never a general-purpose one."))
        found = [str(path) for path, text in shipped_markdown() if FORBIDS_GENERAL_PURPOSE.search(text)]
        self.assertEqual(found, [])

    def test_a_skill_cites_only_references_its_package_ships(self):
        # A code span such as `cli.md#operator-commands` is not a link the
        # package validator checks, but a subagent cannot open what is absent.
        missing = []
        for skill in sorted((ROOT / "plugin" / "skills").glob("*/SKILL.md")):
            for name in re.findall(r"`([\w-]+\.md)(?:#[\w-]+)?`", skill.read_text(encoding="utf-8")):
                if not (skill.parent / "references" / name).exists():
                    missing.append(f"{skill.parent.name}: {name}")
        self.assertEqual(missing, [])

    def test_the_worker_skill_scopes_its_commands_to_the_roles_that_can_run_them(self):
        worker = " ".join((ROOT / "plugin" / "skills" / "worker" / "SKILL.md").read_text(encoding="utf-8").split())
        self.assertRegex(worker, r"Read-only roles \(investigator, designer, evaluator, reviewer\) have no shell")


if __name__ == "__main__":
    unittest.main()
