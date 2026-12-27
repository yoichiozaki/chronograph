"""Self-tests of the result checks of scripts/bench_library.py (no timing, no NetworkX needed):
a result may enter the timing study only if it is valid and matches NetworkX, and a run is reported
only if both of its processes measured everything that was selected."""

from __future__ import annotations

import contextlib
import copy
import io
import itertools
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import bench_library

NAN, INF = float("nan"), float("inf")


class Scores(unittest.TestCase):
    def test_non_finite_scores_never_match(self) -> None:
        check = bench_library.close(1e-9)
        reference = {"a": 1.0, "b": 1.0}
        for bad in (NAN, INF, -INF):
            for key in ("a", "b"):
                broken = dict(reference, **{key: bad})
                # Either key order, either side.
                for ours in (broken, dict(reversed(list(broken.items())))):
                    for left, right in ((ours, reference), (reference, ours)):
                        with self.subTest(bad=bad, key=key, left=left), self.assertRaises(bench_library.Mismatch):
                            check(left, right)
        with self.assertRaises(bench_library.Mismatch):
            check({"a": NAN}, {"a": NAN})

    def test_non_numeric_scores_never_match(self) -> None:
        check = bench_library.close(1e-9)
        for bad in (None, "1.0", True):
            with self.subTest(bad=bad), self.assertRaises(bench_library.Mismatch):
                check({"a": bad, "b": 1.0}, {"a": 1.0, "b": 1.0})

    def test_finite_differences_get_the_right_verdict(self) -> None:
        check = bench_library.close(1e-9)
        self.assertEqual(check({"a": 0.5, "b": 1}, {"a": 0.5 + 5e-10, "b": 1.0}), "max abs diff 5.0e-10")
        for a, b in itertools.permutations(({"a": 0.5, "b": 1.0}, {"a": 0.5 + 2e-9, "b": 1.0})):
            with self.assertRaises(bench_library.Mismatch):
                check(a, b)
        self.assertEqual(check({}, {}), "max abs diff 0.0e+00")

    def test_key_sets_must_agree(self) -> None:
        with self.assertRaises(bench_library.Mismatch):
            bench_library.close(1e-9)({"a": 1.0}, {"a": 1.0, "b": 1.0})

    def test_tolerance_must_be_finite(self) -> None:
        for tol in (NAN, INF, -1.0):
            with self.subTest(tol=tol), self.assertRaises(ValueError):
                bench_library.close(tol)


Mismatch = bench_library.Mismatch


class Structures(unittest.TestCase):
    """Structural results must be feasible on the graph before their scores are compared; valid
    alternatives of equal optimal weight pass."""

    def test_topological_orders_are_permutations_with_forward_edges(self) -> None:
        order = bench_library.topological_order
        self.assertEqual(order(["a", "b", "c"], "abc", [("a", "c"), ("b", "c")]), "valid order (orders differ)")
        order(["b", "a", "c"], "abc", [("a", "c"), ("b", "c")])
        for bad in (["a", "a", "b"], ["b", "a"], ["a"], ["a", "b", "x"], []):
            with self.subTest(bad=bad), self.assertRaises(Mismatch):
                order(bad, "ab", [("a", "b")])

    def test_spanning_forests_use_graph_edges_once_and_span_every_component(self) -> None:
        triangle = [("a", "b", 1), ("b", "c", 1), ("a", "c", 1)]
        forest = bench_library.spanning_forest
        for alternative in ([("a", "b", 1), ("b", "c", 1)], [("c", "a", 1), ("b", "a", 1)]):
            self.assertEqual(forest(alternative, "abc", triangle), 2)
        two_parts = [("a", "b", 3), ("c", "d", 4)]
        self.assertEqual(forest([("d", "c", 4), ("a", "b", 3)], "abcd", two_parts), 7)
        for bad in (
            [("a", "b", 1), ("a", "b", 1)],  # repeated edge, c not spanned
            [("a", "b", 1), ("b", "a", 1)],
            [("a", "b", 1)],  # does not span c
            [("a", "b", 1), ("b", "c", 1), ("a", "c", 1)],  # cycle
            [("a", "b", 1), ("b", "c", 0)],  # wrong weight
            [("a", "b", 1), ("b", "d", 1)],  # not an edge
        ):
            with self.subTest(bad=bad), self.assertRaises(Mismatch):
                forest(bad, "abc", triangle)
        with self.assertRaises(Mismatch):
            forest([("a", "b", 3)], "abcd", two_parts)

    def test_matchings_are_disjoint_graph_edges(self) -> None:
        square = bench_library.edge_weights([("a", "b", 1), ("a", "c", 1), ("c", "d", 1), ("b", "d", 1)])
        total = bench_library.matching_total
        self.assertEqual(total([("a", "b"), ("d", "c")], square, "x"), 2)
        self.assertEqual(total({("a", "c"), ("b", "d")}, square, "x"), 2)
        for bad in ([("a", "b"), ("a", "c")], [("a", "d")], [("a", "a")], [("a", "b"), ("b", "a")]):
            with self.subTest(bad=bad), self.assertRaises(Mismatch):
                total(bad, square, "x")

    def test_groups_keep_their_multiplicity(self) -> None:
        same = bench_library.same_groups
        self.assertEqual(same([["a", "b"], ["b", "c"]], [{"c", "b"}, {"b", "a"}]), "equal (2 groups)")
        for ours, theirs in (
            ([["a"], ["a"], ["b"]], [["a"], ["b"]]),
            ([["a"], ["b"]], [["a"], ["a"], ["b"]]),
            ([["a", "a"], ["b"]], [["a"], ["b"]]),
            ([["a", "b"]], [["a"], ["b"]]),
        ):
            with self.subTest(ours=ours, theirs=theirs), self.assertRaises(Mismatch):
                same(ours, theirs)


