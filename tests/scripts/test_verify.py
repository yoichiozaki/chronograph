"""Self-tests of scripts/verify.py: outputs that exit 0 without proving what a step promises must not
pass (fixture outputs follow cargo's and unittest's formats), the checks of the artifacts must refuse
defective ones, and the evidence fingerprint must change with every input."""

from __future__ import annotations

import contextlib
import hashlib
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import types
import unittest
import zipfile
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import verify

REAL_ROOT = Path(__file__).resolve().parents[2]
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
        # The output of crates/chronograph-gpu/tests/gpu.rs on a machine without an adapter.
        no_adapter = (
            "running 2 tests\ntest pagerank ... ignored, no GPU adapter\ntest bfs ... ignored, no GPU adapter\n\n"
            "no GPU adapter (no adapter for the default backends); set CHRONOGRAPH_REQUIRE_GPU=1 to make this "
            "a failure\n\ntest result: ok. 0 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out; "
            "finished in 0.01s\n" + CARGO_OK
        )
        problem, note = gpu.check(verify.cargo_test_counts(no_adapter), no_adapter)
        self.assertIsNone(problem)
        self.assertIn("allowed platform skip", note)
        self.assertIn("no adapter for the default backends", note)
        self.assertIn("neither a GPU adapter nor a skip reason", check(gpu, CARGO_OK) or "")
        # The reason alone is not enough: the kernel tests must be reported as ignored.
        unreported = "no GPU adapter (none); set CHRONOGRAPH_REQUIRE_GPU=1 to make this a failure\n" + CARGO_ZERO
        self.assertIn("neither a GPU adapter nor a skip reason", check(gpu, unreported + CARGO_OK) or "")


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

    def test_gil_skips_depend_on_the_interpreter_build(self) -> None:
        py = Path(sys.executable)
        gil = "no GIL to release" if verify.free_threaded(py) else "free-threaded CPython only"
        other = "free-threaded CPython only" if gil == "no GIL to release" else "no GIL to release"
        allowed = verify.python_suite_skips(py, numpy=True)
        self.assertEqual(allowed, frozenset({gil}))
        self.assertNotIn(other, allowed)
        self.assertIn("numpy is not installed", verify.python_suite_skips(py))
        self.assertIn("scipy is not installed", verify.python_suite_skips(py))


class Interpreters(unittest.TestCase):
    def test_gil_builds_are_requested_explicitly_from_3_14(self) -> None:
        # uv may answer a plain 3.14+ request with a free-threaded build.
        requests = {v: verify.uv_python_request(v) for v in verify.PYTHONS}
        self.assertEqual(
            requests,
            {
                "3.11": "3.11",
                "3.12": "3.12",
                "3.13": "3.13",
                "3.14": "3.14+gil",
                "3.15": "3.15+gil",
                "3.14t": "3.14t",
                "3.15t": "3.15t",
            },
        )

    def test_the_venv_interpreter_must_match_the_request(self) -> None:
        py = Path(sys.executable)
        here = f"{sys.version_info.major}.{sys.version_info.minor}"
        built = here + ("t" if verify.free_threaded(py) else "")
        self.assertTrue(verify.check_interpreter(py, built)[0])
        wrong_build = here if built.endswith("t") else here + "t"
        ok, note = verify.check_interpreter(py, wrong_build)
        self.assertFalse(ok)
        self.assertIn(f"the venv runs CPython {built}", note)
        self.assertFalse(verify.check_interpreter(py, "3.10")[0])


