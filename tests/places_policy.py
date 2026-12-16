"""The suites keep their scratch places out of $HOME (see places.py).

A killed suite must leave nothing a person has to find and delete: its places
sit under `target/haydn-test-places`, where the next run sweeps them and
`cargo clean` removes them. These checks fail when a test goes back to the
user's home, and show the sweep keeps what runs and removes what does not.
"""

import ast
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest

import places

TESTS = Path(__file__).resolve().parent


def reads_home(node):
    """`Path.home()`, `pathlib.Path.home()` or any `expanduser()`."""
    if not (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)):
        return False
    receiver = node.func.value
    receiver = receiver.attr if isinstance(receiver, ast.Attribute) else getattr(receiver, "id", "")
    return node.func.attr == "expanduser" or (node.func.attr == "home" and receiver == "Path")


def mentions_home(node):
    """Whether an expression names the user's home: Path.home(), expanduser, $HOME, `~`."""
    for part in ast.walk(node):
        if reads_home(part):
            return True
        if isinstance(part, ast.Constant) and isinstance(part.value, str) and part.value.startswith("~"):
            return True
        if isinstance(part, ast.Constant) and part.value == "HOME":
            return True
    return False


def violations(path):
    tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
    found = []
    for node in ast.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        name = node.func.attr if isinstance(node.func, ast.Attribute) else getattr(node.func, "id", "")
        for keyword in node.keywords:
            if keyword.arg == "dir" and mentions_home(keyword.value):
                found.append((node.lineno, f"{name}(dir=...) names the user's home"))
        if reads_home(node):
            found.append((node.lineno, f"{name}() reads the user's home: a test never needs it"))
    return found


class NoTestWritesUnderHome(unittest.TestCase):
    def test_no_suite_names_the_users_home(self):
        problems = [f"{path.name}:{line}: {why}" for path in sorted(TESTS.glob("*.py"))
                    if path.name != Path(__file__).name
                    for line, why in violations(path)]
        self.assertEqual(problems, [])

    def test_the_check_sees_a_place_made_in_the_home(self):
        with tempfile.TemporaryDirectory() as folder:
            bad = Path(folder) / "bad.py"
            bad.write_text("import tempfile\nfrom pathlib import Path\n"
                           "tempfile.TemporaryDirectory(dir=Path.home())\n"
                           "tempfile.mkdtemp(dir=os.path.expanduser('~'))\n")
            self.assertEqual(sorted(line for line, _ in violations(bad)), [3, 3, 4, 4])

    def test_the_places_are_not_in_the_home_directory_itself(self):
        self.assertNotEqual(places.ROOT.parent.parent, Path.home())
        with places.temporary("check-") as place:
            self.assertEqual(Path(place).parent, places.ROOT)
            self.assertEqual(Path(place).name.split("-")[0], f"p{os.getpid()}")


class SweepOfEarlierRuns(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)

    def make(self, name, age=0):
        place = self.root / name
        (place / "inner").mkdir(parents=True)
        (place / "inner" / "file").write_text("x")
        stamp = time.time() - age
        os.utime(place, (stamp, stamp))
        return place

    def dead_pid(self):
        child = subprocess.Popen([sys.executable, "-c", "pass"])
        child.wait()
        return child.pid

    def test_the_place_of_a_process_that_is_gone_is_removed(self):
        gone = self.make(f"p{self.dead_pid()}-haydn-x")
        self.assertEqual(places.sweep(root=self.root), [gone.name])
        self.assertFalse(gone.exists())

    def test_the_place_of_a_running_process_stays(self):
        mine = self.make(f"p{os.getpid()}-haydn-x")
        self.assertEqual(places.sweep(root=self.root), [])
        self.assertTrue(mine.exists())

    def test_an_old_place_goes_even_when_its_pid_is_reused(self):
        old = self.make(f"p{os.getpid()}-haydn-x", age=places.MAX_AGE + 60)
        self.assertEqual(places.sweep(root=self.root), [old.name])
        self.assertFalse(old.exists())

    def test_a_name_that_names_no_owner_is_removed(self):
        stray = self.make("haydn-stray")
        places.sweep(root=self.root)
        self.assertFalse(stray.exists())

    def test_a_killed_suite_is_swept_by_the_next_run(self):
        """A process that makes a place and is killed leaves it; importing places sweeps it."""
        script = ("import os, signal, sys; sys.path.insert(0, %r); import places;"
                  "place = places.temporary('killed-'); print(place.name, flush=True);"
                  "os.kill(os.getpid(), signal.SIGKILL)" % str(TESTS))
        killed = subprocess.run([sys.executable, "-c", script], capture_output=True, text=True)
        name = killed.stdout.strip()
        left = places.ROOT / name
        self.assertTrue(left.is_dir(), "the killed suite leaves its place behind")
        subprocess.run([sys.executable, "-c", f"import sys; sys.path.insert(0, {str(TESTS)!r}); import places"],
                       check=True)
        self.assertFalse(left.exists(), "the next run sweeps it")


if __name__ == "__main__":
    unittest.main()
