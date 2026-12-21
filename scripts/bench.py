#!/usr/bin/env python3
"""Cross-platform benchmark runner (stdlib only).

Runs ``chronograph-bench`` (release build) in independent processes: one method per process,
1 warm-up + N measured repetitions, method order rotated per repetition, peak RSS measured by
the OS for every child process. Raw JSON, a manifest (environment, commands, seeds, limits,
toolchain, source fingerprint) and per-process metadata are written under
``build/bench/<run-id>/``. Tables are produced separately by ``scripts/bench_report.py``.

POSIX:       python3 scripts/bench.py --profile smoke
PowerShell:  python scripts\\bench.py --profile standard --reps 5
"""

from __future__ import annotations

import argparse
import datetime as _dt
import json
import os
import platform
import subprocess
import sys
import time
from collections.abc import Sequence
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import verify

ROOT = verify.ROOT
WORKLOADS = ("ring", "grid", "components", "hub", "chain")
METHODS = ("A", "B", "C")
FAMILIES = ("stream", "retain")
KINDS = ("sssp", "conn")


def available_memory_bytes() -> tuple[int, str]:
    if os.name == "nt":
        import ctypes

        class MEMORYSTATUSEX(ctypes.Structure):
            _fields_ = [
                ("dwLength", ctypes.c_ulong),
                ("dwMemoryLoad", ctypes.c_ulong),
                ("ullTotalPhys", ctypes.c_ulonglong),
                ("ullAvailPhys", ctypes.c_ulonglong),
                ("ullTotalPageFile", ctypes.c_ulonglong),
                ("ullAvailPageFile", ctypes.c_ulonglong),
                ("ullTotalVirtual", ctypes.c_ulonglong),
                ("ullAvailVirtual", ctypes.c_ulonglong),
                ("ullAvailExtendedVirtual", ctypes.c_ulonglong),
            ]

        st = MEMORYSTATUSEX()
        st.dwLength = ctypes.sizeof(st)
        ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(st))
        return int(st.ullAvailPhys), "GlobalMemoryStatusEx.ullAvailPhys"
    meminfo = Path("/proc/meminfo")
    if meminfo.exists():
        for line in meminfo.read_text().splitlines():
            if line.startswith("MemAvailable:"):
                return int(line.split()[1]) * 1024, "/proc/meminfo MemAvailable"
    total = os.sysconf("SC_PAGE_SIZE") * os.sysconf("SC_PHYS_PAGES")
    return total // 2, "half of physical memory (no availability API)"


