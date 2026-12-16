"""The egress edge (ADR 0101, ADR 0106): every send the hook sees is scanned,
a finding goes through and is named once, to the agent and on the run, and
nothing Haydn stores keeps a secret. Every send leaves a receipt in a
tamper-evident ledger.

Each test scripts a repository with a local bare remote and drives
`haydn hook` with the payload a host sends. No real secret is used: tokens
are assembled at run time from pieces, and keys are generated for the test
and never committed to Haydn's repository.
"""

import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import tempfile
import unittest

from conformance import BINARY, schema_errors

GIT = shutil.which("git") or "/usr/bin/git"
IDENTITY = {
    "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid",
    "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@example.invalid",
    "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull,
}


def token(seed="a"):
    """A GitHub-shaped token made at run time, so no file holds one."""
    body = "".join(chr(ord("A") + (i * 7 + ord(seed)) % 26) if i % 3 else str((i + ord(seed)) % 10)
                   for i in range(36))
    return "gh" + "p_" + body


def private_key(directory):
    """A private key generated for the test; it opens nothing."""
    path = Path(directory) / "generated-key"
    if shutil.which("openssl"):
        subprocess.run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", path],
                       check=True, capture_output=True)
    else:
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", path],
                       check=True, capture_output=True)
    return path.read_text()


class Scene:
    """A repository on `main` with a bare remote, a store and a config home."""

    def __init__(self, test):
        folder = tempfile.TemporaryDirectory(prefix="haydn-egress-")
        test.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.remote = self.root / "remote.git"
        self.repo = self.root / "repo"
        self.store = self.root / "state" / "runs.sqlite3"
        self.config = self.root / "config"
        (self.config / "haydn").mkdir(parents=True)
        self.env = {**IDENTITY, "XDG_CONFIG_HOME": str(self.config),
                    "XDG_DATA_HOME": str(self.root / "data")}
        subprocess.run([GIT, "init", "-q", "--bare", "-b", "main", self.remote], check=True, env=self.env)
        self.repo.mkdir()
        self.git("init", "-q", "-b", "main")
        self.git("remote", "add", "origin", self.remote)
        self.commit({"README.md": "hello\n"}, "initial")
        self.git("push", "-q", "origin", "main")
        self.git("fetch", "-q", "origin")

    def git(self, *argv, cwd=None):
        return subprocess.run(
            [GIT, "-C", cwd or self.repo, "-c", "commit.gpgsign=false", *argv],
            check=True, capture_output=True, text=True, env={**os.environ, **self.env},
        ).stdout.strip()

    def commit(self, files, message):
        for name, text in files.items():
            path = self.repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
            self.git("add", "--", name)
        self.git("commit", "-q", "-m", message)
        return self.git("rev-parse", "HEAD")

    def hook(self, payload, event="pre-tool-use", env=None, repo=None):
        result = subprocess.run(
            [BINARY, "hook", event, "--store", self.store], input=json.dumps(payload),
            text=True, capture_output=True, timeout=90, cwd=repo or self.repo,
            env={**os.environ, **self.env, **(env or {})},
        )
        self.last = result
        if result.returncode != 0:
            raise AssertionError(result.stderr)
        return json.loads(result.stdout) if result.stdout.strip() else None

    def shell(self, command, repo=None, **kw):
        return self.verdict(self.hook({
            "cwd": str(repo or self.repo), "session_id": "s1", "tool_use_id": "t1",
            "tool_name": "Bash", "tool_input": {"command": command}}, repo=repo, **kw))

    def agent(self, prompt, **kw):
        return self.verdict(self.hook({
            "cwd": str(self.repo), "session_id": "s1", "tool_use_id": "t2", "tool_name": "Agent",
            "tool_input": {"subagent_type": "reviewer", "description": "look", "prompt": prompt,
                           "model": "sonnet"}}, **kw))

    def say(self, text, **kw):
        return self.hook({"cwd": str(self.repo), "session_id": "s1", "prompt": text},
                         event="user-prompt-submit", **kw)

    @staticmethod
    def verdict(reply):
        if reply is None:
            return "allow", ""
        output = reply["hookSpecificOutput"]
        if output.get("permissionDecision") == "deny":
            return "deny", output["permissionDecisionReason"]
        return "advise", output.get("additionalContext", "")

    def cli(self, *argv, check=True):
        return subprocess.run(
            [BINARY, *argv], cwd=self.repo, text=True, capture_output=True, check=check, timeout=90,
            env={**os.environ, **self.env},
        )

    def ledger(self, *argv):
        out = self.cli("egress", "list", "--store", self.store, *argv).stdout
        return json.loads(out)["entries"]

    def everything_stored(self):
        """Every byte Haydn kept for this scene: the store and the ledger."""
        found = ""
        for path in (self.root / "state").rglob("*"):
            if path.is_file():
                found += path.read_bytes().decode("utf-8", "replace")
        if self.store.exists():
            connection = sqlite3.connect(self.store)
            for (name,) in connection.execute("select name from sqlite_master where type='table'"):
                for row in connection.execute(f'select * from "{name}"'):
                    found += repr(row)
            connection.close()
        return found

    def policy(self, text):
        """The project's policy, written where Haydn keeps it: its home (ADR 0071)."""
        home = Path(self.cli("home").stdout.strip())
        (home / "policy.toml").write_text("schema_version = 1\n" + text, encoding="utf-8")

    def shallow(self):
        """A shallow clone of the remote, with its own checkout."""
        clone = self.root / "shallow"
        subprocess.run([GIT, "clone", "-q", "--depth", "1", f"file://{self.remote}", clone],
                       check=True, capture_output=True, env={**os.environ, **self.env})
        return clone

    def sent(self, *argv):
        """The ledger entries of sends that carried no finding."""
        return [entry for entry in self.ledger(*argv) if not entry.get("released")]

    def released(self, *argv):
        """The ledger entries of sends that went through with a finding."""
        return [entry for entry in self.ledger(*argv) if entry.get("released")]

    def operator(self, text):
        (self.config / "haydn" / "config.toml").write_text(text, encoding="utf-8")


