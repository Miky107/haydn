#!/usr/bin/env python3
"""Print the test classes of the named suites, one `suite.Class COUNT` per line.

CI spreads these units over its shards, so one slow suite no longer bounds a
shard: each class runs in its own process with `python3 -m unittest
suite.Class`, and the shard checks that its units ran COUNT tests in all.
Order follows the suites as named, then each suite's classes as loaded.

    PYTHONPATH=tests python3 scripts/ci/test-units.py SUITE...
"""

import sys
import unittest


def classes(suite):
    """Each test class unittest loads from the suite module, with its count."""
    counts = {}
    pending = [unittest.defaultTestLoader.loadTestsFromName(suite)]
    while pending:
        tests = pending.pop(0)
        for test in tests:
            if isinstance(test, unittest.TestSuite):
                pending.append(test)
                continue
            if isinstance(test, unittest.loader._FailedTest):
                raise SystemExit(f"{suite}: {test._testMethodName} failed to load")
            name = type(test).__name__
            counts[name] = counts.get(name, 0) + 1
    return counts


def main(suites):
    for suite in suites:
        for name, count in classes(suite).items():
            print(f"{suite}.{name} {count}")


if __name__ == "__main__":
    main(sys.argv[1:])
