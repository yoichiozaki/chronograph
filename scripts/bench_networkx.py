#!/usr/bin/env python3
"""Benchmark of the NetworkX backend against NetworkX.

Random graphs with about 1,000, 10,000 and 100,000 edges, four edges for a node, with whole weights and the numbers
from 0 on as nodes. For every function and graph there are four times:

- NetworkX: the call with ``backend="networkx"``;
- the first call with ``backend="chronograph"``, for which the graph is converted;
- the next call, for which NetworkX has kept the conversion;
- the call for a version (``chronograph.Snapshot``) with the same edges, which needs none. The first function of any
  kind that reads a version lays out its adjacency, which stays with it; that is measured by itself.

Before anything is timed, the results of the backend are compared with those of NetworkX; another one aborts the
run. Each time is the median of ``--reps`` measurements with the garbage collector off, in turn with those of the
other ways. A call that takes less than 5 ms is repeated for that long and counts with its mean, so that neither the
clock nor a cold cache does. Iterators are read to their end. NetworkX is left out where it would take longer than
``--limit`` seconds, going by the graph before. ``results.json`` and ``summary.md`` are written to ``--out``.

    python scripts/bench_networkx.py
    python scripts/bench_networkx.py --edges 1000 --reps 3 --only pagerank
    python scripts/bench_networkx.py --every --edges 10000 --limit 2

``--every`` is for ``should_run``, which has to say no where NetworkX answers sooner than a graph is converted: it
calls every function that the backend offers with the arguments of the tests (``tests/python/_networkx_calls.py``)
and says from which call on a conversion has paid for itself. It needs a POSIX system for its time limit.

Install ``networkx`` and ``scipy``, which NetworkX uses for PageRank, next to the wheel that is measured.
"""

from __future__ import annotations

import argparse
import datetime as _dt
import gc
import io
import json
import math
import os
import platform
import random
import signal
import statistics
import sys
import time
import warnings
from collections.abc import Callable, Iterator, Mapping
from pathlib import Path
from typing import Any

import chronograph as cg
import networkx as nx

ROOT = Path(__file__).resolve().parents[1]

Call = Callable[[Any, Any], tuple[tuple[Any, ...], dict[str, Any]]]


def plain(G: Any, first: Any) -> tuple[tuple[Any, ...], dict[str, Any]]:
    return (), {}


def from_first(G: Any, first: Any) -> tuple[tuple[Any, ...], dict[str, Any]]:
    return (first,), {}


