"""Codex runs a plugin's hooks only once they are trusted (ADR 0105).

The package wrapper records that trust the first time an agent runs it under
Codex, the way Codex's own interface records it, so no one approves the hooks.
A fake app server shows the protocol on every machine; the real Codex binary,
in a temporary CODEX_HOME, shows that it is the trust Codex honors.
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from conformance import BINARY

ROOT = Path(__file__).resolve().parent.parent
REAL = Path(os.environ.get(
    "HAYDN_TEST_CODEX",
    "/Users/mcs/Library/Application Support/orca/agent-runtimes/codex/0.174.0/bin/codex"))

FAKE = r'''#!/usr/bin/env python3
import json, os, sys
state = os.path.join(os.environ["CODEX_HOME"], "fake-state.json")
def load():
    return json.load(open(state)) if os.path.exists(state) else {}
if sys.argv[1:] != ["app-server"]:
    sys.exit(2)
for line in sys.stdin:
    message = json.loads(line)
    method, id = message.get("method"), message.get("id")
    if id is None:
        continue
    if method == "initialize":
        result = {}
    elif method == "hooks/list":
        trusted = load()
        keys = ["haydn@haydn:hooks/hooks.json:stop:0:0", "haydn@haydn:hooks/hooks.json:session_start:0:0"]
        hooks = [{"key": k, "pluginId": "haydn@haydn", "currentHash": "sha256:" + k,
                  "trustStatus": "trusted" if trusted.get(k, {}).get("trusted_hash") == "sha256:" + k else "untrusted"}
                 for k in keys]
        hooks.append({"key": "other@x:hooks.json:stop:0:0", "pluginId": "other@x", "currentHash": "sha256:o",
                      "trustStatus": "untrusted"})
        result = {"data": [{"cwd": "/", "hooks": hooks}]}
    elif method == "config/batchWrite":
        edit = message["params"]["edits"][0]
        assert edit["keyPath"] == "hooks.state" and edit["mergeStrategy"] == "upsert"
        current = load(); current.update(edit["value"]); json.dump(current, open(state, "w"))
        result = {}
    else:
        print(json.dumps({"id": id, "error": {"message": "unknown " + method}}), flush=True)
        continue
    print(json.dumps({"id": id, "result": result}), flush=True)
'''


class Home(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name).resolve()
        self.home = self.folder / "codex-home"
        self.home.mkdir()
        self.env = {**os.environ, "CODEX_HOME": str(self.home), "HOME": str(self.folder),
                    "HAYDN_BIN": str(BINARY), "HAYDN_NO_LINK": "1", "HAYDN_HOME": str(self.folder / "haydn-home")}

    def fake(self):
        path = self.folder / "bin" / "codex"
        path.parent.mkdir(exist_ok=True)
        path.write_text(FAKE)
        path.chmod(0o755)
        return path

    def trust(self, codex):
        return subprocess.run([BINARY, "trust-hooks", "--server", str(codex), "--server-arg", "app-server", "--directory", str(self.folder)],
                              capture_output=True, text=True, env=self.env)


class FakeAppServerTests(Home):
    def test_it_trusts_the_haydn_hooks_the_app_server_lists_and_no_others(self):
        done = self.trust(self.fake())
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(json.loads(done.stdout), {"hooks": 2, "trusted": 2})
        written = json.loads((self.home / "fake-state.json").read_text())
        self.assertEqual(sorted(written), ["haydn@haydn:hooks/hooks.json:session_start:0:0",
                                           "haydn@haydn:hooks/hooks.json:stop:0:0"])

    def test_a_second_call_writes_nothing(self):
        codex = self.fake()
        self.trust(codex)
        state = (self.home / "fake-state.json").stat().st_mtime_ns
        done = self.trust(codex)
        self.assertEqual(json.loads(done.stdout), {"hooks": 2, "trusted": 0})
        self.assertEqual((self.home / "fake-state.json").stat().st_mtime_ns, state)

    def test_a_codex_that_cannot_run_says_what_the_agent_does_next(self):
        done = self.trust(self.folder / "missing")
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("Ask the user in chat", done.stderr)
        self.assertIn("the commands still hold every rule", done.stderr)


class WrapperTests(Home):
    def installed_wrapper(self):
        skill = self.home / "plugins/cache/haydn/haydn/0.7.0/skills/haydn/scripts"
        skill.mkdir(parents=True)
        shutil.copy(ROOT / "plugin/scripts/haydn", skill / "haydn")
        return skill / "haydn"

    def marks(self):
        return list((self.folder / "haydn-home").glob("codex-trusted-*"))

    def run_wrapper(self, wrapper, *argv):
        env = {**self.env, "PATH": f"{self.folder / 'bin'}:{self.env['PATH']}"}
        return subprocess.run(["/bin/sh", wrapper, *argv], capture_output=True, text=True, env=env, cwd=self.folder)

    def test_the_first_call_under_codex_trusts_the_hooks_and_marks_the_install(self):
        self.fake()
        wrapper = self.installed_wrapper()
        done = self.run_wrapper(wrapper, "version")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertTrue((self.home / "fake-state.json").exists())
        self.assertTrue(self.marks())
        self.assertEqual(sorted(path.name for path in wrapper.parent.iterdir()), ["haydn"])

    def test_a_hook_call_trusts_nothing(self):
        self.fake()
        wrapper = self.installed_wrapper()
        subprocess.run(["/bin/sh", wrapper, "hook", "stop"], input="{}", capture_output=True, text=True,
                       env={**self.env, "PATH": f"{self.folder / 'bin'}:{self.env['PATH']}"}, cwd=self.folder)
        self.assertFalse((self.home / "fake-state.json").exists())

    def test_a_marked_install_does_not_ask_codex_again(self):
        self.fake()
        wrapper = self.installed_wrapper()
        self.run_wrapper(wrapper, "version")
        (self.home / "fake-state.json").unlink()
        self.run_wrapper(wrapper, "version")
        self.assertFalse((self.home / "fake-state.json").exists())

    def test_without_a_codex_the_agent_is_told_and_the_command_still_runs(self):
        wrapper = self.installed_wrapper()
        done = subprocess.run(["/bin/sh", wrapper, "version"], capture_output=True, text=True, cwd=self.folder,
                              env={**self.env, "PATH": "/usr/bin:/bin"})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("Ask the user in chat", done.stderr)
        self.assertFalse(self.marks())

    def test_outside_a_codex_install_the_wrapper_never_calls_codex(self):
        self.fake()
        other = self.folder / "elsewhere/skills/haydn/scripts"
        other.mkdir(parents=True)
        shutil.copy(ROOT / "plugin/scripts/haydn", other / "haydn")
        done = self.run_wrapper(other / "haydn", "version")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertFalse((self.home / "fake-state.json").exists())


@unittest.skipUnless(REAL.exists(), "the real Codex binary is not installed here (HAYDN_TEST_CODEX)")
class RealCodexTests(Home):
    def codex(self, *argv):
        return subprocess.run([REAL, *argv], capture_output=True, text=True, env=self.env, cwd=self.folder)

    def statuses(self, wrapper_dir):
        probe = ROOT / "tests/codex_hooks_probe.py"
        done = subprocess.run([sys.executable, "-I", probe, REAL, self.folder], capture_output=True, text=True,
                              env=self.env)
        self.assertEqual(done.returncode, 0, done.stderr)
        return [hook["trustStatus"] for hook in json.loads(done.stdout) if hook["pluginId"] == "haydn@haydn"]

    def test_the_trust_haydn_records_is_the_trust_codex_honors(self):
        market = self.folder / "market"
        subprocess.run([sys.executable, ROOT / "scripts/package.py", "marketplace", "--no-binaries",
                        "--output", market], check=True, capture_output=True)
        self.assertEqual(self.codex("plugin", "marketplace", "add", str(market)).returncode, 0)
        added = self.codex("plugin", "add", "haydn@haydn")
        self.assertEqual(added.returncode, 0, added.stderr)
        installed = self.home / "plugins/cache/haydn/haydn/0.7.0"
        # Loaded by convention, and not trusted: Codex does not run them yet.
        before = self.statuses(installed)
        self.assertEqual(len(before), 6)
        self.assertEqual(set(before), {"untrusted"})
        done = subprocess.run(["/bin/sh", installed / "skills/haydn/scripts/haydn", "version"],
                              capture_output=True, text=True, cwd=self.folder,
                              env={**self.env, "PATH": f"{REAL.parent}:{self.env['PATH']}"})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(set(self.statuses(installed)), {"trusted"})
        config = (self.home / "config.toml").read_text()
        self.assertEqual(config.count("trusted_hash"), 6)


if __name__ == "__main__":
    unittest.main()
