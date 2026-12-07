"""Formal levers with declared properties (ADR 0087).

A formal lever declares the properties it checks and prints its result in a
report format Haydn reads. Haydn gives each property a status from that
report, turns each counterexample into a criterion that the code reproduces
it, asks for a decision when only the model was fixed, and links the chart
and the counterexamples in the report.

The model here is a shell script that reads a plain-text file of
`property status` lines and prints what a model checker would: a report, a
counterexample and a chart. It checks nothing and knows no tool. The
verifiers run as host processes, so no container runner is needed.
"""

import json
import os
import re
import tempfile
import unittest
import uuid
from pathlib import Path

from report_gates import ReportCase, patch

# The model, in each report format. MODEL names the properties and how the
# checker found them: held, broken or skipped. A property it does not list
# is one the checker left out.
MODEL = r"""set -eu
format=$1
dir=$(dirname "$0")
model="$dir/model.txt"
# A fault is a patch to the repository, and the model lives in Haydn's home:
# a model the patch adds to the repository is the one the fault changes.
if [ -f spec/model.txt ]; then model=spec/model.txt; fi
broken=$(awk '$2 == "broken" { print $1 }' "$model")
case "$format" in
junit)
  echo '<testsuites><testsuite name="model">'
  awk '{ body = ""
    if ($2 == "broken") body = "<failure message=\"counterexample\"/>"
    if ($2 == "skipped") body = "<skipped/>"
    printf "<testcase classname=\"model\" name=\"%s\">%s</testcase>\n", $1, body }' "$model"
  echo '</testsuite></testsuites>' ;;
sarif)
  printf '{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"model","rules":['
  awk '$2 != "skipped" { if (n++) printf ","; printf "{\"id\":\"%s\"}", $1 }' "$model"
  printf ']}},"results":['
  awk '$2 == "broken" { if (n++) printf ","; printf "{\"ruleId\":\"%s\",\"message\":{\"text\":\"broken\"}}", $1 }
       $2 == "skipped" { if (n++) printf ","; printf "{\"ruleId\":\"%s\",\"kind\":\"open\",\"message\":{\"text\":\"bounded\"}}", $1 }' "$model"
  echo ']}]}' ;;
metrics)
  printf '{"schema_version":1,"provider":{"name":"model","version":"1","method":"bfs","configuration":"depth-3"},"files":[{"path":"spec/model","units":['
  awk '{ v = ($2 == "held") ? 0 : (($2 == "broken") ? 1 : 2)
    if (n++) printf ","; printf "{\"symbol\":[\"%s\"],\"scores\":{\"violations\":%d}}", $1, v }' "$model"
  echo ']}]}' ;;
esac
# Evidence goes to stderr, so stdout stays a report: a counterexample per
# broken property, and the chart for the reader.
for property in $broken; do
  echo "HAYDN-EVIDENCE-BEGIN $property.counterexample" >&2
  printf 'init -> try -> try -> lost update of %s\n' "$property" | base64 >&2
  echo "HAYDN-EVIDENCE-END" >&2
done
echo "HAYDN-EVIDENCE-BEGIN states.mmd" >&2
printf 'stateDiagram-v2\n  Idle --> Retrying: timeout\n  Retrying --> Retrying: timeout\n' | base64 >&2
echo "HAYDN-EVIDENCE-END" >&2
"""

# The code the model abstracts: the retry bound. The code test fails while
# the bound is missing.
SERVICE = "retry bound: missing\n"
FIXED = "retry bound: 3\n"
CODE_TEST = 'grep -q "retry bound: 3" src/service.txt\n'

PROPERTIES = ["no-lost-update", "retry-terminates", "bounded-queue", "never-checked"]
FORMATS = ("junit", "sarif", "metrics")
CHART = "states.mmd"

# What the checker found. `never-checked` is declared and never reported.
HELD_ALL = "no-lost-update held\nretry-terminates held\nbounded-queue held\n"
FOUND = "no-lost-update held\nretry-terminates broken\nbounded-queue skipped\n"


