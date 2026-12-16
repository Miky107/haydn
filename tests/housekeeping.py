"""Haydn removes what it left on the machine by itself (see tidy.rs).

Older releases go when a new version starts for the first time, and once a day a
detached pass removes the scratch a killed command left, the expired artifacts, old
project keys and the runner images no open run names.
"""

import json
import os
from pathlib import Path
import subprocess
import time
import unittest

import places
from conformance import BINARY



def version():
    """The version of the binary under test, read when a test runs."""
    return subprocess.run([BINARY, "--version"], capture_output=True, text=True,
                          check=True).stdout.split()[1]


class Machine(unittest.TestCase):
    """A HOME, data home, state home and bin directory of their own."""

    def setUp(self):
        folder = places.temporary("haydn-housekeeping-")
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.data = self.root / "data" / "haydn"
        self.state = self.root / "state" / "haydn"
        self.bin = self.root / "home" / ".local" / "bin"
        for directory in (self.data, self.state, self.bin):
            directory.mkdir(parents=True)
        self.version = version()
        self.env = {
            **{key: value for key, value in os.environ.items() if key != "HAYDN_NO_HOUSEKEEPING"},
            "HOME": str(self.root / "home"), "XDG_DATA_HOME": str(self.root / "data"),
            "XDG_STATE_HOME": str(self.root / "state"), "XDG_BIN_HOME": str(self.bin),
            "XDG_CONFIG_HOME": str(self.root / "config"), "PATH": "/usr/bin:/bin",
        }

    def haydn(self, *argv):
        return subprocess.run([BINARY, *argv], capture_output=True, text=True, env=self.env,
                              cwd=self.root, timeout=60, check=True)

    def release(self, version):
        (self.data / version / "bin").mkdir(parents=True)
        (self.data / version / "bin" / "haydn").write_text("#!/bin/sh\n")

    def releases(self):
        return sorted(path.name for path in self.data.iterdir()
                      if path.is_dir() and path.name[0].isdigit())

    def wait_for_the_pass(self):
        """The detached pass writes `housekeeping.done` when it ends."""
        done = self.state / "housekeeping.done"
        for _ in range(300):
            if done.exists():
                return
            time.sleep(0.1)
        self.fail("the detached pass did not end")

    def age(self, path, seconds):
        stamp = time.time() - seconds
        os.utime(path, (stamp, stamp))


class Releases(Machine):
    def setUp(self):
        super().setUp()
        # The day is already claimed, so no detached pass runs beside these tests.
        (self.state / "housekeeping").write_text("")

    def test_a_new_version_removes_the_releases_older_than_the_previous_one_once(self):
        self.release("0.0.1")
        self.release("0.0.2")
        self.release("0.0.3")
        self.release(self.version)
        self.haydn("version")
        self.assertEqual(self.releases(), ["0.0.3", self.version])
        # The version has started here: a release added later is left alone.
        self.release("0.0.4")
        self.haydn("version")
        self.assertEqual(self.releases(), ["0.0.3", "0.0.4", self.version])

    def test_the_release_the_link_points_at_is_never_removed(self):
        for version in ("0.0.1", "0.0.2", "0.0.3"):
            self.release(version)
        os.symlink(self.data / "0.0.1" / "bin" / "haydn", self.bin / "haydn")
        self.haydn("version")
        self.assertEqual(self.releases(), ["0.0.1", "0.0.3"])

    def test_the_off_switch_leaves_everything(self):
        self.release("0.0.1")
        self.release("0.0.2")
        self.release("0.0.3")
        self.env["HAYDN_NO_HOUSEKEEPING"] = "1"
        self.haydn("version")
        self.assertEqual(self.releases(), ["0.0.1", "0.0.2", "0.0.3"])


class DailyPass(Machine):
    def scratch(self):
        old = self.state / ".tmpKILLED"
        (old / "tree").mkdir(parents=True)
        self.age(old, 3 * 24 * 3600)
        live = self.state / ".tmpLIVE"
        live.mkdir()
        execution = self.state / "executions" / "11111111-1111-4111-8111-111111111111"
        execution.mkdir(parents=True)
        self.age(execution, 5 * 24 * 3600)
        return old, live, execution

    def test_the_pass_removes_a_killed_commands_scratch_and_old_project_keys(self):
        old, live, execution = self.scratch()
        keys = self.data / "keys"
        keys.mkdir()
        (keys / "old").write_text("abc")
        (keys / "recent").write_text("abc")
        self.age(keys / "old", 40 * 24 * 3600)
        report = json.loads(self.haydn("housekeeping").stdout)
        self.assertEqual((report["project_keys"], (keys / "old").exists(), (keys / "recent").exists()),
                         (1, False, True))
        self.assertFalse(old.exists())
        self.assertFalse(execution.exists())
        self.assertTrue(live.exists(), "a scratch checkout in use stays")
        self.assertEqual(len(report["scratch"]), 2)

    def test_any_command_starts_the_pass_at_most_once_a_day(self):
        old, _, _ = self.scratch()
        self.haydn("version")
        stamp = self.state / "housekeeping"
        self.assertTrue(stamp.exists(), "the first command of the day claims it")
        self.wait_for_the_pass()
        self.assertFalse(old.exists(), "the detached pass swept the scratch")
        claimed = stamp.stat().st_mtime_ns
        again = self.state / ".tmpKILLED-AGAIN"
        again.mkdir()
        self.age(again, 3 * 24 * 3600)
        self.haydn("version")
        time.sleep(1)
        self.assertEqual(stamp.stat().st_mtime_ns, claimed)
        self.assertTrue(again.exists(), "a second command the same day starts no pass")
        # A day later it is due again.
        self.age(stamp, 25 * 3600)
        (self.state / "housekeeping.done").unlink()
        self.haydn("version")
        self.wait_for_the_pass()
        self.assertFalse(again.exists())

    def test_the_pass_never_touches_the_store_or_a_hosts_plugin_cache(self):
        store = self.state / "runs.sqlite3"
        store.write_text("not a database")
        self.age(store, 40 * 24 * 3600)
        cache = self.root / "home" / ".claude" / "plugins" / "cache" / "haydn" / "0.0.1"
        cache.mkdir(parents=True)
        self.age(cache, 40 * 24 * 3600)
        codex = self.root / "home" / ".codex" / "plugins" / "cache"
        codex.mkdir(parents=True)
        self.age(codex, 40 * 24 * 3600)
        self.release("0.0.1")
        self.release("0.0.2")
        self.release("0.0.3")
        # A store that is not a database is an error of the pass, never a deletion.
        subprocess.run([BINARY, "housekeeping"], capture_output=True, text=True, env=self.env,
                       cwd=self.root, timeout=60)
        self.assertEqual(store.read_text(), "not a database")
        self.assertTrue(cache.is_dir())
        self.assertTrue(codex.is_dir())


if __name__ == "__main__":
    unittest.main()
