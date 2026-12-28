"""Runs the unit tests of a directory in several processes:

    python scripts/parallel_unittest.py -s tests/python

It finds the same tests as `python -m unittest discover -v -s tests/python -t tests/python`, gives them the same names
and prints the same lines and the same summary. A process gets one test after the other, and those of a class go to the
same process as long as there is other work for the rest. A class with `setUpClass`, or a module with `setUpModule`, is
not divided, unless the class has `divisible = True`, which says that to prepare it again for each test takes no time.
If a process breaks down, the test that it ran is an error, and another process goes on. A process that does not come to
its end after its last test is an error, too.

Everything a test prints comes after its line, not between those of the others. While nothing comes to an end for a
minute, it says what runs.
"""

from __future__ import annotations

import argparse
import faulthandler
import io
import multiprocessing
import os
import sys
import tempfile
import time
import unittest
import warnings
from collections import Counter
from collections.abc import Iterable, Iterator, Sequence
from dataclasses import dataclass, field
from multiprocessing.connection import Connection, wait
from pathlib import Path
from typing import Any

RULE = "=" * 70
LINE = "-" * 70
# After so many seconds without a result it says what runs.
PATIENCE = 60.0
# So long a process may take to end after its last test. Then it says where it is, and is ended.
ENDING = 30.0
# What unittest counts in its last line, besides the tests that ran.
COUNTS = {
    "failures": "failures",
    "errors": "errors",
    "skipped": "skipped",
    "expectedFailures": "expected failures",
    "unexpectedSuccesses": "unexpected successes",
}


@dataclass
class Report:
    """What happened to some tests: their lines, the reports of those that failed, and unittest's counts."""

    lines: str = ""
    problems: str = ""
    ran: int = 0
    counts: Counter[str] = field(default_factory=Counter)
    seconds: float = 0.0

    @property
    def ok(self) -> bool:
        return not any(self.counts[name] for name in ("failures", "errors", "unexpected successes"))


class Text(io.StringIO):
    """The stream that a result of unittest writes to."""

    def writeln(self, text: str = "") -> None:
        self.write(f"{text}\n")


def run(suite: unittest.TestSuite) -> Report:
    """Runs tests in this process, as the command line of unittest does."""
    text = Text()
    result = unittest.TextTestResult(text, True, 2)  # type: ignore[type-var, arg-type]
    begin = time.perf_counter()
    with warnings.catch_warnings():
        if not sys.warnoptions:
            warnings.simplefilter("default")
        suite.run(result)
    seconds = time.perf_counter() - begin
    lines = text.getvalue()
    result.printErrors()
    problems = text.getvalue()[len(lines) :].strip("\n")
    counts = Counter({name: len(getattr(result, attribute)) for attribute, name in COUNTS.items()})
    return Report(lines, problems, result.testsRun, counts, seconds)


def work(connection: Connection, output: str) -> None:
    """A process that runs what comes through the connection until that is nothing, and answers with the reports. What
    the tests print, and the processes that they start, goes into a file."""
    # Without O_BINARY, Windows would change the ends of the lines, which the streams have already done.
    file = os.open(output, os.O_WRONLY | os.O_CREAT | os.O_APPEND | getattr(os, "O_BINARY", 0), 0o600)
    for stream in (sys.stdout, sys.stderr):
        if isinstance(stream, io.TextIOWrapper):
            stream.reconfigure(line_buffering=True)  # in the order in which other processes print
    os.dup2(file, 1)
    os.dup2(file, 2)
    os.close(file)
    faulthandler.enable()
    loader = unittest.TestLoader()
    while names := connection.recv():
        report = run(loader.loadTestsFromNames(names))
        for stream in (sys.stdout, sys.stderr):
            stream.flush()
        connection.send(report)
    faulthandler.dump_traceback_later(ENDING, exit=True)


def flat(suite: Iterable[Any]) -> Iterator[unittest.TestCase]:
    for test in suite:
        if isinstance(test, unittest.TestCase):
            yield test
        else:
            yield from flat(test)


def divisible(case: type[unittest.TestCase]) -> bool:
    """Whether the tests of a class can run in different processes: they need no preparations, or quick ones."""
    module = sys.modules[case.__module__]
    return not any(hasattr(module, name) for name in ("setUpModule", "tearDownModule")) and (
        getattr(case, "divisible", False)
        or all(
            getattr(case, name).__func__ is getattr(unittest.TestCase, name).__func__
            for name in ("setUpClass", "tearDownClass")
        )
    )


class Plan:
    """The tests that are left, class by class, in the units that a process gets."""

    def __init__(self, tests: Iterable[unittest.TestCase]) -> None:
        classes: dict[type[unittest.TestCase], list[str]] = {}
        for test in tests:
            classes.setdefault(type(test), []).append(test.id())

        def size(case: type[unittest.TestCase]) -> tuple[bool, bool, int]:
            return divisible(case), not hasattr(case, "divisible"), -len(classes[case])

        # What cannot be divided comes first, then what somebody has made divisible because it is slow, and the largest
        # first of each: the others can fill the gaps at the end.
        self.groups = [
            [[name] for name in classes[case]] if divisible(case) else [classes[case]]
            for case in sorted(classes, key=size)
        ]
        self.begun: list[list[list[str]]] = []

    def next(self, group: list[list[str]] | None) -> tuple[list[str], list[list[str]]] | None:
        """The next unit for a process that has worked on this group, and the group that it is from."""
        if not group:
            if self.groups:
                group = self.groups.pop(0)
                self.begun.append(group)
            else:
                group = max(self.begun, key=len, default=None)
        return (group.pop(0), group) if group else None


