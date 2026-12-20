#!/usr/bin/env python3
"""Python end-to-end benchmark: the installed ``chronograph`` package (methods B and C) and
optionally NetworkX (method D) on plans exported by ``chronograph-bench export``.

Each invocation measures one method in one process; ``--driver`` runs the repetitions in fresh
processes (rotating method order) and writes raw JSON plus a manifest. Times use
``time.perf_counter_ns``; verification against NetworkX happens outside timed blocks.

    python scripts/bench_python.py --driver --profile smoke --methods B,C,D --reps 5
"""

from __future__ import annotations

import argparse
import datetime as _dt
import gc
import json
import os
import platform
import statistics
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]


def name(i: int) -> str:
    return f"v{i:07d}"


def load_plan(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text(encoding="utf-8"))


def run_chronograph(plan: dict[str, Any], method: str, limit: int | None, policy: str) -> dict[str, Any]:
    import chronograph as cg

    n = plan["vertices"]
    names = [name(i) for i in range(n)]
    edges = [(names[u], names[v], w) for u, v, w in plan["edges"]]
    t = time.perf_counter_ns()
    g = cg.Graph(directed=plan["directed"])
    g.add_nodes(names)
    g.add_edges(edges)
    base = g.commit("base")
    ingest = time.perf_counter_ns() - t
    del g
    src = name(plan["source"])
    t = time.perf_counter_ns()
    base_paths = cg.sssp(base, src, policy=policy)  # type: ignore[arg-type]
    first = time.perf_counter_ns() - t
    probes = [names[p] for p in plan["probes"]]
    cohorts = []
    for cohort, scenarios in plan["cohorts"].items():
        records = []
        for sc in scenarios[:limit]:
            rec: dict[str, Any] = {}
            t0 = time.perf_counter_ns()
            w = base.branch()
            t1 = time.perf_counter_ns()
            edit_ns = commit_ns = 0
            snap = None
            for commit in sc:
                te = time.perf_counter_ns()
                for op, u, v, wt in commit:
                    if op == "add":
                        w.add_edge(names[u], names[v], wt)
                    elif op == "remove":
                        w.remove_edge(names[u], names[v])
                    else:
                        w.set_weight(names[u], names[v], wt)
                tc = time.perf_counter_ns()
                snap = w.commit()
                commit_ns += time.perf_counter_ns() - tc
                edit_ns += tc - te
            assert snap is not None
            t2 = time.perf_counter_ns()
            paths = cg.sssp(snap, src) if method == "B" else base_paths.at(snap)
            t3 = time.perf_counter_ns()
            acc = 0
            for p in probes:
                d = paths.distance_to(p)
                acc += -1 if d is None else d
            t4 = time.perf_counter_ns()
            changed = len(paths.diff(base_paths))
            t5 = time.perf_counter_ns()
            rec.update(
                branch_ns=t1 - t0,
                edit_ns=edit_ns,
                commit_ns=commit_ns,
                index_ns=t3 - t2,
                probe_ns=t4 - t3,
                materialize_ns=t5 - t4,
                changed=changed,
                checksum=acc,
                mode=paths.mode,
            )
            rec["branch_to_probe_ns"] = t4 - t0
            rec["_paths"] = paths
            t6 = time.perf_counter_ns()
            del w, snap
            rec["drop_ns"] = time.perf_counter_ns() - t6
            records.append(rec)
        cohorts.append({"cohort": cohort, "records": records})
    return {"ingest_ns": ingest, "first_index_ns": first, "cohorts": cohorts}


