#!/usr/bin/env python3
"""Benchmark of the incremental analytics indexes: fresh builds (B) against incremental ``at()`` (C).

Runs ``chronograph-bench indexes`` (release build) in independent processes, one per
(repetition, index, workload): 1 warm-up + N measured repetitions. Inside a process every
scenario branches the base version, applies the scenario's edits, then times ``build(target)``
(B) and ``base_index.at(target)`` (C, dynamic policy) back to back, alternating which runs
first; outside the timed blocks every C result is compared with the B result (any difference
exits non-zero and is recorded as a failure). The control-flow workload ``cfg`` is measured for
the dominator index (``dom``) only. Raw JSON, a manifest and ``summary.json`` /
``summary.md`` are written under ``build/bench/<run-id>/``, with the SHA-256 sums of the first two.
The summary reports speedups only when every process of the run (warm-ups included) succeeded,
verified every incremental result, measured its slot on the same graph as the other repetitions and
did the same counted work, and when all files are as the run wrote them; otherwise it lists the
problems instead (``--report`` re-renders it).

POSIX:       python3 scripts/bench_indexes.py --profile smoke --reps 1 --warmup 0
PowerShell:  python scripts\\bench_indexes.py --profile standard
             python scripts\\bench_indexes.py --report build\\bench\\<run-id>
"""

from __future__ import annotations

import argparse
import datetime as _dt
import json
import math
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
INDEXES = ("scc", "triangles", "cores", "flow", "msf", "dom")
WORKLOADS = (*bench.WORKLOADS, "cfg")
COHORTS = ("insert", "delete")
# Workloads measured for some indexes only: the control-flow graph is the dominator index's.
ONLY = {"cfg": ("dom",)}
# What a document says of its graph and its plan.
GRAPH = ("directed", "vertices", "edges", "requested_edges", "edits_per_scenario")


def slots(indexes: Sequence[str], workloads: Sequence[str]) -> list[tuple[str, str]]:
    """The (index, workload) pairs a run measures, in process order."""
    return [(i, w) for i in indexes for w in workloads if i in ONLY.get(w, (i,))]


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
        # The spanning forest's updates also read and rewrite parent links, which its budget counts
        # with the adjacency entries (`c_tree_steps`).
        c_work = sum(r.get("c_scanned_edges", 0) + r.get("c_tree_steps", 0) for r in records)
        b_work = sum(r.get("b_scanned_edges", 0) for r in records)
        # Raw data of runs before b_scanned_edges was recorded has no work ratio.
        complete_work = all("b_scanned_edges" in r and "c_scanned_edges" in r for r in records)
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
                "rebuilds": modes.get("rebuild", 0),
                "c_scanned_edges": c_work,
                "b_scanned_edges": b_work,
                "work_ratio": c_work / b_work if complete_work and b_work else None,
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


def expected_processes(manifest: dict) -> dict[str, tuple[int, str, str]]:
    """Raw-file tag -> (repetition, index, workload) of every process the manifest promises."""
    return {
        f"{manifest['profile']}-{index}-{workload}-rep{rep}": (rep, index, workload)
        for rep in range(manifest["warmup"] + manifest["reps"])
        for index, workload in slots(manifest["indexes"], manifest["workloads"])
    }


def work_of(record: dict) -> dict:
    """What a scenario did, without the times: the same in every repetition."""
    return {key: value for key, value in record.items() if key not in ("b_ns", "c_ns")}


def possible(record: dict) -> bool:
    """Whether a record can come from a measurement: both times are positive, no count is negative, and there is a
    reason exactly for a rebuild."""
    counts = [value for key, value in work_of(record).items() if key not in ("mode", "reason", "c_counters")]
    return (
        all(verify.whole(record.get(key), 1) for key in ("b_ns", "c_ns"))
        and all(map(verify.whole, counts))
        and record.get("mode") == ("rebuild" if record.get("reason") else "incremental")
    )


