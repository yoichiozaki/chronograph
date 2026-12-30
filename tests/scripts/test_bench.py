"""Self-tests of scripts/bench.py, scripts/bench_indexes.py, scripts/bench_interop.py and
scripts/bench_cancellation.py: settings that cannot produce a measured result are refused before anything is
built or run, no two runs share a directory, and a report is made from the files that the run has written."""

from __future__ import annotations

import contextlib
import datetime
import io
import json
import subprocess
import sys
import tempfile
import unittest
from collections.abc import Sequence
from pathlib import Path
from types import ModuleType
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import bench
import bench_cancellation
import bench_indexes
import bench_interop
import bench_library
import bench_python
import bench_report
from _helpers import quiet
from test_bench_indexes import index_doc
from test_bench_python import PythonRun
from test_bench_report import Run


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
            (["--timeout", "0"], "--timeout must be positive"),
            (["--timeout", "nan"], "--timeout must be positive"),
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
            (["--timeout", "0"], "--timeout must be positive"),
            (["--timeout", "-3"], "--timeout must be positive"),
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

    def test_stopped_calls_without_a_time_or_a_graph_are_refused(self) -> None:
        # The library refuses these timeouts, so the report said that every call was done in time.
        for argv, fragment in (
            (["--timeouts", "-1"], "--timeouts: must be finite and not negative, not -1"),
            (["--timeouts", "0.1", "nan"], "--timeouts: must be finite and not negative, not nan"),
            (["--timeouts", "inf"], "--timeouts: must be finite and not negative, not inf"),
            (["--timeouts"], "--timeouts: expected at least one argument"),
            (["--parts", "0.5", "1"], "--parts: must be between 0 and 1, not 1"),
            (["--parts", "0"], "--parts: must be between 0 and 1, not 0"),
            (["--nodes", "0"], "--nodes: must be at least 9, not 0"),
            (["--nodes", "1000", "8"], "--nodes: must be at least 9, not 8"),
            (["--kinds", "cube"], "--kinds: invalid choice: 'cube'"),
        ):
            self.assertRejected(bench_cancellation.main, argv, fragment)

    def test_calls_are_stopped_at_parts_of_their_own_time(self) -> None:
        def measure(call: Any, timeout: float) -> tuple[str, float]:
            took = call()
            return ("stopped", 0.0) if timeout < took else ("done", took)

        calls = [("long", lambda: 1.0), ("short", lambda: 0.001), ("endless", lambda: float("inf"))]
        with (
            mock.patch.object(bench_cancellation, "make_graph"),
            mock.patch.object(bench_cancellation, "algorithm_calls", lambda _: calls),
            mock.patch.object(bench_cancellation, "other_calls", lambda _: []),
            mock.patch.object(bench_cancellation, "measure", measure),
            contextlib.redirect_stderr(io.StringIO()),
        ):
            found = bench_cancellation.run(["path"], [9], [0.05, 0.2], "", [0.1, 0.8], 2.0)
        limits = {name: [m.timeout for m in found if m.name == name] for name, _ in calls}
        self.assertEqual(limits, {"long": [0.05, 0.2, 2.0, 0.1, 0.8], "short": [0.05], "endless": [0.05, 0.2, 2.0]})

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


