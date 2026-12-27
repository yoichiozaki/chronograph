#!/usr/bin/env python3
"""Python end-to-end benchmark: the installed ``chronograph`` package (methods B and C) and
optionally NetworkX (method D) on plans exported by ``chronograph-bench export``.

Each invocation measures one method in one process; ``--driver`` runs the repetitions in fresh
processes (rotating method order) and writes raw JSON plus a manifest. Times use
``time.perf_counter_ns``; verification against NetworkX happens outside timed blocks. Every
scenario's result is destroyed in its timed drop phase; only the first ``--verify-limit``
scenarios per cohort keep a copy of their distances (taken outside timing) for that verification.

The report (written by the driver, or again with ``--report``) refuses to compare anything
unless every expected process (each method in every warm-up and measured repetition) exists and
succeeded, read the run's plan, ran the declared number of scenarios per cohort in times that are
possible and verified its first ``--verify-limit`` scenarios on every vertex without a mismatch, all
with the same versions, and no other process's files are in the run directory. The driver writes the
SHA-256 sums of its files at the end, and the report refuses a run whose files have changed since. Its
matched table pairs the methods by (cohort, repetition, scenario).

    python scripts/bench_python.py --driver --profile smoke --methods B,C,D --reps 5
"""

from __future__ import annotations

import argparse
import datetime as _dt
import gc
import hashlib
import json
import os
import platform
import statistics
import subprocess
import sys
import time
from collections.abc import Sequence
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import verify

ROOT = Path(__file__).resolve().parents[1]
METHODS = ("B", "C", "D")
# How each method can have come to its index.
MODES = {"B": ("build",), "C": ("incremental", "rebuild"), "D": (None,)}
# The parts of branch→probe. What passes between two of them belongs to the whole only.
PARTS = ("branch_ns", "edit_ns", "commit_ns", "index_ns", "probe_ns")
RELEASED = (
    "Result lifetime: every scenario's index, snapshot and writer (B, C) or graph copy and distance "
    "dictionary (D) are destroyed in its timed drop phase; only the verified scenarios keep a copy of "
    "their distances, taken outside timing."
)
RETAINED = (
    "Result lifetime: **retained** (raw data from before results were released per scenario): every "
    "process kept the result of every scenario it timed (B, C: the index with its snapshot; D: the "
    "distance dictionary) until it ended, so its heap grew with every scenario and drop times exclude "
    "the results' destruction."
)


def name(i: int) -> str:
    return f"v{i:07d}"


def run_chronograph(
    plan: dict[str, Any], method: str, limit: int | None, policy: str, verify_limit: int
) -> dict[str, Any]:
    """Times every scenario; each scenario's index, snapshot and writer are destroyed in its timed
    drop phase. Only the first ``verify_limit`` scenarios per cohort keep a copy of their distances
    (taken outside timing) for the comparison with NetworkX."""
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
        for index, sc in enumerate(scenarios[:limit]):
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
            if index < verify_limit:
                rec["_distances"] = [paths.distance_to(k) for k in names]
            t6 = time.perf_counter_ns()
            del paths, w, snap
            rec["drop_ns"] = time.perf_counter_ns() - t6
            records.append(rec)
        cohorts.append({"cohort": cohort, "records": records})
    return {"ingest_ns": ingest, "first_index_ns": first, "cohorts": cohorts}


def run_networkx(plan: dict[str, Any], limit: int | None, verify_limit: int) -> dict[str, Any]:
    """Like ``run_chronograph``: the graph copy and the distance dictionary of every scenario are
    destroyed in its timed drop phase; the verified prefix keeps a copy of its distances."""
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
        for index, sc in enumerate(scenarios[:limit]):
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
            rec: dict[str, Any] = {
                "branch_ns": t1 - t0,
                "edit_ns": t2 - t1,
                "commit_ns": 0,
                "index_ns": t3 - t2,
                "probe_ns": t4 - t3,
                "materialize_ns": t5 - t4,
                "branch_to_probe_ns": t4 - t0,
                "changed": changed,
                "checksum": acc,
            }
            if index < verify_limit:
                rec["_distances"] = [dist.get(k) for k in names]
            t6 = time.perf_counter_ns()
            del h, dist
            rec["drop_ns"] = time.perf_counter_ns() - t6
            records.append(rec)
        cohorts.append({"cohort": cohort, "records": records})
    return {"ingest_ns": ingest, "first_index_ns": first, "cohorts": cohorts}


