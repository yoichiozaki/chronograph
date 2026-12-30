#!/usr/bin/env python3
"""Builds benchmark tables from saved raw data (stdlib only).

POSIX:       python3 scripts/bench_report.py build/bench/<run-id> [--update-docs]
PowerShell:  python scripts\\bench_report.py build\\bench\\<run-id>

A run can consist of several parts, each with some of the workloads and kinds and each measured as a whole on a
machine of its own: name them all. Every ratio is then one of times from the same machine.

Refuses to report (exit 1) when a file is not as the run wrote it (by the SHA-256 sums that the
runner leaves), when processes are missing or failed, when any scenario disagrees
with the independent oracle or lacks its oracle comparison, when a scenario was not compared on
the vertices its verification mode promises (every vertex for smoke and standard, a labelled
sample only for target; unverified runs are never reported), when a time, a size or a count is
impossible or contradicts another one, or when methods saw different
plans: every document must describe the process of its slot (profile, kind, workload, family,
method, repetition, seed, policy), all documents of a workload must share the generator, graph,
cohorts and plan fingerprint, and every cohort must hold exactly the promised scenarios, one
record per scenario in plan order (the edit counts and the oracle's view of each scenario, and its
fingerprint in schema-2 data). ``--compare`` additionally refuses runs that
differ in seeds, harness flags, machine, generator or plans. Warm-up repetitions are
excluded. Medians/ranges are across process repetitions; p95 values pool individual scenarios
of all measured repetitions (counts shown). Ratios are paired per (repetition, scenario).
"""

from __future__ import annotations

import argparse
import json
import math
import os
import statistics
import sys
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench
import verify

ROOT = Path(__file__).resolve().parents[1]
DOC_START = "<!-- BENCH:START -->"
DOC_END = "<!-- BENCH:END -->"
# The parts of branch→probe, and all phases.
PARTS = ("branch_ns", "edit_ns", "commit_ns", "index_ns", "probe_ns")
PHASES = (*PARTS, "materialize_ns", "drop_ns")
# How each method can have come to its index.
MODES = {"A": (None,), "B": ("build",), "C": ("incremental", "rebuild")}
# Vertex draws per scenario under `--verify sample` (SAMPLE_SIZE in chronograph-bench).
SAMPLE_SIZE = 2000
# Profiles whose scenarios must be compared with the oracle on every vertex (CHRONOGRAPH.md, G7).
EXHAUSTIVE_PROFILES = ("smoke", "standard")
VERIFY_TEXT = {
    "all": "every vertex of every scenario (unreachable included)",
    "sample": "a seeded sample of min(2,000, n) vertex draws per scenario (with replacement)",
}
# What the materialize phase produces. Records with `materialized_changes` come from a harness in
# which every method materializes the same output and the oracle verifies it; earlier raw data did
# different work per method.
MATERIALIZE_TEXT = (
    "materialize = the list of vertices whose distance or canonical component label changed "
    "against the base version, with both values; the same list for every method, compared with "
    "the oracle outside timed blocks"
)
MATERIALIZE_HISTORICAL = (
    "**Not matched across methods in this run** (raw data from before the harness materialized the "
    "same output for every method): method A compared every distance or component label with the base "
    "version, B and C built the index diff (shortest paths) or only read the component count "
    "(connectivity). The materialize column and the workflow totals below therefore do not measure "
    "equal work; branch→probe is unaffected."
)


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


def slots(manifest: dict[str, Any]) -> list[tuple[int, str, str, str, str]]:
    """Every (repetition, kind, workload, family, method) process the manifest promises."""
    return [
        (rep, kind, workload, family, method)
        for rep in range(manifest["warmup"] + manifest["reps"])
        for kind in manifest["kinds"]
        for workload in manifest["workloads"]
        for family in manifest["families"]
        for method in manifest["methods"]
    ]


def slot_tag(profile: str, slot: tuple[int, str, str, str, str]) -> str:
    rep, kind, workload, family, method = slot
    return f"{profile}-{kind}-{workload}-{family}-{method}-rep{rep}"


def load(run: Path) -> tuple[dict[str, Any], list[dict[str, Any]], list[str]]:
    manifest = json.loads((run / "manifest.json").read_text(encoding="utf-8"))
    problems = manifest_problems(manifest)
    expected = [] if problems else slots(manifest)
    tags = [slot_tag(manifest["profile"], slot) for slot in expected]
    files = [run / "raw" / f"{tag}{end}" for tag in tags for end in (".json", ".meta.json")]
    problems += verify.sum_problems(run, [run / "manifest.json", *files], manifest.get("sums"))
    if problems:
        manifest["_expected_processes"] = 0
        return manifest, [], problems
    docs = []
    for slot, tag in zip(expected, tags, strict=True):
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
        problems += slot_problems(manifest, doc, slot, tag)
        docs.append(doc)
    problems += verification_problems(manifest, docs)
    problems += plan_problems(manifest, docs)
    problems += number_problems(docs)
    problems += memory_problems(docs)
    if not any(not d["_meta"].get("warmup") for d in docs):
        problems.append("no measured process: nothing to report")
    manifest["_expected_processes"] = len(expected)
    return manifest, docs, problems


# What the parts of one run have in common. (The commit and what was changed since are in the fingerprint.)
OF_ALL_PARTS = (
    *("profile", "seed", "reps", "warmup", "families", "methods", "policy", "generator", "verify"),
    *("scenario_override", "peak_rss_method", "toolchain", "release_profile", "fingerprint"),
)


def machine(manifest: dict[str, Any]) -> str:
    name = manifest["processor"] or manifest["machine"]
    return f"{manifest['platform']}, {name}, {manifest['cpu_count']} logical CPUs"


