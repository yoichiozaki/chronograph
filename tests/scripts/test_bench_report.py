"""Self-tests of scripts/bench_report.py on small synthetic runs written to a temporary
directory. No benchmark is run; the fixtures follow the raw-data schema of chronograph-bench."""

from __future__ import annotations

import contextlib
import io
import json
import sys
import unittest
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import bench_report
from _helpers import run_script, temporary_directory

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
        schema: int = 2,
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
                        self.docs[tag] = self.doc(
                            profile, kind, family, method, rep, verify, vertices, scenarios, schema
                        )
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
    def memory(retained: int, schema: int) -> dict[str, Any]:
        """The bytes of a cohort whose retained siblings have 100 each. The harness's records stay when they are
        dropped: 50 bytes in schema 2, and in schema 1 30 per sibling, which counted them to the siblings."""
        records = 50 if schema >= 2 else 30 * retained
        memory = {
            "live_before": 1000,
            "peak_during": 3000,
            "peak_delta": 2000,
            "retained": retained,
            "live_with_retained": 1000 + records + 100 * retained,
            "bytes_per_retained_sibling": (100.0 if schema >= 2 else 130.0) if retained else 0.0,
            "drop_all_ns": 5,
            "live_after_drop": 1000 + records,
            "leaked_after_drop": records,
        }
        if schema >= 2:
            memory |= {
                "live_after_release": 1000 + records,
                "retained_state_bytes": 100 * retained,
                "handle_vector_bytes": 0,
                "harness_record_bytes": records,
                "residual_after_drop": 0,
            }
        return memory

    @staticmethod
    def doc(
        profile: str,
        kind: str,
        family: str,
        method: str,
        rep: int,
        verify: str,
        vertices: int,
        scenarios: int,
        schema: int,
    ) -> dict[str, Any]:
        checked = {"all": vertices, "sample": min(2000, vertices), "none": 0}.get(verify, 0)
        cohorts = []
        for c, cohort in enumerate(COHORTS[kind]):
            records = []
            for i in range(scenarios):
                r: dict[str, Any] = {p: 10 for p in bench_report.PHASES}
                r.update(
                    index_ns=SPEED[method] + 7 * i + c - 40,
                    branch_to_probe_ns=SPEED[method] + 7 * i + c,
                    edits=5,
                    commits=1,
                    verified_vertices=checked,
                    mismatches=0,
                )
                if schema >= 2:
                    r["scenario_digest"] = f"{cohort}-{i:04d}"
                    r.update(materialized_changes=1 + i, materialized_verified=True)
                if family == "retain":
                    del r["drop_ns"]
                if kind == "sssp":
                    r.update(improved=1 + i, changed=1 + i + c, affected_fraction=(1 + i + c) / vertices)
                else:
                    r.update(components=1 + i)
                if method != "A":
                    r.update(mode="incremental" if method == "C" else "build", reason=None)
                records.append(r)
            cohorts.append(
                {
                    "cohort": cohort,
                    "scenarios": scenarios,
                    "records": records,
                    "memory": Run.memory(scenarios if family == "retain" else 0, schema),
                    "sharing_samples": [],
                }
            )
        doc: dict[str, Any] = {
            "schema": f"chronograph-bench/{schema}",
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
        if schema >= 2:
            doc["plan_digest"] = f"{kind}-ring-plan"
            doc["generator"] = "gen-v2/splitmix64"
            doc["graph"].update(profile_siblings=scenarios, requested_edges=3 * vertices)
        return doc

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
        self.root = temporary_directory(self)
        self.runs = 0

    def problems(self, run: Run) -> list[str]:
        self.runs += 1
        self.dir = self.root / f"run{self.runs}"
        with contextlib.redirect_stderr(io.StringIO()):
            return bench_report.load(run.write(self.dir))[2]

    def assertRefused(self, run: Run, *fragments: str) -> list[str]:
        problems = self.problems(run)
        self.assertTrue(problems, "the report was not refused")
        for fragment in fragments:
            self.assertTrue(any(fragment in p for p in problems), f"{fragment!r} not in {problems}")
        self.assertEqual(run_script(bench_report.main, str(self.dir))[0], 1)
        self.assertFalse((self.dir / "report.md").exists())
        return problems

    def report(self, run: Run) -> str:
        self.assertEqual(self.problems(run), [])
        self.assertEqual(run_script(bench_report.main, str(self.dir))[0], 0)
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


class Parts(ReportTestCase):
    """A run whose kinds or workloads were measured on several machines."""

    def parts(self, **changes: Any) -> list[Path]:
        runs = [Run(kinds=("sssp",)), Run(kinds=("conn",))]
        runs[1].manifest |= {"processor": "another CPU"} | changes
        kinds = [run.manifest["kinds"][0] for run in runs]
        return [
            run.write(self.root / f"fixture-{i}-{kind}") for i, (run, kind) in enumerate(zip(runs, kinds, strict=True))
        ]

    def test_the_parts_make_one_report(self) -> None:
        parts = self.parts()
        status, _ = run_script(bench_report.main, *map(str, parts))
        self.assertEqual(status, 0)
        text = (self.root / "fixture-report" / "report.md").read_text(encoding="utf-8")
        self.assertIn("### Run `fixture`", text)
        self.assertIn("fixture CPU, 1 logical CPUs (1 of 2 parts); fixture, another CPU, 1 logical CPUs (1 of 2", text)
        self.assertIn("- Processes: 6 (", text)
        self.assertIn("#### Shortest paths (directed)", text)
        self.assertIn("#### Connectivity (undirected)", text)
        self.assertEqual(text.count("| ring | delete |"), 2)

    def test_parts_that_do_not_belong_together_are_refused(self) -> None:
        def problems(runs: list[Path]) -> list[str]:
            self.assertEqual(run_script(bench_report.main, *map(str, runs))[0], 1)
            return bench_report.load_parts(runs)[2]

        parts = self.parts(seed=1)
        found = problems(parts)
        self.assertIn("fixture-1-conn: seed 1, but 20261220 in fixture-0-sssp", found)
        parts = self.parts()
        self.assertEqual(len(problems([parts[0], parts[0]])), 1)
        (parts[1] / "raw" / "smoke-conn-ring-stream-C-rep0.json").unlink()
        self.assertEqual(problems(parts), ["fixture-1-conn: missing smoke-conn-ring-stream-C-rep0"])


C_DOC = "smoke-sssp-ring-stream-C-rep0"


class Materialization(ReportTestCase):
    @staticmethod
    def historical(run: Run) -> Run:
        for r in run.records():
            del r["materialized_changes"], r["materialized_verified"]
        return run

    def test_matched_materialization_is_described(self) -> None:
        text = self.report(Run())
        self.assertIn(bench_report.MATERIALIZE_TEXT, text)
        self.assertNotIn("Not matched across methods", text)
        self.assertNotIn("Not a like-for-like total", text)

    def test_historical_materialization_is_labelled(self) -> None:
        for run in (Run(schema=1), self.historical(Run())):
            text = self.report(run)
            self.assertNotIn(bench_report.MATERIALIZE_TEXT, text)
            self.assertIn("**Not matched across methods in this run**", text)
            self.assertIn("Not a like-for-like total", text)

    def test_unverified_materialization_is_refused(self) -> None:
        run = Run()
        run.records(C_DOC)[1]["materialized_verified"] = False
        self.assertRefused(run, "1 records whose materialized changes were not compared with the oracle")

    def test_mixed_harness_versions_are_refused(self) -> None:
        run = Run()
        for c in run.docs[C_DOC]["cohorts"]:
            for r in c["records"]:
                del r["materialized_changes"]
        self.assertRefused(run, "raw data of two harness versions")


class RetainedMemory(ReportTestCase):
    def test_process_peak_must_cover_every_phase(self) -> None:
        run = Run()
        run.docs[C_DOC]["cohorts"][0]["memory"]["peak_during"] = 9_000
        self.assertRefused(run, f"{C_DOC}: process live peak 8,192 below a phase peak of 9,000")
        run = Run(schema=1)  # the old harness recorded only the last cohort's peak
        run.docs[C_DOC]["cohorts"][0]["memory"]["peak_during"] = 9_000
        self.report(run)

    def test_new_accounting_is_described(self) -> None:
        text = self.report(Run(families=("stream", "retain")))
        self.assertIn("what dropping only the retained siblings frees", text)
        self.assertIn("100 B (3)", text)

    def test_schema_1_record_share_is_disclosed(self) -> None:
        text = self.report(Run(schema=1, families=("stream", "retain")))
        self.assertIn("include the records allocated with each scenario (30\u201330 bytes per sibling here)", text)
        self.assertIn("130 B (3)", text)


class Numbers(ReportTestCase):
    """What the tables print must be possible and agree with what else the raw data say, also in runs whose files
    have no digests."""

    def test_impossible_and_contradictory_records_are_refused(self) -> None:
        for kind, changes in (
            ("sssp", {"improved": 9, "changed": 0, "affected_fraction": 0.5, "mode": "build", "drop_ns": None}),
            ("conn", {"components": 11, "mode": None}),
        ):
            tag = f"smoke-{kind}-ring-stream-C-rep0"
            times = {"branch_to_probe_ns": 50, "probe_ns": 11, "commit_ns": -10, "materialize_ns": float("nan")}
            for key, value in (times | changes).items():
                with self.subTest(kind, key=key):
                    run = Run(kinds=(kind,))
                    record = run.docs[tag]["cohorts"][0]["records"][1]
                    self.assertNotEqual(record.get(key), value)
                    record[key] = value
                    self.assertRefused(run, f"{tag} cohort {COHORTS[kind][0]}: 1 records with impossible numbers")

    def test_methods_must_agree_on_what_a_scenario_changed(self) -> None:
        run = Run()
        run.records(C_DOC)[1].update(changed=3, affected_fraction=0.3)
        self.assertRefused(run, f"{C_DOC} cohort local: 1 records measured other scenarios")

    def test_impossible_and_contradictory_sizes_are_refused(self) -> None:
        tag = "smoke-sssp-ring-retain-C-rep0"
        shared = {"graph_leaves": 4, "graph_shared_leaves": 3, "buckets": 9, "shared_buckets": 9, "labels": None}
        for schema in (1, 2):
            run = Run(schema=schema, families=("retain",))
            run.docs[tag]["cohorts"][0]["sharing_samples"] = [shared, None]
            self.report(run)
            for key, value in (
                ("bytes_per_retained_sibling", 10.0),
                ("live_with_retained", 1100),
                ("leaked_after_drop", -1),
                ("retained", 2),
                ("live_before", None),
            ):
                with self.subTest(schema=schema, key=key):
                    run = Run(schema=schema, families=("retain",))
                    run.docs[tag]["cohorts"][0]["memory"][key] = value
                    self.assertRefused(run, f"{tag} cohort local: impossible or contradictory sizes")
            run = Run(schema=schema, families=("retain",))
            run.docs[tag]["cohorts"][0]["sharing_samples"] = [{**shared, "graph_shared_leaves": 5}]
            self.assertRefused(run, f"{tag} cohort local: impossible or contradictory sizes")

    def test_impossible_costs_of_a_process_are_refused(self) -> None:
        for key, value in (("ingest_ns", -1), ("first_index_ns", 0), ("base_live_bytes", 0.5)):
            run = Run()
            run.docs[C_DOC]["setup"][key] = value
            self.assertRefused(run, f"{C_DOC}: {key} {value}")
        run = Run()
        run.metas[C_DOC]["peak_rss_bytes"] = -1
        self.assertRefused(run, f"{C_DOC}: peak RSS -1")
        run.metas[C_DOC]["peak_rss_bytes"] = None  # the OS reported none
        self.report(run)


class EditCounts(ReportTestCase):
    def test_full_scenarios_are_stated(self) -> None:
        self.assertIn("Every scenario has the declared 5 edits.", self.report(Run()))

    def short_run(self, schema: int) -> Run:
        run = Run(schema=schema, reps=2)
        for d in run.docs.values():
            for c in d["cohorts"]:
                if c["cohort"] == "local":
                    c["records"][0]["edits"] = 3
                    c["records"][2]["edits"] = 4
            if schema == 1:
                d["generator"] = "gen-v1/splitmix64"
        return run

    def test_underfilled_gen_v1_plans_are_not_fixed_size(self) -> None:
        text = self.report(self.short_run(schema=1))
        self.assertIn("- sssp / ring / local: 3\u20135 edits (median 4); 2 of 3 scenarios below the declared 5", text)
        self.assertIn("are not fixed-size", text)
        self.assertNotIn("Every scenario has the declared", text)

    def test_infeasible_gen_v2_scenarios_are_labelled(self) -> None:
        text = self.report(self.short_run(schema=2))
        self.assertIn("2 of 3 scenarios below the declared 5", text)
        self.assertIn("infeasible at the requested size", text)


class PlanIdentity(ReportTestCase):
    def test_both_schemas_report(self) -> None:
        for schema in (1, 2):
            self.report(Run(schema=schema, reps=2, warmup=1, families=("stream", "retain")))

    def test_documents_must_match_their_slot(self) -> None:
        for field, value, fragment in (
            ("seed", 7, "seed 7 instead of 20261220"),
            ("policy", "dynamic", "policy 'dynamic' instead of 'conservative'"),
            ("method", "B", "method 'B' instead of 'C'"),
            ("rep", 3, "rep 3 instead of 0"),
            ("workload", "grid", "workload 'grid' instead of 'ring'"),
        ):
            run = Run()
            run.docs[C_DOC][field] = value
            self.assertRefused(run, f"{C_DOC}: {fragment}")

    def test_swapped_method_documents_are_refused(self) -> None:
        run = Run()
        a, b = "smoke-sssp-ring-stream-A-rep0", "smoke-sssp-ring-stream-B-rep0"
        run.docs[a], run.docs[b] = run.docs[b], run.docs[a]
        self.assertRefused(run, "method 'B' instead of 'A'", "method 'A' instead of 'B'")

    def test_generator_change_is_refused(self) -> None:
        run = Run()
        run.docs[C_DOC]["generator"] = "gen-v1/splitmix64"
        self.assertRefused(run, "documents disagree on generator")
        run = Run()
        run.manifest["generator"] = "gen-v1"
        self.assertRefused(run, f"{C_DOC}: generator 'gen-v2' instead of 'gen-v1'")

    def test_report_lists_every_graph_size(self) -> None:
        run = Run(kinds=("sssp", "conn"))
        for d in run.docs.values():
            if d["kind"] == "conn":
                d["graph"]["edges"] = 21
        text = self.report(run)
        self.assertIn(
            "- Logical edges of the generated graphs (requested 30): shortest paths (directed): ring 30; "
            "connectivity (undirected): ring 21.",
            text,
        )
        self.assertIn("generator `gen-v2/splitmix64`, seed 20261220", text)

    def test_missing_first_record_is_refused(self) -> None:
        for schema in (1, 2):
            run = Run(schema=schema)
            del run.docs[C_DOC]["cohorts"][0]["records"][0]
            self.assertRefused(run, f"{C_DOC} cohort local: 2 records, 3 declared, 3 expected")

    def test_reordered_records_are_refused(self) -> None:
        for schema in (1, 2):
            run = Run(schema=schema)
            records = run.docs[C_DOC]["cohorts"][0]["records"]
            records[0], records[1] = records[1], records[0]
            self.assertRefused(run, f"{C_DOC} cohort local: 2 records measured other scenarios")

    def test_different_plans_of_the_same_shape_are_refused(self) -> None:
        run = Run()
        run.docs[C_DOC]["plan_digest"] = "another plan"
        self.assertRefused(run, "sssp/ring: documents measured different plans")
        run = Run()
        for r in run.records(C_DOC):
            r["scenario_digest"] += "-other"
        self.assertRefused(run, "records measured other scenarios")
        run = Run(schema=1)
        for r in run.records(C_DOC):
            r["changed"] += 1
        self.assertRefused(run, "records measured other scenarios")

    def test_record_count_must_match_the_retain_limit(self) -> None:
        run = Run(families=("stream", "retain"), scenarios=4)
        run.manifest["retain_limit"] = {"sssp": 2}
        self.assertRefused(run, "smoke-sssp-ring-retain-A-rep0 cohort local: 4 records, 4 declared, 2 expected")
        for d in run.docs.values():
            if d["family"] == "retain":
                for c in d["cohorts"]:
                    del c["records"][2:]
                    c.update(scenarios=2, memory=Run.memory(2, schema=2))
        self.report(run)

    def test_scenario_override_is_enforced(self) -> None:
        run = Run()
        run.manifest["scenario_override"] = 5
        self.assertRefused(run, "3 scenarios per cohort, the manifest overrides 5")


class EmptyRuns(ReportTestCase):
    def test_zero_or_negative_repetitions_are_refused(self) -> None:
        for reps in (0, -1):
            run = Run(reps=1)
            run.manifest["reps"] = reps
            self.assertRefused(run, f"{reps} measured repetitions: nothing was measured")

    def test_warmup_only_records_are_refused(self) -> None:
        run = Run(reps=1, warmup=1)
        run.manifest["reps"] = 0
        self.assertRefused(run, "0 measured repetitions")

    def test_empty_workload_sets_are_refused(self) -> None:
        for key in ("workloads", "kinds", "families", "methods"):
            run = Run()
            run.manifest[key] = []
            self.assertRefused(run, f"{key} []: no (or repeated) configurations")

    def test_cohorts_without_scenarios_are_refused(self) -> None:
        run = Run(scenarios=0)
        self.assertRefused(run, "10 vertices, 0 scenarios per cohort")

    def test_single_measured_repetition_still_reports(self) -> None:
        text = self.report(Run(reps=1, warmup=0))
        self.assertIn("0 warm-up + 1 measured repetitions", text)


class Compare(ReportTestCase):
    def compare(self, before: Run, after: Run) -> tuple[int, str]:
        self.problems(before)
        first = self.dir
        self.problems(after)
        return run_script(bench_report.main, str(self.dir), "--compare", str(first))

    def test_identical_setup_compares(self) -> None:
        after = Run()
        for d in after.docs.values():
            d["generator"] = "gen-v1/splitmix64"  # a schema-2 rerun of the schema-1 run's generator
        for r in after.records():
            half = r["branch_to_probe_ns"] // 2
            r["index_ns"] -= r["branch_to_probe_ns"] - half
            r["branch_to_probe_ns"] = half
        code, err = self.compare(Run(schema=1), after)
        self.assertEqual(code, 0, err)
        text = (self.dir / "compare.md").read_text(encoding="utf-8")
        self.assertIn("| sssp | C | 2 | 0.5", text)
        # The schema-1 run did different materialization work per method: no workflow totals.
        self.assertIn("Complete repeated workflow: not compared", text)
        self.assertNotIn("| A/C before → after |", text)
        code, err = self.compare(Run(), Run())
        self.assertEqual(code, 0, err)
        text = (self.dir / "compare.md").read_text(encoding="utf-8")
        self.assertIn("Complete repeated workflow (stream family), median total ms before → after:", text)
        self.assertIn("| A/C before → after |", text)
        code, err = self.compare(Run(schema=1), Run())
        self.assertIn("generator differs", err)

    def test_incompatible_runs_are_refused(self) -> None:
        def changed(**fields: Any) -> Run:
            run = Run()
            run.manifest.update(fields)
            return run

        def other_seed() -> Run:
            run = Run()
            run.manifest["seed"] = 1
            for d in run.docs.values():
                d["seed"] = 1
            return run

        def other_plans() -> Run:
            run = Run()
            for r in run.records():
                r["changed"] += 1
            return run

        for after, fragment in (
            (other_seed(), "seed differs"),
            (changed(processor="another CPU"), "processor differs"),
            (changed(cpu_count=64), "cpu_count differs"),
            (other_plans(), "sssp/ring: the runs measured different scenarios"),
            (Run(scenarios=4), "sssp/ring: the runs measured different scenarios"),
        ):
            code, err = self.compare(Run(), after)
            self.assertEqual(code, 1)
            self.assertIn(fragment, err)

    def test_unreportable_runs_are_not_compared(self) -> None:
        after = Run()
        after.records(C_DOC)[0]["mismatches"] = 1
        code, err = self.compare(Run(), after)
        self.assertEqual(code, 1)
        self.assertIn("after: smoke-sssp-ring-stream-C-rep0 cohort local: 1 oracle mismatches", err)


if __name__ == "__main__":
    unittest.main()
