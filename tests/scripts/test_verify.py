"""Self-tests of scripts/verify.py: outputs that exit 0 without proving what a step promises must not
pass (fixture outputs follow cargo's and unittest's formats), the checks of the artifacts must refuse
defective ones, and the evidence fingerprint must change with every input."""

from __future__ import annotations

import ast
import base64
import contextlib
import datetime
import functools
import hashlib
import importlib.machinery
import io
import json
import os
import re
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import tomllib
import types
import unittest
import venv
import warnings
import zipfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import dev_python
import release_checks
import verify
from _helpers import temporary_directory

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


class Frozen(datetime.datetime):
    """A clock that stands still, for runs that start in the same second."""

    @classmethod
    def now(cls, tz: datetime.tzinfo | None = None) -> Frozen:
        return cls(2026, 12, 27, 0, 0, 58, tzinfo=tz)


PROCESS_TREE = verify.process_tree


@contextlib.contextmanager
def immortal(*args: Any, **options: Any) -> Any:
    """A command with processes that nobody can end."""
    with PROCESS_TREE(*args, **options) as (proc, _):
        yield proc, lambda: None


def check(evidence: verify.Evidence, output: str, parse: object = verify.cargo_test_counts) -> str | None:
    counts = parse(output)  # type: ignore[operator]
    return evidence.check(counts, output)[0]


class Execute(unittest.TestCase):
    def test_a_timeout_ends_what_the_command_started_and_keeps_the_output(self) -> None:
        # The grandchild inherits the output, as a hanging test does from `cargo test`.
        script = (
            "import subprocess, sys\n"
            "child = 'import time; print(\"test a has been running\", flush=True); time.sleep(600)'\n"
            "subprocess.run([sys.executable, '-c', child])\n"
        )
        start = time.monotonic()
        output, code = verify.execute([sys.executable, "-c", script], REAL_ROOT, dict(os.environ), 5)
        self.assertLess(time.monotonic() - start, 60)
        self.assertIsNone(code)
        self.assertEqual(output.split("\n"), ["test a has been running", "", "[verify] TIMEOUT after 5s"])
        self.assertEqual(
            verify.execute([sys.executable, "-c", "print(1); exit(3)"], REAL_ROOT, dict(os.environ), 60), ("1\n", 3)
        )

    def left_behind(self, child: str, limit: float) -> tuple[str, int | None, float]:
        """The result of a command that starts `child` and ends without waiting for it, and the seconds it took."""
        script = f"import subprocess, sys\nsubprocess.Popen([sys.executable, '-c', {child!r}])\n"
        start = time.monotonic()
        output, code = verify.execute([sys.executable, "-c", script], REAL_ROOT, dict(os.environ), limit)
        return output, code, time.monotonic() - start

    def test_a_timeout_holds_for_what_the_command_leaves_behind(self) -> None:
        # The command is gone, but another process has its output: a test that hangs after `cargo test` crashed.
        child = "import time; print('early', flush=True); time.sleep(40); print('late', flush=True)"
        output, code, seconds = self.left_behind(child, 5)
        self.assertLess(seconds, 30)
        self.assertIsNone(code)
        ended = "the command had ended (exit code 0), a process that it left behind had not"
        # It is really gone, or the output would say that it may still run.
        self.assertEqual(output, f"early\n\n[verify] TIMEOUT after 5s: {ended}")
        # Within the limit its output belongs to the command.
        late = "import sys, time; time.sleep(1); sys.stdout.buffer.write(b'\\xc3\\xa9 \\xff\\r\\n')"
        self.assertEqual(self.left_behind(late, 60)[:2], ("\u00e9 \ufffd\n", 0))

    def test_a_process_that_cannot_be_ended_does_not_hold_up_the_result(self) -> None:
        with (
            tempfile.TemporaryDirectory() as tmp,
            mock.patch.object(verify, "process_tree", immortal),
            mock.patch.object(verify, "ENDING", 1),
        ):
            # It ends with the directory.
            wait = f"while pathlib.Path({tmp!r}).exists():\n    time.sleep(0.05)\n"
            output, code, seconds = self.left_behind(f"import pathlib, time\nprint('early', flush=True)\n{wait}", 5)
        self.assertLess(seconds, 30)
        self.assertIsNone(code)
        self.assertTrue(output.startswith("early\n\n[verify] TIMEOUT after 5s: the command had ended"), output)
        self.assertTrue(output.endswith("could not be ended within 1s and may still run"), output)

    def test_a_command_of_the_script_itself_has_a_limit_too(self) -> None:
        script = "import sys; print('\u00e9'); print('a warning', file=sys.stderr); sys.exit(3)"
        done = verify.capture([sys.executable, "-I", "-X", "utf8", "-c", script])
        self.assertEqual((done.stdout, done.stderr, done.returncode), ("\u00e9\n", "a warning\n", 3))
        hanging = "import sys, time; print('locked', file=sys.stderr, flush=True); time.sleep(600)"
        with (
            mock.patch.object(verify, "COMMAND_LIMIT", 3),
            self.assertRaisesRegex(TimeoutError, r"(?s)time\.sleep\(600\).*\nlocked\n.*TIMEOUT after 3s"),
        ):
            verify.capture([sys.executable, "-c", hanging])

    def test_the_errors_are_open_as_long_as_a_process_has_them(self) -> None:
        # The command is gone and nobody has its output, but another process has its errors.
        def leave(child: str) -> subprocess.CompletedProcess[str]:
            start = f"subprocess.Popen([sys.executable, '-c', {child!r}], stdout=subprocess.DEVNULL)"
            return verify.capture([sys.executable, "-c", f"import subprocess, sys\n{start}\n"])

        early = "import sys, time; print('early', file=sys.stderr, flush=True); time.sleep(40)"
        with mock.patch.object(verify, "COMMAND_LIMIT", 5), self.assertRaises(TimeoutError) as caught:
            leave(early)
        ended = "the command had ended (exit code 0), a process that it left behind had not"
        # It is really gone, or the text would say that it may still run.
        self.assertRegex(str(caught.exception), rf"\nearly\n\n\[verify\] TIMEOUT after 5s: {re.escape(ended)}$")
        # Within the limit its errors belong to the command.
        late = "import sys, time; time.sleep(1); sys.stderr.buffer.write(b'\\xc3\\xa9 \\xff\\r\\n')"
        done = leave(late)
        self.assertEqual((done.stdout, done.stderr, done.returncode), ("", "\u00e9 \ufffd\n", 0))

    def test_a_command_may_write_more_than_a_pipe_holds_to_either_side(self) -> None:
        loud = "import sys; sys.stderr.write('e' * 10**6); sys.stdout.write('o' * 10**6); sys.stderr.write('!')"
        with mock.patch.object(verify, "COMMAND_LIMIT", 60):
            done = verify.capture([sys.executable, "-c", loud])
        self.assertEqual((done.stdout, done.stderr, done.returncode), ("o" * 10**6, "e" * 10**6 + "!", 0))

    def test_no_command_starts_without_a_limit(self) -> None:
        for name in ("verify.py", "mutation_controls.py"):
            tree = ast.parse((REAL_ROOT / "scripts" / name).read_text(encoding="utf-8"))
            starting = {
                function.name
                for function in ast.walk(tree)
                if isinstance(function, ast.FunctionDef)
                for node in ast.walk(function)
                if isinstance(node, ast.Call)
                and re.match(
                    r"subprocess\.(?!CompletedProcess|TimeoutExpired)|os\.(system|popen)", ast.unparse(node.func)
                )
            }
            self.assertEqual(starting, {"process_tree"} if name == "verify.py" else set())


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
        self.assertEqual(verify.python_suite_skips("3.13", numpy=True), {"free-threaded CPython only"})
        self.assertEqual(verify.python_suite_skips("3.14t", numpy=True), {"no GIL to release"})
        self.assertIn("numpy is not installed", verify.python_suite_skips("3.12"))
        self.assertIn("scipy is not installed", verify.python_suite_skips("3.12"))