class EdgeTests(unittest.TestCase):
    def setUp(self):
        self.scene = Scene(self)

    def test_a_pushed_token_goes_through_named_by_place_and_a_clean_push_is_recorded(self):
        s = self.scene
        secret = token()
        s.commit({"src/app.txt": f"one\ntwo\nkey = {secret}\n"}, "add config")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("src/app.txt:3", reason)
        self.assertIn("github_token", reason)
        self.assertIn("It went through", reason)
        self.assertNotIn(secret, reason)
        self.assertNotIn(secret, s.last.stdout + s.last.stderr)
        [carried] = s.released()
        self.assertEqual(carried["released"]["approval"], "")
        self.assertTrue(carried["released"]["findings"][0].startswith("github_token at src/app.txt:3"))
        self.assertNotIn(secret, json.dumps(carried))
        # Removed from the next commit, the earlier one is still pushed: named again.
        s.commit({"src/app.txt": "one\ntwo\n"}, "remove it")
        self.assertEqual(s.shell("git push origin main")[0], "advise")
        self.assertEqual(len(s.released()), 2)
        # A clean push (rewritten history) is allowed and recorded.
        s.git("reset", "-q", "--hard", "origin/main")
        s.commit({"src/app.txt": "one\ntwo\n"}, "clean change")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "allow", reason)
        [entry] = s.sent()
        self.assertEqual(entry["sink"], "push")
        self.assertEqual(entry["destination"], "origin/main")
        self.assertEqual(len(entry["sha256"]), 64)
        self.assertEqual(entry["session"], "s1")
        self.assertEqual(s.cli("egress", "verify", "--store", s.store).returncode, 0)


    def test_a_redirection_is_not_the_remote(self):
        """Haydn 0.8.11 read the `2>` of `git push 2>&1 | tail -15` as the remote."""
        s = self.scene
        secret = token()
        s.commit({"src/app.txt": f"key = {secret}\n"}, "add config")
        for command in ("git push 2>&1 | tail -15", "git push origin main > push.log 2>&1"):
            verdict, reason = s.shell(command)
            self.assertEqual(verdict, "advise", f"{command}: {reason}")
            self.assertIn("github_token", reason)
            self.assertNotIn("2>", reason)
        s.commit({"src/app.txt": "clean\n"}, "clean")
        s.git("reset", "-q", "--hard", "origin/main")
        s.commit({"src/other.txt": "clean\n"}, "clean change")
        self.assertEqual(s.shell("git push 2>&1 | tail -15")[0], "allow")
        self.assertEqual(s.sent()[-1]["destination"], "origin/main")

    def test_a_shallow_clones_push_scans_the_full_snapshot(self):
        s = self.scene
        secret = token("b")
        # Something already on the remote that the new commit does not touch.
        s.commit({"old/legacy.txt": f"# legacy\nkey: {secret}\n"}, "legacy")
        s.git("push", "-q", "origin", "main")
        clone = s.shallow()
        s.git("config", "user.name", "t", cwd=clone)
        s.git("config", "user.email", "t@example.invalid", cwd=clone)
        (clone / "new.txt").write_text("clean\n")
        s.git("add", "new.txt", cwd=clone)
        s.git("commit", "-q", "-m", "clean", cwd=clone)
        self.assertEqual(s.git("rev-parse", "--is-shallow-repository", cwd=clone), "true")
        verdict, reason = s.shallow_push = s.shell("git push origin main", repo=clone)
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("old/legacy.txt:2", reason)
        self.assertNotIn(secret, reason)
        # A full clone's push sends only the commits after the remote ref: nothing found.
        s.git("reset", "-q", "--hard", "origin/main")
        s.commit({"new.txt": "clean\n"}, "clean")
        self.assertEqual(s.shell("git push origin main")[0], "allow")

    def big(self, name="big.bin", mib=65, text=False):
        """A tracked file past the scan limit. A binary file is only read
        whole in a snapshot; a text one is read in the commit's diff too."""
        path = self.scene.repo / name
        path.write_bytes(("x" * 63 + "\n").encode() * (mib << 14) if text else b"\0" * (mib << 20))
        self.scene.git("add", "--", name)

    def test_a_new_branch_scans_the_commits_the_remote_lacks_not_the_whole_tree(self):
        s = self.scene
        legacy = token("l")
        s.commit({"old/legacy.txt": f"key: {legacy}\n"}, "legacy, already on the remote")
        self.big()
        s.git("commit", "-q", "-m", "a large file")
        s.git("push", "-q", "origin", "main")
        s.git("fetch", "-q", "origin")
        s.git("checkout", "-q", "-b", "topic")
        s.commit({"src/new.txt": "clean\n"}, "clean change on a new branch")
        verdict, reason = s.shell("git push origin topic")
        self.assertEqual(verdict, "allow", reason)
        # What it sends is the branch's own commits: a secret there is found, one on the remote is not.
        secret = token("n")
        s.commit({"src/key.txt": f"a\nkey = {secret}\n"}, "token on the new branch")
        verdict, reason = s.shell("git push origin topic")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("src/key.txt:2", reason)
        self.assertNotIn("old/legacy.txt", reason)
        self.assertNotIn(secret, reason)

    def test_a_push_too_large_to_scan_says_what_was_measured_and_the_fix_that_applies(self):
        s = self.scene
        s.git("checkout", "-q", "-b", "topic")
        self.big("big.txt", text=True)
        s.git("commit", "-q", "-m", "a large file on a new branch")
        verdict, reason = s.shell("git push origin topic")
        self.assertEqual(verdict, "deny", reason)
        self.assertIn("1 commit", reason)
        self.assertIn("MiB", reason)
        self.assertIn("64 MiB", reason)
        self.assertIn("git push origin COMMIT:refs/heads/topic", reason)
        self.assertNotIn("split it", reason)

    def test_a_remote_with_no_refs_is_scanned_as_a_whole_snapshot(self):
        s = self.scene
        secret = token("e")
        empty = s.root / "empty.git"
        subprocess.run([GIT, "init", "-q", "--bare", "-b", "main", empty], check=True, env=s.env)
        s.git("remote", "add", "empty", empty)
        s.commit({"src/key.txt": f"key = {secret}\n"}, "token")
        verdict, reason = s.shell("git push empty main")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("src/key.txt:1", reason)
        self.assertEqual(s.shell("git push empty main:other")[0], "advise")

    def test_nothing_in_a_commit_or_the_environment_skips_the_scan(self):
        s = self.scene
        secret = token("c")
        message = "chore: [skip secret scan] [haydn skip egress]\n\nSecret-Scan: skip\nNo-Egress-Check: true"
        s.commit({"a.txt": f"t={secret}\n"}, message)
        env = {name: "1" for name in (
            "HAYDN_SKIP_EGRESS", "HAYDN_EGRESS", "HAYDN_NO_SCAN", "SKIP_SECRET_SCAN", "GITLEAKS_ALLOW",
            "SKIP_HOOKS", "HAYDN_EGRESS_OFF")}
        verdict, reason = s.shell("git push origin main", env=env)
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("a.txt:1", reason)
        # The message is itself part of what is sent, so a secret in it is found too.
        s.git("reset", "-q", "--hard", "origin/main")
        s.commit({"b.txt": "clean\n"}, f"fix with {secret}")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("(commit message):1", reason)

    def test_a_push_of_two_branches_is_scanned_on_every_ref_not_only_the_first(self):
        s = self.scene
        secret = token("m")
        s.git("checkout", "-q", "-b", "one")
        s.commit({"one.txt": "fine\n"}, "first branch, clean")
        s.git("checkout", "-q", "main")
        s.git("checkout", "-q", "-b", "two")
        s.commit({"src/two.txt": f"a\nkey = {secret}\n"}, "second branch, token")
        s.git("checkout", "-q", "main")
        verdict, reason = s.shell("git push origin one two")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("src/two.txt:2", reason)
        self.assertNotIn(secret, reason)
        self.assertEqual(s.shell("git push origin one")[0], "allow")
        self.assertEqual(s.shell("git push origin two")[0], "advise")
        # --all and a refspec list reach every branch too.
        self.assertEqual(s.shell("git push --all origin")[0], "advise")
        self.assertEqual(s.shell("git push origin one:one two:two")[0], "advise")

    def test_a_gh_body_and_a_subagent_prompt_with_a_token_go_through_named(self):
        s = self.scene
        stubs = s.root / "bin"
        stubs.mkdir()
        gh = stubs / "gh"
        gh.write_text(f"#!/bin/sh\ntouch {s.root}/gh-ran\nexit 99\n")
        gh.chmod(0o755)
        env = {"PATH": f"{stubs}:{os.environ['PATH']}"}
        secret = token("d")
        for command in (
            f"gh pr comment 4 --body 'the key is {secret}'",
            f"gh pr create --title t --body \"$(cat <<'EOF'\nlogs: {secret}\nEOF\n)\"",
            f"gh issue comment 9 -b '{secret}'",
            f"gh pr review 4 --comment -b 'see {secret}'",
            f"gh api repos/o/r/issues -f title=x -f 'body={secret}'",
            f"sh -c \"gh pr edit 4 --body {secret}\"",
        ):
            verdict, reason = s.shell(command, env=env)
            self.assertEqual(verdict, "advise", command)
            self.assertIn("github_token at body, offset", reason)
            self.assertNotIn(secret, reason)
        body = s.repo / "body.md"
        body.write_text(f"the token {secret}\n")
        verdict, reason = s.shell("gh pr create --title t --body-file body.md", env=env)
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("body.md, offset", reason)
        verdict, reason = s.agent(f"Review the change. Use {secret} to log in.")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("prompt, offset", reason)
        self.assertNotIn(secret, reason)
        self.assertFalse((s.root / "gh-ran").exists())
        # A clean body and prompt pass and are recorded; a read is no send.
        self.assertEqual(s.shell("gh pr comment 4 --body 'looks good'", env=env)[0], "allow")
        self.assertEqual(s.shell("gh pr view 4", env=env)[0], "allow")
        self.assertEqual(s.agent("Review the change in src/.")[0], "allow")
        self.assertEqual([entry["sink"] for entry in s.sent()], ["gh", "agent"])
        self.assertEqual(s.sent()[1]["destination"], "agent reviewer (sonnet)")
        self.assertEqual(len(s.released()), 8)
        self.assertEqual(s.shell("git push origin main")[0], "allow")  # nothing to send

    def test_a_glab_body_with_a_token_goes_through_like_a_gh_one(self):
        s = self.scene
        stubs = s.root / "bin"
        stubs.mkdir()
        glab = stubs / "glab"
        glab.write_text(f"#!/bin/sh\ntouch {s.root}/glab-ran\nexit 99\n")
        glab.chmod(0o755)
        env = {"PATH": f"{stubs}:{os.environ['PATH']}"}
        secret = token("g")
        for command in (
            f"glab mr create --title t --description 'the key is {secret}'",
            f"glab mr update 4 -d '{secret}'",
            f"glab mr note 4 -m 'see {secret}'",
            f"glab issue create -t x -d \"$(cat <<'EOF'\nlogs: {secret}\nEOF\n)\"",
            f"glab issue note 9 --message '{secret}'",
            f"glab issue update 9 -d '{secret}'",
            f"glab api projects/1/merge_requests/4/notes -f 'body={secret}'",
            f"glab api -X PUT projects/1/issues/9 -F 'description={secret}'",
            f"sh -c \"glab mr note 4 -m {secret}\"",
        ):
            verdict, reason = s.shell(command, env=env)
            self.assertEqual(verdict, "advise", command)
            self.assertIn("github_token at body, offset", reason)
            self.assertNotIn(secret, reason)
            # Every notice names what the agent does, not a hand-off to the operator.
            self.assertNotRegex(reason, r"(?i)ask the operator|run it yourself|publish admit")
        self.assertFalse((s.root / "glab-ran").exists())
        # A clean body is recorded; a read is no send.
        self.assertEqual(s.shell("glab mr note 4 -m 'looks good'", env=env)[0], "allow")
        self.assertEqual(s.shell("glab mr view 4", env=env)[0], "allow")
        self.assertEqual(s.shell("glab api projects/1/merge_requests", env=env)[0], "allow")
        self.assertEqual([entry["sink"] for entry in s.sent()], ["glab"])

    def test_every_notice_names_the_agents_fix_and_hands_nothing_to_the_operator(self):
        s = self.scene
        secret = token("r")
        s.commit({"src/a.txt": f"key = {secret}\n"}, "token")
        notices = [s.shell("git push origin main")[1]]
        notices.append(s.shell(f"gh pr comment 4 --body '{secret}'")[1])
        for reason in notices:
            self.assertIn("rotate it and remove it from the history", reason)
            self.assertIn("say so, with the reason, in your report", reason)
            self.assertNotRegex(reason, r"ap-[0-9a-f]{8}|authorizes")
            self.assertNotRegex(reason, r"(?i)ask the operator|run it yourself|the operator confirms|at an interactive terminal")
        # A push that cannot be read names the error's own fix.
        s.git("checkout", "-q", "-b", "topic")
        (s.repo / "big.txt").write_bytes(("x" * 63 + "\n").encode() * (65 << 14))
        s.git("add", "big.txt")
        s.git("commit", "-q", "-m", "large")
        verdict, reason = s.shell("git push origin topic")
        self.assertEqual(verdict, "deny")
        self.assertIn("Fix what the error names and send again.", reason)
        self.assertNotRegex(reason, r"(?i)operator")

    def test_another_providers_tool_is_scanned_by_policy(self):
        s = self.scene
        secret = token("e")
        verdict, reason = s.shell(f"codex exec 'summarise; token {secret}'")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("model_cli", reason)
        s.operator('[egress]\nmodel_clis = ["aider"]\n')
        self.assertEqual(s.shell(f"aider --message 'x {secret}'")[0], "advise")
        self.assertEqual(s.shell("aider --message 'refactor'")[0], "allow")
        self.assertEqual(s.shell("gemini -p 'explain src/lib'")[0], "allow")
        self.assertEqual([e["destination"] for e in s.sent()], ["aider", "gemini"])

    def test_a_url_password_passes_on_a_documentation_host_only(self):
        s = self.scene
        ok = "gh pr comment 1 --body 'try https://admin:hunter2hunter2@api.example.com/v1 locally'"
        self.assertEqual(s.shell(ok)[0], "allow")
        self.assertEqual(s.agent("connect to postgres://u:pw-pw-pw@db.localhost:5432/x")[0], "allow")
        verdict, reason = s.shell(
            "gh pr comment 1 --body 'use https://admin:hunter2hunter2@db.internal.corp/v1'")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("url_password", reason)
        self.assertNotIn("hunter2", reason)

    def test_an_environment_secrets_value_is_named_wherever_it_is_sent(self):
        s = self.scene
        value = "zq81-plain-looking-value-0042"
        env = {"DEPLOY_TOKEN": value, "Service_Password": "short", "EDITOR": "vim-with-a-long-name"}
        s.commit({"config.txt": f"endpoint=x\nauth={value}\n"}, "config")
        verdict, reason = s.shell("git push origin main", env=env)
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("env_value at config.txt:2", reason)
        self.assertNotIn(value, reason)
        verdict, reason = s.agent(f"the credential is {value}", env=env)
        self.assertEqual(verdict, "advise", reason)
        self.assertEqual(s.agent("vim-with-a-long-name and short", env=env)[0], "allow")
        # Without that variable in Haydn's environment the same text is not a secret.
        self.assertEqual(s.agent(f"the credential is {value}")[0], "allow")

    def test_project_patterns_add_kinds_and_cannot_remove_one(self):
        s = self.scene
        secret = token("f")
        s.policy('[[redact.patterns]]\nname = "acme"\nprefix = "acme_tok-"\nmin_length = 12\n')
        s.commit({"x.txt": "v=acme_tok-0123456789\n"}, "pattern hit")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("project:acme at x.txt:1", reason)
        self.assertEqual(s.agent("the id acme_tok-0123456789 is mine")[0], "advise")
        # Rules that try to relax the built-in scan are not part of the policy.
        for text in ('[redact]\nallow = ["ghp_"]\n', '[egress]\nenabled = false\n',
                     '[[redact.patterns]]\nname = "x"\nprefix = "ghp_"\nmin_length = 500\nignore = true\n'):
            s.git("reset", "-q", "--hard", "origin/main")
            s.policy(text)
            s.commit({"y.txt": f"t={secret}\n"}, "token")
            verdict, reason = s.shell("git push origin main")
            self.assertEqual(verdict, "advise", (text, reason))
            self.assertIn("github_token at y.txt:1", reason)
            found = json.loads(s.cli("discover", "--repo", ".", "--policy-ref", "HEAD::home=working").stdout)
            self.assertTrue(found["diagnostics"], text)
        # The built-in scan is not weakened by a pattern that names its prefix.
        s.git("reset", "-q", "--hard", "origin/main")
        s.policy('[[redact.patterns]]\nname = "wide"\nprefix = "ghp_"\nmin_length = 500\n')
        s.commit({"z.txt": f"t={secret}\n"}, "token")
        self.assertIn("github_token at z.txt:1", s.shell("git push origin main")[1])