class InstalledArtifacts(unittest.TestCase):
    def test_installed_files_must_equal_the_artifact(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            wheel = root / "pkg-1.0-py3-none-any.whl"
            with zipfile.ZipFile(wheel, "w") as z:
                z.writestr("pkg/__init__.py", "new = True\n")
                z.writestr("pkg/sub/", "")
                z.writestr("pkg-1.0.dist-info/METADATA", "Name: pkg\n")
                z.writestr("pkg-1.0.dist-info/RECORD", "rewritten on install\n")
            expected = verify.wheel_files(wheel)
            self.assertEqual(sorted(expected), ["pkg-1.0.dist-info/METADATA", "pkg/__init__.py"])
            site = root / "site"
            (site / "pkg").mkdir(parents=True)
            (site / "pkg-1.0.dist-info").mkdir()
            (site / "pkg-1.0.dist-info" / "METADATA").write_bytes(b"Name: pkg\n")
            # A stale copy of an earlier build with the same file name.
            (site / "pkg" / "__init__.py").write_bytes(b"new = False\n")
            ok, note = verify.compare_installed(site, expected)
            self.assertFalse(ok)
            self.assertIn("1 of 2 installed files differ", note)
            self.assertIn("pkg/__init__.py", note)
            (site / "pkg" / "__init__.py").write_bytes(b"new = True\n")
            self.assertEqual(verify.compare_installed(site, expected), (True, "2 installed files equal the artifact's"))
            (site / "pkg-1.0.dist-info" / "METADATA").unlink()
            self.assertFalse(verify.compare_installed(site, expected)[0])
            self.assertFalse(verify.compare_installed(None, expected)[0])
            self.assertFalse(verify.compare_installed(site, {})[0])

    def test_sdist_package_files_are_read_by_installed_path(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            sdist = Path(tmp) / "chronograph_vg-1.0.tar.gz"
            with tarfile.open(sdist, "w:gz") as t:
                for name, data in [
                    ("chronograph_vg-1.0/python/chronograph/__init__.py", b"x = 1\n"),
                    ("chronograph_vg-1.0/python/chronograph/py.typed", b""),
                    ("chronograph_vg-1.0/crates/core/src/lib.rs", b"// not installed\n"),
                ]:
                    info = tarfile.TarInfo(name)
                    info.size = len(data)
                    t.addfile(info, io.BytesIO(data))
            self.assertEqual(
                verify.sdist_package_files(sdist),
                {"chronograph/__init__.py": b"x = 1\n", "chronograph/py.typed": b""},
            )


# A small checkout: inputs of the builds and checks, and what is none (generated output, the ledger).
INPUTS = {
    "pyproject.toml": '[project]\nname = "x"\nreadme = "README.md"\nlicense-files = ["LICENSE-*", "NOTICE.txt"]\n',
    "README.md": "readme\n",
    "LICENSE-MIT": "mit\n",
    "LICENSE-APACHE": "apache\n",
    "NOTICE.txt": "notices\n",
    "requirements-test.txt": "networkx==3.7\n",
    ".github/workflows/ci.yml": 'python: ["3.11", "3.15"]\n',
    ".gitignore": "/build/\n",
    "CHANGELOG.md": "changes\n",
    "docs/page.md": "page\n",
    "python/x.py": "x = 1\n",
    "site/demo/constellation/earth.json": '{"cities": [["Tokyo", 35.68, 139.69]]}\n',
    "site/demo/ontology/data/bundle.json": '{"seed": 7}\n',
    "site/playground/index.html": "<!doctype html>\n",
    "crates/a/src/lib.rs": "fn a() {}\n",
    "crates/a/tests/data/CRLF.nt": "<s> <p> <o> .\r\n",
}
NO_INPUTS = (
    "target/release/out",
    "crates/a/target/debug/out",
    "python/__pycache__/x.pyc",
    "tests/.venv/lib/y.py",
    "build/site/demo/ontology/data/bundle.json",
    "dist/x.whl",
    "STATUS.md",
)
# The files of the repository that no build and no check reads: whoever adds a file elsewhere decides
# whether it belongs here or to verify.FINGERPRINT_INPUTS.
UNREAD = re.compile(
    r"\.editorconfig|\.github/(CODEOWNERS|ISSUE_TEMPLATE/.*|PULL_REQUEST_TEMPLATE\.md|copilot-instructions\.md"
    r"|dependabot\.yml)|CHRONOGRAPH\.md|START_HERE\.md|STATUS\.md"
)


class Fingerprint(unittest.TestCase):
    """The evidence fingerprint changes with every input of the builds and the checks, and only with
    those, wherever the checkout lies."""

    def checkout(self, *above: str) -> Path:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name, *above)
        for name, text in {**INPUTS, **dict.fromkeys(NO_INPUTS, "generated\n")}.items():
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_bytes(text.encode())
        return root

    def test_every_input_and_only_inputs_change_it(self) -> None:
        first = verify.source_fingerprint(self.checkout())
        self.assertEqual(first["files"], len(INPUTS))
        for above in ((), ("target", "project"), (".venv",), ("__pycache__", "a", "b")):
            root = self.checkout(*above)
            self.assertEqual(verify.source_fingerprint(root), first, f"below {above}")
            seen = {first["sha256"]}
            for name, text in INPUTS.items():
                with self.subTest(changed=name, below=above):
                    (root / name).write_bytes(text.encode() + b"# changed\n")
                    changed = verify.source_fingerprint(root)["sha256"]
                    (root / name).write_bytes(text.encode())
                    self.assertNotIn(changed, seen)
                    seen.add(changed)
            for name in NO_INPUTS:
                (root / name).write_text("other output\n", encoding="utf-8")
            self.assertEqual(verify.source_fingerprint(root), first)

    def test_it_is_the_same_on_every_platform(self) -> None:
        # Names in the order of their characters (upper case first, unlike paths on Windows) and
        # bytes as they are: a test file that needs its CRLF is another input without them.
        root = self.checkout()
        names = sorted(INPUTS)
        self.assertNotEqual(names, sorted(names, key=str.lower))
        data = b"".join(name.encode() + b"\0" + INPUTS[name].encode() + b"\0" for name in names)
        self.assertEqual(verify.source_fingerprint(root)["sha256"], hashlib.sha256(data).hexdigest())

    def test_every_file_of_the_repository_is_covered_or_known_to_be_unread(self) -> None:
        listed = subprocess.run(["git", "ls-files", "-z"], cwd=REAL_ROOT, capture_output=True, check=True).stdout
        tracked = {name for name in listed.decode().split("\0") if name and (REAL_ROOT / name).is_file()}
        covered = set(verify.fingerprint_files(REAL_ROOT))
        self.assertEqual(sorted(name for name in tracked - covered if not UNREAD.fullmatch(name)), [])
        self.assertEqual(sorted(name for name in covered if UNREAD.fullmatch(name)), [])
        self.assertEqual([name for name in verify.fingerprint_inputs(REAL_ROOT) if not (REAL_ROOT / name).exists()], [])

    def test_a_directory_that_cannot_be_read_is_not_left_out(self) -> None:
        scandir = os.scandir

        def denied(path: str) -> Any:
            if Path(path).name == "src":
                raise PermissionError(path)
            return scandir(path)

        with mock.patch.object(os, "scandir", denied), self.assertRaises(PermissionError):
            verify.source_fingerprint(self.checkout())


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