def verify_against_networkx(plan: dict[str, Any], result: dict[str, Any], limit: int | None, verify_limit: int) -> int:
    """Recomputes each verified scenario with NetworkX (outside timing) and compares all vertices
    with the distances the scenario copied before its drop phase."""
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
            got = rec.pop("_distances")
            bad = sum(1 for k, d in zip(names, got, strict=True) if d != expect.get(k))
            rec["verified_vertices"] = n
            rec["mismatches"] = bad
            mismatches += bad
    return mismatches


def child(args: argparse.Namespace) -> int:
    plan_bytes = Path(args.plan).read_bytes()
    plan = json.loads(plan_bytes)
    gc.collect()
    result = (
        run_networkx(plan, args.limit, args.verify_limit)
        if args.method == "D"
        else run_chronograph(plan, args.method, args.limit, args.policy, args.verify_limit)
    )
    copies = sum("_distances" in r for c in result["cohorts"] for r in c["records"])
    mismatches = verify_against_networkx(plan, result, args.limit, args.verify_limit)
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
        plan_sha256=hashlib.sha256(plan_bytes).hexdigest(),
        released_per_scenario=True,
        distance_copies=copies,
    )
    print(json.dumps(result))
    return 0 if mismatches == 0 else 1


def driver(args: argparse.Namespace) -> int:
    exe = ROOT / "target" / "release" / ("chronograph-bench.exe" if os.name == "nt" else "chronograph-bench")
    runs, stamp = ROOT / "build" / "bench", _dt.datetime.now(_dt.UTC).strftime("%Y%m%dT%H%M%SZ")
    out = runs / args.run_id if args.run_id else verify.new_directory(runs, f"python-{args.profile}-{stamp}")
    run_id = args.run_id or out.name
    if (out / "raw").is_dir() and any((out / "raw").iterdir()):
        print(f"error: {out / 'raw'} already holds raw data; choose another --run-id", file=sys.stderr)
        return 2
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
            "--generator",
            args.generator,
            "--out",
            str(plan),
        ],
        check=True,
    )
    methods = [m for m in args.methods.split(",") if m]
    limits = {m: args.nx_limit if m == "D" else args.limit for m in methods}
    manifest = {
        "run_id": run_id,
        "profile": args.profile,
        "workload": args.workload,
        "cohorts": args.cohorts,
        "methods": methods,
        "policy": args.policy,
        "generator": args.generator,
        "reps": args.reps,
        "warmup": args.warmup,
        "python": sys.version,
        "platform": platform.platform(),
        "limit_by_method": limits,
        "verify_limit": args.verify_limit,
        "plan_sha256": hashlib.sha256(plan.read_bytes()).hexdigest(),
        "started_utc": _dt.datetime.now(_dt.UTC).isoformat(),
        "sums": verify.SUMS,
    }
    failures = 0
    for rep in range(args.warmup + args.reps):
        order = methods[rep % len(methods) :] + methods[: rep % len(methods)]
        for method in order:
            limit = limits[method]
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
                        "tag": tag,
                        "method": method,
                        "rep": rep,
                        "command": cmd,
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
    manifest["finished_utc"] = _dt.datetime.now(_dt.UTC).isoformat()
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2), encoding="utf-8")
    verify.write_sums(out, evidence(out))
    valid = report(out)
    return 0 if failures == 0 and valid else 1


def evidence(out: Path) -> list[Path]:
    """The files of a run that its report is made from."""
    return [out / "manifest.json", out / "plan.json", *sorted((out / "raw").glob("*.json"))]


def possible(method: str, record: dict[str, Any]) -> bool:
    """Whether a record can come from a measurement: no time is negative, the parts of branch→probe do not take
    longer than the whole, and the index was made in a way that the method has."""
    total, parts = record.get("branch_to_probe_ns"), [record[part] for part in PARTS if part in record]
    return (
        verify.whole(total, 1)
        and "index_ns" in record
        and all(map(verify.whole, parts))
        and sum(parts) <= total
        and record.get("mode") in MODES[method]
    )


