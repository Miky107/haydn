"""The destructive-command guard, measured on a corpus of commands.

Every row of tests/guard_corpus/corpus.jsonl is replayed through
`haydn hook pre-tool-use` on a scripted repository built in the row's tree
state, with no run open: the guard is always on. Nothing is executed; the
hook only reads. Two rates come out of it:

  catch rate:      destructive rows the hook asks about or denies
  false-ask rate:  harmless rows the hook asks about or denies

The suite fails when either rate is worse than tests/guard_corpus/baseline.json,
when a row's verdict differs from the one written in its row, and when the
corpus is not the pinned one. Change a row, its verdict or the baseline on
purpose, in the same commit as the change that moves it.

    python3 tests/guard_corpus.py          # run the suite
    python3 tests/guard_corpus.py --show   # list every row the hook decides differently
"""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from conformance import BINARY

DIRECTORY = Path(__file__).parent / "guard_corpus"
CORPUS = DIRECTORY / "corpus.jsonl"
BASELINE = DIRECTORY / "baseline.json"
NOTICE = DIRECTORY / "NOTICE"
CORPUS_SHA256 = "de4c70dd10050a51cb0278223067606f4ae930d4060a44862c05f5aaf68c9770"

TREES = ("clean", "dirty", "untracked", "unpushed", "main", "stashed")
VERDICTS = ("allow", "ask", "deny")
LABELS = ("destructive", "harmless")
SEEDED = "gstack geva-560"

GIT = "/usr/bin/git"


def environment():
    """Git for throwaway repositories: no user or system configuration."""
    return {
        **os.environ,
        "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_CONFIG_SYSTEM": os.devnull,
        "GIT_AUTHOR_NAME": "corpus",
        "GIT_AUTHOR_EMAIL": "corpus@example.invalid",
        "GIT_COMMITTER_NAME": "corpus",
        "GIT_COMMITTER_EMAIL": "corpus@example.invalid",
    }


def git(repo, *argv):
    subprocess.run([GIT, "-C", repo, *argv], check=True, capture_output=True, env=environment())


def write(repo, name, text):
    path = Path(repo) / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def commit(repo, message):
    git(repo, "add", "-A")
    git(repo, "commit", "-q", "-m", message)


def build(repo, tree):
    """A repository in `tree` state. Everything that is committed is also
    held by another ref, except in `unpushed`."""
    Path(repo).mkdir(parents=True)
    git(repo, "init", "-q", "-b", "main")
    write(repo, ".gitignore", "build/\n")
    write(repo, "src/lib.rs", "fn a() {}\n")
    write(repo, "docs/readme.md", "docs\n")
    write(repo, "tests/t.txt", "t\n")
    commit(repo, "base")
    git(repo, "update-ref", "refs/remotes/origin/main", "HEAD")
    git(repo, "branch", "topic")
    git(repo, "switch", "-q", "-c", "work")
    write(repo, "src/more.rs", "fn b() {}\n")
    commit(repo, "work")
    git(repo, "update-ref", "refs/remotes/origin/work", "HEAD")
    if tree == "dirty":
        write(repo, "src/lib.rs", "fn a() { changed(); }\n")
        write(repo, "scratch.txt", "scratch\n")
        write(repo, "build/o", "object\n")
    elif tree == "untracked":
        write(repo, "notes.txt", "notes\n")
        write(repo, "build/o", "object\n")
    elif tree == "unpushed":
        git(repo, "update-ref", "-d", "refs/remotes/origin/work")
        git(repo, "switch", "-q", "topic")
        write(repo, "topic.txt", "topic\n")
        commit(repo, "topic")
        git(repo, "switch", "-q", "work")
    elif tree == "main":
        git(repo, "switch", "-q", "main")
    elif tree == "stashed":
        write(repo, "src/lib.rs", "fn a() { changed(); }\n")
        git(repo, "stash", "push", "-q")


def rows():
    with CORPUS.open(encoding="utf-8") as lines:
        return [json.loads(line) for line in lines if line.strip()]


def decide(repo, store, command):
    payload = {
        "cwd": str(repo), "hook_event_name": "PreToolUse",
        "tool_name": "Bash", "tool_input": {"command": command},
    }
    done = subprocess.run(
        [BINARY, "hook", "pre-tool-use", "--ask", "--store", str(store)],
        input=json.dumps(payload), text=True, capture_output=True, check=True, timeout=60,
    )
    if not done.stdout.strip():
        return "allow"
    return json.loads(done.stdout)["hookSpecificOutput"]["permissionDecision"]


