"""The benchmark of the conversions (scripts/bench_interop.py): what its runs make, call and report."""

from __future__ import annotations

import contextlib
import importlib.util
import io
import json
import os
import sys
import tempfile
import unittest
from collections.abc import Callable
from pathlib import Path
from types import ModuleType
from typing import Any
from unittest import mock

import chronograph as cg
from chronograph import rdf

ROOT = Path(__file__).resolve().parents[2]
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
                with self.subTest(only=only), mock.patch.dict(sys.modules, {missing: None}):  # importing it fails
                    report = self.report("--only", only, "--edges", "10", "--triples", "10")
                    self.assertEqual(report["sizes"], dict.fromkeys(cases, 10))
                    self.assertEqual(list(report["ns"]), cases)
                    self.assertTrue(all(only in way for ways in report["ns"].values() for way in ways))
                    self.assertNotIn(missing, report["versions"])


if __name__ == "__main__":
    unittest.main()
