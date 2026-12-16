"""`haydn doctor`: an environment report with scripted version probes.

HAYDN_TEST_PROBES stands in for the programs on PATH, so every case is
the same on any machine.
"""

import json
import sqlite3
import subprocess
import tempfile
import unittest

from conformance import Fixture, opening, schema_errors

GIT = "git=git version 2.45.0"
VERIFIES = (
    'schema_version = 1\n'
    '[[verifications]]\nid = "unit"\nstage = "verify"\nargv = ["go", "test", "./..."]\ncriterion = "go.mod"\n'
    '[[verifications]]\nid = "lib"\nstage = "verify"\nargv = ["./ci/lib.sh"]\ncriterion = "go.mod"\n'
    '[[verifications]]\nid = "more"\nstage = "verify"\nargv = ["go", "vet"]\ncriterion = "go.mod"\n'
    '[[verifications]]\nid = "gone"\nstage = "verify"\nargv = ["./ci/gone.sh"]\ncriterion = "go.mod"\n'
)


class DoctorTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.fixture = Fixture(folder.name)
        self.schema = json.loads(self.fixture.cli("schema", "doctor-output").stdout)

    def doctor(self, probes, *argv):
        report = json.loads(self.fixture.cli(
            "doctor", "--store", self.fixture.store, *argv, env={"HAYDN_TEST_PROBES": probes},
        ).stdout)
        self.assertEqual(schema_errors(report, self.schema), [], report)
        return report

    def commit(self, files):
        tree = self.fixture.tree(files)
        person = "Fixture <fixture@example.invalid> 0 +0000"
        # Each commit descends from the last, so the repository keeps the one root that names its home.
        try:
            parent = f"parent {self.fixture.git('rev-parse', '--verify', '-q', 'HEAD')}\n"
        except subprocess.CalledProcessError:
            parent = ""
        body = f"tree {tree}\n{parent}author {person}\ncommitter {person}\n\nfixture\n"
        commit = subprocess.run(
            ["/usr/bin/git", "-C", self.fixture.repo, "hash-object", "-t", "commit", "-w", "--stdin"],
            input=body, text=True, capture_output=True, check=True,
        ).stdout.strip()
        self.fixture.git("update-ref", "HEAD", commit)
        return tree

    def items(self, report):
        return {item["name"]: item for item in report["items"]}

    def test_build_files_name_no_toolchain_and_each_declared_verifier_program_gets_a_state(self):
        files = {
            "web/package.json": "{}\n", "svc/build.gradle.kts": "\n", "go.mod": "module x\n",
            "lib/App.csproj": "<Project/>\n", "ci/lib.sh": "true\n",
        }
        self.commit(files)
        report = self.doctor(f"{GIT};docker=27", "--host", "agent-x")
        items = self.items(report)
        for name in ("node", "java", "go", "dotnet", "gradle"):
            self.assertNotIn(name, items, "a build file implies no program")
        self.assertTrue(report["ready"])
        self.commit({**files, ".haydn.toml": VERIFIES})
        report = self.doctor(f"{GIT};docker=27", "--host", "agent-x")
        items = self.items(report)
        self.assertEqual(items["git"]["state"], "ok")
        self.assertEqual(items["go"]["state"], "missing")
        self.assertIn("install go", items["go"]["fix"])
        self.assertEqual(items["./ci/lib.sh"]["state"], "ok", "a tracked script resolves in the checkout")
        self.assertEqual(items["./ci/gone.sh"]["state"], "missing")
        self.assertEqual(len([item for item in report["items"] if item["name"] == "go"]), 1)
        self.assertEqual(items["container"]["state"], "ok")
        self.assertFalse(report["ready"])
        report = self.doctor(f"{GIT};go=go 1.23;docker=27", "--host", "agent-x")
        self.assertEqual(self.items(report)["go"]["state"], "ok")

    def test_a_policy_that_requires_containers_makes_a_missing_runtime_missing_and_otherwise_it_is_fine(self):
        self.commit({".haydn.toml": 'schema_version = 1\n[verification]\nisolation = "container"\n'})
        items = self.items(self.doctor(GIT))
        self.assertEqual(items["container"]["state"], "missing")
        self.assertIn("requires container isolation", items["container"]["detail"])
        self.commit({".haydn.toml": "schema_version = 1\n"})
        report = self.doctor(f"{GIT};claude-like=1.0", "--host", "claude-like")
        items = self.items(report)
        self.assertEqual(items["container"]["state"], "ok")
        self.assertEqual(items["claude-like"]["state"], "ok")
        self.assertTrue(report["ready"])

    def test_provider_approvals_need_a_signed_in_gh_only_where_the_policy_asks(self):
        asks = (
            "schema_version = 1\n[delivery]\ntarget_ref = \"refs/heads/main\"\n"
            "required_verifiers = []\nindependent_review = false\n[delivery.external_approvals]\n"
            "min_reviewers = 1\nmin_approvals = 1\n"
        )
        self.commit({".haydn.toml": "schema_version = 1\n"})
        self.assertNotIn("gh", self.items(self.doctor(GIT)))

        self.commit({".haydn.toml": asks})
        absent = self.items(self.doctor(GIT))["gh"]
        self.assertEqual(absent["state"], "missing")
        self.assertIn("install the GitHub CLI", absent["fix"])

        signed_out = self.items(self.doctor(f"{GIT};gh=gh version 2.60.0;gh:login=not signed in"))
        self.assertEqual(signed_out["gh"]["state"], "missing")
        self.assertIn("not signed in", signed_out["gh"]["detail"])
        self.assertEqual(signed_out["gh"]["fix"], "`gh auth login` signs in through the user's browser, which only the user can do: name it in your report, then run doctor again")

        report = self.doctor(f"{GIT};gh=gh version 2.60.0;gh:login=ok")
        self.assertEqual(self.items(report)["gh"]["state"], "ok")
        self.assertIn("signed in", self.items(report)["gh"]["detail"])

        self.commit({".haydn.toml": asks + '[gates]\nexternal_approvals = "warning"\n'})
        self.assertEqual(self.items(self.doctor(GIT))["gh"]["state"], "warning")
        self.commit({".haydn.toml": asks + '[gates]\nexternal_approvals = "off"\n'})
        self.assertNotIn("gh", self.items(self.doctor(GIT)))

    def test_a_build_file_no_verifier_runs_does_not_make_the_repository_unready(self):
        self.commit({
            "Cargo.toml": "[package]\n", "yarn.lock": "\n", "package.json": "{}\n",
            ".haydn.toml": (
                'schema_version = 1\n[[verifications]]\nid = "unit"\nstage = "verify"\n'
                'argv = ["cargo", "test"]\ncriterion = "Cargo.toml"\n'
            ),
        })
        report = self.doctor(f"{GIT};cargo=cargo 1.80", "--host", "agent-x")
        self.assertNotIn("yarn", self.items(report))
        self.assertTrue(report["ready"], report)
        report = self.doctor(f"{GIT}", "--host", "agent-x")
        self.assertEqual(self.items(report)["cargo"]["state"], "missing", "a verifier runs cargo")
        self.assertFalse(report["ready"])

    def test_the_summary_names_what_keeps_the_repository_unready(self):
        self.commit({
            "go.mod": "module x\n",
            ".haydn.toml": (
                'schema_version = 1\n[[verifications]]\nid = "unit"\nstage = "verify"\n'
                'argv = ["go", "test"]\ncriterion = "go.mod"\n'
            ),
        })
        summary = json.loads(self.fixture.cli(
            "doctor", "--store", self.fixture.store, full=False, env={"HAYDN_TEST_PROBES": GIT},
        ).stdout)
        self.assertFalse(summary["ready"])
        self.assertEqual(summary["missing"], [{"name": "go", "detail": "go is not on PATH and is no tracked file; a verifier runs it"}])

    def test_an_older_release_reports_a_newer_store_to_the_agent(self):
        """CONG L2289: the hook and doctor both say that enforcement is off, in the agent's terms."""
        self.fixture.request(opening(self.commit({"README.md": "x\n"})))
        with sqlite3.connect(self.fixture.store) as database:
            database.execute("PRAGMA user_version=99")
        report = self.doctor(GIT)
        store = self.items(report)["store"]
        self.assertEqual(store["state"], "missing")
        self.assertIn("older than the store (format 99)", store["detail"])
        self.assertIn("enforcement is off", store["detail"])
        self.assertIn("plugin update haydn@haydn", store["fix"])
        self.assertFalse(report["ready"])

    def test_no_finding_sends_the_user_to_a_terminal(self):
        """Every finding and fix addresses the agent (ADR 0083): nothing says the user or operator runs it."""
        self.commit({"go.mod": "module x\n", ".haydn.toml": VERIFIES})
        report = self.doctor(f"{GIT}", "--host", "none")
        for item in report["items"]:
            text = item["detail"] + " " + item.get("fix", "")
            self.assertNotRegex(text, r"(?i)\b(user|operator|terminal|you)\b", item)

    def test_store_and_repository_problems_are_reported_not_raised(self):
        self.fixture.request(opening(self.commit({"README.md": "x\n"})))
        self.assertEqual(self.items(self.doctor(GIT))["store"]["state"], "ok")
        foreign = self.fixture.repo.parent / "foreign.sqlite3"
        foreign.write_bytes(b"not a store")
        report = json.loads(self.fixture.cli(
            "doctor", "--store", foreign, "--repo", self.fixture.repo.parent,
            env={"HAYDN_TEST_PROBES": ""},
        ).stdout)
        items = self.items(report)
        self.assertEqual(items["git"]["state"], "missing")
        self.assertEqual(items["store"]["state"], "missing")
        self.assertEqual(items["repository"]["state"], "missing")
        self.assertFalse(report["ready"])


if __name__ == "__main__":
    unittest.main()
