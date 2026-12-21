"""Self-tests of scripts/bench_report.py on small synthetic runs written to a temporary
directory. No benchmark is run; the fixtures follow the raw-data schema of chronograph-bench."""

from __future__ import annotations

import contextlib
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import bench_report

COHORTS = {"sssp": ["local", "delete"], "conn": ["insert", "delete"]}
SPEED = {"A": 1000, "B": 900, "C": 100}


class Run:
    """An in-memory run (manifest, documents, process metadata) that can be written to disk."""

    def __init__(
        self,
        profile: str = "smoke",
        verify: str = "all",
        vertices: int = 10,
        scenarios: int = 3,
        reps: int = 1,
        warmup: int = 0,
        kinds: tuple[str, ...] = ("sssp",),
        families: tuple[str, ...] = ("stream",),
    ) -> None:
        self.manifest: dict[str, Any] = {
            "run_id": "fixture",
            "profile": profile,
            "seed": 20261220,
            "reps": reps,
            "warmup": warmup,
            "workloads": ["ring"],
            "kinds": list(kinds),
            "families": list(families),
            "methods": ["A", "B", "C"],
            "policy": "conservative",
            "verify": verify,
            "scenario_override": None,
            "retain_limit": {k: None for k in kinds},
            "peak_rss_method": "fixture",
            "platform": "fixture",
            "machine": "x86_64",
            "processor": "fixture CPU",
            "cpu_count": 1,
            "toolchain": "fixture",
            "release_profile": "fixture",
            "process_failures": 0,
        }
        self.docs: dict[str, dict[str, Any]] = {}
        self.metas: dict[str, dict[str, Any]] = {}
        for rep in range(warmup + reps):
            for kind in kinds:
                for family in families:
                    for method in ("A", "B", "C"):
                        tag = f"{profile}-{kind}-ring-{family}-{method}-rep{rep}"
                        self.docs[tag] = self.doc(profile, kind, family, method, rep, verify, vertices, scenarios)
                        self.metas[tag] = {
                            "tag": tag,
                            "command": ["chronograph-bench", "run"],
                            "exit_code": 0,
                            "wall_s": 0.1,
                            "peak_rss_bytes": 1 << 20,
                            "warmup": rep < warmup,
                            "rep": rep,
                            "method_order": "ABC",
                            "stderr": "",
                        }

    @staticmethod
    def doc(
        profile: str, kind: str, family: str, method: str, rep: int, verify: str, vertices: int, scenarios: int
    ) -> dict[str, Any]:
        checked = {"all": vertices, "sample": min(2000, vertices), "none": 0}.get(verify, 0)
        cohorts = []
        for c, cohort in enumerate(COHORTS[kind]):
            records = []
            for i in range(scenarios):
                r: dict[str, Any] = {p: 10 for p in bench_report.PHASES}
                r.update(
                    branch_to_probe_ns=SPEED[method] + 7 * i + c,
                    edits=5,
                    commits=1,
                    verified_vertices=checked,
                    mismatches=0,
                )
                if family == "retain":
                    del r["drop_ns"]
                if kind == "sssp":
                    r.update(improved=1 + i, changed=1 + i + c, affected_fraction=(1 + i + c) / vertices)
                else:
                    r.update(components=1 + i)
                if method != "A":
                    r.update(mode="incremental" if method == "C" else "build", reason=None)
                records.append(r)
            retained = scenarios if family == "retain" else 0
            cohorts.append(
                {
                    "cohort": cohort,
                    "scenarios": scenarios,
                    "records": records,
                    "memory": {
                        "live_before": 1000,
                        "peak_during": 3000,
                        "peak_delta": 2000,
                        "retained": retained,
                        "live_with_retained": 1000 + 100 * retained,
                        "bytes_per_retained_sibling": 100.0 if retained else 0.0,
                        "drop_all_ns": 5,
                        "live_after_drop": 1000,
                        "leaked_after_drop": 0,
                    },
                    "sharing_samples": [],
                }
            )
        return {
            "schema": "chronograph-bench/1",
            "generator": "gen-v1/splitmix64",
            "chronograph_core": "0.4.0",
            "profile": profile,
            "workload": "ring",
            "kind": kind,
            "method": method,
            "policy": "conservative",
            "family": family,
            "rep": rep,
            "seed": 20261220,
            "verify": verify,
            "graph": {
                "vertices": vertices,
                "edges": 3 * vertices,
                "directed": kind == "sssp",
                "reachable_from_source": vertices,
                "edits_per_scenario": 5,
                "siblings": scenarios,
            },
            "generation_ns": 1,
            "setup": {"ingest_ns": 100, "first_index_ns": 50, "base_live_bytes": 4096},
            "memory": {"live_before_setup": 0, "live_after_setup": 4096, "process_live_peak": 8192},
            "cohorts": cohorts,
        }

    def records(self, tag: str | None = None) -> list[dict[str, Any]]:
        docs = [self.docs[tag]] if tag else list(self.docs.values())
        return [r for d in docs for c in d["cohorts"] for r in c["records"]]

    def write(self, directory: Path) -> Path:
        (directory / "raw").mkdir(parents=True, exist_ok=True)
        (directory / "manifest.json").write_text(json.dumps(self.manifest), encoding="utf-8")
        for tag, doc in self.docs.items():
            (directory / "raw" / f"{tag}.json").write_text(json.dumps(doc), encoding="utf-8")
            (directory / "raw" / f"{tag}.meta.json").write_text(json.dumps(self.metas[tag]), encoding="utf-8")
        return directory


class ReportTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.runs = 0

    def problems(self, run: Run) -> list[str]:
        self.runs += 1
        self.dir = Path(self._tmp.name) / f"run{self.runs}"
        return bench_report.load(run.write(self.dir))[2]

    def assertRefused(self, run: Run, *fragments: str) -> list[str]:
        problems = self.problems(run)
        self.assertTrue(problems, "the report was not refused")
        for fragment in fragments:
            self.assertTrue(any(fragment in p for p in problems), f"{fragment!r} not in {problems}")
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(bench_report.main([str(self.dir)]), 1)
        self.assertFalse((self.dir / "report.md").exists())
        return problems

    def report(self, run: Run) -> str:
        self.assertEqual(self.problems(run), [])
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(bench_report.main([str(self.dir)]), 0)
        return (self.dir / "report.md").read_text(encoding="utf-8")


class Verification(ReportTestCase):
    def test_complete_exhaustive_run_reports(self) -> None:
        text = self.report(Run())
        self.assertIn("every vertex of every scenario", text)

    def test_unknown_mode_is_refused(self) -> None:
        self.assertRefused(Run(verify="al"), "verification mode 'al'")

    def test_unverified_run_is_refused(self) -> None:
        self.assertRefused(Run(verify="none"), "verification mode 'none'")

    def test_records_without_oracle_results_are_refused(self) -> None:
        for field in ("mismatches", "verified_vertices"):
            run = Run()
            del run.records("smoke-sssp-ring-stream-C-rep0")[1][field]
            self.assertRefused(run, "smoke-sssp-ring-stream-C-rep0 cohort local: 1 records without an oracle result")

    def test_zero_and_partial_coverage_are_refused(self) -> None:
        for covered in (0, 9):
            run = Run()
            for r in run.records("smoke-sssp-ring-stream-B-rep0"):
                r["verified_vertices"] = covered
            self.assertRefused(run, "records not compared with the oracle on 10 vertices")

    def test_documents_must_use_the_manifest_mode(self) -> None:
        run = Run()
        run.docs["smoke-sssp-ring-stream-A-rep0"]["verify"] = "none"
        self.assertRefused(run, "verification mode 'none' differs from the manifest's 'all'")

    def test_mismatches_are_refused(self) -> None:
        run = Run()
        run.records("smoke-sssp-ring-stream-C-rep0")[0]["mismatches"] = 2
        self.assertRefused(run, "2 oracle mismatches")

    def test_exhaustive_profiles_cannot_sample(self) -> None:
        self.assertRefused(Run(profile="standard", verify="sample"), "profile standard must verify all vertices")

    def test_labelled_sampled_target_run_reports(self) -> None:
        text = self.report(Run(profile="target", verify="sample", vertices=5000))
        self.assertIn("seeded sample of min(2,000, n) vertex draws", text)
        run = Run(profile="target", verify="sample", vertices=5000)
        run.records("target-sssp-ring-stream-C-rep0")[0]["verified_vertices"] = 5000
        self.assertRefused(run, "not compared with the oracle on 2000 vertices")


if __name__ == "__main__":
    unittest.main()
