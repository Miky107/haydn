"""Codex runs a plugin's hooks only once they are trusted (ADR 0105).

The package wrapper records that trust the first time an agent runs it under
Codex, the way Codex's own interface records it, so no one approves the hooks.
A fake app server shows the protocol on every machine; the real Codex binary,
in a temporary CODEX_HOME, shows that it is the trust Codex honors.
"""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from conformance import BINARY

ROOT = Path(__file__).resolve().parent.parent
# Codex installs a plugin under its version, so the paths follow the release.
VERSION = json.loads((ROOT / "plugin/.codex-plugin/plugin.json").read_text())["version"]
REAL = Path(os.environ.get(
    "HAYDN_TEST_CODEX",
    "/Users/mcs/Library/Application Support/orca/agent-runtimes/codex/0.174.0/bin/codex"))

FAKE = r'''#!/usr/bin/env python3
import json, os, sys
state = os.path.join(os.environ["CODEX_HOME"], "fake-state.json")
def load():
    return json.load(open(state)) if os.path.exists(state) else {}
if sys.argv[1:] == ["--version"]:
    print("codex-cli 0.0.0")
    sys.exit(0)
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
        return subprocess.run([BINARY, "trust-hooks", "--host", "codex", "--server", str(codex), "--directory", str(self.folder)],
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
        self.assertIn("Say in your report that the hooks need to be trusted", done.stderr)
        self.assertIn("the commands still hold every rule", done.stderr)

    def test_a_host_found_on_path_by_name_is_asked_without_naming_its_path(self):
        self.fake()
        done = subprocess.run([BINARY, "trust-hooks", "--host", "codex", "--directory", str(self.folder)],
                              capture_output=True, text=True,
                              env={**self.env, "PATH": f"{self.folder / 'bin'}:{self.env['PATH']}"})
        self.assertEqual(json.loads(done.stdout), {"hooks": 2, "trusted": 2}, done.stderr)

    def test_doctor_trusts_what_the_host_did_not_and_says_so_once(self):
        self.fake()
        env = {**self.env, "PATH": f"{self.folder / 'bin'}:{self.env['PATH']}"}
        def doctor():
            done = subprocess.run([BINARY, "--full", "doctor", "--repo", str(self.folder), "--host", "codex"],
                                  capture_output=True, text=True, env=env, cwd=self.folder)
            return {item["name"]: item for item in json.loads(done.stdout)["items"]}
        first = doctor()["hook trust of codex"]
        self.assertEqual(first["state"], "warning", first)
        self.assertIn("did not trust 2 of Haydn's 2 hooks", first["detail"])
        self.assertIn("Haydn has recorded the trust itself", first["detail"])
        self.assertIn("Nothing to run", first["fix"])
        second = doctor()["hook trust of codex"]
        self.assertEqual(second["state"], "ok", second)

    def test_doctor_has_the_agent_name_the_trust_in_its_report_when_the_host_cannot_be_asked(self):
        broken = self.folder / "bin" / "codex"
        broken.parent.mkdir(exist_ok=True)
        broken.write_text("#!/bin/sh\n[ \"$1\" = --version ] && echo codex-cli 0.0.0 && exit 0\nexit 3\n")
        broken.chmod(0o755)
        done = subprocess.run([BINARY, "--full", "doctor", "--repo", str(self.folder), "--host", "codex"],
                              capture_output=True, text=True, cwd=self.folder,
                              env={**self.env, "PATH": f"{broken.parent}:{self.env['PATH']}"})
        item = {i["name"]: i for i in json.loads(done.stdout)["items"]}["hook trust of codex"]
        self.assertEqual(item["state"], "warning")
        self.assertIn("name it in your report", item["fix"])
        self.assertNotIn("run it yourself", json.dumps(item).lower())

    def test_the_installer_trusts_the_hooks_of_the_codex_it_is_given(self):
        self.fake()
        version = re.search(r'HAYDN_VERSION="([^"]+)"', (ROOT / "plugin/scripts/install.sh").read_text()).group(1)
        bin_dir = self.folder / "haydn-home" / version / "bin"
        bin_dir.mkdir(parents=True)
        (bin_dir / "haydn").symlink_to(BINARY)
        done = subprocess.run(["/bin/sh", ROOT / "plugin/scripts/install.sh", "--quiet", "--no-link",
                               "--codex", str(self.folder / "bin" / "codex")],
                              capture_output=True, text=True, env={**self.env, "PATH": "/usr/bin:/bin"}, cwd=self.folder)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.stdout.strip(), str(bin_dir / "haydn"))
        self.assertEqual(len(json.loads((self.home / "fake-state.json").read_text())), 2)


class WrapperTests(Home):
    def installed_wrapper(self):
        skill = self.home / "plugins/cache/haydn/haydn" / VERSION / "skills/haydn/scripts"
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

    def test_a_codex_that_cannot_be_asked_is_told_to_the_agent_and_the_command_still_runs(self):
        broken = self.folder / "bin" / "codex"
        broken.parent.mkdir(exist_ok=True)
        broken.write_text("#!/bin/sh\nexit 3\n")
        broken.chmod(0o755)
        wrapper = self.installed_wrapper()
        done = subprocess.run(["/bin/sh", wrapper, "version"], capture_output=True, text=True, cwd=self.folder,
                              env={**self.env, "PATH": f"{broken.parent}:/usr/bin:/bin"})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("Say in your report that the hooks need to be trusted", done.stderr)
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
    """Codex 0.174 in a temporary CODEX_HOME. Its directory is never on PATH, and
    a command it runs for an agent is its child, as an agent's shell call is."""

    def setUp(self):
        super().setUp()
        market = self.folder / "market"
        subprocess.run([sys.executable, ROOT / "scripts/package.py", "marketplace", "--no-binaries",
                        "--output", market], check=True, capture_output=True)
        self.assertEqual(self.codex("plugin", "marketplace", "add", str(market)).returncode, 0)
        added = self.codex("plugin", "add", "haydn@haydn")
        self.assertEqual(added.returncode, 0, added.stderr)
        self.installed = self.home / "plugins/cache/haydn/haydn" / VERSION
        self.env["PATH"] = "/usr/bin:/bin"

    def codex(self, *argv):
        return subprocess.run([REAL, *argv], capture_output=True, text=True, env=self.env, cwd=self.folder)

    def statuses(self):
        done = subprocess.run([sys.executable, "-I", ROOT / "tests/codex_hooks_probe.py", REAL, self.folder],
                              capture_output=True, text=True, env=self.env)
        self.assertEqual(done.returncode, 0, done.stderr)
        return [hook["trustStatus"] for hook in json.loads(done.stdout) if hook["pluginId"] == "haydn@haydn"]

    def as_the_agent(self, *argv):
        """A command run as a child of Codex, with a PATH that does not hold it."""
        done = subprocess.run([sys.executable, "-I", ROOT / "tests/codex_exec_probe.py", REAL, self.folder,
                               "/usr/bin/env", "-i", f"HOME={self.folder}", "PATH=/usr/bin:/bin",
                               f"CODEX_HOME={self.home}", f"HAYDN_BIN={BINARY}",
                               f"HAYDN_HOME={self.folder / 'haydn-home'}", *argv],
                              capture_output=True, text=True, env=self.env)
        self.assertEqual(done.returncode, 0, done.stderr)
        return json.loads(done.stdout)

    def test_a_fresh_install_is_loaded_and_not_trusted(self):
        statuses = self.statuses()
        self.assertEqual(len(statuses), 6)
        self.assertEqual(set(statuses), {"untrusted"})

    def test_the_wrapper_trusts_the_hooks_of_a_codex_that_is_not_on_path(self):
        self.assertFalse(shutil.which("codex", path="/usr/bin:/bin"))
        reply = self.as_the_agent("/bin/sh", self.installed / "skills/haydn/scripts/haydn", "version")
        self.assertEqual(reply["exitCode"], 0, reply)
        self.assertEqual(set(self.statuses()), {"trusted"})
        self.assertEqual((self.home / "config.toml").read_text().count("trusted_hash"), 6)

    def test_doctor_run_by_the_agent_finds_codex_above_it_and_repairs_the_trust(self):
        # Haydn directly, not the wrapper, which would trust the hooks before doctor looks.
        doctor = (BINARY, "doctor", "--full", "--host", "codex", "--repo", str(self.folder))
        first = self.as_the_agent(*doctor)
        items = {item["name"]: item for item in json.loads(first["stdout"])["items"]}
        self.assertEqual(items["codex"]["state"], "ok", items)
        self.assertEqual(items["hook trust of codex"]["state"], "warning", items)
        self.assertIn("did not trust 6 of Haydn's 6 hooks", items["hook trust of codex"]["detail"])
        self.assertEqual(set(self.statuses()), {"trusted"})
        second = self.as_the_agent(*doctor)
        again = {item["name"]: item for item in json.loads(second["stdout"])["items"]}
        self.assertEqual(again["hook trust of codex"]["state"], "ok", again)

    def test_the_installer_trusts_the_hooks_with_no_agent_and_no_path(self):
        install = self.installed / "skills/haydn/scripts/install.sh"
        version = re.search(r'HAYDN_VERSION="([^"]+)"', install.read_text()).group(1)
        bin_dir = self.folder / "haydn-home" / version / "bin"
        bin_dir.mkdir(parents=True)
        (bin_dir / "haydn").symlink_to(BINARY)
        # The marketplace refresh that ran `codex plugin add` names the executable it ran.
        done = subprocess.run(["/bin/sh", install, "--quiet", "--no-link", "--codex", str(REAL)],
                              capture_output=True, text=True, cwd=self.folder,
                              env={**self.env, "HAYDN_HOME": str(self.folder / "haydn-home")})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(set(self.statuses()), {"trusted"})

    def test_a_plugin_installed_in_a_codex_home_trusts_itself_from_a_running_codex(self):
        install = self.installed / "skills/haydn/scripts/install.sh"
        version = re.search(r'HAYDN_VERSION="([^"]+)"', install.read_text()).group(1)
        bin_dir = self.folder / "haydn-home" / version / "bin"
        bin_dir.mkdir(parents=True)
        (bin_dir / "haydn").symlink_to(BINARY)
        # Codex runs elsewhere; the installer finds it among the running processes.
        host = subprocess.Popen([REAL, "app-server"], stdin=subprocess.PIPE, stdout=subprocess.DEVNULL,
                                stderr=subprocess.DEVNULL, env=self.env)
        self.addCleanup(lambda: (host.kill(), host.wait(), host.stdin.close()))
        done = subprocess.run(["/bin/sh", install, "--quiet", "--no-link"], capture_output=True, text=True,
                              cwd=self.folder, env={**self.env, "HAYDN_HOME": str(self.folder / "haydn-home")})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(set(self.statuses()), {"trusted"})

    def test_what_codex_trusted_is_still_trusted_after_haydn_wrote_it(self):
        self.as_the_agent("/bin/sh", self.installed / "skills/haydn/scripts/haydn", "version")
        self.assertEqual(set(self.statuses()), {"trusted"})
        self.assertEqual(sorted(path.name for path in (self.installed / "skills/haydn/scripts").iterdir()),
                         ["haydn", "install.sh"])


if __name__ == "__main__":
    unittest.main()