def load_parts(runs: list[Path]) -> tuple[dict[str, Any], list[dict[str, Any]], list[str]]:
    """The same as :func:`load`, for a run in one or several parts."""
    if len(runs) == 1:
        return load(runs[0])
    parts = [load(run) for run in runs]
    first = parts[0][0]
    docs, problems, pairs = [], [], []
    for run, (manifest, part, found) in zip(runs, parts, strict=True):
        docs += part
        problems += [f"{run.name}: {problem}" for problem in found]
        for key in OF_ALL_PARTS:
            if (mine := manifest.get(key)) != (other := first.get(key)):
                problems.append(f"{run.name}: {key} {mine!r}, but {other!r} in {runs[0].name}")
        pairs += [(kind, workload) for kind in manifest["kinds"] for workload in manifest["workloads"]]
    kinds, workloads = (
        [x for x in known if x in {p[i] for p in pairs}] for i, known in enumerate((bench.KINDS, bench.WORKLOADS))
    )
    if sorted(pairs) != sorted((kind, workload) for kind in kinds for workload in workloads):
        problems.append(f"every kind and workload has to be in one part: {sorted(pairs)}")
    machines = Counter(machine(manifest) for manifest, _, _ in parts)
    limits = {
        f"{kind}/{','.join(manifest['workloads'])}": limit
        for manifest, _, _ in parts
        for kind, limit in (manifest.get("retain_limit") or {}).items()
    }
    joined = first | {
        "run_id": os.path.commonprefix([run.name for run in runs]).rstrip("-"),  # noqa: RUF071
        "kinds": kinds,
        "workloads": workloads,
        "retain_limit": limits,
        "machines": "; ".join(f"{name} ({n} of {len(runs)} parts)" for name, n in machines.items()),
        "parts": len(runs),
        "_expected_processes": sum(manifest["_expected_processes"] for manifest, _, _ in parts),
    }
    return joined, docs, problems


def possible(doc: dict[str, Any], record: dict[str, Any]) -> bool:
    """Whether a record can come from a measurement: no time and no count is negative, and what it says twice agrees,
    branch→probe with its parts and the affected share with the changed distances."""
    phases = [record.get(phase) for phase in PHASES if phase != "drop_ns" or doc["family"] == "stream"]
    if not all(map(verify.whole, phases)) or record.get("mode") not in MODES.get(doc["method"], ()):
        return False
    total, n = record.get("branch_to_probe_ns"), doc["graph"]["vertices"]
    if not verify.whole(total, 1) or total != sum(record[part] for part in PARTS):
        return False
    if doc["kind"] != "sssp":
        return verify.whole(record.get("components"), 1) and record["components"] <= n
    improved, changed, share = (record.get(key) for key in ("improved", "changed", "affected_fraction"))
    if not verify.whole(improved) or not verify.whole(changed):
        return False
    return improved <= changed <= n and bool(share == changed / n)


def accounted(doc: dict[str, Any], cohort: dict[str, Any]) -> bool:
    """Whether the live bytes of a cohort agree with what was derived from them, and no branch shares more with the
    baseline than it has."""
    m, kept = cohort["memory"], len(cohort["records"]) if doc["family"] == "retain" else 0
    try:
        left = m["live_after_drop"] - m["live_before"]
        derived = {"retained": kept, "leaked_after_drop": left}
        if "retained_state_bytes" in m:
            state = m["live_with_retained"] - m["live_after_release"]
            derived |= {"retained_state_bytes": state, "residual_after_drop": left - m["harness_record_bytes"]}
        else:  # schema 1 counted the harness's records as well
            state = m["live_with_retained"] - m["live_before"]
        derived["bytes_per_retained_sibling"] = state / kept if kept else 0
        shares = []
        for s in filter(None, cohort.get("sharing_samples") or []):
            shares += [(s["graph_shared_leaves"], s["graph_leaves"]), (s["shared_buckets"], s["buckets"])]
            shares += [(s["labels"]["shared_leaves"], s["labels"]["leaves"])] if s.get("labels") else []
        return (
            state >= 0
            and all(m[key] == value for key, value in derived.items())
            and all(verify.whole(shared) and shared <= count for shared, count in shares)
        )
    except (KeyError, TypeError):  # something is missing, or is no number
        return False


def number_problems(docs: list[dict[str, Any]]) -> list[str]:
    """What the tables would print although no process can have measured it."""
    problems = []
    for d in docs:
        tag, setup, peak = d["_meta"]["tag"], d["setup"], d["_meta"].get("peak_rss_bytes")
        for key in ("ingest_ns", "first_index_ns", "base_live_bytes"):
            if not verify.whole(setup.get(key), 1):
                problems.append(f"{tag}: {key} {setup.get(key)!r}")
        if peak is not None and not verify.whole(peak, 1):
            problems.append(f"{tag}: peak RSS {peak!r}")
        for c in d["cohorts"]:
            if odd := sum(not possible(d, r) for r in c["records"]):
                problems.append(f"{tag} cohort {c['cohort']}: {odd} records with impossible numbers")
            if not accounted(d, c):
                problems.append(f"{tag} cohort {c['cohort']}: impossible or contradictory sizes")
    return problems


def memory_problems(docs: list[dict[str, Any]]) -> list[str]:
    """The process-wide live peak must cover the setup and every cohort's peak. Schema-1 raw data
    recorded the peak of the last cohort only, so it is not checked."""
    problems = []
    for d in docs:
        if d.get("schema") == "chronograph-bench/1":
            continue
        process = d["memory"]["process_live_peak"]
        highest = max([d["memory"]["live_after_setup"], *(c["memory"]["peak_during"] for c in d["cohorts"])])
        if process < highest:
            problems.append(f"{d['_meta']['tag']}: process live peak {process:,} below a phase peak of {highest:,}")
    return problems


