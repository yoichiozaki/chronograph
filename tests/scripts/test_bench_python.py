"""Self-tests of the report of scripts/bench_python.py on synthetic runs (no benchmark is run)."""

from __future__ import annotations

import contextlib
import hashlib
import heapq
import io
import json
import sys
import tempfile
import types
import unittest
from collections import Counter
from pathlib import Path
from typing import Any, ClassVar
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
sys.path.append(str(Path(__file__).resolve().parents[1] / "python"))
import bench_python
from _modules import replaced_modules

SPEED = {"B": 1000, "C": 100, "D": 100_000}


class PythonRun:
    """Plan, manifest and raw results of a complete run: B and C on 3 scenarios per cohort,
    NetworkX (D) on the first 2, 1 warm-up + 2 measured repetitions, 1 verified scenario."""

    def __init__(self) -> None:
        scenario = [[["add", 0, 1, 1]]]
        self.plan = {
            "vertices": 5,
            "edges": [[0, 1, 1], [1, 2, 1]],
            "cohorts": {"delete": [scenario] * 3, "local": [scenario] * 3},
        }
        self.plan_bytes = json.dumps(self.plan).encode()
        sha = hashlib.sha256(self.plan_bytes).hexdigest()
        self.manifest: dict[str, Any] = {
            "run_id": "python-fixture",
            "profile": "smoke",
            "workload": "ring",
            "cohorts": "local,delete",
            "methods": ["B", "C", "D"],
            "policy": "conservative",
            "reps": 2,
            "warmup": 1,
            "python": "3.13.0 (fixture)",
            "platform": "fixture",
            "limit_by_method": {"B": None, "C": None, "D": 2},
            "verify_limit": 1,
            "plan_sha256": sha,
            "process_failures": 0,
        }
        self.docs: dict[str, dict[str, Any]] = {}
        self.metas: dict[str, dict[str, Any]] = {}
        for rep in range(3):
            for method in ("B", "C", "D"):
                limit = self.manifest["limit_by_method"][method]
                cohorts = []
                for cohort in ("delete", "local"):
                    records = []
                    for i in range(limit or 3):
                        r: dict[str, Any] = {"branch_to_probe_ns": SPEED[method] * (1 + i), "index_ns": 10}
                        if method != "D":
                            r["mode"] = "incremental" if method == "C" else "build"
                        if i < 1:
                            r.update(verified_vertices=5, mismatches=0)
                        records.append(r)
                    cohorts.append({"cohort": cohort, "records": records})
                tag = f"{method}-rep{rep}"
                self.docs[tag] = {
                    "method": method,
                    "mismatches": 0,
                    "limit": limit,
                    "verify_limit": 1,
                    "policy": "conservative",
                    "plan_sha256": sha,
                    "ingest_ns": 1_000_000,
                    "first_index_ns": 100_000,
                    "cohorts": cohorts,
                    "released_per_scenario": True,
                    "distance_copies": 2,
                }
                self.metas[tag] = {"tag": tag, "method": method, "rep": rep, "exit_code": 0, "warmup": rep < 1}

    def write(self, out: Path) -> Path:
        (out / "raw").mkdir(parents=True)
        (out / "plan.json").write_bytes(self.plan_bytes)
        (out / "manifest.json").write_text(json.dumps(self.manifest), encoding="utf-8")
        for tag, doc in self.docs.items():
            (out / "raw" / f"{tag}.json").write_text(json.dumps(doc), encoding="utf-8")
            (out / "raw" / f"{tag}.meta.json").write_text(json.dumps(self.metas[tag]), encoding="utf-8")
        return out