def lever(name, format_, properties=PROPERTIES):
    declared = ", ".join(f'"{property}"' for property in properties)
    return (
        f'[[verifications]]\nid = "{name}"\nstage = "verify"\n'
        f'argv = ["/bin/sh", ".haydn/levers/{name}/model.sh", "{format_}"]\n'
        f'criterion = "CONTRIBUTING.md"\nreport = {{ format = "{format_}" }}\n'
        f'lever = {{ kind = "formal", covers = ["src/**"], properties = [{declared}], '
        f'chart = "{CHART}" }}\n'
    )


def policy(properties=PROPERTIES, formats=FORMATS):
    text = (
        "schema_version = 1\n"
        '[delivery]\ntarget_ref = "refs/haydn-test/target"\n'
        "required_verifiers = []\nindependent_review = false\n"
    )
    for format_ in formats:
        text += lever(f"model-{format_}", format_, properties)
    text += (
        '[[verifications]]\nid = "code-test"\nstage = "verify"\n'
        'argv = ["/bin/sh", "tests/service.sh"]\ncriterion = "CONTRIBUTING.md"\n'
    )
    return text


def files(model=FOUND):
    tree = {"src/service.txt": SERVICE, "tests/service.sh": CODE_TEST}
    for format_ in FORMATS:
        tree[f".haydn/levers/model-{format_}/model.sh"] = MODEL
        tree[f".haydn/levers/model-{format_}/model.txt"] = model
    return tree


class FormalCase(ReportCase):
    def setUp(self):
        super().setUp()
        # Host processes: nothing here needs a container.
        self.env = {**self.env, "PATH": "/usr/bin:/bin"}

    def write(self, name, text):
        """The lever's files live in the project's home; the run sees them under `.haydn/`."""
        if name.startswith(".haydn/"):
            self.fixture.write_home(name[len(".haydn/"):], text)
        else:
            super().write(name, text)

    def read(self, name):
        if name.startswith(".haydn/"):
            return (self.fixture.home() / name[len(".haydn/"):]).read_text(encoding="utf-8")
        return super().read(name)

    def approved(self, argv):
        """Run `check ARGV`, approving each host process it asks the operator for.

        A container run starts unasked; a host process is the operator's to
        approve, which the pty confirmation stands in for.
        """
        for _ in range(6):
            done = self.cli(*argv, check=False)
            try:
                found = json.loads(done.stdout)
            except ValueError:
                return done, None
            action = found.get("next_action") or {}
            attempt = found.get("attempt") or {}
            if attempt.get("state") != "reserved" or action.get("action") != "await_approval":
                return done, found
            self.fixture.apply(tuple(action["command"]["argv"][1:]), env=self.env)
        self.fail(f"{argv} never ran: {found}")

    def check(self, verifier, *extra):
        return self.approved(("check", "--store", self.fixture.store, verifier, *extra))[1]

    def fault(self, verifier, path, new, name="fault.patch"):
        if path.startswith(".haydn/"):
            text = self.added_file("spec/model.txt", new)
        else:
            text = patch(path, self.read(path), new)
        (self.folder / name).write_text(text, encoding="utf-8")
        done, _ = self.approved((
            "check", "--store", self.fixture.store, verifier, "--fault",
            str(self.folder / name)))
        return done

    def added_file(self, path, text):
        """The patch that adds PATH with TEXT, leaving the checkout as it was."""
        self.write(path, text)
        self.fixture.git("add", "--", path)
        added = self.fixture.git("diff", "--cached", "--", path) + "\n"
        self.fixture.git("rm", "-q", "-f", "--cached", "--", path)
        (self.fixture.repo / path).unlink()
        return added

    def open(self, toml=None, model=FOUND):
        self.commit(toml or policy(), files=files(model), branch="task/formal")
        return self.start()

    def set_model(self, text, formats=FORMATS):
        for format_ in formats:
            self.write(f".haydn/levers/model-{format_}/model.txt", text)

    def lever_check(self, format_="junit"):
        done = self.check(f"model-{format_}")
        self.assertEqual(done["attempt"]["state"], "finished", done)
        return done["lever"]

    def by_name(self, section):
        return {line["name"]: line for line in section["properties"]}

    def criteria(self):
        return {item["id"]: item for item in self.status()["criteria"]}

    def counterexample_criteria(self):
        return [
            item for item in self.status()["criteria"]
            if item["proof"]["kind"] == "counterexample"
        ]

    def report(self):
        return self.cli("report", "--store", self.fixture.store).stdout

    def log_decision(self, text, because="the model was wrong"):
        return self.cli(
            "log", "--store", self.fixture.store, "--kind", "decision", text,
            "--because", because)