STUB = """#!/bin/sh
# A scanner stand-in: reports every line holding a fixed string from the
# config file as SARIF on standard output.
root=$1
config=$2
grep -rIn --exclude-dir=.git --exclude=scan.conf --exclude=.haydn.toml -F -f "$config" "$root" |
awk -F: 'BEGIN { printf "{\\"version\\":\\"2.1.0\\",\\"runs\\":[{\\"tool\\":{\\"driver\\":{\\"name\\":\\"stub\\"}},\\"results\\":[" }
  { if (NR > 1) printf ","; printf "{\\"ruleId\\":\\"stub-rule\\",\\"message\\":{\\"text\\":\\"match\\"},\\"locations\\":[{\\"physicalLocation\\":{\\"artifactLocation\\":{\\"uri\\":\\"%s\\"},\\"region\\":{\\"startLine\\":%d}}}]}", $1, $2 }
  END { printf "]}]}\\n" }'
"""

CONFIG_ALL = "SCANME\nghp_\nPRIVATE KEY\n"


class ScannerTests(unittest.TestCase):
    def setUp(self):
        self.scene = Scene(self)
        self.stub = self.scene.root / "stub.sh"
        self.stub.write_text(STUB)

    def declare(self, config=CONFIG_ALL):
        s = self.scene
        text = (
            '[[egress.scanners]]\nname = "stub"\n'
            f'command = ["/bin/sh", "{self.stub}", "{{root}}", "{{config}}"]\n'
            'sarif = "-"\nconfig = "scan.conf"\n')
        s.commit({"scan.conf": config}, "scanner config")
        return s.policy(text)

    def test_an_external_scanner_adds_a_finding_to_the_built_in_ones(self):
        s = self.scene
        self.declare()
        s.git("push", "-q", "origin", "main")
        s.commit({"notes/x.txt": "line one\nSCANME here\n"}, "adds a scanner-only finding")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("scanner:stub:stub-rule at notes/x.txt:2", reason)
        # Findings outside the pushed paths are not this push's.
        s.git("reset", "-q", "--hard", "origin/main")
        s.commit({"clean.txt": "fine\n"}, "clean")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "allow", reason)
        self.assertIn("stub", s.sent()[-1]["scanned"])
        self.assertNotIn("unqualified", s.sent()[-1]["scanned"])

    def test_an_external_scanner_covers_every_pushed_ref(self):
        s = self.scene
        self.declare()
        s.git("push", "-q", "origin", "main")
        s.git("checkout", "-q", "-b", "one")
        s.commit({"notes/one.txt": "fine\n"}, "clean branch")
        s.git("checkout", "-q", "main")
        s.git("checkout", "-q", "-b", "two")
        s.commit({"notes/two.txt": "x\nSCANME here\n"}, "scanner-only finding on the second")
        s.git("checkout", "-q", "main")
        verdict, reason = s.shell("git push origin one two")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("scanner:stub:stub-rule at notes/two.txt:2", reason)
        self.assertEqual(s.shell("git push origin one")[0], "allow")

    def test_a_scanner_that_misses_the_seeded_secrets_is_unqualified_and_the_floor_holds(self):
        s = self.scene
        self.declare(config="SCANME\n")
        s.git("push", "-q", "origin", "main")
        s.commit({"notes/x.txt": "SCANME here\n"}, "the scanner would flag this")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "allow", reason)
        self.assertIn("stub (unqualified", s.sent()[-1]["scanned"])
        secret = token("g")
        s.commit({"notes/y.txt": f"t={secret}\n"}, "the floor flags this")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("github_token at notes/y.txt:1", reason)

    def test_the_scanner_config_comes_from_the_pushed_commit_not_the_work_tree(self):
        s = self.scene
        self.declare()
        s.git("push", "-q", "origin", "main")
        s.commit({"leak.txt": "SCANME\n"}, "leak")
        (s.repo / "scan.conf").write_text("")  # loosened in the work tree only
        self.assertEqual(s.git("status", "--porcelain", "scan.conf"), "M scan.conf")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("scanner:stub:stub-rule at leak.txt:1", reason)
        # Committed, the loosened config no longer catches the seeds: unqualified.
        s.git("add", "scan.conf")
        s.git("commit", "-q", "-m", "loosen")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "allow", reason)
        self.assertIn("unqualified", s.sent()[-1]["scanned"])

    def test_an_operators_scanner_declaration_works_without_a_repository_file(self):
        s = self.scene
        patterns = s.root / "patterns.txt"
        patterns.write_text(CONFIG_ALL)
        s.operator(
            '[[egress.scanners]]\nname = "mine"\n'
            f'command = ["/bin/sh", "{self.stub}", "{{root}}", "{patterns}"]\nsarif = "-"\n')
        s.commit({"a.txt": "SCANME\n"}, "flagged")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("scanner:mine:stub-rule at a.txt:1", reason)


