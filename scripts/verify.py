#!/usr/bin/env python3
"""Repository verification driver.

POSIX:       python3 scripts/verify.py --profile quick
PowerShell:  python scripts\\verify.py --profile quick

Profiles
  quick  rustfmt, clippy (-D warnings), native tests, Rust example, Python lint, script
         self-tests, oracle.
  full   quick + release-mode tests, doc tests/rustdoc, ignored long campaigns, FFI suite,
         stress subprocesses, mutation controls, benchmark smoke.
  dist   sdist and the wheels built from it (isolated), packed-file/metadata checks, fresh-venv
         installs per CPython version from outside the checkout (acceptance, API tests, examples,
         mypy --strict typed consumer), the packed core crate (its files, its tests run from the
         unpacked archive, an external Cargo consumer), SHA-256 sums.
  bench  benchmark smoke + standard profiles (optional target) via scripts/bench.py.

Every profile writes build/evidence/<profile>-<UTC timestamp>/summary.json (with a number at the
end if another run has the same second) and exits nonzero if a mandatory step fails, errors,
cannot run, or exits 0 without the evidence it must produce (INCOMPLETE: no recognized test
summary, no executed test, an unexplained skip, a wrong contract total, missing campaign
counters). A step that hangs is ended at its time limit with all its processes (ERROR), and the
next one runs. Only the Python standard library is used.
"""

from __future__ import annotations

import argparse
import ast
import base64
import configparser
import contextlib
import csv
import datetime as _dt
import email
import hashlib
import io
import itertools
import json
import math
import os
import platform
import re
import shlex
import shutil
import signal
import subprocess
import sys
import sysconfig
import tempfile
import threading
import time
import zipfile
from collections import Counter
from collections.abc import Callable, Collection, Iterable, Iterator, Mapping, Sequence
from concurrent.futures import ThreadPoolExecutor, wait
from dataclasses import dataclass, field
from pathlib import Path
from typing import IO, Any, TypeGuard

ROOT = Path(__file__).resolve().parents[1]
EVIDENCE_ROOT = ROOT / "build" / "evidence"
PINNED_RUST = "1.100.1"
# Tested CPython versions: GIL-enabled 3.11-3.15 and the free-threaded builds 3.14t and 3.15t.
PYTHONS = ("3.11", "3.12", "3.13", "3.14", "3.15", "3.14t", "3.15t")
# The version whose installed-wheel tests require these packages (requirements-test.txt installs them
# there; docs/verification.md, "Test requirements by interpreter").
NUMPY_PYTHON = "3.13"
ONE_PYTHON = ("NumPy", "SciPy", "PyArrow", "Polars", "pandas", "DuckDB")
# The random cases are the same in every run, so a wheel is tried with all of them on one interpreter only.
ONE_CASE_IN_FOUR = {"CHRONOGRAPH_ONE_CASE_IN": "4"}
# What the builds and the checks read, for the evidence fingerprint: fingerprint_inputs() adds the
# Markdown pages and the files that pyproject.toml names. A test (tests/scripts/test_verify.py) knows
# every other file of the repository, so that a new input cannot be forgotten here.
FINGERPRINT_INPUTS = (
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "pyproject.toml",
    "requirements-alternatives.txt",
    "requirements-dev.txt",
    "requirements-test.txt",
    # What cargo and maturin leave out of the packages, and the line endings of what they pack.
    ".gitignore",
    ".gitattributes",
    # tests/scripts/test_ci_matrix.py compares the workflows with the supported platforms.
    ".github/workflows",
    "crates",
    "python",
    "acceptance",
    "examples",
    "scripts",
    "tests",
    # The demos with their data: read by the site's tests and by those of the installed wheel.
    "site",
)
# The ledger of the evidence: its links are checked with the other pages', but the fingerprint leaves
# it out, because writing a result down would outdate it.
LEDGER = "STATUS.md"
SKIP_DIRS = {"target", "__pycache__", ".mypy_cache", ".ruff_cache", ".pytest_cache", ".venv"}
# Written by file managers; git ignores them.
SKIP_FILES = {".DS_Store", "Thumbs.db"}
# The packages of the wheel, as `python-packages` of pyproject.toml names them.
PY_PACKAGES = ("python/chronograph", "python/_chronograph_networkx")
PY_LINT_PATHS = ["python", "examples", "tests/python", "tests/scripts", "tests/site", "scripts"]
# Self-tests of the verification and benchmark scripts (standard library only, no build needed).
SCRIPT_TESTS = ROOT / "tests" / "scripts"
# Runs the tests of a directory in several processes, with the output of unittest.
PARALLEL_UNITTEST = ROOT / "scripts" / "parallel_unittest.py"
# `cargo test`, but several programs at a time.
CARGO_TEST = [sys.executable, "-I", ROOT / "scripts" / "parallel_cargo_test.py"]
# Tests of the documentation site generator (scripts/build_site.py); they need `markdown`, which
# the pinned tool environment provides.
SITE_TESTS = ROOT / "tests" / "site" / "test_build_site.py"


@dataclass
class StepResult:
    name: str
    argv: list[str]
    cwd: str
    # PASS / FAIL (failed tests or checks) / INCOMPLETE (exit 0, but the evidence the step must
    # produce is missing or insufficient) / ERROR (timeout, crash) / UNAVAILABLE (tool missing) /
    # SKIPPED (optional step not run)
    status: str
    exit_code: int | None
    seconds: float
    counts: dict[str, int] = field(default_factory=dict)
    log: str = ""
    note: str = ""
    mandatory: bool = True


@dataclass(frozen=True)
class CargoTests:
    """`cargo test` output must contain at least one `test result:` summary and at least
    `min_passed` passing tests: a filtered or empty run passes nothing."""

    min_passed: int = 1

    def check(self, counts: dict[str, int], output: str) -> tuple[str | None, str]:
        if not counts.get("suites"):
            return "no `test result:` summary in the output", ""
        if counts.get("passed", 0) < self.min_passed:
            return f"{counts.get('passed', 0)} tests passed, at least {self.min_passed} expected", ""
        return None, ""


@dataclass(frozen=True)
class GpuTests(CargoTests):
    """Without an adapter the GPU kernel tests report themselves ignored (unless
    CHRONOGRAPH_REQUIRE_GPU=1 makes that a failure) and say so; run with `--nocapture`, the output
    names the adapter that ran them or the reason none was found."""

    def check(self, counts: dict[str, int], output: str) -> tuple[str | None, str]:
        problem, _ = super().check(counts, output)
        if problem:
            return problem, ""
        adapters = sorted(set(re.findall(r"^GPU adapter: (.*)$", output, re.MULTILINE)))
        if adapters:
            return None, f"kernels compared with the CPU on {'; '.join(adapters)}"
        missing = re.search(r"^no GPU adapter \((.*)\); set CHRONOGRAPH_REQUIRE_GPU=1", output, re.MULTILINE)
        ignored = re.findall(r"^test \S+ \.\.\. ignored, no GPU adapter$", output, re.MULTILINE)
        if missing and ignored:
            return None, (
                f"no GPU adapter ({missing.group(1)}): {len(ignored)} kernel tests ignored (allowed platform skip)"
            )
        return "neither a GPU adapter nor a skip reason in the output (run with --nocapture)", ""


# The tests of the core crate that read vendored suites (tests/data). A package without these files, or
# without these tests, still compiles.
CONFORMANCE_TESTS = (
    "opencypher_tck",
    "w3c_jsonld_test_suites",
    "w3c_rdf_test_suites",
    "w3c_shacl_core_tests",
    "w3c_sparql10_suite",
    "w3c_sparql11_suite",
    "w3c_sparql12_suite",
)


@dataclass(frozen=True)
class PackageTests(CargoTests):
    """The tests of a packed crate: the conformance tests must be among those that passed."""

    def check(self, counts: dict[str, int], output: str) -> tuple[str | None, str]:
        problem, _ = super().check(counts, output)
        if problem:
            return problem, ""
        passed = set(re.findall(r"^test (\S+) \.\.\. ok$", output, re.MULTILINE))
        absent = [name for name in CONFORMANCE_TESTS if name not in passed]
        if absent:
            return f"not among the tests that passed: {', '.join(absent)}", ""
        return None, f"{counts['passed']} tests, {', '.join(CONFORMANCE_TESTS)} among them"


@dataclass(frozen=True)
class UnitTests:
    """unittest output must contain `Ran N tests` and a final OK/FAILED line, execute at least one
    test, run exactly `total` tests where the suite is a fixed contract, and skip tests only for
    the reasons in `allowed_skips` (read from verbose `-v` output; a skip without a readable
    reason is unexplained)."""

    total: int | None = None
    allowed_skips: frozenset[str] = frozenset()

    def check(self, counts: dict[str, int], output: str) -> tuple[str | None, str]:
        if "ran" not in counts or "summary" not in counts:
            return "no unittest summary (`Ran N tests` and OK/FAILED) in the output", ""
        ran, skipped = counts["ran"], counts.get("skipped", 0)
        if self.total is not None and ran != self.total:
            return f"{ran} tests ran, the suite has {self.total}", ""
        if ran - skipped < 1:
            return f"no test executed ({ran} ran, {skipped} skipped)", ""
        if not skipped:
            return None, ""
        reasons = skip_reasons(output)
        if len(reasons) != skipped:
            return f"{skipped} tests skipped, {len(reasons)} skip reasons in the output", ""
        unexplained = sorted({r for r in reasons if r not in self.allowed_skips})
        if unexplained:
            return f"unexplained skips: {unexplained}", ""
        tally = {r: reasons.count(r) for r in sorted(set(reasons))}
        return None, "allowed skips: " + "; ".join(f"{n}x {r!r}" for r, n in tally.items())


@dataclass(frozen=True)
class Campaign(CargoTests):
    """The property campaign must report its counters for both the directed and the undirected
    histories, each with at least `histories` histories."""

    min_passed: int = 2
    histories: int = 1000

    def check(self, counts: dict[str, int], output: str) -> tuple[str | None, str]:
        problem, _ = super().check(counts, output)
        if problem:
            return problem, ""
        for kind in ("directed", "undirected"):
            got = counts.get(f"{kind}_histories")
            if got is None:
                return f"no [campaign] counters for the {kind} histories", ""
            if got < self.histories:
                return f"{got} {kind} histories, at least {self.histories} required", ""
        return None, f"{counts['directed_histories']} directed + {counts['undirected_histories']} undirected histories"


Evidence = CargoTests | UnitTests


# Time limits, in seconds. A step that hangs must end long before its job of the CI workflows does, whose other steps,
# summary and artifact would be lost with it. In CI the slowest step that uses the default took 12 minutes, and the
# long ones 18; tests/scripts/test_ci_matrix.py compares the limits with those of the jobs.
STEP_LIMIT = 30 * 60
LONG_STEP_LIMIT = 60 * 60
# For a command that the script needs itself, outside of every step (capture()).
COMMAND_LIMIT = 5 * 60
# How long the processes of a command may take to end once they are told to.
ENDING = 10
# The exit code of a command that was ended.
KILLED = 0x40010004 if os.name == "nt" else -signal.SIGKILL


@contextlib.contextmanager
def process_tree(argv: Sequence[str], **options: Any) -> Iterator[tuple[subprocess.Popen[bytes], Callable[[], None]]]:
    """A command that has been started, and a function that ends it with every process that comes from it. That
    includes those that it leaves behind, whose parent is gone: on Windows a job object holds them all, elsewhere a
    process group (which a process can leave). The job object also ends them if this process ends before the command,
    however that happens; elsewhere see end_by_exception()."""
    if os.name != "nt":
        proc = subprocess.Popen(argv, start_new_session=True, **options)

        def end_group() -> None:
            # Without waiting for the command before: until then no other group can have its number.
            with contextlib.suppress(OSError):
                os.killpg(proc.pid, signal.SIGKILL)

        yield proc, end_group
        return

    import ctypes
    from ctypes import wintypes

    class Basic(ctypes.Structure):
        """JOBOBJECT_BASIC_LIMIT_INFORMATION."""

        _fields_ = (
            ("times", wintypes.LARGE_INTEGER * 2),
            ("flags", wintypes.DWORD),
            ("working_set", ctypes.c_size_t * 2),
            ("processes", wintypes.DWORD),
            ("affinity", ctypes.c_size_t),
            ("classes", wintypes.DWORD * 2),
        )

    class Extended(ctypes.Structure):
        """JOBOBJECT_EXTENDED_LIMIT_INFORMATION."""

        _fields_ = (("basic", Basic), ("io", ctypes.c_ulonglong * 6), ("memory", ctypes.c_size_t * 4))

    kernel32, ntdll = ctypes.WinDLL("kernel32", use_last_error=True), ctypes.WinDLL("ntdll")
    kernel32.CreateJobObjectW.argtypes = (wintypes.LPVOID, wintypes.LPCWSTR)
    kernel32.CreateJobObjectW.restype = wintypes.HANDLE
    kernel32.SetInformationJobObject.argtypes = (wintypes.HANDLE, ctypes.c_int, wintypes.LPVOID, wintypes.DWORD)
    kernel32.AssignProcessToJobObject.argtypes = (wintypes.HANDLE, wintypes.HANDLE)
    kernel32.TerminateJobObject.argtypes = (wintypes.HANDLE, wintypes.UINT)
    kernel32.CloseHandle.argtypes = ntdll.NtResumeProcess.argtypes = (wintypes.HANDLE,)
    job = kernel32.CreateJobObjectW(None, None)
    if not job:
        raise ctypes.WinError(ctypes.get_last_error())

    def limit(flags: int) -> bool:
        extended = Extended(basic=Basic(flags=flags))
        return bool(kernel32.SetInformationJobObject(job, 9, ctypes.byref(extended), ctypes.sizeof(extended)))

    kill_on_close = 0x2000
    try:
        if not limit(kill_on_close):
            raise ctypes.WinError(ctypes.get_last_error())
        # Suspended until it is in the job, for a process belongs to the job of the one that starts it.
        create_suspended = 0x4
        proc = subprocess.Popen(argv, creationflags=create_suspended, **options)
        handle = int(proc._handle)  # type: ignore[attr-defined]
        if not kernel32.AssignProcessToJobObject(job, handle) or ntdll.NtResumeProcess(handle) < 0:
            error = ctypes.WinError(ctypes.get_last_error())
            proc.kill()
            raise error
        yield proc, lambda: kernel32.TerminateJobObject(job, KILLED)
    finally:
        # A command that has come to its end may leave a service behind that other builds use (mspdbsrv.exe of MSVC).
        limit(0)
        kernel32.CloseHandle(job)