class DeclarationTests(FormalCase):
    def discover(self, toml):
        tree = self.commit(toml, files=files(), branch="task/formal")
        return json.loads(self.cli("discover", "--repo", ".", "--policy-ref", tree).stdout)

    def test_a_formal_lever_declares_its_properties_and_chart(self):
        found = self.discover(policy())
        declared = found["verifications"][0]["lever"]
        self.assertEqual(declared["properties"], PROPERTIES)
        self.assertEqual(declared["chart"], CHART)

    def test_properties_need_a_formal_lever_a_report_and_safe_names(self):
        base = policy(formats=("junit",))
        cases = {
            "properties on a check lever": (
                base.replace('kind = "formal"', 'kind = "check"'), "only a `formal` lever"),
            "properties without a report": (
                base.replace('report = { format = "junit" }\n', ""), "no `report"),
            "an unsafe name": (base.replace('"no-lost-update"', '"no lost update"'), "property"),
            "a duplicate name": (
                base.replace('"retry-terminates"', '"no-lost-update"'), "twice"),
        }
        for label, (toml, fragment) in cases.items():
            with self.subTest(label):
                self.fixture.git("symbolic-ref", "HEAD", "refs/heads/main")
                found = self.discover(toml)
                self.assertEqual(found["verifications"], [], found)
                self.assertIn(fragment, " ".join(found["diagnostics"]))
                self.fixture.git("switch", "-q", "main")
                self.fixture.git("branch", "-q", "-D", "task/formal")
                # Each declaration is a new project: its policy goes to the home of its own root.
                self.fixture.git("update-ref", "-d", "refs/heads/main")


