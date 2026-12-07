"""External writes: haydn records a draft, the operator approves its body,
and the agent publishes it with its own tools and records where.

Haydn never publishes. A publication must carry the approved body and is
recorded once; `status` names the next command for each pending draft.
A draft that carries a secret is refused, not redacted.

Provider approvals come the other way: `external approvals` reads the change
request's reviewers and approvals through a port, and only approvals on the
current head count toward `[delivery.external_approvals]`. The GitHub adapter
reads them with `gh api` GET requests, from the repository `origin` names, and
fails closed with a typed reason when `gh` cannot answer.
"""

import itertools
import json
import os
from pathlib import Path
import shutil
import subprocess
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
        self.assertEqual((pending["state"], pending["command"]["actor"]), ("drafted", "agent"))
        approved = self.fixture.apply(pending["command"]["argv"][1:])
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
        self.fixture.apply((
            "external", "approve", *self.scope, "--draft", written["draft_id"],
            "--digest", written["body_digest"], "--request-id", str(uuid.uuid4()),
        ))
        altered = self.publish(written["draft_id"], BODY + "Edited after approval.\n")
        self.assertEqual(altered["disposition"], "rejected", altered)
        self.assertIn("differs from the approved", altered["reason"])
        self.assertEqual(self.pending()[0]["state"], "approved")

    def test_approval_applies_when_it_runs_and_binds_the_current_digest(self):
        written = self.draft()["draft"]
        approve = ("external", "approve", *self.scope, "--draft", written["draft_id"],
                   "--request-id", str(uuid.uuid4()))
        other = self.draft("Another comment.\n")["draft"]
        # A digest that is not the draft's current one is stale: nothing is approved.
        stale = json.loads(self.fixture.cli(*approve, "--digest", other["body_digest"]).stdout)
        self.assertEqual(stale["disposition"], "stale", stale)
        self.assertEqual([item["state"] for item in self.pending()], ["drafted", "drafted"])
        # The draft's own digest applies at once, with no terminal and nothing asked.
        done = self.fixture.cli(
            "external", "approve", *self.scope, "--draft", written["draft_id"],
            "--request-id", str(uuid.uuid4()), "--digest", written["body_digest"], check=False)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertNotRegex(done.stderr + done.stdout, r"ap-[0-9a-f]{8}|Request ")
        self.assertEqual([item["state"] for item in self.pending()], ["approved", "drafted"])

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


class ApprovalsCase(unittest.TestCase):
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

    def approvals(self, *extra, env=None):
        result = self.fixture.cli(
            "external", "approvals", "--store", str(self.fixture.store), "--run", self.run,
            "--request-id", str(uuid.uuid4()), *extra, env=env,
        )
        output = json.loads(result.stdout)
        schema = json.loads(self.fixture.cli("schema", "external-approvals-output").stdout)
        self.assertEqual(schema_errors(output, schema), [], output)
        return output


class ProviderApprovalTests(ApprovalsCase):
    def observe(self, head, approvals, env=True):
        path = self.folder / f"{uuid.uuid4()}.json"
        path.write_text(json.dumps({
            "change": "owner/repo#12", "head": head, "reviewers": ["ana"],
            "approvals": [{"reviewer": "ana", "commit": commit} for commit in approvals],
        }), encoding="utf-8")
        return self.approvals(env={"HAYDN_TEST_PROVIDER_REVIEW": str(path)} if env else None)

    def test_a_stack_merges_only_from_the_bottom_while_each_is_ready(self):
        self.open()
        path = self.folder / "review.json"
        path.write_text(json.dumps({"change": "owner/repo#1", "head": self.head, "base": self.old,
                                    "checks": [{"name": "test", "producer": "ci", "state": "passed"}]}))
        env = {"HAYDN_TEST_PROVIDER_REVIEW": str(path)}
        report = json.loads(self.fixture.cli(
            "change", "stack", "--store", self.fixture.store, "--change", "1", "--change", "2",
            env=env).stdout)
        self.assertEqual(report["mergeable_in_order"], [])
        self.assertIn("no run verified this head's tree", report["stack"][0]["blockers"])
        # Each pull request's base must be the head of the one below it.
        self.assertIn("not built on the pull request below; rebase it", report["stack"][1]["blockers"])

    def test_only_approvals_on_the_current_head_count(self):
        self.open()
        self.assertEqual(self.preview()[0]["external_approvals"], "provider_approvals_missing")
        unnamed = self.observe(self.head, [self.head], env=False)
        self.assertEqual(unnamed["disposition"], "provider_unavailable", unnamed)
        self.assertEqual(unnamed["reason"], "change_not_named")
        self.assertEqual(self.preview()[0]["external_approvals"], "provider_approvals_missing")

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