def end_by_exception() -> None:
    """Makes the signals that ask this process to end raise an exception, as Ctrl+C does, so that execute() ends the
    command that runs. It has a process group of its own, which the signal does not reach."""

    def end(number: int, _: object) -> None:
        sys.exit(128 + number)

    for name in ("SIGTERM", "SIGHUP"):
        if hasattr(signal, name):
            signal.signal(getattr(signal, name), end)


class Limit:
    """A time limit that has begun. A check shares one with its commands (Runner.check(), capture())."""

    def __init__(self, seconds: float) -> None:
        self.seconds = seconds
        self.end = time.monotonic() + seconds
        # Whether a command of the check runs, and the one that was ended at the limit, with its output.
        self.busy = False
        self.ended = ""

    def left(self) -> float:
        return self.end - time.monotonic()


def joined(thread: threading.Thread, limit: Limit) -> bool:
    """Waits for the end of a thread and returns whether it came in time. The wait has pieces, because on Windows
    nobody hears Ctrl+C in one, and because somebody can take the rest of the time away."""
    while thread.is_alive() and (left := limit.left()) > 0:
        thread.join(min(left, 1.0))
    return not thread.is_alive()


def printed(pieces: Iterable[bytes]) -> str:
    """What a command has printed, from the pieces that came through a pipe."""
    return io.TextIOWrapper(io.BytesIO(b"".join(pieces)), encoding="utf-8", errors="replace").read()


def execute(
    argv: list[str],
    cwd: Path,
    env: dict[str, str],
    timeout: float | Limit,
    log: Path | None = None,
    errors: list[bytes] | None = None,
) -> tuple[str, int | None]:
    """The output of a command and its exit code; after a timeout what it printed until then, and None. Its errors are
    part of the output, or go into the list `errors` as they come.

    A command is at its end when nobody can write its output or its errors any more, so the limit holds for the
    processes that it leaves behind as well, whichever of the two they have. They are ended with it. If one of them
    stays, the result does not wait for it: it says so and has the output until then. The file `log` gets the output as
    it comes, in case somebody ends this process."""
    limit = timeout if isinstance(timeout, Limit) else Limit(timeout)
    apart = subprocess.STDOUT if errors is None else subprocess.PIPE
    options = {"cwd": cwd, "env": env, "stdout": subprocess.PIPE, "stderr": apart, "bufsize": 0}
    with process_tree(argv, **options) as (proc, end):
        pieces: list[bytes] = []
        note = ""

        def read(pipe: IO[bytes], pieces: list[bytes], log: Path | None) -> None:
            # At its end: a process that stays may go on when the log already has the result (Runner.run()).
            with pipe, open(log or os.devnull, "ab", buffering=0) as file:
                while piece := pipe.read(1 << 16):
                    pieces.append(piece)
                    file.write(piece)

        # Popen.communicate() would keep on Windows what it has read as long as the pipe is open. Each pipe has its
        # own reader, because a command that has filled one of them waits before it writes to the other one.
        streams = [(proc.stdout, pieces, log)] + ([] if errors is None else [(proc.stderr, errors, None)])
        readers = [threading.Thread(target=read, args=stream, daemon=True) for stream in streams]
        try:
            for reader in readers:
                reader.start()
            if not all(joined(reader, limit) for reader in readers):
                raise subprocess.TimeoutExpired(argv, limit.seconds)
            proc.wait(max(0.0, limit.left()))
            code: int | None = proc.returncode
        except BaseException as e:
            for _ in range(10 * ENDING):
                end()  # more than once, because one of them may just have been starting another one
                pause = Limit(0.1)
                if all(joined(reader, pause) for reader in readers):
                    break
            with contextlib.suppress(subprocess.TimeoutExpired):
                proc.wait(ENDING)
            if not isinstance(e, subprocess.TimeoutExpired):
                raise
            code, note = None, f"\n[verify] TIMEOUT after {limit.seconds}s"
            if proc.returncode not in (None, KILLED):
                note += f": the command had ended (exit code {proc.returncode}), a process that it left behind had not"
            if any(reader.is_alive() for reader in readers):
                note += f"\n[verify] a process of the command could not be ended within {ENDING}s and may still run"
    return printed(pieces) + note, code


# The time limit of the check that runs in a thread, for its commands.
CHECK = threading.local()