class Report(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.count = 0

    def write(self, run: PythonRun) -> Path:
        self.count += 1
        return run.write(self.root / f"run{self.count}")

    def report(self, out: Path) -> tuple[bool, str]:
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            ok = bench_python.report(out)
            code = bench_python.main(["--report", str(out)])
        self.assertEqual(code, 0 if ok else 1)
        return ok, (out / "report.md").read_text(encoding="utf-8")

    def assertRefused(self, run: PythonRun, fragment: str) -> None:
        ok, text = self.report(self.write(run))
        self.assertFalse(ok)
        self.assertIn("NOT A VALID COMPARISON", text)
        self.assertIn(fragment, text)
        self.assertNotIn("Matched comparison", text)
        self.assertNotIn("| Method |", text)

    def test_complete_run_with_a_shorter_networkx_subset_reports(self) -> None:
        ok, text = self.report(self.write(PythonRun()))
        self.assertTrue(ok, text)
        self.assertIn("1 warm-up + 2 measured processes per method", text)
        # Medians over (repetition, scenario) keys {1, 2} x {0, 1} for every method.
        self.assertIn("| local | 2 | 1.5 | 0.1 | 150.0 | 100\u00d7 | 1,000\u00d7 |", text)

    def test_failed_process_is_refused(self) -> None:
        run = PythonRun()
        run.metas["C-rep2"]["exit_code"] = 1
        self.assertRefused(run, "failed C-rep2")
        run = PythonRun()
        run.manifest["process_failures"] = 1
        self.assertRefused(run, "1 child processes failed")

    def test_failed_warmup_is_refused(self) -> None:
        run = PythonRun()
        run.metas["D-rep0"]["exit_code"] = 1
        self.assertRefused(run, "failed D-rep0")

    def test_missing_process_is_refused(self) -> None:
        run = PythonRun()
        del run.docs["B-rep1"]
        self.assertRefused(run, "missing B-rep1")

    def test_stale_processes_are_refused(self) -> None:
        run = PythonRun()
        run.docs["C-rep7"] = run.docs["C-rep1"]
        run.metas["C-rep7"] = dict(run.metas["C-rep1"], rep=7)
        self.assertRefused(run, "raw/C-rep7: not one of the 9 processes of this run")

    def test_mismatches_and_missing_verification_are_refused(self) -> None:
        run = PythonRun()
        run.docs["C-rep1"]["mismatches"] = 3
        self.assertRefused(run, "C-rep1: 3 mismatches against NetworkX")
        run = PythonRun()
        del run.docs["B-rep2"]["cohorts"][1]["records"][0]["verified_vertices"]
        self.assertRefused(run, "B-rep2: cohort local: 1 of the first 1 scenarios not verified")

    def test_scenario_counts_and_limits_must_match(self) -> None:
        run = PythonRun()
        run.docs["C-rep1"]["cohorts"][1]["records"].pop(0)
        self.assertRefused(run, "C-rep1: cohort local: 2 scenarios instead of 3")
        run = PythonRun()
        run.docs["D-rep1"]["limit"] = 3
        self.assertRefused(run, "D-rep1: limit 3 instead of 2")

    def test_other_plans_and_policies_are_refused(self) -> None:
        run = PythonRun()
        run.docs["B-rep1"]["plan_sha256"] = "0" * 64
        self.assertRefused(run, "B-rep1: measured another plan")
        run = PythonRun()
        run.docs["C-rep2"]["policy"] = "dynamic"
        self.assertRefused(run, "C-rep2: policy 'dynamic' instead of 'conservative'")

    def test_runs_without_measurements_are_refused(self) -> None:
        run = PythonRun()
        run.manifest["reps"] = 0
        self.assertRefused(run, "0 measured repetitions: nothing was measured")

    def test_result_lifetime_is_stated(self) -> None:
        ok, text = self.report(self.write(PythonRun()))
        self.assertTrue(ok, text)
        self.assertIn(bench_python.RELEASED, text)
        run = PythonRun()
        for doc in run.docs.values():
            del doc["released_per_scenario"], doc["distance_copies"]
        ok, text = self.report(self.write(run))
        self.assertTrue(ok, text)
        self.assertIn("Result lifetime: **retained**", text)

    def test_impossible_numbers_are_refused(self) -> None:
        for key, value in (
            ("branch_to_probe_ns", -100),
            ("branch_to_probe_ns", 9),  # less than its part
            ("branch_to_probe_ns", None),
            ("index_ns", -1),
            ("index_ns", float("nan")),
            ("probe_ns", 10**9),
            ("mode", "build"),
        ):
            with self.subTest(key, value=value):
                run = PythonRun()
                run.docs["C-rep1"]["cohorts"][1]["records"][2][key] = value
                self.assertRefused(run, "C-rep1: cohort local: 1 scenarios with impossible times or modes")
        for key, value in (("ingest_ns", 0), ("first_index_ns", -1)):
            run = PythonRun()
            run.docs["D-rep2"][key] = value
            self.assertRefused(run, f"D-rep2: {key} {value}")

    def test_the_run_says_what_was_measured(self) -> None:
        run = PythonRun()
        run.plan_bytes = json.dumps({**run.plan, "workload": "ring", "generator": "gen-v1/splitmix64"}).encode()
        run.manifest["plan_sha256"] = hashlib.sha256(run.plan_bytes).hexdigest()
        for doc in run.docs.values():
            doc.update(plan_sha256=run.manifest["plan_sha256"], python=run.manifest["python"], chronograph="0.5.0")
        self.assertTrue(self.report(self.write(run))[0])
        run.manifest.update(workload="hub", generator="gen-v2")
        out = self.write(run)
        self.assertFalse(self.report(out)[0])
        text = (out / "report.md").read_text(encoding="utf-8")
        self.assertIn("- plan of workload 'ring' instead of 'hub'\n", text)
        self.assertIn("- plan of generator 'gen-v1/splitmix64' instead of 'gen-v2'\n", text)
        run = PythonRun()
        for doc in run.docs.values():
            doc["chronograph"] = "0.5.0"
        run.docs["B-rep1"]["chronograph"] = "0.4.0"
        self.assertRefused(run, "processes with different versions of chronograph: ['0.4.0', '0.5.0']")
        run = PythonRun()
        run.docs["B-rep1"]["python"] = "3.12.0 (fixture)"
        self.assertRefused(run, "processes with different versions of python: ['3.12.0 (fixture)', '3.13.0 (fixture)']")

    def test_copies_beyond_the_verified_scenarios_are_refused(self) -> None:
        run = PythonRun()
        run.docs["C-rep1"]["distance_copies"] = 6
        self.assertRefused(run, "C-rep1: kept 6 distance copies instead of 2 (the verified scenarios)")
        run = PythonRun()
        del run.docs["B-rep2"]["released_per_scenario"]
        self.assertRefused(run, "raw data of two harness versions")


class Live:
    """Live and peak instance counts of the fake library objects, by kind."""

    now: ClassVar[Counter[str]] = Counter()
    peak: ClassVar[Counter[str]] = Counter()

    def __init__(self, kind: str) -> None:
        self._kind = kind
        Live.now[kind] += 1
        Live.peak[kind] = max(Live.peak[kind], Live.now[kind])

    def __del__(self) -> None:
        Live.now[self._kind] -= 1

    @classmethod
    def reset(cls) -> None:
        cls.now.clear()
        cls.peak.clear()


def dijkstra(adj: dict[str, dict[str, int]], source: str) -> dict[str, int]:
    dist = {source: 0}
    heap = [(0, source)]
    while heap:
        d, x = heapq.heappop(heap)
        if d == dist[x]:
            for y, w in adj[x].items():
                if d + w < dist.get(y, d + w + 1):
                    dist[y] = d + w
                    heapq.heappush(heap, (d + w, y))
    return dist


class FakeSnapshot(Live):
    def __init__(self, adj: dict[str, dict[str, int]]) -> None:
        super().__init__("snapshot")
        self.adj = adj

    def branch(self) -> FakeWriter:
        return FakeWriter({u: dict(vs) for u, vs in self.adj.items()})


class FakeWriter:
    def __init__(self, adj: dict[str, dict[str, int]] | None = None, directed: bool = True) -> None:
        self.adj = adj if adj is not None else {}

    def add_nodes(self, names: list[str]) -> None:
        for v in names:
            self.adj[v] = {}

    def add_edges(self, edges: list[tuple[str, str, int]]) -> None:
        for u, v, w in edges:
            self.adj[u][v] = w

    def add_edge(self, u: str, v: str, w: int) -> None:
        self.adj[u][v] = w

    set_weight = add_edge

    def remove_edge(self, u: str, v: str) -> None:
        del self.adj[u][v]

    def commit(self, message: str = "") -> FakeSnapshot:
        return FakeSnapshot({u: dict(vs) for u, vs in self.adj.items()})


class FakePaths(Live):
    mode = "incremental"

    def __init__(self, snapshot: FakeSnapshot, source: str) -> None:
        super().__init__("paths")
        self.snapshot, self.source = snapshot, source
        self.dist = dijkstra(snapshot.adj, source)

    def distance_to(self, v: str) -> int | None:
        return self.dist.get(v)

    def diff(self, other: FakePaths) -> list[str]:
        return [v for v in self.dist.keys() | other.dist.keys() if self.dist.get(v) != other.dist.get(v)]

    def at(self, snapshot: FakeSnapshot) -> FakePaths:
        return FakePaths(snapshot, self.source)


class FakeNxGraph(Live):
    def __init__(self) -> None:
        super().__init__("nx graph")
        self.adj: dict[str, dict[str, dict[str, int]]] = {}

    def add_nodes_from(self, names: list[str]) -> None:
        for v in names:
            self.adj[v] = {}

    def add_weighted_edges_from(self, edges: Any) -> None:
        for u, v, w in edges:
            self.add_edge(u, v, weight=w)

    def add_edge(self, u: str, v: str, weight: int) -> None:
        self.adj[u][v] = {"weight": weight}

    def remove_edge(self, u: str, v: str) -> None:
        del self.adj[u][v]

    def __getitem__(self, u: str) -> dict[str, dict[str, int]]:
        return self.adj[u]

    def copy(self) -> FakeNxGraph:
        h = FakeNxGraph()
        h.adj = {u: {v: dict(a) for v, a in vs.items()} for u, vs in self.adj.items()}
        return h


class FakeDistances(dict[str, int]):
    def __init__(self, items: dict[str, int]) -> None:
        super().__init__(items)
        self._live = Live("nx distances")


def fake_dijkstra(graph: FakeNxGraph, source: str) -> FakeDistances:
    return FakeDistances(dijkstra({u: {v: a["weight"] for v, a in vs.items()} for u, vs in graph.adj.items()}, source))


FAKE_CHRONOGRAPH = types.SimpleNamespace(
    Graph=FakeWriter, sssp=lambda snapshot, source, policy=None: FakePaths(snapshot, source)
)
FAKE_NETWORKX = types.SimpleNamespace(
    DiGraph=FakeNxGraph, Graph=FakeNxGraph, single_source_dijkstra_path_length=fake_dijkstra
)
# 25 scenarios per cohort on a directed chain 0 -> 1 -> 2 -> 3 -> 4 (5 unreachable).
LIFETIME_PLAN: dict[str, Any] = {
    "vertices": 6,
    "directed": True,
    "source": 0,
    "edges": [[0, 1, 1], [1, 2, 1], [2, 3, 1], [3, 4, 1]],
    "probes": [3, 4, 5],
    "cohorts": {"local": [[[["add", 0, 3, 1]]]] * 25, "delete": [[[["remove", 1, 2, 0]]]] * 25},
}


class ResultLifetime(unittest.TestCase):
    def run_method(self, method: str, verify_limit: int) -> dict[str, Any]:
        Live.reset()
        with replaced_modules({"chronograph": FAKE_CHRONOGRAPH, "networkx": FAKE_NETWORKX}):
            if method == "D":
                return bench_python.run_networkx(LIFETIME_PLAN, None, verify_limit)
            return bench_python.run_chronograph(LIFETIME_PLAN, method, None, "conservative", verify_limit)

    def verify(self, result: dict[str, Any], verify_limit: int) -> int:
        with replaced_modules({"networkx": FAKE_NETWORKX}):
            return bench_python.verify_against_networkx(LIFETIME_PLAN, result, None, verify_limit)

    def test_each_result_is_released_in_its_scenario(self) -> None:
        for method, kinds in (("B", ("paths", "snapshot")), ("C", ("paths", "snapshot")), ("D", ("nx distances",))):
            with self.subTest(method=method):
                result = self.run_method(method, verify_limit=1)
                # The base version's objects and those of one scenario, whatever the scenario count;
                # nothing outlives the run.
                for kind in kinds:
                    self.assertEqual(Live.peak[kind], 2, kind)
                    self.assertEqual(Live.now[kind], 0, kind)
                records = [c["records"] for c in result["cohorts"]]
                self.assertEqual([len(r) for r in records], [25, 25])
                self.assertEqual([["_distances" in r for r in rs].count(True) for rs in records], [1, 1])
                self.assertEqual(self.verify(result, verify_limit=1), 0)
                for rs in records:
                    self.assertEqual((rs[0]["verified_vertices"], rs[0]["mismatches"]), (6, 0))
                    self.assertFalse(any("verified_vertices" in r or "_distances" in r for r in rs[1:]))

    def test_the_verified_prefix_is_compared_on_every_vertex(self) -> None:
        for method in ("C", "D"):
            with self.subTest(method=method):
                result = self.run_method(method, verify_limit=2)
                copies = [r["_distances"] for c in result["cohorts"] for r in c["records"][:2]]
                self.assertEqual(copies[0], [0, 1, 2, 1, 2, None])  # local: shortcut 0 -> 3
                self.assertEqual(copies[2], [0, 1, None, None, None, None])  # delete: 1 -> 2 removed
                result["cohorts"][1]["records"][1]["_distances"][5] = 7
                self.assertEqual(self.verify(result, verify_limit=2), 1)


class Arguments(unittest.TestCase):
    def test_invalid_counts_are_rejected(self) -> None:
        for argv in (
            ["--driver", "--reps", "0"],
            ["--driver", "--reps", "-1"],
            ["--driver", "--warmup", "-1"],
            ["--driver", "--verify-limit", "0"],
            ["--driver", "--nx-limit", "0"],
            ["--driver", "--methods", "B,B"],
            ["--driver", "--methods", "A"],
        ):
            never = mock.patch("subprocess.run", side_effect=AssertionError("the run was started"))
            with self.subTest(argv=argv), never, contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as caught:
                    bench_python.main(argv)
                self.assertEqual(caught.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