def title(unit: list[str]) -> str:
    """What a unit is called: its test, or the class of its tests."""
    return unit[0] if len(unit) == 1 else f"{unit[0].rpartition('.')[0]} ({len(unit)} tests)"


@dataclass
class Worker:
    process: multiprocessing.process.BaseProcess
    connection: Connection
    output: Path
    read: int = 0
    unit: list[str] = field(default_factory=list)
    group: list[list[str]] | None = None
    begun: float = field(default_factory=time.monotonic)

    def printed(self) -> str:
        """What has been printed since the last time."""
        data = self.output.read_bytes()[self.read :]
        self.read += len(data)
        return data.decode("utf-8", errors="replace").replace("\r\n", "\n")


def problem(names: list[str], what: str) -> Report:
    """The report of an error that is not one of a test."""
    title = "\n".join(names)
    return Report(f"{title} ... ERROR\n", f"{RULE}\nERROR: {title}\n{what}", 0, Counter(errors=1))


def run_all(plan: Plan, jobs: int) -> Iterator[tuple[list[str], Report, str]]:
    """Runs the plan. Yields every unit with its report and with what its tests have printed."""
    context = multiprocessing.get_context("spawn")
    workers: list[Worker] = []
    ending: list[Worker] = []
    with tempfile.TemporaryDirectory(prefix="unittest ", ignore_cleanup_errors=True) as directory:

        def employ(group: list[list[str]] | None = None) -> None:
            """Gives work to a new process, if there is any."""
            work_left = plan.next(group)
            if work_left is None:
                return
            here, there = context.Pipe()
            output = Path(directory) / str(len(list(Path(directory).iterdir())))
            output.touch()
            process = context.Process(target=work, args=(there, str(output)))
            process.start()
            there.close()
            worker = Worker(process, here, output, 0, *work_left)
            workers.append(worker)
            here.send(worker.unit)

        try:
            for _ in range(jobs):
                employ()
            while workers:
                ready = wait([worker.connection for worker in workers], PATIENCE)
                for worker in workers if not ready else ():
                    seconds = time.monotonic() - worker.begun
                    print(f"[{title(worker.unit)} has been running for {seconds:.0f} s]", flush=True)
                for worker in [worker for worker in workers if worker.connection in ready]:
                    unit = worker.unit
                    try:
                        report = worker.connection.recv()
                    except (EOFError, OSError):
                        workers.remove(worker)
                        worker.process.join()
                        code = worker.process.exitcode
                        report = problem(unit, f"the process ended with exit code {code}")
                        report.ran = len(unit)
                        employ(worker.group)
                    else:
                        if left := plan.next(worker.group):
                            (worker.unit, worker.group), worker.begun = left, time.monotonic()
                            worker.connection.send(worker.unit)
                        else:
                            workers.remove(worker)
                            ending.append(worker)
                            worker.connection.send(None)
                    yield unit, report, worker.printed()
            for worker in ending:
                worker.process.join(2 * ENDING)
                code = worker.process.exitcode
                if code != 0:
                    what = "is not at its end" if code is None else f"ended with exit code {code}"
                    yield worker.unit, problem(worker.unit, f"the process {what} after this test"), worker.printed()
        finally:
            for worker in [*workers, *ending]:
                worker.process.kill()
                worker.process.join()


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Runs the unit tests of a directory in several processes.")
    parser.add_argument("-s", "--start-directory", type=Path, required=True)
    parser.add_argument("-p", "--pattern", default="test*.py", help="the files (default: %(default)s)")
    # Four processes with the tests of the package can take six gigabytes.
    jobs = min(4, os.cpu_count() or 1)
    parser.add_argument("-j", "--jobs", type=int, default=jobs, help="processes (default: %(default)s)")
    parser.add_argument(
        "--slowest", type=int, default=10, metavar="N", help="list the N slowest (default: %(default)s)"
    )
    args = parser.parse_args(argv)
    for stream in (sys.stdout, sys.stderr):
        if isinstance(stream, io.TextIOWrapper):
            stream.reconfigure(errors="backslashreplace")
    begin = time.perf_counter()
    start = str(args.start_directory.resolve())
    tests = list(flat(unittest.TestLoader().discover(start, args.pattern, start)))
    # What stands for a module that cannot be imported or that skips itself is of unittest, and runs here.
    here = [test for test in tests if type(test).__module__.startswith("unittest.")]
    there = [test for test in tests if test not in here]
    reports = [run(unittest.TestSuite([test])) for test in here]
    print("".join(report.lines for report in reports), end="", flush=True)
    times: list[tuple[float, str]] = []
    for unit, report, printed in run_all(Plan(there), max(1, args.jobs)):
        reports.append(report)
        times.append((report.seconds, title(unit)))
        if printed and not printed.endswith("\n"):
            printed += "\n"
        print(report.lines + printed, end="", flush=True)
    if args.slowest:
        print(f"\nSlowest:\n{LINE}")
        for seconds, name in sorted(times, reverse=True)[: args.slowest]:
            print(f"{seconds:8.2f}s  {name}")
    print()
    for report in reports:
        if report.problems:
            print(report.problems)
    ran = sum(report.ran for report in reports)
    counts = sum((report.counts for report in reports), Counter())
    ok = all(report.ok for report in reports)
    details = ", ".join(f"{name}={counts[name]}" for name in COUNTS.values() if counts[name])
    status = ("OK" if ok else "FAILED") if ran or not ok else "NO TESTS RAN"
    print(f"{LINE}\nRan {ran} test{'' if ran == 1 else 's'} in {time.perf_counter() - begin:.3f}s\n")
    print(status + (f" ({details})" if details else ""), flush=True)
    return 1 if not ok else 0 if ran else 5


if __name__ == "__main__":
    raise SystemExit(main())