def capture(
    argv: Sequence[object], *, cwd: Path = ROOT, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    """The result of a short command that the script needs itself, with its output and its errors apart. All such
    commands run here, because a thread cannot end the one that it waits for: within a check a command has the time
    that is left of the check, otherwise COMMAND_LIMIT. At the limit it is ended with all its processes, and that is a
    TimeoutError. So is the start of a command when no time is left."""
    args = [str(a) for a in argv]
    env = os.environ.copy() if env is None else env
    exe = shutil.which(args[0], path=env.get("PATH")) or args[0]
    limit: Limit = getattr(CHECK, "limit", None) or Limit(COMMAND_LIMIT)
    # Before the look at the time: Runner.check() takes the time away and then waits as long as this is set.
    limit.busy = True
    try:
        if limit.left() <= 0:
            raise TimeoutError(f"no time is left for {shlex.join(args)}")
        errors: list[bytes] = []
        output, code = execute([exe, *args[1:]], cwd, env, limit, errors=errors)
        if code is None:
            limit.ended = f"{shlex.join(args)}\n{printed(errors)}{output}"
            raise TimeoutError(limit.ended)
    finally:
        limit.busy = False
    return subprocess.CompletedProcess(args, code, output, printed(errors))


def new_directory(parent: Path, name: str) -> Path:
    """Makes a directory that no other run has: a name that is taken gets a number. The time in a name is not enough,
    for two runs can start in the same second."""
    parent.mkdir(parents=True, exist_ok=True)
    path, number = parent / name, 1
    while True:
        try:
            path.mkdir()
            return path
        except FileExistsError:
            number += 1
            path = parent / f"{name}-{number}"


# The digests of a run's files, as `sha256sum` writes and checks them.
SUMS = "SHA256SUMS"


def sums_of(directory: Path, files: Iterable[Path]) -> dict[str, str]:
    """The digests of files below a directory, by their names in it."""
    return {p.relative_to(directory).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest() for p in files}


def write_sums(directory: Path, files: Iterable[Path]) -> None:
    """Writes down the digests of the files of a run, once it has written them all."""
    lines = [f"{digest}  {name}\n" for name, digest in sums_of(directory, files).items()]
    (directory / SUMS).write_text("".join(lines), encoding="utf-8", newline="\n")


def sum_problems(directory: Path, files: Iterable[Path], promised: object) -> list[str]:
    """Which of the files that a report is to read are not as the run wrote them. ``promised`` is what the run itself
    says about its digests: one of an older version has none, which is worth a note but no problem."""
    if not (directory / SUMS).is_file():
        if promised:
            return [f"{SUMS} is missing: the run did not come to its end, or somebody has removed the file"]
        print(f"note: {directory} has no {SUMS}, so nobody can tell whether its files were changed", file=sys.stderr)
        return []
    lines = (directory / SUMS).read_text(encoding="utf-8").splitlines()
    written = {name: digest for digest, _, name in (line.partition("  ") for line in lines)}
    found = sums_of(directory, (file for file in files if file.is_file()))
    return [f"{name} is not as the run wrote it ({SUMS})" for name in found if written.get(name) != found[name]]


def whole(value: object, least: int = 0) -> TypeGuard[int]:
    """Whether a value from the files of a run is a whole number, and not below ``least``."""
    return isinstance(value, int) and not isinstance(value, bool) and value >= least


@dataclass(frozen=True)
class Step:
    """A command of a profile, and what makes its result a PASS (Runner.run())."""

    name: str
    argv: Sequence[object]
    cwd: Path = ROOT
    mandatory: bool = True
    parse: Callable[[str], dict[str, int]] | None = None
    env: dict[str, str] | None = None
    timeout: float | None = None
    expect: Callable[[str], str | None] | None = None
    evidence: Evidence | None = None
    # Whether a failure is expected, so that nobody needs to see the end of the output.
    quiet: bool = False


class Runner:
    """Runs the steps of a profile, each within a time limit (`limit` seconds unless the step has its own): one that
    hangs is an ERROR, and the next one runs. The evidence is written as it comes about, so that it is there even if
    somebody ends this process."""

    def __init__(self, profile: str, env: dict[str, str], toolchain_note: str, limit: float = STEP_LIMIT) -> None:
        stamp = _dt.datetime.now(_dt.UTC).strftime("%Y%m%dT%H%M%SZ")
        self.profile = profile
        self.env = env
        self.toolchain_note = toolchain_note
        self.limit = limit
        self.out_dir = new_directory(EVIDENCE_ROOT, f"{profile}-{stamp}")
        self.results: list[StepResult] = []
        self.extra: dict[str, object] = {}
        self._write_summary("UNFINISHED")

    def _log_path(self, name: str, number: int | None = None) -> Path:
        number = len(self.results) if number is None else number
        return self.out_dir / f"{number:02d}-{re.sub(r'[^A-Za-z0-9_.-]+', '_', name)[:80]}.log"

    def run(
        self,
        name: str,
        argv: Sequence[object],
        *,
        cwd: Path = ROOT,
        mandatory: bool = True,
        parse: Callable[[str], dict[str, int]] | None = None,
        env: dict[str, str] | None = None,
        timeout: float | None = None,
        expect: Callable[[str], str | None] | None = None,
        evidence: Evidence | None = None,
    ) -> StepResult:
        """Runs one step. A step with a parser must also produce the evidence `evidence` asks for
        (by default: a recognized summary and at least one executed test); exit code 0 without
        it is INCOMPLETE, not PASS."""
        return self.run_all([Step(name, argv, cwd, mandatory, parse, env, timeout, expect, evidence)])[0]

    def run_all(self, steps: Sequence[Step], workers: int = 1) -> list[StepResult]:
        """Runs steps that do not need each other, as many at a time as there are workers, and records them in their
        order."""
        first = len(self.results)
        if workers <= 1 or len(steps) <= 1:
            return [self._record(self._run(step, first + k, []), step.quiet) for k, step in enumerate(steps)]
        limits: list[Limit] = []
        with ThreadPoolExecutor(workers) as pool:
            running = [pool.submit(self._run, step, first + k, limits) for k, step in enumerate(steps)]
            try:
                results = []
                for step, future in zip(steps, running, strict=True):
                    while not wait([future], timeout=1).done:  # in pieces, see joined()
                        pass
                    results.append(self._record(future.result(), step.quiet))
                return results
            except BaseException:
                pool.shutdown(wait=False, cancel_futures=True)
                for limit in limits:
                    limit.end = -math.inf  # ends the commands that run, for which the pool waits
                raise

    def _run(self, step: Step, number: int, limits: list[Limit]) -> StepResult:
        """Runs a step and judges it. Its time limit, which begins now, joins the others."""
        args = [str(a) for a in step.argv]
        env = step.env or self.env
        exe = shutil.which(args[0], path=env.get("PATH")) if not os.path.isabs(args[0]) else args[0]
        if exe is None or not Path(exe).exists():
            note = f"tool not found: {args[0]}"
            return StepResult(
                step.name, args, str(step.cwd), "UNAVAILABLE", None, 0.0, note=note, mandatory=step.mandatory
            )
        log_path = self._log_path(step.name, number)
        print(f"[verify] {step.name}: {' '.join(args)}", flush=True)
        limit = Limit(self.limit if step.timeout is None else step.timeout)
        limits.append(limit)
        start = time.perf_counter()
        output, code = execute([exe, *args[1:]], step.cwd, env, limit, log_path)
        seconds = time.perf_counter() - start
        log_path.write_text(output, encoding="utf-8")
        counts = step.parse(output) if step.parse else {}
        status = "PASS" if code == 0 else ("ERROR" if code is None else "FAIL")
        note = ""
        if status == "PASS" and counts.get("failed", 0):
            status = "FAIL"
        if status == "PASS" and step.expect is not None:
            problem = step.expect(output)
            if problem:
                status, note = "FAIL", problem
        gate = step.evidence
        if gate is None and step.parse:
            gate = DEFAULT_EVIDENCE.get(step.parse)
        if status == "PASS" and gate is not None:
            problem, note = gate.check(counts, output)
            if problem:
                status, note = "INCOMPLETE", problem
        return StepResult(
            step.name,
            args,
            str(step.cwd),
            status,
            code,
            round(seconds, 3),
            counts,
            str(log_path.relative_to(ROOT)),
            note,
            step.mandatory,
        )

    def check(self, name: str, fn: Callable[[], tuple[bool, str]], *, mandatory: bool = True) -> bool:
        """Records an in-process check; `fn` returns (ok, details). At the time limit its command is ended, and it
        cannot start another one (capture()). A thread cannot be ended: the run goes on without it. So a check
        computes, and what changes anything is a step of its own (run())."""
        print(f"[verify] {name}", flush=True)
        start = time.perf_counter()
        limit = Limit(self.limit)
        outcome: list[tuple[str, str]] = []

        def work() -> None:
            CHECK.limit = limit
            try:
                ok, details = fn()
                outcome.append(("PASS" if ok else "FAIL", details))
            except (Exception, SystemExit) as exc:  # recorded as an ERROR step
                outcome.append(("ERROR", f"{type(exc).__name__}: {exc}"))

        worker = threading.Thread(target=work, daemon=True)
        worker.start()
        try:
            done = joined(worker, limit)
        finally:
            # Also when somebody ends the run, whose command would go on elsewhere than on Windows.
            limit.end = -math.inf
            while limit.busy:
                worker.join(0.1)
        if done and not limit.ended:
            status, details = outcome[0]
        else:
            status, details = "ERROR", f"TIMEOUT after {limit.seconds}s{limit.ended and ': ' + limit.ended}"
        log_path = self._log_path(name)
        log_path.write_text(details, encoding="utf-8")
        self._record(
            StepResult(
                name,
                [],
                str(ROOT),
                status,
                None,
                round(time.perf_counter() - start, 3),
                log=str(log_path.relative_to(ROOT)),
                note=details[:300],
                mandatory=mandatory,
            )
        )
        return status == "PASS"

    def skip(self, name: str, reason: str, *, mandatory: bool) -> None:
        status = "UNAVAILABLE" if mandatory else "SKIPPED"
        self._record(StepResult(name, [], str(ROOT), status, None, 0.0, note=reason, mandatory=mandatory))

    def _record(self, result: StepResult, quiet: bool = True) -> StepResult:
        """Writes a result down and prints it, with the end of the output of a step that failed unless it is
        ``quiet``."""
        self.results.append(result)
        self._write_summary("UNFINISHED")
        tag = "" if result.mandatory else " (optional)"
        extra = f" {result.counts}" if result.counts else ""
        note = f" - {result.note}" if result.note and result.status != "PASS" else ""
        print(f"[verify]   -> {result.status}{tag} in {result.seconds:.1f}s{extra}{note}", flush=True)
        if not quiet and result.log and result.status != "PASS":
            tail = (ROOT / result.log).read_text(encoding="utf-8").strip().splitlines()[-40:]
            print("\n".join(f"[verify]   | {line}" for line in tail), flush=True)
        return result

    def ok(self) -> bool:
        return all(r.status == "PASS" for r in self.results if r.mandatory)

    def _write_summary(self, result: str, **more: object) -> Path:
        summary = {
            "profile": self.profile,
            "result": result,
            "platform": platform.platform(),
            "machine": platform.machine(),
            "python": sys.version,
            "toolchain": self.toolchain_note,
            **more,
            "status_counts": self._by_status(),
            "failed_mandatory": [f"{r.name}: {r.status}" for r in self.results if r.mandatory and r.status != "PASS"],
            "steps": [r.__dict__ for r in self.results],
            **self.extra,
        }
        path = self.out_dir / "summary.json"
        path.write_text(json.dumps(summary, indent=2), encoding="utf-8")
        return path

    def _by_status(self) -> dict[str, int]:
        return dict(Counter(r.status for r in self.results))

    def finish(self) -> int:
        result = "PASS" if self.ok() else "FAIL"
        finished = _dt.datetime.now(_dt.UTC).isoformat()
        path = self._write_summary(result, finished_utc=finished, fingerprint=source_fingerprint())
        print(f"[verify] summary: {path.relative_to(ROOT)} -> {result} {self._by_status()}")
        return 0 if result == "PASS" else 1


def cargo_test_counts(output: str) -> dict[str, int]:
    totals = {"passed": 0, "failed": 0, "ignored": 0, "suites": 0}
    for m in re.finditer(r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored", output):
        totals["passed"] += int(m.group(1))
        totals["failed"] += int(m.group(2))
        totals["ignored"] += int(m.group(3))
        totals["suites"] += 1
    return totals


def unittest_counts(output: str) -> dict[str, int]:
    """Counts from unittest's final summary (`Ran N tests`, then OK/FAILED/NO TESTS RAN with
    details such as `skipped=1, expected failures=2`); `summary` marks a recognized status line."""
    counts: dict[str, int] = {}
    ran = re.findall(r"^Ran (\d+) tests? in ", output, re.MULTILINE)
    if ran:
        counts["ran"] = int(ran[-1])
    status = re.findall(r"^(OK|FAILED|NO TESTS RAN)(?: \(([^)]*)\))?\s*$", output, re.MULTILINE)
    if status:
        word, details = status[-1]
        counts["summary"] = 1
        for part in details.split(","):
            key, _, value = part.strip().partition("=")
            if value.isdigit():
                counts[key.replace(" ", "_")] = int(value)
        failed = counts.get("failures", 0) + counts.get("errors", 0) + counts.get("unexpected_successes", 0)
        if word == "FAILED" or failed:
            counts["failed"] = max(failed, 1)
    return counts


def fingerprint_inputs(root: Path = ROOT) -> list[str]:
    """The files and directories (relative to ``root``) whose content the evidence fingerprint
    covers: FINGERPRINT_INPUTS, the Markdown pages except the ledger (their links are checked, and
    the examples of README.md and docs/ run) and the files that pyproject.toml packs into the
    distributions (the readme and the license files)."""
    import tomllib

    project = tomllib.loads((root / "pyproject.toml").read_text(encoding="utf-8")).get("project", {})
    readme = project.get("readme")
    extra = [readme["file"] if isinstance(readme, dict) else readme] if readme else []
    if (root / ".github" / "lab").is_dir():
        extra.append(".github/lab")  # scripts and integration inputs of the lab workflow
    for pattern in project.get("license-files", []):
        extra += [p.relative_to(root).as_posix() for p in sorted(root.glob(pattern))]
    return sorted({*FINGERPRINT_INPUTS, *MARKDOWN_PAGES, *extra} - {LEDGER})


def skip_reasons(output: str) -> list[str]:
    """Reasons of the skipped tests in verbose unittest output (`... skipped 'reason'`)."""
    reasons = []
    for raw in re.findall(r"\.\.\. skipped (.+?)\s*$", output, re.MULTILINE):
        try:
            reasons.append(str(ast.literal_eval(raw)))
        except (ValueError, SyntaxError):
            reasons.append(raw)
    return reasons


def fingerprint_files(root: Path = ROOT) -> list[str]:
    """The files that the evidence fingerprint covers, relative to ``root``, in the order in which
    they are hashed: those of fingerprint_inputs() and below them, without generated output
    (SKIP_DIRS, SKIP_FILES). Only the part of a path below ``root`` counts, so it does not matter where the
    checkout lies, and the order is that of the names (paths compare differently on Windows)."""

    def unreadable(error: OSError) -> None:
        raise error  # by default os.walk leaves such a directory out

    found = set()
    for entry in fingerprint_inputs(root):
        path = root / entry
        if path.is_file():
            found.add(entry)
        elif path.is_dir():
            for directory, below, names in os.walk(path, onerror=unreadable):
                below[:] = [name for name in below if name not in SKIP_DIRS]
                kept = [name for name in names if name not in SKIP_FILES]
                found.update((Path(directory) / name).relative_to(root).as_posix() for name in kept)
    return sorted(found)


def processor() -> str:
    """The name of the processor. (Python knows only the architecture on Linux.)"""
    with_name = Path("/proc/cpuinfo")
    if with_name.is_file():
        for line in with_name.read_text(encoding="utf-8").splitlines():
            if line.startswith("model name"):
                return line.partition(":")[2].strip()
    return platform.processor() or platform.machine()


def source_fingerprint(root: Path = ROOT) -> dict[str, object]:
    """SHA-256 over the name and the content of every file of fingerprint_files(), byte for byte:
    .gitattributes gives every checkout the same line endings, and some test files need theirs."""
    digest = hashlib.sha256()
    files = fingerprint_files(root)
    for name in files:
        digest.update(name.encode() + b"\0" + (root / name).read_bytes() + b"\0")
    info: dict[str, object] = {"sha256": digest.hexdigest(), "files": len(files)}
    git = shutil.which("git")
    if git and (root / ".git").exists():
        info |= {"git_head": None, "git_dirty_entries": None}  # what stays if git fails or hangs
        with contextlib.suppress(TimeoutError):
            head = capture([git, "rev-parse", "HEAD"], cwd=root)
            if head.returncode == 0:
                info["git_head"] = head.stdout.strip()
            status = capture([git, "status", "--porcelain"], cwd=root)
            if status.returncode == 0:
                info["git_dirty_entries"] = len(status.stdout.splitlines())
    return info


def msvc_linker_available() -> bool:
    vswhere = Path(os.environ.get("PROGRAMFILES(X86)", r"C:\Program Files (x86)")) / (
        "Microsoft Visual Studio/Installer/vswhere.exe"
    )
    if not vswhere.exists():
        return False
    tools = "Microsoft.VisualStudio.Component.VC.Tools.x86.x64"
    query = ["-latest", "-products", "*", "-requires", tools, "-property", "installationPath"]
    return bool(capture([vswhere, *query]).stdout.strip())


def find_mingw_bin() -> Path | None:
    override = os.environ.get("CHRONOGRAPH_MINGW_BIN")
    candidates = [Path(override)] if override else []
    candidates.append(Path.home() / ".choosenim" / "toolchains" / "mingw64" / "bin")
    for c in candidates:
        if (c / "dlltool.exe").exists() and (c / "as.exe").exists():
            return c
    for name in ("x86_64-w64-mingw32-gcc", "gcc"):
        gcc = shutil.which(name)
        if gcc and (Path(gcc).parent / "dlltool.exe").exists() and (Path(gcc).parent / "as.exe").exists():
            return Path(gcc).parent
    return None


def toolchain_environment() -> tuple[dict[str, str], str]:
    """Selects the Rust toolchain. On Windows without the MSVC C++ build tools, falls back to the
    user-level x86_64-pc-windows-gnu host toolchain plus MinGW-w64 binutils (dlltool/as are
    needed for PyO3 raw-dylib import libraries)."""
    env = os.environ.copy()
    env.setdefault("CARGO_TERM_COLOR", "never")
    env["PYTHONUTF8"] = "1"
    if os.name != "nt" or env.get("CHRONOGRAPH_FORCE_MSVC") == "1":
        return env, "default host toolchain from rust-toolchain.toml"
    if env.get("CHRONOGRAPH_FORCE_GNU") != "1" and msvc_linker_available():
        return env, f"{PINNED_RUST}-x86_64-pc-windows-msvc (rust-toolchain.toml)"
    toolchain = env.get("CHRONOGRAPH_RUST_TOOLCHAIN", f"{PINNED_RUST}-x86_64-pc-windows-gnu")
    env["RUSTUP_TOOLCHAIN"] = toolchain
    mingw = find_mingw_bin()
    note = f"{toolchain} (MSVC C++ build tools unavailable)"
    if mingw is not None:
        env["PATH"] = str(mingw) + os.pathsep + env.get("PATH", "")
        note += f"; MinGW binutils: {mingw}"
    else:
        note += "; MinGW binutils NOT found (PyO3 wheel builds will fail)"
    return env, note


def venv_python(venv: Path) -> Path:
    return venv / ("Scripts/python.exe" if os.name == "nt" else "bin/python")


def tool_python(r: Runner) -> Path | None:
    """Isolated environment with the pinned development tools (requirements-dev.txt)."""
    venv = ROOT / "build" / "tools" / "venv"
    py = venv_python(venv)
    stamp = venv / "requirements.sha256"
    wanted = hashlib.sha256((ROOT / "requirements-dev.txt").read_bytes()).hexdigest()
    if py.exists() and stamp.exists() and stamp.read_text().strip() == wanted:
        return py
    if shutil.which("uv", path=r.env.get("PATH")):
        if r.run("tool venv", ["uv", "venv", "--python", "3.13", "--allow-existing", venv]).status != "PASS":
            return None
        step = r.run("install pinned dev tools", ["uv", "pip", "install", "--python", py, "-r", "requirements-dev.txt"])
    else:
        if r.run("tool venv", [sys.executable, "-m", "venv", venv]).status != "PASS":
            return None
        step = r.run("install pinned dev tools", [py, "-m", "pip", "install", "-r", "requirements-dev.txt"])
    if step.status != "PASS":
        return None
    stamp.write_text(wanted)
    return py


def python_lint(r: Runner) -> None:
    py = tool_python(r)
    if py is None:
        r.skip("python lint", "pinned tool environment unavailable", mandatory=True)
        return
    r.run("ruff check", [py, "-m", "ruff", "check", *PY_LINT_PATHS])
    r.run("ruff format --check", [py, "-m", "ruff", "format", "--check", *PY_LINT_PATHS])


def site_tests(r: Runner) -> None:
    """Runs the site generator's tests with the pinned tool environment (they need `markdown`)."""
    name = "site build tests (tests/site, pinned tool environment)"
    if not SITE_TESTS.exists():
        r.skip(name, f"{SITE_TESTS.relative_to(ROOT).as_posix()} does not exist in this checkout", mandatory=False)
        return
    py = tool_python(r)
    if py is None:
        r.skip(name, "pinned tool environment unavailable", mandatory=True)
        return
    r.run(
        name,
        [
            py,
            "-I",
            "-m",
            "unittest",
            "discover",
            "-v",
            "-s",
            SITE_TESTS.parent,
            "-t",
            SITE_TESTS.parent,
            "-p",
            SITE_TESTS.name,
        ],
        parse=unittest_counts,
    )


MARKDOWN_PAGES = (
    "README.md",
    "CHANGELOG.md",
    "CONTRIBUTING.md",
    "CODE_OF_CONDUCT.md",
    "SECURITY.md",
    LEDGER,
    "docs",
)


def heading_slug(text: str) -> str:
    """GitHub-style anchor of a Markdown heading (also what the site generator produces)."""
    text = re.sub(r"`([^`]*)`", r"\1", text).strip().lower()
    text = re.sub(r"[^\w\s-]", "", text)
    return re.sub(r"\s", "-", text)


# An inline link or image, a link reference definition, and the attributes of HTML.
LINK_TARGET = re.compile(
    r"""\]\(\s*<?([^)\s>]+)|^ {0,3}\[[^\]]+\]:\s*<?([^\s>]+)|\b(?:src|href)\s*=\s*["']?([^"'\s>]+)""", re.MULTILINE
)


def link_targets(page: str) -> list[str]:
    """What the links and images of a Markdown page point to, outside its code blocks."""
    return ["".join(groups) for groups in LINK_TARGET.findall(re.sub(r"```.*?```", "", page, flags=re.DOTALL))]


def markdown_pages() -> list[Path]:
    pages: list[Path] = []
    for entry in MARKDOWN_PAGES:
        path = ROOT / entry
        pages.extend(sorted(path.glob("*.md")) if path.is_dir() else [path])
    return pages


def check_markdown_links() -> tuple[bool, str]:
    """Every relative link in the documentation points to an existing file, and every anchor
    into a Markdown file to an existing heading."""
    pages = markdown_pages()
    anchors: dict[Path, set[str]] = {}

    def anchors_of(path: Path) -> set[str]:
        if path not in anchors:
            text = re.sub(r"```.*?```", "", path.read_text(encoding="utf-8"), flags=re.DOTALL)
            anchors[path] = {heading_slug(h) for h in re.findall(r"^#{1,6}\s+(.+?)\s*$", text, re.MULTILINE)}
        return anchors[path]

    problems = []
    checked = 0
    for page in pages:
        for target in link_targets(page.read_text(encoding="utf-8")):
            if re.match(r"^[a-z]+:", target):
                continue
            checked += 1
            path_part, _, anchor = target.partition("#")
            dest = (page.parent / path_part).resolve() if path_part else page
            if not dest.exists():
                problems.append(f"{page.relative_to(ROOT)}: missing {target}")
            elif anchor and dest.suffix == ".md" and anchor not in anchors_of(dest):
                problems.append(f"{page.relative_to(ROOT)}: no heading for #{anchor} in {dest.relative_to(ROOT)}")
    summary = f"{checked} relative links in {len(pages)} pages"
    return not problems, summary + ("\n" + "\n".join(problems) if problems else "")


def check_markdown_tables() -> tuple[bool, str]:
    """Every row of a table has the cells of its header: a page does not show those beyond."""
    problems = []
    tables = 0
    for page in markdown_pages():
        text = re.sub(
            r"```.*?```", lambda m: "\n" * m[0].count("\n"), page.read_text(encoding="utf-8"), flags=re.DOTALL
        )
        width = 0
        for number, line in enumerate(text.splitlines(), 1):
            cells = len(re.findall(r"(?<!\\)\|", line)) - 1 if line.startswith("|") else 0
            if cells and width and cells != width:
                problems.append(f"{page.relative_to(ROOT).as_posix()}:{number}: {cells} cells, the header has {width}")
            tables += cells > 0 and width == 0
            width = (width or cells) if cells else 0
    return not problems, "\n".join(problems) or f"{tables} tables"


# How the documentation names the version that it describes. A release changes these statements.
CURRENT_VERSION = re.compile(
    r"Status: (\d+\.\d+)|Chronograph (\d+\.\d+) is\b|contract of Chronograph (\d+\.\d+)"
    r"|(\d+\.\d+) is an?\s+\**unreleased|At (\d+\.\d+) these are|chronograph_vg-(\d+\.\d+\.\d+)"
)
# Pages that tell the history, where other versions are current at their time.
HISTORIES = {"CHANGELOG.md", LEDGER, "docs/decisions.md", "docs/research.md", "docs/performance.md"}


def check_versions() -> tuple[bool, str]:
    """The project has one version: that of pyproject.toml is in every Cargo manifest and heads the
    changelog, and the documentation names no other as the current one."""
    import tomllib

    version = project_version()
    minor = ".".join(version.split(".")[:2])
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]
    declared = {
        "Cargo.toml [workspace.package]": workspace["package"]["version"],
        "Cargo.toml [workspace.dependencies] chronograph-core": workspace["dependencies"]["chronograph-core"][
            "version"
        ],
    }
    for manifest in sorted((ROOT / "crates").glob("*/Cargo.toml")):
        own = tomllib.loads(manifest.read_text(encoding="utf-8"))["package"]["version"]
        if own != {"workspace": True}:
            declared[manifest.relative_to(ROOT).as_posix()] = own
    changes = re.search(r"^## (\S+)", (ROOT / "CHANGELOG.md").read_text(encoding="utf-8"), re.MULTILINE)
    declared["CHANGELOG.md, first section"] = changes[1] if changes else None
    problems = [
        f"{where} says {found}, pyproject.toml {version}" for where, found in declared.items() if found != version
    ]
    statements = 0
    for page in (*markdown_pages(), ROOT / project_table()["readme"]):
        name = page.relative_to(ROOT).as_posix()
        for match in CURRENT_VERSION.finditer(page.read_text(encoding="utf-8")) if name not in HISTORIES else ():
            statements += 1
            if match[match.lastindex or 0] not in (version, minor):
                problems.append(f"{name}: {match[0]!r}, but this is {version}")
    if not statements:
        problems.append("the documentation does not name the current version")
    note = f"{version} in {len(declared)} declarations, and in {statements} statements of the documentation"
    return not problems, "\n".join(problems) or note


BENCH_MANIFEST = ROOT / "crates" / "chronograph-bench" / "Cargo.toml"
GPU_MANIFEST = ROOT / "crates" / "chronograph-gpu" / "Cargo.toml"
# Every Cargo workspace of the repository, each with its own Cargo.lock (the root excludes the
# other two). The dependency advisories and the license inventory of the full profile cover each.
CARGO_WORKSPACES = (
    ("root", ROOT / "Cargo.toml"),
    ("benchmark", BENCH_MANIFEST),
    ("GPU", GPU_MANIFEST),
)


# The other workspaces share the target directory of the first one.
def in_workspace(manifest: Path) -> list[object]:
    return ["--manifest-path", manifest, "--target-dir", ROOT / "target"]


def lint(r: Runner) -> None:
    """Formats and lints: the Rust workspaces, which have a Cargo.lock each, and the Python files."""
    r.run("cargo fmt --check", ["cargo", "fmt", "--all", "--", "--check"])
    clippy = ["--all-targets", "--locked", "--", "-D", "warnings"]
    r.run("cargo clippy (workspace, all targets, -D warnings)", ["cargo", "clippy", "--workspace", *clippy])
    for name, manifest in (("benchmark", BENCH_MANIFEST), ("GPU", GPU_MANIFEST)):
        fmt = ["cargo", "fmt", "--manifest-path", manifest, "--all", "--", "--check"]
        r.run(f"cargo fmt --check ({name} workspace)", fmt)
        r.run(f"cargo clippy ({name} workspace, -D warnings)", ["cargo", "clippy", *in_workspace(manifest), *clippy])
    python_lint(r)


def native_tests(r: Runner) -> None:
    """The Rust tests of the library, its extension example and the protocol of the WebAssembly module."""
    r.run("cargo test (native crates)", [*CARGO_TEST, "--locked"], parse=cargo_test_counts)


def other_workspaces(r: Runner) -> None:
    """The Rust tests of the benchmark and of the GPU kernels, and an example."""
    r.run(
        "cargo test (benchmark workspace)",
        ["cargo", "test", *in_workspace(BENCH_MANIFEST), "--locked"],
        parse=cargo_test_counts,
    )
    # The tests of the GPU kernels compare every kernel with the CPU on the default adapter and skip
    # without one, unless CHRONOGRAPH_REQUIRE_GPU=1.
    r.run(
        "cargo test (GPU workspace; skipped without an adapter)",
        ["cargo", "test", *in_workspace(GPU_MANIFEST), "--locked", "--", "--nocapture"],
        parse=cargo_test_counts,
        evidence=GpuTests(),
    )
    r.run(
        "rust example what_if",
        ["cargo", "run", "--locked", "-q", "-p", "chronograph-core", "--example", "what_if"],
        expect=lambda out: None if "Some(13)" in out else "unexpected example output",
    )


def script_tests(r: Runner) -> None:
    """The tests of the scripts: the site generator, the benchmark reports and the verification gates."""
    site_tests(r)
    r.run(
        "script self-tests (tests/scripts: benchmark reports, verification gates)",
        [sys.executable, "-I", PARALLEL_UNITTEST, "-s", SCRIPT_TESTS],
        parse=unittest_counts,
    )


def documents(r: Runner) -> None:
    """What the documentation and the metadata say, and the oracle of the acceptance contract."""
    r.check("documentation links resolve (files and heading anchors)", check_markdown_links)
    r.check("documentation tables (every row has the cells of its header)", check_markdown_tables)
    r.check("one version (manifests, changelog, documentation)", check_versions)
    r.check("license metadata (every manifest, license files present)", check_license_metadata)
    r.run(
        "third-party notices match Cargo.lock (THIRD-PARTY-NOTICES.txt)",
        [sys.executable, "scripts/third_party_notices.py", "--check"],
    )
    r.run(
        "acceptance oracle",
        [sys.executable, "acceptance/test_public.py", "--oracle-only"],
        parse=unittest_counts,
        evidence=UnitTests(total=ORACLE_TESTS),
    )


# The independent acceptance contract (acceptance/test_public.py): 2 oracle tests (also run alone
# with --oracle-only) and 6 tests of the public API.
ORACLE_TESTS = 2
ACCEPTANCE_TESTS = 8


LICENSE_EXPRESSION = "MIT OR Apache-2.0"
LICENSE_FILES = ("LICENSE-MIT", "LICENSE-APACHE", "THIRD-PARTY-NOTICES.txt")
CORE = "crates/chronograph-core"


def check_license_metadata() -> tuple[bool, str]:
    """Every Cargo manifest and pyproject.toml declare the project license, and the files exist: also
    in the core crate, which is published on its own, and in each suite that its tests vendor."""
    import tomllib

    problems = [f"missing {name}" for name in LICENSE_FILES if not (ROOT / name).is_file()]
    for name in ("LICENSE-MIT", "LICENSE-APACHE"):
        copy = ROOT / CORE / name
        if not copy.is_file() or copy.read_bytes() != (ROOT / name).read_bytes():
            problems.append(f"{CORE}/{name} is not a copy of {name}")
    for suite in sorted(path for path in (ROOT / CORE / "tests" / "data").iterdir() if path.is_dir()):
        if not any((suite / name).is_file() for name in ("LICENSE", "LICENSE.md")):
            problems.append(f"{suite.relative_to(ROOT).as_posix()}: no license file")
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    if workspace["workspace"]["package"].get("license") != LICENSE_EXPRESSION:
        problems.append("Cargo.toml [workspace.package] license")
    for manifest in sorted((ROOT / "crates").glob("*/Cargo.toml")):
        declared = tomllib.loads(manifest.read_text(encoding="utf-8"))["package"].get("license")
        if declared not in ({"workspace": True}, LICENSE_EXPRESSION):
            problems.append(f"{manifest.relative_to(ROOT).as_posix()}: license {declared!r}")
    project = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))["project"]
    if project.get("license") != LICENSE_EXPRESSION:
        problems.append(f"pyproject.toml: license {project.get('license')!r}")
    if sorted(project.get("license-files", [])) != sorted(LICENSE_FILES):
        problems.append(f"pyproject.toml: license-files {project.get('license-files')!r}")
    note = (
        f"{LICENSE_EXPRESSION} in Cargo.toml, every crate and pyproject.toml; {', '.join(LICENSE_FILES)} present; "
        f"license files in {CORE} and in every suite of its tests/data"
    )
    return not problems, "; ".join(problems) or note


