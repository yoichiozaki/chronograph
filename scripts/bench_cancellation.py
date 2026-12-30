#!/usr/bin/env python3
"""How soon native calls stop: every function of ``chronograph.algorithms`` and calls of the other
engines, on graphs that take them longer than the timeout.

Each call runs under ``chronograph.cancellation(timeout=...)`` on several kinds of graphs, from the
largest size down until it is done in time. A call that takes at most ``--alone`` seconds then runs
again with a limit at several parts of its own time, so that each part of its work is met. What
counts is how late the exception comes after the time is up. That time contains the release of what
was computed so far, and on a busy machine the waits for a processor. (With Ctrl+C, a call in the
main thread looks for signals every 50 ms, which comes on top.) ``results.json`` and ``summary.md``
are written under ``build/bench/<run-id>/``.

    python scripts/bench_cancellation.py                          # all functions
    python scripts/bench_cancellation.py --match flow --kinds directed
"""

from __future__ import annotations

import argparse
import datetime as _dt
import gc
import inspect
import json
import math
import platform
import random
import statistics
import sys
import time
from collections.abc import Callable, Iterator, Sequence
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import verify

ROOT = Path(__file__).resolve().parents[1]

KINDS = ("undirected", "directed", "acyclic", "path", "tree", "bipartite", "grid", "dense", "tournament")

QUADRATIC = frozenset(
    """adamic_adar_index adjacency_spectrum algebraic_connectivity christofides chromatic_number chromatic_polynomial
    clique_number common_neighbor_centrality communicability communicability_betweenness_centrality complement
    effective_graph_resistance estrada_index fiedler_vector floyd_warshall greedy_tsp jaccard_coefficient
    kamada_kawai_layout kemeny_constant laplacian_spectrum max_clique max_weight_clique maximum_independent_set
    minimum_cycle_basis minimum_vertex_cover minimum_weight_full_matching non_edges number_of_spanning_trees
    optimal_coloring preferential_attachment resistance_distance resource_allocation_index simrank_similarity
    spectral_layout spectral_ordering spring_layout stoer_wagner subgraph_centrality transitive_closure
    traveling_salesman_problem treewidth_min_fill_in cartesian_product lexicographic_product power strong_product
    tensor_product""".split()  # noqa: SIM905
)
"""Functions whose memory grows with the square of the nodes, or faster: only for smaller graphs."""

SHORT = 0.01
"""Seconds. A call that takes less cannot be late by more, so it is not measured at parts of its time."""

NO_GRAPH = frozenset({"linear_program", "linear_sum_assignment", "multicommodity_flow"})


@dataclass
class Measurement:
    """A call: ``seconds`` is its lateness if it was stopped, otherwise the time it took."""

    name: str
    graph: str
    nodes: int
    outcome: str
    seconds: float
    timeout: float


def make_graph(kind: str, nodes: int) -> Any:
    """A graph with random weights from 1 to 100."""
    import chronograph as cg
    from chronograph import generators as gen

    rng = random.Random(411)
    shapes: dict[str, Callable[[], Any]] = {
        "undirected": lambda: gen.gnm_random_graph(nodes, 4 * nodes, seed=1),
        "directed": lambda: gen.gnm_random_graph(nodes, 4 * nodes, seed=1, directed=True),
        "acyclic": lambda: gen.gnm_random_graph(nodes, 4 * nodes, seed=1, directed=True),
        "path": lambda: gen.path_graph(nodes),
        "tree": lambda: gen.random_labeled_tree(nodes, seed=1),
        "bipartite": lambda: gen.complete_bipartite_graph(min(nodes, 600), min(nodes, 600)),
        "grid": lambda: gen.grid_2d_graph(int(nodes**0.5), int(nodes**0.5)),
        "dense": lambda: gen.gnp_random_graph(min(nodes, 1_000), 0.5, seed=1),
        "tournament": lambda: gen.random_tournament(min(nodes, 1_000), seed=1),
    }
    shape = shapes[kind]()
    pairs: Any = ((u, v) for u, v, _ in shape.edges())
    if kind == "acyclic":
        pairs = sorted({(u, v) if int(u) < int(v) else (v, u) for u, v in pairs if u != v})
    edges = [(u, v, rng.randint(1, 100)) for u, v in pairs]
    return cg.from_edges(edges, directed=shape.directed, nodes=shape.nodes())


