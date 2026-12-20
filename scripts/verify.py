#!/usr/bin/env python3
"""Repository verification driver.

Usage (POSIX):       python3 scripts/verify.py --profile quick
Usage (PowerShell):  python scripts\\verify.py --profile quick

Profiles: quick, full, dist, bench. Every profile writes machine-readable evidence to
build/evidence/<profile>-<UTC timestamp>/summary.json and returns nonzero when a mandatory
step fails or a mandatory input/tool is missing. Only the Python standard library is used.
"""

from __future__ import annotations

import argparse
import datetime as _dt
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import time
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
EVIDENCE_ROOT = ROOT / "build" / "evidence"
PINNED_RUST = "1.100.1"
FINGERPRINT_INPUTS = (
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "pyproject.toml",
    "crates",
    "python",
    "acceptance",
    "examples",
    "scripts",
    "tests",
)
SKIP_DIRS = {"target", "__pycache__", ".mypy_cache", ".ruff_cache", ".pytest_cache", ".venv"}


@dataclass
class StepResult:
    name: str
    argv: list[str]
    cwd: str
    status: str  # PASS / FAIL / ERROR / UNAVAILABLE
    exit_code: int | None
    seconds: float
    counts: dict[str, int] = field(default_factory=dict)
    log: str = ""
    note: str = ""


class Runner:
    def __init__(self, profile: str, env: dict[str, str], toolchain_note: str) -> None:
        stamp = _dt.datetime.now(_dt.UTC).strftime("%Y%m%dT%H%M%SZ")
        self.profile = profile
        self.env = env
        self.toolchain_note = toolchain_note
        self.out_dir = EVIDENCE_ROOT / f"{profile}-{stamp}"
        self.out_dir.mkdir(parents=True, exist_ok=True)
        self.results: list[StepResult] = []

    def run(
        self,
        name: str,
        argv: Sequence[str],
        *,
        cwd: Path = ROOT,
        mandatory: bool = True,
        parse: Callable[[str], dict[str, int]] | None = None,
        env: dict[str, str] | None = None,
        timeout: float | None = None,
    ) -> StepResult:
        argv = [str(a) for a in argv]
        log_path = self.out_dir / f"{len(self.results):02d}-{re.sub(r'[^A-Za-z0-9_.-]+', '_', name)}.log"
        exe = shutil.which(argv[0], path=(env or self.env).get("PATH"))
        if exe is None:
            result = StepResult(name, argv, str(cwd), "UNAVAILABLE", None, 0.0,
                                note=f"tool not found: {argv[0]}")
            self._record(result, mandatory)
            return result
        start = time.perf_counter()
        print(f"[verify] {name}: {' '.join(argv)}", flush=True)
        try:
            proc = subprocess.run(
                [exe, *argv[1:]],
                cwd=cwd,
                env=env or self.env,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=timeout,
                check=False,
            )
            output, code = proc.stdout, proc.returncode
        except subprocess.TimeoutExpired as exc:
            output = (exc.stdout or "") if isinstance(exc.stdout, str) else ""
            output += f"\n[verify] TIMEOUT after {timeout}s"
            code = None
        seconds = time.perf_counter() - start
        log_path.write_text(output, encoding="utf-8")
        counts = parse(output) if parse else {}
        status = "PASS" if code == 0 else ("ERROR" if code is None else "FAIL")
        if status == "PASS" and counts.get("failed", 0):
            status = "FAIL"
        result = StepResult(name, argv, str(cwd), status, code, round(seconds, 3), counts,
                            str(log_path.relative_to(ROOT)))
        self._record(result, mandatory)
        return result

    def _record(self, result: StepResult, mandatory: bool) -> None:
        result.note = (result.note + (" (mandatory)" if mandatory else " (optional)")).strip()
        self.results.append(result)
        mark = result.status if mandatory or result.status == "PASS" else f"{result.status} (optional)"
        print(f"[verify]   -> {mark} in {result.seconds:.1f}s {result.counts or ''}", flush=True)

    def finish(self, extra: dict[str, object] | None = None) -> int:
        failed = [r for r in self.results if r.status != "PASS" and "(mandatory)" in r.note]
        summary = {
            "profile": self.profile,
            "finished_utc": _dt.datetime.now(_dt.UTC).isoformat(),
            "platform": platform.platform(),
            "machine": platform.machine(),
            "python": sys.version,
            "toolchain": self.toolchain_note,
            "fingerprint": source_fingerprint(),
            "result": "PASS" if not failed else "FAIL",
            "failed_mandatory": [r.name for r in failed],
            "steps": [r.__dict__ for r in self.results],
            **(extra or {}),
        }
        path = self.out_dir / "summary.json"
        path.write_text(json.dumps(summary, indent=2), encoding="utf-8")
        print(f"[verify] summary: {path.relative_to(ROOT)} -> {summary['result']}")
        return 0 if not failed else 1


