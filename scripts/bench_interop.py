#!/usr/bin/env python3
"""Benchmark of the conversions: Arrow tables against Python tuples, and rdflib graphs against text.

Every case is one task with several ways to do it. The data is made before anything is timed. First
each way runs once, untimed, and all must give the same, as many rows or triples as there were:
snapshots with one content digest, Arrow tables that are equal, the names, types and order of their
columns included, or graphs of rdflib with one content digest, which leaves out only the labels of
blank nodes. Another result aborts the run. Then ``--reps`` repetitions of each are timed with
``time.perf_counter_ns``, in an order that changes from one repetition to the next, with the garbage
collector off inside the timed calls. ``results.json``, with the rows or triples of every case, and
``summary.md`` are written under ``build/bench/<run-id>/``.

Install ``pyarrow`` (for the tables) and ``rdflib`` next to the wheel to be measured. ``--only`` makes no
data and calls no function that the chosen ways do not need, so an older wheel can lack the others:

    python scripts/bench_interop.py --edges 1000000 --triples 200000 --reps 5
    python scripts/bench_interop.py --only from_edges --run-id before    # with the wheel of another commit
"""

from __future__ import annotations

import argparse
import datetime as _dt
import gc
import importlib.metadata
import itertools
import json
import math
import os
import platform
import random
import statistics
import sys
import time
from collections.abc import Callable, Iterator, Sequence, Set
from dataclasses import dataclass
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
import verify

ROOT = Path(__file__).resolve().parents[1]

#: The ways of the cases with tables, in and out, and of those with triples.
TABLES_IN = {
    FROM_ARROW := "`from_arrow(table)`",
    FROM_ROWS := "`from_edges` with the rows of the table",
    FROM_TUPLES := "`from_edges` with a list of tuples",
}
TABLES_OUT = {
    TO_ARROW := "`to_arrow(snapshot)`",
    TO_ROWS := "a table of the rows of `edges()`",
}
TRIPLES_IN = {
    FROM_RDFLIB := "`rdf.from_rdflib(graph)`",
    FROM_TEXT := "`rdf.parse` of the N-Triples that rdflib writes",
}
TRIPLES_OUT = {
    TO_RDFLIB := "`rdf.to_rdflib(snapshot)`",
    TO_TEXT := "rdflib parsing `rdf.serialize(snapshot)`",
}


@dataclass
class Case:
    """A task: how many rows or triples it converts, the ways to do it by name, what of their
    results must be equal (how many rows or triples these have, and their content), and how many of the
    triples have a blank node."""

    name: str
    size: int
    ways: dict[str, Callable[[], Any]]
    result: Callable[[Any], tuple[int, object]]
    blank: int | None = None


