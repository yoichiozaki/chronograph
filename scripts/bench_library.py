#!/usr/bin/env python3
"""Benchmark of the algorithm library (``chronograph.algorithms``) against NetworkX.

Both libraries run on the same graphs: seeded graphs from ``chronograph.generators`` (weights
drawn from a seeded ``random.Random`` where a case needs them), converted with
``chronograph.to_networkx``. For every case each side first runs once untimed and the results
are compared: exactly, within a stated tolerance where the summation order differs, or, for
heuristics that legitimately differ (Louvain, topological orders), by validity and quality.
Structural results (orders, spanning forests, matchings, groups) must be feasible on the graph
before their weights or groups are compared. A mismatch aborts the run. Then ``--reps``
repetitions per side are timed with ``time.perf_counter_ns``, alternating which side runs first,
with the garbage collector disabled inside each timed call (as ``timeit`` does). The compressed
adjacency view the library builds on a snapshot's first call is built before timing; its one-time
cost is measured separately, on fresh snapshots.

The driver runs the cases in a child process with the default thread cap and, for chronograph
only, in a second child with ``CHRONOGRAPH_NUM_THREADS=1``; it checks that each child ran with its
number of threads, and both with the same build of the library in the same environment, that they
got identical chronograph results of the same cases on the same graphs, and that every time in the
report was measured, and writes ``results.json``, its SHA-256 sum and ``summary.md`` under
``build/bench/<run-id>/``; a run that measured nothing, or not the same on both sides, fails and
writes none of them. ``--report`` checks the same, and that nobody has changed the results since.
NetworkX runs its default code paths (``pagerank`` uses SciPy when
installed); install ``networkx`` (and ``scipy``) next to the wheel being measured.

    python scripts/bench_library.py --profile smoke
    python scripts/bench_library.py --profile standard --run-id library-standard
    python scripts/bench_library.py --report build/bench/library-standard   # re-render summary.md
"""

from __future__ import annotations

import argparse
import datetime as _dt
import functools
import gc
import hashlib
import io
import json
import math
import os
import platform
import random
import statistics
import subprocess
import sys
import time
from collections import Counter
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import verify

ROOT = Path(__file__).resolve().parents[1]

PROFILES: dict[str, dict[str, int]] = {
    # large: near-linear algorithms; heavy: all-pairs and cubic ones; matching: blossom (NetworkX
    # is cubic); grid: side of the planar grid.
    "smoke": {"large": 2_000, "heavy": 300, "matching": 60, "grid": 30, "reps": 3},
    "standard": {"large": 20_000, "heavy": 1_000, "matching": 200, "grid": 100, "reps": 5},
}


@dataclass
class Case:
    name: str
    graph: str
    ours: Callable[[], Any]
    theirs: Callable[[], Any]
    check: Callable[[Any, Any], str]
    parallel: bool = False


class Mismatch(AssertionError):
    pass


def finite_real(x: object) -> bool:
    return isinstance(x, int | float) and not isinstance(x, bool) and math.isfinite(x)


def max_abs_diff(a: dict[str, float], b: dict[str, float]) -> float:
    """Largest absolute difference between two score maps with the same keys. Every score on
    both sides must be a finite real number: none of the compared measures (PageRank,
    eigenvector, clustering, betweenness, closeness) can be NaN or infinite, so a non-finite
    value is a mismatch, whichever side and key order it appears in."""
    if a.keys() != b.keys():
        raise Mismatch(f"different keys: {len(a)} vs {len(b)}")
    for side, scores in (("chronograph", a), ("NetworkX", b)):
        bad = [k for k, x in scores.items() if not finite_real(x)]
        if bad:
            raise Mismatch(f"{side} returned {len(bad)} non-finite or non-numeric scores (first: {bad[0]!r})")
    return max((abs(a[k] - b[k]) for k in a), default=0.0)


