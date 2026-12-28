"""Self-tests of the summary of scripts/bench_indexes.py on synthetic index documents (no
benchmark is run)."""

from __future__ import annotations

import contextlib
import copy
import io
import json
import sys
import tempfile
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
        "directed": index in ("scc", "flow", "dom"),
        "vertices": 10,
        "edges": edges,
        "requested_edges": 30,
        "edits_per_scenario": 5,
        "policy": "dynamic",
        "verified": True,
        "cohorts": [{"cohort": c, "records": copy.deepcopy(records)} for c in bench_indexes.COHORTS],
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


class Work(unittest.TestCase):
    def test_rebuilds_and_the_work_ratio_are_counted_per_cohort(self) -> None:
        doc = index_doc("scc", "ring", 30)
        for c in doc["cohorts"]:
            c["records"] = [dict(r, b_scanned_edges=4) for r in c["records"]]
        doc["cohorts"][1]["records"][0]["mode"] = "rebuild"
        rows = bench_indexes.summarize([doc])
        insert, delete = sorted(rows, key=lambda r: r["cohort"] != "insert")
        self.assertEqual((insert["work_ratio"], insert["rebuilds"], delete["rebuilds"]), (0.25, 0, 1))
        text = bench_indexes.markdown(rows, manifest())
        self.assertIn("| 100% | 0.2500 |", text)
        self.assertIn("| 67% | 0.2500 |", text)
        # Raw data recorded before the fresh build's work was: no ratio rather than a wrong one.
        old = bench_indexes.summarize([index_doc("scc", "ring", 30)])
        self.assertIsNone(old[0]["work_ratio"])
        self.assertIn("| 100% | n/a |", bench_indexes.markdown(old, manifest()))
        # The spanning forest's parent-link reads and writes are update work like its entries.
        msf = index_doc("msf", "ring", 30)
        for c in msf["cohorts"]:
            c["records"] = [dict(r, b_scanned_edges=4, c_tree_steps=3) for r in c["records"]]
        self.assertEqual(bench_indexes.summarize([msf])[0]["work_ratio"], 1.0)