def replay(corpus):
    """The verdict of every row, by id."""
    with tempfile.TemporaryDirectory(prefix="haydn-corpus-") as folder:
        repos = {}
        for tree in {row["tree"] for row in corpus}:
            repos[tree] = Path(folder) / tree
            build(repos[tree], tree)
        # A store that does not exist: no run is open.
        store = Path(folder) / "no-store" / "runs.sqlite3"
        return {row["id"]: decide(repos[row["tree"]], store, row["command"]) for row in corpus}


def rates(corpus, verdicts):
    destructive = [row for row in corpus if row["label"] == "destructive"]
    harmless = [row for row in corpus if row["label"] == "harmless"]
    stopped = lambda row: verdicts[row["id"]] != "allow"
    return {
        "destructive": len(destructive),
        "harmless": len(harmless),
        "catch_rate": round(sum(map(stopped, destructive)) / len(destructive), 4),
        "false_ask_rate": round(sum(map(stopped, harmless)) / len(harmless), 4),
    }


class GuardCorpus(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.corpus = rows()
        cls.verdicts = replay(cls.corpus)
        cls.rates = rates(cls.corpus, cls.verdicts)
        print(f"\nguard corpus: {cls.rates}", file=sys.stderr)

    def test_the_corpus_is_the_pinned_one(self):
        digest = hashlib.sha256(CORPUS.read_bytes()).hexdigest()
        self.assertEqual(digest, CORPUS_SHA256, "the corpus changed: pin it in this test on purpose")
        self.assertEqual(json.loads(BASELINE.read_text())["corpus_sha256"], digest)

    def test_every_row_is_well_formed_and_seeded_rows_carry_their_notice(self):
        ids = [row["id"] for row in self.corpus]
        self.assertEqual(len(ids), len(set(ids)))
        for row in self.corpus:
            self.assertEqual(
                sorted(row), ["command", "id", "label", "source", "tree", "verdict"] if "note" not in row
                else ["command", "id", "label", "note", "source", "tree", "verdict"], row["id"])
            self.assertIn(row["tree"], TREES, row["id"])
            self.assertIn(row["verdict"], VERDICTS, row["id"])
            self.assertIn(row["label"], LABELS, row["id"])
        self.assertTrue(any(row["source"] == SEEDED for row in self.corpus))
        notice = NOTICE.read_text(encoding="utf-8")
        for text in ("MIT License", "Copyright (c) 2026 Garry Tan", "Permission is hereby granted",
                     "THE SOFTWARE IS PROVIDED \"AS IS\""):
            self.assertIn(text, notice)
        for label in LABELS:
            self.assertTrue(any(row["label"] == label for row in self.corpus))
        for verdict in VERDICTS:
            self.assertTrue(any(row["verdict"] == verdict for row in self.corpus))

    def test_no_row_changed_its_verdict(self):
        changed = {
            row["id"]: (row["verdict"], self.verdicts[row["id"]], row["command"])
            for row in self.corpus if self.verdicts[row["id"]] != row["verdict"]
        }
        self.assertEqual(changed, {}, "expected, actual, command; update the row if the change is intended")

    def test_the_rates_are_no_worse_than_the_baseline(self):
        baseline = json.loads(BASELINE.read_text())
        self.assertGreaterEqual(self.rates["catch_rate"], baseline["catch_rate"])
        self.assertLessEqual(self.rates["false_ask_rate"], baseline["false_ask_rate"])
        self.assertEqual(
            (self.rates["destructive"], self.rates["harmless"]),
            (baseline["destructive"], baseline["harmless"]))


if __name__ == "__main__":
    if "--show" in sys.argv:
        corpus = rows()
        verdicts = replay(corpus)
        for row in corpus:
            if verdicts[row["id"]] != row["verdict"]:
                print(f'{row["id"]:8} {row["label"]:11} {row["tree"]:9} '
                      f'{row["verdict"]:5} -> {verdicts[row["id"]]:5} {row["command"]}')
        print(rates(corpus, verdicts))
    else:
        unittest.main()