def close(tol: float) -> Callable[[Any, Any], str]:
    if not math.isfinite(tol) or tol < 0:
        raise ValueError(f"tolerance must be finite and non-negative, not {tol!r}")

    def check(a: Any, b: Any) -> str:
        d = max_abs_diff(a, b)
        if d > tol:
            raise Mismatch(f"max |difference| {d:.3g} > {tol:g}")
        return f"max abs diff {d:.1e}"

    return check


def equal(a: Any, b: Any) -> str:
    if a != b:
        raise Mismatch("results differ")
    return "equal"


def same_groups(a: Iterable[Iterable[str]], b: Iterable[Iterable[str]]) -> str:
    """Equal collections of groups, multiplicities included (a group listed twice is a
    difference); no group may list a member twice. Groups may overlap (maximal cliques); for the
    partitions, equality with NetworkX's partition makes the result a partition too."""

    def groups(side: str, part: Iterable[Iterable[str]]) -> Counter[frozenset[str]]:
        out: Counter[frozenset[str]] = Counter()
        for group in part:
            members = list(group)
            if len(set(members)) != len(members):
                raise Mismatch(f"{side}: a group lists a member twice")
            out[frozenset(members)] += 1
        return out

    ca, cb = groups("chronograph", a), groups("NetworkX", b)
    if ca != cb:
        raise Mismatch(f"groups differ ({ca.total()} vs {cb.total()})")
    return f"equal ({ca.total()} groups)"


def topological_order(order: list[str], nodes: Iterable[str], edges: Iterable[tuple[str, str]]) -> str:
    """A permutation of the graph's nodes in which every edge points forward."""
    pos = {v: i for i, v in enumerate(order)}
    if len(pos) != len(order):
        raise Mismatch("not a topological order: a node appears twice")
    if pos.keys() != set(nodes):
        raise Mismatch("not a topological order: not a permutation of the nodes")
    if any(pos[u] >= pos[v] for u, v in edges):
        raise Mismatch("not a topological order: an edge points backwards")
    return "valid order (orders differ)"


def edge_weights(edges: Iterable[tuple[str, str, Any]]) -> dict[frozenset[str], Any]:
    """Weights of an undirected graph's edges, by endpoint pair."""
    return {frozenset((u, v)): w for u, v, w in edges}


def spanning_forest(
    result: Iterable[tuple[str, str, Any]], nodes: Iterable[str], edges: Iterable[tuple[str, str, Any]]
) -> Any:
    """Total weight of a spanning forest of the undirected graph (nodes, edges): every result edge
    is an edge of the graph with its weight, listed once, no edge closes a cycle, and the forest
    has one tree per connected component of the graph."""
    parent = {v: v for v in nodes}

    def find(x: str) -> str:
        while parent[x] != x:
            parent[x] = parent[parent[x]]
            x = parent[x]
        return x

    weights = edge_weights(edges)
    components = len(parent)
    for key in weights:
        roots = {find(v) for v in key}
        if len(roots) == 2:
            a, b = roots
            parent[a] = b
            components -= 1
    parent = {v: v for v in parent}
    total, seen = 0, set()
    for u, v, w in result:
        key = frozenset((u, v))
        if key not in weights or weights[key] != w:
            raise Mismatch(f"({u}, {v}, {w}) is not an edge of the graph with its weight")
        if key in seen or find(u) == find(v):
            raise Mismatch(f"({u}, {v}) closes a cycle: not a forest")
        seen.add(key)
        parent[find(u)] = find(v)
        total += w
    if len(seen) != len(parent) - components:
        raise Mismatch(f"{len(seen)} edges do not span the {components} components of {len(parent)} nodes")
    return total


def matching_total(pairs: Iterable[tuple[str, str]], weights: dict[frozenset[str], Any], side: str) -> Any:
    """Total weight of a matching: graph edges that share no endpoint."""
    total, matched = 0, set()
    for u, v in pairs:
        if u == v or frozenset((u, v)) not in weights:
            raise Mismatch(f"{side}: ({u}, {v}) is not an edge of the graph")
        if u in matched or v in matched:
            raise Mismatch(f"{side}: not a matching, a node is matched twice")
        matched |= {u, v}
        total += weights[frozenset((u, v))]
    return total


