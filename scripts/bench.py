#!/usr/bin/env python3
"""Cross-platform benchmark runner (stdlib only).

Runs ``chronograph-bench`` (release build) in independent processes: one method per process,
1 warm-up + N measured repetitions, method order rotated per repetition, peak RSS measured by
the OS for every child process. A memory pilot first estimates every retained-sibling process for
the requested sibling count and limits the retain family (one common count for all methods) or
refuses the run when it would not fit under ``--memory-share`` of the available memory. Raw
JSON, a manifest (environment, commands, seeds, limits,
toolchain, source fingerprint), per-process metadata and, at the end, the SHA-256 sums of them all are
written under ``build/bench/<run-id>/``. Tables are produced separately by ``scripts/bench_report.py``,
which refuses files that have changed since.

POSIX:       python3 scripts/bench.py --profile smoke
PowerShell:  python scripts\\bench.py --profile standard --reps 5
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime as _dt
import json
import math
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
# Workload generator versions of chronograph-bench (see crates/chronograph-bench/src/workload.rs).
GENERATORS = ("gen-v1", "gen-v2")


def physical_memory_available() -> tuple[int, str]:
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


def container_limits(root: Path = Path("/sys/fs/cgroup")) -> list[tuple[int, str]]:
    """Room left under a cgroup memory limit (v2 `memory.max`, v1 `memory.limit_in_bytes`) of
    this process's container, if any."""
    found = []
    for limit_file, usage_file in (
        ("memory.max", "memory.current"),
        ("memory/memory.limit_in_bytes", "memory/memory.usage_in_bytes"),
    ):
        try:
            limit = (root / limit_file).read_text().strip()
            usage = int((root / usage_file).read_text().strip())
        except (OSError, ValueError):
            continue
        # cgroup v1 reports "no limit" as a number near 2**63.
        if limit.isdigit() and int(limit) < 1 << 60:
            found.append((max(int(limit) - usage, 0), f"cgroup {root / limit_file} minus usage"))
    return found


def process_limits() -> list[tuple[int, str]]:
    """Address-space and data-segment limits (RLIMIT_AS, RLIMIT_DATA) the children inherit."""
    try:
        import resource
    except ImportError:  # Windows
        return []
    found = []
    for name in ("RLIMIT_AS", "RLIMIT_DATA"):
        soft = resource.getrlimit(getattr(resource, name))[0]
        if soft != resource.RLIM_INFINITY and soft > 0:
            found.append((int(soft), f"{name} soft limit"))
    return found


def available_memory_bytes() -> tuple[int, str]:
    """The most restrictive of available physical memory, the container's memory limit and the
    process limits, with the source it came from."""
    return min([physical_memory_available(), *container_limits(), *process_limits()], key=lambda x: x[0])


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


# Siblings of every cohort the memory pilot retains, and the margin on its estimates.
PILOT_SIBLINGS = 3
SAFETY = 1.25


@dataclasses.dataclass(frozen=True)
class Pilot:
    """One pilot process (retain family, PILOT_SIBLINGS siblings of every cohort)."""

    kind: str
    workload: str
    method: str
    peak: int  # bytes: the process's peak RSS (live heap after setup if the OS reported none)
    per_sibling: float  # largest retained bytes per sibling over the cohorts
    requested: int  # siblings per cohort the measured run asks for (override or profile)
    wall_s: float = 0.0

    def estimate(self, siblings: int) -> float:
        """Peak of a process that retains `siblings` siblings of one cohort, with margin."""
        return self.peak + self.per_sibling * siblings * SAFETY