# ---------------------------------------------------------------- dist

# The name on PyPI (docs/decisions.md, 37).
DISTRIBUTION = "chronograph-vg"


def project_table() -> dict[str, Any]:
    """The [project] table of pyproject.toml."""
    import tomllib

    table: dict[str, Any] = tomllib.loads((ROOT / "pyproject.toml").read_text(encoding="utf-8"))["project"]
    return table


def project_version() -> str:
    return str(project_table()["version"])


def release_name() -> str:
    """How the file names of the wheels and of the source distribution begin."""
    return f"{DISTRIBUTION.replace('-', '_')}-{project_version()}"


def expected_metadata() -> dict[str, Sequence[str]]:
    """The core metadata of the distributions: what pyproject.toml declares, with the name, the
    license and the range of CPython versions that this script verifies."""
    project = project_table()
    return {
        "Metadata-Version": ["2.4"],
        "Name": [DISTRIBUTION],
        "Version": [project["version"]],
        "Summary": [project["description"]],
        "Keywords": [",".join(project["keywords"])],
        "Requires-Python": [f">={PYTHONS[0]}"],
        "License-Expression": [LICENSE_EXPRESSION],
        "License-File": LICENSE_FILES,
        "Classifier": project["classifiers"],
        "Project-URL": [f"{label}, {url}" for label, url in project["urls"].items()],
        "Description-Content-Type": ["text/markdown; charset=UTF-8; variant=GFM"],
        "Requires-Dist": project.get("dependencies", []),
    }


def check_headers(name: str, text: str, expected: Mapping[str, Sequence[str]]) -> list[str]:
    """What is wrong with the metadata file ``name``: every header of ``expected`` must occur with
    exactly these values, in any order, so another, a repeated and a missing one are problems."""
    message = email.message_from_string(text)
    problems = []
    for header, values in expected.items():
        found = [" ".join(str(value).split()) for value in message.get_all(header, [])]
        if sorted(found) != sorted(values):
            problems.append(f"{name}: {header} is {found}, expected {list(values)}")
    return problems


def description_of(metadata: str) -> str:
    """The body of a METADATA or PKG-INFO file: the readme, as the page of the registry shows it."""
    return str(email.message_from_string(metadata).get_payload())


def check_description(name: str, description: str) -> list[str]:
    """What is wrong with the description in the file ``name`` of a package. A registry shows it without
    the files around it and without anchors at its headings, so a link that is not absolute is dead there."""
    if not description.strip():
        return [f"{name}: no description"]
    relative = [target for target in link_targets(description) if not re.match(r"(?:https?|mailto):", target)]
    return [f"{name}: relative link {target}" for target in relative]


# Interpreter used to build each wheel family: the oldest supported CPython for the classic
# Stable ABI, free-threaded 3.15 for abi3t (one wheel for GIL-enabled and free-threaded 3.15+).
FAMILY_BUILD_PYTHON = {"abi3": "3.11", "abi3t": "3.15t"}


def wheel_family(version: str) -> str:
    """The wheel an installer picks for CPython `version` ("3.13", "3.14t", ...) when every
    family is published: `abi3` (cp311-abi3) for GIL-enabled 3.11-3.14, `abi3t`
    (cp315-abi3.abi3t) for 3.15 and later, version-specific `cpXYt` for older free-threaded
    builds, which have no Stable ABI."""
    major, minor = (int(x) for x in version.rstrip("t").split(".")[:2])
    if (major, minor) >= (3, 15):
        return "abi3t"
    return f"cp{major}{minor}t" if version.endswith("t") else "abi3"


def wheel_tags(family: str) -> tuple[str, str]:
    """The Python tag and the ABI tag of a wheel family."""
    if family == "abi3":
        return "cp311", "abi3"
    if family == "abi3t":
        return "cp315", "abi3.abi3t"
    return family.removesuffix("t"), family


# {name}-{version}-{Python tag}-{ABI tag}-{platform tag}.whl: no part has a hyphen, so a name can be read in one way
# only. A tag can stand for several, with dots between them; the platforms are those of native code.
PLATFORM = (
    r"(?:win32|win_(?:amd64|arm64)|(?:macosx|manylinux|musllinux)_\d+_\d+_\w+|manylinux(?:1|2010|2014)_\w+|linux_\w+)"
)
WHEEL_NAME = re.compile(rf"([^-]+-[^-]+)-([^-]+)-([^-]+)-({PLATFORM}(?:\.{PLATFORM})*)\.whl")


def extension_module(abi: str, platform: str) -> str:
    """The pattern of the file name that maturin gives the extension module in a wheel with these tags."""
    if platform.startswith("win"):
        return r"_native\.pyd" if abi.startswith("abi3") else rf"_native\.{abi}-{platform}\.pyd"
    abi = abi.rpartition(".")[2] if abi.startswith("abi3") else abi.replace("cp", "cpython-", 1)
    return rf"_native\.{abi}(?:-[\w-]+)?\.so"


