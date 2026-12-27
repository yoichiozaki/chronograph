"""Self-tests of the argument checks of scripts/bench.py, scripts/bench_indexes.py and
scripts/bench_interop.py: settings that cannot produce a measured result are refused before anything
is built or run."""

from __future__ import annotations

import contextlib
import io
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import bench
import bench_indexes
import bench_interop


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
            (["--indexes", "scc,flow", "--workloads", "cfg"], "leave nothing to measure"),
        ):
            self.assertRejected(bench_indexes.main, ["--profile", "smoke", *extra], fragment)

    def test_conversions_without_measurements_are_refused(self) -> None:
        for argv, fragment in (
            (["--reps", "0"], "--reps must be at least 1"),
            (["--edges", "-1"], "--edges and --triples must not be negative"),
            (["--edges", "0", "--triples", "0"], "not both 0"),
            (["--only", "from_csv"], "--only from_csv: no way has this in its name"),
            (["--run-id", "../elsewhere"], "--run-id must be a name without a path"),
        ):
            self.assertRejected(bench_interop.main, argv, fragment)

    def test_a_conversion_with_another_result_ends_the_run(self) -> None:
        ways = {"one": lambda: [1, 2], "another": lambda: [2, 2]}
        case = bench_interop.Case("edges in", 2, ways, lambda found: (len(found), sum(found)))
        with self.assertRaisesRegex(SystemExit, "^edges in: another and one give different results$"):
            bench_interop.measure(case, 1)
        ways["another"] = lambda: [0, 1, 2]
        with self.assertRaisesRegex(SystemExit, "^edges in: another gives 3 rows or triples for 2$"):
            bench_interop.measure(case, 1)
        ways["another"] = lambda: [2, 1]
        times = bench_interop.measure(case, 3)
        self.assertEqual({name: len(ns) for name, ns in times.items()}, {"one": 3, "another": 3})


def pilot(method: str = "A", workload: str = "ring", peak: int = 1_000, per: float = 100.0, requested: int = 100):
    return bench.Pilot("sssp", workload, method, peak, per, requested)


class RetentionPilot(unittest.TestCase):
    """The memory pilot's estimate on stub data: 1,000 bytes of base peak plus 100 bytes per
    retained sibling with the 1.25 margin, under a cap of 2,000 bytes, fits 8 siblings."""

    def test_profile_counts_that_do_not_fit_are_limited(self) -> None:
        self.assertTrue(pilot().estimate(3) <= 2_000 < pilot().estimate(100))
        for requested in (100, 1_000):  # the standard and target defaults
            self.assertEqual(bench.retention_limits([pilot(requested=requested)], 2_000), ({"sssp": 8}, []))

    def test_explicit_smaller_counts_are_honoured(self) -> None:
        self.assertEqual(bench.retention_limits([pilot(requested=5)], 2_000), ({"sssp": None}, []))
        self.assertEqual(bench.retention_limits([pilot(requested=8)], 2_000), ({"sssp": None}, []))

    def test_one_common_limit_for_every_method_and_workload(self) -> None:
        pilots = [pilot("A"), pilot("C", per=10.0), pilot("A", "hub", per=200.0)]
        self.assertEqual(bench.retention_limits(pilots, 2_000), ({"sssp": 4}, []))

    def test_a_base_over_the_cap_refuses_the_run(self) -> None:
        _, refusals = bench.retention_limits([pilot(), pilot("B", peak=3_000)], 2_000)
        self.assertEqual(refusals, ["sssp/ring method B: the base process peaks at 3,000 bytes"])
        _, refusals = bench.retention_limits([pilot(peak=3_000)], 2_000, retain=False)
        self.assertEqual(len(refusals), 1)

    def test_no_room_for_one_sibling_refuses_the_retain_family(self) -> None:
        _, refusals = bench.retention_limits([pilot(peak=1_950)], 2_000)
        self.assertIn("cannot hold one sibling per cohort", refusals[0])
        self.assertEqual(bench.retention_limits([pilot(peak=1_950)], 2_000, retain=False), ({"sssp": None}, []))


class MemoryLimits(unittest.TestCase):
    def test_container_limits_are_read(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.assertEqual(bench.container_limits(root), [])
            (root / "memory.max").write_text("1000000\n")
            (root / "memory.current").write_text("200000\n")
            self.assertEqual(bench.container_limits(root)[0][0], 800_000)
            (root / "memory.max").write_text("max\n")
            self.assertEqual(bench.container_limits(root), [])


if __name__ == "__main__":
    unittest.main()
