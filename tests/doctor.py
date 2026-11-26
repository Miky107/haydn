"""`haydn doctor`: an environment report with scripted version probes.

HAYDN_TEST_PROBES stands in for the programs on PATH, so every case is
the same on any machine.
"""

import json
import subprocess
import tempfile
import unittest

from conformance import Fixture, opening, schema_errors

GIT = "git=git version 2.45.0"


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
        body = f"tree {tree}\nauthor {person}\ncommitter {person}\n\nfixture\n"
        commit = subprocess.run(
            ["/usr/bin/git", "-C", self.fixture.repo, "hash-object", "-t", "commit", "-w", "--stdin"],
            input=body, text=True, capture_output=True, check=True,
        ).stdout.strip()
        self.fixture.git("update-ref", "HEAD", commit)
        return tree

    def items(self, report):
        return {item["name"]: item for item in report["items"]}

    def test_build_files_call_for_toolchains_and_each_gets_a_state(self):
        self.commit({
            "web/package.json": "{}\n", "svc/build.gradle.kts": "\n", "svc/gradlew": "\n",
            "go.mod": "module x\n", "lib/App.csproj": "<Project/>\n",
        })
        report = self.doctor(f"{GIT};node=v22.1.0;java=openjdk 21;docker=27", "--host", "agent-x")
        items = self.items(report)
        self.assertEqual(items["git"]["state"], "ok")
        self.assertEqual(items["node"]["state"], "ok")
        self.assertIn("web/package.json", items["node"]["detail"])
        self.assertEqual(items["java"]["state"], "ok")
        self.assertNotIn("gradle", items, "a tracked gradlew stands in for gradle")
        self.assertEqual(items["go"]["state"], "missing")
        self.assertIn("install go", items["go"]["fix"])
        self.assertEqual(items["dotnet"]["state"], "missing")
        self.assertEqual(items["container"]["state"], "ok")
        self.assertEqual(items["hosts"]["state"], "warning")
        self.assertEqual(items["store"]["state"], "ok")
        self.assertFalse(report["ready"])

    def test_a_policy_that_requires_containers_makes_a_missing_runtime_missing(self):
        self.commit({".haydn.toml": 'schema_version = 1\n[verification]\nisolation = "container"\n'})
        items = self.items(self.doctor(GIT))
        self.assertEqual(items["container"]["state"], "missing")
        self.assertIn("requires container isolation", items["container"]["detail"])
        self.commit({".haydn.toml": "schema_version = 1\n"})
        report = self.doctor(f"{GIT};claude-like=1.0", "--host", "claude-like")
        items = self.items(report)
        self.assertEqual(items["container"]["state"], "warning")
        self.assertEqual(items["claude-like"]["state"], "ok")
        self.assertTrue(report["ready"])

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
