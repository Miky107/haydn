"""The egress edge (ADR 0101): no secret leaves through a path the hook sees,
nothing Haydn stores keeps one, and every send leaves a receipt in a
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
        self.env = {**IDENTITY, "XDG_CONFIG_HOME": str(self.config)}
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

    def hook(self, payload, event="pre-tool-use", env=None, cwd=None):
        result = subprocess.run(
            [BINARY, "hook", event, "--store", self.store], input=json.dumps(payload),
            text=True, capture_output=True, timeout=90, cwd=self.repo,
            env={**os.environ, **self.env, **(env or {})},
        )
        self.last = result
        if result.returncode != 0:
            raise AssertionError(result.stderr)
        return json.loads(result.stdout) if result.stdout.strip() else None

    def shell(self, command, **kw):
        return self.verdict(self.hook({
            "cwd": str(self.repo), "session_id": "s1", "tool_use_id": "t1",
            "tool_name": "Bash", "tool_input": {"command": command}}, **kw))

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
        self.commit({".haydn.toml": "schema_version = 1\n" + text}, "policy")

    def operator(self, text):
        (self.config / "haydn" / "config.toml").write_text(text, encoding="utf-8")


class EdgeTests(unittest.TestCase):
    def setUp(self):
        self.scene = Scene(self)

    def test_a_pushed_token_is_denied_by_place_and_a_clean_push_is_recorded(self):
        s = self.scene
        secret = token()
        s.commit({"src/app.txt": f"one\ntwo\nkey = {secret}\n"}, "add config")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "deny", reason)
        self.assertIn("src/app.txt:3", reason)
        self.assertIn("github_token", reason)
        self.assertNotIn(secret, reason)
        self.assertNotIn(secret, s.last.stdout + s.last.stderr)
        self.assertEqual(s.ledger(), [])
        # Removed from the next commit, the earlier one is still pushed: still denied.
        s.commit({"src/app.txt": "one\ntwo\n"}, "remove it")
        self.assertEqual(s.shell("git push origin main")[0], "deny")
        # A clean push (rewritten history) is allowed and recorded.
        s.git("reset", "-q", "--hard", "origin/main")
        s.commit({"src/app.txt": "one\ntwo\n"}, "clean change")
        verdict, reason = s.shell("git push origin main")
        self.assertEqual(verdict, "allow", reason)
        entries = s.ledger()
        self.assertEqual(len(entries), 1)
        self.assertEqual(entries[0]["sink"], "push")
        self.assertEqual(entries[0]["destination"], "origin/main")
        self.assertEqual(len(entries[0]["sha256"]), 64)
        self.assertEqual(entries[0]["session"], "s1")
        self.assertEqual(s.cli("egress", "verify", "--store", s.store).returncode, 0)


if __name__ == "__main__":
    unittest.main()
