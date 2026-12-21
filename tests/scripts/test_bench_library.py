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


if __name__ == "__main__":
    unittest.main()