def expected_processes(manifest: dict[str, Any]) -> dict[str, tuple[str, int]]:
    """Raw-file tag -> (method, repetition) of every process the manifest promises."""
    total = manifest["warmup"] + manifest["reps"]
    return {f"{method}-rep{rep}": (method, rep) for rep in range(total) for method in manifest["methods"]}


def load_run(out: Path) -> tuple[dict[str, Any], dict[tuple[str, int], dict[str, Any]], list[str]]:
    """The manifest, every expected process's result keyed by (method, repetition), and every
    reason the run cannot be reported (files that were changed, missing, failed, stale or foreign
    processes, other plans, versions, scenario counts or limits than declared, impossible times,
    mismatches or missing verification)."""
    manifest = json.loads((out / "manifest.json").read_text(encoding="utf-8"))
    problems = verify.sum_problems(out, evidence(out), manifest.get("sums"))
    methods, reps, warmup = manifest.get("methods"), manifest.get("reps"), manifest.get("warmup")
    if not isinstance(reps, int) or reps < 1:
        problems.append(f"{reps!r} measured repetitions: nothing was measured")
    if not isinstance(warmup, int) or warmup < 0:
        problems.append(f"{warmup!r} warm-up repetitions")
    if not methods or not set(methods) <= set(METHODS) or len(set(methods)) != len(methods):
        problems.append(f"methods {methods!r}")
    verify_limit = manifest.get("verify_limit")
    if not isinstance(verify_limit, int) or verify_limit < 1:
        problems.append(f"verify_limit {verify_limit!r}: every process must verify at least one scenario per cohort")
    if manifest.get("process_failures"):
        problems.append(f"{manifest['process_failures']} child processes failed")
    plan_path = out / "plan.json"
    if problems or not plan_path.exists():
        return manifest, {}, problems or ["missing plan.json"]
    plan_bytes = plan_path.read_bytes()
    plan = json.loads(plan_bytes)
    manifest["_plan_edges"] = len(plan["edges"])
    plan_sha = hashlib.sha256(plan_bytes).hexdigest()
    if manifest.get("plan_sha256", plan_sha) != plan_sha:
        problems.append("plan.json differs from the plan the run started with")
    cohorts = sorted(c for c in manifest["cohorts"].split(",") if c)
    if sorted(plan["cohorts"]) != cohorts:
        problems.append(f"plan cohorts {sorted(plan['cohorts'])} instead of {cohorts}")
    for key, want in (
        ("profile", manifest["profile"]),
        ("workload", manifest["workload"]),
        ("generator", manifest.get("generator", "gen-v1")),
    ):
        if str(plan.get(key, want)).split("/")[0] != want:
            problems.append(f"plan of {key} {plan[key]!r} instead of {want!r}")
    vertices = plan["vertices"]
    policy = manifest.get("policy") or "conservative"
    limits = manifest.get("limit_by_method") or {}
    expected = expected_processes(manifest)
    present = {p.name.removesuffix(".json").removesuffix(".meta") for p in (out / "raw").glob("*.json")}
    for tag in sorted(present - set(expected)):
        problems.append(f"raw/{tag}: not one of the {len(expected)} processes of this run (stale or foreign data)")
    docs: dict[tuple[str, int], dict[str, Any]] = {}
    lifetimes: set[bool] = set()
    for tag, (method, rep) in expected.items():
        meta_path, doc_path = out / "raw" / f"{tag}.meta.json", out / "raw" / f"{tag}.json"
        if not meta_path.exists() or not doc_path.exists():
            problems.append(f"missing {tag}")
            continue
        meta = json.loads(meta_path.read_text(encoding="utf-8"))
        if meta.get("exit_code") != 0:
            problems.append(f"failed {tag} (exit code {meta.get('exit_code')!r})")
            continue
        try:
            doc = json.loads(doc_path.read_text(encoding="utf-8"))
        except json.JSONDecodeError:
            problems.append(f"{tag}: unreadable result")
            continue
        limit = limits.get(method)
        diffs = []
        if meta.get("warmup") != (rep < warmup):
            diffs.append(f"warm-up flag {meta.get('warmup')!r}")
        for key, want in (("method", method), ("limit", limit), ("verify_limit", verify_limit)):
            if doc.get(key) != want:
                diffs.append(f"{key} {doc.get(key)!r} instead of {want!r}")
        if (doc.get("policy") or "conservative") != policy:
            diffs.append(f"policy {doc.get('policy')!r} instead of {policy!r}")
        if doc.get("plan_sha256", plan_sha) != plan_sha:
            diffs.append("measured another plan")
        if doc.get("mismatches") != 0:
            diffs.append(f"{doc.get('mismatches')!r} mismatches against NetworkX")
        for key in ("ingest_ns", "first_index_ns"):
            if not verify.whole(doc.get(key), 1):
                diffs.append(f"{key} {doc.get(key)!r}")
        names = sorted(c["cohort"] for c in doc.get("cohorts", []))
        if names != cohorts:
            diffs.append(f"cohorts {names}")
        for c in doc.get("cohorts", []):
            scenarios = len(plan["cohorts"].get(c["cohort"], []))
            count = min(scenarios, limit) if limit else scenarios
            if len(c["records"]) != count:
                diffs.append(f"cohort {c['cohort']}: {len(c['records'])} scenarios instead of {count}")
            prefix = min(verify_limit, count)
            unverified = sum(
                1 for r in c["records"][:prefix] if r.get("verified_vertices") != vertices or r.get("mismatches") != 0
            )
            if unverified:
                diffs.append(f"cohort {c['cohort']}: {unverified} of the first {prefix} scenarios not verified")
            if odd := sum(not possible(method, r) for r in c["records"]):
                diffs.append(f"cohort {c['cohort']}: {odd} scenarios with impossible times or modes")
        released = doc.get("released_per_scenario") is True
        lifetimes.add(released)
        if released:
            copies = sum(min(verify_limit, len(c["records"])) for c in doc.get("cohorts", []))
            if doc.get("distance_copies") != copies:
                diffs.append(
                    f"kept {doc.get('distance_copies')!r} distance copies instead of {copies} (the verified scenarios)"
                )
        if diffs:
            problems.append(f"{tag}: {'; '.join(diffs)}")
        docs[(method, rep)] = doc
    for key, want in (("python", manifest["python"]), ("chronograph", None), ("networkx", None)):
        versions = {doc.get(key, want) for doc in docs.values()} | ({want} if want else set())
        if len(versions) > 1:
            problems.append(f"processes with different versions of {key}: {sorted(map(str, versions))}")
    if len(lifetimes) > 1:
        problems.append(
            "raw data of two harness versions: some processes released each scenario's result in its drop "
            "phase, others retained every result"
        )
    return manifest, docs, problems


