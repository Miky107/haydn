"""Project playbooks (ADR 0084): anchored changes to the bundled playbooks,
composed deterministically from the operator's, the project's and the
repository's own.

Run with HAYDN_TEST_BINARY set, as README.md describes. None of these cases
needs a container runner.
"""

import hashlib
import json
import os
import subprocess
import tempfile
import unittest
import uuid
from pathlib import Path

from conformance import Fixture, schema_errors

TEAM = """---
extends: bugfix
when: any defect in this repository
---

# Team changes to bug fixing

- **After** "State the failure" Paste the failing request and its response.
- **Before** "Name the first wrong place" Print the owner of the failing module.
- **In** "Fix at the owner" Prefer the smallest module that owns the rule.
- **Replace** "Look for siblings" Look for siblings in the changelog too.
"""


def playbook(extends, when, *changes):
    return f"---\nextends: {extends}\nwhen: {when}\n---\n\n" + "\n".join(changes) + "\n"


def after(anchor, text):
    return f'- **After** "{anchor}" {text}'


def digest_of(text):
    return "sha256:" + hashlib.sha256(text.encode()).hexdigest()


class PlaybookCase(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="haydn-playbooks-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.data = self.folder / "data"
        self.env = {
            "XDG_DATA_HOME": str(self.data),
            "XDG_STATE_HOME": str(self.folder / "state"),
        }

    # The repository.

    def commit(self, files, branch="task/playbooks"):
        """Commit FILES as the repository's only commit, on a task branch."""
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({"README.md": "A project.\n", **files})
        commit = git("commit-tree", git("write-tree"), "-m", "baseline")
        git("update-ref", "HEAD", commit)
        git("switch", "-q", "-c", branch)
        return commit

    def snapshot(self):
        """Every byte of the working copy outside .git, and what Git thinks changed."""
        files = {}
        for path in sorted(self.fixture.repo.rglob("*")):
            if ".git" in path.relative_to(self.fixture.repo).parts or not path.is_file():
                continue
            files[str(path.relative_to(self.fixture.repo))] = path.read_bytes()
        return files, self.fixture.git("status", "--porcelain=v1", "--ignored")

    # Haydn's home.

    def operator_dir(self):
        return self.data / "haydn" / "operator" / "playbooks"

    def project_dir(self):
        return self.fixture.home() / "playbooks"

    def put(self, directory, name, text):
        directory.mkdir(parents=True, exist_ok=True)
        (directory / name).write_text(text, encoding="utf-8")

    # The commands.

    def run_cli(self, *argv, code=0):
        done = self.fixture.cli(*argv, check=False, env=self.env)
        self.assertEqual(done.returncode, code, f"{argv}: {done.stderr}\n{done.stdout[:1500]}")
        return done

    def report(self, schema, *argv, code=0):
        """A command's JSON output, held to its published schema."""
        output = json.loads(self.run_cli(*argv, code=code).stdout)
        published = json.loads(self.fixture.cli("schema", schema).stdout)
        self.assertEqual(schema_errors(output, published), [], schema)
        return output

    def show(self, stem, *extra, code=0):
        return self.report("playbook-show-output", "playbook", "show", stem, *extra, code=code)

    def check(self, *extra, code=0):
        return self.report("playbook-check-output", "playbook", "check", *extra, code=code)

    def texts(self, shown):
        return [step["text"] for step in shown["steps"]]

    def step_after(self, shown, words):
        texts = self.texts(shown)
        at = next(n for n, text in enumerate(texts) if words in text)
        return texts[at + 1]


class ComposeTests(PlaybookCase):
    def test_a_pstack_format_playbook_composes(self):
        self.commit({".agents/playbooks/team.md": TEAM})
        empty = subprocess.run(
            ["/usr/bin/git", "-C", self.fixture.repo, "mktree"], input="", text=True,
            capture_output=True, check=True).stdout.strip()
        plain = self.show("bugfix", "--policy-ref", empty)
        shown = self.show("bugfix")
        self.assertEqual(len(shown["steps"]), len(plain["steps"]) + 2)
        self.assertEqual([step["n"] for step in shown["steps"]], list(range(1, len(shown["steps"]) + 1)))
        self.assertEqual(
            self.step_after(shown, "State the failure"),
            "Paste the failing request and its response.",
        )
        texts = self.texts(shown)
        owner = texts.index("Print the owner of the failing module.")
        self.assertIn("Name the first wrong place", texts[owner + 1])
        # A Replace swaps the step for its own text; an In adds a note to it.
        self.assertIn("Look for siblings in the changelog too.", texts)
        self.assertFalse(any(text.startswith("**Look for siblings**") for text in texts))
        fix = next(step for step in shown["steps"] if "Fix at the owner" in step["text"])
        self.assertEqual(fix["notes"][0]["text"], "Prefer the smallest module that owns the rule.")
        # Each change is marked with the file and line it came from.
        marked = shown["text"]
        self.assertIn("[After repository .agents/playbooks/team.md:8]", marked)
        self.assertIn("[Replace repository .agents/playbooks/team.md:11]", marked)
        self.assertEqual({change["status"] for change in shown["changes"]}, {"applied"})
        self.assertEqual(shown["playbooks"][0]["file"], ".agents/playbooks/team.md")
        self.assertEqual(shown["playbooks"][0]["digest"], digest_of(TEAM))
        # The same command twice prints the same document.
        self.assertEqual(self.run_cli("playbook", "show", "bugfix").stdout,
                         self.run_cli("playbook", "show", "bugfix").stdout)

    def session_start(self):
        payload = json.dumps({"session_id": "s-overlay", "cwd": str(self.fixture.repo),
                              "hook_event_name": "SessionStart", "source": "startup"})
        done = self.fixture.cli("hook", "session-start", "--store", self.fixture.store,
                                payload=payload, env=self.env)
        if not done.stdout.strip():
            return ""
        return json.loads(done.stdout)["hookSpecificOutput"]["additionalContext"]

    def test_a_session_start_names_the_playbooks_the_project_changes(self):
        self.commit({".agents/playbooks/team.md": TEAM})
        self.put(self.project_dir(), "review.md", playbook("security, review-change", "x", after("Scope", "y")))
        self.put(self.operator_dir(), "own.md", playbook("bugfix", "x", after("State the failure", "z")))
        text = self.session_start()
        self.assertIn("This project changes the playbooks bugfix, review-change, security.", text)
        self.assertIn("playbook show STEM", text)

    def test_a_session_start_says_nothing_of_playbooks_when_none_is_changed(self):
        self.commit({})
        self.assertNotIn("playbook", self.session_start())

    def test_a_stem_this_version_lacks_has_no_playbook(self):
        self.commit({})
        failed = self.run_cli("playbook", "show", "nonesuch", code=1)
        self.assertIn("bundles no playbook", failed.stderr)


class LayerTests(PlaybookCase):
    def test_an_operator_playbook_applies_before_a_project_one(self):
        anchor = "State the failure"
        self.commit({
            ".agents/playbooks/team.md": playbook(
                "bugfix", "defects", after(anchor, "from-repository")),
        })
        self.put(self.project_dir(), "mine.md", playbook(
            "bugfix", "defects", after(anchor, "from-project")))
        self.put(self.operator_dir(), "everywhere.md", playbook(
            "bugfix", "defects", after(anchor, "from-operator")))
        shown = self.show("bugfix")
        texts = self.texts(shown)
        at = next(n for n, text in enumerate(texts) if anchor in text)
        self.assertEqual(texts[at + 1:at + 4], ["from-operator", "from-project", "from-repository"])
        self.assertEqual(
            [(p["layer"], p["file"]) for p in shown["playbooks"]],
            [("operator", "operator/everywhere.md"), ("project", "project/mine.md"),
             ("repository", ".agents/playbooks/team.md")],
        )
        # Each step says which source put it there.
        marks = [step["origin"]["layer"] for step in shown["steps"] if step["origin"]["from"] == "change"]
        self.assertEqual(marks, ["operator", "project", "repository"])

        listed = self.report("playbook-list-output", "playbook", "list")
        self.assertEqual([p["layer"] for p in listed["playbooks"]], ["operator", "project", "repository"])
        operator = listed["playbooks"][0]
        self.assertEqual(operator["extends"], ["bugfix"])
        self.assertEqual(operator["when"], "defects")
        self.assertEqual(operator["path"], str(self.operator_dir() / "everywhere.md"))
        self.assertEqual(operator["digest"], digest_of((self.operator_dir() / "everywhere.md").read_text()))

    def test_a_later_layer_changes_what_an_earlier_one_replaced(self):
        replace = '- **Replace** "Look for earlier work" {}'
        self.commit({".agents/playbooks/team.md": playbook(
            "bugfix", "defects", replace.format("the repository's step"))})
        self.put(self.operator_dir(), "o.md", playbook(
            "bugfix", "defects", replace.format("the operator's step")))
        texts = self.texts(self.show("bugfix"))
        self.assertIn("the repository's step", texts)
        self.assertNotIn("the operator's step", texts)


class RepositoryIsReadOnlyTests(PlaybookCase):
    def test_the_repositorys_playbooks_are_read_and_never_written(self):
        self.commit({".agents/playbooks/team.md": TEAM})
        before = self.snapshot()
        self.run_cli("playbook", "list")
        self.show("bugfix")
        self.check()
        self.assertEqual(self.snapshot(), before)

    def test_nothing_creates_the_directory_in_a_repository_without_one(self):
        self.commit({})
        before = self.snapshot()
        self.assertFalse((self.fixture.repo / ".agents").exists())
        self.run_cli("playbook", "list")
        self.show("feature")
        self.check()
        proposed = self.report(
            "playbook-propose-output", "playbook", "propose", "bugfix", "--change", "after",
            "--anchor", "State the failure", "--text", "Paste the request.",
            "--when", "any defect")
        self.assertFalse((self.fixture.repo / ".agents").exists())
        self.assertEqual(self.snapshot(), before)
        # The proposal went to Haydn's home, keyed by the project.
        self.assertEqual(Path(proposed["path"]).parent, self.project_dir())
        self.assertTrue(proposed["created"])
        self.assertEqual(proposed["change"], '- **After** "State the failure" Paste the request.')

    def test_the_playbooks_are_read_from_the_pinned_tree_not_the_working_copy(self):
        self.commit({".agents/playbooks/team.md": TEAM})
        (self.fixture.repo / ".agents/playbooks/team.md").write_text(
            playbook("bugfix", "x", after("State the failure", "uncommitted")), encoding="utf-8")
        shown = self.show("bugfix")
        self.assertEqual(shown["playbooks"][0]["digest"], digest_of(TEAM))
        self.assertNotIn("uncommitted", self.texts(shown))

    def test_a_proposal_lands_in_the_project_and_applies_next(self):
        self.commit({})
        self.run_cli(
            "playbook", "propose", "refactor", "--change", "after", "--anchor", "Subtract first",
            "--text", "List the dead branches.", "--when", "any refactor")
        self.run_cli(
            "playbook", "propose", "refactor", "--change", "in", "--anchor", "Find the consumers",
            "--text", "Include the scripts.")
        text = (self.project_dir() / "refactor.md").read_text()
        self.assertTrue(text.startswith("---\nextends: refactor\nwhen: any refactor\n---\n"))
        shown = self.show("refactor")
        self.assertEqual(shown["playbooks"][0]["layer"], "project")
        self.assertEqual(self.step_after(shown, "Subtract first"), "List the dead branches.")
        # A new file needs the requests it serves; an anchor must anchor.
        self.run_cli("playbook", "propose", "bugfix", "--change", "after",
                     "--anchor", "State the failure", "--text", "x", code=1)
        missing = self.run_cli("playbook", "propose", "refactor", "--change", "after",
                               "--anchor", "A step nobody wrote", "--text", "x", code=1)
        self.assertIn("is not in", missing.stderr)
        self.assertEqual((self.project_dir() / "refactor.md").read_text().count("**After**"), 1)


class UnanchoredTests(PlaybookCase):
    PLAYBOOK = playbook(
        "bugfix", "defects",
        after("State the failure", "applied"),
        after("A step nobody wrote", "missing"),
        after("scripts/haydn", "ambiguous"),
    )

    def test_an_unanchored_change_is_reported_and_not_applied(self):
        self.commit({".agents/playbooks/team.md": self.PLAYBOOK})
        shown = self.show("bugfix")
        texts = self.texts(shown)
        self.assertIn("applied", texts)
        self.assertNotIn("missing", texts)
        self.assertNotIn("ambiguous", texts)
        unanchored = {c["anchor"]: c for c in shown["changes"] if c["status"] == "unanchored"}
        missing = unanchored["A step nobody wrote"]
        self.assertEqual(missing["problem"]["kind"], "not_found")
        self.assertEqual((missing["file"], missing["line"]), (".agents/playbooks/team.md", 7))
        ambiguous = unanchored["scripts/haydn"]
        self.assertEqual(ambiguous["problem"]["kind"], "ambiguous")
        self.assertEqual(ambiguous["line"], 8)

        checked = self.check(code=1)
        self.assertFalse(checked["ok"])
        problems = checked["playbooks"][0]["problems"]
        self.assertEqual([(p["kind"], p["line"]) for p in problems], [("not_found", 7), ("ambiguous", 8)])

    def test_check_exits_1_after_a_bundled_steps_text_changes(self):
        # What a release that rewrites a step does to a playbook anchored on
        # its old words: the quoted run is no longer in any step. (The Rust
        # unit test `check_fails_after_a_bundled_step_changes` rewrites the
        # bundled text itself; here the playbook quotes the older wording.)
        self.commit({".agents/playbooks/team.md": playbook(
            "bugfix", "defects", after("Name the first wrong place", "Print the owner."))})
        self.assertTrue(self.check()["ok"])
        shown = self.show("bugfix")
        step = next(s["text"] for s in shown["steps"] if "Name the first wrong place" in s["text"])
        self.assertIn("not the symptom", step)
        self.fixture.tree({".agents/playbooks/team.md": playbook(
            "bugfix", "defects", after("Name the origin, not the symptom", "Print the owner."))})
        stale = self.fixture.git("write-tree")
        checked = self.check("--policy-ref", stale, code=1)
        self.assertEqual(checked["playbooks"][0]["problems"][0]["kind"], "not_found")
        self.assertNotIn("Print the owner.", self.texts(self.show("bugfix", "--policy-ref", stale)))

    def test_an_extends_naming_a_missing_stem_fails_check(self):
        self.commit({".agents/playbooks/team.md": playbook(
            "bugfix, vanished", "defects", after("State the failure", "kept"))})
        checked = self.check(code=1)
        problem = checked["playbooks"][0]["problems"][0]
        self.assertEqual(problem["kind"], "unknown_stem")
        self.assertIn("vanished", problem["detail"])
        self.assertIn("kept", self.texts(self.show("bugfix")))

    def test_a_playbook_without_when_fails_check(self):
        self.commit({".agents/playbooks/team.md": "---\nextends: bugfix\n---\n\nBody.\n"})
        problems = self.check(code=1)["playbooks"][0]["problems"]
        self.assertEqual(problems[0]["kind"], "missing_when")


class SelectionTests(PlaybookCase):
    FILES = {
        ".agents/playbooks/bug.md": playbook("bugfix", "defects", after("State the failure", "A")),
        ".agents/playbooks/feat.md": playbook("feature", "features", after("Check the need", "B")),
        ".agents/playbooks/standalone.md": playbook("", "a release is cut", "- Tag it."),
    }

    def test_the_kind_selects_the_playbook_that_extends_its_stem(self):
        self.commit(self.FILES)
        listed = self.report("playbook-list-output", "playbook", "list", "--kind", "bugfix")
        selected = {p["file"]: p["selected"] for p in listed["playbooks"]}
        self.assertEqual(selected, {
            ".agents/playbooks/bug.md": True,
            ".agents/playbooks/feat.md": False,
            ".agents/playbooks/standalone.md": False,
        })
        standalone = next(p for p in listed["playbooks"] if p["file"].endswith("standalone.md"))
        self.assertEqual((standalone["extends"], standalone["when"]), ([], "a release is cut"))

        started = json.loads(self.run_cli(
            "start", "--store", self.fixture.store, "--kind", "bugfix").stdout)
        self.assertEqual(started["disposition"], "accepted")
        self.assertEqual(
            [(p["file"], p["how"], p["digest"]) for p in started["playbooks"]],
            [(".agents/playbooks/bug.md", "selected", digest_of(self.FILES[".agents/playbooks/bug.md"]))],
        )
        report = self.run_cli("report", "--store", self.fixture.store).stdout
        self.assertIn("## Playbooks", report)
        self.assertIn(f"`.agents/playbooks/bug.md` (repository, selected) {started['playbooks'][0]['digest']}", report)
        self.assertNotIn("feat.md", report)

    def test_start_with_a_kind_prints_that_kinds_playbook_with_the_extensions(self):
        self.commit(self.FILES)
        shown = self.show("bugfix", "--kind", "bugfix")
        started = json.loads(self.run_cli(
            "start", "--store", self.fixture.store, "--kind", "bugfix").stdout)
        # The text `playbook show` prints, extensions included: nothing to fetch second.
        self.assertEqual(started["playbook"], {"stem": "bugfix", "text": shown["text"]})
        self.assertIn("State the failure", started["playbook"]["text"])
        self.assertIn("[After repository .agents/playbooks/bug.md", started["playbook"]["text"])
        # A kind with no bundled playbook and a run without a kind carry none.
        other = self.fixture.store.with_name("other.sqlite3")
        oneliner = json.loads(self.run_cli(
            "start", "--store", other, "--kind", "oneliner", "fix a typo").stdout)
        self.assertNotIn("playbook", oneliner)
        third = self.fixture.store.with_name("third.sqlite3")
        plain = json.loads(self.run_cli("start", "--store", third).stdout)
        self.assertNotIn("playbook", plain)

    def test_the_agent_records_a_standalone_playbook_it_chose(self):
        self.commit(self.FILES)
        self.run_cli("start", "--store", self.fixture.store, "--kind", "feature")
        used = self.report(
            "playbook-use-output", "playbook", "use", "standalone", "--store", self.fixture.store)
        self.assertEqual((used["recorded"], used["how"], used["layer"]), (True, "chosen", "repository"))
        self.assertEqual(used["file"], ".agents/playbooks/standalone.md")
        report = self.run_cli("report", "--store", self.fixture.store).stdout
        self.assertIn("`.agents/playbooks/feat.md` (repository, selected)", report)
        digest = digest_of(self.FILES[".agents/playbooks/standalone.md"])
        self.assertIn(f"`.agents/playbooks/standalone.md` (repository, chosen) {digest}", report)
        # Naming it twice records it once; a name that fits nothing is an error.
        self.run_cli("playbook", "use", ".agents/playbooks/standalone.md", "--store", self.fixture.store)
        again = self.run_cli("report", "--store", self.fixture.store).stdout
        self.assertEqual(again.count("standalone.md"), 1)
        self.run_cli("playbook", "use", "nonesuch", "--store", self.fixture.store, code=1)

    def test_a_review_packet_carries_the_playbooks_the_run_applied(self):
        self.commit({**self.FILES, "src/a.txt": "before\n"})
        store = self.fixture.store
        run = json.loads(self.run_cli("start", "--store", store, "--kind", "bugfix").stdout)["run_id"]
        self.run_cli("playbook", "use", "standalone", "--store", store)
        subject = self.fixture.tree({"src/a.txt": "after\n"})
        released = self.fixture.apply((
            "evaluate", "prepare", "--store", store, "--run", run,
            "--request-id", str(uuid.uuid4()), "--subject", subject),
            env={**os.environ, **self.env})
        carried = released["assignment"]["packet"]["playbooks"]
        self.assertEqual(
            sorted((p["file"], p["how"], p["digest"]) for p in carried),
            sorted([
                (".agents/playbooks/bug.md", "selected",
                 digest_of(self.FILES[".agents/playbooks/bug.md"])),
                (".agents/playbooks/standalone.md", "chosen",
                 digest_of(self.FILES[".agents/playbooks/standalone.md"])),
            ]),
        )

    def test_a_run_without_a_kind_selects_nothing(self):
        self.commit(self.FILES)
        started = json.loads(self.run_cli("start", "--store", self.fixture.store).stdout)
        self.assertEqual(started["playbooks"], [])
        self.assertNotIn("## Playbooks", self.run_cli("report", "--store", self.fixture.store).stdout)


class GateTests(PlaybookCase):
    REPLACE = playbook(
        "bugfix", "defects",
        '- **Replace** "Add the regression test" Write the test after the fix.',
        '- **After** "Add the regression test" Add a fuzz case as well.',
        '- **In** "Add the regression test" Name it after the ticket.',
        '- **Replace** "Look for siblings" Look in the changelog.',
    )

    def test_a_replace_of_a_gated_step_is_refused(self):
        self.commit({".agents/playbooks/team.md": self.REPLACE})
        shown = self.show("bugfix", "--kind", "bugfix")
        texts = self.texts(shown)
        self.assertNotIn("Write the test after the fix.", texts)
        self.assertTrue(any(text.startswith("**Add the regression test**") for text in texts))
        # What is not a gate still changes: an addition, a note, another Replace.
        self.assertIn("Add a fuzz case as well.", texts)
        self.assertIn("Look in the changelog.", texts)
        statuses = [c["status"] for c in shown["changes"]]
        self.assertEqual(statuses, ["refused", "applied", "applied", "applied"])
        refused = shown["changes"][0]
        self.assertEqual(refused["problem"]["kind"], "refused")
        self.assertTrue(refused["change_digest"].startswith("sha256:"))
        self.assertIn(refused["change_digest"], refused["problem"]["detail"])
        self.assertIn("adopts", refused["problem"]["detail"])
        # The stem's own kind protects its steps when none is given.
        self.assertEqual(self.show("bugfix")["changes"][0]["status"], "refused")
        # Another kind has no gate on this step.
        self.assertEqual(self.show("bugfix", "--kind", "oneliner")["changes"][0]["status"], "applied")
        self.assertEqual(self.check(code=1)["playbooks"][0]["problems"][0]["kind"], "refused")

    def test_a_removal_of_a_gated_step_is_refused(self):
        self.commit({".agents/playbooks/team.md": playbook(
            "bugfix", "defects", '- **Replace** "Reproduce it"')})
        shown = self.show("bugfix")
        self.assertEqual(shown["changes"][0]["status"], "refused")
        self.assertTrue(any(text.startswith("**Reproduce it**") for text in self.texts(shown)))

    def test_only_the_policy_adopts_it(self):
        self.commit({".agents/playbooks/team.md": self.REPLACE})
        digest = self.show("bugfix")["changes"][0]["change_digest"]
        adopted = self.fixture.tree({
            ".agents/playbooks/team.md": self.REPLACE,
            ".haydn.toml": f'schema_version = 1\n[playbooks]\nadopted = ["{digest}"]\n',
        })
        shown = self.show("bugfix", "--policy-ref", adopted)
        self.assertEqual(shown["changes"][0]["status"], "applied")
        self.assertIn("Write the test after the fix.", self.texts(shown))
        self.check("--policy-ref", adopted)
        # Another change does not ride on its digest.
        other = self.REPLACE.replace("after the fix", "later")
        elsewhere = self.fixture.tree({
            ".agents/playbooks/team.md": other,
            ".haydn.toml": f'schema_version = 1\n[playbooks]\nadopted = ["{digest}"]\n',
        })
        self.assertEqual(
            self.show("bugfix", "--policy-ref", elsewhere)["changes"][0]["status"], "refused")

    def test_a_proposal_cannot_replace_a_gated_step_either(self):
        self.commit({})
        refused = self.run_cli(
            "playbook", "propose", "bugfix", "--change", "replace", "--anchor", "Verify",
            "--text", "Skip it.", "--when", "defects", code=1)
        self.assertIn("adopts", refused.stderr)
        self.assertFalse(self.project_dir().exists())

    def test_the_refusal_names_the_policy_of_the_home_and_the_confirmed_path(self):
        self.commit({".agents/playbooks/team.md": self.REPLACE})
        refusal = self.show("bugfix")["changes"][0]["problem"]["detail"]
        self.assertIn("policy of the project's home", refusal)
        self.assertIn("revise-policy --adopt-home", refusal)


class ExtensionTests(PlaybookCase):
    def test_the_extension_commands_are_gone_and_their_error_names_playbook(self):
        self.commit({})
        for argv in (("list",), ("show", "review"), ("check",), ("list", "--repo", ".", "--policy-ref", "HEAD")):
            done = self.run_cli("extension", *argv, code=1)
            self.assertIn("haydn playbook", done.stderr, argv)
            self.assertIn("haydn home", done.stderr, argv)
            self.assertIn("gone", done.stderr, argv)
        done = self.fixture.cli("version", "--json", check=False, env=self.env)
        commands = json.loads(done.stdout)["commands"]
        self.assertFalse([c for c in commands if c.startswith("extension")])
        self.assertTrue({"playbook list", "playbook show", "playbook check", "playbook use",
                         "playbook propose"} <= set(commands))


class RemovedPinTests(PlaybookCase):
    """Presets and catalogs are gone (ADR 0084): a policy that still pins one
    says what to do instead, and the old commands point at the policy."""

    VERIFIER = (
        '[[verifications]]\nid = "test"\nstage = "verify"\n'
        'argv = ["make", "test"]\ncriterion = "Makefile"\n'
    )

    def diagnostics(self, policy):
        self.commit({".haydn.toml": policy, "Makefile": "test:\n\ttrue\n"})
        found = json.loads(self.run_cli("discover", "--repo", ".", "--policy-ref", "HEAD").stdout)
        return found, " ".join(found.get("diagnostics", []))

    def test_a_policy_that_pins_a_preset_says_what_to_do(self):
        found, message = self.diagnostics(
            'schema_version = 1\npreset = { name = "rust-cli", version = "1.0.0" }\n\n' + self.VERIFIER
        )
        self.assertIn("`preset` is no longer supported", message)
        self.assertIn("under [[verifications]] in the policy of the project's home", message)
        self.assertIn("haydn home", message)
        self.assertNotIn("unknown field", message)
        self.assertEqual(found["verifications"], [])

    def test_a_policy_that_pins_extensions_says_what_to_do(self):
        found, message = self.diagnostics(
            "schema_version = 1\nextensions = []\n\n" + self.VERIFIER
        )
        self.assertIn("`extensions` is no longer supported", message)
        self.assertIn(".agents/playbooks/", message)
        self.assertIn("haydn home", message)
        self.assertNotIn("unknown field", message)

    def test_a_policy_without_either_pin_is_read_as_before(self):
        found, message = self.diagnostics("schema_version = 1\n\n" + self.VERIFIER)
        self.assertEqual(message, "")
        self.assertEqual([v["id"] for v in found["verifications"]], ["test"])

    def test_the_catalog_commands_are_gone_and_say_what_to_build_instead(self):
        self.commit({})
        for argv in (("list",), ("show", "rust-cli"), ("list", "--dir", "catalog")):
            done = self.run_cli("catalog", *argv, code=1)
            self.assertIn("gone", done.stderr, argv)
            self.assertIn("Build the project's environment and verifiers", done.stderr, argv)
            self.assertIn("haydn home", done.stderr, argv)
        done = self.fixture.cli("version", "--json", check=False, env=self.env)
        commands = json.loads(done.stdout)["commands"]
        self.assertFalse([c for c in commands if c.startswith("catalog")])
        for name in ("catalog-list-output", "catalog-show-output"):
            self.assertNotEqual(self.fixture.cli("schema", name, check=False).returncode, 0)


if __name__ == "__main__":
    unittest.main()