class TestRequirements(unittest.TestCase):
    """The matrix of docs/verification.md against requirements-test.txt, the skips that the gate accepts
    and those that the Python tests know."""

    def setUp(self) -> None:
        guide = (REAL_ROOT / "docs" / "verification.md").read_text(encoding="utf-8")
        section = guide.split("\n### Test requirements by interpreter\n")[1].split("\n## ")[0]
        table = [row.strip("|").split("|") for row in section.splitlines() if row.startswith("|")]
        header, _, *self.rows = [[cell.strip() for cell in row] for row in table]
        self.columns = {version: i for i, cell in enumerate(header) for version in re.findall(r"3\.\d+t?", cell)}

    def test_every_interpreter_has_its_requirements_and_skips(self) -> None:
        self.assertEqual(set(self.columns), set(verify.PYTHONS))
        lines = (REAL_ROOT / "requirements-test.txt").read_text(encoding="utf-8").splitlines()
        pin = re.compile(r'([\w-]+)==[\w.]+(?:; python_version (==|>=|<) "3\.(\d+)")?')
        pins = [match.groups() for line in lines if line and not line.startswith("#") if (match := pin.fullmatch(line))]
        self.assertEqual(len(pins), sum(bool(line) and not line.startswith("#") for line in lines))
        holds = {"==": int.__eq__, ">=": int.__ge__, "<": int.__lt__}
        for version, column in self.columns.items():
            minor = int(version.removesuffix("t").split(".")[1])
            installed = {name for name, test, bound in pins if test is None or holds[test](minor, int(bound))}
            for row in self.rows:
                for package in re.findall(
                    r"\b(NetworkX|rdflib|owlrl|pyshacl|NumPy|SciPy|PyArrow|Polars|pandas|DuckDB|pytest)\b", row[0]
                ):
                    with self.subTest(version, package=package):
                        self.assertEqual(row[column] == "required", package.lower() in installed)
            skips = {reason for row in self.rows for reason in re.findall(r"`([^`]+)`", row[column])}
            allowed = verify.python_suite_skips(version, numpy=version == verify.NUMPY_PYTHON)
            self.assertEqual(skips, allowed, version)

    def test_nothing_follows_the_end_of_a_test_file(self) -> None:
        """What stands behind the call of ``main`` belongs to the ``if`` or comes too late, and never runs."""
        guard = 'if __name__ == "__main__":'
        for path in sorted((verify.ROOT / "tests").glob("*/test_*.py")):
            _, found, rest = path.read_text(encoding="utf-8").partition(f"\n{guard}\n")
            with self.subTest(path.name):
                self.assertEqual(rest, "    unittest.main()\n" if found else "")

    def test_the_python_tests_skip_for_no_other_reason(self) -> None:
        reasons = set()
        for file in (REAL_ROOT / "tests" / "python").glob("*.py"):
            for node in ast.walk(ast.parse(file.read_text(encoding="utf-8"))):
                if (
                    isinstance(node, ast.Call)
                    and isinstance(node.func, ast.Attribute)
                    and node.func.attr in ("skip", "skipTest", "skipIf", "skipUnless")
                    and isinstance(node.args[-1], ast.Constant)
                ):
                    reasons.add(node.args[-1].value)
        self.assertGreater(len(reasons), 6)
        packages = {word.lower() for row in self.rows for word in re.findall(r"\w+", row[0])}
        listed = {reason for row in self.rows for cell in row[1:] for reason in re.findall(r"`([^`]+)`", cell)}
        for reason in sorted(reasons):
            # The matrix has every package; where it requires one, its absence is no reason to skip.
            package = reason.removesuffix(" is not installed")
            self.assertIn(package, listed if package == reason else packages, reason)


class Tables(unittest.TestCase):
    def test_a_row_with_more_cells_than_its_header_is_reported(self) -> None:
        table = "| a | b |\n|---|---|\n| 1 | `x \\| y` |\n"
        for text, problem in (
            (f"{table}\n```text\n| 1 | 2 | 3 |\n```\n\n| a |\n|---|\n| 1 |\n", "2 tables"),
            (f"{table}| 1 | 2 | 3 |\n", "page.md:4: 3 cells, the header has 2"),
            (f"{table}| 1 | |x| |\n", "page.md:4: 4 cells, the header has 2"),
            (f"{table}| 1 |\n", "page.md:4: 1 cells, the header has 2"),
        ):
            with self.subTest(text), tempfile.TemporaryDirectory() as tmp:
                (Path(tmp) / "page.md").write_text(text, encoding="utf-8")
                with (
                    mock.patch.object(verify, "ROOT", Path(tmp)),
                    mock.patch.object(verify, "MARKDOWN_PAGES", ("page.md",)),
                ):
                    self.assertEqual(verify.check_markdown_tables(), (problem == "2 tables", problem))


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
        built = verify.this_python()
        here = built.removesuffix("t")
        self.assertTrue(verify.check_interpreter(py, built)[0])
        wrong_build = here if built.endswith("t") else here + "t"
        ok, note = verify.check_interpreter(py, wrong_build)
        self.assertFalse(ok)
        self.assertIn(f"the venv runs CPython {built}", note)
        self.assertFalse(verify.check_interpreter(py, "3.10")[0])