def digest(value: Any) -> str:
    return hashlib.sha256(repr(value).encode()).hexdigest()[:16]


def timed(fn: Callable[[], Any]) -> int:
    gc.collect()
    gc.disable()
    try:
        start = time.perf_counter_ns()
        result = fn()
        elapsed = time.perf_counter_ns() - start
    finally:
        gc.enable()
    del result
    return elapsed


def build_cases(sizes: dict[str, int], seed: int) -> tuple[list[Case], dict[str, dict[str, Any]]]:
    import chronograph as cg
    import networkx as nx
    from chronograph import algorithms as alg
    from chronograph import generators as gen

    rng = random.Random(seed)

    def weighted(s: cg.Snapshot, directed: bool) -> cg.Snapshot:
        edges = [(u, v, rng.randint(1, 100)) for u, v, _ in s.edges()]
        return cg.from_edges(edges, directed=directed, nodes=s.nodes())

    n, heavy = sizes["large"], sizes["heavy"]
    snaps: dict[str, cg.Snapshot] = {
        "ba": gen.barabasi_albert_graph(n, 4, seed=seed),
        "gnm-d": gen.gnm_random_graph(n, 4 * n, seed=seed, directed=True),
        "ba-small": gen.barabasi_albert_graph(heavy, 4, seed=seed),
        "grid": gen.grid_2d_graph(sizes["grid"], sizes["grid"]),
    }
    snaps["ba-w"] = weighted(snaps["ba"], directed=False)
    snaps["flow"] = weighted(snaps["gnm-d"], directed=True)
    snaps["dag"] = cg.from_edges(
        sorted({(u, v) if int(u) < int(v) else (v, u) for u, v, _ in snaps["gnm-d"].edges()}),
        directed=True,
        nodes=snaps["gnm-d"].nodes(),
    )
    snaps["ba-match"] = weighted(gen.barabasi_albert_graph(sizes["matching"], 3, seed=seed), directed=False)
    nxg = {key: cg.to_networkx(snap) for key, snap in snaps.items()}
    info = {
        key: {"n": snap.node_count, "m": snap.edge_count, "content": snap.content_digest()}
        for key, snap in snaps.items()
    }
    for snap in snaps.values():  # build every compressed adjacency view before timing
        alg.number_of_selfloops(snap)

    s, g = snaps, nxg
    sink = str(n - 1)

    def topo_check(a: list[str], b: list[str]) -> str:
        topological_order(b, g["dag"].nodes(), g["dag"].edges())
        return topological_order(a, g["dag"].nodes(), g["dag"].edges())

    def partitions(a: list[list[str]], b: list[set[str]]) -> str:
        for part in (a, b):
            if not nx.community.is_partition(g["ba"], part):
                raise Mismatch("not a partition")
        qa = nx.community.modularity(g["ba"], a, weight=None)
        qb = nx.community.modularity(g["ba"], b, weight=None)
        return f"modularity {qa:.4f} vs {qb:.4f}"

    def tree_weight(a: list[tuple[str, str, int]], b: Any) -> str:
        graph = g["ba-w"].nodes(), g["ba-w"].edges(data="weight")
        wa, wb = spanning_forest(a, *graph), spanning_forest(b.edges(data="weight"), *graph)
        if wa != wb:
            raise Mismatch(f"weight {wa} vs {wb}")
        return f"equal weight ({wa})"

    def matching_weight(a: list[tuple[str, str]], b: set[tuple[str, str]]) -> str:
        weights = edge_weights(g["ba-match"].edges(data="weight"))
        wa, wb = matching_total(a, weights, "chronograph"), matching_total(b, weights, "NetworkX")
        if wa != wb:
            raise Mismatch(f"weight {wa} vs {wb}")
        return f"equal weight ({wa})"

    cases = [
        Case(
            "BFS distances from one node",
            "ba",
            lambda: alg.single_source_shortest_path_length(s["ba"], "0", weighted=False),
            lambda: nx.single_source_shortest_path_length(g["ba"], "0"),
            equal,
        ),
        Case(
            "Dijkstra distances from one node",
            "ba-w",
            lambda: alg.single_source_shortest_path_length(s["ba-w"], "0"),
            lambda: nx.single_source_dijkstra_path_length(g["ba-w"], "0"),
            equal,
        ),
        Case(
            "connected components",
            "ba",
            lambda: alg.connected_components(s["ba"]),
            lambda: list(nx.connected_components(g["ba"])),
            same_groups,
        ),
        Case(
            "strongly connected components",
            "gnm-d",
            lambda: alg.strongly_connected_components(s["gnm-d"]),
            lambda: list(nx.strongly_connected_components(g["gnm-d"])),
            same_groups,
        ),
        Case(
            "topological sort",
            "dag",
            lambda: alg.topological_sort(s["dag"]),
            lambda: list(nx.topological_sort(g["dag"])),
            topo_check,
        ),
        Case(
            "PageRank (NetworkX semantics)",
            "gnm-d",
            lambda: alg.personalized_pagerank(s["gnm-d"]),
            lambda: nx.pagerank(g["gnm-d"]),
            close(1e-9),
        ),
        Case(
            "eigenvector centrality",
            "ba",
            lambda: alg.eigenvector_centrality(s["ba"]),
            lambda: nx.eigenvector_centrality(g["ba"]),
            close(1e-9),
        ),
        Case(
            "triangles per node",
            "ba",
            lambda: alg.triangles(s["ba"]),
            lambda: nx.triangles(g["ba"]),
            equal,
        ),
        Case(
            "clustering coefficients",
            "ba",
            lambda: alg.clustering(s["ba"]),
            lambda: nx.clustering(g["ba"]),
            close(1e-12),
        ),
        Case(
            "core numbers",
            "ba",
            lambda: alg.core_number(s["ba"]),
            lambda: nx.core_number(g["ba"]),
            equal,
        ),
        Case(
            "label propagation communities",
            "ba",
            lambda: alg.label_propagation_communities(s["ba"]),
            lambda: list(nx.community.label_propagation_communities(g["ba"])),
            same_groups,
        ),
        Case(
            "Louvain communities (seed 1)",
            "ba",
            lambda: alg.louvain_communities(s["ba"], seed=1),
            lambda: nx.community.louvain_communities(g["ba"], seed=1, weight=None),
            partitions,
        ),
        Case(
            "Weisfeiler-Lehman graph hash",
            "ba",
            lambda: alg.weisfeiler_lehman_graph_hash(s["ba"]),
            lambda: nx.weisfeiler_lehman_graph_hash(g["ba"]),
            equal,
        ),
        Case(
            "minimum spanning tree",
            "ba-w",
            lambda: alg.minimum_spanning_forest(s["ba-w"]),
            lambda: nx.minimum_spanning_tree(g["ba-w"]),
            tree_weight,
        ),
        Case(
            "maximum flow value",
            "flow",
            lambda: alg.maximum_flow_value(s["flow"], "0", sink),
            lambda: nx.maximum_flow_value(g["flow"], "0", sink, capacity="weight"),
            equal,
        ),
        Case(
            "planarity test",
            "grid",
            lambda: alg.is_planar(s["grid"]),
            lambda: nx.is_planar(g["grid"]),
            equal,
        ),
        Case(
            "betweenness centrality",
            "ba-small",
            lambda: alg.betweenness_centrality(s["ba-small"], weighted=False),
            lambda: nx.betweenness_centrality(g["ba-small"]),
            close(1e-12),
            parallel=True,
        ),
        Case(
            "closeness centrality",
            "ba-small",
            lambda: alg.closeness_centrality(s["ba-small"], weighted=False),
            lambda: nx.closeness_centrality(g["ba-small"]),
            close(1e-12),
            parallel=True,
        ),
        Case(
            "diameter",
            "ba-small",
            lambda: alg.diameter(s["ba-small"], weighted=False),
            lambda: nx.diameter(g["ba-small"]),
            equal,
        ),
        Case(
            "maximal cliques",
            "ba-small",
            lambda: alg.find_cliques(s["ba-small"]),
            lambda: list(nx.find_cliques(g["ba-small"])),
            same_groups,
        ),
        Case(
            "greedy modularity communities",
            "ba-small",
            lambda: alg.greedy_modularity_communities(s["ba-small"]),
            lambda: nx.community.greedy_modularity_communities(g["ba-small"]),
            same_groups,
        ),
        Case(
            "maximum weight matching",
            "ba-match",
            lambda: alg.max_weight_matching(s["ba-match"]),
            lambda: nx.max_weight_matching(g["ba-match"]),
            matching_weight,
        ),
    ]
    return cases, info