def run_measured(argv: Sequence[str], timeout: float) -> tuple[int, float, int | None, str, str]:
    """Runs one child; returns (exit code, wall seconds, peak RSS bytes, stdout, stderr)."""
    start = time.perf_counter()
    proc = subprocess.Popen(list(argv), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    peak: int | None = None
    try:
        out, err = proc.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        proc.kill()
        out, err = proc.communicate()
        return -1, time.perf_counter() - start, None, out, err + f"\nTIMEOUT after {timeout}s"
    wall = time.perf_counter() - start
    if os.name == "nt":
        import ctypes
        from ctypes import wintypes

        class PMC(ctypes.Structure):
            _fields_ = [
                ("cb", wintypes.DWORD),
                ("PageFaultCount", wintypes.DWORD),
                ("PeakWorkingSetSize", ctypes.c_size_t),
                ("WorkingSetSize", ctypes.c_size_t),
                ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
                ("QuotaPagedPoolUsage", ctypes.c_size_t),
                ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
                ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
                ("PagefileUsage", ctypes.c_size_t),
                ("PeakPagefileUsage", ctypes.c_size_t),
            ]

        counters = PMC()
        counters.cb = ctypes.sizeof(counters)
        handle = int(proc._handle)  # type: ignore[attr-defined]  # still open after exit
        fn = ctypes.windll.kernel32.K32GetProcessMemoryInfo
        fn.argtypes = [wintypes.HANDLE, ctypes.POINTER(PMC), wintypes.DWORD]
        if fn(handle, ctypes.byref(counters), counters.cb):
            peak = int(counters.PeakWorkingSetSize)
    return proc.returncode, wall, peak, out, err


def run_measured_posix(argv: Sequence[str], timeout: float) -> tuple[int, float, int | None, str, str]:
    import tempfile

    start = time.perf_counter()
    with tempfile.TemporaryFile("w+") as out_f, tempfile.TemporaryFile("w+") as err_f:
        proc = subprocess.Popen(list(argv), stdout=out_f, stderr=err_f, text=True)
        deadline = start + timeout
        while True:
            pid, status, usage = os.wait4(proc.pid, os.WNOHANG)
            if pid == proc.pid:
                break
            if time.perf_counter() > deadline:
                proc.kill()
                pid, status, usage = os.wait4(proc.pid, 0)
                break
            time.sleep(0.01)
        proc.returncode = os.waitstatus_to_exitcode(status)
        wall = time.perf_counter() - start
        scale = 1 if sys.platform == "darwin" else 1024  # ru_maxrss: bytes on macOS, KiB on Linux
        out_f.seek(0)
        err_f.seek(0)
        return proc.returncode, wall, int(usage.ru_maxrss) * scale, out_f.read(), err_f.read()


def measure(argv: Sequence[str], timeout: float) -> tuple[int, float, int | None, str, str]:
    return run_measured(argv, timeout) if os.name == "nt" else run_measured_posix(argv, timeout)


def peak_rss_method() -> str:
    if os.name == "nt":
        return "PeakWorkingSetSize (K32GetProcessMemoryInfo on the child handle after exit)"
    return "ru_maxrss from wait4() of the child (macOS bytes, Linux KiB*1024)"


def selection(ap: argparse.ArgumentParser, flag: str, value: str, allowed: Sequence[str]) -> list[str]:
    """A nonempty comma-separated subset of `allowed`, without repetitions."""
    items = [x for x in value.split(",") if x]
    if not items or len(set(items)) != len(items) or not set(items) <= set(allowed):
        ap.error(f"{flag} must list distinct values among {','.join(allowed)}, not {value!r}")
    return items


def check_counts(ap: argparse.ArgumentParser, args: argparse.Namespace) -> None:
    """Refuses settings that cannot produce a measured result, before anything is built."""
    if args.reps < 1:
        ap.error(f"--reps must be at least 1 measured repetition, not {args.reps}")
    if args.warmup < 0:
        ap.error(f"--warmup cannot be negative ({args.warmup})")
    if args.scenarios is not None and args.scenarios < 1:
        ap.error(f"--scenarios must be at least 1, not {args.scenarios}")
    if not 0 < args.memory_share <= 1:
        ap.error(f"--memory-share must be in (0, 1], not {args.memory_share}")
    if args.timeout <= 0:
        ap.error(f"--timeout must be positive, not {args.timeout}")


def main(argv: Sequence[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--profile", choices=("smoke", "standard", "target"), required=True)
    ap.add_argument("--reps", type=int, default=5, help="measured repetitions (default 5, at least 1)")
    ap.add_argument("--warmup", type=int, default=1, help="warm-up repetitions (default 1)")
    ap.add_argument("--workloads", default=",".join(WORKLOADS))
    ap.add_argument("--kinds", default=",".join(KINDS))
    ap.add_argument("--families", default=",".join(FAMILIES))
    ap.add_argument("--seed", type=int, default=20261220)
    ap.add_argument("--memory-share", type=float, default=0.5, help="cap on available RAM per child")
    ap.add_argument("--scenarios", type=int, default=None, help="override siblings per cohort (labelled)")
    ap.add_argument(
        "--verify",
        choices=("all", "sample", "none"),
        default=None,
        help="vertices compared with the oracle per scenario (default: all; sample for target). "
        "`none` is for unverified diagnostics: bench_report.py refuses to report such runs",
    )
    ap.add_argument("--timeout", type=float, default=3600.0)
    ap.add_argument("--run-id", default=None)
    ap.add_argument(
        "--policy",
        choices=("conservative", "dynamic"),
        default="conservative",
        help="update policy of method C's indexes (default conservative)",
    )
    args = ap.parse_args(argv)
    check_counts(ap, args)
    workloads = selection(ap, "--workloads", args.workloads, WORKLOADS)
    kinds = selection(ap, "--kinds", args.kinds, KINDS)
    families = selection(ap, "--families", args.families, FAMILIES)

    env, toolchain = verify.toolchain_environment()
    build = subprocess.run(
        [
            "cargo",
            "build",
            "--release",
            "--locked",
            "--manifest-path",
            str(ROOT / "crates" / "chronograph-bench" / "Cargo.toml"),
            "--target-dir",
            str(ROOT / "target"),
        ],
        cwd=ROOT,
        env=env,
        check=False,
    )
    if build.returncode != 0:
        print("benchmark build failed", file=sys.stderr)
        return 1
    exe = ROOT / "target" / "release" / ("chronograph-bench.exe" if os.name == "nt" else "chronograph-bench")
    run_id = args.run_id or f"{args.profile}-{_dt.datetime.now(_dt.UTC).strftime('%Y%m%dT%H%M%SZ')}"
    out_dir = ROOT / "build" / "bench" / run_id
    raw = out_dir / "raw"
    raw.mkdir(parents=True, exist_ok=True)
    verify_mode = args.verify or ("sample" if args.profile == "target" else "all")
    avail, avail_src = available_memory_bytes()
    cap = int(avail * args.memory_share)

    # Pilot: measure retained-memory growth per sibling with a few scenarios, estimate the full run.
    retain_limit: dict[str, int | None] = {}
    pilot_rows = []
    for kind in kinds:
        limit = None
        for method in METHODS:
            for workload in workloads[:1] if args.profile != "target" else workloads:
                cmd = [
                    str(exe),
                    "run",
                    "--profile",
                    args.profile,
                    "--workload",
                    workload,
                    "--kind",
                    kind,
                    "--method",
                    method,
                    "--family",
                    "retain",
                    "--scenarios",
                    "3",
                    "--verify",
                    "none",
                    "--seed",
                    str(args.seed),
                    "--cohorts",
                    "local" if kind == "sssp" else "insert",
                    "--policy",
                    args.policy,
                ]
                code, wall, peak, out, err = measure(cmd, args.timeout)
                if code != 0:
                    print(f"pilot failed: {' '.join(cmd)}\n{err}", file=sys.stderr)
                    return 1
                doc = json.loads(out)
                cohort = doc["cohorts"][0]["memory"]
                per = cohort["bytes_per_retained_sibling"]
                base = doc["memory"]["live_after_setup"]
                siblings = args.scenarios or doc["graph"]["siblings"]
                estimate = (peak or base) + per * siblings * 1.25
                pilot_rows.append(
                    {
                        "kind": kind,
                        "method": method,
                        "workload": workload,
                        "pilot_peak_rss": peak,
                        "bytes_per_retained_sibling": per,
                        "estimated_peak": estimate,
                        "wall_s": wall,
                    }
                )
                if estimate > cap:
                    safe = max(1, int((cap - (peak or base)) / max(per * 1.25, 1)))
                    limit = min(limit or safe, safe)
        retain_limit[kind] = limit

    manifest = {
        "run_id": run_id,
        "started_utc": _dt.datetime.now(_dt.UTC).isoformat(),
        "profile": args.profile,
        "seed": args.seed,
        "reps": args.reps,
        "warmup": args.warmup,
        "workloads": workloads,
        "kinds": kinds,
        "families": families,
        "methods": list(METHODS),
        "policy": args.policy,
        "verify": verify_mode,
        "scenario_override": args.scenarios,
        "retain_limit": retain_limit,
        "memory": {"available_bytes": avail, "source": avail_src, "share": args.memory_share, "cap_bytes": cap},
        "pilot": pilot_rows,
        "peak_rss_method": peak_rss_method(),
        "platform": platform.platform(),
        "machine": platform.machine(),
        "processor": platform.processor(),
        "cpu_count": os.cpu_count(),
        "python": sys.version,
        "toolchain": toolchain,
        "rustc": subprocess.run(["rustc", "-vV"], env=env, capture_output=True, text=True, check=False).stdout,
        "release_profile": "codegen-units=1, lto=thin, debug=line-tables-only (crates/chronograph-bench/Cargo.toml)",
        "fingerprint": verify.source_fingerprint(),
        "command": [sys.executable, *sys.argv],
    }
    (out_dir / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    total = (args.warmup + args.reps) * len(kinds) * len(workloads) * len(families) * len(METHODS)
    done = 0
    failures = 0
    for rep in range(args.warmup + args.reps):
        order = METHODS[rep % 3 :] + METHODS[: rep % 3]
        for kind in kinds:
            for workload in workloads:
                for family in families:
                    for method in order:
                        tag = f"{args.profile}-{kind}-{workload}-{family}-{method}-rep{rep}"
                        cmd = [
                            str(exe),
                            "run",
                            "--profile",
                            args.profile,
                            "--workload",
                            workload,
                            "--kind",
                            kind,
                            "--method",
                            method,
                            "--family",
                            family,
                            "--rep",
                            str(rep),
                            "--seed",
                            str(args.seed),
                            "--verify",
                            verify_mode,
                            "--policy",
                            args.policy,
                        ]
                        if args.scenarios:
                            cmd += ["--scenarios", str(args.scenarios)]
                        if family == "retain" and retain_limit.get(kind):
                            cmd += ["--retain-limit", str(retain_limit[kind])]
                        code, wall, peak, out, err = measure(cmd, args.timeout)
                        done += 1
                        meta = {
                            "tag": tag,
                            "command": cmd,
                            "exit_code": code,
                            "wall_s": wall,
                            "peak_rss_bytes": peak,
                            "warmup": rep < args.warmup,
                            "rep": rep,
                            "method_order": "".join(order),
                            "stderr": err[-2000:],
                        }
                        (raw / f"{tag}.meta.json").write_text(json.dumps(meta, indent=2), encoding="utf-8")
                        if code == 0:
                            (raw / f"{tag}.json").write_text(out, encoding="utf-8")
                        else:
                            failures += 1
                        print(f"[bench] {done}/{total} {tag}: exit={code} wall={wall:.1f}s peak={peak}", flush=True)
    manifest["finished_utc"] = _dt.datetime.now(_dt.UTC).isoformat()
    manifest["process_failures"] = failures
    (out_dir / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    print(f"[bench] raw data: {out_dir.relative_to(ROOT)} (failures: {failures})")
    return 0 if failures == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
