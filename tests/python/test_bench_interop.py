"""The benchmark of the conversions (scripts/bench_interop.py): what its runs make, call and report."""

from __future__ import annotations

import contextlib
import datetime
import importlib.util
import io
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from collections.abc import Callable
from pathlib import Path
from types import ModuleType
from typing import Any
from unittest import mock

import chronograph as cg
from _modules import replaced_modules
from chronograph import rdf

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
REQUIRE_ARROW = os.environ.get("CHRONOGRAPH_REQUIRE_ARROW") == "1"

IMPORTS = ["edges in", "edges in, 3 attributes", "parallel edges in, 3 attributes"]
EXPORTS = ["edges out", "edges out, 3 attributes"]


def benchmark() -> Any:
    """The script, loaded from the checkout's scripts directory."""
    name = "chronograph_bench_interop"
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, ROOT / "scripts" / "bench_interop.py")
        assert spec is not None and spec.loader is not None
        sys.modules[name] = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(sys.modules[name])
    return sys.modules[name]


@unittest.skipUnless(importlib.util.find_spec("pyarrow") or REQUIRE_ARROW, "pyarrow is not installed")
@unittest.skipUnless(importlib.util.find_spec("rdflib"), "rdflib is not installed")
class InteropBenchmark(unittest.TestCase):
    def report(self, *options: str) -> Any:
        """What a run with these options writes to results.json."""
        script = benchmark()
        with (
            tempfile.TemporaryDirectory() as directory,
            mock.patch.object(script, "ROOT", Path(directory)),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            self.assertEqual(script.main([*options, "--reps", "1", "--run-id", "run"]), 0)
            path = Path(directory) / "build" / "bench" / "run" / "results.json"
            return json.loads(path.read_text(encoding="utf-8"))

    def test_the_report_has_the_sizes_of_what_was_converted(self) -> None:
        sizes: dict[str, set[int]] = {}

        def noting(module: ModuleType, name: str, size: Callable[[Any], int]) -> Any:
            """Patches a function of the package to note the size of its argument."""
            function = getattr(module, name)

            def noted(data: Any, **options: Any) -> Any:
                sizes.setdefault(name, set()).add(size(data))
                return function(data, **options)

            return mock.patch.object(module, name, noted)

        def edges(snapshot: cg.Snapshot) -> int:
            return snapshot.edge_count

        # Few edges, which leave no room for them all between a tenth as many nodes, and numbers of
        # triples where the last one is not to be a pair (32 and 33 were, with the seed of the script).
        for rows, triples in ((1, 1), (10, 4), (40, 32), (101, 33)):
            sizes.clear()
            with (
                self.subTest(edges=rows, triples=triples),
                noting(cg, "from_arrow", lambda table: int(table.num_rows)),
                noting(cg, "from_edges", len),
                noting(cg, "to_arrow", edges),
                noting(rdf, "from_rdflib", len),
                noting(rdf, "to_rdflib", lambda snapshot: snapshot.parallel_edge_count),
            ):
                report = self.report("--edges", str(rows), "--triples", str(triples))
                tables, graphs = [*IMPORTS, *EXPORTS], ["triples in", "triples out"]
                self.assertEqual(report["sizes"], {**dict.fromkeys(tables, rows), **dict.fromkeys(graphs, triples)})
                self.assertEqual(list(report["ns"]), [*tables, *graphs])
                expected = {name: {rows} for name in ("from_arrow", "from_edges", "to_arrow")}
                self.assertEqual(sizes, {**expected, "from_rdflib": {triples}, "to_rdflib": {triples}})
                self.assertEqual(set(report["versions"]), {"chronograph-vg", "pyarrow", "rdflib"})

    def test_the_report_counts_the_triples_with_blank_nodes(self) -> None:
        script = benchmark()
        made: list[Any] = []

        def noted(triples: int, make: Callable[[int], Any] = script.triple_graph) -> Any:
            made.append(make(triples))
            return made[-1]

        with mock.patch.object(script, "triple_graph", noted):
            report = self.report("--edges", "1", "--triples", "2000")
        # In N-Triples, which has a line per triple, a blank node is all that begins with "_:".
        lines = [line for line in made[0].serialize(format="nt").splitlines() if re.search(r"(^| )_:", line)]
        nodes = {name for line in lines for name in re.findall(r"_:\w+", line)}
        self.assertEqual(len(lines), 2 * len(nodes))
        self.assertEqual(report["triples_with_blank_nodes"], dict.fromkeys(["triples in", "triples out"], len(lines)))
        # Two of eleven, not a tenth, as the guide said.
        self.assertAlmostEqual(len(lines) / 2000, 2 / 11, delta=0.03)

    def test_tables_that_are_called_equal_are_equal(self) -> None:
        import pyarrow as pa

        script = benchmark()
        for case in script.edge_cases(8, script.TABLES_OUT):
            made = [way() for way in case.ways.values()]
            table = made[0]
            self.assertEqual((len(made), table.num_rows), (2, 8))
            self.assertTrue(table.equals(made[1], check_metadata=True), made[1].schema)
            weights = table.schema.get_field_index("weight")
            for change, other in {
                "another type": table.set_column(weights, "weight", table["weight"].cast(pa.int64())),
                "another order of the columns": table.select(table.column_names[::-1]),
                "a column more": table.append_column("more", pa.array(range(8))),
                "a column less": table.drop_columns(table.column_names[-1]),
                "another name": table.rename_columns([*table.column_names[:-1], "other"]),
                "another order of the rows": table.take(pa.array([1, 0, *range(2, 8)])),
                "another value": table.set_column(weights, "weight", pa.array([0] * 8, pa.uint64())),
            }.items():
                with self.subTest(case.name, change=change):
                    changed = script.Case(
                        case.name, 8, {"one": lambda t=table: t, "two": lambda t=other: t}, case.result
                    )
                    with self.assertRaisesRegex(SystemExit, f"^{case.name}: two and one give different results$"):
                        script.measure(changed, 1)

    def test_runs_of_the_same_second_have_directories_of_their_own(self) -> None:
        script = benchmark()
        now = mock.Mock(now=mock.Mock(return_value=datetime.datetime(2026, 12, 27, 0, 0, 58)))
        with (
            tempfile.TemporaryDirectory() as directory,
            mock.patch.object(script, "ROOT", Path(directory)),
            mock.patch.object(script._dt, "datetime", now),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            for _ in range(2):
                self.assertEqual(script.main(["--edges", "1", "--triples", "0", "--reps", "1"]), 0)
            runs = [path.parent.name for path in Path(directory).glob("build/bench/*/results.json")]
        self.assertEqual(sorted(runs), ["interop-20261227-000058", "interop-20261227-000058-2"])

    def test_a_run_needs_only_what_the_chosen_ways_use(self) -> None:
        # Like the wheels of older commits, which had none of these functions.
        with contextlib.ExitStack() as stack:
            for module, name in ((cg, "from_arrow"), (cg, "to_arrow"), (rdf, "from_rdflib"), (rdf, "to_rdflib")):
                stack.enter_context(mock.patch.object(module, name))
                delattr(module, name)
            for only, missing, cases in (
                ("from_edges", "rdflib", IMPORTS),
                ("rows of `edges()`", "rdflib", EXPORTS),
                ("rdf.parse", "pyarrow", ["triples in"]),
                ("rdf.serialize", "pyarrow", ["triples out"]),
            ):
                with self.subTest(only=only), replaced_modules({missing: None}):  # importing it fails
                    report = self.report("--only", only, "--edges", "10", "--triples", "10")
                    self.assertEqual(report["sizes"], dict.fromkeys(cases, 10))
                    self.assertEqual(list(report["ns"]), cases)
                    self.assertTrue(all(only in way for ways in report["ns"].values() for way in ways))
                    self.assertNotIn(missing, report["versions"])

    def test_a_package_is_missing_for_a_moment_only(self) -> None:
        # In a process of its own, where nothing is imported yet. NumPy, which PyArrow uses, cannot be loaded twice: a
        # test that ran after one of these could not import SciPy.
        code = (
            "import sys\nsys.path.insert(0, sys.argv[1])\nfrom _modules import replaced_modules\n"
            "with replaced_modules({'rdflib': None, 'made_up': sys}):\n"
            "    import made_up, numpy, pyarrow\n"
            "    try:\n        import rdflib\n    except ImportError as e:\n        print(e)\n"
            "import numpy as again, rdflib\n"
            "print(made_up is sys, again is numpy, 'made_up' in sys.modules)\n"
        )
        run = subprocess.run([sys.executable, "-I", "-c", code, str(HERE)], capture_output=True, text=True, check=False)
        self.assertEqual(run.stderr, "")
        expected = "import of rdflib halted; None in sys.modules\nTrue True False\n"
        self.assertEqual(run.stdout, expected)

    def test_no_test_restores_the_modules_as_a_whole(self) -> None:
        for file in HERE.parent.rglob("*.py"):
            if file.name != "_modules.py":  # which says why
                self.assertNotRegex(file.read_text(encoding="utf-8"), r"patch\.dict\(\s*[\"']?sys\.modules", file.name)


if __name__ == "__main__":
    unittest.main()
