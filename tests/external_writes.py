"""External writes: haydn records a draft, the operator approves its body,
and the agent publishes it with its own tools and records where.

Haydn never publishes. A publication must carry the approved body and is
recorded once; `status` names the next command for each pending draft.
A draft that carries a secret is refused, not redacted.

Provider approvals come the other way: `external approvals` reads the change
request's reviewers and approvals through a port, and only approvals on the
current head count toward `[delivery.external_approvals]`.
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

    def test_a_draft_carrying_a_secret_is_refused_without_echoing_it(self):
        token = "xoxb-1234567890-" + "abcdefghijklmnop"
        revision = self.fixture.request(request("inspect", run_id=self.run))["revision"]
        result = self.fixture.cli(
            "external", "draft", *self.scope, "--revision", revision,
            "--request-id", str(uuid.uuid4()), "--target", "pr_comment",
            "--target-ref", "owner/repo#12",
            "--body-file", self.body(f"Post with {token}.\n"), check=False,
        )
        refused = json.loads(result.stdout)
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertIn("slack_token", result.stdout)
        self.assertNotIn(token, result.stdout + result.stderr)
        self.assertEqual(self.pending(), [])


TARGET = "refs/haydn-test/target"


def approvals_policy(extra=""):
    return (
        "schema_version = 1\n"
        f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = []\n'
        "independent_review = false\n"
        "[delivery.external_approvals]\nmin_reviewers = 1\nmin_approvals = 1\n" + extra
    )


class ProviderApprovalTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="haydn-approvals-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(self.folder)

    def open(self, extra=""):
        baseline = self.fixture.tree({
            ".haydn.toml": approvals_policy(extra), "src/export.csv": "id,total\n",
        })
        self.fixture.git("update-ref", TARGET, baseline)
        self.run = self.fixture.request(opening(baseline))["run_id"]
        self.old = self.fixture.git("commit-tree", baseline, "-m", "baseline")
        self.candidate = self.fixture.tree({"src/export.csv": "id,total\n1,3\n"})
        self.head = self.fixture.git("commit-tree", self.candidate, "-m", "candidate")

    def preview(self):
        evidence = self.fixture.request(request(
            "inspect", run_id=self.run, delivery_subject=self.candidate))["evidence"]
        return ({item["requirement"]: item["reason"] for item in evidence["blockers"]},
                {item["requirement"]: item["reason"] for item in evidence.get("warnings", [])})

    def observe(self, head, approvals, env=True):
        path = self.folder / f"{uuid.uuid4()}.json"
        path.write_text(json.dumps({
            "change": "owner/repo#12", "head": head, "reviewers": ["ana"],
            "approvals": [{"reviewer": "ana", "commit": commit} for commit in approvals],
        }), encoding="utf-8")
        result = self.fixture.cli(
            "external", "approvals", "--store", str(self.fixture.store), "--run", self.run,
            "--request-id", str(uuid.uuid4()),
            env={"HAYDN_TEST_PROVIDER_REVIEW": str(path)} if env else None,
        )
        output = json.loads(result.stdout)
        schema = json.loads(self.fixture.cli("schema", "external-approvals-output").stdout)
        self.assertEqual(schema_errors(output, schema), [], output)
        return output

    def test_only_approvals_on_the_current_head_count(self):
        self.open()
        self.assertEqual(self.preview()[0]["external_approvals"], "provider_approvals_missing")
        unconfigured = self.observe(self.head, [self.head], env=False)
        self.assertEqual(unconfigured["disposition"], "rejected", unconfigured)

        stale = self.observe(self.head, [self.old])
        self.assertEqual(stale["disposition"], "approvals_observed", stale)
        self.assertEqual(stale["stale_approvals"], ["ana"])
        self.assertEqual(stale["record"]["subject"], self.candidate)
        self.assertEqual(self.preview()[0]["external_approvals"], "approvals_missing")

        current = self.observe(self.head, [self.old, self.head])
        self.assertEqual(current["stale_approvals"], [])
        self.assertNotIn("external_approvals", self.preview()[0])

        moved = self.observe(self.old, [self.old])
        self.assertEqual(moved["disposition"], "approvals_observed", moved)
        self.assertEqual(self.preview()[0]["external_approvals"], "provider_head_differs")

    def test_a_warning_gate_reports_without_blocking(self):
        self.open('[gates]\nexternal_approvals = "warning"\n')
        blockers, warnings = self.preview()
        self.assertNotIn("external_approvals", blockers)
        self.assertEqual(warnings["external_approvals"], "provider_approvals_missing")

    def test_an_agent_request_cannot_report_approvals(self):
        self.open()
        response = self.fixture.request(request(
            "submit", run_id=self.run, expected_revision=None,
            input={"kind": "observe_approvals", "review": {
                "change": "owner/repo#12", "head": self.head, "reviewers": ["ana"],
                "approvals": [{"reviewer": "ana", "commit": self.head}],
            }},
        ))
        self.assertEqual(response["disposition"], "rejected", response)
        self.assertEqual(self.preview()[0]["external_approvals"], "provider_approvals_missing")


if __name__ == "__main__":
    unittest.main()