def retention_limits(pilots: Sequence[Pilot], cap: int, retain: bool = True) -> tuple[dict[str, int | None], list[str]]:
    """The retained siblings per cohort that fit under `cap` for each kind, one common limit
    for every method and workload of the kind (None: the requested count fits), and the reasons
    to refuse the run: a pilot whose base process alone exceeds the cap (no family can run), or
    a retain family that cannot hold even one sibling."""
    limits: dict[str, int | None] = {}
    refusals = []
    for kind in dict.fromkeys(p.kind for p in pilots):
        group = [p for p in pilots if p.kind == kind]
        over = [p for p in group if p.peak > cap]
        for p in over:
            refusals.append(f"{kind}/{p.workload} method {p.method}: the base process peaks at {p.peak:,} bytes")
        requested = max(p.requested for p in group)
        if over or not retain:
            limits[kind] = None
            continue
        fits = min(
            (int((cap - p.peak) / (p.per_sibling * SAFETY)) for p in group if p.per_sibling > 0),
            default=requested,
        )
        if fits < 1:
            refusals.append(
                f"{kind}: the retain family cannot hold one sibling per cohort under the cap "
                "(--families stream measures the stream family alone)"
            )
            limits[kind] = None
        else:
            limits[kind] = None if fits >= requested else fits
    return limits, refusals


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
    if not 0 < args.timeout < math.inf:
        ap.error(f"--timeout must be positive and finite, not {args.timeout}")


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
    ap.add_argument(
        "--generator",
        choices=GENERATORS,
        default=GENERATORS[-1],
        help="workload generator version (default %(default)s; gen-v1 reproduces the 0.1-0.3 runs)",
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
    runs, stamp = ROOT / "build" / "bench", _dt.datetime.now(_dt.UTC).strftime("%Y%m%dT%H%M%SZ")
    out_dir = runs / args.run_id if args.run_id else verify.new_directory(runs, f"{args.profile}-{stamp}")
    run_id = args.run_id or out_dir.name
    raw = out_dir / "raw"
    raw.mkdir(parents=True, exist_ok=True)
    verify_mode = args.verify or ("sample" if args.profile == "target" else "all")
    avail, avail_src = available_memory_bytes()
    cap = int(avail * args.memory_share)

    # Pilot: every (kind, workload, method) retains PILOT_SIBLINGS siblings of every cohort; the
    # largest retained growth per sibling and the process peak estimate the measured run.
    pilots: list[Pilot] = []
    for kind in kinds:
        for workload in workloads:
            for method in METHODS:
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
                    str(PILOT_SIBLINGS),
                    "--verify",
                    "none",
                    "--seed",
                    str(args.seed),
                    "--policy",
                    args.policy,
                    "--generator",
                    args.generator,
                ]
                code, wall, peak, out, err = measure(cmd, args.timeout)
                if code != 0:
                    print(f"pilot failed: {' '.join(cmd)}\n{err}", file=sys.stderr)
                    return 1
                doc = json.loads(out)
                pilots.append(
                    Pilot(
                        kind=kind,
                        workload=workload,
                        method=method,
                        peak=peak or doc["memory"]["live_after_setup"],
                        per_sibling=max(c["memory"]["bytes_per_retained_sibling"] for c in doc["cohorts"]),
                        requested=args.scenarios or doc["graph"]["profile_siblings"],
                        wall_s=wall,
                    )
                )
    retain_limit, refusals = retention_limits(pilots, cap, "retain" in families)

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
        "generator": args.generator,
        "verify": verify_mode,
        "scenario_override": args.scenarios,
        "retain_limit": retain_limit,
        "memory": {"available_bytes": avail, "source": avail_src, "share": args.memory_share, "cap_bytes": cap},
        "pilot": [dataclasses.asdict(p) | {"estimated_peak": p.estimate(p.requested)} for p in pilots],
        "refused": refusals,
        "peak_rss_method": peak_rss_method(),
        "platform": platform.platform(),
        "machine": platform.machine(),
        "processor": platform.processor(),
        "cpu_count": os.cpu_count(),
        "python": sys.version,
        "toolchain": toolchain,
        "rustc": subprocess.run(["rustc", "-vV"], env=env, capture_output=True, text=True, check=False).stdout,
        "release_profile": "codegen-units=4, lto=thin, debug=line-tables-only (crates/chronograph-bench/Cargo.toml)",
        "fingerprint": verify.source_fingerprint(),
        "command": [sys.executable, *sys.argv],
        "sums": verify.SUMS,
    }
    (out_dir / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    if refusals:
        print(
            "[bench] refusing to run on this host (memory cap "
            f"{cap:,} bytes = {args.memory_share} x {avail:,} available, {avail_src}):\n  "
            + "\n  ".join(refusals)
            + f"\n[bench] rerun on a larger host: {' '.join([sys.executable, *sys.argv])}",
            file=sys.stderr,
        )
        return 1
    for kind, limit in retain_limit.items():
        if limit:
            print(f"[bench] {kind}: retain family limited to {limit} siblings per cohort (memory cap)", flush=True)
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
                            "--generator",
                            args.generator,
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
    verify.write_sums(out_dir, [out_dir / "manifest.json", *sorted(raw.glob("*.json"))])
    print(f"[bench] raw data: {out_dir.relative_to(ROOT)} (failures: {failures})")
    return 0 if failures == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
