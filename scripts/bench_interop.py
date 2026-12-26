#!/usr/bin/env python3
"""Benchmark of the conversions: Arrow tables against Python tuples, and rdflib graphs against text.

Every case is one task with several ways to do it. The data is made before anything is timed. First
each way runs once, untimed, and all must give the same: snapshots with one content digest, tables
with equal columns or graphs of rdflib with equal triples; another result aborts the run. Then
``--reps`` repetitions of each are timed with ``time.perf_counter_ns``, in an order that changes from
one repetition to the next, with the garbage collector off inside the timed calls.
``results.json`` and ``summary.md`` are written under ``build/bench/<run-id>/``.

Install ``pyarrow`` and ``rdflib`` next to the wheel to be measured:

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
import os
import platform
import random
import statistics
import sys
import time
from collections.abc import Callable, Iterator, Sequence
from dataclasses import dataclass
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]

#: The ways of all cases.
WAYS = (
    FROM_ARROW := "`from_arrow(table)`",
    FROM_ROWS := "`from_edges` with the rows of the table",
    FROM_TUPLES := "`from_edges` with a list of tuples",
    TO_ARROW := "`to_arrow(snapshot)`",
    TO_ROWS := "a table of the rows of `edges()`",
    FROM_RDFLIB := "`rdf.from_rdflib(graph)`",
    FROM_TEXT := "`rdf.parse` of the N-Triples that rdflib writes",
    TO_RDFLIB := "`rdf.to_rdflib(snapshot)`",
    TO_TEXT := "rdflib parsing `rdf.serialize(snapshot)`",
)


@dataclass
class Case:
    """A task: the ways to do it by name, and what of their results must be equal."""

    name: str
    ways: dict[str, Callable[[], Any]]
    result: Callable[[Any], object]


def edge_table(edges: int) -> Any:
    """Random distinct edges between a tenth as many nodes, with three attributes."""
    import pyarrow as pa

    rng = random.Random(444)
    nodes = max(edges // 10, 2)
    pairs = [divmod(i, nodes) for i in rng.sample(range(nodes * nodes), min(edges, nodes * nodes))]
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


def edge_cases(edges: int) -> Iterator[Case]:
    """The tasks with tables. Each is made when the one before is done, because a million rows as
    Python objects take hundreds of megabytes."""
    import chronograph as cg

    whole = edge_table(edges)
    plain = whole.select(["source", "target", "weight"])
    attributes = whole.column_names[3:]

    def rows(table: Any) -> list[tuple[Any, ...]]:
        columns = [table[name].to_pylist() for name in table.column_names]
        if table is plain:
            return list(zip(*columns, strict=True))
        return [(u, v, w, dict(zip(attributes, x, strict=True))) for u, v, w, *x in zip(*columns, strict=True)]

    def digest(snapshot: Any) -> object:
        return snapshot.content_digest()

    for name, table, multigraph in (
        ("edges in", plain, False),
        ("edges in, 3 attributes", whole, False),
        ("parallel edges in, 3 attributes", whole, True),
    ):
        tuples = rows(table)
        ways: dict[str, Callable[[], Any]] = {
            FROM_ARROW: lambda t=table, m=multigraph: cg.from_arrow(t, multigraph=m),
            FROM_ROWS: lambda t=table, m=multigraph: cg.from_edges(rows(t), multigraph=m),
            FROM_TUPLES: lambda t=tuples, m=multigraph: cg.from_edges(t, multigraph=m),
        }
        yield Case(name, ways, digest)
        del tuples, ways

    def table_of(edges: Sequence[tuple[Any, ...]], names: Sequence[str]) -> Any:
        import pyarrow as pa

        columns = {name: [e[i] for e in edges] for i, name in enumerate(["source", "target", "weight"])}
        columns.update((name, [e[3][name] for e in edges]) for name in names)
        return pa.table(columns)

    def content(table: Any) -> object:
        return [
            table[name].to_pylist()
            for name in ["source", "target", "weight", *attributes]
            if name in table.column_names
        ]

    for name, table, names in (("edges out", plain, []), ("edges out, 3 attributes", whole, attributes)):
        snapshot = cg.from_edges(rows(table))
        ways = {
            TO_ARROW: lambda s=snapshot: cg.to_arrow(s).edges,
            TO_ROWS: lambda s=snapshot, n=names: table_of(s.edges(data=bool(n)), n),
        }
        yield Case(name, ways, content)
        del snapshot, ways


def rdf_cases(triples: int) -> Iterator[Case]:
    """The tasks with graphs of rdflib."""
    import rdflib
    from chronograph import rdf

    rng = random.Random(444)
    people = [rdflib.URIRef(f"http://example.org/person/{i}") for i in range(max(triples // 10, 1))]
    predicates = [rdflib.URIRef(f"http://example.org/vocabulary/p{i}") for i in range(20)]
    graph = rdflib.Graph()
    while len(graph) < triples:
        kind = rng.randrange(10)
        value: Any = rng.choice(people)
        if kind == 0:
            value = rdflib.BNode()
            graph.add((value, predicates[0], rdflib.Literal(rng.randrange(1000))))
        elif kind < 3:
            value = rdflib.Literal(f"name {rng.randrange(triples)}", lang=rng.choice(["en", "fr"]))
        elif kind < 5:
            value = rdflib.Literal(rng.randrange(triples))
        graph.add((rng.choice(people), rng.choice(predicates), value))
    ways: dict[str, Callable[[], Any]] = {
        FROM_RDFLIB: lambda: rdf.from_rdflib(graph),
        FROM_TEXT: lambda: rdf.parse(graph.serialize(format="nt"), "nt"),
    }
    yield Case("triples in", ways, lambda s: s.content_digest())
    snapshot = rdf.from_rdflib(graph)
    ways = {
        TO_RDFLIB: lambda: rdf.to_rdflib(snapshot),
        TO_TEXT: lambda: rdflib.Graph().parse(data=rdf.serialize(snapshot, "nt"), format="nt"),
    }
    yield Case("triples out", ways, lambda g: rdf.from_rdflib(g).content_digest())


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
    """The times of every way, once all of them have given the same."""
    found = {name: case.result(way()) for name, way in case.ways.items()}
    first = next(iter(found))
    for name, result in found.items():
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
    parser.add_argument("--run-id", default=_dt.datetime.now().strftime("interop-%Y%m%d-%H%M%S"))
    args = parser.parse_args(argv)
    if args.reps < 1:
        parser.error("--reps must be at least 1")
    if args.edges < 0 or args.triples < 0 or args.edges + args.triples == 0:
        parser.error("--edges and --triples must not be negative, and not both 0")
    if Path(args.run_id).name != args.run_id or args.run_id in ("", ".", ".."):
        parser.error("--run-id must be a name without a path")
    chosen = [way for way in WAYS if args.only is None or args.only in way]
    if not chosen:
        parser.error(f"--only {args.only}: no way has this in its name")
    results = {}
    for case in itertools.chain(
        edge_cases(args.edges) if args.edges else [], rdf_cases(args.triples) if args.triples else []
    ):
        case.ways = {name: way for name, way in case.ways.items() if name in chosen}
        if case.ways:
            results[case.name] = measure(case, args.reps)
            print(summary({case.name: results[case.name]}).split("\n", 2)[2], end="", flush=True)
    if not results:
        parser.error(f"--only {args.only}: nothing of the chosen sizes is done that way")
    versions = {name: importlib.metadata.version(name) for name in ("chronograph-vg", "pyarrow", "rdflib")}
    machine = {"platform": platform.platform(), "processor": platform.processor(), "logical_processors": os.cpu_count()}
    document = {
        "edges": args.edges,
        "triples": args.triples,
        "reps": args.reps,
        "python": sys.version,
        "versions": versions,
        "machine": machine,
        "ns": results,
    }
    out = ROOT / "build" / "bench" / args.run_id
    out.mkdir(parents=True, exist_ok=True)
    (out / "results.json").write_text(json.dumps(document, indent=1) + "\n", encoding="utf-8")
    (out / "summary.md").write_text(summary(results), encoding="utf-8")
    print(f"written to {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