def repository_files(*places: str) -> dict[str, bytes]:
    """What the repository holds at and below these places, by name. Git says which files these are: maturin and cargo
    also pack others that lie in a directory. Only a source archive has no git; there every file counts."""
    names = fingerprint_files(ROOT)
    git = shutil.which("git")
    if git and (ROOT / ".git").exists():
        listed = capture([git, "ls-files", "-z", "--", *places], cwd=ROOT)
        listed.check_returncode()
        names = listed.stdout.split("\0")
    below = tuple(f"{place}/" for place in places)
    return {name: (ROOT / name).read_bytes() for name in names if name in places or name.startswith(below)}


def check_files(found: Sequence[tuple[str, bytes]], source: Mapping[str, bytes], made: Collection[str]) -> list[str]:
    """What is wrong with the files of an archive, given by name and content: it must hold those of ``source`` as they
    are in the repository, those that the build makes (``made``), each once, and nothing else."""
    times = Counter(name for name, _ in found)
    expected = {*source, *made}
    problems = [f"missing {name}" for name in sorted(expected - times.keys())]
    problems += [f"unexpected {name}" for name in sorted(times.keys() - expected)]
    problems += [f"{name} occurs {n} times" for name, n in sorted(times.items()) if n > 1]
    kept = source.keys() - set(made)
    return problems + [
        f"{name} is not that of the repository" for name, x in found if name in kept and x != source[name]
    ]


# The bill of materials that maturin adds: the crates that the extension module links.
SBOM = "sboms/chronograph-python.cyclonedx.json"


def record_digest(data: bytes) -> str:
    """The digest of a file as RECORD has it."""
    return "sha256=" + base64.urlsafe_b64encode(hashlib.sha256(data).digest()).decode().rstrip("=")


def check_record(record: bytes, path: str, files: Mapping[str, bytes]) -> list[str]:
    """What is wrong with the RECORD at ``path`` in a wheel with these ``files``: a row of three fields must list each
    of them once, by name, digest and size, and the file itself without the last two. Installers refuse a wheel for a
    row that they cannot read, and PyPI refuses one with files that are not listed."""
    try:
        rows = list(csv.reader(io.StringIO(record.decode(), newline=""), strict=True))
    except (UnicodeDecodeError, csv.Error) as e:
        return [f"RECORD cannot be read: {e}"]
    problems = [
        f"RECORD: row {n} has {len(row)} fields, not 3: {row}" for n, row in enumerate(rows, 1) if len(row) != 3
    ]
    times = Counter(row[0] for row in rows if row)
    problems += [f"RECORD lists {name} {n} times" for name, n in sorted(times.items()) if n > 1]
    problems += [f"RECORD does not list {name}" for name in sorted(files.keys() - times.keys())]
    problems += [f"RECORD lists {name!r}, which is not there" for name in sorted(times.keys() - files.keys())]
    expected = {name: [name, record_digest(x), str(len(x))] for name, x in files.items()} | {path: [path, "", ""]}
    return problems + [
        f"RECORD is wrong about {row[0]}: {','.join(row[1:])} instead of {','.join(expected[row[0]][1:])}"
        for row in rows
        if len(row) == 3 and row[0] in files and row != expected[row[0]]
    ]


def check_entry_points(text: str) -> list[str]:
    """What is wrong with the entry_points.txt of a wheel, by which other packages find the parts of this one: it must
    have the entry points of pyproject.toml, and no command."""
    parser = configparser.ConfigParser(delimiters=("=",), interpolation=None)
    parser.optionxform = str  # type: ignore[assignment,method-assign]
    try:
        parser.read_string(text)
    except configparser.Error as e:
        return [f"entry_points.txt cannot be read: {e}"]
    found = {group: dict(parser[group]) for group in parser.sections()}
    expected = project_table().get("entry-points", {})
    return [] if found == expected else [f"entry_points.txt: {found} instead of {expected}"]


def check_wheel(wheel: Path, family: str = "abi3", *, repaired: Collection[str] = ()) -> tuple[bool, str]:
    """Whether a wheel is what the project declares: the file name of its family, the same tags in WHEEL, the metadata,
    a description that stands alone, and exactly the files of the Python packages, one extension module for these tags,
    the license files and the records of the build, with their digests and sizes in RECORD."""
    release = release_name()
    data = wheel.read_bytes()
    with zipfile.ZipFile(io.BytesIO(data)) as z:
        entries = z.infolist()
        found = [(entry.filename, z.read(entry)) for entry in entries]
    files = dict(found)
    infos = sorted({name.split("/")[0] for name in files if ".dist-info/" in name})
    info = infos[0] if infos else ""
    records = {name: files.get(f"{info}/{name}", b"") for name in ("METADATA", "WHEEL", "RECORD")}
    text = {name: x.decode(errors="replace") for name, x in records.items()}
    problems = [f"{name} is not UTF-8" for name in ("METADATA", "WHEEL") if text[name].encode() != records[name]]
    # uv refuses a wheel for either. The first file must be at the start, and the end record (22 bytes) at the end.
    if min((entry.header_offset for entry in entries), default=0) > 0 or data[-22:-18] != b"PK\5\6":
        problems.append("bytes before or after the archive")
    if other := sorted({entry.compress_type for entry in entries} - {zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED}):
        problems.append(f"compression methods {other}, which not every installer knows")
    python, abi = wheel_tags(family)
    name = WHEEL_NAME.fullmatch(wheel.name)
    if name is None or name.groups()[:3] != (release, python, abi):
        problems.append(f"file name {wheel.name} is not {release}-{python}-{abi}-<platform>.whl")
    if infos != [f"{release}.dist-info"]:
        problems.append(f"metadata in {infos}, not in {release}.dist-info")
    problems += check_headers("METADATA", text["METADATA"], expected_metadata())
    problems += check_description("METADATA", description_of(text["METADATA"]))
    headers = {"Wheel-Version": ["1.0"], "Root-Is-Purelib": ["false"]}
    module = r"_native\..*"
    if name is not None:
        # A compressed tag set (cp315-abi3.abi3t-win_amd64) stands for every combination of its parts.
        headers["Tag"] = ["-".join(tag) for tag in itertools.product(*(x.split(".") for x in name.groups()[1:]))]
        module = extension_module(name[3], name[4])
    problems += check_headers("WHEEL", text["WHEEL"], headers)
    source = {name.removeprefix("python/"): x for name, x in repository_files(*PY_PACKAGES).items()}
    modules = [name for name in files if re.fullmatch(f"chronograph/{module}", name) and name not in source]
    if not modules:
        problems.append(f"missing the extension module chronograph/{module}")
    source |= {f"{info}/licenses/{name}": x for name, x in repository_files(*LICENSE_FILES).items()}
    made = (*modules[:1], *(f"{info}/{name}" for name in ("METADATA", "WHEEL", "RECORD", SBOM, "entry_points.txt")))
    problems += check_files(found, source, (*made, *repaired))
    if f"{info}/entry_points.txt" in files:
        problems += check_entry_points(files[f"{info}/entry_points.txt"].decode(errors="replace"))
    if f"{info}/RECORD" in files:
        problems += check_record(records["RECORD"], f"{info}/RECORD", files)
    details = "files:\n  " + "\n  ".join(files) + "\n" + "\n".join(f"{n}:\n{t}" for n, t in text.items())
    return (not problems, ("PROBLEMS: " + "; ".join(problems) + "\n" if problems else "") + details)


def archive_files(archive: Path) -> tuple[list[str], list[tuple[str, bytes]]]:
    """The directories at the top of a tar archive, and its files by their path below."""
    import tarfile

    with tarfile.open(archive) as t:
        # A link is a file without the content of the repository's.
        members = [(m.name, t.extractfile(m)) for m in t.getmembers() if not m.isdir()]
        found = [(name, file.read() if file is not None else b"") for name, file in members]
    return sorted({name.split("/")[0] for name, _ in found}), [(name.partition("/")[2], x) for name, x in found]


def check_sdist(sdist: Path) -> tuple[bool, str]:
    """Whether a source distribution is what the project declares: its file name, the metadata, a description that
    stands alone, and exactly the files of the repository that the extension module and the package are made of (the
    whole core crate, so that its tests run there too), all below one directory."""
    release = release_name()
    tops, found = archive_files(sdist)
    text = dict(found).get("PKG-INFO", b"").decode()
    problems = []
    if sdist.name != f"{release}.tar.gz":
        problems.append(f"file name {sdist.name} is not {release}.tar.gz")
    if tops != [release]:
        problems.append(f"files below {tops}, not below {release}")
    problems += check_headers("PKG-INFO", text, expected_metadata())
    problems += check_description("PKG-INFO", description_of(text))
    places = (CORE, "crates/chronograph-python", *PY_PACKAGES, "Cargo.toml", "Cargo.lock", "pyproject.toml")
    source = repository_files(*places, project_table()["readme"], *LICENSE_FILES)
    # maturin leaves the crates that are not packed out of the workspace's manifest.
    problems += check_files(found, source, ("PKG-INFO", "Cargo.toml"))
    listing = "\n".join(name for name, _ in found)
    return (not problems, ("PROBLEMS: " + "; ".join(problems) + "\n" if problems else "") + listing)


# The size that crates.io accepts.
CRATE_LIMIT = 10 * 1024 * 1024


def check_crate(crate: Path) -> tuple[bool, str]:
    """Whether the packed core crate is what the project declares and complete: the name and version,
    the license, a readme that stands alone, every file of its directory, and nothing else."""
    import tomllib

    release = f"chronograph-core-{project_version()}"
    tops, found = archive_files(crate)
    files = dict(found)
    package = tomllib.loads(files.get("Cargo.toml", b"").decode()).get("package", {})
    problems = []
    if crate.name != f"{release}.crate" or crate.stat().st_size > CRATE_LIMIT:
        problems.append(f"{crate.name} ({crate.stat().st_size} bytes) is not {release}.crate, or above {CRATE_LIMIT}")
    if tops != [release]:
        problems.append(f"files below {tops}, not below {release}")
    declared = {"name": "chronograph-core", "license": LICENSE_EXPRESSION, "readme": "README.md"}
    for field_, value in declared.items():
        if package.get(field_) != value:
            problems.append(f"Cargo.toml: {field_} is {package.get(field_)!r}, expected {value!r}")
    problems += check_description("README.md", files.get("README.md", b"").decode())
    source = {name.removeprefix(f"{CORE}/"): x for name, x in repository_files(CORE).items()}
    # Cargo writes the manifest anew and notes the commit, if there is one.
    made = {"Cargo.toml", "Cargo.toml.orig", "Cargo.lock"} | ({".cargo_vcs_info.json"} & files.keys())
    problems += check_files(found, source, made)
    listing = f"{len(files)} files, {crate.stat().st_size} bytes\n" + "\n".join(sorted(files))
    return not problems, ("PROBLEMS: " + "; ".join(problems) + "\n" if problems else "") + listing


PROVENANCE = (
    "import sys, chronograph, chronograph._native as n\n"
    "assert n.__file__.startswith(sys.prefix), (n.__file__, sys.prefix)\n"
    "assert chronograph.__file__.startswith(sys.prefix)\n"
    "print('provenance ok', sys.version.split()[0], n.__file__)\n"
)

EXTERNAL_CONSUMER_MAIN = r"""
use chronograph_core::{Graph, ShortestPaths, UpdateMode};

fn main() -> Result<(), chronograph_core::Error> {
    let mut g = Graph::directed();
    g.add_nodes(["Tokyo", "Nagoya", "Osaka", "Fukuoka"])?;
    g.add_edges([("Tokyo", "Nagoya", 3), ("Nagoya", "Osaka", 2), ("Tokyo", "Osaka", 9), ("Osaka", "Fukuoka", 4)])?;
    let base = g.commit("baseline");
    let paths = ShortestPaths::build(&base, "Tokyo")?;
    let mut express = base.branch();
    express.add_edge("Tokyo", "Fukuoka", 6)?;
    let fast = paths.at(&express.commit("new link"))?;
    assert_eq!(fast.mode(), UpdateMode::Incremental);
    println!("external consumer: {:?} {:?}", paths.distance_to("Fukuoka")?, fast.distance_to("Fukuoka")?);
    Ok(())
}
"""


def remove_temp(path: Path) -> None:
    """Deletes a scratch directory unless CHRONOGRAPH_KEEP_TEMP=1 (logs live in build/evidence)."""
    if os.environ.get("CHRONOGRAPH_KEEP_TEMP") != "1":
        shutil.rmtree(path, ignore_errors=True)


PY_TESTS = ROOT / "tests" / "python"


def pinned(name: str) -> str:
    """The `name==version` line of requirements-dev.txt."""
    for line in (ROOT / "requirements-dev.txt").read_text(encoding="utf-8").splitlines():
        if line.split("==")[0].strip() == name:
            return line.strip()
    raise KeyError(f"{name} is not pinned in requirements-dev.txt")


def install_test_requirements(r: Runner, py: Path, label: str) -> bool:
    return (
        r.run(
            f"{label}install test requirements (requirements-test.txt)",
            ["uv", "pip", "install", "--python", py, "-r", ROOT / "requirements-test.txt"],
        ).status
        == "PASS"
    )


def python_suite_skips(version: str, *, numpy: bool = False) -> frozenset[str]:
    """Skip reasons the Python suite may report under CPython `version` ("3.13", "3.14t", ...): a missing
    package of ONE_PYTHON (unless ``numpy`` requires them), the GIL checks of test_threads.py, which run
    only on free-threaded builds, and the GIL-release check of test_repository.py, which has no GIL to
    observe there."""
    allowed = set() if numpy else {f"{package.lower()} is not installed" for package in ONE_PYTHON}
    allowed.add("no GIL to release" if version.endswith("t") else "free-threaded CPython only")
    return frozenset(allowed)


def this_python() -> str:
    """The version of the interpreter that runs this script, as in PYTHONS."""
    free_threaded = sysconfig.get_config_var("Py_GIL_DISABLED")
    return f"{sys.version_info.major}.{sys.version_info.minor}{'t' if free_threaded else ''}"


def uv_python_request(version: str) -> str:
    """The uv request for CPython `version` ("3.13", "3.15t", ...). uv may satisfy a plain 3.14+
    request with a free-threaded interpreter (a managed 3.15t installed for the abi3t build comes
    before the system 3.15), so GIL-enabled builds are requested explicitly."""
    if version.endswith("t"):
        return version
    major, minor = (int(x) for x in version.split(".")[:2])
    return f"{version}+gil" if (major, minor) >= (3, 14) else version