def arguments(snapshot: Any) -> dict[str, Any]:
    """Values for the parameters that the functions need, by their names."""
    nodes = snapshot.nodes()
    first, middle, last = nodes[0], nodes[len(nodes) // 2], nodes[-1]
    half, some = nodes[: len(nodes) // 2], nodes[:: max(1, len(nodes) // 20)]
    groups = [nodes[i : i + 10] for i in range(0, len(nodes), 10)]
    numbers = {v: float(i % 17) for i, v in enumerate(nodes)}
    matched: set[str] = set()
    matching = []
    for u, v, _ in snapshot.edges():
        if u != v and u not in matched and v not in matched:
            matched |= {u, v}
            matching.append((u, v))
    values: dict[str, Any] = dict.fromkeys(("node", "source", "u", "root", "x", "n"), first)
    values |= dict.fromkeys(("target", "sink", "v", "y"), last)
    values |= dict.fromkeys(("nodes", "S"), half)
    values |= dict.fromkeys(("sources", "centers", "seeds", "terminals"), some)
    values |= dict.fromkeys(("snapshot", "a", "b", "host"), snapshot)
    values |= dict.fromkeys(("communities", "partition"), groups)
    values |= dict.fromkeys(("values", "scores"), numbers)
    return values | {
        "z": [middle],
        "path": [first],
        "targets": nodes[::3],
        "coloring": {v: i for i, v in enumerate(nodes)},
        "labels": {v: i % 5 for i, v in enumerate(nodes[::3])},
        "mapping": {v: f"new {v}" for v in nodes},
        "matching": matching,
        "edges": [(u, v) for u, v, _ in snapshot.edges()][::2],
        "pairs": list(zip(half, reversed(nodes), strict=False)),
        "demand": {first: -3, last: 3},
        "subset_key": {0: half, 1: nodes[len(nodes) // 2 :]},
        "walk_length": 80,
        "k": 3,
        "start": 0,
        "end": 100,
    }


def algorithm_calls(snapshot: Any) -> Iterator[tuple[str, Callable[[], Any]]]:
    """A call of every function of the algorithm library that takes a graph."""
    from chronograph import algorithms, generators

    given = arguments(snapshot) | {"pattern": generators.cycle_graph(5)}
    for name in algorithms.__all__:
        function = getattr(algorithms, name)
        if not callable(function) or isinstance(function, type) or name in NO_GRAPH:
            continue
        needed = [p.name for p in inspect.signature(function).parameters.values() if p.default is p.empty]
        missing = [p for p in needed if p not in given]
        if missing:
            raise SystemExit(f"{name}: no values for {', '.join(missing)}: add them to arguments()")
        yield name, lambda function=function, needed=needed: function(**{p: given[p] for p in needed})


def other_calls(nodes: int) -> Iterator[tuple[str, Callable[[], Any]]]:
    """Calls of the other engines, each with much to do."""
    import chronograph as cg
    from chronograph import algorithms as alg
    from chronograph import generators, ontology, rdf, shacl, sparql

    graph = make_graph("directed", nodes)
    changed = graph.branch()
    for u, v, w in graph.edges()[::3]:
        changed.set_weight(u, v, 101 - w)
    later = changed.commit("other weights")
    clique = generators.complete_graph(260)
    links = generators.path_graph(max(nodes // 20, 50), directed=True)
    ex = "http://example.org/"
    sub, kind = "http://www.w3.org/2000/01/rdf-schema#subClassOf", "http://www.w3.org/1999/02/22-rdf-syntax-ns#type"
    chain = max(nodes // 20, 50)
    text = "".join(f"<{ex}C{i}> <{sub}> <{ex}C{i + 1}> .\n" for i in range(chain))
    text += "".join(f"<{ex}x{i}> <{kind}> <{ex}C{i % chain}> .\n" for i in range(nodes))
    data = rdf.parse(text, "ntriples")
    shapes = shacl.Shapes(
        f"""@prefix sh: <http://www.w3.org/ns/shacl#> .
        [] a sh:NodeShape ; sh:targetSubjectsOf <{kind}> ;
            sh:property [ sh:path (<{kind}> [ sh:zeroOrMorePath <{sub}> ]) ; sh:nodeKind sh:IRI ] ."""
    )
    rng = random.Random(9)
    rows = [([rng.randint(1, 99) for _ in range(150)], "<=", rng.randint(1_000, 9_999)) for _ in range(150)]
    reach = "reach(X, Y) :- edge(X, Y). reach(X, Z) :- reach(X, Y), edge(Y, Z)."
    limits = {"max_facts": 10**9, "max_work": 10**12}
    three = "SELECT (COUNT(*) AS ?n) WHERE { ?a ?p ?b . ?c ?q ?d . ?e ?r ?f }"
    ones = " UNWIND range(1, 10000) AS "
    yield "query: a cross product", lambda: cg.query(clique, "MATCH (a), (b), (c) RETURN count(*)")
    yield "query: many rows", lambda: cg.query(clique, "MATCH (a), (b), (c) RETURN a, b, c")
    yield "execute", lambda: cg.execute(cg.Graph(), f"{ones} i {ones} j CREATE (:N {{i: i, j: j}})")
    yield "standing_query", lambda: cg.standing_query(clique, "MATCH (a)--(b)--(c)--(d) RETURN count(*)")
    yield "sparql.query: a cross product", lambda: sparql.query(data, three)
    yield "sparql.query: many rows", lambda: sparql.query(data, "SELECT * WHERE { ?a ?p ?b . ?c ?q ?d }")
    yield "sparql.update", lambda: sparql.update(data.branch(), "INSERT { ?a ?q ?d } WHERE { ?a ?p ?b . ?c ?q ?d }")
    yield "datalog", lambda: cg.datalog(links, reach, **limits)
    yield "ontology.reasoner", lambda: ontology.reasoner(data, "rdfs", **limits)
    yield "shacl.validator", lambda: shacl.validator(data, shapes)
    yield "rdf.parse", lambda: [rdf.parse(text, "turtle") for _ in range(100)]
    yield "rdf.serialize", lambda: [rdf.serialize(data, "turtle") for _ in range(100)]
    yield "linear_program", lambda: alg.linear_program([1] * 150, rows, maximize=True, float_guidance=False)
    yield "diff", lambda: [cg.diff(graph, later) for _ in range(1_000)]
    yield "merge", lambda: [cg.merge(graph.branch().commit("ours"), later) for _ in range(1_000)]
    yield "sssp: at", lambda: [cg.sssp(graph, v, policy="dynamic").at(later) for v in graph.nodes()]
    yield "to_bytes", lambda: [cg.Snapshot.from_bytes(graph.to_bytes()) for _ in range(1_000)]
    yield "a generator", lambda: generators.gnp_random_graph(40_000, 0.5)
    yield "reading arguments", lambda: [cg.Graph().add_nodes(iter(str, "end")) for _ in range(1)]


def measure(call: Callable[[], Any], timeout: float) -> tuple[str, float]:
    """What became of a call, and its lateness or the time that it took."""
    import chronograph as cg

    begin = time.perf_counter()
    try:
        with cg.cancellation(timeout=timeout):
            result = call()
    except cg.ComputationTimeoutError:
        return "stopped", time.perf_counter() - begin - timeout
    except cg.ChronographError as e:
        return type(e).__name__, time.perf_counter() - begin
    seconds = time.perf_counter() - begin
    del result
    return "done", seconds


def run(
    kinds: Sequence[str],
    sizes: Sequence[int],
    timeouts: Sequence[float],
    match: str,
    parts: Sequence[float] = (),
    alone: float = 0.0,
) -> list[Measurement]:
    out = []
    in_time: set[str] = set()
    for kind in (*kinds, "other"):
        for nodes in sorted(sizes, reverse=True):
            snapshot = None if kind == "other" else make_graph(kind, nodes)
            calls = other_calls(nodes) if snapshot is None else algorithm_calls(snapshot)
            for name, call in calls:
                if match not in name or f"{kind} {name}" in in_time or (name in QUADRATIC and nodes > 5_000):
                    continue
                for timeout in (*timeouts, alone) if parts and alone > max(timeouts) else timeouts:
                    outcome, seconds = measure(call, timeout)
                    out.append(Measurement(name, kind, nodes, outcome, seconds, timeout))
                    if outcome != "stopped":
                        # Smaller graphs take it less time, or fail in the same way.
                        in_time.add(f"{kind} {name}")
                        break
                if outcome == "done" and seconds >= SHORT:
                    for limit in (part * seconds for part in parts):
                        out.append(Measurement(name, kind, nodes, *measure(call, limit), limit))
            del snapshot
            gc.collect()
            print(f"{kind}, {nodes:,} nodes: {len(out):,} calls so far", file=sys.stderr, flush=True)
    return out


def summary(results: Sequence[Measurement], config: dict[str, Any]) -> str:
    stopped = [m for m in results if m.outcome == "stopped"]
    worst: dict[str, Measurement] = {}
    for m in sorted(stopped, key=lambda m: m.seconds):
        worst[m.name] = m
    names = {m.name for m in results}
    lines = [f"# Cancellation: {config['run_id']}", ""]
    lines.append(f"Chronograph {config['version']}, CPython {config['python']}, {config['platform']}.")
    lines.append(f"{len(names)} functions; {len(stopped)} calls of {len(worst)} of them were stopped.")
    if stopped:
        late = sorted(m.seconds * 1000 for m in stopped)
        cuts = statistics.quantiles(late, n=100, method="inclusive") if len(late) > 1 else late * 99
        lines += ["", "| Milliseconds after the time was up | |", "|---|---:|"]
        lines += [f"| {label} | {value:.1f} |" for label, value in (("median", cuts[49]), ("95 %", cuts[94]))]
        lines += [f"| 99 % | {cuts[98]:.1f} |", f"| latest | {late[-1]:.1f} |"]
        lines += ["", "| Latest | Graph | Nodes | Milliseconds |", "|---|---|---:|---:|"]
        latest = sorted(worst.values(), key=lambda m: -m.seconds)[:15]
        lines += [f"| {m.name} | {m.graph} | {m.nodes:,} | {m.seconds * 1000:.1f} |" for m in latest]
    never = sorted(names - worst.keys())
    if never:
        lines += ["", f"Always done in time, or not made for these graphs ({len(never)}): {', '.join(never)}."]
    return "\n".join(lines) + "\n"


def size(text: str) -> int:
    """A number of nodes. A random graph with four edges per node needs nine of them."""
    nodes = int(text)
    if nodes < 9:
        raise argparse.ArgumentTypeError(f"must be at least 9, not {nodes}")
    return nodes


def seconds(text: str) -> float:
    """A timeout. The library refuses others, so every call would fail at once, and nothing would be measured."""
    timeout = float(text)
    if not 0 <= timeout < math.inf:
        raise argparse.ArgumentTypeError(f"must be finite and not negative, not {text}")
    return timeout


def part(text: str) -> float:
    """A part of the time that a call takes."""
    value = float(text)
    if not 0 < value < 1:
        raise argparse.ArgumentTypeError(f"must be between 0 and 1, not {text}")
    return value


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="How soon native calls stop when their time is up.")
    parser.add_argument("--kinds", nargs="*", choices=KINDS, default=KINDS, help="graphs for the algorithm library")
    parser.add_argument("--nodes", nargs="+", type=size, default=[100_000, 10_000, 1_000], metavar="N")
    parser.add_argument("--timeouts", nargs="+", type=seconds, default=[0.05, 0.2], metavar="SECONDS")
    parser.add_argument("--parts", nargs="*", type=part, default=[0.05, 0.1, 0.2, 0.4, 0.8], metavar="PART")
    parser.add_argument("--alone", type=seconds, default=2.0, metavar="SECONDS", help="longest call for --parts")
    parser.add_argument("--match", default="", metavar="TEXT", help="only calls whose name contains TEXT")
    parser.add_argument("--run-id", help="name of the directory (default: a new one with the time)")
    args = parser.parse_args(argv)
    started = _dt.datetime.now(_dt.UTC).strftime("cancellation-%Y%m%d-%H%M%S")

    import chronograph as cg

    config = {
        "version": cg.__version__,
        "python": platform.python_version(),
        "platform": platform.platform(),
        "nodes": args.nodes,
        "timeouts": args.timeouts,
        "parts": args.parts,
        "alone": args.alone,
    }
    results = run(args.kinds, args.nodes, args.timeouts, args.match, args.parts, args.alone)
    if not results:
        parser.error(f"no call has a name with {args.match!r}")
    runs = ROOT / "build" / "bench"
    folder = runs / args.run_id if args.run_id else verify.new_directory(runs, started)
    folder.mkdir(parents=True, exist_ok=True)
    config = {"run_id": folder.name, **config}
    text = summary(results, config)
    document = config | {"results": [asdict(m) for m in results]}
    (folder / "results.json").write_text(json.dumps(document, indent=1) + "\n", encoding="utf-8")
    (folder / "summary.md").write_text(text, encoding="utf-8")
    print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