def matched_table(rows: dict[tuple[str, str], list[tuple[int, int, dict[str, Any]]]]) -> list[str]:
    """B, C and NetworkX (D) on exactly the scenarios that every method ran (D may be limited):
    the same (repetition, scenario) keys for every method."""
    methods = {m for _, m in rows}
    if not {"B", "C", "D"} <= methods:
        return []
    out = [
        "",
        "Matched comparison: median branch→probe µs over the scenarios that all three methods ran "
        "(the first k of each cohort in every measured process, paired by repetition and scenario).\n",
        "| Cohort | k | B | C | D (NetworkX) | D/B | D/C |",
        "|---|---|---|---|---|---|---|",
    ]
    for cohort in sorted({c for c, _ in rows}):
        keyed = {m: {(rep, index): r for rep, index, r in rows[(cohort, m)]} for m in ("B", "C", "D")}
        k = min(1 + max(index for _, index in keyed[m]) for m in keyed)
        common = {key for key in keyed["D"] if key[1] < k}
        for m, records in keyed.items():
            if {key for key in records if key[1] < k} != common:
                raise ValueError(f"{cohort}: method {m} did not run the same (repetition, scenario) pairs")
        med = {m: statistics.median(keyed[m][key]["branch_to_probe_ns"] for key in common) for m in keyed}
        out.append(
            f"| {cohort} | {k} | {med['B'] / 1e3:,.1f} | {med['C'] / 1e3:,.1f} | {med['D'] / 1e3:,.1f} | "
            f"{med['D'] / med['B']:,.0f}× | {med['D'] / med['C']:,.0f}× |"
        )
    return out