def check_interpreter(py: Path, version: str) -> tuple[bool, str]:
    """Whether venv interpreter `py` is the CPython build `version` names (minor version, and
    free-threaded exactly when the request ends in `t`)."""
    probe = capture(
        [
            py,
            "-I",
            "-c",
            "import sys, sysconfig; v = sys.version_info; "
            "print(f\"{v.major}.{v.minor}{'t' if sysconfig.get_config_var('Py_GIL_DISABLED') else ''}\")",
        ]
    )
    found = probe.stdout.strip()
    expected = ".".join(version.rstrip("t").split(".")[:2]) + ("t" if version.endswith("t") else "")
    if found != expected:
        return False, f"the venv runs CPython {found or '?'} ({probe.stderr.strip()[:120]}), not {expected}"
    return True, f"CPython {found}"


# Built artifacts are installed with `--no-cache`: uv reuses its cached copy of a wheel with the
# same file name, so a rebuilt wheel whose version did not change installed the files of an
# earlier build (a fresh copy in a new directory did too; `--no-cache` installed the new files).
INSTALL_ARTIFACT = ["uv", "pip", "install", "--no-cache"]


def wheel_files(wheel: Path) -> dict[str, bytes]:
    """The files of `wheel` by their path under site-packages (RECORD is rewritten on install)."""
    with zipfile.ZipFile(wheel) as z:
        return {n: z.read(n) for n in z.namelist() if not n.endswith("/") and not n.endswith(".dist-info/RECORD")}


def check_installed(py: Path, expected: dict[str, bytes]) -> tuple[bool, str]:
    """Whether interpreter `py` has every file of `expected` installed byte for byte."""
    # UTF-8 also for a path that the locale's encoding cannot hold.
    probe = capture([py, "-I", "-X", "utf8", "-c", "import sysconfig; print(sysconfig.get_paths()['platlib'])"])
    return compare_installed(Path(probe.stdout.strip()) if probe.stdout.strip() else None, expected)


def compare_installed(site: Path | None, expected: dict[str, bytes]) -> tuple[bool, str]:
    if site is None or not expected:
        return False, f"nothing to compare (site-packages {site}, {len(expected)} files)"
    differ = sorted(n for n, data in expected.items() if not (site / n).is_file() or (site / n).read_bytes() != data)
    if differ:
        return False, f"{len(differ)} of {len(expected)} installed files differ from the artifact: {differ[:3]}"
    return True, f"{len(expected)} installed files equal the artifact's"


def python_tests(
    r: Runner, py: Path, version: str, cwd: Path, label: str, *, numpy: bool = False, every_case: bool = True
) -> None:
    """Runs every tests/python module against the package installed for `py`, which is CPython `version`;
    NetworkX must be present (CHRONOGRAPH_REQUIRE_NETWORKX=1 turns a missing oracle into a failure
    instead of a skip), and with ``numpy`` the packages of ONE_PYTHON too (CHRONOGRAPH_REQUIRE_NUMPY,
    _SCIPY and _ARROW). Verbose output names every skip, so that only the known platform skips can pass. Without
    ``every_case`` the longest comparisons try one in four of their random cases (tests/python/_cases.py)."""
    env = dict(r.env, CHRONOGRAPH_REQUIRE_NETWORKX="1")
    if numpy:
        env["CHRONOGRAPH_REQUIRE_NUMPY"] = "1"
        env["CHRONOGRAPH_REQUIRE_SCIPY"] = "1"
        env["CHRONOGRAPH_REQUIRE_ARROW"] = "1"
    if not every_case:
        env |= ONE_CASE_IN_FOUR
    required = f", {', '.join(ONE_PYTHON)} required" if numpy else ""
    r.run(
        f"{label}Python test suite (installed wheel, -I{required}{'' if every_case else ', one random case in four'})",
        [py, "-I", PARALLEL_UNITTEST, "-s", PY_TESTS],
        cwd=cwd,
        env=env,
        parse=unittest_counts,
        evidence=UnitTests(allowed_skips=python_suite_skips(version, numpy=numpy)),
    )


def networkx_suite(r: Runner, py: Path, cwd: Path, label: str) -> None:
    """Runs NetworkX's own tests with the backend that the installed package registers. scripts/networkx_suite.toml has
    the expected numbers, which are those on Linux, and every test that is left out or has to fail with its reason."""
    name = f"{label}NetworkX's own tests with the backend (installed wheel, -I)"
    if sys.platform != "linux":
        r.skip(name, "the numbers of its tests are those on Linux", mandatory=False)
        return
    r.run(name, [py, "-I", ROOT / "scripts" / "networkx_suite.py"], cwd=cwd)


def stubtest(r: Runner, py: Path, cwd: Path, label: str) -> None:
    """Compares python/chronograph/_native.pyi with the installed extension module (run after
    the tests, because it installs the pinned mypy into the same environment)."""
    mypy = pinned("mypy")
    if r.run(f"{label}install {mypy} for stubtest", ["uv", "pip", "install", "--python", py, mypy]).status != "PASS":
        return
    r.run(
        f"{label}stubtest chronograph._native (stubs match the runtime module)",
        [
            py,
            "-I",
            "-m",
            "mypy.stubtest",
            "chronograph._native",
            "--allowlist",
            ROOT / "scripts" / "stubtest-allowlist.txt",
        ],
        cwd=cwd,
    )


def keep_artifacts(r: Runner, artifacts: Sequence[Path]) -> None:
    """Copies what a run has built and checked to build/dist, into a directory with the name of the run: files of the
    same names from another build must not come between them and their sums."""
    keep = new_directory(ROOT / "build" / "dist", r.out_dir.name)
    sums = {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in artifacts}
    for p in artifacts:
        shutil.copy2(p, keep / p.name)
    for place in (r.out_dir, keep):
        (place / "SHA256SUMS").write_text("".join(f"{h}  {n}\n" for n, h in sums.items()), encoding="utf-8")
    r.extra["artifacts"] = {p.name: {"sha256": sums[p.name], "bytes": p.stat().st_size} for p in artifacts}
    r.extra["artifacts_kept"] = keep.relative_to(ROOT).as_posix()


def profile_dist(r: Runner, pythons: Sequence[str], parts: Collection[str]) -> None:
    """Builds the packages, and installs and tests each of them outside the checkout."""
    if shutil.which("uv", path=r.env.get("PATH")) is None:
        r.skip("dist", "uv is required for isolated builds (https://docs.astral.sh/uv/)", mandatory=True)
        return
    tmp = Path(tempfile.mkdtemp(prefix="chronograph dist "))
    r.extra["dist_tmp"] = str(tmp)
    try:
        outside = tmp / "outside checkout"
        outside.mkdir()
        if "wheels" in parts and (sdist := build_sdist(r, tmp / "dist")):
            wheels = build_wheels(r, pythons, unpack_sdist(sdist, tmp / "source"), tmp / "dist")
            keep_artifacts(r, [*wheels.values(), sdist])
            install_wheels(r, pythons, wheels, tmp, outside)
        if "crate" in parts or "crate-tests" in parts:
            package = packed_crate(r, tmp)
            if package is None:
                r.skip("the packed crate", "the core crate could not be packed", mandatory=True)
            else:
                if "crate-tests" in parts:
                    test_crate(r, package)
                if "crate" in parts:
                    use_crate(r, package, tmp)
    finally:
        remove_temp(tmp)


def build_wheels(r: Runner, pythons: Sequence[str], source: Path, dist: Path) -> dict[str, Path]:
    """Builds the wheel of every family that these versions need from the unpacked source distribution, as an installer
    would do without a wheel. So nothing is missing in it. Checks the wheels."""
    wheels: dict[str, Path] = {}
    for family in sorted({wheel_family(v) for v in pythons}):
        interpreter = FAMILY_BUILD_PYTHON.get(family) or next(v for v in pythons if wheel_family(v) == family)
        out = dist / family
        step = r.run(
            f"uv build --wheel ({family}, CPython {interpreter}, isolated)",
            ["uv", "build", "--wheel", "--python", interpreter, "--out-dir", out, source],
        )
        built = sorted(out.glob("*.whl"))
        if step.status == "PASS" and built:
            wheels[family] = built[0]
            r.check(f"wheel contents and metadata ({family})", lambda w=built[0], f=family: check_wheel(w, f))
    return wheels


def build_sdist(r: Runner, dist: Path) -> Path | None:
    """Builds and checks the source distribution."""
    r.run("uv build --sdist (isolated)", ["uv", "build", "--sdist", "--out-dir", dist])
    built = sorted(dist.glob("*.tar.gz"))
    if not built:
        r.skip("source distribution", "missing after the build", mandatory=True)
        return None
    r.check("sdist contents", lambda: check_sdist(built[0]))
    return built[0]


def unpack_sdist(sdist: Path, directory: Path) -> Path:
    """Unpacks the source distribution outside the checkout. It leaves the compiler to its user; here it is the one of
    the repository."""
    import tarfile

    with tarfile.open(sdist) as t:
        t.extractall(directory, filter="data")
    source = directory / release_name()
    shutil.copy2(ROOT / "rust-toolchain.toml", source / "rust-toolchain.toml")
    return source


def install_wheels(r: Runner, pythons: Sequence[str], wheels: Mapping[str, Path], tmp: Path, outside: Path) -> None:
    """Installs for every version the wheel that an installer would choose, and tests it."""
    (outside / "provenance.py").write_text(PROVENANCE, encoding="utf-8")
    typed_target = None
    tried: set[Path] = set()
    for version in pythons:
        request = uv_python_request(version)
        try:
            find = capture(["uv", "python", "find", request], env=r.env)
            absent = find.stderr.strip() if find.returncode else None
        except TimeoutError as e:
            absent = f"uv hangs: {e}"
        if absent is not None:
            r.skip(f"CPython {version}", f"interpreter not available locally ({absent[:120]})", mandatory=True)
            continue
        wheel = wheels.get(wheel_family(version))
        if wheel is None:
            r.skip(f"CPython {version}", f"no {wheel_family(version)} wheel was built", mandatory=True)
            continue
        venv = tmp / f"venv {version}"
        py = venv_python(venv)
        if r.run(f"[{version}] fresh venv", ["uv", "venv", "--python", request, venv]).status != "PASS":
            continue
        if not r.check(f"[{version}] venv interpreter build", lambda p=py, v=version: check_interpreter(p, v)):
            continue
        if r.run(f"[{version}] install {wheel.name}", [*INSTALL_ARTIFACT, "--python", py, wheel]).status != "PASS":
            continue
        if not r.check(
            f"[{version}] installed files equal the wheel's", lambda p=py, w=wheel: check_installed(p, wheel_files(w))
        ):
            continue
        r.run(f"[{version}] provenance", [py, "-I", outside / "provenance.py"], cwd=outside)
        r.run(
            f"[{version}] acceptance (installed wheel, -I)",
            [py, "-I", ROOT / "acceptance" / "test_public.py"],
            cwd=outside,
            parse=unittest_counts,
            evidence=UnitTests(total=ACCEPTANCE_TESTS),
        )
        for ex in ("what_if.py", "quickstart.py", "typed_consumer.py"):
            r.run(f"[{version}] example {ex}", [py, "-I", ROOT / "examples" / ex], cwd=outside)
        if install_test_requirements(r, py, f"[{version}] "):
            numpy, every_case = version == NUMPY_PYTHON, wheel not in tried
            python_tests(r, py, version, outside, f"[{version}] ", numpy=numpy, every_case=every_case)
            tried.add(wheel)
            if numpy:
                networkx_suite(r, py, outside, f"[{version}] ")
        stubtest(r, py, outside, f"[{version}] ")
        typed_target = py
    tools = tool_python(r)
    if tools is not None and typed_target is not None:
        strict = [tools, "-m", "mypy", "--strict", "--python-executable", typed_target, "--no-incremental"]
        strict += ["--config-file", ROOT / "pyproject.toml"]
        r.run(
            "mypy --strict: typed consumer, examples and Python tests against the installed wheel",
            [*strict, ROOT / "examples", ROOT / "tests" / "python"],
            cwd=outside,
        )
        packages = [x for package in PY_PACKAGES for x in ("-p", package.removeprefix("python/"))]
        r.run("mypy --strict: the installed packages themselves", [*strict, *packages], cwd=outside)
    else:
        r.skip("mypy --strict typed consumer", "tool environment or installed wheel unavailable", mandatory=True)


def use_crate(r: Runner, package: Path, tmp: Path) -> None:
    """Builds other Cargo projects with the crate as it would be published."""
    consumer = tmp / "cargo consumer"
    (consumer / "src").mkdir(parents=True)
    (consumer / "Cargo.toml").write_text(
        '[package]\nname = "external-consumer"\nversion = "0.0.0"\nedition = "2024"\npublish = false\n\n'
        f'[dependencies]\nchronograph-core = {{ path = "{package.as_posix()}" }}\n\n[workspace]\n',
        encoding="utf-8",
    )
    (consumer / "src" / "main.rs").write_text(EXTERNAL_CONSUMER_MAIN, encoding="utf-8")
    shutil.copy2(ROOT / "rust-toolchain.toml", consumer / "rust-toolchain.toml")
    r.run(
        "external Cargo consumer",
        ["cargo", "run", "--quiet", "--manifest-path", consumer / "Cargo.toml"],
        cwd=consumer,
        expect=lambda out: None if "Some(9) Some(6)" in out else "unexpected consumer output",
    )
    # The Rust example of the README, compiled and run as an external project.
    readme = (ROOT / "README.md").read_text(encoding="utf-8")
    snippet = re.search(r"```rust\n(.*?)```", readme, re.DOTALL)
    if snippet is None:
        r.skip("README Rust example", "no rust block in README.md", mandatory=True)
        return
    example = tmp / "readme example"
    (example / "src").mkdir(parents=True)
    (example / "Cargo.toml").write_text(
        (consumer / "Cargo.toml").read_text(encoding="utf-8").replace("external-consumer", "readme-example"),
        encoding="utf-8",
    )
    (example / "src" / "main.rs").write_text(snippet.group(1), encoding="utf-8")
    shutil.copy2(ROOT / "rust-toolchain.toml", example / "rust-toolchain.toml")
    r.run(
        "README Rust example (external Cargo project, assertions run)",
        ["cargo", "run", "--quiet", "--manifest-path", example / "Cargo.toml"],
        cwd=example,
    )


