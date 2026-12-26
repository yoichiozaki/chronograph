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
from pathlib import Path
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
                    self.assertEqual(list(report["ns"]), cases)
                    self.assertTrue(all(only in way for ways in report["ns"].values() for way in ways))
                    self.assertNotIn(missing, report["versions"])


if __name__ == "__main__":
    unittest.main()
