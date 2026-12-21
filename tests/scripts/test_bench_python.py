"""Self-tests of the report of scripts/bench_python.py on synthetic runs (no benchmark is run)."""

from __future__ import annotations

import contextlib
import hashlib
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import bench_python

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