class StatusTests(FormalCase):
    def test_the_same_properties_give_the_same_statuses_in_every_format(self):
        self.open()
        seen = {}
        for format_ in FORMATS:
            section = self.lever_check(format_)
            seen[format_] = {name: line["status"] for name, line in self.by_name(section).items()}
        expected = {
            "no-lost-update": "held", "retry-terminates": "broken",
            "bounded-queue": "unchecked", "never-checked": "unchecked",
        }
        for format_, statuses in seen.items():
            self.assertEqual(statuses, expected, format_)

    def test_an_omitted_or_bounded_property_is_unchecked_and_never_green(self):
        self.open(model=HELD_ALL)
        for format_ in FORMATS:
            section = self.lever_check(format_)
            statuses = {n: line["status"] for n, line in self.by_name(section).items()}
            self.assertEqual(statuses["no-lost-update"], "held", format_)
            self.assertEqual(statuses["never-checked"], "unchecked", format_)
            self.assertEqual(section["not_checked"], ["never-checked"], format_)
        # A criterion for the omitted property stays unmet, however the lever exits.
        added = json.loads(self.cli(
            "criterion", "add", "--store", self.fixture.store, "--id", "P1",
            "--lever", "model-junit", "--property", "never-checked",
            "the retry loop never ignores a queue limit").stdout)
        self.assertEqual(added["disposition"], "criterion_recorded", added)
        self.assertEqual(self.states()["P1"], "property_unchecked")

    def test_a_property_criterion_follows_its_status(self):
        self.open(model=HELD_ALL)
        self.cli(
            "criterion", "add", "--store", self.fixture.store, "--id", "P1",
            "--lever", "model-junit", "--property", "no-lost-update",
            "two writers never lose an update")
        self.assertEqual(self.states()["P1"], "lever_unrecorded")
        self.lever_check()
        self.assertEqual(self.states()["P1"], "lever_unqualified")
        qualified = self.fault(
            "model-junit", ".haydn/levers/model-junit/model.txt",
            HELD_ALL.replace("no-lost-update held", "no-lost-update broken"))
        self.assertEqual(qualified.returncode, 0, qualified.stdout + qualified.stderr)
        self.assertEqual(self.states()["P1"], "met")
        self.set_model(HELD_ALL.replace("no-lost-update held", "no-lost-update broken"))
        self.lever_check()
        self.assertEqual(self.states()["P1"], "property_broken")

    def user_says(self, prompt):
        self.fixture.cli("hook", "user-prompt-submit", "--store", self.fixture.store,
                         payload=json.dumps({
                             "session_id": "session-user", "cwd": str(self.fixture.repo.resolve()),
                             "hook_event_name": "UserPromptSubmit", "prompt": prompt}))
        self.cli("log", "--kind", "ruling", "--quote-last-user-turn", "--store", self.fixture.store)

    def add_property(self, *extra):
        return json.loads(self.cli(
            "criterion", "add", "--store", self.fixture.store, "--id", "P1",
            "--lever", "model-junit", "--property", "no-lost-update", *extra,
            "two writers never lose an update", check=False).stdout)

    def test_a_property_criterion_links_the_ruling_that_approved_it(self):
        self.open(model=HELD_ALL)
        refused = self.add_property("--ruling")
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertIn("no ruling to link", refused["reason"])
        self.user_says("Yes: two writers must never lose an update.")
        self.assertEqual(self.add_property("--ruling")["disposition"], "criterion_recorded")
        linked = self.criteria()["P1"]
        self.assertRegex(linked["ruling"], r"^\d{4}-\d\d-\d\dT")
        self.assertIn("> Yes: two writers must never lose an update.", self.report())

    def test_a_criterion_without_the_flag_links_no_ruling(self):
        self.open(model=HELD_ALL)
        self.user_says("Yes: two writers must never lose an update.")
        self.assertEqual(self.add_property()["disposition"], "criterion_recorded")
        self.assertNotIn("ruling", self.criteria()["P1"])
        self.assertNotIn("Approved by the user", self.report())

    def test_a_property_criterion_names_a_declared_property(self):
        self.open()
        refused = json.loads(self.cli(
            "criterion", "add", "--store", self.fixture.store, "--id", "P1",
            "--lever", "model-junit", "--property", "invented", "a rule").stdout)
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertIn("declares no property invented", refused["reason"])

    def test_an_unreadable_report_leaves_every_property_unchecked(self):
        self.open(model=HELD_ALL)
        self.write(".haydn/levers/model-junit/model.sh", "echo 'not a report'\n")
        section = self.lever_check()
        self.assertTrue(
            all(line["status"] == "unchecked" for line in section["properties"]), section)
        self.assertIn("unreadable", section)