def packed_crate(r: Runner, tmp: Path) -> Path | None:
    """Packs the core crate as for crates.io, checks its files and unpacks it where no other file of the repository is
    at hand. Returns that directory."""
    import tarfile

    argv = ["cargo", "package", "--locked", "--allow-dirty", "--no-verify", "-p", "chronograph-core"]
    step = r.run("cargo package chronograph-core", [*argv, "--target-dir", tmp / "crate"])
    crates = sorted((tmp / "crate" / "package").glob("*.crate"))
    if step.status != "PASS" or not crates:
        return None
    r.check("crate contents and metadata", lambda: check_crate(crates[0]))
    # A workspace of its own: cargo looks for one in every directory above a package, and the scratch
    # directory may lie in a checkout.
    workspace = tmp / "unpacked crate"
    with tarfile.open(crates[0]) as t:
        t.extractall(workspace, filter="data")
    package = workspace / crates[0].stem
    (workspace / "Cargo.toml").write_text(
        f'[workspace]\nresolver = "3"\nmembers = ["{package.name}"]\n', encoding="utf-8"
    )
    shutil.copy2(package / "Cargo.lock", workspace / "Cargo.lock")
    shutil.copy2(ROOT / "rust-toolchain.toml", workspace / "rust-toolchain.toml")
    return package


def test_crate(r: Runner, package: Path) -> None:
    """Runs the whole test suite of the unpacked crate. It shows that the archive has everything that the tests read,
    which is the same on every system: the archive holds the files of the repository, or check_crate() fails."""
    r.run(
        "tests of the unpacked crate (all of them, outside the checkout)",
        [*CARGO_TEST, "--locked"],
        cwd=package.parent,
        parse=cargo_test_counts,
        evidence=PackageTests(),
    )


def campaign_counts(output: str) -> dict[str, int]:
    counts = cargo_test_counts(output)
    for m in re.finditer(r"\[campaign\] (\w+): seed=\d+ (.*)", output):
        prefix = "directed" if m.group(1).startswith("directed") else "undirected"
        fields = dict(re.findall(r"(\w+)=(\d+)", m.group(2)))
        for key, name in (
            ("histories_run", "histories"),
            ("edits", "edits"),
            ("commits", "commits"),
            ("dynamic_incremental", "dynamic_incremental"),
            ("merges", "merges"),
            ("merge_conflicts", "merge_conflicts"),
            ("merge_index_checks", "merge_index_checks"),
            ("merge_rejections", "merge_rejections"),
            ("strong_incremental", "strong_incremental"),
            ("triangles_incremental", "triangles_incremental"),
            ("cores_incremental", "cores_incremental"),
            ("flow_incremental", "flow_incremental"),
        ):
            if key in fields:
                counts[f"{prefix}_{name}"] = int(fields[key])
    return counts


# Evidence required from steps that only name a parser.
DEFAULT_EVIDENCE: dict[Callable[[str], dict[str, int]], Evidence] = {
    cargo_test_counts: CargoTests(),
    unittest_counts: UnitTests(),
    campaign_counts: Campaign(),
}


def coverage_check(path: Path, threshold: float) -> tuple[bool, str]:
    data = json.loads(path.read_text(encoding="utf-8"))["data"][0]
    totals = data["totals"]["lines"]
    pct = float(totals["percent"])
    parts: dict[str, list[int]] = {"versioned core": [0, 0], "algorithm library": [0, 0]}
    for entry in data.get("files", []):
        part = (
            "algorithm library" if re.search(r"[\\/]src[\\/]algorithms[\\/]", entry["filename"]) else "versioned core"
        )
        lines = entry["summary"]["lines"]
        parts[part][0] += lines["covered"]
        parts[part][1] += lines["count"]
    detail = "; ".join(f"{name} {c / n * 100:.2f}% ({c}/{n})" for name, (c, n) in parts.items() if n)
    return (
        pct >= threshold,
        f"line coverage {pct:.2f}% ({totals['covered']}/{totals['count']} lines), threshold {threshold}%; {detail}",
    )


# Sources outside chronograph-core: the external consumer (it exercises the extension API) and
# the Python bindings (exercised by the Python suite).
NOT_CORE = "chronograph-ext-example|chronograph-python"


def coverage_env(r: Runner) -> dict[str, str]:
    """`r.env` plus the variables `cargo llvm-cov show-env` sets for instrumented builds."""
    for flag in ("--sh", "--export-prefix"):
        proc = capture(["cargo", "llvm-cov", "show-env", flag], cwd=ROOT, env=r.env)
        if proc.returncode == 0:
            break
    else:
        raise RuntimeError(f"cargo llvm-cov show-env failed: {proc.stderr.strip()[:500]}")
    env = dict(r.env)
    for raw in proc.stdout.splitlines():
        key, sep, value = raw.strip().removeprefix("export ").partition("=")
        if sep and key.isidentifier():
            env[key] = "".join(shlex.split(value))
    if "CARGO_LLVM_COV_TARGET_DIR" in env:
        env["CARGO_TARGET_DIR"] = env["CARGO_LLVM_COV_TARGET_DIR"]
    return env


def extension_name() -> str:
    """The importable name for this interpreter, including free-threaded builds without a stable ABI."""
    return f"_native{sysconfig.get_config_var('EXT_SUFFIX')}"


def entry_points_text() -> str:
    """The entry points of pyproject.toml as an installed distribution has them."""
    groups = project_table().get("entry-points", {})
    return "".join(
        f"[{group}]\n" + "".join(f"{name} = {target}\n" for name, target in points.items())
        for group, points in groups.items()
    )


def assemble_packages(library: Path, site: Path, packages: Iterable[Path], *, replace: bool = False) -> Path:
    """Copy the packages and name the extension for the interpreter that will import it."""
    for package in packages:
        target = site / package.name
        if replace:
            shutil.rmtree(target, ignore_errors=True)
        shutil.copytree(package, target, ignore=shutil.ignore_patterns("__pycache__"))
    module = site / "chronograph" / extension_name()
    shutil.copy2(library, module)
    return module


INSTALL_INSTRUMENTED = """
import importlib, shutil, sys, sysconfig
from pathlib import Path

sys.path.insert(0, sys.argv[1])
from verify import assemble_packages
sys.path.pop(0)

library, points, *packages = map(Path, sys.argv[2:])
site = Path(sysconfig.get_paths()["purelib"])
module = assemble_packages(library, site, packages)
# This proves that the instrumented module loads. The tests compare the version with the metadata of the
# distribution, which the installation of a wheel would have written.
importlib.invalidate_caches()
version = importlib.import_module("chronograph").__version__
info = site / f"chronograph_vg-{version}.dist-info"
info.mkdir()
metadata = f"Metadata-Version: 2.4\\nName: chronograph-vg\\nVersion: {version}\\n"
for name, text in (("METADATA", metadata), ("INSTALLER", "verify.py\\n"), ("RECORD", "")):
    (info / name).write_text(text, encoding="utf-8")
shutil.copy2(points, info / "entry_points.txt")
print(f"{library} -> {module}; chronograph-vg {version}")
"""


def install_instrumented(r: Runner, py: Path, library: Path, tmp: Path, env: dict[str, str]) -> bool:
    """Installs the Python packages of the checkout with an extension module that cargo built into the environment of
    `py`. This changes files, so it is a command, which can be ended, and not a check."""
    script, points = tmp / "install.py", tmp / "entry_points.txt"
    script.write_text(INSTALL_INSTRUMENTED, encoding="utf-8")
    points.write_text(entry_points_text(), encoding="utf-8")
    name = "coverage: install the package with the instrumented extension"
    packages = [ROOT / package for package in PY_PACKAGES]
    command = [py, "-I", script, Path(__file__).resolve().parent, library, points, *packages]
    return r.run(name, command, env=env).status == "PASS"


def native_library(directory: Path) -> Path:
    """Cargo's extension for this system, even when another system shares the target directory."""
    name = "_native.dll" if os.name == "nt" else ("lib_native.dylib" if sys.platform == "darwin" else "lib_native.so")
    return directory / name


def coverage_pass(r: Runner, cov_json: Path) -> bool:
    """Line coverage of chronograph-core from one set of instrumented binaries: its Rust tests,
    the external consumer's tests and the Python test suite run against an instrumented
    extension module (the algorithm library is verified mainly by the Python oracles)."""
    box: dict[str, dict[str, str]] = {}

    def setup() -> tuple[bool, str]:
        box["env"] = coverage_env(r)
        changed = sorted(k for k, v in box["env"].items() if r.env.get(k) != v)
        return True, "set " + ", ".join(changed)

    if not r.check("coverage: environment (cargo llvm-cov show-env)", setup):
        return False
    env = dict(box["env"], CARGO_PROFILE_DEV_DEBUG="0")
    if (
        r.run(
            "coverage: remove stale instrumented artifacts", ["cargo", "llvm-cov", "clean", "--workspace"], env=env
        ).status
        != "PASS"
    ):
        return False
    rust = r.run(
        "coverage: instrumented Rust tests (chronograph-core, external consumer)",
        [*CARGO_TEST, "--locked", "-p", "chronograph-core", "-p", "chronograph-ext-example"],
        env=env,
        parse=cargo_test_counts,
    )
    # As maturin does: no libpython link for an extension module (PyO3 0.26+).
    ext_env = dict(env, PYO3_BUILD_EXTENSION_MODULE="1", PYO3_PYTHON=sys.executable)
    build = r.run(
        "coverage: instrumented extension module (chronograph-python)",
        ["cargo", "build", *AS_RELEASED, "--locked", "-p", "chronograph-python"],
        env=ext_env,
    )
    if rust.status != "PASS" or build.status != "PASS":
        return False
    built = Path(env.get("CARGO_TARGET_DIR", ROOT / "target")) / AS_RELEASED[-1]
    library = native_library(built)
    if not library.is_file():
        r.check("coverage: instrumented extension module present", lambda: (False, f"missing {library}"))
        return False
    tmp = Path(tempfile.mkdtemp(prefix="chronograph coverage "))
    try:
        venv = tmp / "venv"
        py = venv_python(venv)
        if r.run("coverage: fresh venv", ["uv", "venv", "--python", sys.executable, venv]).status != "PASS":
            return False
        if not install_test_requirements(r, py, "coverage: "):
            return False
        if not install_instrumented(r, py, library, tmp, env):
            return False
        outside = tmp / "outside"
        outside.mkdir()
        python = r.run(
            "coverage: Python test suite on the instrumented extension (-I)",
            [py, "-I", PARALLEL_UNITTEST, "-s", PY_TESTS],
            cwd=outside,
            # Threads that count the same lines wait for each other: with one, a test took 7 s instead of 293.
            env=dict(env, CHRONOGRAPH_REQUIRE_NETWORKX="1", CHRONOGRAPH_NUM_THREADS="1", **ONE_CASE_IN_FOUR),
            parse=unittest_counts,
            evidence=UnitTests(allowed_skips=python_suite_skips(this_python())),
            timeout=LONG_STEP_LIMIT,
        )
        if python.status != "PASS":
            return False
    finally:
        remove_temp(tmp)
    report = ["cargo", "llvm-cov", "report", "--object", library, "--ignore-filename-regex", NOT_CORE]
    measured = r.run(
        "line coverage of chronograph-core (Rust tests, external consumer, Python suite)",
        [*report, "--json", "--summary-only", "--output-path", cov_json],
        env=env,
    )
    if measured.status == "PASS":
        r.run("uncovered core lines (report)", [*report, "--show-missing-lines"], env=env, mandatory=False)
    return measured.status == "PASS"


# The license policy for third-party crates of every workspace: licenses reviewed as permissive and
# compatible with distributing Chronograph under MIT OR Apache-2.0. A crate passes only when one
# alternative of its SPDX expression uses these alone; any other identifier (copyleft or not,
# LicenseRef-* included), exception or malformed expression needs a review and an entry here.
APPROVED_LICENSES = frozenset({"MIT", "Apache-2.0", "BSD-2-Clause", "ISC", "Zlib", "Unicode-3.0"})
# Reviewed exceptions, each with the license it modifies.
APPROVED_EXCEPTIONS = frozenset({("Apache-2.0", "LLVM-exception")})
SPDX_ID = re.compile(r"(?:DocumentRef-[A-Za-z0-9.\-]+:)?[A-Za-z0-9.\-]+\+?")
SPDX_OPERATORS = ("AND", "OR", "WITH")


class MalformedLicense(ValueError):
    """An SPDX expression that does not parse."""


def license_terms(expr: str) -> tuple[bool, list[str]]:
    """Evaluates an SPDX expression against the policy: whether it can be satisfied with approved
    licenses only, and the unapproved licenses or exceptions it names.

    ``A OR B`` needs one approved alternative, ``A AND B`` needs both, ``A WITH E`` needs the
    approved pair, and the legacy ``A/B`` form means ``OR``. Operators are case-sensitive and
    identifiers must match exactly; raises ``MalformedLicense`` for anything that does not parse.
    """
    tokens = re.findall(r"\(|\)|[^\s()]+", expr.replace("/", " OR "))
    pos = 0
    unapproved: list[str] = []

    def peek() -> str | None:
        return tokens[pos] if pos < len(tokens) else None

    def take(what: str) -> str:
        nonlocal pos
        if pos == len(tokens):
            raise MalformedLicense(f"expected {what} at the end")
        pos += 1
        return tokens[pos - 1]

    def identifier(what: str) -> str:
        tok = take(what)
        if tok in SPDX_OPERATORS or not SPDX_ID.fullmatch(tok):
            raise MalformedLicense(f"expected {what}, found {tok!r}")
        return tok

    def term() -> bool:
        if peek() == "(":
            take("(")
            ok = any_of()
            if (tok := take("')'")) != ")":
                raise MalformedLicense(f"expected ')', found {tok!r}")
            return ok
        name = identifier("a license")
        if peek() != "WITH":
            if name not in APPROVED_LICENSES:
                unapproved.append(name)
            return name in APPROVED_LICENSES
        take("WITH")
        exception = identifier("an exception")
        if (name, exception) not in APPROVED_EXCEPTIONS:
            unapproved.append(f"{name} WITH {exception}")
        return (name, exception) in APPROVED_EXCEPTIONS

    def all_of() -> bool:
        ok = term()
        while peek() == "AND":
            take("AND")
            ok = term() and ok
        return ok

    def any_of() -> bool:
        ok = all_of()
        while peek() == "OR":
            take("OR")
            ok = all_of() or ok
        return ok

    ok = any_of()
    if pos != len(tokens):
        raise MalformedLicense(f"unexpected {tokens[pos]!r}")
    return ok, list(dict.fromkeys(unapproved))


def license_review(expr: str) -> str | None:
    """Why a crate's license expression needs a review, or None when the policy accepts it."""
    try:
        ok, unapproved = license_terms(expr)
    except MalformedLicense as e:
        return f"malformed SPDX expression ({e})"
    return None if ok else "not approved: " + ", ".join(unapproved)


def license_ok(expr: str) -> bool:
    return license_review(expr) is None