#: The graph whose adjacency view view_build() times.
VIEW_GRAPH = "ba"


def view_build(sizes: dict[str, int], seed: int, reps: int) -> dict[str, Any]:
    """First library call on fresh snapshots (builds the view) against later calls."""
    from chronograph import algorithms as alg
    from chronograph import generators as gen

    cold: list[int] = []
    warm: list[int] = []
    for _ in range(reps):
        snap = gen.barabasi_albert_graph(sizes["large"], 4, seed=seed)
        cold.append(timed(functools.partial(alg.number_of_selfloops, snap)))
        warm.append(timed(functools.partial(alg.number_of_selfloops, snap)))
    return {
        "graph": VIEW_GRAPH,
        "cold_ms": statistics.median(cold) / 1e6,
        "warm_ms": statistics.median(warm) / 1e6,
    }


def select(cases: list[Case], only: str | None) -> list[Case]:
    """The cases whose names contain one of the comma-separated substrings ``only``; all without it.
    Every substring must occur in a name: a misspelled one would measure less than was asked for."""
    if only is None:
        return cases
    keys = [key.strip() for key in only.split(",")]
    unmatched = [key for key in keys if not key or not any(key in case.name for case in cases)]
    if unmatched:
        names = "\n  ".join(case.name for case in cases)
        raise SystemExit(f"--only: no case has {' or '.join(map(repr, unmatched))} in its name. The cases:\n  {names}")
    return [case for case in cases if any(key in case.name for key in keys)]