def run_networkx(plan: dict[str, Any], limit: int | None) -> dict[str, Any]:
    import networkx as nx

    n = plan["vertices"]
    names = [name(i) for i in range(n)]
    t = time.perf_counter_ns()
    graph = nx.DiGraph() if plan["directed"] else nx.Graph()
    graph.add_nodes_from(names)
    graph.add_weighted_edges_from((names[u], names[v], w) for u, v, w in plan["edges"])
    ingest = time.perf_counter_ns() - t
    src = name(plan["source"])
    t = time.perf_counter_ns()
    base_dist = nx.single_source_dijkstra_path_length(graph, src)
    first = time.perf_counter_ns() - t
    probes = [names[p] for p in plan["probes"]]
    cohorts = []
    for cohort, scenarios in plan["cohorts"].items():
        records = []
        for sc in scenarios[:limit]:
            t0 = time.perf_counter_ns()
            h = graph.copy()
            t1 = time.perf_counter_ns()
            for commit in sc:
                for op, u, v, wt in commit:
                    if op == "add":
                        h.add_edge(names[u], names[v], weight=wt)
                    elif op == "remove":
                        h.remove_edge(names[u], names[v])
                    else:
                        h[names[u]][names[v]]["weight"] = wt
            t2 = time.perf_counter_ns()
            dist = nx.single_source_dijkstra_path_length(h, src)
            t3 = time.perf_counter_ns()
            acc = sum(dist.get(p, -1) for p in probes)
            t4 = time.perf_counter_ns()
            changed = sum(1 for k in names if dist.get(k) != base_dist.get(k))
            t5 = time.perf_counter_ns()
            records.append(
                {
                    "branch_ns": t1 - t0,
                    "edit_ns": t2 - t1,
                    "commit_ns": 0,
                    "index_ns": t3 - t2,
                    "probe_ns": t4 - t3,
                    "materialize_ns": t5 - t4,
                    "branch_to_probe_ns": t4 - t0,
                    "changed": changed,
                    "checksum": acc,
                    "_dist": dist,
                }
            )
            t6 = time.perf_counter_ns()
            del h
            records[-1]["drop_ns"] = time.perf_counter_ns() - t6
        cohorts.append({"cohort": cohort, "records": records})
    return {"ingest_ns": ingest, "first_index_ns": first, "cohorts": cohorts}


def verify_against_networkx(
    plan: dict[str, Any], result: dict[str, Any], method: str, limit: int | None, verify_limit: int
) -> int:
    """Recomputes each verified scenario with NetworkX (outside timing) and compares all vertices."""
    import networkx as nx

    n = plan["vertices"]
    names = [name(i) for i in range(n)]
    graph = nx.DiGraph() if plan["directed"] else nx.Graph()
    graph.add_nodes_from(names)
    graph.add_weighted_edges_from((names[u], names[v], w) for u, v, w in plan["edges"])
    src = name(plan["source"])
    mismatches = 0
    for cohort in result["cohorts"]:
        scenarios = plan["cohorts"][cohort["cohort"]][:limit]
        for sc, rec in list(zip(scenarios, cohort["records"], strict=True))[:verify_limit]:
            h = graph.copy()
            for commit in sc:
                for op, u, v, wt in commit:
                    if op == "remove":
                        h.remove_edge(names[u], names[v])
                    else:
                        h.add_edge(names[u], names[v], weight=wt)
            expect = nx.single_source_dijkstra_path_length(h, src)
            if method == "D":
                got = rec["_dist"]
                bad = sum(1 for k in names if got.get(k) != expect.get(k))
            else:
                paths = rec["_paths"]
                bad = sum(1 for k in names if paths.distance_to(k) != expect.get(k))
            rec["verified_vertices"] = n
            rec["mismatches"] = bad
            mismatches += bad
    return mismatches


def child(args: argparse.Namespace) -> int:
    plan = load_plan(Path(args.plan))
    gc.collect()
    result = (
        run_networkx(plan, args.limit)
        if args.method == "D"
        else run_chronograph(plan, args.method, args.limit, args.policy)
    )
    mismatches = verify_against_networkx(plan, result, args.method, args.limit, args.verify_limit)
    for c in result["cohorts"]:
        for r in c["records"]:
            r.pop("_paths", None)
            r.pop("_dist", None)
    import chronograph

    try:
        import networkx

        nx_version = networkx.__version__
    except ImportError:
        nx_version = None
    result.update(
        method=args.method,
        mismatches=mismatches,
        python=sys.version,
        chronograph=chronograph.__version__,
        networkx=nx_version,
        limit=args.limit,
        verify_limit=args.verify_limit,
        policy=args.policy,
    )
    print(json.dumps(result))
    return 0 if mismatches == 0 else 1