def edge_table(edges: int) -> Any:
    """Random distinct edges between a tenth as many nodes, or as many as they need, with three
    attributes."""
    import pyarrow as pa

    rng = random.Random(444)
    nodes = max(edges // 10, math.isqrt(edges - 1) + 1)
    pairs = [divmod(i, nodes) for i in rng.sample(range(nodes * nodes), edges)]
    names = [f"node-{i:07d}" for i in range(nodes)]
    return pa.table(
        {
            "source": [names[u] for u, _ in pairs],
            "target": [names[v] for _, v in pairs],
            "weight": [rng.randrange(1, 1000) for _ in pairs],
            "kind": rng.choices(["road", "rail", "ferry"], k=len(pairs)),
            "lanes": rng.choices([1, 2, 3, 4], k=len(pairs)),
            "km": [rng.random() * 100 for _ in pairs],
        }
    )


def picked(ways: dict[str, Callable[[], Any]], chosen: Set[str]) -> dict[str, Callable[[], Any]]:
    return {name: way for name, way in ways.items() if name in chosen}


def edge_cases(edges: int, chosen: Set[str]) -> Iterator[Case]:
    """The tasks with tables that have a way in ``chosen``. Each is made when the one before is done,
    because a million rows as Python objects take hundreds of megabytes."""
    if not edges or not chosen & (TABLES_IN | TABLES_OUT):
        return
    import chronograph as cg
    import pyarrow as pa

    whole = edge_table(edges)
    plain = whole.select(["source", "target", "weight"])
    attributes = whole.column_names[3:]

    def rows(table: Any) -> list[tuple[Any, ...]]:
        columns = [table[name].to_pylist() for name in table.column_names]
        if table is plain:
            return list(zip(*columns, strict=True))
        return [(u, v, w, dict(zip(attributes, x, strict=True))) for u, v, w, *x in zip(*columns, strict=True)]

    def imported(snapshot: Any) -> tuple[int, object]:
        count = snapshot.parallel_edge_count if snapshot.multigraph else snapshot.edge_count
        return count, snapshot.content_digest()

    inputs = (
        ("edges in", plain, False),
        ("edges in, 3 attributes", whole, False),
        ("parallel edges in, 3 attributes", whole, True),
    )
    for name, table, multigraph in inputs if chosen & TABLES_IN else ():
        tuples = rows(table) if FROM_TUPLES in chosen else []
        ways: dict[str, Callable[[], Any]] = {
            FROM_ARROW: lambda t=table, m=multigraph: cg.from_arrow(t, multigraph=m),
            FROM_ROWS: lambda t=table, m=multigraph: cg.from_edges(rows(t), multigraph=m),
            FROM_TUPLES: lambda t=tuples, m=multigraph: cg.from_edges(t, multigraph=m),
        }
        yield Case(name, table.num_rows, picked(ways, chosen), imported)
        del tuples, ways

    def table_of(edges: Sequence[tuple[Any, ...]], schema: Any) -> Any:
        columns = [[e[i] for e in edges] for i in range(3)]
        columns += [[e[3][name] for e in edges] for name in schema.names[3:]]
        return pa.table(columns, schema=schema)

    outputs = (("edges out", plain, []), ("edges out, 3 attributes", whole, sorted(attributes)))
    for name, table, names in outputs if chosen & TABLES_OUT else ():
        snapshot = cg.from_edges(rows(table))
        # What `to_arrow` promises: unsigned weights, and the attributes sorted by name.
        fields = [("source", pa.string()), ("target", pa.string()), ("weight", pa.uint64())]
        schema = pa.schema([*fields, *((name, table.schema.field(name).type) for name in names)])
        ways = {
            TO_ARROW: lambda s=snapshot: cg.to_arrow(s).edges,
            TO_ROWS: lambda s=snapshot, d=bool(names), schema=schema: table_of(s.edges(data=d), schema),
        }
        # Tables are equal if their schemas and all values are.
        yield Case(name, table.num_rows, picked(ways, chosen), lambda table: (table.num_rows, table))
        del snapshot, ways


def triple_graph(triples: int) -> Any:
    """An rdflib ``Graph`` of random triples. A tenth of the steps make a new blank node and two triples with it, its
    number and a link from a person; the others make one triple without any. So about two triples in eleven have a
    blank node."""
    import rdflib

    rng = random.Random(444)
    people = [rdflib.URIRef(f"http://example.org/person/{i}") for i in range(max(triples // 10, 1))]
    predicates = [rdflib.URIRef(f"http://example.org/vocabulary/p{i}") for i in range(20)]
    graph = rdflib.Graph()
    while len(graph) < triples:
        kind = rng.randrange(10)
        value: Any = rng.choice(people)
        if kind == 0 and len(graph) + 2 <= triples:
            value = rdflib.BNode()
            graph.add((value, predicates[0], rdflib.Literal(rng.randrange(1000))))
        elif kind < 3:
            value = rdflib.Literal(f"name {rng.randrange(triples)}", lang=rng.choice(["en", "fr"]))
        elif kind < 5:
            value = rdflib.Literal(rng.randrange(triples))
        graph.add((rng.choice(people), rng.choice(predicates), value))
    return graph


def rdf_cases(triples: int, chosen: Set[str]) -> Iterator[Case]:
    """The tasks with graphs of rdflib that have a way in ``chosen``."""
    if not triples or not chosen & (TRIPLES_IN | TRIPLES_OUT):
        return
    import rdflib
    from chronograph import rdf

    graph = triple_graph(triples)
    blank = sum(any(isinstance(term, rdflib.BNode) for term in triple) for triple in graph)

    def read(graph: Any) -> Any:
        return rdf.parse(graph.serialize(format="nt"), "nt")

    if chosen & TRIPLES_IN:
        ways: dict[str, Callable[[], Any]] = {
            FROM_RDFLIB: lambda: rdf.from_rdflib(graph),
            FROM_TEXT: lambda: read(graph),
        }
        chosen_ways = picked(ways, chosen)
        yield Case("triples in", len(graph), chosen_ways, lambda s: (s.parallel_edge_count, s.content_digest()), blank)
    if chosen & TRIPLES_OUT:
        snapshot = read(graph)
        ways = {
            TO_RDFLIB: lambda: rdf.to_rdflib(snapshot),
            TO_TEXT: lambda: rdflib.Graph().parse(data=rdf.serialize(snapshot, "nt"), format="nt"),
        }
        yield Case("triples out", len(graph), picked(ways, chosen), lambda g: (len(g), read(g).content_digest()), blank)


def timed(way: Callable[[], Any]) -> int:
    """The nanoseconds that a call takes, without the release of its result."""
    gc.collect()
    gc.disable()
    try:
        start = time.perf_counter_ns()
        result = way()
        end = time.perf_counter_ns()
    finally:
        gc.enable()
    del result
    return end - start


def measure(case: Case, reps: int) -> dict[str, list[int]]:
    """The times of every way, once all of them have given the same, of the size of the case."""
    found = {name: case.result(way()) for name, way in case.ways.items()}
    first = next(iter(found))
    for name, result in found.items():
        if result[0] != case.size:
            raise SystemExit(f"{case.name}: {name} gives {result[0]:,} rows or triples for {case.size:,}")
        if result != found[first]:
            raise SystemExit(f"{case.name}: {name} and {first} give different results")
    times: dict[str, list[int]] = {name: [] for name in case.ways}
    names = list(case.ways)
    for rep in range(reps):
        for name in names[rep % len(names) :] + names[: rep % len(names)]:
            times[name].append(timed(case.ways[name]))
    return times


def summary(results: dict[str, dict[str, list[int]]]) -> str:
    """The medians and ranges as a Markdown table, and how the first way of a case compares."""
    lines = ["| Task | Way | ms (range) | Compared with the first |", "|---|---|---:|---:|"]
    for case, times in results.items():
        first = statistics.median(next(iter(times.values())))
        for i, (name, ns) in enumerate(times.items()):
            median, low, high = (f"{x / 1e6:,.0f}" for x in (statistics.median(ns), min(ns), max(ns)))
            ratio = "" if i == 0 else f"{statistics.median(ns) / first:.1f}×"
            lines.append(f"| {case if i == 0 else ''} | {name} | {median} ({low}–{high}) | {ratio} |")
    return "\n".join(lines) + "\n"


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--edges", type=int, default=1_000_000, help="edges of the tables (0: none)")
    parser.add_argument("--triples", type=int, default=200_000, help="triples of the rdflib graph (0: none)")
    parser.add_argument("--reps", type=int, default=5)
    parser.add_argument("--only", help="only the ways whose names contain this text")
    parser.add_argument("--run-id", help="name of the directory (default: a new one with the time)")
    args = parser.parse_args(argv)
    started = _dt.datetime.now().strftime("interop-%Y%m%d-%H%M%S")
    if args.reps < 1:
        parser.error("--reps must be at least 1")
    if args.edges < 0 or args.triples < 0 or args.edges + args.triples == 0:
        parser.error("--edges and --triples must not be negative, and not both 0")
    if args.run_id is not None and (Path(args.run_id).name != args.run_id or args.run_id in ("", ".", "..")):
        parser.error("--run-id must be a name without a path")
    ways = TABLES_IN | TABLES_OUT | TRIPLES_IN | TRIPLES_OUT
    chosen = {way for way in ways if args.only is None or args.only in way}
    if not chosen:
        parser.error(f"--only {args.only}: no way has this in its name")
    results, sizes, blank = {}, {}, {}
    for case in itertools.chain(edge_cases(args.edges, chosen), rdf_cases(args.triples, chosen)):
        results[case.name], sizes[case.name] = measure(case, args.reps), case.size
        if case.blank is not None:
            blank[case.name] = case.blank
        print(summary({case.name: results[case.name]}).split("\n", 2)[2], end="", flush=True)
    if not results:
        parser.error(f"--only {args.only}: nothing of the chosen sizes is done that way")
    used = {"chronograph-vg": "chronograph", "pyarrow": "pyarrow", "rdflib": "rdflib"}
    versions = {name: importlib.metadata.version(name) for name, module in used.items() if sys.modules.get(module)}
    machine = {"platform": platform.platform(), "processor": platform.processor(), "logical_processors": os.cpu_count()}
    document = {
        "sizes": sizes,
        "triples_with_blank_nodes": blank,
        "reps": args.reps,
        "python": sys.version,
        "versions": versions,
        "machine": machine,
        "ns": results,
    }
    runs = ROOT / "build" / "bench"
    out = runs / args.run_id if args.run_id else verify.new_directory(runs, started)
    out.mkdir(parents=True, exist_ok=True)
    (out / "results.json").write_text(json.dumps(document, indent=1) + "\n", encoding="utf-8")
    (out / "summary.md").write_text(summary(results), encoding="utf-8")
    print(f"written to {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
