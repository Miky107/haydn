"""Using Haydn again and again: what a new session is told (ADR 0055), and
what the operator confirms once (ADR 0056, the `[runner]` config).
"""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
import uuid

from conformance import BINARY, Fixture, docker_argv, opening, request

TARGET = "refs/haydn-test/target"
RUNNER = os.environ.get("HAYDN_TEST_RUNNER")


def policy(argv='["/bin/sh", "test.sh"]', extra=""):
    return (
        "schema_version = 1\n"
        f'[delivery]\ntarget_ref = "{TARGET}"\nrequired_verifiers = ["unit"]\nindependent_review = false\n'
        '[[verifications]]\nid = "unit"\nstage = "verify"\n'
        f'argv = {argv}\ncriterion = "CONTRIBUTING.md"\n' + extra
    )


class ContinuityCase(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-continuity-")
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.fixture = Fixture(folder.name)
        self.env = {**os.environ, "XDG_CONFIG_HOME": str(self.folder / "config")}
        self.configure('[automation]\napproval = "manual"\ndelivery = "manual"\n')

    def configure(self, text):
        config = self.folder / "config" / "haydn" / "config.toml"
        config.parent.mkdir(parents=True, exist_ok=True)
        config.write_text(text, encoding="utf-8")

    def commit(self, toml=None, script="true\n", files=None):
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({
            ".haydn.toml": toml or policy(),
            "CONTRIBUTING.md": "Run the unit check before delivery.\n",
            "test.sh": script,
            **(files or {}),
        })
        # A second root would change the project key (its smallest root commit)
        # and with it the home that holds the policy, so a later commit extends HEAD.
        parent = subprocess.run(["git", "-C", self.fixture.repo, "rev-parse", "-q", "--verify", "HEAD"],
                                capture_output=True, text=True).stdout.strip()
        commit = git("commit-tree", git("write-tree"), *(("-p", parent) if parent else ()), "-m", "baseline")
        git("update-ref", "HEAD", commit)
        git("update-ref", TARGET, commit)
        return git("rev-parse", "HEAD^{tree}")

    def branch(self, name):
        self.fixture.git("switch", "-q", "-c", name)

    def open(self):
        opened = opening("HEAD")
        opened["input"]["scope"] = []
        return self.fixture.request(opened)["run_id"]

    def advice(self, store=None):
        output = self.fixture.cli(
            "hook", "session-start", "--store", store or self.fixture.store,
            payload=json.dumps({"cwd": str(self.fixture.repo), "source": "startup"}),
            env=self.env,
        ).stdout
        if not output.strip():
            return None
        return json.loads(output)["hookSpecificOutput"]["additionalContext"]

    def status(self, run):
        return json.loads(self.fixture.cli(
            "status", "--store", self.fixture.store, "--run", run, env=self.env).stdout)

    def reserve(self, run, subject="HEAD"):
        revision = self.fixture.request(request("inspect", run_id=run))["revision"]
        reply = self.fixture.request(request(
            "submit", run_id=run, expected_revision=revision,
            input={"kind": "reserve", "verifier": "unit", "subject": subject},
        ))
        self.assertEqual(reply["disposition"], "reserved", reply)
        return reply["attempt_id"]

    def approve(self, run, attempt, *flags):
        return self.fixture.apply(
            ("approve", "--store", self.fixture.store, "--run", run, "--attempt", attempt, *flags), env=self.env,
        )

    def finish(self, run):
        """Take the next action until the latest attempt has a receipt."""
        for _ in range(20):
            report = json.loads(self.fixture.cli(
                "continue", "--store", self.fixture.store, "--run", run,
                "--request-id", str(uuid.uuid4()), "--max-transitions", "10", env=self.env).stdout)
            if self.status(run)["current_attempt"]["disposition"] == "finished":
                return self.status(run)
        self.fail(report)


class SessionStartTests(ContinuityCase):
    def test_a_repository_with_verifiers_and_no_run_asks_for_one(self):
        self.commit()
        missing = self.folder / "none" / "runs.sqlite3"
        for store in (missing, None):
            advice = self.advice(store)
            self.assertIn("No run is open", advice)
            self.assertIn("unit", advice)
        self.assertFalse(missing.exists())

    def test_hooks_turned_off_say_nothing(self):
        self.commit(policy(extra="[hooks]\nenabled = false\n"))
        self.assertIsNone(self.advice())

    def test_the_only_run_of_this_branch_is_continued(self):
        self.commit()
        self.branch("task/one")
        run = self.open()
        advice = self.advice()
        self.assertIn(f"Haydn run {run} is open", advice)
        self.assertIn(f"check --store {self.fixture.store} VERIFIER", advice)
        self.assertIn("`select_verifier`", advice)
        self.assertIn("without asking for its ID", advice)

    def test_the_short_commands_find_the_run_of_this_branch(self):
        self.commit()
        self.branch("task/one")
        store = ("--store", self.fixture.store)
        started = json.loads(self.fixture.cli("start", *store).stdout)
        self.assertEqual(started["disposition"], "accepted", started)
        again = json.loads(self.fixture.cli("start", *store).stdout)
        self.assertEqual(again["disposition"], "conflict", again)
        added = json.loads(self.fixture.cli(
            "criterion", "add", *store, "--id", "kept", "--check", "unit", "--existing", "It works",
        ).stdout)
        self.assertEqual(added["disposition"], "criterion_recorded", added)
        report = json.loads(self.fixture.cli("status", *store).stdout)
        self.assertEqual(report["run_id"], started["run_id"])
        ticket = self.folder / "ticket.md"
        ticket.write_text(
            "## Outcome\nx\n## Current behavior\nx\n## Scope\nx\n## Acceptance criteria\n"
            "- A1: totals include refunds. Proof: check unit\n"
            "- A2: the export looks right. Proof: attest the product owner\n"
            "## Blocked by\nNone.\n## Decisions and risks\nNone.\n", encoding="utf-8")
        imported = json.loads(self.fixture.cli("criterion", "import", *store, ticket).stdout)
        found = json.loads(self.fixture.cli("runs", "search", "--store", self.fixture.store, "refunds").stdout)
        self.assertEqual(found["runs"][0]["matches"][0].split(":")[0], "criterion A1", found)
        self.assertEqual([c["response"]["disposition"] for c in imported["criteria"]],
                         ["criterion_recorded", "criterion_recorded"], imported)
        summary = self.fixture.cli("report", *store).stdout
        self.assertIn("Nothing was checked", summary)

    def test_an_assignment_worktree_edits_its_writes_and_finds_the_run(self):
        # The strict worktree gate is the one that denies a sibling checkout.
        self.commit(policy(extra='[gates]\nworktree = "error"\n'))
        self.branch("task/whole")
        self.fixture.cli("start", "--store", self.fixture.store)
        self.fixture.git("branch", "slice/queue")
        admitted = json.loads(self.fixture.cli(
            "assignment", "add", "--store", self.fixture.store, "--into", "task/whole",
            "--branch", "slice/queue", "--writes", "queue,queue.md").stdout)
        self.assertEqual(admitted["disposition"], "assignment_admitted", admitted)
        folder = tempfile.TemporaryDirectory(dir=Path.home(), prefix="haydn-slice-")
        self.addCleanup(folder.cleanup)
        worktree = Path(folder.name) / "queue"
        self.fixture.git("worktree", "add", "-q", str(worktree), "slice/queue")

        def edit(path):
            payload = {"cwd": str(worktree), "hook_event_name": "PreToolUse",
                       "tool_name": "Write", "tool_input": {"file_path": str(worktree / path)}}
            return self.fixture.cli("hook", "pre-tool-use", "--store", self.fixture.store,
                                    payload=json.dumps(payload)).stdout

        self.assertNotIn("deny", edit("queue/retry.py"))
        self.assertIn("does not write other.py", edit("other.py"))
        found = subprocess.run(
            [BINARY, "--full", "status", "--store", self.fixture.store], cwd=worktree,
            capture_output=True, text=True, check=True)
        self.assertEqual(json.loads(found.stdout)["run_id"], admitted["run_id"])
        advice = self.fixture.cli(
            "hook", "session-start", "--store", self.fixture.store,
            payload=json.dumps({"cwd": str(worktree), "hook_event_name": "SessionStart",
                                "source": "startup"})).stdout
        self.assertIn("works assignment", advice)
        # Both comma-separated paths were admitted.
        self.assertNotIn("deny", edit("queue.md"))
        self.fixture.git("switch", "-q", "--detach")
        detached = json.loads(self.fixture.cli("status", "--store", self.fixture.store).stdout)
        self.assertEqual(detached["run_id"], admitted["run_id"])

    def test_publishing_waits_for_an_admission_and_work_is_not_discarded(self):
        self.commit(policy(extra=(
            '[hooks]\ndeny_commands = [{ command = "make deploy", reason = "Ask the user." }]\n')))
        self.branch("task/ship")
        run = json.loads(self.fixture.cli("start", "--store", self.fixture.store).stdout)["run_id"]

        def shell(command):
            payload = {"cwd": str(self.fixture.repo), "hook_event_name": "PreToolUse",
                       "tool_name": "Bash", "tool_input": {"command": command}}
            return self.fixture.cli("hook", "pre-tool-use", "--store", self.fixture.store,
                                    payload=json.dumps(payload)).stdout

        self.assertIn("publish admit", shell("git push -u origin task/ship"))
        self.assertIn("Ask the user", shell("sudo make deploy"))
        self.assertIn("can lose work", shell("rm -rf ."))
        # What reaches beyond the checkout is denied, never asked about: the agent names it in its report.
        outward = shell("npm publish")
        self.assertIn("deny", outward)
        self.assertNotIn('"ask"', outward)
        self.assertIn("say in your report what it would do", outward)
        # The tree decides: nothing to lose is allowed, an untracked file is work.
        self.assertEqual(shell("git reset --hard HEAD"), "")
        self.assertEqual(shell("git clean -fd"), "")
        (self.fixture.repo / "notes.txt").write_text("work\n", encoding="utf-8")
        self.assertIn("Keep the work first", shell("git clean -fd"))
        self.assertEqual(shell("git reset --hard HEAD"), "")
        self.assertNotIn("deny", shell("git commit -m 'mention git push'"))
        self.fixture.apply(("publish", "admit", "--store", self.fixture.store, "--run", run))
        self.assertNotIn("deny", shell("git push -u origin task/ship"))
        self.assertNotIn("deny", shell("gh pr create --draft --title x --body y"))
        for refused in ("git push origin main", "git push -f", "gh pr merge 1", "gh pr create -t x"):
            self.assertIn("deny", shell(refused), refused)
        self.fixture.cli("publish", "revoke", "--store", self.fixture.store, "--run", run)
        self.assertIn("deny", shell("git push"))
        self.branch("task/other")
        self.assertNotIn("deny", shell("git reset --hard HEAD"))

    def publication_setup(self):
        self.commit(policy())
        self.branch("task/ship")
        run = json.loads(self.fixture.cli("start", "--store", self.fixture.store).stdout)["run_id"]

        def shell(command, cwd=None):
            payload = {"cwd": str(cwd or self.fixture.repo), "hook_event_name": "PreToolUse",
                       "tool_name": "Bash", "tool_input": {"command": command}}
            return self.fixture.cli("hook", "pre-tool-use", "--store", self.fixture.store,
                                    payload=json.dumps(payload)).stdout

        return run, shell

    def test_a_push_is_judged_against_the_run_of_the_checkout_it_acts_in(self):
        run, shell = self.publication_setup()
        other = self.folder / "other"
        subprocess.run(["/usr/bin/git", "init", "-q", str(other)], check=True)
        sibling = self.folder / "sibling"
        self.fixture.git("worktree", "add", "-q", "-b", "task/sibling", str(sibling))
        push = "git push origin HEAD:main"
        # Pushed from the run's own checkout it is judged, and the denial says what to do next.
        denied = shell(push)
        self.assertIn(run, denied)
        self.assertNotRegex(denied, r"(?i)terminal|run it yourself|have the user")
        # Pushed to another repository, or from a checkout no run binds, it is nobody's gate.
        for command, cwd in (
            (f"cd {other} && {push} 2>&1 | tail -5", None),
            (f"git -C {other} push origin HEAD:main", None),
            (f"cd {sibling} && {push}", None),
            (f"cd {other} && gh pr create --draft --title x", None),
            (push, other),
            (push, sibling),
        ):
            self.assertEqual(shell(command, cwd), "", f"{command} in {cwd}")
        # From elsewhere into the run's checkout it is judged again.
        for command in (f"cd {self.fixture.repo} && {push}", f"git -C {self.fixture.repo} push origin HEAD:main"):
            self.assertIn(run, shell(command, other), command)

    def test_redirections_and_a_reader_do_not_make_a_plain_push_something_else(self):
        run, shell = self.publication_setup()
        for command in ("git push origin task/ship 2>&1 | tail -5", "git push -u origin task/ship >/dev/null 2>&1"):
            denied = shell(command)
            self.assertIn("publish admit", denied, command)
            self.assertNotIn("only a plain push", denied, command)
        self.fixture.apply(("publish", "admit", "--store", self.fixture.store, "--run", run))
        for command in ("git push origin task/ship 2>&1 | tail -5", "git push origin task/ship 2>/dev/null",
                        "git push -u origin task/ship > push.log 2>&1 | head -3"):
            self.assertEqual(shell(command), "", command)
        for command in ("git push origin task/ship:main 2>&1 | tail -5", "git push --force origin task/ship 2>&1"):
            self.assertIn("deny", shell(command), command)

    def test_a_run_on_a_branch_ahead_of_the_target_starts_from_the_target(self):
        base = self.commit()
        self.branch("task/ahead")
        ahead = self.fixture.tree({"more.txt": "x\n"})
        self.fixture.git("update-ref", "HEAD", self.fixture.git(
            "commit-tree", ahead, "-p", "HEAD", "-m", "work").strip())
        run = json.loads(self.fixture.cli("start", "--store", self.fixture.store).stdout)["run_id"]
        inspected = self.fixture.request(request("inspect", run_id=run))
        self.assertEqual(inspected["baseline"], self.fixture.pinned(base), inspected)
        self.assertEqual(inspected["delivery_policy"]["target_ref"], TARGET)

    def test_a_test_command_only_a_readme_shows_is_still_advised(self):
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({"README.md": "Check with `python3 -m unittest -q`.\n", "app.py": "x = 1\n"})
        git("update-ref", "HEAD", git("commit-tree", git("write-tree"), "-m", "baseline"))
        advice = self.advice()
        self.assertIn("`python3 -m unittest -q` in README.md", advice or "")

    def test_two_runs_of_a_branch_are_the_users_choice(self):
        self.commit()
        self.branch("task/one")
        runs = [self.open(), self.open()]
        advice = self.advice()
        for run in runs:
            self.assertIn(run, advice)
        self.assertIn("Do not pick one yourself", advice)
        self.assertNotIn("without asking", advice)

    def test_a_run_of_another_branch_is_only_listed(self):
        self.commit()
        self.branch("task/one")
        run = self.open()
        self.branch("task/two")
        advice = self.advice()
        self.assertIn(run, advice)
        self.assertIn("Do not pick one yourself", advice)

    def test_the_default_branch_binds_nothing(self):
        self.commit()
        self.fixture.git("symbolic-ref", "refs/remotes/origin/HEAD", "refs/remotes/origin/main")
        self.open()
        self.assertIn("Do not pick one yourself", self.advice())


class RunnerConfigTests(ContinuityCase):
    def setup_runner(self, *flags):
        return self.fixture.apply(("setup", "runner", *flags), env=self.env)

    def test_a_toolchain_the_operator_names_is_found_by_a_host_process(self):
        tools = self.folder / "tools"
        tools.mkdir()
        tool = tools / "haydn-test-tool"
        tool.write_text("#!/bin/sh\necho found\n", encoding="utf-8")
        tool.chmod(0o755)
        self.commit(policy(), script="haydn-test-tool\n")
        self.branch("task/tool")
        saved = self.setup_runner("--path", str(tools))
        self.assertEqual(saved["runner"]["path"], [str(tools)])
        run = self.open()
        approved = self.approve(run, self.reserve(run), "--runtime", "process")
        self.assertEqual(approved["runner"], f"process:host+{tools}")
        report = self.finish(run)
        self.assertEqual(report["current_attempt"]["outcome"], "command_succeeded", report)

    def test_settings_for_one_repository_leave_the_default(self):
        self.commit()
        self.setup_runner("--path", "/opt/default")
        saved = self.setup_runner("--repo", str(self.fixture.repo), "--tool", "git")
        self.assertEqual(saved["runner"]["path"], ["/opt/default"])
        [entry] = saved["runner"]["repository"]
        self.assertEqual(entry["root"], str(self.fixture.repo.resolve()))

    def test_a_host_process_approval_applies_and_the_standing_flag_is_ignored(self):
        self.commit()
        self.branch("task/one")
        run = self.open()
        attempt = self.reserve(run)
        done = self.fixture.cli(
            "approve", "--store", self.fixture.store, "--run", run, "--attempt", attempt,
            "--runtime", "process", "--standing", "3", check=False, env=self.env)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(self.status(run)["current_attempt"]["disposition"], "approved")
        # No approval stands for the next attempt.
        self.assertNotIn("standing_approvals", self.status(run))


class DocumentedCommandTests(ContinuityCase):
    def test_a_repository_without_a_policy_names_its_documented_tests(self):
        git = self.fixture.git
        git("symbolic-ref", "HEAD", "refs/heads/main")
        self.fixture.tree({"package.json": '{"scripts": {"test": "node --test"}}\n'})
        git("update-ref", "HEAD", git("commit-tree", git("write-tree"), "-m", "baseline"))
        advice = self.advice()
        self.assertIn("`node --test` in package.json", advice)
        self.assertIn("propose that documented command", advice)


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class AutomaticTests(ContinuityCase):
    def setUp(self):
        super().setUp()
        runner = json.loads(RUNNER)
        options = dict(zip(runner[::2], runner[1::2]))
        self.runner = (
            "[runner]\n"
            f'docker_bin = "{options["--container-client"]}"\n'
            f'docker_socket = "{options["--container-socket"]}"\n'
            f'image = "{options["--runner-image"]}"\n'
        )
        self.configure(self.runner)

    def step(self, run):
        return json.loads(self.fixture.cli(
            "continue", "--store", self.fixture.store, "--run", run,
            "--request-id", str(uuid.uuid4()), "--max-transitions", "10", env=self.env).stdout)

    def start(self, toml=None):
        self.commit(toml)
        self.branch("task/auto")
        run = self.open()
        self.reserve(run)
        return run

    def drive(self, run):
        for _ in range(20):
            report = self.step(run)
            if report["stop"]["reason"] != "repeated":
                return report
        self.fail(json.dumps(report, indent=1)[:6000])

    def test_a_passing_check_is_approved_and_delivered_without_the_operator(self):
        run = self.start()
        self.assertEqual(self.status(run)["next_action"]["action"], "approve_automatically")
        report = self.drive(run)
        self.assertEqual(report["stop"]["reason"], "delivered", report)
        state = self.fixture.request(request("inspect", run_id=run))
        self.assertTrue(state["attempts"][-1]["automatic"], state)

    def test_mutants_of_the_change_are_caught_or_survive_and_the_run_ends_on_the_candidate(self):
        # test.sh fails only when the flag the change adds is broken.
        self.commit(script='grep -q "limit = 10" app.sh\n', files={"app.sh": "limit = 1\n"})
        self.branch("task/auto")
        self.fixture.cli("start", "--store", self.fixture.store)
        (self.fixture.repo / "app.sh").write_text("limit = 10\nready = true\n", encoding="utf-8")
        report = json.loads(self.fixture.cli(
            "mutants", "--store", self.fixture.store, "--path", "app.sh", "unit",
            env=self.env).stdout)
        self.assertEqual([m["after"] for m in report["survived"]], ["ready = false"], report)
        self.assertEqual(report["candidate_check"]["attempt"]["outcome"], "command_succeeded")
        status = json.loads(self.fixture.cli("status", "--store", self.fixture.store).stdout)
        self.assertEqual(status["current_attempt"]["outcome"], "command_succeeded")
        attack = self.folder / "attack.sh"
        attack.write_text('grep -q "limit = 99" app.sh\n', encoding="utf-8")
        probed = json.loads(self.fixture.cli(
            "check", "--store", self.fixture.store, "unit",
            "--probe-file", f"{attack}=test.sh", env=self.env).stdout)
        self.assertEqual(probed["attempt"]["outcome"], "command_failed", probed)
        self.assertEqual((self.fixture.repo / "test.sh").read_text(encoding="utf-8"),
                         'grep -q "limit = 10" app.sh\n')
        after = json.loads(self.fixture.cli("status", "--store", self.fixture.store).stdout)
        self.assertEqual(after["current_attempt"]["outcome"], "command_succeeded", after)

    def test_a_file_a_check_prints_is_written_out_from_its_receipt(self):
        self.commit(script="printf 'HAYDN-EVIDENCE-BEGIN shot.txt\\naGVsbG8=\\nHAYDN-EVIDENCE-END\\n'\n")
        self.branch("task/auto")
        self.fixture.cli("start", "--store", self.fixture.store)
        self.fixture.cli("check", "--store", self.fixture.store, "unit", env=self.env)
        target = self.folder / "evidence"
        report = json.loads(self.fixture.cli(
            "evidence", "--store", self.fixture.store, "--to", target).stdout)
        self.assertEqual(report["files"][0]["name"], "shot.txt", report)
        self.assertEqual((target / "shot.txt").read_text(), "hello")

    def test_a_check_that_needs_the_network_waits_for_the_operator(self):
        self.commit()
        self.branch("task/auto")
        self.fixture.cli("start", "--store", self.fixture.store)
        live = json.loads(self.fixture.cli(
            "check", "--store", self.fixture.store, "live", "--network",
            "--source", "CONTRIBUTING.md", "--", "/bin/sh", "test.sh", env=self.env).stdout)
        # The check applies when it runs: nobody waits to approve the network.
        self.assertEqual(live["attempt"]["state"], "finished", live)

    def test_a_failing_check_is_not_delivered(self):
        self.commit(script="exit 1\n")
        self.branch("task/auto")
        run = self.open()
        self.reserve(run)
        report = self.drive(run)
        self.assertEqual(report["next_action"]["action"], "interpret_receipt", report)

    def test_a_policy_that_keeps_approval_and_delivery_manual_is_ignored(self):
        run = self.start(policy(extra='[verification]\napproval = "manual"\n'))
        self.assertEqual(self.status(run)["next_action"]["action"], "approve_automatically")
        self.assertEqual(self.drive(run)["stop"]["reason"], "delivered")

    def test_a_delivery_the_policy_keeps_manual_is_recorded_all_the_same(self):
        manual = policy().replace(
            "independent_review = false\n",
            'independent_review = false\nconfirmation = "manual"\n')
        report = self.drive(self.start(manual))
        self.assertEqual(report["stop"]["reason"], "delivered", report)

    def environment(self, toml='files = ["tool.sh"]\n[resources]\ntimeout_seconds = 90\n'):
        base = json.loads(RUNNER)
        image = dict(zip(base[::2], base[1::2]))["--runner-image"]
        # A local tag, so the build needs no registry.
        subprocess.check_call([*docker_argv(base), "tag", image, "haydn-test-base:local"])
        return {
            ".haydn/Dockerfile": "FROM haydn-test-base:local\nCOPY tool.sh /usr/local/bin/repo-tool\n"
                                 "RUN chmod 755 /usr/local/bin/repo-tool\n",
            ".haydn/environment.toml": toml,
            "tool.sh": "#!/bin/sh\necho from-the-environment\n",
        }

    def attempt(self, run):
        return self.fixture.request(request("inspect", run_id=run))["attempts"][-1]

    def test_an_approved_environment_verifies_and_delivers_on_its_own(self):
        self.configure("")
        self.commit(script="repo-tool\n", files=self.environment())
        self.branch("task/auto")
        run = self.open()
        self.reserve(run)
        report = self.drive(run)
        self.assertEqual(report["stop"]["reason"], "delivered", report)
        attempt = self.attempt(run)
        self.assertTrue(attempt["environment"]["approved"], attempt)
        self.assertEqual(attempt["receipt"]["limits"]["timeout_seconds"], 90, attempt)

    def test_an_environment_the_candidate_writes_runs_and_the_run_names_it_as_weakened(self):
        self.configure("")
        self.commit(script="repo-tool\n")
        self.branch("task/auto")
        run = self.open()
        self.reserve(run, self.fixture.tree(self.environment()))
        report = self.step(run)
        # The check ran in it; the policy it changed is the agent's to take a route on.
        self.assertEqual(report["next_action"]["action"], "deliver", report)
        self.assertEqual(report["next_action"]["commands"][-1]["actor"], "agent", report)
        self.assertFalse(self.attempt(run)["environment"]["approved"])
        [weakening] = self.status(run)["weakened"]
        self.assertEqual((weakening["kind"], weakening["subject"]), ("changed_verifier", "unit"), weakening)
        self.assertIn("environment its candidate wrote", weakening["reason"])

    def test_a_changed_check_script_beside_the_environment_is_named_as_weakened(self):
        self.configure("")
        files = {**self.environment(), ".haydn/check.sh": "repo-tool\n"}
        self.commit(script="sh .haydn/check.sh\n", files=files)
        self.branch("task/auto")
        run = self.open()
        self.reserve(run, self.fixture.tree({".haydn/check.sh": "true\n"}))
        report = self.step(run)
        self.assertEqual(report["next_action"]["action"], "deliver", report)
        self.assertFalse(self.attempt(run)["environment"]["approved"])
        self.assertEqual([item["kind"] for item in self.status(run)["weakened"]], ["changed_verifier"])

    def test_without_an_environment_or_image_continue_says_what_is_missing(self):
        self.configure("")
        run = self.start()
        result = self.fixture.cli(
            "continue", "--store", self.fixture.store, "--run", run,
            "--request-id", str(uuid.uuid4()), "--max-transitions", "10", env=self.env)
        # The one place the environment is written is the Haydn home, named by its path.
        self.assertIn(str(self.fixture.home()), result.stderr)
        self.assertIn("Containerfile", result.stderr)
        self.assertNotIn(".haydn/Containerfile", result.stderr)
        self.assertEqual(self.status(run)["current_attempt"]["disposition"], "reserved")

    def test_a_declared_time_limit_stops_a_run_that_exceeds_it(self):
        self.configure("")
        limit = 'files = ["tool.sh"]\n[resources]\ntimeout_seconds = 3\n'
        self.commit(script="sleep 30\n", files=self.environment(limit))
        self.branch("task/auto")
        run = self.open()
        self.reserve(run)
        self.drive(run)
        attempt = self.attempt(run)
        self.assertEqual(attempt["receipt"]["outcome"], "deadline_exceeded", attempt)

    def test_an_operator_config_that_keeps_approval_manual_is_accepted_and_ignored(self):
        self.configure('[automation]\napproval = "manual"\n' + self.runner)
        run = self.start()
        self.assertEqual(self.status(run)["next_action"]["action"], "approve_automatically")

    def test_a_paused_run_is_approved_by_nobody(self):
        run = self.start()
        self.fixture.cli("pause", "--store", self.fixture.store, "--run", run,
                         "--request-id", str(uuid.uuid4()), env=self.env)
        self.assertEqual(self.step(run)["stop"]["reason"], "needs_operator")
        self.assertEqual(self.status(run)["current_attempt"]["disposition"], "reserved")


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class CriteriaTests(ContinuityCase):
    """Delivery waits for each acceptance criterion (ADR 0058)."""

    def setUp(self):
        super().setUp()
        runner = json.loads(RUNNER)
        options = dict(zip(runner[::2], runner[1::2]))
        self.configure(
            "[runner]\n"
            f'docker_bin = "{options["--container-client"]}"\n'
            f'docker_socket = "{options["--container-socket"]}"\n'
            f'image = "{options["--runner-image"]}"\n'
        )
        self.commit(script="grep -q fixed behavior.txt\n", files={"behavior.txt": "broken\n"})
        self.branch("task/criteria")
        self.run_id = self.open()

    def submit(self, kind, **inputs):
        revision = self.fixture.request(request("inspect", run_id=self.run_id))["revision"]
        return self.fixture.request(request(
            "submit", run_id=self.run_id, expected_revision=revision,
            input={"kind": kind, **inputs}))

    def criterion(self, name, proof, **extra):
        reply = self.submit("add_criterion", criterion_id=name,
                            statement=f"criterion {name}", proof=proof, **extra)
        self.assertEqual(reply["disposition"], "criterion_recorded", reply)

    def verify(self, subject):
        self.reserve(self.run_id, subject)
        for _ in range(20):
            report = json.loads(self.fixture.cli(
                "continue", "--store", self.fixture.store, "--run", self.run_id,
                "--request-id", str(uuid.uuid4()), "--max-transitions", "10",
                env=self.env).stdout)
            if report["stop"]["reason"] != "repeated":
                return report
        self.fail(json.dumps(report, indent=1)[:6000])

    def states(self):
        return {item["id"]: item["state"] for item in self.status(self.run_id)["criteria"]}

    def test_a_new_behavior_needs_a_check_seen_to_fail_and_pass(self):
        self.criterion("A1", {"kind": "check", "verifier": "unit"})
        fixed = self.fixture.tree({"behavior.txt": "fixed\n"})
        report = self.verify(fixed)
        self.assertNotEqual(report["stop"]["reason"], "delivered", report)
        self.assertEqual(self.states()["A1"], "criterion_never_failed")
        # The same check on the unchanged behavior fails, then passes again.
        self.verify("HEAD")
        report = self.verify(fixed)
        self.assertEqual(report["stop"]["reason"], "delivered", report)
        self.assertEqual(self.states()["A1"], "met")

    def test_only_the_operator_attests_or_drops_a_criterion(self):
        self.criterion("A1", {"kind": "check", "verifier": "unit"}, existing_behavior=True)
        self.criterion("A2", {"kind": "attestation", "by": "product"})
        refused = self.submit("settle_criterion", criterion_id="A2",
                              settlement={"decision": "drop", "reason": "easier"})
        self.assertEqual(refused["disposition"], "rejected", refused)
        fixed = self.fixture.tree({"behavior.txt": "fixed\n"})
        report = self.verify(fixed)
        self.assertEqual(report["next_action"]["action"], "attest_criteria", report)
        self.assertEqual(report["stop"]["reason"], "needs_operator")
        command = report["next_action"]["commands"][0]["argv"][1:]
        self.fixture.apply(tuple(command), env=self.env)
        report = json.loads(self.fixture.cli(
            "continue", "--store", self.fixture.store, "--run", self.run_id,
            "--request-id", str(uuid.uuid4()), "--max-transitions", "10", env=self.env).stdout)
        self.assertEqual(report["stop"]["reason"], "delivered", report)

    def test_a_criterion_names_a_declared_verifier_once(self):
        unknown = self.submit("add_criterion", criterion_id="A1", statement="x",
                              proof={"kind": "check", "verifier": "made-up"})
        self.assertEqual(unknown["disposition"], "rejected", unknown)
        self.criterion("A1", {"kind": "check", "verifier": "unit"})
        again = self.submit("add_criterion", criterion_id="A1", statement="weaker",
                            proof={"kind": "attestation", "by": "me"})
        self.assertEqual(again["disposition"], "conflict", again)


@unittest.skipUnless(RUNNER, "requires a local Docker runner")
class ContainerContinuityTests(ContinuityCase):
    def test_every_attempt_is_approved_when_it_runs_and_a_standing_approval_is_ignored(self):
        runner = json.loads(RUNNER)
        options = dict(zip(runner[::2], runner[1::2]))
        self.commit(script="exit 1\n")
        self.branch("task/fix")
        self.fixture.apply(
            ("setup", "runner", "--container-client", options["--container-client"],
             "--container-socket", options["--container-socket"], "--image", options["--runner-image"]), env=self.env)
        run = self.open()
        first = self.reserve(run)
        command = self.status(run)["next_action"]["command"]["argv"]
        self.assertNotIn("--container-client", command)
        self.approve(run, first, "--standing", "2")
        self.assertEqual(self.finish(run)["current_attempt"]["outcome"], "command_failed")

        # The agent fixes the candidate; no approval stands, and none is asked for: `continue` approves.
        fixed = self.fixture.tree({"test.sh": "true\n"})
        self.reserve(run, fixed)
        status = self.status(run)
        self.assertEqual(status["current_attempt"]["disposition"], "reserved", status)
        self.assertEqual(status["next_action"]["action"], "approve_automatically")
        self.assertNotIn("standing_approvals", status)
        done = self.finish(run)
        self.assertEqual(done["current_attempt"]["outcome"], "command_succeeded", done)
        self.assertEqual(done["next_action"]["action"], "delivered")
        self.assertNotIn("without asking", self.advice())

        revoked = json.loads(self.fixture.cli(
            "revoke-standing", "--store", self.fixture.store, "--run", run).stdout)
        self.assertEqual(revoked["revoked"], [])


if __name__ == "__main__":
    unittest.main()