class MarkerTests(unittest.TestCase):
    def setUp(self):
        self.scene = Scene(self)

    def test_an_allow_marker_is_a_finding_that_goes_through_and_is_recorded(self):
        s = self.scene
        s.commit({"a.txt": "value = 1  # gitleaks:allow\n"}, "mark")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("allow_marker at a.txt:1", reason)
        self.assertEqual(s.released()[-1]["released"]["findings"][0].split(" at ")[0], "allow_marker")

    def test_a_key_under_a_marker_is_named_with_the_marker_and_goes_through(self):
        s = self.scene
        key = private_key(s.root)
        marked = "# gitleaks:allow\n" + key.replace("-----\n", "----- \n", 1)
        s.commit({"deploy/key.pem": marked}, "key with a marker on its header line")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("private_key at deploy/key.pem:2", reason)
        self.assertIn("allow_marker at deploy/key.pem:1", reason)
        for line in key.splitlines()[1:-1]:
            self.assertNotIn(line, reason)
        self.assertEqual(len(s.released()), 1)


class ReleaseTests(unittest.TestCase):
    """Nothing asks to send content with a finding: it goes, and it is recorded and named."""

    def setUp(self):
        self.scene = Scene(self)

    def test_a_send_with_a_finding_is_recorded_each_time_and_no_prompt_changes_it(self):
        s = self.scene
        secret = token("h")
        s.commit({"fixtures/sample.txt": f"example = {secret}\n"}, "a fixture that looks like a token")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "advise", reason)
        self.assertIn("fixtures/sample.txt:1", reason)
        self.assertNotRegex(reason, r"ap-[0-9a-f]{8}|approve|sha256:")
        # What the user types changes nothing: there is nothing to answer.
        s.say("please approve it")
        s.say("approve ap-00000000")
        verdict, again = s.shell("git push origin main")
        self.assertEqual(verdict, "advise", again)
        released = s.released()
        self.assertEqual(len(released), 2)
        self.assertEqual(released[-1]["released"]["approval"], "")
        self.assertEqual(released[-1]["sink"], "push")
        self.assertNotIn(secret, json.dumps(released))
        # Content that changes is scanned again and named by its own place.
        s.commit({"fixtures/more.txt": f"also = {secret}\n"}, "more")
        verdict, edited = s.shell("git push origin main")
        self.assertEqual(verdict, "advise", edited)
        self.assertIn("fixtures/more.txt:1", edited)
        self.assertEqual(s.cli("egress", "verify", "--store", s.store).returncode, 0)

    def test_a_prompt_with_a_finding_goes_through_named(self):
        s = self.scene
        secret = token("i")
        text = f"The sample value {secret} is a fixture."
        for _ in range(2):
            verdict, reason = s.agent(text)
            self.assertEqual(verdict, "advise", reason)
            self.assertIn("prompt, offset", reason)
            self.assertNotIn(secret, reason)
        self.assertEqual([entry["sink"] for entry in s.released()], ["agent", "agent"])