def driver(args: argparse.Namespace) -> int:
    exe = ROOT / "target" / "release" / ("chronograph-bench.exe" if os.name == "nt" else "chronograph-bench")
    run_id = args.run_id or f"python-{args.profile}-{_dt.datetime.now(_dt.UTC).strftime('%Y%m%dT%H%M%SZ')}"
    out = ROOT / "build" / "bench" / run_id
    (out / "raw").mkdir(parents=True, exist_ok=True)
    plan = out / "plan.json"
    subprocess.run(
        [
            str(exe),
            "export",
            "--profile",
            args.profile,
            "--workload",
            args.workload,
            "--kind",
            "sssp",
            "--cohorts",
            args.cohorts,
            "--out",
            str(plan),
        ],
        check=True,
    )
    methods = [m for m in args.methods.split(",") if m]
    manifest = {
        "run_id": run_id,
        "profile": args.profile,
        "workload": args.workload,
        "cohorts": args.cohorts,
        "methods": methods,
        "policy": args.policy,
        "reps": args.reps,
        "warmup": args.warmup,
        "python": sys.version,
        "platform": platform.platform(),
        "limit_by_method": {},
        "verify_limit": args.verify_limit,
        "started_utc": _dt.datetime.now(_dt.UTC).isoformat(),
    }
    failures = 0
    for rep in range(args.warmup + args.reps):
        order = methods[rep % len(methods) :] + methods[: rep % len(methods)]
        for method in order:
            limit = args.nx_limit if method == "D" else args.limit
            manifest["limit_by_method"][method] = limit
            cmd = [
                sys.executable,
                str(Path(__file__)),
                "--plan",
                str(plan),
                "--method",
                method,
                "--verify-limit",
                str(args.verify_limit),
                "--policy",
                args.policy,
            ] + (["--limit", str(limit)] if limit else [])
            t = time.perf_counter()
            proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
            wall = time.perf_counter() - t
            tag = f"{method}-rep{rep}"
            (out / "raw" / f"{tag}.json").write_text(proc.stdout or "{}", encoding="utf-8")
            (out / "raw" / f"{tag}.meta.json").write_text(
                json.dumps(
                    {
                        "exit_code": proc.returncode,
                        "wall_s": wall,
                        "warmup": rep < args.warmup,
                        "stderr": proc.stderr[-2000:],
                    }
                ),
                encoding="utf-8",
            )
            failures += proc.returncode != 0
            print(f"[bench-python] {tag}: exit={proc.returncode} wall={wall:.1f}s", flush=True)
    manifest["process_failures"] = failures
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    report(out)
    return 0 if failures == 0 else 1


def matched_table(rows: dict[tuple[str, str], list[tuple[int, int, dict[str, Any]]]]) -> list[str]:
    """B, C and NetworkX (D) on exactly the scenarios that every method ran (D may be limited)."""
    methods = {m for _, m in rows}
    if not {"B", "C", "D"} <= methods:
        return []
    out = [
        "",
        "Matched comparison: median branch→probe µs over the scenarios that all three methods ran "
        "(the first k of each cohort in every measured process).\n",
        "| Cohort | k | B | C | D (NetworkX) | D/B | D/C |",
        "|---|---|---|---|---|---|---|",
    ]
    for cohort in sorted({c for c, _ in rows}):
        k = min(1 + max(index for _, index, _ in rows[(cohort, m)]) for m in ("B", "C", "D"))
        med = {
            m: statistics.median(r["branch_to_probe_ns"] for _, index, r in rows[(cohort, m)] if index < k)
            for m in ("B", "C", "D")
        }
        out.append(
            f"| {cohort} | {k} | {med['B'] / 1e3:,.1f} | {med['C'] / 1e3:,.1f} | {med['D'] / 1e3:,.1f} | "
            f"{med['D'] / med['B']:,.0f}× | {med['D'] / med['C']:,.0f}× |"
        )
    return out


