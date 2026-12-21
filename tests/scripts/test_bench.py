"""Self-tests of the argument checks of scripts/bench.py and scripts/bench_indexes.py: settings
that cannot produce a measured result are refused before anything is built or run."""

from __future__ import annotations

import contextlib
import io
import sys
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import bench
import bench_indexes


class Arguments(unittest.TestCase):
    def assertRejected(self, main: object, argv: list[str], fragment: str) -> None:
        err = io.StringIO()
        # Nothing may be built or launched for a refused configuration.
        never = mock.patch("subprocess.run", side_effect=AssertionError("the run was started"))
        with self.subTest(argv=argv), never, contextlib.redirect_stderr(err), self.assertRaises(SystemExit) as caught:
            main(argv)  # type: ignore[operator]
        self.assertEqual(caught.exception.code, 2)
        self.assertIn(fragment, err.getvalue())

    def test_runs_without_measurements_are_refused(self) -> None:
        for extra, fragment in (
            (["--reps", "0"], "--reps must be at least 1"),
            (["--reps", "-1"], "--reps must be at least 1"),
            (["--warmup", "-1"], "--warmup cannot be negative"),
            (["--scenarios", "0"], "--scenarios must be at least 1"),
            (["--memory-share", "0"], "--memory-share must be in (0, 1]"),
            (["--workloads", ""], "--workloads must list distinct values"),
            (["--workloads", "ring,ring"], "--workloads must list distinct values"),
            (["--kinds", "sssp,flow"], "--kinds must list distinct values"),
            (["--families", ","], "--families must list distinct values"),
        ):
            self.assertRejected(bench.main, ["--profile", "smoke", *extra], fragment)

    def test_index_runs_without_measurements_are_refused(self) -> None:
        for extra, fragment in (
            (["--reps", "0"], "--reps must be at least 1"),
            (["--warmup", "-2"], "--warmup at least 0"),
            (["--scenarios", "0"], "--scenarios must be at least 1"),
            (["--indexes", ""], "--indexes must list distinct values"),
            (["--workloads", "torus"], "--workloads must list distinct values"),
        ):
            self.assertRejected(bench_indexes.main, ["--profile", "smoke", *extra], fragment)


if __name__ == "__main__":
    unittest.main()
