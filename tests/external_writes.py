"""External writes: haydn records a draft, the operator approves its body,
and the agent publishes it with its own tools and records where.

Haydn never publishes. A publication must carry the approved body and is
recorded once; `status` names the next command for each pending draft.
"""

import json
from pathlib import Path
import tempfile
import unittest
import uuid

from conformance import Fixture, opening, request, schema_errors

BODY = "Totals now lead the export.\n"
URL = "https://example.test/owner/repo/pull/12#issuecomment-1"


class ExternalWriteTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="haydn-external-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(self.folder)
        baseline = self.fixture.tree({"src/export.csv": "id,total\n"})
        self.run = self.fixture.request(opening(baseline))["run_id"]
        self.scope = ("--store", str(self.fixture.store), "--run", self.run)

    def checked(self, name, output):
        schema = json.loads(self.fixture.cli("schema", name).stdout)
        self.assertEqual(schema_errors(output, schema), [], name)
        return output

    def body(self, text):
        path = self.folder / f"{uuid.uuid4()}.md"
        path.write_text(text, encoding="utf-8")
        return str(path)

    def draft(self, text=BODY):
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        result = self.fixture.cli(
            "external", "draft", *self.scope, "--revision", revision,
            "--request-id", str(uuid.uuid4()), "--target", "pr_comment",
            "--target-ref", "owner/repo#12", "--body-file", self.body(text),
        )
        return self.checked("external-draft-output", json.loads(result.stdout))

    def publish(self, draft, text, request_id=None):
        result = self.fixture.cli(
            "external", "record-published", *self.scope, "--draft", draft,
            "--request-id", request_id or str(uuid.uuid4()),
            "--body-file", self.body(text), "--url", URL,
        )
        return self.checked("external-record-published-output", json.loads(result.stdout))

    def pending(self):
        status = json.loads(self.fixture.cli("status", *self.scope).stdout)
        return status.get("pending_external_writes", [])

    def test_status_offers_each_step_and_a_publication_is_recorded_once(self):
        written = self.draft()["draft"]
        self.assertEqual(written["target"], "pr_comment")
        [pending] = self.pending()
        self.assertEqual((pending["state"], pending["command"]["actor"]), ("drafted", "operator"))
        approved = self.fixture.confirm(pending["command"]["argv"][1:], "approve")
        self.checked("external-approve-output", approved)
        self.assertEqual(approved["disposition"], "external_approved")

        [pending] = self.pending()
        self.assertEqual((pending["state"], pending["command"]["actor"]), ("approved", "agent"))
        argv = pending["command"]["argv"][1:]
        argv[argv.index("BODY_FILE")] = self.body(BODY)
        argv[argv.index("URL")] = URL
        published = json.loads(self.fixture.cli(*argv).stdout)
        self.checked("external-record-published-output", published)
        self.assertEqual(published["draft"]["publication"]["url"], URL)
        self.assertEqual(self.pending(), [])
        replayed = json.loads(self.fixture.cli(*argv).stdout)
        self.assertEqual(replayed, published)

        again = self.publish(written["draft_id"], BODY)
        self.assertEqual(again["disposition"], "conflict", again)

    def test_only_the_approved_body_is_recorded_as_published(self):
        written = self.draft()["draft"]
        early = self.publish(written["draft_id"], BODY)
        self.assertEqual(early["disposition"], "rejected", early)
        self.fixture.confirm((
            "external", "approve", *self.scope, "--draft", written["draft_id"],
            "--digest", written["body_digest"], "--request-id", str(uuid.uuid4()),
        ), "approve")
        altered = self.publish(written["draft_id"], BODY + "Edited after approval.\n")
        self.assertEqual(altered["disposition"], "rejected", altered)
        self.assertIn("differs from the approved", altered["reason"])
        self.assertEqual(self.pending()[0]["state"], "approved")

    def test_approval_needs_a_terminal_and_the_current_digest(self):
        written = self.draft()["draft"]
        approve = ("external", "approve", *self.scope, "--draft", written["draft_id"],
                   "--request-id", str(uuid.uuid4()))
        piped = self.fixture.cli(*approve, "--digest", written["body_digest"], payload="approve\n",
                                 check=False)
        self.assertNotEqual(piped.returncode, 0)
        other = self.draft("Another comment.\n")["draft"]
        stale = json.loads(self.fixture.cli(*approve, "--digest", other["body_digest"]).stdout)
        self.assertEqual(stale["disposition"], "stale", stale)
        self.assertEqual([item["state"] for item in self.pending()], ["drafted", "drafted"])

    def test_an_agent_request_cannot_approve_a_draft(self):
        written = self.draft()["draft"]
        response = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=None,
            input={"kind": "approve_external", "draft_id": written["draft_id"],
                   "body_digest": written["body_digest"]},
        ))
        self.assertEqual(response["disposition"], "rejected", response)
        self.assertEqual(self.pending()[0]["state"], "drafted")


if __name__ == "__main__":
    unittest.main()