def cargo_lockfiles(root: Path) -> list[Path]:
    """Every Cargo.lock of the checkout (build outputs and environments excluded)."""
    found = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS and d not in {"build", ".git", "node_modules"}]
        if "Cargo.lock" in filenames:
            found.append(Path(dirpath) / "Cargo.lock")
    return sorted(found)


def license_inventory(r: Runner, workspaces: Sequence[tuple[str, Path]] = CARGO_WORKSPACES) -> tuple[bool, str]:
    """Licenses of every third-party crate of every Cargo workspace, attributed to the workspaces
    that use it (`licenses-cargo.json`). Fails when a workspace's metadata cannot be read, when a
    Cargo.lock belongs to no listed workspace, or when a crate needs a license review."""
    problems = []
    listed = {manifest.parent / "Cargo.lock" for _, manifest in workspaces}
    for lockfile in cargo_lockfiles(ROOT):
        if lockfile not in listed:
            problems.append(f"{lockfile.relative_to(ROOT)} belongs to no verified workspace (CARGO_WORKSPACES)")
    found: dict[tuple[str, str, str], set[str]] = {}
    counts = []
    for workspace, manifest in workspaces:
        query = ["cargo", "metadata", "--format-version", "1", "--locked", "--manifest-path", manifest]
        proc = capture(query, cwd=ROOT, env=r.env)
        if proc.returncode != 0:
            problems.append(f"{workspace} workspace: cargo metadata failed\n{proc.stderr.strip()}")
            continue
        packages = [p for p in json.loads(proc.stdout)["packages"] if p.get("source")]
        counts.append(f"{workspace} {len(packages)}")
        for p in packages:
            found.setdefault((p["name"], p["version"], p.get("license") or "UNKNOWN"), set()).add(workspace)
    rows = sorted(found)
    inventory = [
        {"name": n, "version": v, "license": lic, "workspaces": sorted(found[n, v, lic])} for n, v, lic in rows
    ]
    (r.out_dir / "licenses-cargo.json").write_text(json.dumps(inventory, indent=1), encoding="utf-8")
    flagged = [f"{n} {v} ({reason})" for n, v, lic in rows if (reason := license_review(lic))]
    optional = [
        f"{n} {v} ({', '.join(license_terms(lic)[1])})"
        for n, v, lic in rows
        if license_ok(lic) and license_terms(lic)[1]
    ]
    lines = [f"{n} {v}: {lic} [{', '.join(sorted(found[n, v, lic]))}]" for n, v, lic in rows]
    exceptions = ", ".join(" WITH ".join(pair) for pair in sorted(APPROVED_EXCEPTIONS))
    note = (
        f"{len(rows)} third-party crates ({', '.join(counts)}); approved licenses: "
        f"{', '.join(sorted(APPROVED_LICENSES))} (and {exceptions}); "
        f"need review: {flagged or 'none'}; unapproved licenses offered only as alternatives: {optional or 'none'}"
    )
    return not flagged and not problems, "\n".join([*problems, note, *lines])


def built_and_installed(r: Runner, tmp: Path, label: str, interpreter: str) -> Path | None:
    """Builds a wheel and installs it into a venv of its own. Returns the Python there, or None if there is no wheel."""
    # Build for the interpreter of the venv: without `--python`, uv may pick another installed CPython (for example
    # 3.15, or a free-threaded build) and produce a wheel the venv cannot install.
    build = ["uv", "build", "--wheel", "--python", interpreter, "--out-dir", tmp / "dist"]
    if r.run(f"{label}build wheel (isolated)", build).status != "PASS":
        return None
    wheel = next((tmp / "dist").glob("*.whl"))
    venv = tmp / "venv"
    py = venv_python(venv)
    r.run(f"{label}fresh venv", ["uv", "venv", "--python", interpreter, venv])
    r.run(f"{label}install wheel", [*INSTALL_ARTIFACT, "--python", py, wheel])
    r.check(f"{label}installed files equal the wheel's", lambda: check_installed(py, wheel_files(wheel)))
    return py


def ffi_pass(r: Runner) -> None:
    tmp = Path(tempfile.mkdtemp(prefix="chronograph ffi "))
    try:
        _ffi_pass(r, tmp)
    finally:
        remove_temp(tmp)


def _ffi_pass(r: Runner, tmp: Path) -> None:
    py = built_and_installed(r, tmp, "FFI: ", uv_python_request(this_python()))
    if py is None:
        return
    outside = tmp / "outside"
    outside.mkdir()
    r.run(
        "FFI: acceptance (installed, -I)",
        [py, "-I", ROOT / "acceptance" / "test_public.py"],
        cwd=outside,
        parse=unittest_counts,
        evidence=UnitTests(total=ACCEPTANCE_TESTS),
    )
    if install_test_requirements(r, py, "FFI: "):
        python_tests(r, py, this_python(), outside, "FFI: ")


# The tests as a release would run them: optimized, without debug assertions and overflow checks (Cargo.toml).
AS_RELEASED = ["--profile", "release-tests"]


def release_tests(r: Runner) -> None:
    r.run(
        "release-mode test suite (incl. full-size stress subprocesses)",
        [*CARGO_TEST, *AS_RELEASED, "--locked"],
        parse=cargo_test_counts,
        timeout=LONG_STEP_LIMIT,
    )


def rust_docs(r: Runner) -> None:
    """The pages of the Rust API without a warning, and the examples in them."""
    crates = ["--locked", "-p", "chronograph-core", "-p", "chronograph-ext-example", "-p", "chronograph-wasm"]
    r.run("rustdoc -D warnings", ["cargo", "doc", "--no-deps", *crates], env=dict(r.env, RUSTDOCFLAGS="-D warnings"))
    r.run("doc tests", ["cargo", "test", "--doc", *crates], parse=cargo_test_counts)


def campaigns(r: Runner) -> None:
    """The tests with random histories, with many more of them."""
    campaign = Campaign(histories=1000)
    cargo = ["cargo", "test", *AS_RELEASED, "--locked", "-p", "chronograph-core"]
    r.run(
        "property campaign (1,000 directed + 1,000 undirected histories)",
        [*cargo, "--test", "properties", "--", "--nocapture"],
        env=dict(r.env, CHRONOGRAPH_PROPTEST_CASES=str(campaign.histories), CHRONOGRAPH_PROPTEST_SEED="20261220"),
        parse=campaign_counts,
        evidence=campaign,
    )
    again = ["a_merge_made_again", "a_merge_is_made_again", "histories_with_merges", "answers_stand"]
    r.run(
        "merges that are made again (5,000 each for eight kinds of graphs)",
        [*cargo, "--test", "merge_rules", "--", *again],
        env=dict(r.env, CHRONOGRAPH_PROPTEST_CASES="5000", CHRONOGRAPH_PROPTEST_SEED="20261229"),
        parse=cargo_test_counts,
        timeout=LONG_STEP_LIMIT,
    )
    models = ["merge_base::tests::merges", "merge_base::tests::crossed_merges"]
    r.run(
        "merges against their definition (2,000 histories each)",
        [*cargo, "--lib", "--", *models],
        env=dict(r.env, CHRONOGRAPH_PROPTEST_CASES="2000", CHRONOGRAPH_PROPTEST_SEED="20261229"),
        parse=cargo_test_counts,
        timeout=LONG_STEP_LIMIT,
    )
    r.run(
        "versions of RDF as sets of triples (400 histories)",
        [*cargo, "--test", "implied_nodes", "--", "versions_of_rdf"],
        env=dict(r.env, CHRONOGRAPH_PROPTEST_CASES="400"),
        parse=cargo_test_counts,
        timeout=LONG_STEP_LIMIT,
    )


def controls(r: Runner) -> None:
    # Each of its steps has a limit of its own.
    script = [sys.executable, ROOT / "scripts" / "mutation_controls.py"]
    r.run("mutation controls (disposable copy)", script, timeout=LONG_STEP_LIMIT)


def benchmark_smoke(r: Runner) -> None:
    run_id = f"verify-smoke-{r.out_dir.name}"
    if (
        r.run(
            "benchmark smoke (6 process repetitions)",
            [sys.executable, ROOT / "scripts" / "bench.py", "--profile", "smoke", "--run-id", run_id],
        ).status
        == "PASS"
    ):
        r.run(
            "benchmark smoke report",
            [sys.executable, ROOT / "scripts" / "bench_report.py", ROOT / "build" / "bench" / run_id],
        )


def alternatives(r: Runner) -> None:
    """The jobs of docs/alternatives.md with every tool of the comparison, at a small size: their answers agree. And
    the examples of the documentation that use these tools, and what compares two builds of the wheel."""
    tmp = Path(tempfile.mkdtemp(prefix="chronograph alternatives "))
    try:
        # The interpreter itself, not another one of its version: DoltLite takes the place of the SQLite library, which
        # the builds that uv downloads have within.
        py = built_and_installed(r, tmp, "other tools: ", sys.executable)
        requirements = ["uv", "pip", "install", "--python", str(py), "-r", ROOT / "requirements-alternatives.txt"]
        if py is None or r.run("other tools: install them (pinned)", requirements).status != "PASS":
            return
        # Two of them have wheels for Linux only.
        script = [py, ROOT / "scripts" / "bench_alternatives.py", *(["--require"] if sys.platform == "linux" else [])]
        r.run(
            "other tools: every job at a small size, with equal answers",
            [*script, "--size", "small", "--run-id", f"verify-alternatives-{r.out_dir.name}"],
        )
        compare = [ROOT / "scripts" / "bench_versions.py", py, py, "--rounds", "1", "--time", "0", "--require"]
        r.run("every operation of the comparison of two builds", [py, *compare])
        r.run(
            "other tools: the examples of the documentation",
            [py, "-I", "-m", "unittest", "discover", "-v", "-s", PY_TESTS, "-t", PY_TESTS, "-p", "test_docs.py"],
            cwd=tmp,
            env=dict(r.env, CHRONOGRAPH_REQUIRE_ALTERNATIVES="1", CHRONOGRAPH_REQUIRE_SCIPY="1"),
            parse=unittest_counts,
            evidence=UnitTests(),
        )
    finally:
        remove_temp(tmp)


def coverage(r: Runner) -> None:
    """The lines of the core that the Rust tests and the Python suite run."""
    cov_json = r.out_dir / "coverage-core.json"
    if r.env.get("RUSTUP_TOOLCHAIN", "").endswith("windows-gnu"):
        # Observed: `error[E0463]: can't find crate for profiler_builtins` — the windows-gnu
        # standard library ships no profiler runtime, so instrumented builds cannot link here.
        r.skip(
            "line coverage of chronograph-core (cargo-llvm-cov)",
            "x86_64-pc-windows-gnu has no profiler runtime (profiler_builtins); run this profile on "
            "Linux, macOS or Windows/MSVC (as CI does)",
            mandatory=True,
        )
        measured = False
    else:
        measured = coverage_pass(r, cov_json)
    if measured:
        r.check("core line coverage >= 90%", lambda: coverage_check(cov_json, 90.0))


def dependency_checks(r: Runner) -> None:
    """Advisories for every workspace's lockfile and one license inventory of all workspaces."""
    for workspace, manifest in CARGO_WORKSPACES:
        r.run(
            f"dependency advisories, {workspace} workspace (cargo audit)",
            ["cargo", "audit", "--deny", "warnings", "--file", manifest.parent / "Cargo.lock"],
        )
    r.check("dependency license inventory, all workspaces (approved licenses only)", lambda: license_inventory(r))


def profile_bench(r: Runner, with_target: bool) -> None:
    for profile in ("smoke", "standard", *(("target",) if with_target else ())):
        run_id = f"{profile}-{r.out_dir.name}"
        if (
            r.run(
                f"benchmark {profile}",
                [sys.executable, ROOT / "scripts" / "bench.py", "--profile", profile, "--run-id", run_id],
                timeout=8 * 3600,
            ).status
            == "PASS"
        ):
            r.run(
                f"benchmark {profile} report",
                [sys.executable, ROOT / "scripts" / "bench_report.py", ROOT / "build" / "bench" / run_id],
            )


# What the profiles consist of, in the order in which a run without --parts does it. CI runs the parts side by side in
# jobs of their own, none of them twice on a system (tests/scripts/test_ci_matrix.py).
QUICK: dict[str, Callable[[Runner], None]] = {
    "lint": lint,
    "tests": native_tests,
    "workspaces": other_workspaces,
    "scripts": script_tests,
    "documents": documents,
}
FULL: dict[str, Callable[[Runner], None]] = {
    **QUICK,
    "release": release_tests,
    "docs": rust_docs,
    "campaigns": campaigns,
    "controls": controls,
    "ffi": ffi_pass,
    "smoke": benchmark_smoke,
    "alternatives": alternatives,
    "coverage": coverage,
    "dependencies": dependency_checks,
}
DIST = ("wheels", "crate", "crate-tests")
PARTS: dict[str, tuple[str, ...]] = {"quick": tuple(QUICK), "full": tuple(FULL), "dist": DIST, "bench": ()}


def main(argv: Sequence[str] | None = None) -> int:
    # Tool output is echoed verbatim; never let a console encoding (for example cp932) abort
    # the run on a character it cannot represent.
    for stream in (sys.stdout, sys.stderr):
        if isinstance(stream, io.TextIOWrapper):
            stream.reconfigure(errors="backslashreplace")
    end_by_exception()
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--profile", choices=PARTS, required=True)
    parser.add_argument(
        "--parts",
        metavar="A,B",
        help="only these parts of the profile: "
        + "; ".join(f"{profile}: {', '.join(parts)}" for profile, parts in PARTS.items() if parts),
    )
    parser.add_argument(
        "--pythons",
        default=",".join(PYTHONS),
        help="comma-separated CPython versions for the dist profile (default: %(default)s)",
    )
    parser.add_argument("--with-target", action="store_true", help="bench: also run the target profile")
    args = parser.parse_args(argv)
    parts = PARTS[args.profile] if args.parts is None else tuple(args.parts.split(","))
    if unknown := sorted(set(parts) - set(PARTS[args.profile])):
        parser.error(f"--parts {args.parts}: the profile {args.profile} has no part {', '.join(unknown)}")
    env, note = toolchain_environment()
    print(f"[verify] toolchain: {note}")
    runner = Runner(args.profile, env, note)
    runner.extra["parts"] = [part for part in PARTS[args.profile] if part in parts]
    if args.profile == "dist":
        profile_dist(runner, [p for p in args.pythons.split(",") if p], parts)
    elif args.profile == "bench":
        profile_bench(runner, args.with_target)
    else:
        for name, part in FULL.items():
            if name in parts:
                part(runner)
    return runner.finish()


if __name__ == "__main__":
    sys.exit(main())