def child(args: argparse.Namespace) -> int:
    sizes = PROFILES[args.profile]
    reps = args.reps or sizes["reps"]
    cases, info = build_cases(sizes, args.seed)
    cases = select(cases, args.only)
    rows = []
    for case in cases:
        ours = case.ours()
        record: dict[str, Any] = {
            "name": case.name,
            "graph": case.graph,
            "parallel": case.parallel,
            "digest": digest(ours),
        }
        if args.with_networkx:
            record["check"] = case.check(ours, case.theirs())
        del ours
        ours_ns: list[int] = []
        theirs_ns: list[int] = []
        for rep in range(reps):
            if args.with_networkx and rep % 2 == 1:
                theirs_ns.append(timed(case.theirs))
            ours_ns.append(timed(case.ours))
            if args.with_networkx and rep % 2 == 0:
                theirs_ns.append(timed(case.theirs))
        record["ours_ns"] = ours_ns
        if theirs_ns:
            record["theirs_ns"] = theirs_ns
        rows.append(record)
        print(f"[bench_library] {case.name}: {record.get('check', '')}", file=sys.stderr, flush=True)
    import chronograph
    import networkx

    native = Path(chronograph._native.__file__).read_bytes()
    env: dict[str, Any] = {
        "python": sys.version.split()[0],
        "chronograph": chronograph.__version__,
        "chronograph_path": chronograph.__file__,
        "chronograph_native": hashlib.sha256(native).hexdigest(),
        "networkx": networkx.__version__,
        "threads_var": os.environ.get("CHRONOGRAPH_NUM_THREADS"),
    }
    for module in ("numpy", "scipy"):
        try:
            env[module] = __import__(module).__version__
        except ImportError:
            env[module] = None
    doc = {
        "env": env,
        "profile": args.profile,
        "seed": args.seed,
        "reps": reps,
        "graphs": info,
        "selection": [case.name for case in cases],
        "cases": rows,
        "view_build": view_build(sizes, args.seed, reps),
    }
    Path(args.out).write_text(json.dumps(doc, indent=1), encoding="utf-8")
    return 0