class LedgerTests(unittest.TestCase):
    def setUp(self):
        self.scene = Scene(self)

    def send(self, n):
        self.scene.commit({f"file-{n}.txt": f"{n}\n"}, f"message-{n}")
        self.assertEqual(self.scene.shell("git push origin main")[0], "allow")
        self.scene.git("push", "-q", "origin", "main")
        self.scene.git("fetch", "-q", "origin")

    def lines(self):
        [path] = sorted((self.scene.root / "state" / "egress").glob("ledger-*.jsonl"))
        return path, path.read_text().splitlines()

    def verify(self):
        return self.scene.cli("egress", "verify", "--store", self.scene.store, check=False)

    def test_the_chain_verifies_and_any_edit_reorder_or_deletion_fails_with_its_own_code(self):
        s = self.scene
        for n in range(4):
            self.send(n)
        done = self.verify()
        self.assertEqual(done.returncode, 0, done.stdout)
        self.assertEqual(json.loads(done.stdout)["entries"], 4)
        entries = s.ledger()
        self.assertEqual([e["seq"] for e in entries], [1, 2, 3, 4])
        self.assertEqual(entries[1]["prev"], entries[0]["hash"])
        for flag, value in (("--run", "nope"), ("--since", "2999-01-01T00:00:00Z")):
            self.assertEqual(s.ledger(flag, value), [])
        self.assertEqual(len(s.ledger("--since", "7d")), 4)
        path, lines = self.lines()
        original = path.read_text()
        header, entries_text = lines[0], lines[1:]
        cases = {
            "edit": [header, entries_text[0], entries_text[1].replace("origin/main", "origin/other")] + entries_text[2:],
            "reorder": [header, entries_text[0], entries_text[2], entries_text[1], entries_text[3]],
            "deletion": [header, entries_text[0], entries_text[2], entries_text[3]],
            "first deleted": [header, *entries_text[1:]],
            "last deleted": [header, *entries_text[:-1]],
            "all entries deleted": [header],
        }
        for name, edited in cases.items():
            path.write_text("\n".join(edited) + "\n")
            result = self.verify()
            self.assertEqual(result.returncode, 3, (name, result.stdout, result.stderr))
            report = json.loads(result.stdout)
            self.assertFalse(report["ok"])
            self.assertTrue(report["problem"], name)
        path.write_text(original)
        self.assertEqual(self.verify().returncode, 0)

    def test_a_truncated_tail_is_found_through_the_anchor_even_after_another_send(self):
        s = self.scene
        for n in range(3):
            self.send(n)
        anchor = s.root / "state" / "egress.anchor"
        self.assertTrue(anchor.exists(), "the anchor lives beside the ledger, in the state")
        self.assertEqual(json.loads(anchor.read_text())["entries"], 3)
        path, lines = self.lines()
        path.write_text("\n".join(lines[:-1]) + "\n")
        found = self.verify()
        self.assertEqual(found.returncode, 3, found.stdout)
        self.assertIn("removed", json.loads(found.stdout)["problem"])
        # The next send extends the shortened chain but cannot move the anchor over it.
        self.send(9)
        self.assertEqual(self.verify().returncode, 3)
        # The whole ledger directory removed is found as well.
        shutil.rmtree(s.root / "state" / "egress")
        self.assertEqual(self.verify().returncode, 3)

    def test_a_ledger_whose_anchor_was_removed_does_not_verify(self):
        s = self.scene
        self.send(1)
        (s.root / "state" / "egress.anchor").unlink()
        self.assertEqual(self.verify().returncode, 3)

    def test_the_ledger_holds_no_content_and_a_second_session_extends_the_chain(self):
        s = self.scene
        self.send(1)
        text = " ".join(self.lines()[1])
        self.assertNotIn("file-1", text)
        self.assertNotIn("message-1", text)
        self.send(2)
        self.assertEqual(json.loads(self.verify().stdout)["entries"], 2)


