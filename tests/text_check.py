"""`haydn text check` lints text meant for third parties against the root
policy's `[outbound]` table and exits 1 when it finds anything."""

import json
from pathlib import Path
import re
import tempfile
import unittest

from conformance import Fixture, schema_errors

RUN_ID = "6f1c2a0e-3b4d-4e5f-8a6b-7c8d9e0f1a2b"
SHA = "0123456789abcdef0123456789abcdef01234567"
OTHER_SHA = "89abcdef0123456789abcdef0123456789abcdef"

ROOT = Path(__file__).resolve().parent.parent

# Haydn asks the user nothing (ADR 0106): shipped text never has the agent get
# an approval or a confirmation from the user for a Haydn action.
ASKS = {
    "an ap- request": r"\bap-(?:[0-9a-fA-FX]{4,}\b|`|\.\.\.)",
    "approve ID / deny ID": r"\b(?:approve|deny) (?:ID|ap-)",
    "confirmed or decided in the chat": r"\b(?:confirm|approv|decid)\w* (?:it |them |this |the \w+ )?in the chat\b",
    "a request put to the user": r"\bput (?:it|them|this|its request|the request|exactly that)\b[^.]{0,40}\bto the user\b",
    "asking the user to approve or confirm": r"\bask(?:s|ed)? (?:the user|them) to (?:approve|confirm|type|run)\b",
    "a question tool answer": r"\bAskUserQuestion\b[^.]{0,80}\bapprov",
    "a command the user confirms": r"\bcommands? the user confirms\b|\bneeds the user's confirmation\b",
    "the user approves a Haydn action": r"\bthe user (?:approves|confirms) (?:each|every|it|them|the|that)\b",
    "a standing approval": r"\bstanding[- ]approval|--standing\b|\brevoke-standing\b",
    "waiting for an approval": r"\b(?:await|awaiting|wait for|waits for|waiting for|wait until)\b[^.]{0,30}\b(?:approval|confirmation|the answer|they answer)\b",
}


# A gate on the user's approval is a gate even when a "never" or "no" sits
# before it ("no new destination without approval"), so these skip that filter.
GATES = {
    "the user's approval or confirmation": r"\bthe user's (?:approval|confirmation|sign-?off)\b",
    "work held for approval": r"\b(?:with|without) (?:their |explicit )?approval\b",
}

FORBIDDEN = re.compile(r"\b(?:never|not|nothing|no|neither|nor)\b", re.IGNORECASE)


def asks_the_user(text):
    """The phrases in `text` that have the agent get an approval or a
    confirmation from the user for a Haydn action. A phrase the text itself
    forbids ("never ask the user to approve") is not one."""
    flat = " ".join(text.split())
    asked = [
        (name, match.group(0))
        for name, pattern in ASKS.items()
        for match in re.finditer(pattern, flat, re.IGNORECASE)
        if not FORBIDDEN.search(flat[max(0, match.start() - 30):match.start()])
    ]
    return asked + [
        (name, match.group(0))
        for name, pattern in GATES.items()
        for match in re.finditer(pattern, flat, re.IGNORECASE)
    ]


def shipped_text():
    plugin = ROOT / "plugin"
    for path in sorted(plugin.rglob("*.md")):
        if path.is_symlink():
            continue
        yield path.relative_to(ROOT), path.read_text(encoding="utf-8")
    for path in sorted((plugin / "hosts").rglob("*.ts")):
        yield path.relative_to(ROOT), path.read_text(encoding="utf-8")


class ShippedTextAsksNothingTests(unittest.TestCase):
    def test_text_that_has_the_user_approve_a_haydn_action_is_reported(self):
        for text in (
            "It refuses with an `ap-` request: put it to the user in the chat.",
            "The request is `ap-1a2b3c4d`; ask them to type `approve ID` or `deny ID`.",
            "Run `approve`; the user confirms it in the chat.",
            "Put its request to the user, then run it again.",
            "Use AskUserQuestion with the options Approve and Deny.",
            "The user approves each reply.",
            "A command the user confirms: run it.",
            "Needs the user's confirmation.",
            "Add `--standing 10` for a standing approval.",
            "Stop and wait for the approval.",
            "Ask the user to approve the revision.",
            "A hard-to-reverse choice needs the user's approval before editing.",
            "Report them; widen scope only with approval.",
            "No new destination for data without approval.",
            "Breaking one needs the user's approval and a migration.",
        ):
            self.assertTrue(asks_the_user(text), text)

    def test_text_that_applies_discloses_or_leaves_the_user_their_own_steps_is_not(self):
        for text in (
            "Run `approve`; it applies. A waiver is named in the report with its reason.",
            "Leave the change a draft and say so in the report; marking it ready is the user's.",
            "Post the reply under the host's permissions and list where it landed.",
            "Never ask the user to approve, confirm or run one.",
            "Haydn never has you ask them to approve anything.",
            "A map-reduce job and a wrap-up commit.",
            "Run `revise-policy`; the report names the weakening and why.",
            "A receipt records which approval the provider shows for the head.",
            "Record the decision with its reason and name it in the report.",
            "A step the user's or a reviewer's: their approval, marking ready, merge.",
        ):
            self.assertEqual(asks_the_user(text), [], text)

    def test_the_shipped_text_asks_the_user_nothing(self):
        found = [
            f"{path}: {name}: {phrase}"
            for path, text in shipped_text()
            for name, phrase in asks_the_user(text)
        ]
        self.assertEqual(found, [])