class Directories(unittest.TestCase):
    def test_runs_of_the_same_second_have_directories_of_their_own(self) -> None:
        second = datetime.datetime(2026, 12, 27, 0, 0, 58, tzinfo=datetime.UTC)
        nothing = subprocess.CompletedProcess([], 0, "", "")
        drivers: list[tuple[ModuleType, list[str], str]] = [
            (bench, ["--profile", "smoke"], "smoke-20261227T000058Z"),
            (bench_indexes, ["--profile", "smoke"], "indexes-smoke-20261227T000058Z"),
            (bench_library, [], "library-smoke-20261227T000058Z"),
            (bench_python, ["--driver"], "python-smoke-20261227T000058Z"),
        ]
        for script, argv, name in drivers:
            with (
                self.subTest(script.__name__),
                tempfile.TemporaryDirectory() as tmp,
                mock.patch.object(script, "ROOT", Path(tmp)),
                mock.patch.object(script._dt, "datetime", mock.Mock(now=mock.Mock(return_value=second))),
                # Nothing is built, and the first process that measures fails.
                mock.patch("subprocess.run", return_value=nothing),
                mock.patch.object(bench, "measure", return_value=(1, 0.0, None, "", "")),
                quiet(),
            ):
                runs = Path(tmp) / "build" / "bench"
                for extra in ([], [], ["--run-id", "mine"], ["--run-id", "mine"]):
                    with contextlib.suppress(FileNotFoundError):  # what the process did not write
                        script.main([*argv, *extra])
                self.assertEqual({path.name for path in runs.iterdir()}, {name, f"{name}-2", "mine"})


class Evidence(unittest.TestCase):
    """The drivers, with processes that have measured the synthetic runs of the other tests."""

    def measure(self, argv: Sequence[str], timeout: float) -> tuple[int, float, int, str, str]:
        """What a process of the Rust harness prints."""
        given = dict(zip(argv[2::2], argv[3::2], strict=True))
        profile, workload, rep = given["--profile"], given["--workload"], int(given.get("--rep", 0))
        if argv[1] == "indexes":
            doc = index_doc(given["--index"], workload, 30, rep)
        else:
            kind, family, method = given["--kind"], given["--family"], given["--method"]
            doc = Run.doc(profile, kind, family, method, rep, given["--verify"], vertices=10, scenarios=3, schema=2)
        return 0, 0.1, 1 << 20, json.dumps(doc), ""

    def run_process(self, argv: Sequence[str], **options: object) -> subprocess.CompletedProcess[str]:
        """The builds do nothing; the processes of the Python benchmark write the plan and print their results."""
        run, printed = PythonRun(), ""
        if "export" in argv:
            Path(argv[-1]).write_bytes(run.plan_bytes)
        elif "--method" in argv:
            printed = json.dumps(run.docs[f"{argv[argv.index('--method') + 1]}-rep0"])
        return subprocess.CompletedProcess(argv, 0, printed, "")

    def test_a_report_refuses_every_file_that_was_changed(self) -> None:
        few = ["--profile", "smoke", "--reps", "2", "--warmup", "1", "--run-id", "run"]
        again: list[tuple[ModuleType, list[str], ModuleType, list[str]]] = [
            (bench, [*few, "--kinds", "sssp", "--workloads", "ring"], bench_report, []),
            (bench_indexes, [*few, "--indexes", "cores", "--workloads", "ring"], bench_indexes, ["--report"]),
            (bench_python, [*few, "--driver", "--nx-limit", "2", "--verify-limit", "1"], bench_python, ["--report"]),
        ]
        for script, argv, reporter, option in again:
            with (
                self.subTest(script.__name__),
                tempfile.TemporaryDirectory() as tmp,
                mock.patch.object(script, "ROOT", Path(tmp)),
                mock.patch.object(bench, "measure", self.measure),
                mock.patch("subprocess.run", self.run_process),
                quiet() as errors,
            ):
                self.assertEqual(script.main(argv), 0, errors.getvalue())
                out = Path(tmp) / "build" / "bench" / "run"
                report = [*option, str(out)]
                self.assertEqual(reporter.main(report), 0, errors.getvalue())
                evidence = [out / "manifest.json", *sorted((out / "raw").iterdir())]
                self.assertGreater(len(evidence), 3)
                for path in evidence:
                    # The same content, so that only the digest can tell.
                    written = path.read_bytes()
                    path.write_bytes(written + b"\n")
                    self.assertEqual(reporter.main(report), 1, path.name)
                    path.write_bytes(written)
                self.assertEqual(reporter.main(report), 0, errors.getvalue())
                (out / "SHA256SUMS").unlink()
                self.assertEqual(reporter.main(report), 1)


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