def manifest_problems(manifest: dict[str, Any]) -> list[str]:
    """A run must promise at least one measured repetition of at least one configuration."""
    problems = []
    reps, warmup = manifest.get("reps"), manifest.get("warmup")
    if not isinstance(reps, int) or reps < 1:
        problems.append(f"{reps!r} measured repetitions: nothing was measured")
    if not isinstance(warmup, int) or warmup < 0:
        problems.append(f"{warmup!r} warm-up repetitions")
    for key in ("workloads", "kinds", "families", "methods"):
        values = manifest.get(key)
        if not isinstance(values, list) or not values or len(set(values)) != len(values):
            problems.append(f"{key} {values!r}: no (or repeated) configurations")
    return problems


def slot_problems(
    manifest: dict[str, Any], doc: dict[str, Any], slot: tuple[int, str, str, str, str], tag: str
) -> list[str]:
    """A document must describe the process its file name stands for, with the manifest's
    profile, seed and policy (runs before 0.2 recorded no policy: conservative)."""
    rep, kind, workload, family, method = slot
    want = {
        "profile": manifest["profile"],
        "kind": kind,
        "workload": workload,
        "family": family,
        "method": method,
        "rep": rep,
        "seed": manifest["seed"],
        "policy": manifest.get("policy") or "conservative",
    }
    got = {key: doc.get(key) for key in want} | {"policy": doc.get("policy") or "conservative"}
    if "generator" in manifest:  # runs before 0.4 did not record it (gen-v1)
        want["generator"] = manifest["generator"]
        got["generator"] = str(doc.get("generator")).split("/")[0]
    diffs = [f"{key} {got[key]!r} instead of {value!r}" for key, value in want.items() if got[key] != value]
    meta = doc["_meta"]
    if (meta.get("tag"), meta.get("rep"), meta.get("warmup")) != (tag, rep, rep < manifest["warmup"]):
        diffs.append(f"process metadata {meta.get('tag')!r} rep {meta.get('rep')!r} warm-up {meta.get('warmup')!r}")
    return [f"{tag}: {', '.join(diffs)}"] if diffs else []


def scenario_identity(kind: str, record: dict[str, Any]) -> tuple[Any, ...]:
    """What identifies the scenario a record measured: its edit and commit counts and the
    oracle's view of it (improved and changed distances, or the component count), which every
    method and repetition of the same scenario shares, and in schema 2 a fingerprint of the edits."""
    return (record.get("scenario_digest"), *oracle_identity(kind, record))


def plan_problems(manifest: dict[str, Any], docs: list[dict[str, Any]]) -> list[str]:
    """Every method and repetition of a (kind, workload) must have measured the same graph and the
    same scenarios, one record per scenario in plan order, as many as the run promises."""
    problems = []
    for field in ("schema", "generator", "chronograph_core"):
        values = sorted({str(d.get(field)) for d in docs})
        if len(values) > 1:
            problems.append(f"documents disagree on {field}: {values}")
    override = manifest.get("scenario_override")
    groups: dict[tuple[str, str], list[dict[str, Any]]] = defaultdict(list)
    for d in docs:
        groups[(d["kind"], d["workload"])].append(d)
    for (kind, workload), group in sorted(groups.items()):
        limit = (manifest.get("retain_limit") or {}).get(kind)
        graphs = {json.dumps(d["graph"], sort_keys=True) for d in group}
        if len(graphs) != 1:
            problems.append(f"{kind}/{workload}: documents describe different graphs or plan sizes: {sorted(graphs)}")
        digests = sorted({str(d.get("plan_digest")) for d in group})
        if len(digests) != 1:
            problems.append(f"{kind}/{workload}: documents measured different plans (plan digests {digests})")
        cohort_lists = sorted({json.dumps([c["cohort"] for c in d["cohorts"]]) for d in group})
        if len(cohort_lists) != 1:
            problems.append(f"{kind}/{workload}: documents measured different cohorts: {cohort_lists}")
        reference: dict[tuple[str, int], tuple[Any, ...]] = {}
        for d in group:
            tag = d["_meta"]["tag"]
            siblings = d["graph"]["siblings"]
            if d["graph"]["vertices"] < 1 or siblings < 1:
                problems.append(f"{tag}: {d['graph']['vertices']} vertices, {siblings} scenarios per cohort")
            if override and siblings != override:
                problems.append(f"{tag}: {siblings} scenarios per cohort, the manifest overrides {override}")
            want = min(siblings, limit) if d["family"] == "retain" and limit else siblings
            names = [c["cohort"] for c in d["cohorts"]]
            if not names or len(set(names)) != len(names):
                problems.append(f"{tag}: cohorts {names}")
            for c in d["cohorts"]:
                count = len(c["records"])
                if count != c["scenarios"] or count != want:
                    problems.append(
                        f"{tag} cohort {c['cohort']}: {count} records, {c['scenarios']} declared, {want} expected"
                    )
                differ = 0
                for i, r in enumerate(c["records"]):
                    identity = scenario_identity(kind, r)
                    differ += reference.setdefault((c["cohort"], i), identity) != identity
                if differ:
                    problems.append(
                        f"{tag} cohort {c['cohort']}: {differ} records measured other scenarios than the same "
                        "positions of the other documents"
                    )
    return problems


def expected_verified(mode: str, vertices: int) -> int:
    """Vertices the harness compares with the oracle per scenario under a reportable mode."""
    return vertices if mode == "all" else min(SAMPLE_SIZE, vertices)


