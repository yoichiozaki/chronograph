#!/usr/bin/env python3
"""Benchmark of the 0.3 indexes: fresh builds (B) against incremental ``at()`` (C).

Runs ``chronograph-bench indexes`` (release build) in independent processes, one per
(repetition, index, workload): 1 warm-up + N measured repetitions. Inside a process every
scenario branches the base version, applies the scenario's edits, then times ``build(target)``
(B) and ``base_index.at(target)`` (C, dynamic policy) back to back, alternating which runs
first; outside the timed blocks every C result is compared with the B result (any difference
exits non-zero and is recorded as a failure). Raw JSON, a manifest and ``summary.json`` /
``summary.md`` are written under ``build/bench/<run-id>/``.

POSIX:       python3 scripts/bench_indexes.py --profile smoke --reps 1 --warmup 0
PowerShell:  python scripts\\bench_indexes.py --profile standard
"""

from __future__ import annotations

import argparse
import datetime as _dt
import json
import os
import platform
import statistics
import subprocess
import sys
from collections import Counter, defaultdict
from collections.abc import Sequence
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench
import verify

ROOT = verify.ROOT
INDEXES = ("scc", "triangles", "cores", "flow")
WORKLOADS = bench.WORKLOADS
COHORTS = ("insert", "delete")


def quantile(values: Sequence[float], q: float) -> float:
    ordered = sorted(values)
    if not ordered:
        return float("nan")
    pos = (len(ordered) - 1) * q
    lo = int(pos)
    hi = min(lo + 1, len(ordered) - 1)
    return ordered[lo] + (ordered[hi] - ordered[lo]) * (pos - lo)


def summarize(docs: list[dict]) -> list[dict]:
    """One row per (index, workload, cohort) over the measured repetitions."""
    groups: dict[tuple[str, str, str], list[dict]] = defaultdict(list)
    graphs: dict[tuple[str, str], dict] = {}
    for doc in docs:
        graphs[(doc["index"], doc["workload"])] = doc
        for cohort in doc["cohorts"]:
            groups[(doc["index"], doc["workload"], cohort["cohort"])].append(cohort)
    rows = []
    for (index, workload, cohort), runs in sorted(groups.items()):
        ratios = []
        records = []
        for run in runs:
            b = sum(r["b_ns"] for r in run["records"])
            c = sum(r["c_ns"] for r in run["records"])
            ratios.append(b / c if c else float("inf"))
            records.extend(run["records"])
        modes = Counter(r["mode"] for r in records)
        reasons = Counter(r["reason"] for r in records if r["reason"])
        graph = graphs[(index, workload)]
        edits = [r["edits"] for r in records if "edits" in r]  # recorded since gen-v2
        rows.append(
            {
                "index": index,
                "workload": workload,
                "cohort": cohort,
                "directed": graph["directed"],
                "vertices": graph["vertices"],
                "edges": graph["edges"],
                "requested_edges": graph.get("requested_edges"),
                "edits_declared": graph["edits_per_scenario"],
                "edits_min": min(edits) if edits else None,
                "edits_max": max(edits) if edits else None,
                "edits_short": sum(1 for r in records if "edits" in r and r["edits"] < r["edits_requested"]),
                "reps": len(runs),
                "scenarios": len(records),
                "speedup_median": statistics.median(ratios),
                "speedup_min": min(ratios),
                "speedup_max": max(ratios),
                "b_p50_us": quantile([r["b_ns"] / 1e3 for r in records], 0.5),
                "c_p50_us": quantile([r["c_ns"] / 1e3 for r in records], 0.5),
                "c_p95_us": quantile([r["c_ns"] / 1e3 for r in records], 0.95),
                "incremental_share": modes.get("incremental", 0) / max(len(records), 1),
                "modes": dict(modes),
                "reasons": dict(reasons.most_common(3)),
            }
        )
    return rows


def graph_description(docs: list[dict]) -> str:
    """Vertices and edits of the measured graphs; their logical edge counts differ per workload
    and directedness and are listed per row."""
    if not docs:
        return "no measured runs"
    vertices = sorted({d["vertices"] for d in docs})
    edits = sorted({d["edits_per_scenario"] for d in docs})
    requested = sorted({d["requested_edges"] for d in docs if d.get("requested_edges")})
    text = f"{', '.join(map(str, vertices))} vertices, {', '.join(map(str, edits))} edits per scenario"
    if requested:
        text += f", {', '.join(f'{r:,}' for r in requested)} edges requested"
    return text + ", logical edges per workload in the table"


def markdown(rows: list[dict], manifest: dict) -> str:
    lines = [
        f"# Index benchmark `{manifest['run_id']}`",
        "",
        f"Profile `{manifest['profile']}` ({manifest['graph']}), {manifest['reps']} measured "
        f"repetitions after {manifest['warmup']} warm-up, seed {manifest['seed']}, dynamic policy, "
        "every incremental result verified against the fresh build.",
        "",
        "Speedup = sum of fresh-build times (B) / sum of incremental `at()` times (C) over the "
        "cohort's scenarios in one process; median (min-max) over repetitions. Times are "
        "per-scenario percentiles pooled over repetitions. Edges are the logical edges of the "
        "generated graph (directed for scc and flow, undirected for triangles and cores).",
        "",
        "| index | workload | edges | cohort | speedup B/C | B p50 (us) | C p50 (us) | C p95 (us) | incremental |",
        "|---|---|---:|---|---:|---:|---:|---:|---:|",
    ]
    for r in rows:
        lines.append(
            f"| {r['index']} | {r['workload']} | {r['edges']:,} | {r['cohort']} | "
            f"{r['speedup_median']:.2f} ({r['speedup_min']:.2f}-{r['speedup_max']:.2f}) | "
            f"{r['b_p50_us']:.0f} | {r['c_p50_us']:.0f} | {r['c_p95_us']:.0f} | "
            f"{r['incremental_share']:.0%} |"
        )
    reasons = [(r, reason, n) for r in rows for reason, n in r["reasons"].items()]
    if reasons:
        lines += ["", "Most frequent rebuild reasons:", ""]
        for r, reason, n in reasons:
            lines.append(f"- {r['index']}/{r['workload']}/{r['cohort']}: {n}x {reason}")
    short = [r for r in rows if r["edits_short"]]
    if short:
        lines += ["", "Scenarios with fewer edits than declared (infeasible at the requested size):", ""]
        for r in short:
            lines.append(
                f"- {r['index']}/{r['workload']}/{r['cohort']}: {r['edits_short']} of {r['scenarios']}, "
                f"{r['edits_min']}-{r['edits_max']} edits instead of {r['edits_declared']}"
            )
    return "\n".join(lines) + "\n"


