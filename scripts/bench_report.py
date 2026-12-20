#!/usr/bin/env python3
"""Builds benchmark tables from saved raw data (stdlib only).

POSIX:       python3 scripts/bench_report.py build/bench/<run-id> [--update-docs]
PowerShell:  python scripts\\bench_report.py build\\bench\\<run-id>

Refuses to report (exit 1) when processes are missing or failed, when any scenario disagrees
with the independent oracle, or when methods saw different plans. Warm-up repetitions are
excluded. Medians/ranges are across process repetitions; p95 values pool individual scenarios
of all measured repetitions (counts shown). Ratios are paired per (repetition, scenario).
"""

from __future__ import annotations

import argparse
import json
import statistics
import sys
from collections import defaultdict
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
DOC_START = "<!-- BENCH:START -->"
DOC_END = "<!-- BENCH:END -->"
PHASES = ("branch_ns", "edit_ns", "commit_ns", "index_ns", "probe_ns", "materialize_ns", "drop_ns")


def p95(values: list[float]) -> float:
    if not values:
        return float("nan")
    s = sorted(values)
    return s[min(len(s) - 1, round(0.95 * (len(s) - 1)))]


def fmt_us(ns: float) -> str:
    if ns != ns:  # NaN
        return "n/a"
    us = ns / 1000
    return f"{us:,.0f}" if us >= 100 else f"{us:,.1f}" if us >= 10 else f"{us:,.2f}"


def fmt_bytes(b: float) -> str:
    for unit in ("B", "KiB", "MiB", "GiB"):
        if abs(b) < 1024 or unit == "GiB":
            return f"{b:,.1f} {unit}" if unit != "B" else f"{b:,.0f} B"
        b /= 1024
    return f"{b:,.1f} GiB"


def load(run: Path) -> tuple[dict[str, Any], list[dict[str, Any]], list[str]]:
    manifest = json.loads((run / "manifest.json").read_text(encoding="utf-8"))
    problems: list[str] = []
    docs = []
    expected = 0
    for rep in range(manifest["warmup"] + manifest["reps"]):
        for kind in manifest["kinds"]:
            for workload in manifest["workloads"]:
                for family in manifest["families"]:
                    for method in manifest["methods"]:
                        expected += 1
                        tag = f"{manifest['profile']}-{kind}-{workload}-{family}-{method}-rep{rep}"
                        path = run / "raw" / f"{tag}.json"
                        meta_path = run / "raw" / f"{tag}.meta.json"
                        if not path.exists() or not meta_path.exists():
                            problems.append(f"missing {tag}")
                            continue
                        doc = json.loads(path.read_text(encoding="utf-8"))
                        meta = json.loads(meta_path.read_text(encoding="utf-8"))
                        if meta["exit_code"] != 0:
                            problems.append(f"failed {tag}")
                        doc["_meta"] = meta
                        docs.append(doc)
    for d in docs:
        for c in d["cohorts"]:
            bad = sum(r.get("mismatches", 0) for r in c["records"])
            if bad:
                problems.append(f"{d['_meta']['tag']} cohort {c['cohort']}: {bad} oracle mismatches")
    # Plan consistency: same graph and scenario counts for every method of a configuration.
    shape: dict[tuple[str, str, str], set[str]] = defaultdict(set)
    for d in docs:
        key = (d["kind"], d["workload"], d["family"])
        sig = json.dumps(
            [d["graph"]["vertices"], d["graph"]["edges"], [(c["cohort"], c["scenarios"]) for c in d["cohorts"]]]
        )
        shape[key].add(sig)
    for key, sigs in shape.items():
        if len(sigs) != 1:
            problems.append(f"inconsistent plans for {key}: {sigs}")
    manifest["_expected_processes"] = expected
    return manifest, docs, problems