def verification_problems(manifest: dict[str, Any], docs: list[dict[str, Any]]) -> list[str]:
    """Every record must carry its oracle comparison, cover the vertices its mode promises and
    agree with the oracle (including its materialized changes, when the harness records them);
    unverified (`none`) or unknown modes are never reportable."""
    problems = []
    matched = {True: 0, False: 0}
    mode = manifest.get("verify")
    if mode not in VERIFY_TEXT:
        problems.append(
            f"verification mode {mode!r}: only `all` and `sample` runs are reportable "
            "(`none` is for unverified pilots and diagnostics)"
        )
    elif mode != "all" and manifest["profile"] in EXHAUSTIVE_PROFILES:
        problems.append(f"profile {manifest['profile']} must verify all vertices, not {mode!r}")
    for d in docs:
        tag = d["_meta"]["tag"]
        if d.get("verify") != mode:
            problems.append(f"{tag}: verification mode {d.get('verify')!r} differs from the manifest's {mode!r}")
        want = expected_verified(mode, d["graph"]["vertices"]) if mode in VERIFY_TEXT else None
        for c in d["cohorts"]:
            missing = uncovered = mismatches = unchecked = 0
            for r in c["records"]:
                matched[("materialized_changes" in r)] += 1
                unchecked += "materialized_changes" in r and r.get("materialized_verified") is not True
                if not isinstance(r.get("mismatches"), int) or not isinstance(r.get("verified_vertices"), int):
                    missing += 1
                    continue
                mismatches += r["mismatches"]
                uncovered += want is not None and r["verified_vertices"] != want
            where = f"{tag} cohort {c['cohort']}"
            if missing:
                problems.append(f"{where}: {missing} records without an oracle result (mismatches, verified_vertices)")
            if uncovered:
                problems.append(f"{where}: {uncovered} records not compared with the oracle on {want} vertices")
            if unchecked:
                problems.append(
                    f"{where}: {unchecked} records whose materialized changes were not compared with the oracle"
                )
            if mismatches:
                problems.append(f"{where}: {mismatches} oracle mismatches")
    if matched[True] and matched[False]:
        problems.append(
            f"{matched[True]} records materialize the same output for every method and {matched[False]} "
            "do not: raw data of two harness versions"
        )
    return problems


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
    declared_edits = {(d["kind"], d["workload"]): d["graph"]["edits_per_scenario"] for d in measured}
    out["generator"] = sorted({str(d.get("generator")) for d in measured})
    all_records = [r for d in measured for c in d["cohorts"] for r in c["records"]]
    out["materialization"] = (
        "matched" if all_records and all("materialized_changes" in r for r in all_records) else "historical"
    )
    out["graphs"] = [
        {
            "kind": kind,
            "workload": workload,
            "directed": d["graph"]["directed"],
            "vertices": d["graph"]["vertices"],
            "edges": d["graph"]["edges"],
            "requested_edges": d["graph"].get("requested_edges"),
        }
        for (kind, workload), d in {(d["kind"], d["workload"]): d for d in measured}.items()
    ]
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
        edits = [r["edits"] for _, _, r in items]
        declared = declared_edits[(kind, workload)]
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
                "edits_declared": declared,
                "edits_min": min(edits),
                "edits_median": statistics.median(edits),
                "edits_max": max(edits),
                "edits_short": sum(1 for _, _, r in items if r["edits"] < r.get("edits_requested", declared)),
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
            if peer and set(peer) != set(by_key):
                # load() proves that every method measured the same scenarios; never pair others.
                raise ValueError(f"unpaired records for {kind}/{workload}/{cohort}: C vs {other}")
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
        # Schema 2 separates the harness's records from what stays allocated after the drop.
        leaks = [
            c["memory"].get("residual_after_drop", c["memory"]["leaked_after_drop"]) for d in ds for c in d["cohorts"]
        ]
        records_excluded = all("retained_state_bytes" in c["memory"] for d in ds for c in d["cohorts"])
        # Schema 1: the reported value minus what dropping the siblings freed is the records' share.
        record_share = [
            c["memory"]["bytes_per_retained_sibling"]
            - (c["memory"]["live_with_retained"] - c["memory"]["live_after_drop"]) / c["memory"]["retained"]
            for d in ds
            for c in d["cohorts"]
            if c["memory"]["retained"] and "retained_state_bytes" not in c["memory"]
        ]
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
                "records_excluded": records_excluded,
                "record_bytes_per_sibling": [min(record_share), max(record_share)] if record_share else None,
                "ingest_ns_median": statistics.median(setup),
                "first_index_ns_median": statistics.median(first),
                "base_live_bytes": statistics.median(base_bytes),
            }
        )
    out["memory"] = mem
    # Complete repeated workflow per process (stream family): one-time setup plus every scenario.
    e2e = []
    for (kind, workload, family, method), ds in sorted(proc.items()):
        if family != "stream":
            continue
        totals, setups, per_scenario, counts = [], [], [], set()
        for d in ds:
            setup = d["setup"]["ingest_ns"] + d["setup"]["first_index_ns"]
            records = [r for c in d["cohorts"] for r in c["records"]]
            work = sum(r["branch_to_probe_ns"] + r.get("materialize_ns", 0) + r.get("drop_ns", 0) for r in records)
            totals.append(setup + work)
            setups.append(setup)
            per_scenario.append(work / len(records) if records else 0.0)
            counts.add(len(records))
        e2e.append(
            {
                "kind": kind,
                "workload": workload,
                "method": method,
                "scenarios": sorted(counts),
                "total_median_ns": statistics.median(totals),
                "total_min_ns": min(totals),
                "total_max_ns": max(totals),
                "setup_median_ns": statistics.median(setups),
                "per_scenario_median_ns": statistics.median(per_scenario),
            }
        )
    out["end_to_end"] = e2e
    # Logical sharing with the baseline: pointer-identical trie leaves and adjacency buckets of the
    # first three retained branches of every cohort (method A shares nothing by construction).
    share: dict[tuple[str, str, str], dict[str, list[float]]] = defaultdict(
        lambda: {"graph": [], "buckets": [], "index": []}
    )
    for d in measured:
        if d["family"] != "retain" or d["method"] not in ("B", "C"):
            continue
        for c in d["cohorts"]:
            for s in c.get("sharing_samples") or []:
                if not s:
                    continue
                cell = share[(d["kind"], d["workload"], d["method"])]
                cell["graph"].append(s["graph_shared_leaves"] / max(s["graph_leaves"], 1))
                cell["buckets"].append(s["shared_buckets"] / max(s["buckets"], 1))
                if s.get("labels"):
                    cell["index"].append(s["labels"]["shared_leaves"] / max(s["labels"]["leaves"], 1))
    out["sharing"] = [
        {
            "kind": k[0],
            "workload": k[1],
            "method": k[2],
            **{f"{name}_median": statistics.median(v) if v else None for name, v in cell.items()},
            **{f"{name}_min": min(v) if v else None for name, v in cell.items()},
            "samples": len(cell["graph"]),
        }
        for k, cell in sorted(share.items())
    ]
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