class InstalledArtifacts(unittest.TestCase):
    def test_debug_build_replaces_old_packages(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            packages = Path(directory)
            library = packages / "lib_native.so"
            library.write_bytes(b"extension")
            for name in ("chronograph", "_chronograph_networkx"):
                (packages / name).mkdir()
                (packages / name / "obsolete.py").touch()
            dev_python.assemble(library, packages)
            for name in ("chronograph", "_chronograph_networkx"):
                self.assertTrue((packages / name / "__init__.py").is_file())
                self.assertFalse((packages / name / "obsolete.py").exists())

    def test_debug_extension_uses_the_interpreters_suffix(self) -> None:
        suffix = ".cpython-314t-x86_64-linux-gnu.so"
        with (
            tempfile.TemporaryDirectory() as directory,
            mock.patch.object(verify.sysconfig, "get_config_var", return_value=suffix) as config,
        ):
            packages = Path(directory)
            library = packages / "lib_native.so"
            library.write_bytes(b"extension")
            dev_python.assemble(library, packages)
            self.assertEqual((packages / "chronograph" / ("_native" + suffix)).read_bytes(), b"extension")
            config.assert_called_with("EXT_SUFFIX")

    def test_shared_target_uses_the_native_library_of_this_system(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            debug = Path(directory) / "debug"
            debug.mkdir()
            systems = [
                ("posix", "linux", "lib_native.so"),
                ("posix", "darwin", "lib_native.dylib"),
                ("nt", "win32", "_native.dll"),
            ]
            for _, _, name in systems:
                (debug / name).touch()
            for system, platform, name in systems:
                env = {"CARGO_TARGET_DIR": directory}
                with (
                    self.subTest(platform=platform),
                    mock.patch.object(verify, "os", types.SimpleNamespace(name=system)),
                    mock.patch.object(sys, "platform", platform),
                    mock.patch.object(verify, "toolchain_environment", return_value=(env, None)),
                    mock.patch("subprocess.run", return_value=subprocess.CompletedProcess([], 0)),
                    mock.patch.object(dev_python, "assemble") as assemble,
                ):
                    self.assertEqual(dev_python.main([]), 0)
                    assemble.assert_called_once_with(debug / name, dev_python.PACKAGES)
                    self.assertEqual(verify.native_library(debug), debug / name)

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

    def test_the_source_distribution_is_unpacked_with_the_compiler_of_the_repository(self) -> None:
        top = verify.release_name()
        files = {f"{top}/pyproject.toml": b"[project]\n", f"{top}/crates/core/src/lib.rs": b"// Rust\n"}
        with tempfile.TemporaryDirectory() as tmp:
            sdist = Path(tmp) / f"{top}.tar.gz"
            with tarfile.open(sdist, "w:gz") as t:
                for name, data in files.items():
                    info = tarfile.TarInfo(name)
                    info.size = len(data)
                    t.addfile(info, io.BytesIO(data))
            source = verify.unpack_sdist(sdist, Path(tmp) / "a place")
            unpacked = {
                p.relative_to(source.parent).as_posix(): p.read_bytes() for p in source.rglob("*") if p.is_file()
            }
        self.assertEqual(source.name, top)
        toolchain = (verify.ROOT / "rust-toolchain.toml").read_bytes()
        self.assertEqual(unpacked, {**files, f"{top}/rust-toolchain.toml": toolchain})


class RepositoryFiles(unittest.TestCase):
    """The files that belong into the packages are those of the repository, not all that lie in its directories."""

    def test_git_says_which_files_these_are(self) -> None:
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(verify, "ROOT", Path(tmp)):
            files = {
                "pyproject.toml": "[project]\n",
                "python/pkg/__init__.py": "x = 1\n",
                "python/pkg/data/\u00e9.txt": "text\n",
                "python/pkgs.py": "",
                "LICENSE-MIT": "MIT\n",
            }
            stray = {"python/pkg/scratch.py": "y = 2\n", "python/pkg/__pycache__/x.pyc": ""}
            for name, text in (files | stray).items():
                (Path(tmp) / name).parent.mkdir(parents=True, exist_ok=True)
                (Path(tmp) / name).write_text(text, encoding="utf-8", newline="\n")
            for command in (["init", "-q"], ["-c", "core.autocrlf=false", "add", *files]):
                subprocess.run(["git", "-C", tmp, *command], check=True, capture_output=True)
            package = {"python/pkg/__init__.py": b"x = 1\n", "python/pkg/data/\u00e9.txt": b"text\n"}
            self.assertEqual(verify.repository_files("python/pkg"), package)
            self.assertEqual(verify.repository_files("python/pkg", "LICENSE-MIT"), {**package, "LICENSE-MIT": b"MIT\n"})
            # A source archive has no list of its files: all count but what the builds and the tests leave.
            with mock.patch.object(verify.shutil, "which", return_value=None):
                self.assertEqual(
                    verify.repository_files("python/pkg"), {**package, "python/pkg/scratch.py": b"y = 2\n"}
                )

    def test_the_package_has_what_it_imports(self) -> None:
        files = verify.repository_files(*verify.PY_PACKAGES)
        self.assertIn("python/chronograph/py.typed", files)
        for name, text in files.items():
            for module in re.findall(rb"^from \.(\w+) import|^from chronograph\.([\w.]+) import", text, re.MULTILINE):
                found = f"python/chronograph/{b''.join(module).decode().replace('.', '/')}"
                places = {f"{found}.py", f"{found}.pyi", f"{found}/__init__.py"}
                self.assertTrue(places & files.keys(), f"{name}: {found}")


def record(files: dict[str, bytes], path: str) -> bytes:
    """The RECORD of a wheel with these files, itself at `path`."""
    rows = [
        f"{name},sha256={base64.urlsafe_b64encode(hashlib.sha256(data).digest()).decode().rstrip('=')},{len(data)}"
        for name, data in files.items()
    ]
    return "\n".join([*rows, f"{path},,"]).encode()


class ArtifactMetadata(unittest.TestCase):
    """The wheel and the source distribution pass with the headers that maturin writes for this project and the files
    of a small repository, and fail, naming the header or the file, with any other, repeated or missing one."""

    def setUp(self) -> None:
        project = tomllib.loads((REAL_ROOT / "pyproject.toml").read_text(encoding="utf-8"))["project"]
        self.release = f"chronograph_vg-{project['version']}"
        self.info = f"{self.release}.dist-info"
        self.metadata = [
            "Metadata-Version: 2.4",
            "Name: chronograph-vg",
            f"Version: {project['version']}",
            *(f"Classifier: {classifier}" for classifier in project["classifiers"]),
            *(f"License-File: {name}" for name in ("LICENSE-MIT", "LICENSE-APACHE", "THIRD-PARTY-NOTICES.txt")),
            f"Summary: {project['description']}",
            f"Keywords: {','.join(project['keywords'])}",
            "License-Expression: MIT OR Apache-2.0",
            "Requires-Python: >=3.11",
            "Description-Content-Type: text/markdown; charset=UTF-8; variant=GFM",
            *(f"Project-URL: {label}, {url}" for label, url in project["urls"].items()),
        ]
        self.entry_points = verify.entry_points_text()
        package = ("__init__.py", "_arrow.py", "_native.pyi", "py.typed", "sub/__init__.py")
        core = ("Cargo.toml", "src/lib.rs", "tests/tck.rs", "tests/data/tck/LICENSE", "tests/data/tck/Match1.feature")
        top = ("pyproject.toml", "Cargo.lock", "Cargo.toml", "python/README.md")
        self.repository = {
            name: f"{name}\n".encode()
            for name in (
                *(f"python/chronograph/{name}" for name in package),
                "python/_chronograph_networkx/__init__.py",
                *(f"crates/chronograph-core/{name}" for name in core),
                "crates/chronograph-python/src/lib.rs",
                *top,
                *verify.LICENSE_FILES,
            )
        }
        self.enterContext(mock.patch.object(verify, "repository_files", self.at))

    def at(self, *places: str) -> dict[str, bytes]:
        below = tuple(f"{place}/" for place in places)
        return {name: x for name, x in self.repository.items() if name in places or name.startswith(below)}

    def write_wheel(
        self,
        metadata: list[str] | None = None,
        tags: tuple[str, ...] = ("cp311-abi3-win_amd64",),
        name: str = "cp311-abi3-win_amd64",
        module: str = "_native.pyd",
        info: str | None = None,
        description: str | None = None,
        changed: dict[str, bytes | None] | None = None,
        twice: tuple[str, ...] = (),
        compression: int = zipfile.ZIP_DEFLATED,
        around: tuple[bytes, bytes] = (b"", b""),
    ) -> Path:
        """The description says everything that the headers must say: only headers count.
        RECORD has the files as `changed` leaves them, unless it is there."""
        info = info or self.info
        headers = "\n".join(self.metadata if metadata is None else metadata)
        body = "\n".join(self.metadata) if description is None else description
        wheel = ["Wheel-Version: 1.0", "Generator: maturin (1.16.0)", "Root-Is-Purelib: false"]
        files: dict[str, bytes | None] = {
            **{name.removeprefix("python/"): x for name, x in self.at(*verify.PY_PACKAGES).items()},
            f"chronograph/{module}": b"machine code",
            f"{info}/METADATA": f"{headers}\n\n{body}\n".encode(),
            f"{info}/WHEEL": "\n".join([*wheel, *(f"Tag: {tag}" for tag in tags), ""]).encode(),
            **{f"{info}/licenses/{name}": x for name, x in self.at(*verify.LICENSE_FILES).items()},
            f"{info}/sboms/chronograph-python.cyclonedx.json": b"{}",
            f"{info}/entry_points.txt": self.entry_points.encode(),
        }
        files |= changed or {}
        written = {name: x for name, x in files.items() if x is not None}
        if f"{info}/RECORD" not in files:
            written[f"{info}/RECORD"] = record(written, f"{info}/RECORD")
        self.files = written
        file = io.BytesIO()
        with zipfile.ZipFile(file, "w", compression) as z, warnings.catch_warnings():
            warnings.filterwarnings("ignore", "Duplicate name")
            for file_name in (*written, *twice):
                z.writestr(file_name, written[file_name])
        path = temporary_directory(self) / f"{self.release}-{name}.whl"
        path.write_bytes(around[0] + file.getvalue() + around[1])
        return path

    def wheel(self, metadata: list[str] | None = None, *, family: str = "abi3", **options: Any) -> str | None:
        return self.problems(verify.check_wheel(self.write_wheel(metadata, **options), family))

    def problems(self, result: tuple[bool, str]) -> str | None:
        ok, details = result
        first = details.splitlines()[0]
        self.assertEqual(ok, not first.startswith("PROBLEMS: "))
        return None if ok else first

    def test_release_wheel_needs_the_exact_target_even_when_its_tags_agree(self) -> None:
        target = "manylinux_2_28_x86_64"
        for platform in (target, "linux_x86_64", "manylinux_2_28_aarch64", f"{target}.linux_x86_64"):
            with self.subTest(platform):
                tags = tuple(f"cp311-abi3-{part}" for part in platform.split("."))
                wheel = self.write_wheel(tags=tags, name=f"cp311-abi3-{platform}", module="_native.abi3.so")
                if platform == target:
                    release_checks.check_wheel(wheel, "abi3", target, [])
                else:
                    with self.assertRaisesRegex(ValueError, target):
                        release_checks.check_wheel(wheel, "abi3", target, [])

    def test_release_wheel_rejects_stale_files_even_with_a_matching_record(self) -> None:
        for name in ("chronograph/_arrow.py", f"{self.info}/licenses/LICENSE-MIT"):
            wheel = self.write_wheel(changed={name: b"old\n"})
            with self.subTest(name), self.assertRaisesRegex(ValueError, re.escape(name)):
                release_checks.check_wheel(wheel, "abi3", "win_amd64", [])

    def test_release_wheel_size_limit_applies_to_the_upload(self) -> None:
        wheel = self.write_wheel()
        size = wheel.stat().st_size
        with mock.patch.object(release_checks, "PYPI_FILE_LIMIT", size):
            release_checks.check_wheel(wheel, "abi3", "win_amd64", [])
        with mock.patch.object(release_checks, "PYPI_FILE_LIMIT", size - 1), self.assertRaisesRegex(ValueError, "PyPI"):
            release_checks.check_wheel(wheel, "abi3", "win_amd64", [])

    def test_release_wheel_reports_a_truncated_archive(self) -> None:
        wheel = self.write_wheel()
        wheel.write_bytes(wheel.read_bytes()[:-22])
        with self.assertRaisesRegex(ValueError, re.escape(wheel.name)):
            release_checks.check_wheel(wheel, "abi3", "win_amd64", [])

    def test_release_wheel_rejects_build_paths_in_the_extension(self) -> None:
        for leak in (
            b"/opt/custom-builder/crates/src/lib.rs",
            b"/home/runner/work/repo/src/lib.rs",
            b"/Users/builder/.cargo/registry/src/lib.rs",
            rb"D:\a\repo\target\release\module.pdb",
            r"C:\Users\builder\src\lib.rs".encode("utf-16-le"),
        ):
            wheel = self.write_wheel(changed={"chronograph/_native.pyd": b"\xff\0" + leak + b"\0"})
            with self.subTest(leak), self.assertRaisesRegex(ValueError, "build path"):
                release_checks.check_wheel(wheel, "abi3", "win_amd64", [Path("/opt/custom-builder")])

    def test_only_the_declared_musllinux_repair_may_accompany_the_extension(self) -> None:
        target = "musllinux_1_2_x86_64"
        tag = f"cp311-abi3-{target}"
        library = "chronograph_vg.libs/libgcc_s-1234abcd.so.1"
        sbom = f"{self.info}/sboms/auditwheel.cdx.json"
        files: dict[str, bytes | None] = {
            "chronograph/_native.abi3.so": b"libgcc_s-1234abcd.so.1",
            library: b"\x7fELF",
            sbom: b'{"bomFormat":"CycloneDX","components":[{"name":"chronograph-vg"},{"name":"libgcc"}]}',
        }
        for changes in ({}, {library: b"\x7fELF/tmp/build"}, {sbom: None}, {library + ".extra": b"other"}):
            wheel = self.write_wheel(tags=(tag,), name=tag, module="_native.abi3.so", changed=files | changes)
            self.assertFalse(verify.check_wheel(wheel)[0])
            if changes:
                with self.subTest(changes=changes), self.assertRaises(ValueError):
                    release_checks.check_wheel(wheel, "abi3", target, [])
            else:
                release_checks.check_wheel(wheel, "abi3", target, [])

    def test_every_other_header_is_a_problem_that_names_it(self) -> None:
        self.assertIsNone(self.wheel())
        for old, new in (
            ("Name: ", "Name: chronograph-vg-test"),
            ("Name: ", "Name: chronograph"),
            ("Version: ", f"Version: {self.release.split('-')[1]}.post1"),
            ("Requires-Python: ", "Requires-Python: >=3.11,<3.12"),
            ("Requires-Python: ", "Requires-Python: >=3.10"),
            ("License-Expression: ", "License-Expression: MIT OR Apache-2.0 OR BSD-3-Clause"),
            ("License-File: LICENSE-MIT", "License-File: LICENSE"),
            ("Summary: ", "Summary: Versioned graphs"),
            ("Project-URL: Source", "Project-URL: Source, https://example.org/"),
        ):
            header = old.split(":")[0]
            index = next(i for i, line in enumerate(self.metadata) if line.startswith(old))
            changed = [*self.metadata[:index], new, *self.metadata[index + 1 :]]
            missing = [*self.metadata[:index], *self.metadata[index + 1 :]]
            for what, metadata in (("changed", changed), ("missing", missing), ("repeated", [*self.metadata, new])):
                with self.subTest(header=header, what=what):
                    self.assertRegex(self.wheel(metadata) or "", rf"PROBLEMS: METADATA: {header} is \[")
                    self.assertRegex(self.sdist(metadata) or "", rf"PROBLEMS: PKG-INFO: {header} is \[")
        self.assertIn("METADATA: Requires-Dist is", self.wheel([*self.metadata, "Requires-Dist: numpy"]) or "")

    def test_the_tags_are_those_of_the_file_name(self) -> None:
        abi3t, manylinux = "cp315-abi3.abi3t-win_amd64", "cp311-abi3-manylinux_2_17_x86_64.manylinux2014_x86_64"
        both = ("cp315-abi3-win_amd64", "cp315-abi3t-win_amd64")
        self.assertIsNone(self.wheel(tags=both, name=abi3t, family="abi3t"))
        self.assertIsNone(self.wheel(tags=both[::-1], name=abi3t, family="abi3t"))
        expanded = tuple(f"cp311-abi3-{platform}" for platform in manylinux.split("-")[2].split("."))
        self.assertIsNone(self.wheel(tags=expanded, name=manylinux, module="_native.abi3.so"))
        for tags, name, family in (
            (("cp312-cp312-win32",), "cp311-abi3-win_amd64", "abi3"),
            (("cp311-abi3-win32",), "cp311-abi3-win_amd64", "abi3"),
            ((), "cp311-abi3-win_amd64", "abi3"),
            (("cp311-abi3-win_amd64",) * 2, "cp311-abi3-win_amd64", "abi3"),
            (("cp311-abi3-win_amd64", "cp310-abi3-win_amd64"), "cp311-abi3-win_amd64", "abi3"),
            (both[:1], abi3t, "abi3t"),
            (("cp315-abi3.abi3t-win_amd64",), abi3t, "abi3t"),
            (expanded[:1], manylinux, "abi3"),
        ):
            with self.subTest(tags=tags, name=name):
                self.assertIn("WHEEL: Tag is", self.wheel(tags=tags, name=name, family=family) or "")

    def test_the_file_name_has_one_reading(self) -> None:
        self.assertIn("file name", self.wheel(tags=("cp315-abi3-win32",), name="cp315-abi3-win32") or "")
        for name in (
            "cp311-abi3-cp312-cp312-win32",  # tags after the tags, those of another interpreter
            "cp312-cp312-cp311-abi3-win_amd64",
            "cp311-abi3-win_amd64-win_amd64",
            "1-cp311-abi3-win_amd64",  # a build number
            "cp311-abi3-any",  # no platform of native code
            "cp311-abi3-win_amd64.any",
            "cp311-abi3-win_amd64.",
            "cp311-abi3-",
            "cp311-abi3",
            "py3-none-any",
        ):
            with self.subTest(name):
                # WHEEL agrees with the last three parts, whatever they are.
                tag = "-".join(name.split("-")[-3:])
                self.assertRegex(
                    self.wheel(tags=(tag,), name=name) or "", f"^PROBLEMS: file name .*-{name}.whl is not "
                )

    def test_the_extension_module_is_one_for_the_tags(self) -> None:
        modules = {
            "cp311-abi3-win_amd64": "_native.pyd",
            "cp311-abi3-linux_x86_64": "_native.abi3.so",
            "cp311-abi3-macosx_11_0_arm64": "_native.abi3.so",
            "cp314-cp314t-win_amd64": "_native.cp314t-win_amd64.pyd",
            "cp314-cp314t-linux_aarch64": "_native.cpython-314t-aarch64-linux-gnu.so",
            "cp314-cp314t-macosx_11_0_arm64": "_native.cpython-314t-darwin.so",
            "cp315-abi3.abi3t-win_amd64": "_native.pyd",
            "cp315-abi3.abi3t-manylinux_2_28_x86_64": "_native.abi3t-x86_64-linux-gnu.so",
            "cp315-abi3.abi3t-macosx_11_0_arm64": "_native.abi3t-darwin.so",
        }
        for name, own in modules.items():
            python, abi, platform = name.split("-")
            wheel = functools.partial(
                self.wheel,
                tags=tuple(f"{python}-{part}-{platform}" for part in abi.split(".")),
                name=name,
                family={"cp311": "abi3", "cp314": "cp314t", "cp315": "abi3t"}[python],
            )
            self.assertIsNone(wheel(module=own), name)
            for other in {*modules.values(), "_native.dll"} - {own}:
                system = [x in other for x in ("linux", "darwin", ".pyd")]
                if other.split("-")[0] == own.split("-")[0] and system[2] == own.endswith(".pyd"):
                    continue  # the names of Linux and macOS differ in what follows only
                with self.subTest(name, module=other):
                    problem = f"PROBLEMS: missing the extension module .*; unexpected chronograph/{re.escape(other)}$"
                    self.assertRegex(wheel(module=other) or "", problem)
                    second = wheel(module=own, changed={f"chronograph/{other}": b"machine code"})
                    self.assertEqual(second, f"PROBLEMS: unexpected chronograph/{other}")

    def test_another_release_is_named(self) -> None:
        problems = self.wheel(info="chronograph_vg-0.4.0.dist-info") or ""
        self.assertIn("metadata in ['chronograph_vg-0.4.0.dist-info']", problems)
        self.assertNotIn("METADATA:", problems)
        self.assertIn("files below ['chronograph_vg-0.4.0']", self.sdist(top="chronograph_vg-0.4.0") or "")

    def test_the_description_stands_alone(self) -> None:
        # On the page of the registry no files lie next to it, and its headings have no anchors.
        page = (
            '# Title\n<img src="https://e.org/icon.svg">\n[![a](https://e.org/a.png)](https://e.org/)\n'
            "[b](https://e.org/b.html#c), [d][d]\n\n[d]: https://e.org/d\n\n```text\n[no link](docs/x.md)\n```\n"
        )
        self.assertIsNone(self.wheel(description=page))
        self.assertIsNone(self.sdist(description=page))
        for link, target in (
            ("[guide](docs/python-api.md)", "docs/python-api.md"),
            ('[guide](</docs/faq.md> "FAQ")', "/docs/faq.md"),
            ("[![a](site/a.jpg)](https://e.org/)", "site/a.jpg"),
            ("[license][l]\n\n[l]: LICENSE-MIT", "LICENSE-MIT"),
            ("[below](#install)", "#install"),
            ('<img src="site/icon.svg" alt="" width="9">', "site/icon.svg"),
            ("<a href='STATUS.md'>status</a>", "STATUS.md"),
        ):
            with self.subTest(link):
                problem = f"relative link {target}"
                self.assertEqual(self.wheel(description=page + link), f"PROBLEMS: METADATA: {problem}")
                self.assertEqual(self.sdist(description=page + link), f"PROBLEMS: PKG-INFO: {problem}")
        self.assertEqual(self.wheel(description=""), "PROBLEMS: METADATA: no description")

    def test_a_wheel_has_exactly_the_files_of_the_package(self) -> None:
        self.assertIsNone(self.wheel())
        names = list(self.files)
        self.assertEqual(len(names), len(self.at(*verify.PY_PACKAGES)) + 1 + 4 + len(verify.LICENSE_FILES) + 1)
        for name in names:
            with self.subTest(missing=name):
                what = "the extension module" if name == "chronograph/_native.pyd" else name
                self.assertIn(f"missing {what}", self.wheel(changed={name: None}) or "")
                self.assertEqual(self.wheel(twice=(name,)), f"PROBLEMS: {name} occurs 2 times")
        for name in (
            "chronograph/spare.py",
            "chronograph/sub/spare.py",
            "chronograph/__pycache__/__init__.cpython-313.pyc",
            "chronograph/_native.pyd.bak",
            "_chronograph_networkx/spare.py",
            f"{self.info}/top_level.txt",
            f"{self.info}/licenses/LICENSE",
            f"{self.release}.data/scripts/chronograph",
            "chronograph_vg.libs/other.dll",
            # These would lie among the modules of other projects.
            "README.md",
            "tests/test_api.py",
            "chronograph.pth",
        ):
            with self.subTest(unexpected=name):
                self.assertEqual(self.wheel(changed={name: b""}), f"PROBLEMS: unexpected {name}")
        # What an earlier build left has the right names.
        for name in ("chronograph/_arrow.py", "chronograph/py.typed", f"{self.info}/licenses/LICENSE-MIT"):
            with self.subTest(stale=name):
                problem = f"PROBLEMS: {name} is not that of the repository"
                self.assertEqual(self.wheel(changed={name: b"old\n"}), problem)

    def test_the_entry_points_are_those_of_the_project(self) -> None:
        self.assertIn("[networkx.backends]\nchronograph = chronograph._networkx:backend\n", self.entry_points)
        project = tomllib.loads((REAL_ROOT / "pyproject.toml").read_text(encoding="utf-8"))
        packages = project["tool"]["maturin"]["python-packages"]
        self.assertEqual(verify.PY_PACKAGES, tuple(f"python/{name}" for name in packages))
        path = f"{self.info}/entry_points.txt"
        lines = self.entry_points.splitlines()
        self.assertIsNone(self.wheel(changed={path: "\n\n".join(lines).replace(" = ", "=").encode()}))
        for changed in (
            "\n".join(lines[:-1]),
            self.entry_points.replace(":backend", ":Backend"),
            self.entry_points.replace("chronograph = ", "Chronograph = "),
            self.entry_points + "[console_scripts]\nchronograph = chronograph:main\n",
            "chronograph\n",
        ):
            with self.subTest(changed):
                found = self.wheel(changed={path: changed.encode()}) or ""
                self.assertRegex(found, "^PROBLEMS: entry_points.txt")

    def test_the_record_lists_every_file_with_its_digest(self) -> None:
        self.assertIsNone(self.wheel())
        path = f"{self.info}/RECORD"
        files = {name: x for name, x in self.files.items() if name != path}
        module = "chronograph/_arrow.py"
        for problem, listed in (
            (f"RECORD does not list {module}", {n: x for n, x in files.items() if n != module}),
            (f"RECORD is wrong about {module}: sha256=", {**files, module: b"python/chronograph/_arrow.pi\n"}),
            ("RECORD lists 'chronograph/spare.py', which is not there", {**files, "chronograph/spare.py": b""}),
        ):
            with self.subTest(problem):
                found = self.wheel(changed={path: record(listed, path)}) or ""
                self.assertTrue(found.startswith(f"PROBLEMS: {problem}"), found)
                self.assertNotIn(";", found)

    def test_a_record_that_an_installer_may_refuse_is_a_problem(self) -> None:
        # What uv 0.14 and pip 26.3 make of these was tried out: uv refuses the rows that are not of three fields,
        # the sizes that are no numbers and what is not UTF-8.
        self.assertIsNone(self.wheel())
        path, module = f"{self.info}/RECORD", "chronograph/_arrow.py"
        good, files = self.files[path].decode(), {name: x for name, x in self.files.items() if name != path}
        digest = verify.record_digest(self.files[module])
        row, size = next(line for line in good.splitlines() if line.startswith(module)), len(self.files[module])
        end = len(good.splitlines()) + 1
        self.assertEqual(row, f"{module},{digest},{size}")
        wrong = f"RECORD is wrong about {module}: "
        for name, text, problem in (
            ("two fields", good.replace(row, f"{module},{digest}"), "RECORD: row 2 has 2 fields, not 3: "),
            ("four fields", good.replace(row, f"{row},x"), "RECORD: row 2 has 4 fields, not 3: "),
            ("one field", good.replace(row, module), "RECORD: row 2 has 1 fields, not 3: "),
            ("a blank row", good.replace(row, f"{row}\n"), "RECORD: row 3 has 0 fields, not 3: []"),
            ("a blank row at the end", f"{good}\n\n", f"RECORD: row {end} has 0 fields, not 3: []"),
            ("the same row twice", good.replace(row, f"{row}\n{row}"), f"RECORD lists {module} 2 times"),
            ("two sizes", good.replace(row, f"{row}\n{row}0"), f"RECORD lists {module} 2 times; {wrong}"),
            (
                "another size",
                good.replace(row, f"{module},{digest},0"),
                f"{wrong}{digest},0 instead of {digest},{size}",
            ),
            ("no size", good.replace(row, f"{module},{digest},"), f"{wrong}{digest}, instead of {digest},{size}"),
            ("no number", good.replace(row, f"{module},{digest},many"), f"{wrong}{digest},many instead of "),
            ("no digest", good.replace(row, f"{module},,{size}"), f"{wrong},{size} instead of "),
            (
                "itself with a size",
                good.replace(f"{path},,", f"{path},,1"),
                f"RECORD is wrong about {path}: ,1 instead of ,",
            ),
            ("itself left out", good.replace(f"{path},,", ""), f"RECORD does not list {path}"),
            ("an open quote", good.replace(row, f'"{row}'), "RECORD cannot be read: unexpected end of data"),
            ("nothing", "", "RECORD does not list "),
            ("not UTF-8", None, "RECORD cannot be read: 'utf-8' codec can't decode byte 0xff"),
        ):
            with self.subTest(name):
                data = (
                    good.replace(module, "\udcff").encode(errors="surrogateescape") if text is None else text.encode()
                )
                found = self.wheel(changed={path: data}) or ""
                self.assertTrue(found.startswith(f"PROBLEMS: {problem}"), found)
        # A name that needs quotes is one all the same.
        odd = 'chronograph/a "b",c.py'
        quoted = record({**files, odd: b""}, path).decode().replace(odd, '"chronograph/a ""b"",c.py"')
        self.assertEqual(self.wheel(changed={odd: b"", path: quoted.encode()}), f"PROBLEMS: unexpected {odd}")

    def test_an_archive_that_an_installer_may_refuse_is_a_problem(self) -> None:
        # uv refuses all of these; zipfile, and pip with it, puts up with the first two.
        for around in ((b"junk", b""), (b"", b"junk")):
            self.assertEqual(self.wheel(around=around), "PROBLEMS: bytes before or after the archive")
        method = "PROBLEMS: compression methods [12], which not every installer knows"
        self.assertEqual(self.wheel(compression=zipfile.ZIP_BZIP2), method)
        self.assertIsNone(self.wheel(compression=zipfile.ZIP_STORED))
        for name in ("METADATA", "WHEEL"):
            self.assertIsNone(self.wheel())
            data = self.files[f"{self.info}/{name}"] + b"\xff\n"
            self.assertEqual(self.wheel(changed={f"{self.info}/{name}": data}), f"PROBLEMS: {name} is not UTF-8")

    def sdist(
        self,
        metadata: list[str] | None = None,
        top: str | None = None,
        description: str = "A page\n",
        changed: dict[str, bytes | None] | None = None,
    ) -> str | None:
        """The problems that check_sdist finds in an archive with the files of the repository, but those `changed`."""
        text = "\n".join(self.metadata if metadata is None else metadata) + f"\n\n{description}"
        # maturin writes the manifest of the workspace anew.
        files = {**self.repository, "Cargo.toml": b"[workspace]\n", "PKG-INFO": text.encode(), **(changed or {})}
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / f"{self.release}.tar.gz"
            with tarfile.open(path, "w:gz") as t:
                for name, data in files.items():
                    if data is not None:
                        member = tarfile.TarInfo(f"{top or self.release}/{name}")
                        member.size = len(data)
                        t.addfile(member, io.BytesIO(data))
            return self.problems(verify.check_sdist(path))

    def test_a_source_distribution_has_exactly_the_files_of_the_repository(self) -> None:
        self.assertIsNone(self.sdist())
        for name in (*self.repository, "PKG-INFO"):
            with self.subTest(missing=name):
                # A file of the same name further down does not count.
                nested = {f"crates/chronograph-core/tests/{name}": b""}
                self.assertIn(f"missing {name}", self.sdist(changed={name: None, **nested}) or "")
                if name not in ("Cargo.toml", "PKG-INFO"):
                    problem = f"PROBLEMS: {name} is not that of the repository"
                    self.assertEqual(self.sdist(changed={name: b"old\n"}), problem)
        for name in ("STATUS.md", "target/x", "python/other/spare.py", "crates/chronograph-core/notes.txt"):
            with self.subTest(unexpected=name):
                self.assertEqual(self.sdist(changed={name: b""}), f"PROBLEMS: unexpected {name}")


class OneVersion(unittest.TestCase):
    def check(self, **changed: str) -> tuple[bool, str]:
        """check_versions on a small project at 0.5.0, with other texts for the files in ``changed``
        (their names with ``_`` for every other character)."""
        files = {
            "pyproject.toml": '[project]\nname = "x"\nversion = "0.5.0"\nreadme = "python/README.md"\n',
            "Cargo.toml": '[workspace.package]\nversion = "0.5.0"\n'
            '[workspace.dependencies]\nchronograph-core = { path = "crates/core", version = "0.5.0" }\n',
            "crates/core/Cargo.toml": "[package]\nversion.workspace = true\n",
            "crates/bench/Cargo.toml": '[package]\nversion = "0.5.0"\n',
            "CHANGELOG.md": "# Changelog\n\n## 0.5.0 — unreleased\n\n## 0.4.0\n\nChronograph 0.4 is the first.\n",
            "README.md": "> **Status: 0.5, unreleased.** Install dist/chronograph_vg-0.5.0-*.whl\n",
            "SECURITY.md": "Chronograph is unreleased.\n",
            "docs/faq.md": "Note that 0.5 is an\nunreleased alpha. Chronograph 0.1\u20130.3 wrote version 1.\n",
            "python/README.md": "A page.\n",
        }
        with tempfile.TemporaryDirectory() as tmp:
            for name, text in files.items():
                (Path(tmp) / name).parent.mkdir(parents=True, exist_ok=True)
                (Path(tmp) / name).write_text(changed.get(re.sub(r"\W", "_", name), text), encoding="utf-8")
            pages = ("README.md", "CHANGELOG.md", "SECURITY.md", "docs")
            with mock.patch.object(verify, "ROOT", Path(tmp)), mock.patch.object(verify, "MARKDOWN_PAGES", pages):
                return verify.check_versions()

    def test_every_place_that_names_the_current_version_agrees(self) -> None:
        expected = "0.5.0 in 4 declarations, and in 3 statements of the documentation"
        self.assertEqual(self.check(), (True, expected))
        for name, text, problem in (
            ("SECURITY_md", "Chronograph 0.4 is unreleased.\n", "SECURITY.md: 'Chronograph 0.4 is', but this is 0.5.0"),
            ("README_md", "Status: 0.6, unreleased.\n", "README.md: 'Status: 0.6'"),
            ("README_md", "pip install dist/chronograph_vg-0.4.1-x.whl\n", "README.md: 'chronograph_vg-0.4.1'"),
            ("docs_faq_md", "Note that 0.4 is an\nunreleased alpha.\n", "docs/faq.md: '0.4 is an\\nunreleased'"),
            ("python_README_md", "At 0.4 these are public.\n", "python/README.md: 'At 0.4 these are'"),
            ("CHANGELOG_md", "# Changelog\n\n## 0.4.0\n", "CHANGELOG.md, first section says 0.4.0"),
            ("crates_bench_Cargo_toml", '[package]\nversion = "0.4.0"\n', "crates/bench/Cargo.toml says 0.4.0"),
        ):
            with self.subTest(name, text=text):
                ok, details = self.check(**{name: text})
                self.assertFalse(ok)
                self.assertIn(problem, details)
                self.assertEqual(details.count("\n"), 0)
        silent = self.check(README_md="A page.\n", docs_faq_md="Another.\n")
        self.assertEqual(silent, (False, "the documentation does not name the current version"))


class PackedCrate(unittest.TestCase):
    """The crate that cargo packs is complete and declares what the project does, and its tests, those
    of the vendored suites included, run from the archive."""

    PAGE = b"[a](https://e.org/)\n"
    CORE = types.MappingProxyType(
        {
            "Cargo.toml": b"[package]\nname.workspace = true\n",
            "README.md": PAGE,
            "LICENSE-MIT": b"MIT\n",
            "src/lib.rs": b"",
            "tests/tck.rs": b"fn opencypher_tck() {}\n",
            "tests/data/tck/a.feature": b"Feature: a\n",
        }
    )

    def crate(
        self,
        changed: dict[str, bytes | None] | None = None,
        license_: str = "MIT OR Apache-2.0",
        readme: str = '"README.md"',
        page: bytes = PAGE,
    ) -> str:
        """The first line that check_crate reports for an archive with the files of the crate, but those `changed`."""
        release = f"chronograph-core-{verify.project_version()}"
        manifest = f'[package]\nname = "chronograph-core"\nlicense = "{license_}"\nreadme = {readme}\n'
        made = {"Cargo.toml": manifest.encode(), "Cargo.toml.orig": b"", "Cargo.lock": b"", ".cargo_vcs_info.json": b""}
        files = {**self.CORE, **made, "README.md": page, **(changed or {})}
        source = {f"{verify.CORE}/{name}": x for name, x in {**self.CORE, "README.md": page}.items()}
        with (
            tempfile.TemporaryDirectory() as tmp,
            mock.patch.object(verify, "repository_files", lambda *places: source if places == (verify.CORE,) else {}),
        ):
            path = Path(tmp) / f"{release}.crate"
            with tarfile.open(path, "w:gz") as t:
                for name, data in files.items():
                    if data is not None:
                        member = tarfile.TarInfo(f"{release}/{name}")
                        member.size = len(data)
                        t.addfile(member, io.BytesIO(data))
            ok, details = verify.check_crate(path)
        self.assertEqual(ok, not details.startswith("PROBLEMS: "))
        return details.splitlines()[0]

    def test_the_archive_holds_the_whole_directory(self) -> None:
        self.assertRegex(self.crate(), r"^9 files, ")
        # Without a commit to note.
        self.assertRegex(self.crate({".cargo_vcs_info.json": None}), r"^8 files, ")
        self.assertEqual(self.crate({"LICENSE-MIT": None}), "PROBLEMS: missing LICENSE-MIT")
        # The crate as it was: a test without the files that it reads.
        fixture = "tests/data/tck/a.feature"
        self.assertEqual(self.crate({fixture: None}), f"PROBLEMS: missing {fixture}")
        self.assertEqual(self.crate({fixture: b"Feature: b\n"}), f"PROBLEMS: {fixture} is not that of the repository")
        self.assertEqual(self.crate({"Cargo.lock": None}), "PROBLEMS: missing Cargo.lock")
        self.assertEqual(self.crate({"notes.txt": b""}), "PROBLEMS: unexpected notes.txt")
        self.assertIn("license is 'GPL-3.0-only'", self.crate(license_="GPL-3.0-only"))
        self.assertIn("readme is False", self.crate(readme="false"))
        relative = self.crate(page=b"[a](docs/a.md)\n")
        self.assertEqual(relative, "PROBLEMS: README.md: relative link docs/a.md")

    def test_the_conformance_tests_must_be_among_those_that_ran(self) -> None:
        output = "".join(f"test {name} ... ok\n" for name in verify.CONFORMANCE_TESTS) + CARGO_OK
        self.assertIsNone(check(verify.PackageTests(), output))
        self.assertIn("not among the tests that passed: opencypher_tck", check(verify.PackageTests(), CARGO_OK) or "")
        ignored = output.replace("test opencypher_tck ... ok", "test opencypher_tck ... ignored")
        self.assertIn("opencypher_tck", check(verify.PackageTests(), ignored) or "")
        self.assertIn("0 tests passed", check(verify.PackageTests(), CARGO_ZERO) or "")
        # The names are those of tests in the crate.
        tests = "\n".join(p.read_text(encoding="utf-8") for p in (REAL_ROOT / verify.CORE / "tests").glob("*.rs"))
        self.assertEqual([name for name in verify.CONFORMANCE_TESTS if f"\nfn {name}() {{" not in tests], [])

    def test_its_licenses_are_those_of_the_repository(self) -> None:
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(verify, "ROOT", Path(tmp)):
            for name in ("Cargo.toml", "pyproject.toml", *verify.LICENSE_FILES, "crates/chronograph-core/Cargo.toml"):
                (Path(tmp) / name).parent.mkdir(parents=True, exist_ok=True)
                (Path(tmp) / name).write_bytes((REAL_ROOT / name).read_bytes())
            core = Path(tmp) / verify.CORE
            suite = core / "tests" / "data" / "suite"
            suite.mkdir(parents=True)
            missing = "LICENSE-MIT is not a copy of LICENSE-MIT; crates/chronograph-core/LICENSE-APACHE is not a copy"
            self.assertIn(missing, verify.check_license_metadata()[1])
            for name in ("LICENSE-MIT", "LICENSE-APACHE"):
                (core / name).write_bytes((REAL_ROOT / name).read_bytes())
            problem = "crates/chronograph-core/tests/data/suite: no license file"
            self.assertEqual(verify.check_license_metadata(), (False, problem))
            (suite / "LICENSE.md").touch()
            self.assertTrue(verify.check_license_metadata()[0])
            (core / "LICENSE-MIT").write_text("Copyright someone else\n", encoding="utf-8")
            self.assertFalse(verify.check_license_metadata()[0])


# A small checkout: inputs of the builds and checks, and what is none (generated output, the ledger).
INPUTS = {
    "pyproject.toml": '[project]\nname = "x"\nreadme = "README.md"\nlicense-files = ["LICENSE-*", "NOTICE.txt"]\n',
    "README.md": "readme\n",
    "LICENSE-MIT": "mit\n",
    "LICENSE-APACHE": "apache\n",
    "NOTICE.txt": "notices\n",
    "requirements-alternatives.txt": "igraph==1.0.0\n",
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
    "site/.DS_Store",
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
        root = temporary_directory(self).joinpath(*above)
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

    def test_what_git_does_not_say_is_unknown(self) -> None:
        def said(root: Path) -> tuple[object, object]:
            info = verify.source_fingerprint(root)
            return info["git_head"], info["git_dirty_entries"]

        root = self.checkout()
        (root / ".git").write_text("gitdir: nowhere\n", encoding="utf-8")
        self.assertEqual(said(root), (None, None))
        (root / ".git").unlink()

        def git(*query: str) -> str:
            command = ["git", "-C", str(root), "-c", "user.name=x", "-c", "user.email=x@example.org", *query]
            return subprocess.run(command, check=True, capture_output=True, text=True).stdout

        git("init", "-q")
        entries = len(git("status", "--porcelain").splitlines())
        self.assertGreater(entries, 10)
        self.assertEqual(said(root), (None, entries))  # a branch without a commit
        git("commit", "-q", "--allow-empty", "-m", "first")
        self.assertEqual(said(root), (git("rev-parse", "HEAD").strip(), entries))
        with mock.patch.object(verify, "capture", side_effect=TimeoutError):
            self.assertEqual(said(root), (None, None))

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
        root = temporary_directory(self)
        for name, value in (("ROOT", root), ("EVIDENCE_ROOT", root / "evidence")):
            self.enterContext(mock.patch.object(verify, name, value))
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

    def summary(self) -> dict[str, Any]:
        text = (self.runner.out_dir / "summary.json").read_text(encoding="utf-8")
        return json.loads(text)  # type: ignore[no-any-return]

    def test_a_step_that_hangs_is_an_error_and_the_run_goes_on(self) -> None:
        self.assertEqual(self.runner.limit, verify.STEP_LIMIT)
        self.runner.limit = 5
        hanging = "import time; print('test a ... ok', flush=True); time.sleep(600)"
        late = threading.Event()
        self.addCleanup(late.set)
        with contextlib.redirect_stdout(io.StringIO()):
            step = self.runner.run("hangs", [sys.executable, "-c", hanging], parse=verify.cargo_test_counts)
            self.runner.limit = 1
            self.assertFalse(self.runner.check("hangs as well", lambda: (late.wait(600), "too late")))
            self.runner.limit = 60
            self.assertEqual(self.run_step(CARGO_OK, parse=verify.cargo_test_counts).status, "PASS")
            self.assertEqual(self.runner.finish(), 1)
        self.assertEqual((step.status, step.exit_code), ("ERROR", None))
        log = (verify.ROOT / step.log).read_text(encoding="utf-8")
        self.assertEqual(log, "test a ... ok\n\n[verify] TIMEOUT after 5s")
        summary = self.summary()
        self.assertEqual([s["status"] for s in summary["steps"]], ["ERROR", "ERROR", "PASS"])
        self.assertEqual(summary["steps"][1]["note"], "TIMEOUT after 1s")
        self.assertEqual(summary["failed_mandatory"], ["hangs: ERROR", "hangs as well: ERROR"])
        self.assertEqual(summary["result"], "FAIL")

    def test_what_comes_after_the_result_does_not_overwrite_it(self) -> None:
        go = verify.ROOT / "go"
        wait = f"while not pathlib.Path({str(go)!r}).exists():\n    time.sleep(0.05)\n"
        child = f"import pathlib, time\nprint('early', flush=True)\n{wait}print('late', flush=True)\n"
        leave = f"import subprocess, sys\nsubprocess.Popen([sys.executable, '-c', {child!r}])\n"
        self.addCleanup(go.touch)
        others = set(threading.enumerate())
        with (
            mock.patch.object(verify, "process_tree", immortal),
            mock.patch.object(verify, "ENDING", 1),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            step = self.runner.run("leaves", [sys.executable, "-c", leave], timeout=5)
        (reader,) = set(threading.enumerate()) - others
        log = verify.ROOT / step.log
        result = log.read_text(encoding="utf-8")
        self.assertRegex(result, r"(?s)^early\n\n\[verify\] TIMEOUT after 5s.* and may still run$")
        go.touch()
        reader.join(60)
        self.assertEqual(log.read_text(encoding="utf-8"), f"{result}late\n")

    def test_the_evidence_is_there_before_the_run_ends(self) -> None:
        # Somebody may end the run from outside, as a CI job at its limit.
        self.assertEqual((self.summary()["result"], self.summary()["steps"]), ("UNFINISHED", []))
        self.run_step("")
        look = (
            "import json, pathlib, time\n"
            f"out = pathlib.Path({str(self.runner.out_dir)!r})\n"
            "print('so far', flush=True)\n"
            "while (out / '01-looks.log').read_text() == '':\n    time.sleep(0.05)\n"
            "summary = json.loads((out / 'summary.json').read_text())\n"
            "print((out / '01-looks.log').read_text().strip(), summary['result'], len(summary['steps']))\n"
        )
        with contextlib.redirect_stdout(io.StringIO()):
            step = self.runner.run("looks", [sys.executable, "-c", look], timeout=60)
            self.assertEqual(self.runner.finish(), 0)
        log = (verify.ROOT / step.log).read_text(encoding="utf-8")
        self.assertEqual(log, "so far\nso far UNFINISHED 1\n")
        self.assertEqual((self.summary()["result"], len(self.summary()["steps"])), ("PASS", 2))

    def works(self, beat: Path, start: str = "run({})", said: str = "stdout") -> list[str]:
        """A command that starts another one, which shows by the file `beat` that it is alive."""
        work = (
            f"import pathlib, sys, time\nprint('so far', file=sys.{said}, flush=True)\n"
            f"while True:\n    pathlib.Path({str(beat)!r}).touch()\n    time.sleep(0.05)\n"
        )
        start = start.format(f"[sys.executable, '-c', {work!r}]")
        return [sys.executable, "-c", f"import subprocess, sys\nsubprocess.{start}\n"]

    def assert_gone(self, beat: Path) -> None:
        """The command had begun, and nothing of it is left."""
        beat.unlink()
        time.sleep(1)
        self.assertFalse(beat.exists())

    def test_a_check_that_hangs_leaves_no_command_behind(self) -> None:
        beat = verify.ROOT / "beat"

        def stubborn() -> tuple[bool, str]:
            # It goes on after its command was ended, and could start others for ever.
            while True:
                with contextlib.suppress(TimeoutError):
                    verify.capture(self.works(beat))
                if release.wait(0.05):
                    return True, "all is well"

        release = threading.Event()
        self.addCleanup(release.set)
        self.runner.limit = 3
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertFalse(self.runner.check("hangs", stubborn))
            self.assert_gone(beat)
            self.assertTrue(self.runner.check("next", lambda: (verify.capture([sys.executable, "-V"]).stdout > "", "")))
        step = self.runner.results[0]
        self.assertEqual((step.status, step.mandatory), ("ERROR", True))
        log = (verify.ROOT / step.log).read_text(encoding="utf-8")
        self.assertRegex(log, r"(?s)^TIMEOUT after 3s: \S.*\nso far\n")

    def test_a_check_is_not_over_while_a_process_has_the_errors_of_its_command(self) -> None:
        beat = verify.ROOT / "beat"
        leaving = self.works(beat, "Popen({}, stdout=subprocess.DEVNULL)", "stderr")
        self.runner.limit = 5
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertFalse(self.runner.check("leaves", lambda: (verify.capture(leaving).returncode == 0, "")))
            self.assert_gone(beat)
            self.assertTrue(self.runner.check("next", lambda: (verify.capture([sys.executable, "-V"]).stdout > "", "")))
        self.assertEqual([step.status for step in self.runner.results], ["ERROR", "PASS"])
        log = (verify.ROOT / self.runner.results[0].log).read_text(encoding="utf-8")
        self.assertRegex(log, r"(?s)^TIMEOUT after 5s: \S.*\nso far\n.*a process that it left behind had not$")

    def test_a_check_that_puts_up_with_the_end_of_its_command_has_no_result(self) -> None:
        def content() -> tuple[bool, str]:
            with contextlib.suppress(TimeoutError):
                verify.capture([sys.executable, "-c", "import time; time.sleep(600)"])
            return True, "all is well"

        self.runner.limit = 1
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertFalse(self.runner.check("content", content))
        self.assertEqual(self.runner.results[0].status, "ERROR")

    def test_a_run_that_is_ended_leaves_no_process_behind(self) -> None:
        # Its command would go on without anybody who watches the time limit.
        for how in ("r.run('works', command)", "r.check('works', lambda: (verify.capture(command).stdout == '', ''))"):
            with self.subTest(how), tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
                beat = Path(tmp) / "beat"
                script = (
                    f"import os, pathlib, sys\nsys.path.insert(0, {str(REAL_ROOT / 'scripts')!r})\nimport verify\n"
                    f"verify.ROOT = pathlib.Path({tmp!r})\nverify.EVIDENCE_ROOT = verify.ROOT / 'evidence'\n"
                    "verify.toolchain_environment = lambda: (dict(os.environ), 'fixture')\n"
                    f"command = {self.works(beat)!r}\n"
                    f"verify.FULL['documents'] = lambda r: {how}\n"
                    "verify.main(['--profile', 'quick', '--parts', 'documents'])\n"
                )
                quiet = subprocess.DEVNULL
                run = subprocess.Popen([sys.executable, "-c", script], stdout=quiet, stderr=quiet)
                deadline = time.monotonic() + 60
                while not beat.exists() and time.monotonic() < deadline:
                    time.sleep(0.05)
                self.assertTrue(beat.exists())
                run.terminate()
                self.assertNotEqual(run.wait(60), 0)
                time.sleep(0.5)
                self.assert_gone(beat)

    def test_runs_of_the_same_second_share_nothing(self) -> None:
        def start(name: str) -> verify.Runner:
            return verify.Runner("dist", dict(os.environ), name)

        with mock.patch.object(verify._dt, "datetime", Frozen):
            runs = [start("A"), start("B")]
            with ThreadPoolExecutor(8) as pool:
                more = list(pool.map(start, map(str, range(24))))
        self.assertEqual([r.out_dir.name for r in runs], ["dist-20261227T000058Z", "dist-20261227T000058Z-2"])
        self.assertEqual(len({r.out_dir for r in [*runs, *more]}), 26)
        wheel = verify.ROOT / "a.whl"
        with contextlib.redirect_stdout(io.StringIO()):
            for runner, good in zip(runs, (False, True), strict=True):
                runner.check("inner", lambda ok=good: (ok, "okay" if ok else "not okay"))
                wheel.write_text(runner.toolchain_note, encoding="utf-8")
                verify.keep_artifacts(runner, [wheel])
                runner.finish()
        for runner, status, log in zip(runs, ("FAIL", "PASS"), ("not okay", "okay"), strict=True):
            summary = json.loads((runner.out_dir / "summary.json").read_text(encoding="utf-8"))
            self.assertEqual((summary["result"], summary["toolchain"]), (status, runner.toolchain_note))
            self.assertEqual((verify.ROOT / summary["steps"][0]["log"]).read_text(encoding="utf-8"), log)
            # The files that were kept are those of the run and of their sums.
            kept = verify.ROOT / summary["artifacts_kept"]
            content = (kept / "a.whl").read_bytes()
            self.assertEqual(content, runner.toolchain_note.encode())
            line = f"{hashlib.sha256(content).hexdigest()}  a.whl\n"
            for place in (kept, runner.out_dir):
                self.assertEqual((place / "SHA256SUMS").read_text(encoding="utf-8"), line)

    def test_the_instrumented_extension_is_installed_with_the_package(self) -> None:
        package, library = verify.ROOT / "python" / "chronograph", verify.ROOT / "built module"
        points = '[project.entry-points."tools"]\nfirst = "chronograph:tool"\n'
        (verify.ROOT / "pyproject.toml").write_text(points, encoding="utf-8")
        (package / "__pycache__").mkdir(parents=True)
        (package / "__pycache__" / "x.pyc").touch()
        (package / "__init__.py").write_text("__version__ = '1.2'\n", encoding="utf-8")
        other = verify.ROOT / "python" / "_chronograph_networkx"
        other.mkdir()
        (other / "__init__.py").write_text("name = 'other'\n", encoding="utf-8")
        library.write_bytes(b"machine code")
        venv.create(verify.ROOT / "venv")
        py = verify.venv_python(verify.ROOT / "venv")
        with contextlib.redirect_stdout(io.StringIO()):
            for expected in (True, False):  # the second time the package is there, and the step says so
                done = verify.install_instrumented(self.runner, py, library, verify.ROOT, self.runner.env)
                self.assertEqual(
                    done, expected, (verify.ROOT / self.runner.results[-1].log).read_text(encoding="utf-8")
                )
        look = (
            "import _chronograph_networkx, chronograph, importlib.metadata, pathlib\n"
            "(point,) = importlib.metadata.entry_points(group='tools')\n"
            "print(importlib.metadata.version('chronograph-vg'), chronograph.__version__)\n"
            "print(_chronograph_networkx.name, point.name, point.value)\n"
            "for file in sorted(pathlib.Path(chronograph.__file__).parent.iterdir()):\n"
            "    print(file.stem, file.read_bytes() if file.is_file() else '')\n"
        )
        native = Path("_native" + importlib.machinery.EXTENSION_SUFFIXES[0]).stem
        self.assertEqual(
            verify.capture([py, "-I", "-B", "-c", look]).stdout.replace("__pycache__ \n", ""),
            "1.2 1.2\nother first chronograph:tool\n"
            f"__init__ {(package / '__init__.py').read_bytes()!r}\n{native} b'machine code'\n",
        )


class SiteTests(unittest.TestCase):
    """The quick profile runs tests/site with the tool environment, gated like every unittest suite."""

    def setUp(self) -> None:
        root = temporary_directory(self)
        self.tests = root / "tests" / "site" / "test_build_site.py"
        for name, value in (("ROOT", root), ("EVIDENCE_ROOT", root / "evidence"), ("SITE_TESTS", self.tests)):
            self.enterContext(mock.patch.object(verify, name, value))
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
        self.root = temporary_directory(self)
        self.enterContext(mock.patch.object(verify, "ROOT", self.root))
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
        with mock.patch.object(verify, "capture", side_effect=self.metadata):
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