def analyze(manifest: dict[str, Any], docs: list[dict[str, Any]]) -> dict[str, Any]:
    measured = [d for d in docs if not d["_meta"]["warmup"]]
    out: dict[str, Any] = {"run_id": manifest["run_id"], "profile": manifest["profile"], "rows": []}
    # Index records: (kind, workload, family, cohort, method) -> list of (rep, idx, record)
    rec: dict[tuple[str, str, str, str, str], list[tuple[int, int, dict[str, Any]]]] = defaultdict(list)
    proc: dict[tuple[str, str, str, str], list[dict[str, Any]]] = defaultdict(list)
    for d in measured:
        rep = d["_meta"]["rep"]
        proc[(d["kind"], d["workload"], d["family"], d["method"])].append(d)
        for c in d["cohorts"]:
            for i, r in enumerate(c["records"]):
                rec[(d["kind"], d["workload"], d["family"], c["cohort"], d["method"])].append((rep, i, r))
    graph_n = {(d["kind"], d["workload"]): d["graph"]["vertices"] for d in measured}
    rows = []
    for (kind, workload, family, cohort, method), items in sorted(rec.items()):
        per_proc: dict[int, list[float]] = defaultdict(list)
        for rep, _, r in items:
            per_proc[rep].append(r["branch_to_probe_ns"])
        proc_medians = [statistics.median(v) for v in per_proc.values()]
        pooled = [r["branch_to_probe_ns"] for _, _, r in items]
        modes: dict[str, int] = defaultdict(int)
        for _, _, r in items:
            if "mode" in r:
                modes[r["mode"]] += 1
        phase = {p: statistics.median([r.get(p, 0) for _, _, r in items]) for p in PHASES}
        n = graph_n[(kind, workload)]
        aff = [r.get("affected_fraction", 0.0) for _, _, r in items]
        improved = [r.get("improved", 0) for _, _, r in items]
        qualifying = sum(1 for _, _, r in items if r.get("improved", 0) >= 1 and r.get("changed", 0) <= 0.01 * n)
        rows.append(
            {
                "kind": kind,
                "workload": workload,
                "family": family,
                "cohort": cohort,
                "method": method,
                "processes": len(per_proc),
                "scenarios": len(items),
                "b2p_median_ns": statistics.median(proc_medians),
                "b2p_min_ns": min(proc_medians),
                "b2p_max_ns": max(proc_medians),
                "b2p_p95_ns": p95(pooled),
                "phase_median_ns": phase,
                "modes": dict(modes),
                "affected_median": statistics.median(aff) if aff else 0.0,
                "affected_max": max(aff) if aff else 0.0,
                "improved_median": statistics.median(improved) if improved else 0,
                "qualifying": qualifying,
            }
        )
    out["rows"] = rows
    # Paired ratios per (rep, scenario).
    ratios = []
    for (kind, workload, family, cohort, method), items in rec.items():
        if method != "C" or family != "stream":
            continue
        by_key = {(rep, i): r for rep, i, r in items}
        for other in ("A", "B"):
            peer = {(rep, i): r for rep, i, r in rec.get((kind, workload, family, cohort, other), [])}
            pairs = [peer[k]["branch_to_probe_ns"] / by_key[k]["branch_to_probe_ns"] for k in by_key if k in peer]
            ab = None
            if other == "B":
                a_peer = {(rep, i): r for rep, i, r in rec.get((kind, workload, family, cohort, "A"), [])}
                ab_pairs = [
                    a_peer[k]["branch_to_probe_ns"] / peer[k]["branch_to_probe_ns"] for k in peer if k in a_peer
                ]
                ab = statistics.median(ab_pairs) if ab_pairs else None
            ratios.append(
                {
                    "kind": kind,
                    "workload": workload,
                    "cohort": cohort,
                    "versus": other,
                    "median_ratio_vs_C": statistics.median(pairs) if pairs else None,
                    "pairs": len(pairs),
                    "p05": sorted(pairs)[int(0.05 * (len(pairs) - 1))] if pairs else None,
                    "p95": p95(pairs) if pairs else None,
                    "median_A_over_B": ab,
                }
            )
    out["ratios"] = ratios
    # Memory: retained family per method and peak RSS per (kind, workload, family, method).
    mem = []
    for (kind, workload, family, method), ds in sorted(proc.items()):
        rss = [d["_meta"]["peak_rss_bytes"] for d in ds if d["_meta"]["peak_rss_bytes"]]
        per_sib = [
            c["memory"]["bytes_per_retained_sibling"] for d in ds for c in d["cohorts"] if c["memory"]["retained"]
        ]
        leaks = [c["memory"]["leaked_after_drop"] for d in ds for c in d["cohorts"]]
        setup = [d["setup"]["ingest_ns"] for d in ds]
        first = [d["setup"]["first_index_ns"] for d in ds]
        base_bytes = [d["setup"]["base_live_bytes"] for d in ds]
        retained = sorted({c["memory"]["retained"] for d in ds for c in d["cohorts"]})
        mem.append(
            {
                "kind": kind,
                "workload": workload,
                "family": family,
                "method": method,
                "peak_rss_median": statistics.median(rss) if rss else None,
                "peak_rss_min": min(rss) if rss else None,
                "peak_rss_max": max(rss) if rss else None,
                "bytes_per_retained_sibling_median": statistics.median(per_sib) if per_sib else None,
                "retained_siblings": retained,
                "max_leaked_after_drop": max(leaks) if leaks else 0,
                "ingest_ns_median": statistics.median(setup),
                "first_index_ns_median": statistics.median(first),
                "base_live_bytes": statistics.median(base_bytes),
            }
        )
    out["memory"] = mem
    return out