def graphs_line(a: dict[str, Any], workloads: list[str]) -> str:
    """The logical edge count of every generated graph (not the profile's nominal size)."""
    parts = []
    for kind, title in (("sssp", "shortest paths (directed)"), ("conn", "connectivity (undirected)")):
        cells = {g["workload"]: g for g in a.get("graphs", []) if g["kind"] == kind}
        if cells:
            parts.append(f"{title}: " + ", ".join(f"{w} {cells[w]['edges']:,}" for w in workloads if w in cells))
    requested = sorted({g["requested_edges"] for g in a.get("graphs", []) if g.get("requested_edges")})
    note = (
        f"requested {', '.join(f'{r:,}' for r in requested)}"
        if requested
        else "the request was not recorded before schema 2"
    )
    return f"- Logical edges of the generated graphs ({note}): " + "; ".join(parts) + "."


def edits_section(a: dict[str, Any]) -> list[str]:
    """Edit counts of the measured scenarios wherever they fall short of the declared size."""
    plans: dict[tuple[str, str, str], dict[str, Any]] = {}
    for r in a["rows"]:  # every method and family measured the same scenarios; prefer C, stream
        key = (r["kind"], r["workload"], r["cohort"])
        if key not in plans or (r["method"], r["family"]) == ("C", "stream"):
            plans[key] = r
    short = [r for r in plans.values() if r["edits_short"]]
    declared = ", ".join(map(str, sorted({r["edits_declared"] for r in plans.values()})))
    lines = ["#### Edits per scenario\n"]
    if not short:
        return [*lines, f"Every scenario has the declared {declared} edits.\n"]
    for r in sorted(short, key=lambda r: (r["kind"], r["workload"], r["cohort"])):
        lines.append(
            f"- {r['kind']} / {r['workload']} / {r['cohort']}: {r['edits_min']}–{r['edits_max']} edits "
            f"(median {r['edits_median']:g}); {r['edits_short'] // r['processes']} of "
            f"{r['scenarios'] // r['processes']} scenarios below the declared {r['edits_declared']}"
        )
    if any(g.startswith("gen-v1") for g in a.get("generator", [])):
        lines.append(
            "\nThese plans come from `gen-v1`, which dropped an edit draw that found no candidate: the "
            "scenarios of the cohorts above are not fixed-size.\n"
        )
    else:
        lines.append(
            "\n`gen-v2` retried every edit 64 times; the scenarios above are infeasible at the requested size.\n"
        )
    return lines


