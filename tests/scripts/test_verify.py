"""Self-tests of the evidence gates of scripts/verify.py: outputs that exit 0 without proving what
a step promises must not pass. Fixture outputs follow cargo's and unittest's formats."""

from __future__ import annotations

import contextlib
import io
import json
import os
import subprocess
import sys
import tempfile
import types
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import verify

CARGO_ZERO = "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 6 filtered out\n"
CARGO_OK = (
    "running 2 tests\ntest a ... ok\ntest b ... ok\n\n"
    "test result: ok. 2 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
)
RULE = "-" * 70
ALL_SKIPPED = f"s\n{RULE}\nRan 1 test in 0.000s\n\nOK (skipped=1)\n"
FREE_THREADED_SKIP = (
    "test_gil_stays_disabled (test_threads.FreeThreading.test_gil_stays_disabled) ... "
    "skipped 'free-threaded CPython only'\n"
    "test_graph (test_api.Api.test_graph) ... ok\n"
    f"{'-' * 70}\n"
    "Ran 2 tests in 0.010s\n\nOK (skipped=1)\n"
)


def campaign_line(kind: str, histories: int) -> str:
    return (
        f"[campaign] {kind}_version_tree_histories: seed=20261220 histories_run={histories} edits=10 "
        "failing_edits=1 commits=5 sssp_incremental=1\n"
    )


def check(evidence: verify.Evidence, output: str, parse: object = verify.cargo_test_counts) -> str | None:
    counts = parse(output)  # type: ignore[operator]
    return evidence.check(counts, output)[0]


class CargoEvidence(unittest.TestCase):
    def test_zero_executed_tests_are_incomplete(self) -> None:
        self.assertIn("0 tests passed", check(verify.CargoTests(), CARGO_ZERO) or "")

    def test_unrecognized_output_is_incomplete(self) -> None:
        for output in ("", "error: could not compile", "test result: FAILED"):
            self.assertIn("no `test result:` summary", check(verify.CargoTests(), output) or "")

    def test_executed_tests_pass(self) -> None:
        self.assertIsNone(check(verify.CargoTests(), CARGO_OK))
        self.assertIn("at least 3 expected", check(verify.CargoTests(min_passed=3), CARGO_OK) or "")

    def test_gpu_tests_must_name_the_adapter_or_the_skip(self) -> None:
        gpu = verify.GpuTests()
        self.assertIsNone(check(gpu, 'GPU adapter: AdapterInfo { name: "lavapipe" }\n' + CARGO_OK))
        problem, note = gpu.check(verify.cargo_test_counts(CARGO_OK), "skipping GPU tests: no adapter\n" + CARGO_OK)
        self.assertIsNone(problem)
        self.assertIn("allowed platform skip", note)
        self.assertIn("neither a GPU adapter nor a skip reason", check(gpu, CARGO_OK) or "")


class UnittestEvidence(unittest.TestCase):
    def test_entirely_skipped_suite_is_incomplete(self) -> None:
        problem = check(verify.UnitTests(), ALL_SKIPPED, verify.unittest_counts)
        self.assertIn("no test executed (1 ran, 1 skipped)", problem or "")

    def test_unrecognized_or_missing_summary_is_incomplete(self) -> None:
        for output in ("", "Traceback (most recent call last):", "Ran 3 tests in 0.1s\n"):
            problem = check(verify.UnitTests(), output, verify.unittest_counts)
            self.assertIn("no unittest summary", problem or "")

    def test_no_tests_ran_is_incomplete(self) -> None:
        output = f"\n{RULE}\nRan 0 tests in 0.000s\n\nNO TESTS RAN\n"
        self.assertIn("no test executed", check(verify.UnitTests(), output, verify.unittest_counts) or "")

    def test_fixed_contracts_need_their_total(self) -> None:
        output = "Ran 7 tests in 1.0s\n\nOK\n"
        problem = check(verify.UnitTests(total=8), output, verify.unittest_counts)
        self.assertIn("7 tests ran, the suite has 8", problem or "")
        self.assertIsNone(check(verify.UnitTests(total=7), output, verify.unittest_counts))

    def test_only_recognized_skips_pass(self) -> None:
        allowed = verify.UnitTests(allowed_skips=frozenset({"free-threaded CPython only"}))
        problem, note = allowed.check(verify.unittest_counts(FREE_THREADED_SKIP), FREE_THREADED_SKIP)
        self.assertIsNone(problem)
        self.assertIn("1x 'free-threaded CPython only'", note)
        problem = check(verify.UnitTests(), FREE_THREADED_SKIP, verify.unittest_counts)
        self.assertIn("unexplained skips: ['free-threaded CPython only']", problem or "")

    def test_skips_without_reasons_are_unexplained(self) -> None:
        output = "Ran 3 tests in 0.1s\n\nOK (skipped=1)\n"
        problem = check(verify.UnitTests(allowed_skips=frozenset({"x"})), output, verify.unittest_counts)
        self.assertIn("1 tests skipped, 0 skip reasons", problem or "")

    def test_failures_and_details_are_parsed(self) -> None:
        counts = verify.unittest_counts("Ran 5 tests in 0.1s\n\nFAILED (failures=1, errors=2, skipped=1)\n")
        self.assertEqual((counts["failed"], counts["skipped"], counts["ran"]), (3, 1, 5))
        counts = verify.unittest_counts("Ran 4 tests in 0.1s\n\nOK (skipped=1, expected failures=2)\n")
        self.assertEqual((counts.get("failed"), counts["skipped"], counts["expected_failures"]), (None, 1, 2))
        counts = verify.unittest_counts("Ran 2 tests in 0.1s\n\nFAILED (unexpected successes=1)\n")
        self.assertEqual(counts["failed"], 1)

    def test_skip_reasons_are_read_from_verbose_output(self) -> None:
        output = 'test_a (m.C.test_a)\nDocstring line ... skipped "it\'s optional"\ntest_b (m.C.test_b) ... ok\n'
        self.assertEqual(verify.skip_reasons(output), ["it's optional"])