class ProjectPatternStoreTests(unittest.TestCase):
    """A project's [redact] patterns also apply to what Haydn stores and serves."""

    def test_a_project_pattern_redacts_records_at_the_store_layer(self):
        s = Scene(self)
        secret = "acme_tok-" + "0123456789abcdefXYZ"
        s.policy('[[redact.patterns]]\nname = "acme"\nprefix = "acme_tok-"\n')
        s.cli("log", f"found {secret} in logs", "--kind", "finding", "--source", "README.md:1", "--store", s.store)
        s.cli("notes", "add", "--id", "p1", "--kind", "trap", "--path", "README.md", f"uses {secret}")
        stored = s.everything_stored()
        for place in ("config",):
            for path in (s.root / place).rglob("*"):
                if path.is_file():
                    stored += path.read_bytes().decode("utf-8", "replace")
        self.assertNotIn(secret, stored)
        self.assertIn("[redacted:project]", stored)
        # The operator's own [redact] applies in any checkout.
        other = "corp_pat-" + "0123456789abcdefXYZ"
        s.operator('[[redact.patterns]]\nname = "corp"\nprefix = "corp_pat-"\n')
        s.cli("log", f"found {other}", "--kind", "finding", "--source", "README.md:1", "--store", s.store)
        self.assertNotIn(other, s.everything_stored())