def problems(default: dict[str, Any], single: dict[str, Any], meta: dict[str, Any] | None = None) -> list[str]:
    """Why the results of the two processes are not what the report says (nothing if they are). Each
    must have run with its number of threads and, as far as it recorded that, with the profile and the
    seed of ``meta``. Both must have the same environment and hold the same cases on the same graphs, at
    least one and each once, with every repetition of every side, and the times of the adjacency view of
    the same graph, and chronograph's results must not depend on the thread count."""
    found = []
    for process, doc, sides, threads in (
        ("the process with default threads", default, ("ours_ns", "theirs_ns"), None),
        ("the process with one thread", single, ("ours_ns",), "1"),
    ):
        if doc["env"]["threads_var"] != threads:
            found.append(f"{process} ran with CHRONOGRAPH_NUM_THREADS={doc['env']['threads_var']}, not {threads}")
        for key in ("profile", "seed"):
            if meta is not None and doc.get(key, meta[key]) != meta[key]:
                found.append(f"{process} ran with {key} {doc[key]}, not {meta[key]}")
        names, reps = [row["name"] for row in doc["cases"]], doc["reps"]
        if not names:
            found.append(f"{process} measured no case")
        if len(set(names)) != len(names):
            found.append(f"{process} measured a case twice: {names}")
        # Older runs did not record what they had selected.
        if names != doc.get("selection", names):
            found.append(f"{process} measured {names} of the selected {doc['selection']}")
        for name, graph in doc["graphs"].items():
            if not all(verify.whole(graph.get(size), 1) for size in ("n", "m")):
                found.append(f"{process} describes the graph {name} as {graph}")
        view = doc.get("view_build") or {}
        if view.get("graph") != VIEW_GRAPH or VIEW_GRAPH not in doc["graphs"]:
            found.append(f"{process} did not time the adjacency view of the graph {VIEW_GRAPH}: {view}")
        elif not all(finite_real(view.get(key)) and view[key] > 0 for key in ("cold_ms", "warm_ms")):
            found.append(f"{process} has no positive times of the adjacency view: {view}")
        for row in doc["cases"]:
            if row["graph"] not in doc["graphs"]:
                found.append(f"{row['name']}: {process} does not describe its graph {row['graph']}")
            for side in sides:
                times = row.get(side, [])
                if len(times) != reps or reps < 1 or not all(finite_real(t) and t > 0 for t in times):
                    found.append(f"{row['name']}: {side} of {process} is {times}, not {reps} positive times")
            if "theirs_ns" in sides and not row.get("check"):
                found.append(f"{row['name']}: not compared with NetworkX")
    here, there = ({**doc["env"], "threads_var": None} for doc in (default, single))
    other = sorted(key for key in here.keys() | there.keys() if here.get(key) != there.get(key))
    if other:
        found.append(f"the processes ran in different environments: {other}")
    graphs, others = ({row["name"]: row["graph"] for row in doc["cases"]} for doc in (default, single))
    moved = [name for name in graphs if others.get(name, graphs[name]) != graphs[name]]
    if moved:
        found.append(f"measured on different graphs: {moved}")
    many, one = ({row["name"]: row.get("digest") for row in doc["cases"]} for doc in (default, single))
    if many.keys() != one.keys():
        found.append(f"measured by one process only: {sorted(many.keys() ^ one.keys())}")
    differ = [name for name in many if name in one and (many[name] is None or many[name] != one[name])]
    if differ:
        found.append(f"results depend on the thread count: {differ}")
    if (default["reps"], default["graphs"]) != (single["reps"], single["graphs"]):
        found.append("the processes measured other graphs or numbers of repetitions")
    return found