def run_problems(manifest: dict, docs: dict[str, dict]) -> list[str]:
    """Why a run cannot be summarized: a failed, missing, foreign or unverified process (warm-ups
    included), a document that did not measure its slot, numbers that no process can have measured, or
    another graph, other scenarios or other work than in the other repetitions."""
    reps, warmup = manifest.get("reps"), manifest.get("warmup")
    if not isinstance(reps, int) or reps < 1 or not isinstance(warmup, int) or warmup < 0:
        return [f"{reps!r} measured repetitions after {warmup!r} warm-ups: nothing was measured"]
    failures = manifest.get("failures", [])
    problems = [f"{f['tag']}: failed (exit {f['exit']})" for f in failures]
    failed = {f["tag"] for f in failures}
    expected = expected_processes(manifest)
    problems += [
        f"{tag}: not a process of this run (stale or foreign data)" for tag in sorted(set(docs) - set(expected))
    ]
    generator = manifest.get("generator")
    override = manifest.get("scenario_override")
    scenarios: dict[str, set[int]] = defaultdict(set)
    graphs: dict[tuple[str, str], dict] = {}
    work: dict[tuple[str, str, str, int], dict] = {}
    for tag, (rep, index, workload) in expected.items():
        doc = docs.get(tag)
        if doc is None:
            if tag not in failed:
                problems.append(f"{tag}: missing")
            continue
        diffs = []
        for key, want in (
            ("profile", manifest["profile"]),
            ("index", index),
            ("workload", workload),
            ("rep", rep),
            ("seed", manifest["seed"]),
            ("policy", "dynamic"),
        ):
            if doc.get(key) != want:
                diffs.append(f"{key} {doc.get(key)!r} instead of {want!r}")
        if generator and str(doc.get("generator")).split("/")[0] != generator:
            diffs.append(f"generator {doc.get('generator')!r} instead of {generator!r}")
        if doc.get("verified") is not True:
            diffs.append("incremental results not verified against the fresh build")
        graph = {key: doc.get(key) for key in GRAPH}
        if not all(verify.whole(graph[key], 1) for key in ("vertices", "edges", "edits_per_scenario")):
            diffs.append(f"an impossible graph {graph}")
        if graphs.setdefault((index, workload), graph) != graph:
            diffs.append(f"the graph {graph} instead of {graphs[index, workload]} in another repetition")
        cohorts = sorted(c["cohort"] for c in doc.get("cohorts", []))
        if cohorts != sorted(COHORTS):
            diffs.append(f"cohorts {cohorts}")
        for c in doc.get("cohorts", []):
            count = len(c["records"])
            scenarios[f"{index}/{workload}/{c['cohort']}"].add(count)
            if count == 0 or (override and count != override):
                diffs.append(f"cohort {c['cohort']}: {count} scenarios")
            if odd := sum(not possible(r) for r in c["records"]):
                diffs.append(f"cohort {c['cohort']}: {odd} scenarios with impossible numbers")
            other = 0
            for i, done in enumerate(map(work_of, c["records"])):
                other += work.setdefault((index, workload, c["cohort"], i), done) != done
            if other:
                diffs.append(f"cohort {c['cohort']}: {other} scenarios with other work than in another repetition")
        if diffs:
            problems.append(f"{tag}: {'; '.join(diffs)}")
    for key, counts in sorted(scenarios.items()):
        if len(counts) > 1:
            problems.append(f"{key}: {sorted(counts)} scenarios in different repetitions")
    return problems


def invalid_markdown(manifest: dict, problems: list[str]) -> str:
    lines = [
        f"# Index benchmark `{manifest.get('run_id')}`: NOT A VALID RUN",
        "",
        "The run is incomplete or failed verification, so no speedups are reported (the raw data, "
        "`manifest.json` and `summary.json` keep the diagnostics):",
        "",
        *(f"- {p}" for p in problems),
    ]
    return "\n".join(lines) + "\n"


