"""Self-tests of the result checks of scripts/bench_library.py (no timing, no NetworkX needed):
a result may enter the timing study only if it is valid and matches NetworkX."""

from __future__ import annotations

import itertools
import sys
import unittest
from pathlib import Path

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


if __name__ == "__main__":
    unittest.main()