class CounterexampleTests(FormalCase):
    def test_a_broken_property_stores_its_counterexample_and_makes_a_red_code_criterion(self):
        self.open()
        section = self.lever_check()
        broken = self.by_name(section)["retry-terminates"]
        self.assertEqual(broken["status"], "broken")
        found = broken["counterexample"]
        self.assertTrue(found["artifact"]["digest"].startswith("sha256:"), found)
        self.assertEqual(found["artifact"]["name"], "retry-terminates.counterexample")
        self.assertEqual(found["state"], "counterexample_unbound")
        (criterion,) = self.counterexample_criteria()
        self.assertEqual(criterion["id"], found["criterion"])
        self.assertTrue(criterion["statement"].startswith("the code reproduces counterexample"))
        self.assertIn("of retry-terminates", criterion["statement"])
        # The same break again adds nothing.
        self.lever_check()
        self.assertEqual(len(self.counterexample_criteria()), 1)
        # An agent cannot add one by hand.
        refused = self.fixture.request({
            "schema_version": 1, "operation": "submit", "run_id": self.status()["run_id"],
            "request_id": str(uuid.uuid4()), "expected_revision": self.status()["revision"],
            "input": {
                "kind": "add_criterion", "criterion_id": "mine", "statement": "ok",
                "proof": {
                    "kind": "counterexample", "verifier": "model-junit",
                    "property": "retry-terminates", "code": "x", "created_ms": 0,
                },
            },
        })
        self.assertEqual(refused["disposition"], "rejected", refused)

    def test_the_criterion_needs_a_verifier_on_the_code_that_fails_before_the_fix(self):
        self.open()
        section = self.lever_check()
        identifier = self.by_name(section)["retry-terminates"]["counterexample"]["criterion"]
        # The model is not the code.
        for model in ("model-junit", "model-sarif"):
            refused = json.loads(self.cli(
                "criterion", "bind", "--store", self.fixture.store, "--id", identifier,
                "--check", model).stdout)
            self.assertEqual(refused["disposition"], "rejected", refused)
        unknown = json.loads(self.cli(
            "criterion", "bind", "--store", self.fixture.store, "--id", identifier,
            "--check", "nope").stdout)
        self.assertEqual(unknown["disposition"], "rejected", unknown)
        bound = json.loads(self.cli(
            "criterion", "bind", "--store", self.fixture.store, "--id", identifier,
            "--check", "code-test").stdout)
        self.assertEqual(bound["disposition"], "criterion_recorded", bound)
        self.assertEqual(self.criteria()[identifier]["state"], "criterion_unverified")
        # It fails on the baseline code, then the fix turns it green.
        red = self.check("code-test")
        self.assertEqual(red["attempt"]["outcome"], "command_failed", red)
        self.write("src/service.txt", FIXED)
        green = self.check("code-test")
        self.assertEqual(green["attempt"]["outcome"], "command_succeeded", green)
        self.assertEqual(self.criteria()[identifier]["state"], "met")

    def test_a_check_that_never_failed_does_not_meet_it(self):
        self.open()
        self.write("src/service.txt", FIXED)
        section = self.lever_check()
        identifier = self.by_name(section)["retry-terminates"]["counterexample"]["criterion"]
        self.cli(
            "criterion", "bind", "--store", self.fixture.store, "--id", identifier,
            "--check", "code-test")
        self.check("code-test")
        self.assertEqual(self.criteria()[identifier]["state"], "criterion_never_failed")


class ModelOnlyFixTests(FormalCase):
    def broken_then_model_fixed(self):
        self.open()
        section = self.lever_check()
        identifier = self.by_name(section)["retry-terminates"]["counterexample"]["criterion"]
        self.set_model(HELD_ALL)
        return identifier, self.lever_check()

    def test_a_property_that_holds_after_only_the_model_changed_needs_a_decision(self):
        identifier, section = self.broken_then_model_fixed()
        self.assertEqual(self.by_name(section)["retry-terminates"]["status"], "held")
        self.assertEqual(self.criteria()[identifier]["state"], "counterexample_model_only")
        blockers = json.dumps(self.status())
        self.assertIn("counterexample_model_only", blockers)
        self.log_decision(
            "retry-terminates was the wrong rule", because="the queue drains before a retry")
        self.assertEqual(self.criteria()[identifier]["state"], "met")
        self.assertIn("decided: retry-terminates was the wrong rule", self.report())

    def test_a_decision_that_names_another_property_does_not_retire_it(self):
        identifier, _ = self.broken_then_model_fixed()
        self.log_decision("no-lost-update was the wrong rule")
        self.assertEqual(self.criteria()[identifier]["state"], "counterexample_model_only")

    def test_a_fix_in_the_code_is_not_a_model_only_fix(self):
        self.open()
        section = self.lever_check()
        identifier = self.by_name(section)["retry-terminates"]["counterexample"]["criterion"]
        self.cli(
            "criterion", "bind", "--store", self.fixture.store, "--id", identifier,
            "--check", "code-test")
        self.check("code-test")
        self.write("src/service.txt", FIXED)
        self.set_model(HELD_ALL)
        self.lever_check()
        self.check("code-test")
        self.assertEqual(self.criteria()[identifier]["state"], "met")
        self.assertNotIn("decided:", self.report())

    def test_a_property_that_stays_broken_is_not_retired_by_a_decision(self):
        self.open()
        section = self.lever_check()
        identifier = self.by_name(section)["retry-terminates"]["counterexample"]["criterion"]
        self.log_decision("retry-terminates is wrong, ignore it")
        self.assertEqual(self.criteria()[identifier]["state"], "counterexample_unbound")