def cargo_test_counts(output: str) -> dict[str, int]:
    totals = {"passed": 0, "failed": 0, "ignored": 0, "suites": 0}
    for m in re.finditer(r"test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored", output):
        totals["passed"] += int(m.group(1))
        totals["failed"] += int(m.group(2))
        totals["ignored"] += int(m.group(3))
        totals["suites"] += 1
    return totals


def unittest_counts(output: str) -> dict[str, int]:
    counts: dict[str, int] = {}
    m = re.search(r"Ran (\d+) tests?", output)
    if m:
        counts["ran"] = int(m.group(1))
    m = re.search(r"FAILED \(([^)]*)\)", output)
    if m:
        for part in m.group(1).split(","):
            key, _, value = part.strip().partition("=")
            counts[key] = int(value)
        counts["failed"] = counts.get("failures", 0) + counts.get("errors", 0)
    return counts


def source_fingerprint() -> dict[str, object]:
    digest = hashlib.sha256()
    files = 0
    for entry in FINGERPRINT_INPUTS:
        path = ROOT / entry
        candidates = [path] if path.is_file() else sorted(
            p for p in path.rglob("*") if p.is_file() and not SKIP_DIRS.intersection(p.parts)
        ) if path.exists() else []
        for p in candidates:
            rel = p.relative_to(ROOT).as_posix()
            digest.update(rel.encode())
            digest.update(b"\0")
            digest.update(p.read_bytes().replace(b"\r\n", b"\n"))
            digest.update(b"\0")
            files += 1
    info: dict[str, object] = {"sha256": digest.hexdigest(), "files": files}
    git = shutil.which("git")
    if git and (ROOT / ".git").exists():
        head = subprocess.run([git, "rev-parse", "HEAD"], cwd=ROOT, capture_output=True, text=True)
        dirty = subprocess.run([git, "status", "--porcelain"], cwd=ROOT, capture_output=True, text=True)
        info["git_head"] = head.stdout.strip() or None
        info["git_dirty_entries"] = len([line for line in dirty.stdout.splitlines() if line.strip()])
    return info


def msvc_linker_available() -> bool:
    vswhere = Path(os.environ.get("ProgramFiles(x86)", r"C:\Program Files (x86)")) / (
        "Microsoft Visual Studio/Installer/vswhere.exe")
    if not vswhere.exists():
        return False
    proc = subprocess.run(
        [str(vswhere), "-latest", "-products", "*", "-requires",
         "Microsoft.VisualStudio.Component.VC.Tools.x86.x64", "-property", "installationPath"],
        capture_output=True, text=True, check=False,
    )
    return bool(proc.stdout.strip())


def find_mingw_bin() -> Path | None:
    override = os.environ.get("CHRONOGRAPH_MINGW_BIN")
    candidates = [Path(override)] if override else []
    candidates.append(Path.home() / ".choosenim" / "toolchains" / "mingw64" / "bin")
    for c in candidates:
        if (c / "dlltool.exe").exists() and (c / "as.exe").exists():
            return c
    gcc = shutil.which("x86_64-w64-mingw32-gcc") or shutil.which("gcc")
    if gcc:
        parent = Path(gcc).parent
        if (parent / "dlltool.exe").exists() and (parent / "as.exe").exists():
            return parent
    return None


def toolchain_environment() -> tuple[dict[str, str], str]:
    """Select the Rust toolchain. On Windows without the MSVC C++ tools, fall back to the
    user-level x86_64-pc-windows-gnu host toolchain plus MinGW-w64 binutils (dlltool/as are
    needed for PyO3 raw-dylib import libraries)."""
    env = os.environ.copy()
    env.setdefault("CARGO_TERM_COLOR", "never")
    if os.name != "nt" or env.get("CHRONOGRAPH_FORCE_MSVC") == "1":
        return env, "default (rust-toolchain.toml)"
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


def profile_quick(r: Runner) -> None:
    r.run("cargo fmt --check", ["cargo", "fmt", "--all", "--", "--check"])
    r.run("cargo clippy (workspace, all targets, -D warnings)",
          ["cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings"])
    r.run("cargo test (native crates)", ["cargo", "test", "--locked"], parse=cargo_test_counts)
    if (ROOT / "crates/chronograph-core/examples/what_if.rs").exists():
        r.run("rust example what_if", ["cargo", "run", "--locked", "-q", "-p", "chronograph-core",
                                       "--example", "what_if"])
    r.run("acceptance oracle", [sys.executable, "acceptance/test_public.py", "--oracle-only"],
          parse=unittest_counts)


PROFILES: dict[str, Callable[[Runner], None]] = {"quick": profile_quick}


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--profile", choices=sorted(PROFILES), required=True)
    args = parser.parse_args(argv)
    env, note = toolchain_environment()
    print(f"[verify] toolchain: {note}")
    runner = Runner(args.profile, env, note)
    PROFILES[args.profile](runner)
    return runner.finish()


if __name__ == "__main__":
    sys.exit(main())
