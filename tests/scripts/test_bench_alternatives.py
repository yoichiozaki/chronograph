"""Self-tests of the alternatives and stream benchmarks (no other tool needed, no timing): a run fails if two ways give
different answers, if Chronograph gets a merge wrong, and if there is nothing of Chronograph to measure."""

from __future__ import annotations

import sys
import tempfile
import unittest
from collections import Counter
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import bench_alternatives
import bench_stream
import verify
from _helpers import run_script, temporary_directory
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

        with (
            tempfile.TemporaryDirectory() as root,
            mock.patch.multiple(bench_alternatives, WAYS=ways, ROOT=Path(root), measure=measure),
        ):
            code, errors = run_script(bench_alternatives.main, *args)
            self.assertEqual(code == 0, Path(root, "build").exists())
        return code, errors

    def setUp(self) -> None:
        patcher = mock.patch.object(bench_alternatives, "installed", lambda tool: None if tool == "absent" else "1")
        self.enterContext(patcher)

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


class Stream(unittest.TestCase):
    def test_replay_continues_from_the_previous_window_without_no_ops(self) -> None:
        size = bench_alternatives.SIZES["small"]
        arcs = dict(bench_alternatives.network(size))
        changes, replay = bench_stream.windows(size), bench_stream.windows(size)
        for _ in range(3):
            edits = next(changes)
            self.assertEqual(edits, next(replay))
            counts: Counter[str] = Counter()
            for kind, u, v, weight in edits:
                if kind == "add":
                    self.assertNotIn((u, v), arcs)
                elif kind == "remove":
                    del arcs[u, v]
                else:
                    self.assertNotEqual(arcs[u, v], weight)
                    kind = "increase" if arcs[u, v] < weight else "decrease"
                if kind != "remove":
                    arcs[u, v] = weight
                counts[kind] += 1
            self.assertEqual(counts, dict.fromkeys(("add", "remove", "increase", "decrease"), size.events // 4))

    def test_both_probes_and_reachability_must_agree(self) -> None:
        expected = {"n0": 0, "n1": 3}
        sample = bench_stream.Sample()
        replies = {policy: bench_stream.Reply(sample, [None, 3], expected) for policy in bench_stream.POLICIES}
        bench_stream.check(1, replies, expected)
        for other, distances in (([0, 3], expected), ([3], expected), ([None, 3], {"n0": 0})):
            with self.subTest(other=other, distances=distances), self.assertRaises(ValueError):
                replies["dynamic"] = bench_stream.Reply(sample, other, distances)
                bench_stream.check(1, replies, expected)

    def test_p99_counts_individual_changes_across_windows(self) -> None:
        times = Counter({5: 99, 500: 1})
        self.assertEqual(bench_stream.percentile(times, 99), 5)
        times.update({7: 98, 200: 2})
        self.assertEqual(bench_stream.percentile(times, 99), 200)

    def test_the_table_needs_the_original_measurements(self) -> None:
        out = temporary_directory(self)
        args = ("--update-docs", str(out))
        files = [out / name for name in ("manifest.json", "windows.jsonl", "summary.md")]
        for path in files:
            path.write_bytes(b"{}\n")
        verify.write_sums(out, files)
        with mock.patch.object(bench_stream.bench_report, "update_doc_section") as update:
            for path in files:
                with self.subTest(path.name):
                    path.write_bytes(b"{}\n\n")
                    with self.assertRaises(SystemExit):
                        run_script(bench_stream.main, *args)
                    path.unlink()
                    with self.assertRaises(SystemExit):
                        run_script(bench_stream.main, *args)
                    path.write_bytes(b"{}\n")
            update.assert_not_called()
            self.assertEqual(run_script(bench_stream.main, *args), (0, ""))
            update.assert_called_once_with("stream", "{}\n")


if __name__ == "__main__":
    unittest.main()