def ms(values: list[int]) -> float:
    return statistics.median(values) / 1e6


def fmt(x: float) -> str:
    if x >= 100:
        return f"{x:,.0f}"
    if x >= 10:
        return f"{x:.1f}"
    return f"{x:.2f}"


def summary(doc: dict[str, Any]) -> str:
    """The Markdown report of a run, from its saved ``results.json``."""
    meta, default, single = doc["meta"], doc["default"], doc["single"]
    env, machine = default["env"], meta["machine"]
    commit = (meta["commit"] or "unknown")[:7] + ("+dirty" if str(meta["commit"]).endswith("+dirty") else "")
    lines = [
        f"### Run `{meta['run_id']}` — profile `{meta['profile']}`, commit `{commit}`",
        "",
        f"{machine['platform']}, {machine['processor']}, {machine['threads']} hardware threads; CPython "
        f"{env['python']}, chronograph {env['chronograph']}, NetworkX {env['networkx']} (NumPy {env['numpy']}, "
        f"SciPy {env['scipy']}); seed {meta['seed']}; median of {default['reps']} repetitions per side in one "
        "process, sides alternating, garbage collector off inside timed calls; the 1-thread column is a separate "
        "process with `CHRONOGRAPH_NUM_THREADS=1` (identical results).",
        "",
        "| algorithm | graph (n, m) | chronograph ms | 1 thread ms | NetworkX ms | NetworkX / chronograph | check |",
        "|---|---|---:|---:|---:|---:|---|",
    ]
    singles = {row["name"]: row for row in single["cases"]}
    for row in default["cases"]:
        g = default["graphs"][row["graph"]]
        ours = ms(row["ours_ns"])
        one = ms(singles[row["name"]]["ours_ns"])
        theirs = ms(row["theirs_ns"])
        speed = f"{theirs / ours:,.1f}×"
        if row["parallel"]:
            speed += f" ({theirs / one:,.1f}× on 1 thread)"
        lines.append(
            f"| {row['name']} | `{row['graph']}` ({g['n']:,}, {g['m']:,}) | {fmt(ours)} | {fmt(one)} | "
            f"{fmt(theirs)} | {speed} | {row['check']} |"
        )
    vb = default["view_build"]
    g = default["graphs"][vb["graph"]]
    lines += [
        "",
        f"One-time compressed adjacency view on `{vb['graph']}` ({g['n']:,} nodes, {g['m']:,} edges): first library "
        f"call on a fresh snapshot {fmt(vb['cold_ms'])} ms, later calls {fmt(vb['warm_ms'])} ms (median).",
    ]
    return "\n".join(lines) + "\n"


