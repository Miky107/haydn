"""Report gates (ADR 0069): a verifier that declares a report format is
compared with its own receipt on the run's base tree. Haydn parses the
formats, never the language or tool behind them.

The cases that run a verifier need a container runner (HAYDN_TEST_RUNNER, as
for the other suites) and skip without one.
"""

import json
import os
from pathlib import Path
import tempfile
import unittest
import uuid

from conformance import Fixture, request

TARGET = "refs/haydn-test/target"
RUNNER = os.environ.get("HAYDN_TEST_RUNNER")

METRICS = (
    "set -eu\n"
    "awk 'BEGIN { printf \"{\\\"schema_version\\\":1,\\\"provider\\\":{\\\"name\\\":\\\"lines\\\","
    "\\\"version\\\":\\\"1\\\",\\\"method\\\":\\\"per-line\\\",\\\"configuration\\\":\\\"default\\\"},"
    "\\\"files\\\":[{\\\"path\\\":\\\"src/code.txt\\\",\\\"units\\\":[\" }\n"
    "/^unit / { if (n++) printf \",\"; printf \"{\\\"symbol\\\":[\\\"%s\\\"],"
    "\\\"span\\\":{\\\"start_line\\\":%d,\\\"end_line\\\":%d},"
    "\\\"scores\\\":{\\\"cyclomatic\\\":%d}}\", $2, NR, NR, $3 }\n"
    "END { print \"]}]}\" }' src/code.txt\n"
)
SARIF = (
    "set -eu\n"
    "awk 'BEGIN { printf \"{\\\"version\\\":\\\"2.1.0\\\",\\\"runs\\\":[{\\\"tool\\\":{\\\"driver\\\":"
    "{\\\"name\\\":\\\"todo-finder\\\"}},\\\"results\\\":[\" }\n"
    "/TODO/ { if (n++) printf \",\"; printf \"{\\\"ruleId\\\":\\\"todo\\\",\\\"message\\\":"
    "{\\\"text\\\":\\\"TODO left in %s\\\"},\\\"locations\\\":[{\\\"physicalLocation\\\":"
    "{\\\"artifactLocation\\\":{\\\"uri\\\":\\\"src/code.txt\\\"},\\\"region\\\":{\\\"startLine\\\":%d}}}]}\", $2, NR }\n"
    "END { print \"]}]}\" }' src/code.txt\n"
)
JUNIT = (
    "set -eu\n"
    "awk 'BEGIN { print \"<testsuites><testsuite name=\\\"cases\\\">\" }\n"
    "{ if ($2 == \"fail\") body = \"<failure message=\\\"no\\\"/>\"; else if ($2 == \"skip\") body = \"<skipped/>\"; else body = \"\";\n"
    "  printf \"<testcase classname=\\\"suite\\\" name=\\\"%s\\\">%s</testcase>\\n\", $1, body }\n"
    "END { print \"</testsuite></testsuites>\" }' cases.txt\n"
)


def policy(verifiers, extra=""):
    text = (
        "schema_version = 1\n"
        f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = []\nindependent_review = false\n'
        f"{extra}"
    )
    for name, script, report in verifiers:
        text += (
            f'[[verifications]]\nid = "{name}"\nstage = "verify"\n'
            f'argv = ["/bin/sh", "{script}"]\ncriterion = "CONTRIBUTING.md"\n'
        )
        if report:
            text += f'report = {{ format = "{report}" }}\n'
    return text


class ReportCase(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-reports-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.env = {**os.environ, "XDG_CONFIG_HOME": str(self.folder / "config")}
        config = self.folder / "config" / "haydn" / "config.toml"
        config.parent.mkdir(parents=True)
        options = {}
        if RUNNER:
            runner = json.loads(RUNNER)
            options = dict(zip(runner[::2], runner[1::2]))
        config.write_text(
            ('[runner]\n'
             f'docker_bin = "{options["--container-client"]}"\n'
             f'docker_socket = "{options["--container-socket"]}"\n'
             f'image = "{options["--runner-image"]}"\n') if options else
            '[automation]\napproval = "manual"\ndelivery = "manual"\n',
            encoding="utf-8")

    def commit(self, files, toml):
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({
            ".haydn.toml": toml, "CONTRIBUTING.md": "Run the meters before delivery.\n", **files,
        })
        commit = git("commit-tree", git("write-tree"), "-m", "baseline")
        git("update-ref", "HEAD", commit)
        git("update-ref", TARGET, commit)
        git("switch", "-q", "-c", "task/reports")
        return git("rev-parse", "HEAD^{tree}")

    def cli(self, *argv, check=True):
        return self.fixture.cli(*argv, "--store", self.fixture.store, check=check, env=self.env) \
            if argv[0] not in ("discover", "start") or True else None

    def start(self):
        return json.loads(self.fixture.cli(
            "start", "--store", self.fixture.store, env=self.env).stdout)["run_id"]

    def check(self, verifier, *extra):
        return json.loads(self.fixture.cli(
            "check", "--store", self.fixture.store, verifier, *extra, env=self.env).stdout)

    def write(self, name, text):
        (self.fixture.repo / name).write_text(text, encoding="utf-8")


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class SmokeTests(ReportCase):
    def test_a_metrics_report_without_regression(self):
        self.commit({"meter.sh": METRICS, "src/code.txt": "unit f 3\nunit g 5\n"},
                    policy([("meter", "meter.sh", "metrics")]))
        self.start()
        self.write("src/code.txt", "unit f 3\nunit g 4\n")
        report = self.check("meter")
        print(json.dumps(report, indent=1)[:3000])
        self.assertFalse(report["report"]["regression"], report)