def hypotheses(a: dict[str, Any]) -> list[dict[str, Any]]:
    res = []
    rows = [
        r
        for r in a["rows"]
        if r["kind"] == "sssp" and r["cohort"] == "local" and r["method"] == "C" and r["family"] == "stream"
    ]
    total = sum(r["scenarios"] for r in rows)
    qual = sum(r["qualifying"] for r in rows)
    frac = qual / total if total else 0.0
    res.append(
        {
            "name": "local cohort qualifies (>=90% of scenarios improve >=1 and <=1% of distances)",
            "value": f"{qual}/{total} = {frac:.1%}",
            "pass": frac >= 0.9,
        }
    )
    local = [r for r in a["ratios"] if r["kind"] == "sssp" and r["cohort"] == "local" and r["versus"] == "B"]
    for r in local:
        res.append(
            {
                "name": f"median paired branch-to-probe B/C >= 2.0 ({r['workload']}, local)",
                "value": f"{r['median_ratio_vs_C']:.2f} over {r['pairs']} pairs",
                "pass": r["median_ratio_vs_C"] >= 2.0,
            }
        )
    by = {(m["kind"], m["workload"], m["family"], m["method"]): m for m in a["memory"]}
    for (kind, workload, family, method), m in by.items():
        if kind != "sssp" or family != "retain" or method != "C":
            continue
        am = by.get((kind, workload, family, "A"))
        if not am or not am["bytes_per_retained_sibling_median"] or am["retained_siblings"] != m["retained_siblings"]:
            res.append({"name": f"retained memory C vs A ({workload})", "value": "not comparable", "pass": None})
            continue
        c_b, a_b = m["bytes_per_retained_sibling_median"], am["bytes_per_retained_sibling_median"]
        res.append(
            {
                "name": f"retained bytes/sibling C at least 50% below A ({workload})",
                "value": f"C {fmt_bytes(c_b)} vs A {fmt_bytes(a_b)} ({1 - c_b / a_b:.1%} lower)",
                "pass": c_b <= 0.5 * a_b,
            }
        )
    return res


