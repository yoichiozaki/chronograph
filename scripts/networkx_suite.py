"""Runs NetworkX's own tests with the backend ``chronograph``, and compares the outcome with ``networkx_suite.toml``.

    python scripts/networkx_suite.py                  # what CI does
    python scripts/networkx_suite.py --only-native    # which functions do the tests miss in the backend?
    python scripts/networkx_suite.py -- -k dijkstra   # some of the tests, as pytest chooses them

NetworkX has a mode for that: it makes its test graphs as always, then converts them at every call and runs the
function of the backend, if there is one that can. Each test then checks the result of the backend as it checks its
own. A test that is left out, and one that has to fail, stands in the file with its reason; the file also has the
numbers. Tests that NetworkX expects to fail itself, with every backend, are counted apart. The script ends with an
error if a test fails, if one passes that should not, if one counts as expected to fail that neither NetworkX nor the
file names, or if a number is another one: then look why, and correct the file (``--write`` prints the new numbers).

It needs an environment with chronograph, networkx, pytest, NumPy and SciPy (``requirements-test.txt`` for the Python
of ``networkx_suite.toml``).
"""

from __future__ import annotations

import argparse
import collections
import functools
import os
import sys
import tomllib
from collections.abc import Iterator
from pathlib import Path
from typing import Any

import pytest

EXPECTED = Path(__file__).with_suffix(".toml")


class Suite:
    """A plugin for pytest that knows what is expected of each test, and counts the outcomes and the native calls."""

    def __init__(self, expected: dict[str, Any], every_test: bool) -> None:
        self.reasons = {
            kind: {case["test"]: case["reason"] for case in expected.get(kind, [])} for kind in ("left_out", "fails")
        }
        self.every_test = every_test
        self.outcomes: collections.Counter[str] = collections.Counter()
        self.calls: collections.Counter[str] = collections.Counter()
        self.unknown: list[str] = []
        self.unexplained: dict[str, str] = {}

    @staticmethod
    def name(node: str) -> str:
        """The name of a test from the package on, whatever directory the package is in."""
        path, _, rest = node.partition("::")
        return f"{path.replace(os.sep, '/').rpartition('networkx/')[2]}::{rest}"

    def pytest_collection_modifyitems(self, config: Any, items: list[Any]) -> None:
        named = {self.name(item.nodeid): item for item in items}
        for test, reason in self.reasons["fails"].items():
            if test in named:
                named[test].add_marker(pytest.mark.xfail(reason=reason, strict=True))
        gone = [named[test] for test in self.reasons["left_out"] if test in named]
        if gone:
            config.hook.pytest_deselected(items=gone)
            items[:] = [item for item in items if item not in gone]
        if self.every_test:
            self.unknown = [test for tests in self.reasons.values() for test in tests if test not in named]
        self.count_calls()

    def count_calls(self) -> None:
        import networkx as nx

        backend = nx.utils.backends._load_backend("chronograph")
        for name, function in list(vars(backend).items()):
            setattr(backend, name, functools.partial(self.call, name, function))

    def call(self, name: str, function: Any, /, *args: Any, **kwargs: Any) -> Any:
        self.calls[name] += 1
        return function(*args, **kwargs)

    def pytest_deselected(self, items: list[Any]) -> None:
        self.outcomes["left out"] += len(items)

    def pytest_collectreport(self, report: Any) -> None:
        # A file that needs a package that is not there.
        self.outcomes["skipped"] += bool(report.skipped)

    @pytest.hookimpl(wrapper=True)
    def pytest_runtest_makereport(self, call: Any) -> Iterator[None]:
        report: Any = yield
        if report.failed:
            self.outcomes["failed"] += 1
        elif report.skipped and hasattr(report, "wasxfail"):
            self.fails_as_expected(self.name(report.nodeid), report.wasxfail, call.excinfo)
        elif report.skipped:
            self.outcomes["skipped"] += 1
        elif report.when == "call":
            self.outcomes["passed"] += 1
        return report

    def fails_as_expected(self, test: str, reason: str, raised: Any) -> None:
        """Counts a test that NetworkX expects to fail, by a mark or because the test says so itself, apart from one
        that the file names, and from one that the dispatcher of NetworkX has ended: it does that when the backend
        lacks a function and NetworkX may not take its place."""
        named = test in self.reasons["fails"]
        ended = any(entry.name == "_convert_and_call_for_tests" for entry in raised.traceback)
        self.outcomes["failed as expected" if named or ended else "failed as networkx expects"] += 1
        if ended and not named:
            self.unexplained[test] = reason

    def numbers(self) -> dict[str, int]:
        kinds = ("passed", "skipped", "failed as networkx expects", "failed as expected", "left out")
        return {kind.replace(" ", "_"): self.outcomes[kind] for kind in kinds}


def main(arguments: list[str]) -> int:
    end = arguments.index("--") if "--" in arguments else len(arguments)
    own, more = arguments[:end], arguments[end + 1 :]
    parser = argparse.ArgumentParser(description=__doc__.partition("\n")[0] if __doc__ else None)
    parser.add_argument("--only-native", action="store_true", help="list the functions that tests miss in the backend")
    parser.add_argument("--write", action="store_true", help="print the numbers for the file")
    options = parser.parse_args(own)

    # Before NetworkX is imported, which reads them once.
    os.environ["NETWORKX_TEST_BACKEND"] = "chronograph"
    if options.only_native:
        os.environ.pop("NETWORKX_FALLBACK_TO_NX", None)
    else:
        os.environ["NETWORKX_FALLBACK_TO_NX"] = "1"
    import networkx as nx

    expected = tomllib.loads(EXPECTED.read_text(encoding="utf-8"))
    suite = Suite(expected, every_test=not more)
    quiet = ["-q", "-p", "no:cacheprovider", "--tb=short", "-rfE", "-W", "ignore::DeprecationWarning"]
    status = pytest.main([*quiet, "--pyargs", "networkx", *more], plugins=[suite])

    numbers = suite.numbers()
    offered = len(vars(nx.utils.backends._load_backend("chronograph")))
    numbers["functions_called"] = len(suite.calls)
    print(f"NetworkX {nx.__version__}: {', '.join(f'{kind} {count}' for kind, count in numbers.items())}")
    print(f"{len(suite.calls)} of {offered} functions of the backend ran {suite.calls.total()} times")
    if options.only_native:
        print(f"{len(suite.unexplained)} tests end at a function that the backend lacks, or at arguments it refuses:")
        for reason, count in collections.Counter(suite.unexplained.values()).most_common():
            print(f"{count:6} {reason}")
        return int(status)
    if options.write:
        print("\n[numbers]", *(f"{kind} = {count}" for kind, count in numbers.items()), sep="\n")
        uncalled = sorted(vars(nx.utils.backends._load_backend("chronograph")).keys() - suite.calls.keys())
        print("never called:", ", ".join(uncalled))
        return int(status)
    problems = [f"there is no test {test}" for test in suite.unknown]
    problems += [f"{test} fails as expected, but nobody has said so: {why}" for test, why in suite.unexplained.items()]
    if status != 0:
        problems.append(f"pytest ended with {int(status)}")
    if not more:
        if nx.__version__ != expected["networkx"]:
            problems.append(f"the numbers are those of NetworkX {expected['networkx']}")
        problems += [
            f"{kind} is {numbers[kind]}, not {count}"
            for kind, count in expected["numbers"].items()
            if numbers[kind] != count
        ]
    for problem in problems:
        print(f"error: {problem}", file=sys.stderr)
    return 1 if problems else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
