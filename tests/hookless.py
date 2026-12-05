"""Enforcement that does not depend on host hooks (ADR 0105).

A run driven only through the CLI says so (`enforcement: cli-only`) until a host
hook runs in its checkout; the git `pre-push` hook Haydn installs by itself
scans every push from any harness; and each rule a host hook enforces has a
command that holds it whatever the host does.
"""

import json
import os
import sqlite3
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

from conformance import BINARY, Fixture
from egress import token

TARGET = "refs/remotes/origin/main"
POLICY = (
    "schema_version = 1\n"
    f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = []\nindependent_review = false\n'
    '[verification]\nisolation = "process"\n'
    '[[verifications]]\nid = "probe"\nstage = "verify"\n'
    'argv = ["/bin/sh", "probe.sh"]\ncriterion = "CONTRIBUTING.md"\n'
)
GIT = "/usr/bin/git"
IDENTITY = {
    "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid",
    "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.invalid",
}
# What a message to the agent must never say: the user does not run Haydn.
BANNED = ("the user runs", "the operator runs", "ask the user to run", "recommend")


class Scene(unittest.TestCase):
    """A repository on a task branch with a bare remote, a run, and a store."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-hookless-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name).resolve()
        self.fixture = Fixture(str(self.folder))
        config = self.folder / "config" / "haydn"
        config.mkdir(parents=True)
        (config / "config.toml").write_text(
            '[automation]\napproval = "manual"\ndelivery = "manual"\n', encoding="utf-8")
        self.env = {**os.environ, **IDENTITY, "XDG_CONFIG_HOME": str(self.folder / "config"),
                    "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull,
                    "HAYDN_RUN_STORE": str(self.fixture.store)}
        self.remote = self.folder / "remote.git"
        subprocess.run([GIT, "init", "-q", "--bare", "-b", "main", self.remote], check=True, env=self.env)
        self.repo = self.fixture.repo
        self.store = self.fixture.store
        git = self.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({".haydn.toml": POLICY, "CONTRIBUTING.md": "Run probe.sh.\n", "probe.sh": "true\n"})
        git("-c", "commit.gpgsign=false", "commit", "-q", "-m", "baseline")
        git("remote", "add", "origin", str(self.remote))
        git("push", "-q", "origin", "main")
        git("fetch", "-q", "origin")
        git("switch", "-q", "-c", "task/hookless")

    def git(self, *argv, cwd=None, check=True):
        done = subprocess.run([GIT, "-C", cwd or self.repo, "-c", "commit.gpgsign=false", *argv],
                              capture_output=True, text=True, env=self.env)
        if check and done.returncode:
            raise AssertionError(done.stderr)
        return done

    def cli(self, *argv, check=True, cwd=None, env=None, full=True, payload=None):
        done = subprocess.run(
            [BINARY, *(["--full"] if full else []), *argv], cwd=cwd or self.repo, text=True,
            capture_output=True, input=payload, timeout=90, env={**self.env, **(env or {})})
        if check and done.returncode:
            raise AssertionError(done.stderr)
        return done

    def start(self):
        return json.loads(self.cli("start", "--store", self.store).stdout)["run_id"]

    def status(self, run, **kw):
        return json.loads(self.cli("status", "--store", self.store, "--run", run, **kw).stdout)

    def hook(self, event, payload, **kw):
        payload = {"cwd": str(self.repo), "session_id": "s1", **payload}
        return self.cli("hook", event, "--store", self.store, payload=json.dumps(payload), **kw)

    def pre_push(self):
        common = self.git("rev-parse", "--path-format=absolute", "--git-common-dir").stdout.strip()
        return Path(common) / "hooks/pre-push"

    def forget_the_hook(self):
        """Back to a repository Haydn has not touched: setting the scene already ran Haydn."""
        for path in self.pre_push().parent.glob("pre-push*"):
            path.unlink()

    def commit(self, files, message):
        for name, text in files.items():
            path = self.repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
            self.git("add", "--", name)
        self.git("commit", "-q", "-m", message)


class LivenessTests(Scene):
    def test_a_run_driven_only_through_the_cli_is_cli_only_until_a_hook_runs(self):
        run = self.start()
        full = self.status(run)
        self.assertEqual(full["enforcement"]["state"], "cli-only", full)
        advice = full["enforcement"]["advice"]
        # It says what is not held early and what still holds, to the agent.
        self.assertIn("Not held early", advice)
        self.assertIn("`deliver`", advice)
        self.assertIn("`report` marks it unverified", advice)
        for banned in BANNED:
            self.assertNotIn(banned, advice)
        # The default, concise status carries it too.
        summary = self.status(run, full=False)
        self.assertEqual(summary["enforcement"]["state"], "cli-only")
        # `report` and `doctor` show the same.
        self.assertIn("enforcement: cli-only", self.cli("report", "--store", self.store, "--run", run).stdout)
        doctor = json.loads(self.cli(
            "doctor", "--store", self.store, env={"HAYDN_TEST_PROBES": "git=git version 2.45.0"}).stdout)
        found = {item["name"]: item for item in doctor["items"]}
        self.assertEqual(found["enforcement"]["state"], "warning", doctor)
        self.assertIn("cli-only", found["enforcement"]["detail"])
        # CLI work does not change it: only a hook does.
        self.cli("check", "--store", self.store, "probe")
        self.assertEqual(self.status(run)["enforcement"]["state"], "cli-only")
        # One hook call in this checkout, and it is gone from every place.
        self.hook("pre-tool-use", {"tool_name": "Bash", "tool_input": {"command": "ls"}})
        self.assertNotIn("enforcement", self.status(run))
        self.assertNotIn("enforcement: cli-only",
                         self.cli("report", "--store", self.store, "--run", run).stdout)
        doctor = json.loads(self.cli(
            "doctor", "--store", self.store, env={"HAYDN_TEST_PROBES": "git=git version 2.45.0"}).stdout)
        self.assertNotIn("enforcement", {item["name"] for item in doctor["items"]})

    def test_a_hook_in_another_checkout_does_not_count(self):
        run = self.start()
        other = self.folder / "elsewhere"
        subprocess.run([GIT, "init", "-q", other], check=True, env=self.env)
        self.hook("pre-tool-use", {"cwd": str(other), "tool_name": "Bash", "tool_input": {"command": "ls"}})
        self.assertEqual(self.status(run)["enforcement"]["state"], "cli-only")

    def test_a_hook_binary_older_than_the_store_is_off_until_a_current_hook_runs(self):
        run = self.start()
        self.hook("pre-tool-use", {"tool_name": "Bash", "tool_input": {"command": "ls"}})
        self.assertNotIn("enforcement", self.status(run))
        # A newer release wrote the store: this binary reads it as newer, so its hook allows and says so.
        connection = sqlite3.connect(self.store)
        (version,) = connection.execute("pragma user_version").fetchone()
        connection.execute("pragma user_version = 99999")
        connection.commit()
        connection.close()
        failed = self.hook("pre-tool-use", {"tool_name": "Bash", "tool_input": {"command": "ls"}}, check=False)
        self.assertIn("allowing", failed.stderr)
        connection = sqlite3.connect(self.store)
        connection.execute(f"pragma user_version = {version}")
        connection.commit()
        connection.close()
        shown = self.status(run)["enforcement"]
        self.assertEqual(shown["state"], "off (binary older than store)", shown)
        self.assertIn("scripts/install.sh", shown["advice"])
        self.assertIn("enforcement: off (binary older than store)",
                      self.cli("report", "--store", self.store, "--run", run).stdout)
        # A hook that can read the store again clears it.
        self.hook("pre-tool-use", {"tool_name": "Bash", "tool_input": {"command": "ls"}})
        self.assertNotIn("enforcement", self.status(run))

    def test_git_does_not_count_as_a_host_hook(self):
        run = self.start()
        self.commit({"src/a.txt": "one\n"}, "change")
        self.git("push", "-q", "origin", "task/hookless")
        self.assertEqual(self.status(run)["enforcement"]["state"], "cli-only")


class GitHookTests(Scene):
    def test_any_command_installs_it_by_itself_and_it_stays_put(self):
        self.forget_the_hook()
        self.assertFalse(self.pre_push().exists())
        self.cli("status", "--store", self.store, check=False)
        hook = self.pre_push()
        self.assertTrue(hook.is_file())
        self.assertTrue(hook.stat().st_mode & stat.S_IXUSR)
        text = hook.read_text()
        self.assertIn("hook git-pre-push", text)
        before = hook.stat().st_mtime_ns
        self.cli("status", "--store", self.store, check=False)
        self.assertEqual(hook.stat().st_mtime_ns, before)
        self.assertEqual(hook.read_text(), text)

    def test_a_host_hook_installs_it_too(self):
        self.forget_the_hook()
        self.hook("session-start", {"hook_event_name": "SessionStart"})
        self.assertTrue(self.pre_push().is_file())

    def test_a_linked_worktree_shares_the_one_in_the_common_directory(self):
        linked = self.folder / "linked"
        self.git("worktree", "add", "-q", "-b", "task/linked", str(linked))
        self.cli("status", "--store", self.store, cwd=linked, check=False)
        common = Path(self.git("rev-parse", "--path-format=absolute", "--git-common-dir").stdout.strip())
        self.assertTrue((common / "hooks/pre-push").is_file())
        # A push from the worktree is scanned by it.
        self.commit_in(linked, {"k.txt": f"key = {token()}\n"})
        refused = self.git("push", "origin", "task/linked", cwd=linked, check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("github_token", refused.stderr)

    def commit_in(self, cwd, files):
        for name, text in files.items():
            (Path(cwd) / name).write_text(text, encoding="utf-8")
            self.git("add", "--", name, cwd=cwd)
        self.git("commit", "-q", "-m", "work", cwd=cwd)

    def test_it_scans_a_push_from_any_harness_and_says_what_to_do(self):
        self.cli("status", "--store", self.store, check=False)
        secret = token()
        self.commit({"src/app.txt": f"one\nkey = {secret}\n"}, "add config")
        refused = self.git("push", "origin", "task/hookless", check=False)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("src/app.txt:2", refused.stderr)
        self.assertIn("github_token", refused.stderr)
        self.assertNotIn(secret, refused.stderr + refused.stdout)
        self.assertIn("The push was not made", refused.stderr)
        for banned in BANNED:
            self.assertNotIn(banned, refused.stderr)
        # The remote has nothing of it.
        self.assertEqual(self.git("ls-remote", "origin", "task/hookless").stdout.strip(), "")
        # Once the secret is gone from the history, the push goes through and is recorded.
        self.git("reset", "-q", "--hard", "origin/main")
        self.commit({"src/app.txt": "one\n"}, "clean")
        done = self.git("push", "origin", "task/hookless", check=False)
        self.assertEqual(done.returncode, 0, done.stderr)
        ledger = json.loads(self.cli("egress", "list", "--store", self.store).stdout)["entries"]
        mine = [entry for entry in ledger if entry["destination"] == "origin/task/hookless"]
        self.assertEqual([entry["sink"] for entry in mine], ["push"])

    def test_an_existing_pre_push_keeps_running_and_can_still_refuse(self):
        self.forget_the_hook()
        marker = self.folder / "ran"
        hooks = Path(self.git("rev-parse", "--path-format=absolute", "--git-common-dir").stdout.strip()) / "hooks"
        hooks.mkdir(exist_ok=True)
        existing = hooks / "pre-push"
        existing.write_text(f'#!/bin/sh\necho "$1" >> {marker}\ncat >> {marker}\nexit "${{FAIL:-0}}"\n')
        existing.chmod(0o755)
        self.cli("status", "--store", self.store, check=False)
        self.assertTrue((hooks / "pre-push.before-haydn").is_file())
        self.assertIn("hook git-pre-push", existing.read_text())
        self.commit({"src/a.txt": "one\n"}, "change")
        self.assertEqual(self.git("push", "origin", "task/hookless", check=False).returncode, 0)
        ran = marker.read_text()
        self.assertIn("origin", ran)
        self.assertIn("refs/heads/task/hookless", ran)
        # A hook that refuses stops the push before Haydn's, as it always did.
        self.commit({"src/b.txt": "two\n"}, "more")
        failed = subprocess.run([GIT, "-C", self.repo, "push", "origin", "task/hookless"], capture_output=True,
                                text=True, env={**self.env, "FAIL": "7"})
        self.assertNotEqual(failed.returncode, 0)
        # Running Haydn again changes nothing: still one chained hook, Haydn's in place.
        self.cli("status", "--store", self.store, check=False)
        self.assertEqual(sorted(path.name for path in hooks.glob("pre-push*")),
                         ["pre-push", "pre-push.before-haydn"])

    def test_a_hooks_path_in_the_repository_is_not_written_and_the_agent_is_told(self):
        self.forget_the_hook()
        tracked = self.repo / ".githooks"
        tracked.mkdir()
        (tracked / "pre-push").write_text("#!/bin/sh\nexit 0\n")
        (tracked / "pre-push").chmod(0o755)
        self.git("config", "core.hooksPath", ".githooks")
        before = (self.repo / ".git/config").read_text()
        run = self.start()
        self.assertFalse(self.pre_push().exists())
        self.assertEqual((tracked / "pre-push").read_text(), "#!/bin/sh\nexit 0\n")
        self.assertEqual((self.repo / ".git/config").read_text(), before)
        shown = self.status(run)["git_pre_push"]
        self.assertEqual(shown, {"state": "hooks_path", "path": ".githooks", "in_repository": True})
        report = self.cli("report", "--store", self.store, "--run", run).stdout
        self.assertIn("haydn hook git-pre-push", report)
        doctor = json.loads(self.cli(
            "doctor", "--store", self.store, env={"HAYDN_TEST_PROBES": "git=git version 2.45.0"}).stdout)
        item = {item["name"]: item for item in doctor["items"]}["git-pre-push"]
        self.assertEqual(item["state"], "warning")
        self.assertIn("as part of your change", item["fix"])
        for banned in BANNED:
            self.assertNotIn(banned, item["fix"])

    def test_it_never_touches_identity_or_signing_configuration(self):
        before = self.git("config", "--local", "--list").stdout
        self.cli("status", "--store", self.store, check=False)
        self.cli("doctor", "--store", self.store, check=False)
        self.assertEqual(self.git("config", "--local", "--list").stdout, before)

    def test_doctor_reports_it_installed(self):
        doctor = json.loads(self.cli(
            "doctor", "--store", self.store, env={"HAYDN_TEST_PROBES": "git=git version 2.45.0"}).stdout)
        item = {item["name"]: item for item in doctor["items"]}["git-pre-push"]
        self.assertEqual(item["state"], "ok", item)


class HostCapabilityTests(Scene):
    def test_doctor_prints_what_the_host_in_use_delivers_and_includes_codex(self):
        probes = "git=git version 2.45.0;codex=codex-cli 0.174.0;opencode=2.0.1;omp=14.0"
        doctor = json.loads(self.cli(
            "doctor", "--store", self.store, "--host", "codex", "--host", "opencode", "--host", "omp",
            env={"HAYDN_TEST_PROBES": probes}).stdout)
        items = {item["name"]: item for item in doctor["items"]}
        self.assertEqual(items["codex"]["state"], "ok")
        self.assertEqual(items["hooks of codex"]["state"], "ok", items["hooks of codex"])
        self.assertIn("delegate-stop", items["hooks of codex"]["detail"])
        opencode = items["hooks of opencode-2"]
        self.assertEqual(opencode["state"], "warning")
        self.assertIn("does not deliver prompt", opencode["detail"])
        self.assertIn("answers", opencode["detail"])
        self.assertIn("hooks of omp", items)
        for item in items.values():
            for text in (item["detail"], item.get("fix") or ""):
                for banned in BANNED:
                    self.assertNotIn(banned, text)


class BoundaryTests(Scene):
    """Each rule a hook enforces has a command that holds it with no host."""

    def test_report_marks_an_unmet_criterion_unverified_and_handoff_refuses_it(self):
        run = self.start()
        self.cli("criterion", "add", "--store", self.store, "--id", "C1", "--check", "probe",
                 "the probe passes")
        report = self.cli("report", "--store", self.store, "--run", run).stdout
        self.assertIn("C1", report)
        self.assertRegex(report, r"(?i)unverified|criterion_unverified|no receipt|not (yet )?verified")
        status = self.status(run)
        self.assertEqual([c["state"] for c in status["criteria"]], ["criterion_unverified"])
        subject = self.git("rev-parse", "HEAD^{tree}").stdout.strip()
        handoff = self.cli("handoff", "--store", self.store, "--run", run, "--subject", subject,
                           "--repo", str(self.repo), check=False)
        text = handoff.stdout + handoff.stderr
        self.assertIn("C1", text)
        self.assertIn("criterion_unverified", text)

    def test_an_operator_command_refuses_without_a_terminal_or_a_reported_answer(self):
        run = self.start()
        subject = self.git("rev-parse", "HEAD^{tree}").stdout.strip()
        done = self.cli("deliver", "--store", self.store, "--run", run, "--subject", subject,
                        "--request-id", "33333333-3333-4333-8333-333333333333", check=False)
        self.assertNotEqual(done.returncode, 0)
        self.assertRegex(done.stderr + done.stdout, r"(?i)terminal|confirm|answer|operator")

    def test_status_and_continue_say_what_session_start_says_about_the_run(self):
        run = self.start()
        started = self.hook("session-start", {"hook_event_name": "SessionStart", "source": "startup"})
        context = json.loads(started.stdout)["hookSpecificOutput"]["additionalContext"] if started.stdout.strip() else ""
        status = self.status(run)
        continued = json.loads(self.cli("continue", "--store", self.store, "--run", run,
                                         "--request-id", "44444444-4444-4444-8444-444444444444",
                                         "--max-transitions", "1").stdout)
        self.assertEqual(status["run_id"], run)
        self.assertIn("next_action", status)
        self.assertIn("next_action", continued)
        self.assertEqual(status["next_action"]["action"], continued["next_action"]["action"])
        # What a hook says at the start is the run `status` names.
        self.assertIn(run, context, context)

    def test_a_body_with_a_secret_is_not_drafted_so_gh_bodies_have_a_boundary(self):
        run = self.start()
        revision = self.status(run)["revision"]
        secret = token("c")
        done = self.cli(
            "external", "draft", "--store", self.store, "--run", run, "--revision", revision,
            "--request-id", "11111111-1111-4111-8111-111111111111", "--target", "pr_comment",
            "--target-ref", "#1", payload=f"the key is {secret}\n", check=False)
        refused = json.loads(done.stdout)
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertIn("github_token", done.stdout)
        self.assertNotIn(secret, done.stderr + done.stdout)
        clean = self.cli(
            "external", "draft", "--store", self.store, "--run", run, "--revision", revision,
            "--request-id", "22222222-2222-4222-8222-222222222222", "--target", "pr_comment",
            "--target-ref", "#1", payload="looks fine\n", check=False)
        self.assertEqual(clean.returncode, 0, clean.stderr)


    def draft(self, run, revision, request_id, text):
        return self.cli(
            "external", "draft", "--store", self.store, "--run", run, "--revision", revision,
            "--request-id", request_id, "--target", "pr_comment", "--target-ref", "#1",
            payload=text, check=False)

    def test_a_draft_is_held_to_the_project_patterns_egress_holds_a_push_to(self):
        home = Path(self.cli("home").stdout.strip())
        (home / "policy.toml").write_text(
            'schema_version = 1\n[[redact.patterns]]\nname = "acme"\nprefix = "acme_tok-"\nmin_length = 12\n',
            encoding="utf-8")
        run = self.start()
        revision = self.status(run)["revision"]
        value = "acme_tok-0123456789abcdef"
        done = self.draft(run, revision, "33333333-3333-4333-8333-333333333333", f"see {value}\n")
        refused = json.loads(done.stdout)
        self.assertEqual(refused["disposition"], "rejected", refused)
        self.assertIn("acme", done.stdout)
        self.assertNotIn(value, done.stdout + done.stderr)
        # The same pattern holds the push, which is the one owner of the rule.
        self.commit({"leak.txt": f"v={value}\n"}, "leak")
        pushed = self.git("push", "origin", "HEAD:refs/heads/task/leak", check=False)
        self.assertNotEqual(pushed.returncode, 0, pushed.stderr)
        self.assertIn("acme", pushed.stderr)
        clean = self.draft(run, revision, "44444444-4444-4444-8444-444444444444", "nothing here\n")
        self.assertEqual(clean.returncode, 0, clean.stderr)


# The test that shows each rule's boundary holds with no host, by rule id of
# enforcement::RULES. A rule a hook enforces that is not here fails the next test.
PROOFS = {
    "stop-hold": ["hookless:BoundaryTests.test_report_marks_an_unmet_criterion_unverified_and_handoff_refuses_it"],
    "egress": ["hookless:GitHookTests.test_it_scans_a_push_from_any_harness_and_says_what_to_do",
               "hookless:BoundaryTests.test_a_body_with_a_secret_is_not_drafted_so_gh_bodies_have_a_boundary"],
    "operator-action": ["hookless:BoundaryTests.test_an_operator_command_refuses_without_a_terminal_or_a_reported_answer"],
    "session-context": ["hookless:BoundaryTests.test_status_and_continue_say_what_session_start_says_about_the_run"],
    "worktree": ["worktree:WorktreeTests.test_an_error_gate_holds_delivery_and_denies_work_elsewhere"],
    "scope-edit": ["findings:FindingTests.test_an_unrelated_reformat_holds_delivery_until_reverted"],
    "policy-edit": ["policy_revisions:PolicyRevisionTests.test_requires_an_operator_and_records_one_exact_revision"],
    "hook-self": ["hooks:DetectorTests.test_an_agent_cannot_report_events_to_haydn_itself"],
    # Rules no command stands in front of: `doctor` lists them as uncovered where hooks do not run.
    "undelivered-commit": "host-only",
    "advice": "host-only",
    "destructive-command": "host-only",
}


class RuleTableTests(unittest.TestCase):
    def rules(self):
        source = (Path(__file__).resolve().parent.parent / "crates/haydn-core/src/enforcement.rs").read_text()
        table = source.split("pub const RULES")[1].split("\n];")[0]
        found = {}
        for block in table.split("Rule {")[1:]:
            identifier = block.split('id: "')[1].split('"')[0]
            found[identifier] = "host_only: Some(" in block
        return found

    def test_every_rule_a_host_hook_enforces_has_a_command_that_holds_it_or_says_it_has_none(self):
        rules = self.rules()
        self.assertEqual(sorted(rules), sorted(PROOFS), "a rule of enforcement::RULES has no proof here")
        import importlib
        for identifier, host_only in rules.items():
            proof = PROOFS[identifier]
            if host_only:
                self.assertEqual(proof, "host-only", identifier)
                continue
            self.assertNotEqual(proof, "host-only", f"{identifier} has a boundary in RULES")
            for name in proof:
                module, path = name.split(":")
                owner, test = path.split(".")
                found = getattr(importlib.import_module(module), owner, None)
                self.assertTrue(found is not None and hasattr(found, test), f"{identifier}: {name} does not exist")

    def test_the_commands_a_boundary_names_are_commands_of_the_executable(self):
        source = (Path(__file__).resolve().parent.parent / "crates/haydn-core/src/enforcement.rs").read_text()
        table = source.split("pub const RULES")[1].split("\n];")[0]
        done = subprocess.run([BINARY, "version", "--json"], capture_output=True, text=True, check=True)
        commands = set(json.loads(done.stdout)["commands"])
        names = {name.split()[0] for line in table.splitlines() if "boundary: &[" in line
                 for name in __import__("re").findall(r'"([^"]+)"', line.split("boundary:")[1])}
        self.assertTrue(names)
        for name in names:
            self.assertIn(name, {command.split()[0] for command in commands}, name)


if __name__ == "__main__":
    unittest.main()