def markdown(manifest: dict[str, Any], a: dict[str, Any], hyps: list[dict[str, Any]]) -> str:
    lines = []
    m = manifest
    lines.append(f"### Run `{m['run_id']}` — profile `{m['profile']}`\n")
    lines.append(
        f"- Platform: {m['platform']}, {m['processor'] or m['machine']}, {m['cpu_count']} logical CPUs; "
        f"toolchain: {m['toolchain']}; generator seed {m['seed']}; release profile: {m['release_profile']}."
    )
    lines.append(
        f"- Processes: {m['_expected_processes']} ({m['warmup']} warm-up + {m['reps']} measured repetitions × "
        f"methods A/B/C × workloads × families × kinds), method order rotated per repetition. "
        f"Verification: `{m['verify']}` vertices per scenario against an independent oracle, outside timed blocks "
        "(0 mismatches required). Peak RSS: " + m["peak_rss_method"] + "."
    )
    lim = {k: v for k, v in m["retain_limit"].items() if v}
    if lim or m.get("scenario_override"):
        lines.append(
            f"- Reduced runs (identical for all methods): retain limit {lim or 'none'}, "
            f"scenario override {m.get('scenario_override')}."
        )
    lines.append(
        "- Times are microseconds (median across process repetitions, [min–max] of the per-process medians); "
        "p95 pools all measured scenarios (n). branch→probe = branch + edits + commit(s) + index + "
        f"{64} probe queries.\n"
    )
    lines.append("#### Predeclared tests\n")
    lines.append("| Test | Measured | Result |\n|---|---|---|")
    for h in hyps:
        verdict = "n/a" if h["pass"] is None else ("PASS" if h["pass"] else "FAIL")
        lines.append(f"| {h['name']} | {h['value']} | {verdict} |")
    lines.append("")
    for kind, title in (("sssp", "Shortest paths (directed)"), ("conn", "Connectivity (undirected)")):
        rows = [r for r in a["rows"] if r["kind"] == kind and r["family"] == "stream"]
        if not rows:
            continue
        lines.append(f"#### {title}: branch→probe per scenario (stream family)\n")
        lines.append(
            "| Workload | Cohort | Affected (median / max) | A median [range] | B median [range] | "
            "C median [range] | C p95 (n) | C modes | B/C paired | A/B paired |"
        )
        lines.append("|---|---|---|---|---|---|---|---|---|---|")
        keyed = {(r["workload"], r["cohort"], r["method"]): r for r in rows}
        rat = {(r["workload"], r["cohort"], r["versus"]): r for r in a["ratios"] if r["kind"] == kind}
        for workload in m["workloads"]:
            for cohort in sorted({r["cohort"] for r in rows if r["workload"] == workload}):
                cells = []
                for meth in ("A", "B", "C"):
                    r = keyed.get((workload, cohort, meth))
                    cells.append(
                        f"{fmt_us(r['b2p_median_ns'])} [{fmt_us(r['b2p_min_ns'])}–{fmt_us(r['b2p_max_ns'])}]"
                        if r
                        else "n/a"
                    )
                c = keyed.get((workload, cohort, "C"))
                bc = rat.get((workload, cohort, "B"))
                bc_s = f"{bc['median_ratio_vs_C']:.2f}×" if bc and bc["median_ratio_vs_C"] else "n/a"
                ab_s = f"{bc['median_A_over_B']:.2f}×" if bc and bc["median_A_over_B"] else "n/a"
                modes = ", ".join(f"{k} {v}" for k, v in sorted(c["modes"].items())) if c else ""
                aff = f"{c['affected_median']:.3%} / {c['affected_max']:.3%}" if c and kind == "sssp" else "n/a"
                lines.append(
                    f"| {workload} | {cohort} | {aff} | {cells[0]} | {cells[1]} | {cells[2]} | "
                    f"{fmt_us(c['b2p_p95_ns']) if c else 'n/a'} ({c['scenarios'] if c else 0}) | {modes} | "
                    f"{bc_s} | {ab_s} |"
                )
        lines.append("")
    adverse = [r for r in a["ratios"] if r["versus"] == "B" and r["median_ratio_vs_C"] and r["median_ratio_vs_C"] < 1.0]
    lines.append("#### Adverse cases (C slower than a fresh build B, median paired ratio < 1)\n")
    if adverse:
        for r in sorted(adverse, key=lambda r: r["median_ratio_vs_C"]):
            lines.append(
                f"- {r['kind']} / {r['workload']} / {r['cohort']}: B/C = {r['median_ratio_vs_C']:.2f}× "
                f"({r['pairs']} pairs)"
            )
    else:
        lines.append("- none in this run")
    lines.append("")
    lines.append("#### Phase breakdown (stream family, median µs per scenario, `ring` workload)\n")
    lines.append("| Kind | Cohort | Method | branch | edits | commit | index | probes | materialize | drop |")
    lines.append("|---|---|---|---|---|---|---|---|---|---|")
    for r in a["rows"]:
        if r["workload"] == "ring" and r["family"] == "stream":
            ph = r["phase_median_ns"]
            lines.append(
                f"| {r['kind']} | {r['cohort']} | {r['method']} | " + " | ".join(fmt_us(ph[p]) for p in PHASES) + " |"
            )
    lines.append("")
    lines.append("#### One-time costs and memory (median across processes)\n")
    lines.append(
        "| Kind | Workload | Method | ingest µs | first index µs | base live bytes | stream peak RSS | "
        "retain peak RSS | retained bytes/sibling (siblings) | max live bytes left after drop |"
    )
    lines.append("|---|---|---|---|---|---|---|---|---|---|")
    by = {(x["kind"], x["workload"], x["family"], x["method"]): x for x in a["memory"]}
    for kind in m["kinds"]:
        for workload in m["workloads"]:
            for meth in ("A", "B", "C"):
                s = by.get((kind, workload, "stream", meth))
                r = by.get((kind, workload, "retain", meth))
                if not s:
                    continue
                per = "n/a"
                if r and r["bytes_per_retained_sibling_median"] is not None:
                    counts = ",".join(map(str, r["retained_siblings"]))
                    per = f"{fmt_bytes(r['bytes_per_retained_sibling_median'])} ({counts})"
                lines.append(
                    f"| {kind} | {workload} | {meth} | {fmt_us(s['ingest_ns_median'])} | "
                    f"{fmt_us(s['first_index_ns_median'])} | "
                    f"{fmt_bytes(s['base_live_bytes'])} | {fmt_bytes(s['peak_rss_median'] or 0)} | "
                    f"{fmt_bytes(r['peak_rss_median'] or 0) if r else 'n/a'} | {per} | "
                    f"{fmt_bytes(max(s['max_leaked_after_drop'], r['max_leaked_after_drop'] if r else 0))} |"
                )
    lines.append("")
    lines.append(
        "Live bytes are allocator-requested sizes from a counting allocator in the benchmark binary "
        "(allocator overhead and caching excluded); peak RSS is physical memory reported by the OS and "
        "includes allocator caches, so the two are not interchangeable.\n"
    )
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("run", type=Path)
    ap.add_argument("--update-docs", action="store_true", help="replace the generated section of docs/performance.md")
    args = ap.parse_args(argv)
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    manifest, docs, problems = load(args.run)
    if problems:
        print(
            "REFUSING TO REPORT: incomplete or inconsistent inputs:\n  " + "\n  ".join(problems[:50]), file=sys.stderr
        )
        return 1
    a = analyze(manifest, docs)
    hyps = hypotheses(a)
    md = markdown(manifest, a, hyps)
    (args.run / "report.md").write_text(md, encoding="utf-8")
    (args.run / "summary.json").write_text(json.dumps({"analysis": a, "hypotheses": hyps}, indent=2), encoding="utf-8")
    print(md)
    if args.update_docs:
        doc = ROOT / "docs" / "performance.md"
        text = doc.read_text(encoding="utf-8")
        marker_start = DOC_START.replace("BENCH", f"BENCH {manifest['profile']}")
        marker_end = DOC_END.replace("BENCH", f"BENCH {manifest['profile']}")
        if marker_start in text and marker_end in text:
            head, rest = text.split(marker_start, 1)
            _, tail = rest.split(marker_end, 1)
            text = head + marker_start + "\n" + md + "\n" + marker_end + tail
        else:
            text += f"\n{marker_start}\n{md}\n{marker_end}\n"
        doc.write_text(text, encoding="utf-8")
    return 0


if __name__ == "__main__":
    sys.exit(main())
