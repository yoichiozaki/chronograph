"""The benchmark of the linear programs (scripts/bench_linear_programs.py): what it measures, refuses and writes."""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import math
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
        script = benchmark()
        # The report said "at most 5.1e-08" of the first one.
        for measured, digits in ((5.139930470132725e-08, "5.2e-8"), (8.563884198303101e-16, "8.6e-16"), (0.0, "0")):
            self.assertEqual(script.bound(Fraction(measured)), f"{digits} times max(1, |optimum|)")
        self.assertEqual(script.bound(Fraction(1, 3 * 10**400)), "3.4e-401 times max(1, |optimum|)")
        self.assertEqual((script.above(Fraction(0)), script.above(Fraction(1, 10**400))), (0.0, 5e-324))
        rng = random.Random(596)
        for _ in range(1000):
            difference = Fraction(rng.randrange(1, 10**20), rng.randrange(1, 10**20) * 10 ** rng.randint(0, 20))
            bound, written = Fraction(script.bound(difference).split()[0]), script.above(difference)
            self.assertTrue(difference <= bound < difference + bound / 10, difference)
            self.assertTrue(math.nextafter(written, 0) < difference <= written, difference)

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
            for nothing in (math.nan, math.inf):
                self.assertIsNone(program.compare(result, mock.Mock(status=0, fun=nothing)))

    @unittest.skipUnless(importlib.util.find_spec("scipy"), "scipy is not installed")
    def test_no_rounding_hides_a_difference(self) -> None:
        script = benchmark()
        # With one variable that is fixed at 1, HiGHS gives the float that is next to the optimum.
        for optimum in (Fraction(1, 3), Fraction(-7497, 25), Fraction(2**53 + 1)):
            for maximize in (False, True):
                program = script.Program("a fixed variable", [optimum], [], [(1, 1)], maximize)
                difference = abs(optimum - Fraction(float(optimum))) / max(Fraction(1), abs(optimum))
                self.assertGreater(difference, 0)
                self.assertEqual(program.compare(program.exact(), program.highs()()), difference)
        # Of the first three programs the report said that their optima differ by at most 0.
        largest = Fraction(0)
        for seed in range(3):
            rng = random.Random(seed)
            program = script.mixed_program(rng, rng.choice([8, 30, 120]))
            result, highs = program.exact(), program.highs()()
            if result.objective is not None:
                theirs = Fraction(float(highs.fun)) * (-1 if program.maximize else 1)
                largest = max(largest, abs(result.objective - theirs) / max(1, abs(result.objective)))
        self.assertGreater(largest, 0)
        code, said = self.run_main("--parts", "agreement", "--agreement", "3")
        self.assertEqual(code, 0)
        written = json.loads(self.out.read_text(encoding="utf-8"))["agreement"]["difference"]
        self.assertTrue(math.nextafter(written, 0) < largest <= written, written)
        self.assertIn(f"differ by at most {script.bound(largest)}. ", said)


if __name__ == "__main__":
    unittest.main()