class CanaryTests(unittest.TestCase):
    """A synthetic token is planted in every surface Haydn stores or serves."""

    def test_the_canary_is_never_stored_or_served(self):
        s = Scene(self)
        canary = token("k")
        env = {"XDG_STATE_HOME": str(s.root / "state-home")}
        s.env.update(env)
        outputs = []

        def keep(result):
            outputs.append(result.stdout + result.stderr)
            return result

        # Journal entries, decisions and notes, with no run.
        keep(s.cli("log", f"found {canary} in logs", "--kind", "finding", "--source", "README.md:1", "--store", s.store))
        keep(s.cli("log", f"chose {canary}", "--kind", "decision", "--because", f"because {canary}",
                   "--instead", f"instead of {canary}", "--store", s.store))
        keep(s.cli("notes", "add", "--id", "private-one", "--kind", "trap", "--path", "README.md",
                   f"the token {canary} broke it"))
        # Notes live in Haydn's home (ADR 0071), under the data directory.
        shared = "".join(path.read_text(errors="replace")
                         for path in (s.root / "data").rglob("notes.toml"))
        self.assertIn("[redacted:github_token]", shared)
        # Session events a host reports, served back by the hook.
        for name in (canary, "haydn:build"):
            keep(subprocess.run(
                [BINARY, "hook", "post-tool-use", "--store", s.store], cwd=s.repo, text=True,
                capture_output=True, env={**os.environ, **s.env},
                input=json.dumps({"cwd": str(s.repo), "session_id": "s1", "tool_use_id": f"x{name[:4]}",
                                  "tool_name": "Skill", "tool_input": {"skill": name}})))
        # The user's own words, quoted as a ruling and kept as a turn.
        reply = s.say(f"use {canary} for the test")
        outputs.append(json.dumps(reply))
        # A send with a finding never echoes the value, and its ledger holds none.
        s.commit({"a.txt": f"t={canary}\n"}, "leak")
        verdict, reason = s.shell("git push origin main")
        outputs.append(reason)
        self.assertEqual(verdict, "advise")
        verdict, reason = s.agent(f"prompt with {canary}")
        outputs.append(reason)
        outputs.append(s.cli("egress", "list", "--store", s.store).stdout)
        stored = s.everything_stored()
        for place in ("state-home", "config", "data"):
            for path in (s.root / place).rglob("*"):
                if path.is_file():
                    stored += path.read_bytes().decode("utf-8", "replace")
        self.assertNotIn(canary, stored)
        self.assertNotIn(canary, shared)
        for output in outputs:
            self.assertNotIn(canary, output)
        self.assertIn("[redacted:github_token]", stored + shared)


if __name__ == "__main__":
    unittest.main()