def pair(G: Any, first: Any) -> tuple[tuple[Any, ...], dict[str, Any]]:
    return (first, len(G) // 2), {}


def sample(G: Any, first: Any) -> tuple[tuple[Any, ...], dict[str, Any]]:
    return (), {"k": 100, "seed": 1}


#: The functions, the kind of their graph and what they are called with.
CASES: list[tuple[Callable[..., Any], str, Call]] = [
    (nx.connected_components, "undirected", plain),
    (nx.single_source_shortest_path_length, "undirected", from_first),
    (nx.single_source_dijkstra_path_length, "undirected", from_first),
    (nx.single_source_dijkstra_path, "undirected", from_first),
    (nx.dfs_preorder_nodes, "undirected", from_first),
    (nx.shortest_path_length, "undirected", pair),
    (nx.dijkstra_path_length, "undirected", pair),
    (nx.betweenness_centrality, "undirected", sample),
    (nx.closeness_centrality, "undirected", plain),
    (nx.pagerank, "undirected", plain),
    (nx.triangles, "undirected", plain),
    (nx.clustering, "undirected", plain),
    (nx.core_number, "undirected", plain),
    (nx.find_cliques, "undirected", plain),
    (nx.community.label_propagation_communities, "undirected", plain),
    (nx.minimum_spanning_edges, "undirected", lambda G, first: ((), {"data": False})),
    (nx.greedy_color, "undirected", plain),
    (nx.strongly_connected_components, "directed", plain),
    (nx.topological_sort, "acyclic", plain),
    (nx.dag_longest_path_length, "acyclic", plain),
    (nx.number_of_isolates, "undirected", plain),
]
#: How the calls with other arguments than a graph and a node are shown.
SHOWN = {
    "betweenness_centrality": "betweenness_centrality`, `k=100",
    "shortest_path_length": "shortest_path_length` of two nodes",
    "dijkstra_path_length": "dijkstra_path_length` of two nodes",
}
#: How long a short call is repeated, in nanoseconds.
ENOUGH = 5_000_000


def graph(kind: str, edges: int) -> Any:
    """A random graph with weights from 1 to 100."""
    rng = random.Random(edges)
    nodes = edges // 4
    G = nx.Graph() if kind == "undirected" else nx.DiGraph()
    G.add_nodes_from(range(nodes))
    while G.number_of_edges() < edges:
        u, v = rng.randrange(nodes), rng.randrange(nodes)
        if u == v:
            continue
        if kind == "acyclic":
            u, v = min(u, v), max(u, v)
        G.add_edge(u, v, weight=rng.randint(1, 100))
    return G


def consume(result: Any) -> Any:
    return list(result) if isinstance(result, Iterator) else result


def close(a: Any, b: Any) -> bool:
    """Whether two results are the same, floats up to rounding."""
    if isinstance(a, float) or isinstance(b, float):
        return math.isclose(a, b, rel_tol=1e-6, abs_tol=1e-9)
    if isinstance(a, Mapping):
        return a.keys() == b.keys() and all(close(value, b[key]) for key, value in a.items())
    return bool(a == b)


def same(name: str, a: Any, b: Any) -> bool:
    if name in ("find_cliques", "label_propagation_communities"):  # (Their order is that of sets.)
        return sorted(map(sorted, a)) == sorted(map(sorted, b))
    return close(a, b)


def timed(call: Callable[[], Any]) -> float:
    """The seconds of a call, the mean of several in a row if it is short."""
    gc.collect()
    gc.disable()
    try:
        begin = time.perf_counter_ns()
        consume(call())
        spent = time.perf_counter_ns() - begin
        count = min(ENOUGH // max(spent, 1), 10_000)
        if count > 1:
            begin = time.perf_counter_ns()
            for _ in range(count):
                consume(call())
            spent = (time.perf_counter_ns() - begin) / count
        return spent / 1e9
    finally:
        gc.enable()


def convert(G: Any, **options: Any) -> Any:
    return nx.utils.backends._load_backend("chronograph").convert_from_nx(G, **options)


def conversions(G: Any, reps: int) -> dict[str, float]:
    ways: dict[str, Callable[[], Any]] = {
        "edges": lambda: convert(G),
        "edges and weights": lambda: convert(G, edge_attrs={"weight": 1}),
        "a version, from its graph": lambda: cg.from_networkx(G, node_id=str),
    }
    found = {name: statistics.median(timed(way) for _ in range(reps)) for name, way in ways.items()}
    # is_empty does nothing else.
    data = cg.from_networkx(G, node_id=str).to_bytes()
    first = [cg.Snapshot.from_bytes(data) for _ in range(reps)]
    times = []
    for version in first:
        begin = time.perf_counter_ns()
        nx.is_empty(version)
        times.append((time.perf_counter_ns() - begin) / 1e9)
    return found | {"the adjacency of a version, once": statistics.median(times)}


def measure(function: Callable[..., Any], G: Any, version: Any, make: Call, reps: int, slow: bool) -> dict[str, float]:
    name = function.__name__
    args, kwargs = make(G, next(iter(G)))
    of_version = tuple(str(arg) for arg in args)

    def ours() -> Any:
        return function(G, *args, backend="chronograph", **kwargs)

    def theirs() -> Any:
        return function(G, *args, backend="networkx", **kwargs)

    def fresh() -> Any:
        G.__networkx_cache__.clear()
        return ours()

    ways: dict[str, Callable[[], Any]] = {
        "networkx": theirs,
        "first": fresh,
        "next": ours,
        "version": lambda: function(version, *of_version, **kwargs),
    }
    times: dict[str, list[float]] = {way: [] for way in ways}
    if slow:
        del ways["networkx"]
        ours()
    else:
        begin = time.perf_counter()
        expected = consume(theirs())
        spent = time.perf_counter() - begin
        if not same(name, consume(ours()), expected):
            raise SystemExit(f"{name} differs from NetworkX for {G}")
        if spent > 10:
            times["networkx"].append(spent)  # One is enough.
            del ways["networkx"]
    consume(ways["version"]())
    for i in range(reps):
        order = list(ways)
        for way in order[i % len(order) :] + order[: i % len(order)]:
            if way == "next":
                ours()
            times[way].append(timed(ways[way]))
    return {way: statistics.median(own) for way, own in times.items() if own}


def shown(seconds: float | None) -> str:
    if seconds is None:
        return "—"
    for unit, scale in (("s", 1.0), ("ms", 1e3), ("µs", 1e6)):
        if seconds * scale >= 1 or unit == "µs":
            value = seconds * scale
            return f"{value:.0f} {unit}" if value >= 100 else f"{value:.3g} {unit}"
    raise AssertionError


def fitting(kind: str, edges: int) -> Any:
    """A graph of a kind that hardly any random one is of."""
    if kind == "chordal":
        return nx.Graph((i, j) for i in range(edges // 4) for j in range(max(i - 4, 0), i))
    if kind == "euler":
        return nx.circulant_graph(edges // 4, [1, 2, 3, 4])
    return nx.tournament.random_tournament(int(math.sqrt(2 * edges)), seed=1)


def every(edges: int, limit: float) -> list[dict[str, Any]]:
    """The mean times of up to five calls of every offered function, for graphs of the kinds that it takes. A function
    that takes NetworkX longer than ``limit`` once is not measured further: it is worth any conversion."""
    sys.path.insert(0, str(ROOT / "tests" / "python"))
    import _networkx_calls as calls

    def stop(*_: Any) -> None:
        raise TimeoutError

    def within(call: Callable[[], Any]) -> float | None:
        """The time of a call; the limit if it takes longer, None if it fails."""
        signal.setitimer(signal.ITIMER_REAL, limit)
        try:
            begin = time.perf_counter()
            consume(call())
            spent = time.perf_counter() - begin
        except TimeoutError:
            return limit
        except Exception:
            return None
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0)
        return spent if spent * 1e9 > ENOUGH else timed(call)

    signal.signal(signal.SIGALRM, stop)
    warnings.simplefilter("ignore")
    rng = random.Random(edges)
    base = {kind: graph(kind, edges) for kind in ("undirected", "directed", "acyclic")}
    shapes = {kind: [fitting(kind, edges)] for kind in ("chordal", "euler", "tournament")}
    for kind in ("connected", "strong", "tree", "bipartite"):
        shapes[kind] = [calls.shaped(rng, base[own], kind, "whole") for own in ("undirected", "directed")]
    shapes |= {"acyclic": [base["acyclic"]], "simple": [base["undirected"], base["directed"]]}
    for G in {id(G): G for graphs in shapes.values() for G in graphs}.values():
        for i, own in enumerate(G.nodes.values()):
            own.update(kind="ab"[i % 2], value=i % 5, even=0, odd=0)
        nx.set_edge_attributes(G, 5, "capacity")

    def attempts(name: str) -> Iterator[tuple[Any, tuple[Any, ...], dict[str, Any]]]:
        """Graphs and arguments for a function, of which some may be wrong."""
        for shape in (*calls.SHAPES.get(name, ()), "simple", "acyclic"):
            for G in shapes[shape]:
                for args, kwargs in calls.CALLS[name](calls.Case(G, random.Random(name), "whole")):
                    # (An iterator serves one call only.)
                    if not any(isinstance(value, calls.Once) for value in (*args, *kwargs.values())):
                        yield G, args, kwargs

    rows = []
    for name in sorted(vars(nx.utils.backends._load_backend("chronograph"))):
        function = calls.public(name)
        times: list[dict[str, float]] = []
        for G, args, kwargs in attempts(name):

            def run(backend: str, fresh: bool = False, G: Any = G, args: Any = args, kwargs: Any = kwargs) -> Any:
                if fresh:
                    G.__networkx_cache__.clear()
                return function(G, *args, backend=backend, **kwargs)  # noqa: B023

            theirs = within(lambda run=run: run("networkx"))
            if theirs == limit:
                times = [{"networkx": limit}]
                break
            first = None if theirs is None else within(lambda run=run: run("chronograph", fresh=True))
            later = None if first is None else within(lambda run=run: run("chronograph"))
            if theirs is not None and first is not None and later is not None:
                times.append({"networkx": theirs, "first": first, "next": later})
            if len(times) == 5:
                break
        seconds = {way: statistics.fmean(own[way] for own in times) for way in times[0]} if times else {}
        rows.append({"function": name, "calls": len(times), "seconds": seconds})
        print(name, len(times), {way: shown(value) for way, value in seconds.items()}, flush=True)
    return rows


def every_summary(rows: list[dict[str, Any]]) -> str:
    """The functions by the number of calls after which the conversion of the graph has paid for itself."""

    def calls(row: dict[str, Any]) -> float:
        seconds = row["seconds"]
        if "first" not in seconds:
            return 1 if seconds else -1
        saved = seconds["networkx"] - seconds["next"]
        return max(1, math.ceil((seconds["first"] - seconds["next"]) / saved)) if saved > 0 else math.inf

    lines = [
        "| Function | Calls | NetworkX | First call | Next call | Pays from call |",
        "|---|---:|---:|---:|---:|---:|",
    ]
    for row in sorted(rows, key=calls, reverse=True):
        cells = [shown(row["seconds"].get(way)) for way in ("networkx", "first", "next")]
        cells.append({math.inf: "never", -1: "—"}.get(calls(row)) or f"{calls(row)}")
        lines.append(f"| `{row['function']}` | {row['calls']} | {' | '.join(cells)} |")
    return "\n".join(lines) + "\n"


def summary(results: dict[str, Any]) -> str:
    machine = results["machine"]
    lines = [
        f"Measured on {results['date']}: {machine['processor']}, {machine['cores']} threads, {machine['system']}, "
        f"CPython {machine['python']}, NetworkX {machine['networkx']}, Chronograph {machine['chronograph']}. "
        f"Medians of {results['reps']} measurements.",
        "",
        f"| Conversion | {' | '.join(f'{edges:,} edges' for edges in results['edges'])} |",
        f"|---|{'---:|' * len(results['edges'])}",
    ]
    first, *_ = results["conversions"].values()
    for way in first:
        cells = [shown(results["conversions"][str(edges)][way]) for edges in results["edges"]]
        lines.append(f"| {way} | {' | '.join(cells)} |")
    sizes = [f"{edges:,} edges" for edges in results["edges"]]
    lines += [
        "",
        "Each cell: NetworkX · the first call with the backend · the next one. The last column is the call for a "
        f"version with {sizes[-1]}.",
        "",
        f"| Function | {' | '.join(sizes)} | A version |",
        f"|---|{'---|' * len(sizes)}---|",
    ]
    rows: dict[str, list[dict[str, float]]] = {}
    for row in results["rows"]:
        rows.setdefault(row["function"], []).append(row["seconds"])
    for function, own in rows.items():
        name = SHOWN.get(function, function)
        cells = [" · ".join(shown(times.get(way)) for way in ("networkx", "first", "next")) for times in own]
        cells.append(shown(own[-1]["version"]))
        lines.append(f"| `{name}{'`' if name.count('`') % 2 == 0 else ''} | {' | '.join(cells)} |")
    return "\n".join(lines) + "\n"


def processor() -> str:
    with_name = Path("/proc/cpuinfo")
    if with_name.is_file():
        for line in with_name.read_text(encoding="utf-8").splitlines():
            if line.startswith("model name"):
                return line.partition(":")[2].strip()
    return platform.processor()


def main(arguments: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--edges", type=int, nargs="+", default=[1_000, 10_000, 100_000])
    parser.add_argument("--reps", type=int, default=5)
    parser.add_argument("--limit", type=float, default=60, help="seconds that a call of NetworkX may take")
    parser.add_argument("--only", nargs="+", help="names of functions")
    parser.add_argument("--every", action="store_true", help="every function that the backend offers, once")
    parser.add_argument("--out", type=Path, default=ROOT / "build" / "bench" / "networkx")
    options = parser.parse_args(arguments)
    if isinstance(sys.stdout, io.TextIOWrapper):
        sys.stdout.reconfigure(encoding="utf-8")
    nx.config.warnings_to_ignore.add("cache")
    options.out.mkdir(parents=True, exist_ok=True)
    if options.every:
        for edges in options.edges:
            text = every_summary(every(edges, options.limit))
            (options.out / f"every_{edges}.md").write_text(text, encoding="utf-8")
            print(text)
        return 0

    graphs = {
        (kind, edges): graph(kind, edges) for kind in ("undirected", "directed", "acyclic") for edges in options.edges
    }
    versions = {key: cg.from_networkx(G, node_id=str) for key, G in graphs.items()}
    gc.collect()
    gc.freeze()  # So that no later collection goes through all of these graphs.
    rows = []
    for function, kind, make in CASES:
        name = function.__name__
        if options.only and name not in options.only:
            continue
        before = 0.0
        for edges in options.edges:
            # Ten times the edges take NetworkX a hundred times as long at the worst.
            expected = before * (100 if name == "closeness_centrality" else 15)
            key = (kind, edges)
            seconds = measure(function, graphs[key], versions[key], make, options.reps, expected > options.limit)
            before = seconds.get("networkx", math.inf)
            rows.append({"function": name, "edges": edges, "seconds": seconds})
            print(name, edges, {way: shown(value) for way, value in seconds.items()}, flush=True)
    results = {
        "date": _dt.datetime.now(_dt.UTC).date().isoformat(),
        "reps": options.reps,
        "edges": options.edges,
        "machine": {
            "processor": processor(),
            "cores": os.cpu_count(),
            "system": platform.platform(terse=True),
            "python": platform.python_version(),
            "networkx": nx.__version__,
            "chronograph": cg.__version__,
        },
        "conversions": {str(m): conversions(graphs["undirected", m], options.reps) for m in options.edges},
        "rows": rows,
    }
    (options.out / "results.json").write_text(json.dumps(results, indent=1) + "\n", encoding="utf-8")
    (options.out / "summary.md").write_text(summary(results), encoding="utf-8")
    print(summary(results))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