class ChartTests(FormalCase):
    def test_the_chart_and_counterexample_are_stored_and_linked_in_the_report(self):
        self.open()
        section = self.lever_check()
        chart = section["chart"]
        self.assertEqual(chart["name"], CHART)
        self.assertTrue(chart["digest"].startswith("sha256:"), chart)
        attempt = section["evidence_of"]
        report = self.report()
        self.assertIn("Levers", report)
        self.assertIn(f"chart {CHART} ({chart['digest']}", report)
        self.assertIn("retry-terminates broken", report)
        self.assertIn("counterexample retry-terminates.counterexample (sha256:", report)
        self.assertIn("not checked (unverified, not green): bounded-queue, never-checked", report)
        self.assertIn(f"haydn evidence --attempt {attempt} --to DIR", report)
        # The files are the lever's own bytes, written out as printed.
        out = Path(tempfile.mkdtemp(dir=self.folder)) / "evidence"
        self.cli(
            "evidence", "--store", self.fixture.store, "--attempt", attempt, "--to", str(out))
        self.assertIn("Retrying --> Retrying", (out / CHART).read_text())
        self.assertIn(
            "lost update of retry-terminates",
            (out / "retry-terminates.counterexample").read_text())


class RemovalTests(FormalCase):
    def revise(self, tree, confirm=True):
        args = (
            "revise-policy", "--store", self.fixture.store, "--run", self.status()["run_id"],
            "--revision", self.status()["revision"], "--request-id", str(uuid.uuid4()),
            "--policy-ref", tree, "--reason", "Drop a rule the team no longer holds")
        if confirm:
            return self.fixture.apply(args, env=self.env)
        return self.fixture.cli(*args, check=False, env=self.env)

    def narrowed(self):
        toml = policy(properties=[p for p in PROPERTIES if p != "bounded-queue"])
        self.fixture.tree({".haydn.toml": toml})
        return self.fixture.git("write-tree")

    def test_removing_a_property_needs_a_decision_and_the_run_names_the_removal(self):
        self.open()
        tree = self.narrowed()
        refused = json.loads(self.revise(tree, confirm=False).stdout)
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertIn("bounded-queue", refused["reason"])
        self.assertIn("haydn log --kind decision", refused["reason"])
        self.log_decision(
            "bounded-queue is dropped", because="the queue is unbounded by design now")
        # The decision is the reason: the revision applies with no question, and the run names it.
        adopted = self.revise(tree)
        self.assertEqual(adopted["disposition"], "policy_revised", adopted)
        removed = [item["subject"] for item in self.status()["weakened"] if item["kind"] == "removed_property"]
        self.assertTrue(any("bounded-queue" in subject for subject in removed), removed)

    def test_renaming_a_property_is_a_removal_and_adding_one_is_not(self):
        self.open()
        renamed = policy(properties=[
            "no-lost-update", "retry-ends", "bounded-queue", "never-checked"])
        self.fixture.tree({".haydn.toml": renamed})
        refused = json.loads(self.revise(self.fixture.git("write-tree"), confirm=False).stdout)
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertIn("retry-terminates", refused["reason"])
        wider = policy(properties=PROPERTIES + ["new-rule"])
        self.fixture.tree({".haydn.toml": wider})
        added = self.revise(self.fixture.git("write-tree"))
        self.assertEqual(added["disposition"], "policy_revised", added)


if __name__ == "__main__":
    unittest.main()
