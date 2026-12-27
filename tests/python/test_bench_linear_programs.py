"""The benchmark of the linear programs (scripts/bench_linear_programs.py): what it measures, refuses and writes."""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import random
import sys
import tempfile
import unittest
from fractions import Fraction
from pathlib import Path
from typing import Any
from unittest import mock

from chronograph import algorithms

ROOT = Path(__file__).resolve().parents[2]
OLD = '{"flows": "an earlier report"}'


def benchmark() -> Any:
    """The script, loaded from the checkout's scripts directory."""
    name = "chronograph_bench_linear_programs"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / "bench_linear_programs.py")
        assert spec is not None and spec.loader is not None
        sys.modules[name] = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(sys.modules[name])
    return sys.modules[name]


class LinearProgramBenchmark(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.out = Path(directory.name) / "report.json"
        self.out.write_text(OLD, encoding="utf-8")

    def run_main(self, *options: str) -> tuple[object, str]:
        """The exit code of a run that is to replace the report, and what it says."""
        said = io.StringIO()
        with contextlib.redirect_stdout(said), contextlib.redirect_stderr(said):
            try:
                code: object = benchmark().main([*options, "--out", str(self.out)])
            except SystemExit as e:
                code = e.code
        return code, said.getvalue()

    def test_a_run_that_would_measure_nothing_is_refused(self) -> None:
        parts = "argument --parts: must list distinct parts among programs,flows,single,scenarios,agreement, not"
        for options, problem in (
            (["--parts", "scenario"], f"{parts} 'scenario'"),
            (["--parts", ""], f"{parts} ''"),
            (["--parts", "single,"], f"{parts} 'single,'"),
            (["--parts", "single,single"], f"{parts} 'single,single'"),
            (["--agreement", "-1", "--parts", "agreement"], "argument --agreement: must be at least 1, not -1"),
            (["--agreement", "0"], "argument --agreement: must be at least 1, not 0"),
            (["--repeat", "0", "--parts", "single"], "argument --repeat: must be at least 1, not 0"),
            (["--repeat", "three"], "argument --repeat: invalid positive value: 'three'"),
            (["--quick", "--large"], "argument --large: not allowed with argument --quick"),
        ):
            with self.subTest(options):
                code, said = self.run_main(*options)
                self.assertEqual(code, 2)
                self.assertIn(f"error: {problem}", said)
                self.assertNotIn("chronograph 0", said)
                self.assertEqual(self.out.read_text(encoding="utf-8"), OLD)

    def test_only_a_run_with_a_result_replaces_the_report(self) -> None:
        with mock.patch.object(algorithms, "LinearProgram"):
            del algorithms.LinearProgram  # as in the versions before it
            code, said = self.run_main("--parts", "scenarios")
        self.assertEqual((code, said.splitlines()[-1]), (1, "error: nothing was measured"))
        self.assertEqual(self.out.read_text(encoding="utf-8"), OLD)
        with (
            mock.patch.object(algorithms, "maximum_flow_value", return_value=-1),
            self.assertRaises(AssertionError),
        ):
            self.run_main("--parts", "single", "--quick", "--repeat", "1")
        self.assertEqual(self.out.read_text(encoding="utf-8"), OLD)
        self.assertEqual(self.run_main("--parts", "single", "--quick", "--repeat", "1")[0], 0)
        report = json.loads(self.out.read_text(encoding="utf-8"))
        self.assertEqual(list(report), ["version", "python", "machine", "single"])
        self.assertEqual([r["grid"] for r in report["single"]], [20])

    def test_a_bound_is_not_below_what_was_measured(self) -> None:
        # The report said "at most 5.1e-08" of the first one.
        for difference, digits in ((5.139930470132725e-08, "5.2e-8"), (8.563884198303101e-16, "8.6e-16"), (0.0, "0")):
            self.assertEqual(benchmark().bound(difference), f"{digits} times max(1, |optimum|)")
        rng = random.Random(596)
        for _ in range(1000):
            difference = rng.random() * 10.0 ** rng.randint(-18, 0)
            self.assertGreaterEqual(float(benchmark().bound(difference).split()[0]), difference)

    @unittest.skipUnless(importlib.util.find_spec("scipy"), "scipy is not installed")
    def test_the_agreement_has_as_many_programs_as_were_asked_for(self) -> None:
        code, _ = self.run_main("--parts", "agreement", "--agreement", "2")
        self.assertEqual(code, 0)
        agreement = json.loads(self.out.read_text(encoding="utf-8"))["agreement"]
        self.assertEqual((agreement["programs"], sum(agreement["statuses"].values())), (2, 2))

    @unittest.skipUnless(importlib.util.find_spec("scipy"), "scipy is not installed")
    def test_the_difference_is_absolute_for_a_small_optimum_and_relative_for_a_large_one(self) -> None:
        script = benchmark()
        for optimum, theirs, difference in ((Fraction(1, 2), 0.5 + 1e-8, 1e-8), (400, 400 + 4e-6, 1e-8)):
            program = script.Program("one variable", [1], [], [(optimum, None)])
            result = program.exact()
            self.assertEqual(result.objective, optimum)
            self.assertAlmostEqual(program.compare(result, mock.Mock(status=0, fun=theirs)), difference, delta=1e-13)
            self.assertAlmostEqual(program.compare(result, program.highs()()), 0, delta=1e-15)


if __name__ == "__main__":
    unittest.main()