def report(out: Path) -> bool:
    """Writes report.md; False (and a report that says why, without tables) for invalid runs."""
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    manifest, docs, problems = load_run(out)
    if problems:
        lines = [
            f"### Python end-to-end — `{manifest.get('run_id')}`: NOT A VALID COMPARISON\n",
            "The run is incomplete or inconsistent, so no timings are reported:\n",
            *(f"- {p}" for p in problems),
        ]
        (out / "report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")
        print("REFUSING TO REPORT:\n  " + "\n  ".join(problems[:50]), file=sys.stderr)
        return False
    rows: dict[tuple[str, str], list[tuple[int, int, dict[str, Any]]]] = {}
    setup: dict[str, list[tuple[int, int]]] = {}
    for (method, rep), doc in sorted(docs.items()):
        if rep < manifest["warmup"]:
            continue
        setup.setdefault(method, []).append((doc["ingest_ns"], doc["first_index_ns"]))
        for c in doc["cohorts"]:
            for index, r in enumerate(c["records"]):
                rows.setdefault((c["cohort"], method), []).append((rep, index, r))
    lines = [
        f"### Python end-to-end — `{manifest['run_id']}` ({manifest['profile']}, workload {manifest['workload']}, "
        f"method C policy `{manifest.get('policy', 'conservative')}`)\n",
        f"- {manifest['python'].split()[0]} on {manifest['platform']}; {manifest['warmup']} warm-up + "
        f"{manifest['reps']} measured processes per method; scenario limits {manifest['limit_by_method']}; "
        f"each process verified its first {manifest['verify_limit']} scenarios per cohort against NetworkX "
        f"on all vertices (outside timing); generator {manifest.get('generator', 'gen-v1')}, "
        f"{manifest['_plan_edges']:,} logical edges.",
        f"- {RELEASED if all(d.get('released_per_scenario') for d in docs.values()) else RETAINED}\n",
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
    print("\n".join(lines))
    return True


def main(argv: Sequence[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--driver", action="store_true")
    ap.add_argument("--report", type=Path, default=None, help="regenerate the report of an existing run")
    ap.add_argument("--profile", default="smoke")
    ap.add_argument("--workload", default="ring")
    ap.add_argument("--cohorts", default="local,delete")
    ap.add_argument("--methods", default="B,C,D")
    ap.add_argument("--reps", type=int, default=5, help="measured repetitions (at least 1)")
    ap.add_argument("--warmup", type=int, default=1)
    ap.add_argument("--limit", type=int, default=None, help="scenarios per cohort for B/C")
    ap.add_argument("--nx-limit", type=int, default=None, help="scenarios per cohort for NetworkX (D)")
    ap.add_argument("--verify-limit", type=int, default=10, help="scenarios verified per cohort (at least 1)")
    ap.add_argument("--run-id", default=None)
    ap.add_argument("--plan", default=None)
    ap.add_argument("--method", choices=METHODS, default=None)
    ap.add_argument(
        "--policy",
        choices=("conservative", "dynamic"),
        default="conservative",
        help="update policy of method C's index",
    )
    ap.add_argument(
        "--generator",
        choices=("gen-v1", "gen-v2"),
        default="gen-v2",
        help="workload generator of the exported plan (default %(default)s; gen-v1 reproduces the 0.2 runs)",
    )
    args = ap.parse_args(argv)
    if args.report:
        return 0 if report(args.report) else 1
    methods = [m for m in args.methods.split(",") if m]
    if args.driver and (not methods or not set(methods) <= set(METHODS) or len(set(methods)) != len(methods)):
        ap.error(f"--methods must list distinct methods among {','.join(METHODS)}")
    if args.reps < 1 or args.warmup < 0:
        ap.error("--reps must be at least 1 and --warmup at least 0")
    if args.verify_limit < 1:
        ap.error("--verify-limit must be at least 1: every process verifies its first scenarios")
    for flag, value in (("--limit", args.limit), ("--nx-limit", args.nx_limit)):
        if value is not None and value < 1:
            ap.error(f"{flag} must be at least 1")
    if not args.driver and (args.plan is None or args.method is None):
        ap.error("a measuring child needs --plan and --method (or use --driver / --report)")
    return driver(args) if args.driver else child(args)


if __name__ == "__main__":
    sys.exit(main())