def main(argv: Sequence[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--profile", choices=("smoke", "standard", "target"), required=True)
    ap.add_argument("--reps", type=int, default=5, help="measured repetitions (default 5)")
    ap.add_argument("--warmup", type=int, default=1, help="warm-up repetitions (default 1)")
    ap.add_argument("--indexes", default=",".join(INDEXES))
    ap.add_argument("--workloads", default=",".join(WORKLOADS))
    ap.add_argument("--seed", type=int, default=20261220)
    ap.add_argument("--scenarios", type=int, default=None, help="override siblings per cohort (labelled)")
    ap.add_argument("--timeout", type=float, default=3600.0)
    ap.add_argument("--run-id", default=None)
    ap.add_argument(
        "--generator",
        choices=bench.GENERATORS,
        default=bench.GENERATORS[-1],
        help="workload generator version (default %(default)s; gen-v1 reproduces the 0.3 runs)",
    )
    args = ap.parse_args(argv)
    if args.reps < 1 or args.warmup < 0:
        ap.error("--reps must be at least 1 and --warmup at least 0")
    if args.scenarios is not None and args.scenarios < 1:
        ap.error("--scenarios must be at least 1")
    indexes = bench.selection(ap, "--indexes", args.indexes, INDEXES)
    workloads = bench.selection(ap, "--workloads", args.workloads, WORKLOADS)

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
    stamp = _dt.datetime.now(_dt.UTC).strftime("%Y%m%dT%H%M%SZ")
    run_id = args.run_id or f"indexes-{args.profile}-{stamp}"
    out_dir = ROOT / "build" / "bench" / run_id
    raw = out_dir / "raw"
    raw.mkdir(parents=True, exist_ok=True)
    manifest = {
        "run_id": run_id,
        "started_utc": _dt.datetime.now(_dt.UTC).isoformat(),
        "profile": args.profile,
        "seed": args.seed,
        "reps": args.reps,
        "warmup": args.warmup,
        "indexes": indexes,
        "workloads": workloads,
        "policy": "dynamic",
        "verify": "all",
        "generator": args.generator,
        "scenario_override": args.scenarios,
        "peak_rss_method": bench.peak_rss_method(),
        "platform": platform.platform(),
        "machine": platform.machine(),
        "processor": platform.processor(),
        "cpu_count": os.cpu_count(),
        "python": sys.version,
        "toolchain": toolchain,
        "rustc": subprocess.run(["rustc", "-vV"], env=env, capture_output=True, text=True, check=False).stdout,
        "fingerprint": verify.source_fingerprint(),
        "command": [sys.executable, *sys.argv],
    }
    docs = []
    failures = []
    total = (args.warmup + args.reps) * len(indexes) * len(workloads)
    done = 0
    for rep in range(args.warmup + args.reps):
        for index in indexes:
            for workload in workloads:
                tag = f"{args.profile}-{index}-{workload}-rep{rep}"
                cmd = [
                    str(exe),
                    "indexes",
                    "--profile",
                    args.profile,
                    "--workload",
                    workload,
                    "--index",
                    index,
                    "--rep",
                    str(rep),
                    "--seed",
                    str(args.seed),
                    "--verify",
                    "all",
                    "--generator",
                    args.generator,
                ]
                if args.scenarios:
                    cmd += ["--scenarios", str(args.scenarios)]
                code, wall, peak, out, err = bench.measure(cmd, args.timeout)
                done += 1
                print(f"[{done}/{total}] {tag}: exit {code}, {wall:.1f}s", flush=True)
                if code != 0:
                    failures.append({"tag": tag, "exit": code, "stderr": err[-4000:]})
                    continue
                doc = json.loads(out)
                doc["process"] = {"wall_s": wall, "peak_rss": peak}
                (raw / f"{tag}.json").write_text(json.dumps(doc), encoding="utf-8")
                if rep >= args.warmup:
                    docs.append(doc)
    manifest["graph"] = graph_description(docs)
    manifest["finished_utc"] = _dt.datetime.now(_dt.UTC).isoformat()
    manifest["failures"] = failures
    rows = summarize(docs)
    (out_dir / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    (out_dir / "summary.json").write_text(json.dumps({"manifest": manifest, "rows": rows}, indent=2), encoding="utf-8")
    (out_dir / "summary.md").write_text(markdown(rows, manifest), encoding="utf-8")
    print(f"summary: {out_dir / 'summary.md'} ({len(failures)} failed processes)")
    return 1 if failures or not docs else 0


if __name__ == "__main__":
    sys.exit(main())