def report(out_dir: Path) -> bool:
    """Writes summary.json and summary.md of a run directory; False (and a summary that only
    lists the problems) unless its files are as the run wrote them and every process of the run
    succeeded and verified its results."""
    manifest = json.loads((out_dir / "manifest.json").read_text(encoding="utf-8"))
    raw = sorted((out_dir / "raw").glob("*.json"))
    docs = {}
    problems = verify.sum_problems(out_dir, [out_dir / "manifest.json", *raw], manifest.get("sums"))
    if not problems:
        docs = {p.name.removesuffix(".json"): json.loads(p.read_text(encoding="utf-8")) for p in raw}
        problems = run_problems(manifest, docs)
    if problems:
        summary: dict = {"manifest": manifest, "valid": False, "problems": problems}
        text = invalid_markdown(manifest, problems)
    else:
        # In process order (repetition, index, workload), as the run measured them.
        measured = [docs[tag] for tag, (rep, _, _) in expected_processes(manifest).items() if rep >= manifest["warmup"]]
        summary = {"manifest": manifest, "valid": True, "rows": summarize(measured)}
        text = markdown(summary["rows"], {**manifest, "graph": graph_description(measured)})
    (out_dir / "summary.json").write_text(json.dumps(summary, indent=2), encoding="utf-8")
    (out_dir / "summary.md").write_text(text, encoding="utf-8")
    return not problems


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
        "generated graph (directed for scc, flow and dom, undirected for triangles, cores and msf). Work C/B "
        "= adjacency entries C examined (for msf also the parent links it read or rewrote; an abandoned "
        "attempt included when it rebuilt) / entries B examined, over all scenarios of the cohort: a "
        "deterministic count, unlike the times.",
        "",
        "| index | workload | edges | cohort | speedup B/C | B p50 (us) | C p50 (us) | C p95 (us) | incremental "
        "| work C/B |",
        "|---|---|---:|---|---:|---:|---:|---:|---:|---:|",
    ]
    for r in rows:
        work = r.get("work_ratio")
        lines.append(
            f"| {r['index']} | {r['workload']} | {r['edges']:,} | {r['cohort']} | "
            f"{r['speedup_median']:.2f} ({r['speedup_min']:.2f}-{r['speedup_max']:.2f}) | "
            f"{r['b_p50_us']:.0f} | {r['c_p50_us']:.0f} | {r['c_p95_us']:.0f} | "
            f"{r['incremental_share']:.0%} | {'n/a' if work is None else f'{work:.4f}'} |"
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
    ap.add_argument("--profile", choices=("smoke", "standard", "target"))
    ap.add_argument("--report", type=Path, default=None, help="re-render the summary of an existing run directory")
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
    if args.report is not None:
        ok = report(args.report)
        print(f"summary: {args.report / 'summary.md'} ({'valid' if ok else 'NOT VALID'})")
        return 0 if ok else 1
    if args.profile is None:
        ap.error("--profile is required (or --report DIR)")
    if args.reps < 1 or args.warmup < 0:
        ap.error("--reps must be at least 1 and --warmup at least 0")
    if args.scenarios is not None and args.scenarios < 1:
        ap.error("--scenarios must be at least 1")
    if not 0 < args.timeout < math.inf:
        ap.error(f"--timeout must be positive and finite, not {args.timeout}")
    indexes = bench.selection(ap, "--indexes", args.indexes, INDEXES)
    workloads = bench.selection(ap, "--workloads", args.workloads, WORKLOADS)
    pairs = slots(indexes, workloads)
    if not pairs:
        ap.error("the selected indexes and workloads leave nothing to measure (cfg is measured for dom only)")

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
    out_dir = runs / args.run_id if args.run_id else verify.new_directory(runs, f"indexes-{args.profile}-{stamp}")
    run_id = args.run_id or out_dir.name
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
        "sums": verify.SUMS,
    }
    docs = []
    failures = []
    total = (args.warmup + args.reps) * len(pairs)
    done = 0
    for rep in range(args.warmup + args.reps):
        for index, workload in pairs:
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
    (out_dir / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    verify.write_sums(out_dir, [out_dir / "manifest.json", *sorted(raw.glob("*.json"))])
    ok = report(out_dir)
    print(f"summary: {out_dir / 'summary.md'} ({len(failures)} failed processes; {'valid' if ok else 'NOT VALID'})")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