# The user never learns Haydn's internals: shipped text never has the agent
# put ids, receipts, requirement names, or skill and principle names in what it
# tells the user. Another agent gets them in a handoff.
TELLS = {
    "skills or principles named in the report": r"\bname each (?:skill|principle|technique)\b",
    "facts cited by receipt in the report": r"\bevery fact cites\b[^.]{0,40}\breceipts?\b",
    "requirements reported by their names": r"\bexactly as Haydn names (?:it|them)\b",
    "ids and receipts reported": r"\breport the (?:delivered tree|verifier attempts|run id|attempt ids?)\b",
}


def tells_the_user_internals(text):
    """The phrases in `text` that have the agent report Haydn's internals to
    the user."""
    flat = " ".join(text.split())
    return [
        (name, match.group(0))
        for name, pattern in TELLS.items()
        for match in re.finditer(pattern, flat, re.IGNORECASE)
    ]


# A status for the person is as long as their need, not a fixed count of
# bullets; the plain-words rule is what shapes it.
REPORT_CAPS = r"\bat most (?:five|5) bullets\b(?! of the capsule)"


class ShippedReportsHaveNoBulletCapTests(unittest.TestCase):
    def test_a_numeric_ceiling_on_a_status_report_is_reported(self):
        for text in ("followed by at most five bullets", "and at most 5 bullets and no ids"):
            self.assertTrue(re.search(REPORT_CAPS, text), text)

    def test_the_shipped_text_caps_no_status_report(self):
        found = [str(path) for path, text in shipped_text() if re.search(REPORT_CAPS, " ".join(text.split()))]
        self.assertEqual(found, [])


class ShippedTextTellsNoInternalsTests(unittest.TestCase):
    def test_text_that_reports_internals_to_the_user_is_reported(self):
        for text in (
            "Name each principle or technique that changed a decision.",
            "Name each skill that changed a decision.",
            "Every fact cites its command output or receipt.",
            "Report each outstanding requirement exactly as Haydn names it.",
            "Report the delivered tree, the verifier attempts, and the review assignment.",
        ):
            self.assertTrue(tells_the_user_internals(text), text)

    def test_plain_reports_and_handoffs_to_agents_are_not(self):
        for text in (
            "Write for the user in plain words: what changed, what is verified and what is pending.",
            "Give the identifiers only to another agent, or when the person asks for them.",
            "Each principle or technique that changed a decision, and what it changed.",
        ):
            self.assertEqual(tells_the_user_internals(text), [], text)

    def test_the_shipped_text_tells_the_user_no_internals(self):
        found = [
            f"{path}: {name}: {phrase}"
            for path, text in shipped_text()
            for name, phrase in tells_the_user_internals(text)
        ]
        self.assertEqual(found, [])


class TextCheckTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.folder = Path(folder.name)
        self.schema = json.loads(self.fixture.cli("schema", "text-check-output").stdout)

    def policy(self, outbound):
        return self.fixture.tree({".haydn.toml": "schema_version = 1\n" + outbound})

    def check(self, tree, text, *source):
        result = self.fixture.cli(
            "text", "check", *(source or ("-",)), "--policy-ref", tree,
            payload=None if source else text, check=False,
        )
        report = json.loads(result.stdout)
        self.assertEqual(schema_errors(report, self.schema), [], report)
        self.assertEqual(result.returncode, 0 if report["clean"] else 1, result.stderr)
        return [(f["kind"], f["line"], f["text"]) for f in report["findings"]]

    def test_terms_ids_and_shas_are_reported_by_line(self):
        tree = self.policy('[outbound]\ninternal_terms = ["Fleet DB", "uvz"]\nmax_shas = 1\n')
        body = (
            "Moves the export off the fleet db.\n"
            f"Tracked in haydn run {RUN_ID}.\n"
            f"Based on {SHA}; supersedes {OTHER_SHA}.\n"
            "The uvzone module is untouched.\n"
        )
        self.assertEqual(self.check(tree, body), [
            ("internal_term", 1, "fleet db"),
            ("haydn_id", 2, RUN_ID),
            ("sha", 3, OTHER_SHA),
        ])
        file = self.folder / "body.md"
        file.write_text(body, encoding="utf-8")
        self.assertEqual(len(self.check(tree, None, str(file))), 3)
        self.assertEqual(self.check(tree, "Moves the export to a new table.\n"), [])

    def test_prose_in_another_language_is_reported_outside_code(self):
        tree = self.policy('[outbound]\nlanguage = "es"\n')
        spanish = "Este cambio mueve la exportación a una tabla nueva y no toca los datos.\n"
        english = "This change moves the export to a new table and it is not breaking.\n"
        self.assertEqual(self.check(tree, spanish), [])
        self.assertEqual(
            [finding[:2] for finding in self.check(tree, f"{spanish}\n{english}")],
            [("language", 3)],
        )
        fenced = f"{spanish}\n```\n$ cargo test\nthe tests of this crate are all passing and it is fine\n```\n"
        self.assertEqual(self.check(tree, fenced), [])

    def test_ids_are_reported_without_an_outbound_policy(self):
        tree = self.policy("")
        self.assertEqual([f[0] for f in self.check(tree, f"See {RUN_ID} and {SHA}.\n")], ["haydn_id"])

    def test_a_nested_policy_cannot_declare_outbound(self):
        tree = self.fixture.tree({
            ".haydn.toml": "schema_version = 1\n",
            "web/.haydn.toml": 'schema_version = 1\n[outbound]\ninternal_terms = ["x"]\n',
        })
        discovery = json.loads(self.fixture.cli("discover", "--repo", ".", "--policy-ref", tree).stdout)
        self.assertTrue(any("outbound" in line for line in discovery["diagnostics"]), discovery)


if __name__ == "__main__":
    unittest.main()
