"""Self-tests of the summary of scripts/bench_indexes.py on synthetic index documents (no
benchmark is run)."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import bench_indexes


def index_doc(index: str, workload: str, edges: int, rep: int = 1, scenarios: int = 3) -> dict[str, Any]:
    records = [
        {"b_ns": 1000 + i, "c_ns": 10 + i, "mode": "incremental", "reason": None, "c_scanned_edges": 1}
        for i in range(scenarios)
    ]
    return {
        "schema": "chronograph-bench-indexes/1",
        "generator": "gen-v2/splitmix64",
        "profile": "smoke",
        "workload": workload,
        "index": index,
        "rep": rep,
        "seed": 20261220,
        "directed": index in ("scc", "flow"),
        "vertices": 10,
        "edges": edges,
        "requested_edges": 30,
        "edits_per_scenario": 5,
        "policy": "dynamic",
        "verified": True,
        "cohorts": [{"cohort": c, "records": records} for c in bench_indexes.COHORTS],
    }


def manifest(**fields: Any) -> dict[str, Any]:
    return {
        "run_id": "indexes-fixture",
        "profile": "smoke",
        "seed": 20261220,
        "reps": 1,
        "warmup": 0,
        "indexes": ["cores"],
        "workloads": ["ring", "grid"],
        "graph": "",
        **fields,
    }


class GraphSizes(unittest.TestCase):
    def test_every_row_shows_its_own_edge_count(self) -> None:
        docs = [index_doc("cores", "ring", 30), index_doc("cores", "grid", 19)]
        rows = bench_indexes.summarize(docs)
        self.assertEqual({(r["workload"], r["edges"]) for r in rows}, {("ring", 30), ("grid", 19)})
        description = bench_indexes.graph_description(docs)
        self.assertEqual(
            description,
            "10 vertices, 5 edits per scenario, 30 edges requested, logical edges per workload in the table",
        )
        text = bench_indexes.markdown(rows, manifest(graph=description))
        self.assertIn("| cores | grid | 19 | insert |", text)
        self.assertIn("| cores | ring | 30 | insert |", text)
        self.assertNotIn("about", text)
        self.assertNotIn("fewer edits", text)

    def test_short_scenarios_are_listed(self) -> None:
        doc = index_doc("cores", "ring", 30)
        for c in doc["cohorts"]:
            for r in c["records"]:
                r.update(edits=5, edits_requested=5)
        doc["cohorts"][0]["records"][1]["edits"] = 4
        text = bench_indexes.markdown(bench_indexes.summarize([doc]), manifest())
        self.assertIn("Scenarios with fewer edits than declared (infeasible at the requested size):", text)
        self.assertIn("- cores/ring/insert: 1 of 3, 4-5 edits instead of 5", text)


if __name__ == "__main__":
    unittest.main()