def report(out: Path) -> None:
    manifest = json.loads((out / "manifest.json").read_text(encoding="utf-8"))
    rows: dict[tuple[str, str], list[tuple[int, int, dict[str, Any]]]] = {}
    setup: dict[str, list[tuple[int, int]]] = {}
    for meta_path in sorted((out / "raw").glob("*.meta.json")):
        meta = json.loads(meta_path.read_text(encoding="utf-8"))
        if meta["warmup"] or meta["exit_code"] != 0:
            continue
        doc = json.loads(meta_path.with_name(meta_path.name.replace(".meta", "")).read_text(encoding="utf-8"))
        rep = int(meta_path.name.split("rep")[1].split(".")[0])
        setup.setdefault(doc["method"], []).append((doc["ingest_ns"], doc["first_index_ns"]))
        for c in doc["cohorts"]:
            for index, r in enumerate(c["records"]):
                rows.setdefault((c["cohort"], doc["method"]), []).append((rep, index, r))
    lines = [
        f"### Python end-to-end — `{manifest['run_id']}` ({manifest['profile']}, workload {manifest['workload']}, "
        f"method C policy `{manifest.get('policy', 'conservative')}`)\n",
        f"- {manifest['python'].split()[0]} on {manifest['platform']}; {manifest['warmup']} warm-up + "
        f"{manifest['reps']} measured processes per method; scenario limits {manifest['limit_by_method']}; "
        f"each process verified its first {manifest['verify_limit']} scenarios per cohort against NetworkX "
        "on all vertices (outside timing).\n",
        "| Method | ingest ms | first index ms |",
        "|---|---|---|",
    ]
    for m, costs in sorted(setup.items()):
        lines.append(
            f"| {m} | {statistics.median(v[0] for v in costs) / 1e6:,.1f} | "
            f"{statistics.median(v[1] for v in costs) / 1e6:,.1f} |"
        )
    lines += [
        "",
        "| Cohort | Method | scenarios | branch→probe median µs | p95 µs | index median µs | modes |",
        "|---|---|---|---|---|---|---|",
    ]
    for (cohort, m), items in sorted(rows.items()):
        vals = sorted(r["branch_to_probe_ns"] for _, _, r in items)
        p95 = vals[min(len(vals) - 1, round(0.95 * (len(vals) - 1)))]
        modes: dict[str, int] = {}
        for _, _, r in items:
            modes[r.get("mode", "n/a")] = modes.get(r.get("mode", "n/a"), 0) + 1
        lines.append(
            f"| {cohort} | {m} | {len(items)} | {statistics.median(vals) / 1e3:,.1f} | {p95 / 1e3:,.1f} | "
            f"{statistics.median(r['index_ns'] for _, _, r in items) / 1e3:,.1f} | "
            f"{', '.join(f'{k} {v}' for k, v in sorted(modes.items()))} |"
        )
    lines += matched_table(rows)
    (out / "report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    print("\n".join(lines))


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--driver", action="store_true")
    ap.add_argument("--report", type=Path, default=None, help="regenerate the report of an existing run")
    ap.add_argument("--profile", default="smoke")
    ap.add_argument("--workload", default="ring")
    ap.add_argument("--cohorts", default="local,delete")
    ap.add_argument("--methods", default="B,C,D")
    ap.add_argument("--reps", type=int, default=5)
    ap.add_argument("--warmup", type=int, default=1)
    ap.add_argument("--limit", type=int, default=None, help="scenarios per cohort for B/C")
    ap.add_argument("--nx-limit", type=int, default=None, help="scenarios per cohort for NetworkX (D)")
    ap.add_argument("--verify-limit", type=int, default=10)
    ap.add_argument("--run-id", default=None)
    ap.add_argument("--plan", default=None)
    ap.add_argument("--method", default=None)
    ap.add_argument(
        "--policy",
        choices=("conservative", "dynamic"),
        default="conservative",
        help="update policy of method C's index",
    )
    args = ap.parse_args()
    if args.report:
        report(args.report)
        return 0
    return driver(args) if args.driver else child(args)


if __name__ == "__main__":
    sys.exit(main())