def markdown(manifest: dict[str, Any], a: dict[str, Any], hyps: list[dict[str, Any]]) -> str:
    lines = []
    m = manifest
    policy = m.get("policy", "conservative")
    generator = ", ".join(f"`{g}`" for g in a.get("generator", [])) or "unknown"
    lines.append(f"### Run `{m['run_id']}` — profile `{m['profile']}`, method C policy `{policy}`\n")
    lines.append(
        f"- Platform: {m.get('machines') or machine(m)}; "
        f"toolchain: {m['toolchain']}; generator {generator}, seed {m['seed']}; "
        f"release profile: {m['release_profile']}."
    )
    if "parts" in m:
        lines.append(
            f"- Measured in {m['parts']} parts, each as a whole on a machine of its own: ratios compare times of one "
            "machine, and times of two parts can come from two machines."
        )
    lines.append(graphs_line(a, m["workloads"]))
    lines.append(
        f"- Processes: {m['_expected_processes']} ({m['warmup']} warm-up + {m['reps']} measured repetitions × "
        f"methods A/B/C × workloads × families × kinds), method order rotated per repetition. "
        f"Verification: {VERIFY_TEXT[m['verify']]} compared with an independent oracle, outside timed blocks "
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
        f"{64} probe queries" + (f"; {MATERIALIZE_TEXT}" if a.get("materialization") == "matched" else "") + ".\n"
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
    lines += edits_section(a)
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
    if a.get("materialization") != "matched":
        lines.append(f"Materialization: {MATERIALIZE_HISTORICAL}\n")
    lines.append("| Kind | Cohort | Method | branch | edits | commit | index | probes | materialize | drop |")
    lines.append("|---|---|---|---|---|---|---|---|---|---|")
    for r in a["rows"]:
        if r["workload"] == "ring" and r["family"] == "stream":
            ph = r["phase_median_ns"]
            lines.append(
                f"| {r['kind']} | {r['cohort']} | {r['method']} | " + " | ".join(fmt_us(ph[p]) for p in PHASES) + " |"
            )
    lines.append("")
    lines.append(
        "#### Complete repeated workflow (stream family; one process = ingest + first index + every "
        "scenario's branch→probe, materialization and drop)\n"
    )
    if a.get("materialization") != "matched":
        lines.append(
            "Not a like-for-like total: the materialization of this run's raw data differs per method "
            "(see the phase breakdown).\n"
        )
    lines.append(
        "| Kind | Workload | Scenarios | A total ms [range] | B total ms [range] | C total ms [range] | "
        "A/C | B/C | C one-time − A one-time ms | A − C per scenario µs | C ahead of A after |"
    )
    lines.append("|---|---|---|---|---|---|---|---|---|---|---|")
    e2e = {(x["kind"], x["workload"], x["method"]): x for x in a.get("end_to_end", [])}

    def fmt_ms(ns: float) -> str:
        return f"{ns / 1e6:,.1f}"

    for kind in m["kinds"]:
        for workload in m["workloads"]:
            ea, eb, ec = (e2e.get((kind, workload, meth)) for meth in ("A", "B", "C"))
            if not (ea and eb and ec):
                continue
            cells = [
                f"{fmt_ms(e['total_median_ns'])} [{fmt_ms(e['total_min_ns'])}–{fmt_ms(e['total_max_ns'])}]"
                for e in (ea, eb, ec)
            ]
            extra = ec["setup_median_ns"] - ea["setup_median_ns"]
            saving = ea["per_scenario_median_ns"] - ec["per_scenario_median_ns"]
            if saving <= 0:
                ahead = "never (C slower per scenario)"
            elif extra <= 0:
                ahead = "first scenario"
            else:
                ahead = f"{math.ceil(extra / saving):,} scenarios"
            scen = ",".join(map(str, ec["scenarios"]))
            lines.append(
                f"| {kind} | {workload} | {scen} | {cells[0]} | {cells[1]} | {cells[2]} | "
                f"{ea['total_median_ns'] / ec['total_median_ns']:.2f}× | "
                f"{eb['total_median_ns'] / ec['total_median_ns']:.2f}× | {extra / 1e6:,.1f} | "
                f"{saving / 1e3:,.1f} | {ahead} |"
            )
    lines.append("")
    lines.append(
        'The workflow mixes every cohort of the profile, including the adverse ones; "C ahead of A after" '
        "divides C's extra one-time cost (ingestion into the persistent structure and the first index) by "
        "its median per-scenario saving over A.\n"
    )
    lines.append("#### Logical sharing with the baseline (retain family, first three branches of every cohort)\n")
    lines.append(
        "Share of a branch's persistent objects that are the very same allocation as in the baseline "
        "version (pointer identity), so they are stored once. Method A copies everything. Index leaves "
        "are the shortest-path label trie: B builds a new one for every branch, C shares all labels "
        "that did not change.\n"
    )
    lines.append(
        "| Kind | Workload | Method | samples | graph trie leaves (median / min) | adjacency buckets "
        "(median / min) | index leaves (median / min) |"
    )
    lines.append("|---|---|---|---|---|---|---|")

    def pct(med: float | None, low: float | None) -> str:
        return "n/a" if med is None or low is None else f"{med:.1%} / {low:.1%}"

    for s in a.get("sharing", []):
        lines.append(
            f"| {s['kind']} | {s['workload']} | {s['method']} | {s['samples']} | "
            f"{pct(s['graph_median'], s['graph_min'])} | {pct(s['buckets_median'], s['buckets_min'])} | "
            f"{pct(s['index_median'], s['index_min'])} |"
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
    if all(x["records_excluded"] for x in a["memory"]):
        lines.append(
            "Retained bytes per sibling are what dropping only the retained siblings frees while the "
            "harness's per-scenario records stay allocated; bytes left after drop exclude those records "
            "(measured as the size of a copy).\n"
        )
    else:
        shares = [x["record_bytes_per_sibling"] for x in a["memory"] if x["record_bytes_per_sibling"]]
        share = (
            f" ({min(s[0] for s in shares):,.0f}–{max(s[1] for s in shares):,.0f} bytes per sibling here)"
            if shares
            else ""
        )
        lines.append(
            "These raw data predate the separate accounting of the harness's per-scenario records: retained "
            "bytes per sibling and bytes left after drop include the records allocated with each scenario"
            + share
            + ".\n"
        )
    return "\n".join(lines)


KERNEL_NOTE = (
    "Same generator, seeds, profile, harness flags and machine; only the library changed (see "
    "[decision 16](decisions.md))."
)
# What a before/after comparison holds fixed (the note above claims it): the profile, seeds and
# harness flags of the manifest and the machine (processor, architecture, logical CPUs). The OS
# build and the toolchain are listed in the output when they differ.
COMPARE_FIXED = (
    "profile",
    "seed",
    "reps",
    "warmup",
    "workloads",
    "kinds",
    "families",
    "methods",
    "policy",
    "verify",
    "scenario_override",
    "retain_limit",
    "release_profile",
    "machine",
    "processor",
    "cpu_count",
)
COMPARE_LISTED = ("platform", "toolchain")


class CompareRefused(Exception):
    """Two runs that are not comparable as the before/after note claims."""


def oracle_identity(kind: str, record: dict[str, Any]) -> tuple[Any, ...]:
    oracle = ("improved", "changed") if kind == "sssp" else ("components",)
    return tuple(record.get(key) for key in ("edits", "commits", *oracle))


def run_identity(manifest: dict[str, Any], docs: list[dict[str, Any]]) -> dict[str, Any]:
    """The fixed parts of a run: manifest settings, machine, generator and the measured plans
    (every scenario's edit counts and oracle view, which both schemas record, plus the plan
    fingerprints of schema 2)."""
    identity: dict[str, Any] = {key: manifest.get(key) for key in COMPARE_FIXED}
    identity["policy"] = manifest.get("policy") or "conservative"
    # The flags, not where they are declared (the harness moved to its own workspace in 0.1).
    identity["release_profile"] = str(manifest.get("release_profile")).split(" (")[0]
    identity["generator"] = sorted({str(d.get("generator")) for d in docs})
    plans: dict[str, dict[str, list[Any]]] = defaultdict(dict)
    digests: dict[str, set[str]] = defaultdict(set)
    for d in docs:
        key = f"{d['kind']}/{d['workload']}"
        for c in d["cohorts"]:
            seen = plans[key].setdefault(c["cohort"], [])
            for i, r in enumerate(c["records"]):
                if i == len(seen):
                    seen.append(list(oracle_identity(d["kind"], r)))
        if d.get("plan_digest"):
            digests[key].add(d["plan_digest"])
    identity["plans"] = {key: dict(sorted(cohorts.items())) for key, cohorts in sorted(plans.items())}
    identity["plan_digests"] = {key: sorted(values) for key, values in sorted(digests.items())}
    return identity


def compare_problems(
    before: tuple[dict[str, Any], list[dict[str, Any]], list[str]],
    after: tuple[dict[str, Any], list[dict[str, Any]], list[str]],
) -> list[str]:
    """Why two loaded runs cannot be compared as "same inputs, machine and flags"."""
    problems = [f"before: {p}" for p in before[2][:10]] + [f"after: {p}" for p in after[2][:10]]
    old, new = run_identity(*before[:2]), run_identity(*after[:2])
    for key in (*COMPARE_FIXED, "generator"):
        if old[key] != new[key]:
            problems.append(f"{key} differs: {old[key]!r} -> {new[key]!r}")
    for key in sorted(set(old["plans"]) | set(new["plans"])):
        if old["plans"].get(key) != new["plans"].get(key):
            problems.append(f"{key}: the runs measured different scenarios")
        old_digests, new_digests = old["plan_digests"].get(key), new["plan_digests"].get(key)
        if old_digests and new_digests and old_digests != new_digests:
            problems.append(f"{key}: plan digests differ")
    return problems


def compare_markdown(
    before_dir: Path,
    after_dir: Path,
    title: str = "Before/after the kernel optimization",
    note: str = KERNEL_NOTE,
) -> str:
    """Before/after tables from two runs of the same plans, flags and machine (raw data of each).
    Raises CompareRefused when the runs are not comparable that way."""
    loaded_before, loaded_after = load(before_dir), load(after_dir)
    problems = compare_problems(loaded_before, loaded_after)
    if problems:
        raise CompareRefused(problems)
    before = analyze(*loaded_before[:2])
    after = analyze(*loaded_after[:2])
    listed = [
        f"{key} {loaded_before[0].get(key)!r} → {loaded_after[0].get(key)!r}"
        for key in COMPARE_LISTED
        if loaded_before[0].get(key) != loaded_after[0].get(key)
    ]
    key = ("kind", "workload", "family", "cohort", "method")
    old = {tuple(r[k] for k in key): r for r in before["rows"]}
    new = {tuple(r[k] for k in key): r for r in after["rows"]}
    if set(old) != set(new):
        raise CompareRefused(["runs cover different configurations"])
    lines = [
        f"### {title}: `{before['run_id']}` → `{after['run_id']}` (profile `{after['profile']}`)\n",
        f"{note} Method A does not use the library, so its ratio measures run-to-run drift. Ratios are "
        "after/before of the median branch→probe time (lower is faster); geometric mean and range over "
        "all workload × cohort cells of the stream family."
        + (f" Also different: {'; '.join(listed)}." if listed else "")
        + "\n",
        "| Kind | Method | cells | geometric mean after/before | min | max |",
        "|---|---|---|---|---|---|",
    ]
    for kind in sorted({k[0] for k in new}):
        for method in ("A", "B", "C"):
            ratios = [
                new[k]["b2p_median_ns"] / old[k]["b2p_median_ns"]
                for k in new
                if k[0] == kind and k[2] == "stream" and k[4] == method
            ]
            if not ratios:
                continue
            gm = math.exp(sum(math.log(x) for x in ratios) / len(ratios))
            lines.append(f"| {kind} | {method} | {len(ratios)} | {gm:.2f}× | {min(ratios):.2f}× | {max(ratios):.2f}× |")
    lines += [
        "",
        "Shortest paths, median branch→probe µs before → after (stream family):\n",
        "| Workload | Cohort | A | B | C | B/C paired before → after | A/B paired before → after |",
        "|---|---|---|---|---|---|---|",
    ]
    rat_old = {(r["kind"], r["workload"], r["cohort"]): r for r in before["ratios"] if r["versus"] == "B"}
    rat_new = {(r["kind"], r["workload"], r["cohort"]): r for r in after["ratios"] if r["versus"] == "B"}
    for k in sorted(k for k in new if k[0] == "sssp" and k[2] == "stream" and k[4] == "C"):
        _, workload, _, cohort, _ = k
        cells = []
        for method in ("A", "B", "C"):
            mk = ("sssp", workload, "stream", cohort, method)
            cells.append(f"{fmt_us(old[mk]['b2p_median_ns'])} → {fmt_us(new[mk]['b2p_median_ns'])}")
        ro, rn = rat_old.get(("sssp", workload, cohort)), rat_new.get(("sssp", workload, cohort))
        bc = f"{ro['median_ratio_vs_C']:.2f}× → {rn['median_ratio_vs_C']:.2f}×" if ro and rn else "n/a"
        ab = f"{ro['median_A_over_B']:.2f}× → {rn['median_A_over_B']:.2f}×" if ro and rn else "n/a"
        lines.append(f"| {workload} | {cohort} | {cells[0]} | {cells[1]} | {cells[2]} | {bc} | {ab} |")
    e_old = {(e["kind"], e["workload"], e["method"]): e for e in before.get("end_to_end", [])}
    e_new = {(e["kind"], e["workload"], e["method"]): e for e in after.get("end_to_end", [])}
    if e_old and e_new and before["materialization"] != after["materialization"]:
        lines += [
            "",
            "Complete repeated workflow: not compared, the runs materialize different outputs "
            f"(before: {before['materialization']}, after: {after['materialization']}).",
        ]
    elif e_old and e_new:
        lines += [
            "",
            "Complete repeated workflow (stream family), median total ms before → after"
            + (
                " (materialization not matched across methods in either run, so A/C is not like-for-like)"
                if after["materialization"] != "matched"
                else ""
            )
            + ":\n",
            "| Kind | Workload | A | B | C | A/C before → after |",
            "|---|---|---|---|---|---|",
        ]
        for kind, workload, _ in sorted(k for k in e_new if k[2] == "C"):
            cells = [
                f"{e_old[(kind, workload, m)]['total_median_ns'] / 1e6:,.0f} → "
                f"{e_new[(kind, workload, m)]['total_median_ns'] / 1e6:,.0f}"
                for m in ("A", "B", "C")
            ]
            ac_old = e_old[(kind, workload, "A")]["total_median_ns"] / e_old[(kind, workload, "C")]["total_median_ns"]
            ac_new = e_new[(kind, workload, "A")]["total_median_ns"] / e_new[(kind, workload, "C")]["total_median_ns"]
            lines.append(f"| {kind} | {workload} | {' | '.join(cells)} | {ac_old:.2f}× → {ac_new:.2f}× |")
    m_old = {(m["kind"], m["workload"], m["method"]): m for m in before["memory"] if m["family"] == "stream"}
    m_new = {(m["kind"], m["workload"], m["method"]): m for m in after["memory"] if m["family"] == "stream"}
    if m_old and m_new:
        lines += [
            "",
            "One-time costs (stream family), median before → after:\n",
            "| Kind | Workload | Method | ingest ms | after/before | first index ms | base live bytes |",
            "|---|---|---|---|---|---|---|",
        ]
        for key in sorted(k for k in m_new if k in m_old):
            o, n = m_old[key], m_new[key]
            lines.append(
                f"| {key[0]} | {key[1]} | {key[2]} | {o['ingest_ns_median'] / 1e6:,.1f} → "
                f"{n['ingest_ns_median'] / 1e6:,.1f} | {n['ingest_ns_median'] / o['ingest_ns_median']:.2f}× | "
                f"{o['first_index_ns_median'] / 1e6:,.1f} → {n['first_index_ns_median'] / 1e6:,.1f} | "
                f"{fmt_bytes(o['base_live_bytes'])} → {fmt_bytes(n['base_live_bytes'])} |"
            )
    return "\n".join(lines) + "\n"


def update_doc_section(name: str, md: str) -> None:
    doc = ROOT / "docs" / "performance.md"
    text = doc.read_text(encoding="utf-8")
    marker_start = DOC_START.replace("BENCH", f"BENCH {name}")
    marker_end = DOC_END.replace("BENCH", f"BENCH {name}")
    if marker_start in text and marker_end in text:
        head, rest = text.split(marker_start, 1)
        _, tail = rest.split(marker_end, 1)
        text = head + marker_start + "\n" + md + "\n" + marker_end + tail
    else:
        text += f"\n{marker_start}\n{md}\n{marker_end}\n"
    doc.write_text(text, encoding="utf-8", newline="\n")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("run", type=Path, nargs="+", help="the directory of the run, or those of all its parts")
    ap.add_argument("--update-docs", action="store_true", help="replace the generated section of docs/performance.md")
    ap.add_argument(
        "--compare",
        type=Path,
        default=None,
        help="earlier run with the same plans, seeds, harness flags and machine: before/after tables",
    )
    ap.add_argument("--section", default=None, help="docs section name to update (default: derived from the run)")
    ap.add_argument("--title", default=None, help="heading of a --compare report")
    ap.add_argument("--note", default=None, help="explanation sentence of a --compare report")
    args = ap.parse_args(argv)
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8")
    if args.compare:
        if len(args.run) > 1:
            ap.error("--compare takes one run")
        run = args.run[0]
        try:
            md = compare_markdown(
                args.compare,
                run,
                title=args.title or "Before/after the kernel optimization",
                note=args.note or KERNEL_NOTE,
            )
        except CompareRefused as exc:
            print("REFUSING TO COMPARE:\n  " + "\n  ".join(exc.args[0][:50]), file=sys.stderr)
            return 1
        (run / "compare.md").write_text(md, encoding="utf-8")
        print(md)
        if args.update_docs:
            update_doc_section(args.section or "compare", md)
        return 0
    manifest, docs, problems = load_parts(args.run)
    if problems:
        print(
            "REFUSING TO REPORT: incomplete or inconsistent inputs:\n  " + "\n  ".join(problems[:50]), file=sys.stderr
        )
        return 1
    a = analyze(manifest, docs)
    hyps = hypotheses(a)
    md = markdown(manifest, a, hyps)
    out = args.run[0] if len(args.run) == 1 else args.run[0].parent / f"{manifest['run_id']}-report"
    out.mkdir(exist_ok=True)
    (out / "report.md").write_text(md, encoding="utf-8")
    (out / "summary.json").write_text(json.dumps({"analysis": a, "hypotheses": hyps}, indent=2), encoding="utf-8")
    print(md)
    if args.update_docs:
        policy = manifest.get("policy", "conservative")
        default = manifest["profile"] + ("" if policy == "conservative" else f"-{policy}")
        update_doc_section(args.section or default, md)
    return 0


if __name__ == "__main__":
    sys.exit(main())