class CampaignEvidence(unittest.TestCase):
    def test_both_history_counters_are_required(self) -> None:
        campaign = verify.Campaign(histories=1000)
        complete = campaign_line("directed", 1000) + campaign_line("undirected", 1000) + CARGO_OK
        self.assertIsNone(check(campaign, complete, verify.campaign_counts))
        missing = campaign_line("directed", 1000) + CARGO_OK
        self.assertIn(
            "no [campaign] counters for the undirected histories",
            check(campaign, missing, verify.campaign_counts) or "",
        )
        short = campaign_line("directed", 1000) + campaign_line("undirected", 999) + CARGO_OK
        self.assertIn("999 undirected histories", check(campaign, short, verify.campaign_counts) or "")
        self.assertIn("0 tests passed", check(campaign, CARGO_ZERO, verify.campaign_counts) or "")


class RunnerGate(unittest.TestCase):
    """The runner reports a step that exits 0 without its evidence as INCOMPLETE, and fails the
    profile."""

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        for name, value in (("ROOT", root), ("EVIDENCE_ROOT", root / "evidence")):
            patcher = mock.patch.object(verify, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        self.runner = verify.Runner("selftest", dict(os.environ), "fixture")

    def run_step(self, output: str, **kwargs: object) -> verify.StepResult:
        argv = [sys.executable, "-c", f"import sys; sys.stdout.write({output!r})"]
        with contextlib.redirect_stdout(io.StringIO()):
            return self.runner.run("fixture step", argv, **kwargs)  # type: ignore[arg-type]

    def test_default_gates_apply_to_parsed_steps(self) -> None:
        self.assertEqual(self.run_step(CARGO_ZERO, parse=verify.cargo_test_counts).status, "INCOMPLETE")
        self.assertEqual(self.run_step(ALL_SKIPPED, parse=verify.unittest_counts).status, "INCOMPLETE")
        self.assertEqual(self.run_step("no summary", parse=verify.campaign_counts).status, "INCOMPLETE")
        ok = self.run_step(CARGO_OK, parse=verify.cargo_test_counts)
        self.assertEqual((ok.status, ok.counts["passed"]), ("PASS", 2))
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(self.runner.finish(), 1)

    def test_recognized_platform_skip_passes(self) -> None:
        evidence = verify.UnitTests(allowed_skips=frozenset({"free-threaded CPython only"}))
        step = self.run_step(FREE_THREADED_SKIP, parse=verify.unittest_counts, evidence=evidence)
        self.assertEqual(step.status, "PASS")
        self.assertIn("allowed skips", step.note)
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(self.runner.finish(), 0)

    def test_failures_stay_failures(self) -> None:
        output = "Ran 2 tests in 0.1s\n\nFAILED (failures=1)\n"
        self.assertEqual(self.run_step(output, parse=verify.unittest_counts).status, "FAIL")


class SiteTests(unittest.TestCase):
    """The quick profile runs tests/site with the tool environment, gated like every unittest suite."""

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.tests = root / "tests" / "site" / "test_build_site.py"
        for name, value in (("ROOT", root), ("EVIDENCE_ROOT", root / "evidence"), ("SITE_TESTS", self.tests)):
            patcher = mock.patch.object(verify, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        self.runner = verify.Runner("selftest", dict(os.environ), "fixture")

    def site_tests(self, body: str | None = None) -> verify.StepResult:
        if body is not None:
            self.tests.parent.mkdir(parents=True, exist_ok=True)
            self.tests.write_text(f"import unittest\n\n\nclass T(unittest.TestCase):\n{body}", encoding="utf-8")
        tools = mock.patch.object(verify, "tool_python", return_value=Path(sys.executable))
        with tools, contextlib.redirect_stdout(io.StringIO()):
            verify.site_tests(self.runner)
        return self.runner.results[-1]

    def test_absent_tests_are_skipped_with_the_reason(self) -> None:
        step = self.site_tests()
        self.assertEqual((step.status, step.mandatory), ("SKIPPED", False))
        self.assertEqual(step.note, "tests/site/test_build_site.py does not exist in this checkout")

    def test_tests_run_and_need_evidence(self) -> None:
        step = self.site_tests("    def test_page(self) -> None:\n        pass\n")
        self.assertEqual((step.status, step.counts.get("ran")), ("PASS", 1))
        skipped = "    @unittest.skip('markdown is not installed')\n    def test_page(self) -> None:\n        pass\n"
        self.assertEqual(self.site_tests(skipped).status, "INCOMPLETE")
        failing = "    def test_page(self) -> None:\n        self.fail()\n"
        self.assertEqual(self.site_tests(failing).status, "FAIL")


REAL_ROOT = Path(__file__).resolve().parents[2]


class DependencyChecks(unittest.TestCase):
    """Advisories and the license inventory cover every Cargo workspace, with attribution."""

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        patcher = mock.patch.object(verify, "ROOT", self.root)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.workspaces: list[tuple[str, Path]] = []
        for workspace, directory in (("root", "."), ("benchmark", "crates/bench"), ("GPU", "crates/gpu")):
            path = self.root / directory
            path.mkdir(parents=True, exist_ok=True)
            (path / "Cargo.lock").write_text("", encoding="utf-8")
            self.workspaces.append((workspace, path / "Cargo.toml"))
        self.packages = {
            "root": [("pyo3", "0.1.0", "MIT OR Apache-2.0"), ("libc", "0.2.0", "MIT OR Apache-2.0")],
            "benchmark": [("serde_json", "1.0.0", "MIT OR Apache-2.0"), ("libc", "0.2.0", "MIT OR Apache-2.0")],
            "GPU": [("wgpu", "26.0.0", "MIT OR Apache-2.0")],
        }
        self.failing: set[str] = set()

    def metadata(self, argv: list[str], **kwargs: Any) -> subprocess.CompletedProcess[str]:
        manifest = Path(argv[argv.index("--manifest-path") + 1])
        workspace = next(name for name, path in self.workspaces if path == manifest)
        if workspace in self.failing:
            return subprocess.CompletedProcess(argv, 101, "", "error: failed to download")
        packages: list[dict[str, Any]] = [
            {"name": n, "version": v, "license": lic, "source": "registry+https://github.com/rust-lang/crates.io-index"}
            for n, v, lic in self.packages[workspace]
        ]
        packages.append({"name": "chronograph-core", "version": "0.4.0", "license": "MIT", "source": None})
        return subprocess.CompletedProcess(argv, 0, json.dumps({"packages": packages}), "")

    def inventory(self) -> tuple[bool, str, list[dict[str, Any]]]:
        runner = types.SimpleNamespace(env={}, out_dir=self.root)
        with mock.patch.object(verify.subprocess, "run", side_effect=self.metadata):
            ok, note = verify.license_inventory(runner, self.workspaces)  # type: ignore[arg-type]
        return ok, note, json.loads((self.root / "licenses-cargo.json").read_text(encoding="utf-8"))

    def test_every_workspace_is_inventoried_with_attribution(self) -> None:
        ok, note, rows = self.inventory()
        self.assertTrue(ok, note)
        self.assertEqual(
            {row["name"]: row["workspaces"] for row in rows},
            {"libc": ["benchmark", "root"], "pyo3": ["root"], "serde_json": ["benchmark"], "wgpu": ["GPU"]},
        )
        self.assertIn("4 third-party crates (root 2, benchmark 2, GPU 1)", note)
        self.assertIn("wgpu 26.0.0: MIT OR Apache-2.0 [GPU]", note)

    def test_any_failing_or_flagged_workspace_fails(self) -> None:
        self.failing.add("GPU")
        ok, note, _ = self.inventory()
        self.assertFalse(ok)
        self.assertIn("GPU workspace: cargo metadata failed", note)
        self.failing.clear()
        self.packages["benchmark"].append(("copyleft", "1.0.0", "GPL-3.0-only"))
        ok, note, _ = self.inventory()
        self.assertFalse(ok)
        self.assertIn("copyleft", note)

    def test_lockfiles_outside_the_workspaces_fail(self) -> None:
        for directory in ("crates/other", "target/package/x", "build/stale"):
            (self.root / directory).mkdir(parents=True)
            (self.root / directory / "Cargo.lock").write_text("", encoding="utf-8")
        ok, note, _ = self.inventory()
        self.assertFalse(ok)
        self.assertIn("belongs to no verified workspace", note)
        self.assertIn("other", note)
        self.assertNotIn("package", note)
        self.assertNotIn("stale", note)

    def test_advisories_cover_every_lockfile_of_the_checkout(self) -> None:
        audited: list[Path] = []
        checks: list[str] = []
        runner = types.SimpleNamespace(
            run=lambda name, argv, **kwargs: audited.append(Path(argv[-1])),
            check=lambda name, fn: checks.append(name),
        )
        verify.dependency_checks(runner)  # type: ignore[arg-type]
        self.assertEqual(sorted(audited), verify.cargo_lockfiles(REAL_ROOT))
        self.assertEqual(len(audited), 3)
        self.assertEqual(len(checks), 1)


class LicensePolicy(unittest.TestCase):
    """Only reviewed licenses and exceptions pass; alternatives and combinations keep their meaning."""

    def test_reviewed_expressions_pass(self) -> None:
        # Every distinct expression of the three workspaces' lockfiles, and an approved alternative
        # next to copyleft ones.
        for expr in (
            "MIT OR Apache-2.0",
            "Apache-2.0 OR MIT",
            "MIT",
            "Apache-2.0",
            "Zlib",
            "ISC",
            "MIT/Apache-2.0",
            "Apache-2.0/MIT",
            "Zlib OR Apache-2.0 OR MIT",
            "BSD-2-Clause OR Apache-2.0 OR MIT",
            "MIT OR Apache-2.0 OR LGPL-2.1-or-later",
            "Apache-2.0 WITH LLVM-exception",
            "(MIT OR Apache-2.0) AND Unicode-3.0",
            "Unlicense OR MIT",
            "MIT OR GPL-3.0-only",
            "((MIT))",
        ):
            with self.subTest(expr=expr):
                self.assertIsNone(verify.license_review(expr))

    def test_unreviewed_licenses_and_exceptions_need_a_review(self) -> None:
        for expr, named in (
            ("LicenseRef-Custom", "LicenseRef-Custom"),
            ("EPL-2.0", "EPL-2.0"),
            ("CDDL-1.0", "CDDL-1.0"),
            ("MIT AND EPL-2.0", "EPL-2.0"),
            ("GPL-3.0-only", "GPL-3.0-only"),
            ("EPL-2.0 OR CDDL-1.0", "EPL-2.0, CDDL-1.0"),
            ("(MIT OR Apache-2.0) AND MPL-2.0", "MPL-2.0"),
            ("UNKNOWN", "UNKNOWN"),
            ("mit", "mit"),
            ("Apache-2.0+", "Apache-2.0+"),
            ("Apache-2.0 WITH Classpath-exception-2.0", "Apache-2.0 WITH Classpath-exception-2.0"),
            ("MIT WITH LLVM-exception", "MIT WITH LLVM-exception"),
            ("DocumentRef-spdx:LicenseRef-Mine", "DocumentRef-spdx:LicenseRef-Mine"),
        ):
            with self.subTest(expr=expr):
                self.assertEqual(verify.license_review(expr), f"not approved: {named}")

    def test_malformed_expressions_need_a_review(self) -> None:
        for expr in (
            "",
            "MIT OR",
            "OR MIT",
            "MIT AND AND Apache-2.0",
            "(MIT OR Apache-2.0",
            "MIT OR Apache-2.0)",
            "MIT Apache-2.0",
            "(MIT Apache-2.0)",
            "MIT WITH",
            "MIT, Apache-2.0",
            "MIT or Apache-2.0",
            "()",
        ):
            with self.subTest(expr=expr):
                self.assertTrue((verify.license_review(expr) or "").startswith("malformed SPDX expression"))
                self.assertFalse(verify.license_ok(expr))

    def test_alternatives_are_listed_separately(self) -> None:
        self.assertEqual(verify.license_terms("MIT OR Apache-2.0 OR LGPL-2.1-or-later"), (True, ["LGPL-2.1-or-later"]))
        self.assertEqual(verify.license_terms("MIT AND (EPL-2.0 OR CDDL-1.0)"), (False, ["EPL-2.0", "CDDL-1.0"]))


if __name__ == "__main__":
    unittest.main()
