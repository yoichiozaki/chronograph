"""Self-tests of scripts/bench_alternatives.py (no other tool needed, no timing): a run fails if two ways give
different answers, if Chronograph gets a merge wrong, and if there is nothing of Chronograph to measure."""

from __future__ import annotations

import contextlib
import io
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import bench_alternatives
from bench_alternatives import CHRONOGRAPH


class Answers(unittest.TestCase):
    def run_with(self, results: list[tuple[str, tuple[str, ...], Any]], *args: str) -> tuple[int, str]:
        """Runs ways of the job that give these answers, or for merges these outcomes."""
        job = args[args.index("--jobs") + 1]
        ways = [
            bench_alternatives.Way(job, label, needs, lambda size, i=i: ({}, {}))
            for i, (label, needs, _) in enumerate(results)
        ]
        given = {way: result for way, (_, _, result) in zip(ways, results, strict=True)}

        def measure(way: bench_alternatives.Way, size: str) -> dict[str, Any]:
            if job == "merges":
                return {"answer": None, "measures": given[way]}
            return {"answer": given[way], "measures": {"time, ms": 1.0}}

        out = io.StringIO()
        with (
            tempfile.TemporaryDirectory() as root,
            mock.patch.multiple(bench_alternatives, WAYS=ways, ROOT=Path(root), measure=measure),
            contextlib.redirect_stdout(io.StringIO()),
            contextlib.redirect_stderr(out),
        ):
            code = bench_alternatives.main(list(args))
            self.assertEqual(code == 0, Path(root, "build").exists())
        return code, out.getvalue()

    def setUp(self) -> None:
        patcher = mock.patch.object(bench_alternatives, "installed", lambda tool: None if tool == "absent" else "1")
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_ways_that_disagree_fail_the_run(self) -> None:
        ours = [{"5": 120, "19": None}, {}]
        for theirs, code in (
            ([{"19": None, "5": 120.0000001}, {}], 0),
            ([{"5": 120}, {}], 1),
            ([{"5": 120, "19": None, "7": 1}, {}], 1),
            ([{"5": 120, "19": 3}, {}], 1),
            ([{"5": 120, "19": None}], 1),
        ):
            with self.subTest(theirs=theirs):
                results = [("**Chronograph**", (CHRONOGRAPH,), ours), ("other", ("other",), theirs)]
                self.assertEqual(self.run_with(results, "--jobs", "scenarios")[0], code)

    def test_each_task_is_compared_with_the_first_way_that_has_it(self) -> None:
        results: list[tuple[str, tuple[str, ...], Any]] = [
            ("**Chronograph**: a graph", (CHRONOGRAPH,), {"distance": 3}),
            ("**Chronograph**: a query", (CHRONOGRAPH,), {"persons": 80}),
            ("graphs", ("a",), {"distance": 3}),
            ("queries", ("b",), {"persons": 80}),
        ]
        self.assertEqual(self.run_with(results, "--jobs", "stop"), (0, ""))
        results[3] = ("queries", ("b",), {"persons": 79})
        code, errors = self.run_with(results, "--jobs", "stop")
        self.assertEqual(code, 1)
        self.assertIn("persons", errors)

    def test_only_others_may_get_a_merge_wrong(self) -> None:
        right, wrong = {"a": "right", "b": "reported"}, {"a": "right", "b": "**wrong**"}
        for ours, theirs, code in ((right, wrong, 0), (wrong, right, 1), ({"a": "refused"}, right, 1)):
            with self.subTest(ours=ours):
                results = [("**Chronograph**", (CHRONOGRAPH,), ours), ("other", ("other",), theirs)]
                self.assertEqual(self.run_with(results, "--jobs", "merges")[0], code)

    def test_nothing_of_chronograph_is_no_success(self) -> None:
        results: list[tuple[str, tuple[str, ...], Any]] = [
            ("**Chronograph**", (CHRONOGRAPH,), [1]),
            ("other", ("absent",), [1]),
        ]
        self.assertEqual(self.run_with(results, "--jobs", "rdf")[0], 0)
        self.assertEqual(self.run_with(results, "--jobs", "rdf", "--require")[0], 1)
        with mock.patch.object(bench_alternatives, "installed", lambda tool: None if tool == CHRONOGRAPH else "1"):
            self.assertEqual(self.run_with(results, "--jobs", "rdf")[0], 1)
        with self.assertRaises(SystemExit):
            self.run_with(results, "--jobs", "rdf", "--runs", "0")


if __name__ == "__main__":
    unittest.main()