GH = r"""#!/bin/sh
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls.log"
if [ -f "$dir/exit" ]; then
    cat "$dir/stderr" >&2
    exit "$(cat "$dir/exit")"
fi
case "$*" in
    "api graphql "*) cat "$dir/threads.json" ;;
    */check-runs*) cat "$dir/runs.json" ;;
    */status?*) cat "$dir/status.json" ;;
    */reviews*) cat "$dir/reviews.json" ;;
    *) cat "$dir/pull.json" ;;
esac
"""

ORIGIN = "https://github.com/owner/repo.git"
REVIEW_IDS = itertools.count(1)


def review(login, state, commit, at, association="MEMBER"):
    return {
        "id": next(REVIEW_IDS), "user": {"login": login, "id": 7}, "state": state,
        "commit_id": commit, "submitted_at": f"2026-01-01T{at}:00Z",
        "author_association": association, "body": "",
    }


class GitHubApprovalTests(ApprovalsCase):
    """The real adapter against a stub `gh` that answers from recorded JSON."""

    def setUp(self):
        super().setUp()
        self.bin = self.folder / "bin"
        self.bin.mkdir()
        gh = self.bin / "gh"
        gh.write_text(GH, encoding="utf-8")
        gh.chmod(0o755)
        self.env = {"PATH": f"{self.bin}{os.pathsep}{os.environ['PATH']}"}
        self.open()
        self.fixture.git("remote", "add", "origin", ORIGIN)

    def answer(self, reviews, requested=(), teams=(), head=None, runs=(), threads=()):
        for name, value in (
            ("runs", {"check_runs": list(runs)}),
            ("status", {"statuses": []}),
            ("threads", {"data": {"repository": {"pullRequest": {"reviewThreads": {"nodes": list(threads)}}}}}),
        ):
            (self.bin / f"{name}.json").write_text(json.dumps(value), encoding="utf-8")
        (self.bin / "pull.json").write_text(json.dumps({
            "number": 12, "state": "open", "head": {"sha": head or self.head, "ref": "topic"},
            "requested_reviewers": [{"login": login} for login in requested],
            "requested_teams": [{"slug": slug} for slug in teams],
        }), encoding="utf-8")
        (self.bin / "reviews.json").write_text(json.dumps(reviews), encoding="utf-8")

    def fail(self, code, message):
        (self.bin / "exit").write_text(str(code), encoding="utf-8")
        (self.bin / "stderr").write_text(message, encoding="utf-8")

    def calls(self):
        log = self.bin / "calls.log"
        return log.read_text(encoding="utf-8").splitlines() if log.exists() else []

    def observe(self, change="12", env=None):
        return self.approvals("--change", change, env=env or self.env)

    def test_the_latest_review_of_each_reviewer_on_the_head_counts(self):
        self.answer([review("ana", "APPROVED", self.old, "10:00")], requested=["bo"])
        stale = self.observe()
        self.assertEqual(stale["disposition"], "approvals_observed", stale)
        self.assertEqual(stale["record"]["review"]["change"], "owner/repo#12")
        self.assertEqual(stale["record"]["review"]["reviewers"], ["ana", "bo"])
        self.assertEqual(stale["record"]["subject"], self.candidate)
        self.assertEqual(stale["stale_approvals"], ["ana"])
        self.assertEqual(self.preview()[0]["external_approvals"], "approvals_missing")

        self.answer([
            review("ana", "APPROVED", self.old, "10:00"),
            review("ana", "APPROVED", self.head, "11:00"),
            review("ana", "COMMENTED", self.head, "12:00"),
        ])
        current = self.observe("#12")
        self.assertEqual(current["stale_approvals"], [])
        self.assertEqual(current["record"]["review"]["approvals"], [
            {"reviewer": "ana", "commit": self.head}])
        self.assertNotIn("external_approvals", self.preview()[0])

        self.answer([
            review("ana", "APPROVED", self.head, "11:00"),
            review("ana", "CHANGES_REQUESTED", self.head, "12:00"),
        ])
        self.assertEqual(self.observe("owner/repo#12")["record"]["review"]["approvals"], [])
        self.assertEqual(self.preview()[0]["external_approvals"], "approvals_missing")

        self.answer([review("ana", "APPROVED", self.head, "11:00")], head=self.old)
        self.observe("https://github.com/owner/repo/pull/12")
        self.assertEqual(self.preview()[0]["external_approvals"], "provider_head_differs")

    def test_change_status_reports_checks_and_open_threads_without_a_run(self):
        run = {"name": "test", "status": "completed", "conclusion": "failure", "app": {"slug": "actions"}}
        thread = {"isResolved": False, "path": "a.py", "line": 3,
                  "comments": {"nodes": [{"author": {"login": "ana"}, "body": "why?"}]}}
        self.answer([], runs=[run], threads=[thread])
        report = json.loads(self.fixture.cli(
            "change", "status", "--change", "12", env=self.env).stdout)
        review = report["review"]
        self.assertEqual([(c["name"], c["producer"], c["state"]) for c in review["checks"]],
                         [("test", "actions", "failed")])
        self.assertEqual(review["threads"][0]["opening"], "why?")

    def test_gh_is_only_asked_to_read(self):
        self.answer([review("ana", "APPROVED", self.head, "10:00")])
        self.observe()
        calls = self.calls()
        self.assertEqual(len(calls), 5, calls)
        self.assertTrue(calls[0].endswith("repos/owner/repo/pulls/12"), calls)
        self.assertIn("repos/owner/repo/pulls/12/reviews", calls[1])
        for call in calls:
            if call.startswith("api graphql "):
                self.assertIn("query=query(", call)
                self.assertNotIn("mutation", call)
                continue
            self.assertTrue(call.startswith("api --method GET --hostname github.com "), call)
            for write in ("-X", "--input", "-f", "-F", "--field", "--raw-field"):
                self.assertNotIn(write, call.split(), call)

    def test_only_people_who_may_approve_are_counted(self):
        self.answer([
            review("stranger", "APPROVED", self.head, "10:00", "NONE"),
            review("fan", "APPROVED", self.head, "10:00", "CONTRIBUTOR"),
        ])
        result = self.observe()
        self.assertEqual(result["record"]["review"]["reviewers"], [])
        self.assertEqual(result["record"]["review"]["approvals"], [])
        self.assertEqual(self.preview()[0]["external_approvals"], "reviewers_unassigned")

    def test_requested_reviewers_and_teams_are_assigned(self):
        self.answer([], requested=["ana"], teams=["core"])
        result = self.observe()
        self.assertEqual(result["record"]["review"]["reviewers"], ["ana", "team:core"])
        self.assertEqual(self.preview()[0]["external_approvals"], "approvals_missing")

    def test_a_change_outside_the_origin_never_reaches_gh(self):
        self.answer([review("ana", "APPROVED", self.head, "10:00")])
        empty = self.folder / "empty"
        empty.mkdir()
        cases = [
            ("no change named", [], self.env, "change_not_named"),
            ("not a change", ["--change", "soon"], self.env, "change_not_named"),
            ("another repository", ["--change", "other/repo#12"], self.env, "repository_mismatch"),
            ("another host", ["--change", "https://example.com/owner/repo/pull/12"],
             self.env, "repository_mismatch"),
            ("gh is not installed", ["--change", "12"], {"PATH": str(empty)}, "client_missing"),
        ]
        for label, argv, env, reason in cases:
            with self.subTest(label):
                result = self.approvals(*argv, env=env)
                self.assertEqual(result["disposition"], "provider_unavailable", result)
                self.assertEqual(result["reason"], reason, result)
        self.assertEqual(self.calls(), [])
        self.assertEqual(self.preview()[0]["external_approvals"], "provider_approvals_missing")

    def test_a_repository_without_a_github_origin_is_refused(self):
        self.answer([review("ana", "APPROVED", self.head, "10:00")])
        self.fixture.git("remote", "set-url", "origin", str(self.folder))
        self.assertEqual(self.observe()["reason"], "repository_mismatch")
        self.fixture.git("remote", "remove", "origin")
        self.assertEqual(self.observe()["reason"], "repository_mismatch")
        self.assertEqual(self.calls(), [])

    def test_a_gh_that_cannot_answer_leaves_the_gate_unmet(self):
        self.answer([review("ana", "APPROVED", self.head, "10:00")])
        for label, code, message, reason in [
            ("gh asks to sign in", 4, "To get started with GitHub CLI, run: gh auth login",
             "unauthenticated"),
            ("a bad token", 1, "gh: Bad credentials (HTTP 401)", "unauthenticated"),
            ("no such pull request", 1, "gh: Not Found (HTTP 404)", "change_not_found"),
            ("a rate limit", 1, "gh: API rate limit exceeded (HTTP 403)", "failed"),
        ]:
            with self.subTest(label):
                self.fail(code, message)
                result = self.observe()
                self.assertEqual(result["disposition"], "provider_unavailable", result)
                self.assertEqual(result["reason"], reason, result)
        self.assertEqual(self.preview()[0]["external_approvals"], "provider_approvals_missing")

        (self.bin / "exit").unlink()
        (self.bin / "pull.json").write_text('{"head": "nowhere"}', encoding="utf-8")
        self.assertEqual(self.observe()["reason"], "malformed")
        (self.bin / "pull.json").write_text("not json", encoding="utf-8")
        self.assertEqual(self.observe()["reason"], "malformed")
        self.assertEqual(self.preview()[0]["external_approvals"], "provider_approvals_missing")


def gh_reads_github():
    """Whether a signed-in `gh` can reach GitHub, found by one read."""
    if shutil.which("gh") is None:
        return False
    try:
        return subprocess.run(
            ["gh", "api", "--method", "GET", "repos/cli/cli/pulls/100"],
            capture_output=True, timeout=30,
        ).returncode == 0
    except subprocess.TimeoutExpired:
        return False


@unittest.skipUnless(gh_reads_github(), "gh is missing, signed out or offline")
class GitHubReadOnlySmokeTests(ApprovalsCase):
    """Reads a public pull request with the real `gh`; nothing is written."""

    def test_a_public_pull_request_is_read_and_its_head_checked_against_the_repository(self):
        self.open()
        self.fixture.git("remote", "add", "origin", "https://github.com/cli/cli.git")
        result = self.approvals("--change", "cli/cli#100")
        self.assertEqual(result["disposition"], "rejected", result)
        self.assertIn("not a commit in the local repository", result["reason"])
        self.assertEqual(self.preview()[0]["external_approvals"], "provider_approvals_missing")


if __name__ == "__main__":
    unittest.main()