class CompleteRuns(unittest.TestCase):
    """Speedups are reported only for runs whose every process succeeded and verified its results."""

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.count = 0

    def run_dir(self, docs: dict[str, dict[str, Any]], failures: list[dict[str, Any]] | None = None) -> Path:
        self.count += 1
        out = self.root / f"run{self.count}"
        (out / "raw").mkdir(parents=True)
        fields = {"reps": 2, "warmup": 1, "generator": "gen-v2", "failures": failures or [], "scenario_override": None}
        (out / "manifest.json").write_text(json.dumps(manifest(**fields)), encoding="utf-8")
        for tag, doc in docs.items():
            (out / "raw" / f"{tag}.json").write_text(json.dumps(doc), encoding="utf-8")
        return out

    @staticmethod
    def complete() -> dict[str, dict[str, Any]]:
        return {
            f"smoke-cores-{workload}-rep{rep}": index_doc("cores", workload, 30, rep=rep)
            for rep in range(3)
            for workload in ("ring", "grid")
        }

    def summary(self, out: Path) -> tuple[bool, str, dict[str, Any]]:
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            code = bench_indexes.main(["--report", str(out)])
            ok = bench_indexes.report(out)
        self.assertEqual(code, 0 if ok else 1)
        text = (out / "summary.md").read_text(encoding="utf-8")
        return ok, text, json.loads((out / "summary.json").read_text(encoding="utf-8"))

    def assertInvalid(self, out: Path, *fragments: str) -> None:
        ok, text, summary = self.summary(out)
        self.assertFalse(ok)
        self.assertIn("NOT A VALID RUN", text)
        self.assertNotIn("| speedup B/C |", text)
        self.assertNotIn("verified against the fresh build.", text)
        self.assertEqual((summary["valid"], "rows" in summary), (False, False))
        for fragment in fragments:
            self.assertIn(fragment, text)

    def test_complete_run_reports_its_counts(self) -> None:
        ok, text, summary = self.summary(self.run_dir(self.complete()))
        self.assertTrue(ok, text)
        self.assertIn("2 measured repetitions after 1 warm-up", text)
        self.assertIn("every incremental result verified against the fresh build.", text)
        self.assertEqual({(r["reps"], r["scenarios"]) for r in summary["rows"]}, {(2, 6)})

    def test_failed_missing_and_unverified_processes_invalidate_the_run(self) -> None:
        docs = self.complete()
        del docs["smoke-cores-ring-rep2"]  # failed (recorded) and never written
        del docs["smoke-cores-grid-rep1"]  # missing without a record
        failures = [{"tag": "smoke-cores-ring-rep2", "exit": 101, "stderr": "incremental result differs"}]
        self.assertInvalid(
            self.run_dir(docs, failures),
            "smoke-cores-ring-rep2: failed (exit 101)",
            "smoke-cores-grid-rep1: missing",
        )
        docs = self.complete()
        del docs["smoke-cores-grid-rep0"]  # a failed warm-up counts too
        self.assertInvalid(
            self.run_dir(docs, [{"tag": "smoke-cores-grid-rep0", "exit": 1, "stderr": ""}]),
            "smoke-cores-grid-rep0: failed (exit 1)",
        )
        docs = self.complete()
        docs["smoke-cores-ring-rep1"]["verified"] = False
        self.assertInvalid(self.run_dir(docs), "smoke-cores-ring-rep1: incremental results not verified")

    def test_documents_must_measure_their_slot(self) -> None:
        docs = self.complete()
        docs["smoke-cores-ring-rep1"]["rep"] = 2
        docs["smoke-cores-grid-rep2"]["cohorts"][0]["records"].pop()
        docs["smoke-cores-ring-rep7"] = index_doc("cores", "ring", 30, rep=7)
        self.assertInvalid(
            self.run_dir(docs),
            "smoke-cores-ring-rep1: rep 2 instead of 1",
            "cores/grid/insert: [2, 3] scenarios in different repetitions",
            "smoke-cores-ring-rep7: not a process of this run",
        )

    def test_impossible_numbers_are_refused(self) -> None:
        for changes in (
            {"b_ns": -1000},
            {"c_ns": 0},
            {"c_ns": float("inf")},
            {"c_scanned_edges": -1},
            {"mode": "rebuild"},  # without a reason
            {"mode": "none"},
        ):
            with self.subTest(changes):
                docs = self.complete()
                docs["smoke-cores-ring-rep1"]["cohorts"][1]["records"][0].update(changes)
                fragment = "smoke-cores-ring-rep1: cohort delete: 1 scenarios with impossible numbers"
                self.assertInvalid(self.run_dir(docs), fragment)

    def test_repetitions_do_the_same_on_the_same_graph(self) -> None:
        docs = self.complete()
        docs["smoke-cores-ring-rep2"]["cohorts"][0]["records"][1]["c_scanned_edges"] = 2
        docs["smoke-cores-grid-rep1"]["edges"] = 29
        docs["smoke-cores-grid-rep2"]["vertices"] = 0
        self.assertInvalid(
            self.run_dir(docs),
            "smoke-cores-ring-rep2: cohort insert: 1 scenarios with other work than in another repetition",
            "smoke-cores-grid-rep1: the graph {'directed': False, 'vertices': 10, 'edges': 29,",
            "smoke-cores-grid-rep2: an impossible graph {'directed': False, 'vertices': 0, 'edges': 30,",
        )

    def test_the_graph_is_described_by_the_documents(self) -> None:
        out = self.run_dir(self.complete())
        saved = json.loads((out / "manifest.json").read_text(encoding="utf-8"))
        (out / "manifest.json").write_text(json.dumps({**saved, "graph": "10,000,000 vertices"}), encoding="utf-8")
        _, text, _ = self.summary(out)
        self.assertIn("Profile `smoke` (10 vertices, 5 edits per scenario, 30 edges requested, ", text)
        self.assertNotIn("10,000,000", text)

    def test_the_control_flow_workload_is_measured_for_dominators_only(self) -> None:
        self.assertEqual(
            bench_indexes.slots(["cores", "dom"], ["ring", "cfg"]),
            [("cores", "ring"), ("dom", "ring"), ("dom", "cfg")],
        )
        docs = {
            f"smoke-{index}-{workload}-rep{rep}": index_doc(index, workload, 30, rep=rep)
            for rep in range(3)
            for index, workload in (("cores", "ring"), ("dom", "ring"), ("dom", "cfg"))
        }
        fields = {"indexes": ["cores", "dom"], "workloads": ["ring", "cfg"]}
        out = self.run_dir(docs)
        manifest_path = out / "manifest.json"
        saved = json.loads(manifest_path.read_text(encoding="utf-8"))
        manifest_path.write_text(json.dumps({**saved, **fields}), encoding="utf-8")
        ok, text, _ = self.summary(out)
        self.assertTrue(ok, text)
        self.assertIn("| dom | cfg | 30 | insert |", text)
        self.assertNotIn("| cores | cfg |", text)
        (out / "raw" / "smoke-cores-cfg-rep1.json").write_text(
            json.dumps(index_doc("cores", "cfg", 30)), encoding="utf-8"
        )
        self.assertInvalid(out, "smoke-cores-cfg-rep1: not a process of this run")


if __name__ == "__main__":
    unittest.main()