def driver(args: argparse.Namespace) -> int:
    runs, name = ROOT / "build" / "bench", f"library-{args.profile}-{_dt.datetime.now(_dt.UTC):%Y%m%dT%H%M%SZ}"
    out = runs / args.run_id if args.run_id else verify.new_directory(runs, name)
    out.mkdir(parents=True, exist_ok=True)
    run_id = args.run_id or out.name
    docs = {}
    for label, threads, with_nx in (("default", None, True), ("single", "1", False)):
        env = dict(os.environ)
        env.pop("CHRONOGRAPH_NUM_THREADS", None)
        if threads is not None:
            env["CHRONOGRAPH_NUM_THREADS"] = threads
        path = out / f"{label}.json"
        argv = [sys.executable, __file__, "--child", "--profile", args.profile, "--seed", str(args.seed), "--out", path]
        if args.reps:
            argv += ["--reps", str(args.reps)]
        if args.only is not None:
            argv += ["--only", args.only]
        if with_nx:
            argv.append("--with-networkx")
        print(f"[bench_library] {label} threads: {' '.join(map(str, argv))}", file=sys.stderr, flush=True)
        if subprocess.run([str(a) for a in argv], env=env, check=False).returncode != 0:
            print(f"[bench_library] the {label}-thread run failed", file=sys.stderr)
            return 1
        docs[label] = json.loads(path.read_text(encoding="utf-8"))
    meta = {
        "run_id": run_id,
        "argv": sys.argv,
        "profile": args.profile,
        "seed": args.seed,
        "commit": git_commit(),
        "date": _dt.datetime.now(_dt.UTC).isoformat(timespec="seconds"),
        "machine": {
            "platform": platform.platform(),
            "processor": platform.processor() or platform.machine(),
            "threads": os.cpu_count(),
        },
        "identical_across_threads": True,
        "sums": verify.SUMS,
    }
    doc = {"meta": meta, **docs}
    if refused(problems(**docs, meta=meta)):
        return 1
    (out / "results.json").write_text(json.dumps(doc, indent=1), encoding="utf-8")
    verify.write_sums(out, [out / "results.json"])
    return report(out)


def refused(found: list[str]) -> bool:
    """Whether there are reasons not to report the results of a run; prints them."""
    for problem in found:
        print(f"[bench_library] {problem}", file=sys.stderr)
    return bool(found)


def report(out: Path) -> int:
    results = out / "results.json"
    doc = json.loads(results.read_text(encoding="utf-8"))
    changed = verify.sum_problems(out, [results], doc["meta"].get("sums"))
    for process in () if (out / verify.SUMS).is_file() else ("default", "single"):
        # An older run has no digest, but what each process wrote is still in a file of its own.
        file = out / f"{process}.json"
        if file.is_file() and json.loads(file.read_text(encoding="utf-8")) != doc[process]:
            changed.append(f"results.json does not have the results of {file.name}")
    if refused(changed + problems(doc["default"], doc["single"], doc["meta"])):
        return 1
    text = summary(doc)
    (out / "summary.md").write_text(text, encoding="utf-8")
    if isinstance(sys.stdout, io.TextIOWrapper):
        sys.stdout.reconfigure(encoding="utf-8")
    print(text)
    print(f"[bench_library] wrote {out / 'summary.md'}", file=sys.stderr)
    return 0


def git_commit() -> str | None:
    try:
        head = subprocess.run(["git", "rev-parse", "HEAD"], cwd=ROOT, capture_output=True, text=True, check=True)
        dirty = subprocess.run(["git", "status", "--porcelain"], cwd=ROOT, capture_output=True, text=True, check=True)
    except (OSError, subprocess.CalledProcessError):
        return None
    return head.stdout.strip() + ("+dirty" if dirty.stdout.strip() else "")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--profile", choices=sorted(PROFILES), default="smoke")
    ap.add_argument("--reps", type=int, help="timed repetitions per side, at least 1 (default: the profile's)")
    ap.add_argument("--seed", type=int, default=20261221)
    ap.add_argument("--run-id")
    ap.add_argument("--only", help="comma-separated substrings of case names to run")
    ap.add_argument("--report", type=Path, help="regenerate summary.md of an existing run directory")
    ap.add_argument("--child", action="store_true", help=argparse.SUPPRESS)
    ap.add_argument("--with-networkx", action="store_true", help=argparse.SUPPRESS)
    ap.add_argument("--out", help=argparse.SUPPRESS)
    args = ap.parse_args(argv)
    if args.reps is not None and args.reps < 1:
        ap.error(f"--reps must be at least 1, not {args.reps}")
    if args.report is not None:
        return report(args.report)
    try:
        return child(args) if args.child else driver(args)
    except Mismatch as exc:
        print(f"[bench_library] MISMATCH: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