def results(*names: str, single: bool = False, reps: int = 2) -> dict[str, Any]:
    """What a process of the benchmark writes for the cases `names`."""
    rows = []
    for name in names:
        row: dict[str, Any] = {"name": name, "graph": "ba", "parallel": False, "digest": f"digest of {name}"}
        row |= {"ours_ns": [1_000_000] * reps}
        rows.append(row if single else {**row, "check": "equal", "theirs_ns": [2_000_000] * reps})
    versions = {"python": "3.13.0", "chronograph": "0.5.0", "networkx": "3.7", "numpy": None, "scipy": None}
    return {
        "env": {**versions, "chronograph_native": "a" * 64, "threads_var": "1" if single else None},
        "profile": "smoke",
        "seed": 20261221,
        "reps": reps,
        "graphs": {"ba": {"n": 2000, "m": 7984, "content": "b" * 64}, "grid": {"n": 900, "m": 1740, "content": ""}},
        "selection": list(names),
        "cases": rows,
        "view_build": {"graph": "ba", "cold_ms": 1.0, "warm_ms": 0.1},
    }


class Runs(unittest.TestCase):
    """The driver and `--report`, with files in place of the two processes' work."""

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        for patcher in (
            mock.patch.object(bench_library, "ROOT", Path(tmp.name)),
            # Only for the script: `platform` starts processes of its own on some systems.
            mock.patch.object(bench_library, "subprocess", mock.Mock(run=self.process)),
            mock.patch.object(bench_library, "git_commit", return_value="0" * 40),
        ):
            patcher.start()
            self.addCleanup(patcher.stop)
        self.out = Path(tmp.name) / "build" / "bench" / "run"
        self.docs = {"default": results("a", "b"), "single": results("a", "b", single=True)}

    def process(self, argv: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
        path = Path(argv[argv.index("--out") + 1])
        path.write_text(json.dumps(self.docs[path.stem]), encoding="utf-8")
        return subprocess.CompletedProcess(argv, 0)

    def run_main(self, *argv: str) -> tuple[int, str]:
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()) as err:
            code = bench_library.main(list(argv))
        return code, err.getvalue()

    def test_a_complete_run_is_reported(self) -> None:
        self.assertEqual(self.run_main("--run-id", "run", "--only", "a,b")[0], 0)
        self.assertIn("(identical results)", (self.out / "summary.md").read_text(encoding="utf-8"))
        # One case is a run too, and runs of older versions, which recorded less, are reported again.
        self.docs = {"default": results("a"), "single": results("a", single=True)}
        self.assertEqual(self.run_main("--run-id", "run")[0], 0)
        doc = json.loads((self.out / "results.json").read_text(encoding="utf-8"))
        for process in ("default", "single"):
            del doc[process]["selection"], doc[process]["profile"], doc[process]["seed"]
            del doc[process]["env"]["chronograph_native"], doc[process]["graphs"]["ba"]["content"]
            (self.out / f"{process}.json").write_text(json.dumps(doc[process]), encoding="utf-8")
        del doc["meta"]["sums"]
        (self.out / "results.json").write_text(json.dumps(doc), encoding="utf-8")
        (self.out / "SHA256SUMS").unlink()
        code, errors = self.run_main("--report", str(self.out))
        self.assertEqual(code, 0)
        self.assertIn("has no SHA256SUMS, so nobody can tell whether its files were changed", errors)
        # What each process of theirs wrote is in a file of its own.
        doc["default"]["view_build"]["cold_ms"] = 0.5
        (self.out / "results.json").write_text(json.dumps(doc), encoding="utf-8")
        code, errors = self.run_main("--report", str(self.out))
        self.assertEqual(code, 1)
        self.assertIn("results.json does not have the results of default.json", errors)

    def test_a_report_is_made_from_what_the_run_wrote(self) -> None:
        self.assertEqual(self.run_main("--run-id", "run")[0], 0)
        self.assertEqual(self.run_main("--report", str(self.out))[0], 0)
        results, sums = self.out / "results.json", self.out / "SHA256SUMS"
        kept = {path: path.read_bytes() for path in (results, sums, self.out / "summary.md")}

        def refused(reason: str) -> None:
            code, errors = self.run_main("--report", str(self.out))
            self.assertEqual(code, 1)
            self.assertIn(reason, errors)
            self.assertEqual((self.out / "summary.md").read_bytes(), kept[self.out / "summary.md"])

        # All of these are possible, so nothing but the digest can tell.
        for old, new in (
            ("1000000", "1000001"),
            ('"equal"', '"equal weight (3)"'),
            ("0" * 40, "1" * 40),
            ("0.1", "0.2"),
        ):
            with self.subTest(new):
                changed = kept[results].decode().replace(old, new, 1).encode()
                self.assertNotEqual(changed, kept[results])
                results.write_bytes(changed)
                refused("results.json is not as the run wrote it")
        results.write_bytes(kept[results])
        sums.write_bytes(b"")
        refused("results.json is not as the run wrote it")
        sums.unlink()
        refused("SHA256SUMS is missing")

    def test_incomplete_and_unequal_results_are_not_reported(self) -> None:
        self.assertEqual(self.run_main("--run-id", "run")[0], 0)
        before = {name: (self.out / name).read_bytes() for name in ("results.json", "summary.md")}
        complete = self.docs

        def broken(process: str, change: Any) -> dict[str, Any]:
            docs = copy.deepcopy(complete)
            change(docs[process])
            return docs

        empty = {process: {**doc, "cases": [], "selection": []} for process, doc in complete.items()}
        many, one = "CHRONOGRAPH_NUM_THREADS=None, not 1", "CHRONOGRAPH_NUM_THREADS=1, not None"
        no_view, no_time = "did not time the adjacency view of the graph ba", "no positive times of the adjacency view"
        for name, docs, reason in (
            ("nothing measured", empty, "measured no case"),
            ("no rows of one process", broken("single", lambda d: d["cases"].clear()), "measured no case"),
            ("one row less", broken("single", lambda d: d["cases"].pop()), "measured by one process only: ['b']"),
            ("fewer than selected", broken("default", lambda d: d["cases"].pop()), "of the selected ['a', 'b']"),
            ("a case twice", broken("default", lambda d: d["cases"].append(d["cases"][0])), "a case twice"),
            ("another result", broken("single", lambda d: d["cases"][1].update(digest="x")), "thread count: ['b']"),
            ("no result", broken("single", lambda d: d["cases"][1].pop("digest")), "thread count: ['b']"),
            ("a repetition less", broken("default", lambda d: d["cases"][0]["theirs_ns"].pop()), "a: theirs_ns of"),
            ("a repetition less", broken("single", lambda d: d["cases"][0]["ours_ns"].pop()), "a: ours_ns of"),
            ("no time", broken("default", lambda d: d["cases"][0].update(ours_ns=[0, 1])), "not 2 positive times"),
            ("not compared", broken("default", lambda d: d["cases"][0].pop("check")), "not compared with NetworkX"),
            ("no repetitions", {"default": results("a", reps=0), "single": results("a", single=True, reps=0)}, "not 0"),
            ("other graphs", broken("single", lambda d: d["graphs"]["ba"].update(m=1)), "other graphs"),
            (
                "graphs of another seed",
                broken("single", lambda d: d["graphs"]["ba"].update(content="")),
                "other graphs",
            ),
            ("the default run twice", {**complete, "single": complete["default"]}, many),
            ("the one-thread run twice", {**complete, "default": complete["single"]}, one),
            ("exchanged", {"default": complete["single"], "single": complete["default"]}, many),
            ("two threads", broken("single", lambda d: d["env"].update(threads_var="2")), "THREADS=2, not 1"),
            ("limited threads", broken("default", lambda d: d["env"].update(threads_var="4")), "THREADS=4, not None"),
            (
                "another build",
                broken("single", lambda d: d["env"].update(chronograph_native="")),
                "['chronograph_native']",
            ),
            (
                "another Python",
                broken("default", lambda d: d["env"].update(python="3.11.9")),
                "environments: ['python']",
            ),
            (
                "another graph",
                broken("single", lambda d: d["cases"][0].update(graph="grid")),
                "different graphs: ['a']",
            ),
            ("no graph", broken("default", lambda d: d["cases"][1].update(graph="x")), "does not describe its graph x"),
            (
                "another profile",
                broken("single", lambda d: d.update(profile="standard")),
                "profile standard, not smoke",
            ),
            ("another seed", broken("default", lambda d: d.update(seed=1)), "seed 1, not 20261221"),
            ("an impossible graph", broken("single", lambda d: d["graphs"]["grid"].update(m=-1)), "the graph grid as"),
            ("a view of another graph", broken("default", lambda d: d["view_build"].update(graph="grid")), no_view),
            ("no view", broken("single", lambda d: d.pop("view_build")), no_view),
            ("less than no time", broken("default", lambda d: d["view_build"].update(cold_ms=-7)), no_time),
            ("a view in no time", broken("single", lambda d: d["view_build"].update(warm_ms=0)), no_time),
            ("a view without a time", broken("default", lambda d: d["view_build"].update(warm_ms=NAN)), no_time),
        ):
            with self.subTest(name):
                self.docs = docs
                code, errors = self.run_main("--run-id", "run")
                self.assertEqual(code, 1)
                self.assertIn(reason, errors)
                # The report of the earlier run stays as it was.
                self.assertEqual({name: (self.out / name).read_bytes() for name in before}, before)
                # `--report` applies the same rules to files that were changed or cut later.
                results_file = {**json.loads(before["results.json"]), **docs}
                (self.out / "results.json").write_text(json.dumps(results_file), encoding="utf-8")
                code, errors = self.run_main("--report", str(self.out))
                self.assertEqual(code, 1)
                self.assertIn(reason, errors)
                self.assertEqual((self.out / "summary.md").read_bytes(), before["summary.md"])
                (self.out / "results.json").write_bytes(before["results.json"])
                # The files of the processes are those of the refused run now, and the report does not need them.
                self.assertEqual(self.run_main("--report", str(self.out))[0], 0)

    def test_every_part_of_a_selection_must_name_a_case(self) -> None:
        def nothing() -> None: ...

        cases = [bench_library.Case(name, "ba", nothing, nothing, bench_library.equal) for name in ("PageRank", "BFS")]
        select = bench_library.select
        self.assertEqual(select(cases, None), cases)
        self.assertEqual([case.name for case in select(cases, "Rank")], ["PageRank"])
        self.assertEqual([case.name for case in select(cases, "BFS, Page")], ["PageRank", "BFS"])
        for only in ("no-such-algorithm", "PageRank,bfs", "", "BFS,", ","):
            with self.subTest(only=only), self.assertRaisesRegex(SystemExit, "(?s)no case has .*PageRank\n  BFS"):
                select(cases, only)

    def test_a_repetition_is_needed(self) -> None:
        for reps in ("0", "-1"):
            with self.subTest(reps=reps), self.assertRaises(SystemExit) as caught:
                self.run_main("--run-id", "run", "--reps", reps)
            self.assertEqual(caught.exception.code, 2)
        self.assertFalse(self.out.exists())


if __name__ == "__main__":
    unittest.main()
