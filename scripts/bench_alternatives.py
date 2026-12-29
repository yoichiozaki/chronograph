#!/usr/bin/env python3
"""Chronograph beside other tools: the same jobs done with each of them, for docs/alternatives.md.

A job has one way for each tool, written as somebody would write it who knows the tool: with arrays where the
tool takes them, with its own dynamic algorithms where it has some, and with edits that are taken back where
that is faster than a copy. A way runs in a process of its own. It makes its graph first, and only the job
itself is timed. The answers of all ways of a job must agree, or the run fails, and Chronograph must not get
a merge wrong. What the table shows is the
median of ``--runs`` processes, of which each gives the median over the parts of its job (scenarios, versions).
``results.json`` and ``tables.md`` go to ``build/bench/<run-id>/``.

    uv pip install -r requirements-alternatives.txt               # next to the wheel to be measured
    python scripts/bench_alternatives.py --size small             # do all of them still agree? (a minute)
    python scripts/bench_alternatives.py --runs 5                 # half an hour
    python scripts/bench_alternatives.py --update-docs build/bench/<run-id>

Tools that are not installed are left out, unless ``--require`` is given. Chronograph itself never is.
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import datetime
import functools
import gc
import importlib
import importlib.metadata
import importlib.util
import itertools
import json
import math
import os
import pickle
import platform
import random
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from collections import defaultdict
from collections.abc import Callable, Iterator
from dataclasses import dataclass
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
DOC = ROOT / "docs" / "alternatives.md"
CHRONOGRAPH = "chronograph-vg"

Arc = tuple[int, int]
Edit = tuple[str, int, int, int]
"""``("add", u, v, weight)``, ``("set", u, v, weight)`` or ``("remove", u, v, 0)``."""
Measures = dict[str, float | str | None]
Result = tuple[object, Measures]


@dataclass(frozen=True)
class Size:
    nodes: int
    arcs: int
    scenarios: int
    events: int
    versions: int
    people: int
    changes: int


SIZES = {
    "small": Size(nodes=300, arcs=1_500, scenarios=6, events=80, versions=6, people=80, changes=4),
    "full": Size(nodes=20_000, arcs=120_000, scenarios=50, events=2_000, versions=50, people=2_000, changes=20),
}


@dataclass(frozen=True)
class Way:
    job: str
    label: str
    needs: tuple[str, ...]
    run: Callable[[Size], Result]


WAYS: list[Way] = []
#: The jobs with their titles, in the order of the page.
JOBS = {
    "scenarios": "Scenarios with ten changes each: which distances change?",
    "stream": "A stream of changes: a distance after each",
    "versions": "Versions that are all kept, and what each has changed",
    "merges": "Merges of two branches",
    "shared": "Versions on disk",
    "networkx": "Calls of a program for NetworkX",
    "rdf": "Reading, querying and writing RDF",
    "answers": "A query whose answer is wanted after every change",
    "patterns": "The same question to a property graph",
    "reasoning": "Entailments (OWL 2 RL) after a change that takes something away",
    "validation": "Validation with SHACL after a change",
    "branches": "Branches of a knowledge graph: ten updates each, a query, and the merge",
    "stop": "A computation that takes too long",
    "static": "One graph that does not change",
}


def way(job: str, label: str, *needs: str) -> Callable[[Callable[[Size], Result]], Callable[[Size], Result]]:
    assert job in JOBS

    def add(run: Callable[[Size], Result]) -> Callable[[Size], Result]:
        WAYS.append(Way(job, label, needs, run))
        return run

    return add


class Clock:
    """The times of the parts of a job, in seconds."""

    def __init__(self) -> None:
        self.times: defaultdict[str, list[float]] = defaultdict(list)

    @contextlib.contextmanager
    def __call__(self, what: str) -> Iterator[None]:
        start = time.perf_counter()
        yield
        self.times[what].append(time.perf_counter() - start)

    def milliseconds(self) -> Measures:
        return {f"{what}, ms": statistics.median(times) * 1e3 for what, times in self.times.items()}


def resident() -> float:
    """Bytes of memory that the process has now."""
    gc.collect()
    if sys.platform == "linux":
        return int(Path("/proc/self/statm").read_text().split()[1]) * os.sysconf("SC_PAGE_SIZE")
    import psutil

    return float(psutil.Process().memory_info().rss)


# --- the road network of the first jobs ---------------------------------------------------------------


@functools.cache
def network(size: Size) -> dict[Arc, int]:
    """Random arcs with weights of 1 to 999, in which every node can be reached from every other one."""
    rng = random.Random(7)
    order = list(range(size.nodes))
    rng.shuffle(order)
    arcs = {(a, b): rng.randrange(1, 1000) for a, b in zip(order, order[1:] + order[:1], strict=True)}
    while len(arcs) < size.arcs:
        a, b = rng.randrange(size.nodes), rng.randrange(size.nodes)
        if a != b:
            arcs.setdefault((a, b), rng.randrange(1, 1000))
    return arcs


def random_edit(rng: random.Random, arcs: dict[Arc, int], keys: list[Arc], nodes: int) -> Edit:
    """A road that is new, closed, slower or faster."""
    kind = rng.choice(("add", "remove", "slower", "faster"))
    while True:
        if kind == "add":
            a, b = rng.randrange(nodes), rng.randrange(nodes)
            if a != b and (a, b) not in arcs:
                return "add", a, b, rng.randrange(1, 1000)
        elif (arc := rng.choice(keys)) in arcs:
            w = arcs[arc]
            weight = {"remove": 0, "slower": w + rng.randrange(1, 1000), "faster": rng.randrange(1, w + 1)}[kind]
            return ("remove" if kind == "remove" else "set"), *arc, weight


@functools.cache
def scenarios(size: Size, count: int) -> list[list[Edit]]:
    """Lists of ten edits of different arcs, each for the same network."""
    rng, arcs = random.Random(11), network(size)
    keys, out = list(arcs), []
    for _ in range(count):
        edits: dict[Arc, Edit] = {}
        while len(edits) < 10:
            edit = random_edit(rng, arcs, keys, size.nodes)
            edits.setdefault((edit[1], edit[2]), edit)
        out.append([*edits.values()])
    return out


@functools.cache
def events(size: Size) -> list[Edit]:
    """Edits that follow each other."""
    rng, arcs = random.Random(13), dict(network(size))
    keys, out = list(arcs), []
    for _ in range(size.events):
        edit = random_edit(rng, arcs, keys, size.nodes)
        kind, u, v, w = edit
        if kind == "remove":
            del arcs[u, v]
        else:
            arcs[u, v] = w
            keys += [(u, v)] if kind == "add" else []
        out.append(edit)
    return out


def edges(size: Size) -> list[tuple[int, int, int]]:
    return [(u, v, w) for (u, v), w in network(size).items()]


def name(i: int) -> str:
    return f"n{i}"


def chronograph_network(size: Size) -> Any:
    import chronograph as cg

    g = cg.Graph(directed=True)
    g.add_nodes(map(name, range(size.nodes)))
    g.add_edges((name(u), name(v), w) for u, v, w in edges(size))
    return g.commit("network")


def edit_chronograph(work: Any, edits: list[Edit]) -> None:
    for kind, u, v, w in edits:
        if kind == "add":
            work.add_edge(name(u), name(v), w)
        elif kind == "remove":
            work.remove_edge(name(u), name(v))
        else:
            work.set_weight(name(u), name(v), w)


def networkx_network(size: Size) -> Any:
    import networkx as nx

    g = nx.DiGraph()
    g.add_nodes_from(range(size.nodes))
    g.add_weighted_edges_from(edges(size))
    return g


def edit_networkx(g: Any, edits: list[Edit]) -> list[Edit]:
    """Does the edits and returns those that take them back."""
    undo: list[Edit] = []
    for kind, u, v, w in edits:
        if kind == "add":
            undo.append(("remove", u, v, 0))
        else:
            undo.append(("add" if kind == "remove" else "set", u, v, g[u][v]["weight"]))
        if kind == "remove":
            g.remove_edge(u, v)
        else:
            g.add_edge(u, v, weight=w)
    return undo[::-1]


def rustworkx_network(size: Size) -> Any:
    import rustworkx as rx

    g = rx.PyDiGraph(multigraph=False)
    g.add_nodes_from(range(size.nodes))
    g.add_edges_from(edges(size))
    return g


def edit_rustworkx(g: Any, edits: list[Edit]) -> None:
    for kind, u, v, w in edits:
        if kind == "add":
            g.add_edge(u, v, w)
        elif kind == "remove":
            g.remove_edge(u, v)
        else:
            g.update_edge(u, v, w)


def igraph_network(size: Size) -> Any:
    import igraph as ig

    g = ig.Graph(size.nodes, list(network(size)), directed=True)
    g.es["weight"] = list(network(size).values())
    return g


def edit_igraph(g: Any, edits: list[Edit]) -> None:
    gone = []
    for kind, u, v, w in edits:
        if kind == "add":
            g.add_edge(u, v, weight=w)
        elif kind == "remove":
            gone.append((u, v))
        else:
            g.es[g.get_eid(u, v)]["weight"] = w
    g.delete_edges(gone)


def networkit_network(size: Size) -> Any:
    import networkit as nk

    g = nk.Graph(size.nodes, weighted=True, directed=True)
    for u, v, w in edges(size):
        g.addEdge(u, v, w)
    return g


def edit_networkit(g: Any, edits: list[Edit]) -> None:
    for kind, u, v, w in edits:
        if kind == "add":
            g.addEdge(u, v, w)
        elif kind == "remove":
            g.removeEdge(u, v)
        else:
            g.setWeight(u, v, w)


def update_networkit(g: Any, index: Any, edits: list[Edit]) -> list[Edit]:
    """The edits in the graph and in its dynamic algorithm, one after the other. Returns those that take them
    back."""
    from networkit.dynamics import GraphEvent

    undo: list[Edit] = []
    for kind, u, v, w in edits:
        if kind == "add":
            g.addEdge(u, v, w)
            event = GraphEvent(GraphEvent.EDGE_ADDITION, u, v, w)
            undo.append(("remove", u, v, 0))
        else:
            before = g.weight(u, v)
            undo.append(("add" if kind == "remove" else "set", u, v, int(before)))
            if kind == "remove":
                g.removeEdge(u, v)
                event = GraphEvent(GraphEvent.EDGE_REMOVAL, u, v, before)
            else:
                g.setWeight(u, v, w)
                event = GraphEvent(GraphEvent.EDGE_WEIGHT_UPDATE, u, v, w)
        index.update(event)
    return undo[::-1]


def changed(before: Any, after: Any) -> dict[int, float]:
    """The new values where two arrays of distances differ."""
    import numpy as np

    where = np.flatnonzero(before != after)
    return dict(zip(where.tolist(), after[where].tolist(), strict=True))


def distances(found: dict[int, float]) -> dict[str, int | None]:
    """The answer in one form: a node that cannot be reached has the distance None."""
    return {str(node): int(d) if d < 1e300 else None for node, d in sorted(found.items())}


# --- scenarios ----------------------------------------------------------------------------------------


@way("scenarios", "**Chronograph**: an index that moves to a branch", CHRONOGRAPH)
def _(size: Size) -> Result:
    import chronograph as cg

    base, clock, out = chronograph_network(size), Clock(), []
    index = cg.sssp(base, name(0), policy="dynamic")
    for edits in scenarios(size, size.scenarios):
        with clock("a scenario"):
            work = base.branch()
            edit_chronograph(work, edits)
            differences = index.diff(index.at(work.commit()))
        found = {int(node[1:]): math.inf if after is None else after for node, (_, after) in differences.items()}
        out.append(distances(found))
    return out, clock.milliseconds()


@way("scenarios", "NetworKit: dynamic Dijkstra, edits and then their inverses", "networkit", "numpy")
def _(size: Size) -> Result:
    import networkit as nk
    import numpy as np

    g, clock, out = networkit_network(size), Clock(), []
    index = nk.distance.DynDijkstra(g, 0)
    index.run()
    before = np.array(index.getDistances(asarray=True))
    for edits in scenarios(size, size.scenarios):
        with clock("a scenario"):
            undo = update_networkit(g, index, edits)
            found = changed(before, np.asarray(index.getDistances(asarray=True)))
            update_networkit(g, index, undo)
        out.append(distances(found))
    return out, clock.milliseconds()


@way("scenarios", "NetworKit: a copy and Dijkstra", "networkit", "numpy")
def _(size: Size) -> Result:
    import networkit as nk
    import numpy as np

    g, clock, out = networkit_network(size), Clock(), []

    def run(graph: Any) -> Any:
        search = nk.distance.Dijkstra(graph, 0, storePaths=False)
        search.run()
        return np.array(search.getDistances(asarray=True))

    before = run(g)
    for edits in scenarios(size, size.scenarios):
        with clock("a scenario"):
            copy = nk.graph.Graph(g, weighted=True, directed=True)
            edit_networkit(copy, edits)
            found = changed(before, run(copy))
        out.append(distances(found))
    return out, clock.milliseconds()


class Matrix:
    """The network as the arrays of a sparse matrix, which are changed for a version instead of made again."""

    def __init__(self, size: Size) -> None:
        import numpy as np
        from scipy.sparse import csr_array

        arcs, self.n = network(size), size.nodes
        ends, weights = np.array(list(arcs), dtype=np.int32), np.array(list(arcs.values()), dtype=float)
        self.base = csr_array((weights, ends.T), shape=(self.n, self.n))
        rows = np.repeat(np.arange(self.n), np.diff(self.base.indptr)).tolist()
        self.place = {arc: i for i, arc in enumerate(zip(rows, self.base.indices.tolist(), strict=True))}

    def version(self, edits: list[Edit], gone: float) -> Any:
        """The matrix with some edits. An arc that is removed gets the weight ``gone``."""
        import numpy as np
        from scipy.sparse import csr_array

        starts, ends, weights = self.base.indptr, self.base.indices, self.base.data.copy()
        added = sorted((u, v, w) for kind, u, v, w in edits if kind == "add")
        for kind, u, v, w in edits:
            if kind != "add":
                weights[self.place[u, v]] = gone if kind == "remove" else w
        if added:
            us, vs, ws = zip(*added, strict=True)
            at = starts[np.array(us) + 1]
            ends, weights = np.insert(ends, at, vs), np.insert(weights, at, ws)
            starts = starts + np.cumsum(np.bincount(np.array(us) + 1, minlength=self.n + 1)).astype(starts.dtype)
        return csr_array((weights, ends, starts), shape=(self.n, self.n))


@way("scenarios", "SciPy: a changed matrix and Dijkstra", "scipy", "numpy")
def _(size: Size) -> Result:
    from scipy.sparse.csgraph import dijkstra

    matrix, clock, out = Matrix(size), Clock(), []
    before = dijkstra(matrix.base, indices=0)
    for edits in scenarios(size, size.scenarios):
        with clock("a scenario"):
            found = changed(before, dijkstra(matrix.version(edits, math.inf), indices=0))
        out.append(distances(found))
    return out, clock.milliseconds()


@way("scenarios", "rustworkx: a copy and Dijkstra", "rustworkx", "numpy")
def _(size: Size) -> Result:
    import numpy as np
    import rustworkx as rx

    g, clock, out = rustworkx_network(size), Clock(), []

    def run(graph: Any) -> Any:
        found = np.full(size.nodes, math.inf)
        lengths = rx.digraph_dijkstra_shortest_path_lengths(graph, 0, float)
        found[list(lengths.keys())] = list(lengths.values())
        found[0] = 0
        return found

    before = run(g)
    for edits in scenarios(size, size.scenarios):
        with clock("a scenario"):
            copy = g.copy()
            edit_rustworkx(copy, edits)
            found = changed(before, run(copy))
        out.append(distances(found))
    return out, clock.milliseconds()


@way("scenarios", "igraph: a copy and Dijkstra", "igraph", "numpy")
def _(size: Size) -> Result:
    import numpy as np

    g, clock, out = igraph_network(size), Clock(), []
    before = np.array(g.distances(0, weights="weight")[0])
    for edits in scenarios(size, size.scenarios):
        with clock("a scenario"):
            copy = g.copy()
            edit_igraph(copy, edits)
            found = changed(before, np.array(copy.distances(0, weights="weight")[0]))
        out.append(distances(found))
    return out, clock.milliseconds()


@way("scenarios", "NetworkX: edits, Dijkstra, and the edits taken back", "networkx")
def _(size: Size) -> Result:
    import networkx as nx

    g, clock, out = networkx_network(size), Clock(), []
    before = nx.single_source_dijkstra_path_length(g, 0)
    for edits in scenarios(size, size.scenarios):
        with clock("a scenario"):
            undo = edit_networkx(g, edits)
            after = nx.single_source_dijkstra_path_length(g, 0)
            edit_networkx(g, undo)
            found = {node: d for node, d in after.items() if before.get(node) != d}
            found |= dict.fromkeys(before.keys() - after.keys(), math.inf)
        out.append(distances(found))
    return out, clock.milliseconds()


# --- a stream ------------------------------------------------------------------------------------------


def percentiles(times: list[float]) -> Measures:
    ordered = sorted(times)
    return {
        "a change, µs": statistics.median(ordered) * 1e6,
        "one in twenty takes longer than, µs": ordered[int(len(ordered) * 0.95)] * 1e6,
    }


@way("stream", "**Chronograph**: every change is a version, and the index moves to it", CHRONOGRAPH)
def _(size: Size) -> Result:
    import chronograph as cg

    base, far, times, out = chronograph_network(size), name(size.nodes // 2), [], []
    index, work = cg.sssp(base, name(0), policy="dynamic"), base.branch()
    for edit in events(size):
        start = time.perf_counter()
        edit_chronograph(work, [edit])
        index = index.at(work.commit())
        distance = index.distance_to(far)
        times.append(time.perf_counter() - start)
        out.append(distance)
    return out, {**percentiles(times), "versions kept": "all"}


@way("stream", "NetworKit: dynamic Dijkstra", "networkit")
def _(size: Size) -> Result:
    import networkit as nk

    g, far, times, out = networkit_network(size), size.nodes // 2, [], []
    index = nk.distance.DynDijkstra(g, 0)
    index.run()
    for edit in events(size):
        start = time.perf_counter()
        update_networkit(g, index, [edit])
        distance = index.distance(far)
        times.append(time.perf_counter() - start)
        out.append(int(distance) if distance < 1e300 else None)
    return out, {**percentiles(times), "versions kept": "the last one"}


@way("stream", "NetworKit: Dijkstra up to the node", "networkit")
def _(size: Size) -> Result:
    import networkit as nk

    g, far, times, out = networkit_network(size), size.nodes // 2, [], []
    for edit in events(size):
        start = time.perf_counter()
        edit_networkit(g, [edit])
        search = nk.distance.Dijkstra(g, 0, storePaths=False, target=far)
        search.run()
        distance = search.distance(far)
        times.append(time.perf_counter() - start)
        out.append(int(distance) if distance < 1e300 else None)
    return out, {**percentiles(times), "versions kept": "the last one"}


@way("stream", "rustworkx: Dijkstra up to the node", "rustworkx")
def _(size: Size) -> Result:
    import rustworkx as rx

    g, far, times, out = rustworkx_network(size), size.nodes // 2, [], []
    for edit in events(size):
        start = time.perf_counter()
        edit_rustworkx(g, [edit])
        found = rx.digraph_dijkstra_shortest_path_lengths(g, 0, float, goal=far)
        distance = next(iter(found.values()), None)
        times.append(time.perf_counter() - start)
        out.append(None if distance is None else int(distance))
    return out, {**percentiles(times), "versions kept": "the last one"}


# --- versions ------------------------------------------------------------------------------------------


def arcs_changed(before: dict[Arc, int], after: dict[Arc, int]) -> list[list[int | None]]:
    """What a diff of two dicts finds: ``[u, v, weight before, weight after]``."""
    lost = [[*arc, w, after.get(arc)] for arc, w in before.items() if after.get(arc) != w]
    return sorted(lost + [[*arc, None, w] for arc, w in after.items() if arc not in before])  # type: ignore[list-item]


def weighed(size: Size, make: Callable[[list[Edit]], Any], versions: list[Any]) -> float:
    """The KiB that one more version takes. A few small ones do not show in the memory of a process, so there are
    more of them until they do."""
    edits = itertools.cycle(scenarios(size, size.versions))

    def grow(amount: float) -> float:
        start, made = resident(), 0
        while (grown := resident() - start) < amount:
            versions.extend(make(next(edits)) for _ in range(made or 1))
            made = 2 * made or 1
        return grown / made / 1024

    enough = 100e6 if size.nodes >= 20_000 else 10e6
    grow(enough / 4)  # what the process has had from the system before is in use now
    return grow(enough)


def kept(size: Size, make: Callable[[list[Edit]], Any], compare: Callable[[Any], Any]) -> Result:
    """Makes all versions, keeps them, and compares each with the first one."""
    clock, versions, out = Clock(), [], []
    for edits in scenarios(size, size.versions):
        with clock("a version"):
            versions.append(make(edits))
    for version in versions:
        with clock("a diff"):
            found = compare(version)
        out.append(found)
    return out, {**clock.milliseconds(), "a version, KiB": weighed(size, make, versions)}


@way("versions", "**Chronograph**: a commit", CHRONOGRAPH)
def _(size: Size) -> Result:
    import chronograph as cg

    base = chronograph_network(size)

    def make(edits: list[Edit]) -> Any:
        work = base.branch()
        edit_chronograph(work, edits)
        return work.commit()

    out, measures = kept(size, make, lambda version: cg.diff(base, version))
    rows = []
    for d in out:  # type: ignore[attr-defined]
        found = [[int(u[1:]), int(v[1:]), None, w] for u, v, w in d.added_edges]
        found += [[int(u[1:]), int(v[1:]), w, None] for u, v, w in d.removed_edges]
        found += [[int(u[1:]), int(v[1:]), a, b] for u, v, a, b in d.weight_changes]
        rows.append(sorted(found, key=lambda row: row[:2]))
    return rows, measures


@way("versions", "pyrsistent: nested persistent maps", "pyrsistent")
def _(size: Size) -> Result:
    from pyrsistent import pmap

    rows: defaultdict[int, dict[int, int]] = defaultdict(dict)
    for u, v, w in edges(size):
        rows[u][v] = w
    base = pmap({u: pmap(row) for u, row in rows.items()})

    def make(edits: list[Edit]) -> Any:
        graph = base
        for kind, u, v, w in edits:
            row = graph.get(u, pmap())
            graph = graph.set(u, row.remove(v) if kind == "remove" else row.set(v, w))
        return graph

    def compare(version: Any) -> list[list[int | None]]:
        # Rows that no edit has touched are the same objects.
        moved = [u for u, row in version.items() if base.get(u) is not row]
        before = {(u, v): w for u in moved for v, w in base.get(u, {}).items()}
        return arcs_changed(before, {(u, v): w for u in moved for v, w in version[u].items()})

    return kept(size, make, compare)


@way("versions", "SciPy: the arrays of a matrix", "scipy", "numpy")
def _(size: Size) -> Result:
    matrix = Matrix(size)
    base = matrix.base

    def compare(version: Any) -> list[list[int | None]]:
        rows, columns = (base != version).nonzero()
        found = []
        for u, v in zip(rows.tolist(), columns.tolist(), strict=True):
            before, after = int(base[u, v]), int(version[u, v])
            found.append([u, v, before or None, after or None])
        return sorted(found, key=lambda row: row[:2])

    return kept(size, lambda edits: matrix.version(edits, 0), compare)


@way("versions", "rustworkx: a copy", "rustworkx")
def _(size: Size) -> Result:
    base = rustworkx_network(size)

    def make(edits: list[Edit]) -> Any:
        copy = base.copy()
        edit_rustworkx(copy, edits)
        return copy

    def arcs(g: Any) -> dict[Arc, int]:
        return {(u, v): w for u, v, w in g.weighted_edge_list()}

    return kept(size, make, lambda version: arcs_changed(arcs(base), arcs(version)))


@way("versions", "igraph: a copy", "igraph")
def _(size: Size) -> Result:
    base = igraph_network(size)

    def make(edits: list[Edit]) -> Any:
        copy = base.copy()
        edit_igraph(copy, edits)
        return copy

    def arcs(g: Any) -> dict[Arc, int]:
        return dict(zip(g.get_edgelist(), g.es["weight"], strict=True))

    return kept(size, make, lambda version: arcs_changed(arcs(base), arcs(version)))


@way("versions", "NetworKit: a copy", "networkit")
def _(size: Size) -> Result:
    import networkit as nk

    base = networkit_network(size)

    def make(edits: list[Edit]) -> Any:
        copy = nk.graph.Graph(base, weighted=True, directed=True)
        edit_networkit(copy, edits)
        return copy

    def arcs(g: Any) -> dict[Arc, int]:
        return {(u, v): int(w) for u, v, w in g.iterEdgesWeights()}

    return kept(size, make, lambda version: arcs_changed(arcs(base), arcs(version)))


@way("versions", "NetworkX: a copy", "networkx")
def _(size: Size) -> Result:
    base = networkx_network(size)

    def make(edits: list[Edit]) -> Any:
        copy = base.copy()
        edit_networkx(copy, edits)
        return copy

    def arcs(g: Any) -> dict[Arc, int]:
        return {(u, v): w for u, v, w in g.edges(data="weight")}

    return kept(size, make, lambda version: arcs_changed(arcs(base), arcs(version)))


# --- merges -------------------------------------------------------------------------------------------

Node = dict[str, int]
World = tuple[dict[str, Node], dict[tuple[str, str], int]]
"""A small graph: the nodes with their attributes, and the arcs with their weights."""
CONFLICT = "conflict"


def small_world() -> World:
    nodes = {node: {"size": 1, "rank": 1} for node in "abcdef"}
    return nodes, {("a", "b"): 1, ("a", "c"): 1, ("c", "d"): 1, ("d", "e"): 1}


def altered(world: World, **changes: Any) -> World:
    """A copy with other weights (``arcs``), attributes (``nodes``) or without some nodes (``without``)."""
    nodes, arcs = {n: dict(attrs) for n, attrs in world[0].items()}, dict(world[1])
    for node, attrs in changes.get("nodes", {}).items():
        nodes.setdefault(node, {"size": 1, "rank": 1}).update(attrs)
    arcs.update(changes.get("arcs", {}))
    for node in changes.get("without", ""):
        del nodes[node]
        arcs = {arc: w for arc, w in arcs.items() if node not in arc}
    return nodes, arcs


@dataclass(frozen=True)
class Case:
    """Steps of two branches, ``ours`` and ``theirs``: ``(branch, a change)``, ``(branch, "merge")`` for a merge
    of the other branch; the last merge is the one in question."""

    title: str
    steps: tuple[tuple[str, dict[str, Any] | str], ...]
    expected: World | str


def cases() -> list[Case]:
    start = small_world()
    fast, slow, tail = {"arcs": {("a", "b"): 5}}, {"arcs": {("a", "b"): 9}}, {"arcs": {("c", "d"): 6}}
    back, new = {"arcs": {("a", "b"): 1}}, {"nodes": {"z": {}}}
    return [
        Case(
            "each changes another edge, and the two are next to each other in a table",
            (("ours", fast), ("theirs", {"arcs": {("a", "c"): 7}}), ("ours", "merge")),
            altered(start, arcs={("a", "b"): 5, ("a", "c"): 7}),
        ),
        Case(
            "each changes another attribute of the same node",
            (
                ("ours", {"nodes": {"c": {"size": 4}}}),
                ("theirs", {"nodes": {"c": {"rank": 8}}}),
                ("ours", "merge"),
            ),
            altered(start, nodes={"c": {"size": 4, "rank": 8}}),
        ),
        Case(
            "both give one edge another weight",
            (("ours", fast), ("theirs", slow), ("ours", "merge")),
            CONFLICT,
        ),
        Case(
            "one deletes a node, the other one links to it",
            (("ours", {"without": "f"}), ("theirs", {"arcs": {("e", "f"): 1}}), ("ours", "merge")),
            CONFLICT,
        ),
        Case(
            "a branch is merged again, after we have taken back what it had changed",
            (("theirs", fast), ("ours", "merge"), ("ours", back), ("theirs", new), ("ours", "merge")),
            altered(start, nodes={"z": {}}),
        ),
        Case(
            "the two have merged each other at the same time, and then we take back what was ours",
            (
                ("ours", fast),
                ("theirs", tail),
                ("both", "merge"),
                ("ours", back),
                ("theirs", new),
                ("ours", "merge"),
            ),
            altered(start, arcs={("c", "d"): 6}, nodes={"z": {}}),
        ),
    ]


def outcomes(run: Callable[[Case], World | str]) -> Result:
    """What a tool makes of each case, in a word."""
    found: Measures = {}
    for case in cases():
        got = run(case)
        if got == case.expected:
            found[case.title] = "reported" if got == CONFLICT else "right"
        else:
            found[case.title] = "refused" if got == CONFLICT else "**wrong**"
    return None, found


@way("merges", "**Chronograph**", CHRONOGRAPH)
def _(size: Size) -> Result:
    import chronograph as cg

    def write(work: Any, world: World) -> None:
        nodes, arcs = world
        for node in work.commit().nodes():
            if node not in nodes:
                work.remove_node(node)
        for node, attrs in nodes.items():
            if not work.has_node(node):
                work.add_node(node)
            work.update_node_attrs(node, attrs)
        for (u, v), w in arcs.items():
            work.add_edge(u, v, w) if not work.has_edge(u, v) else work.set_weight(u, v, w)

    def read(s: Any) -> World:
        return dict(s.nodes(data=True)), {(u, v): w for u, v, w in s.edges()}

    def run(case: Case) -> World | str:
        g = cg.Graph(directed=True)
        write(g, small_world())
        start = g.commit()
        tips = {"ours": start, "theirs": start}
        for branch, step in case.steps:
            if step == "merge":
                before = dict(tips)
                for mine, other in (("ours", "theirs"), ("theirs", "ours")):
                    if branch in (mine, "both"):
                        try:
                            tips[mine] = cg.merge(before[mine], before[other])
                        except cg.MergeConflictError:
                            return CONFLICT
            else:
                work = tips[branch].branch()
                write(work, altered(read(tips[branch]), **step))  # type: ignore[arg-type]
                tips[branch] = work.commit()
        return read(tips["ours"])

    return outcomes(run)


def three_way(base: Any, ours: Any, theirs: Any) -> Any:
    """A merge of three graphs of NetworkX, element by element, as one writes it."""
    merged = ours.copy()

    def decide(before: Any, mine: Any, other: Any) -> Any:
        if mine != other and before not in (mine, other):
            raise ValueError("conflict")
        return other if mine == before else mine

    for node in {*base, *ours, *theirs}:
        if decide(node in base, node in ours, node in theirs):
            merged.add_node(node)
            attrs = [g.nodes[node] if node in g else {} for g in (base, ours, theirs)]
            for key in {key for own in attrs for key in own}:
                merged.nodes[node][key] = decide(*(own.get(key) for own in attrs))
        elif node in merged:
            merged.remove_node(node)
    for u, v in {*base.edges, *ours.edges, *theirs.edges}:
        weights = [g[u][v]["weight"] if g.has_edge(u, v) else None for g in (base, ours, theirs)]
        weight = decide(*weights)
        if weight is None:
            if merged.has_edge(u, v):
                merged.remove_edge(u, v)
        elif u in merged and v in merged:
            merged.add_edge(u, v, weight=weight)
        else:
            raise ValueError("conflict")
    return merged


@way("merges", "NetworkX: 30 lines for a three-way merge, from the version that was merged last", "networkx")
def _(size: Size) -> Result:
    import networkx as nx

    def graph(world: World) -> Any:
        g = nx.DiGraph()
        g.add_nodes_from(world[0].items())
        g.add_weighted_edges_from((u, v, w) for (u, v), w in world[1].items())
        return g

    def read(g: Any) -> World:
        return {n: dict(attrs) for n, attrs in g.nodes.items()}, {(u, v): w for u, v, w in g.edges(data="weight")}

    def run(case: Case) -> World | str:
        base = graph(small_world())
        tips, last = {"ours": base, "theirs": base}, {"ours": base, "theirs": base}
        for branch, step in case.steps:
            if step == "merge":
                before = dict(tips)
                for mine, other in (("ours", "theirs"), ("theirs", "ours")):
                    if branch in (mine, "both"):
                        try:
                            tips[mine] = three_way(last[mine], before[mine], before[other])
                        except ValueError:
                            return CONFLICT
                        last[mine] = before[other]
            else:
                tips[branch] = graph(altered(read(tips[branch]), **step))  # type: ignore[arg-type]
        return read(tips["ours"])

    return outcomes(run)


@way("merges", "Git: a file of nodes and one of edges, a line for each")
def _(size: Size) -> Result:
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as directory:

        def git(*args: str) -> int:
            env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
            command = ["git", "-c", "user.name=a", "-c", "user.email=a@example.org", "-c", "core.autocrlf=false", *args]
            return subprocess.run(command, cwd=path, env=env, capture_output=True).returncode

        def write(world: World) -> None:
            nodes = [f"{n},{attrs['size']},{attrs['rank']}\n" for n, attrs in sorted(world[0].items())]
            Path(path, "nodes.csv").write_text("".join(nodes), newline="\n")
            lines = [f"{u},{v},{w}\n" for (u, v), w in sorted(world[1].items())]
            Path(path, "edges.csv").write_text("".join(lines), newline="\n")

        def read() -> World:
            rows = [line.split(",") for line in Path(path, "nodes.csv").read_text().splitlines()]
            links = [line.split(",") for line in Path(path, "edges.csv").read_text().splitlines()]
            return (
                {n: {"size": int(s), "rank": int(r)} for n, s, r in rows},
                {(u, v): int(w) for u, v, w in links},
            )

        def run(case: Case) -> World | str:
            nonlocal path
            path = tempfile.mkdtemp(dir=directory)
            git("init", "-q", "-b", "ours")
            write(small_world())
            git("add", "."), git("commit", "-q", "-m", "start"), git("branch", "theirs")
            for branch, step in case.steps:
                if step == "merge":
                    git("branch", "-f", "before-ours", "ours"), git("branch", "-f", "before-theirs", "theirs")
                    for mine, other in (("ours", "before-theirs"), ("theirs", "before-ours")):
                        if branch in (mine, "both"):
                            git("switch", "-q", mine)
                            if git("merge", "-q", "--no-edit", other):
                                return CONFLICT
                else:
                    git("switch", "-q", branch)
                    write(altered(read(), **step))  # type: ignore[arg-type]
                    git("commit", "-q", "-a", "-m", "step")
            git("switch", "-q", "ours")
            return read()

        path = ""
        return outcomes(run)


@way("merges", "DoltLite: tables with foreign keys, `dolt_merge`", "doltlite")
def _(size: Size) -> Result:
    import doltlite  # noqa: F401, I001 (it makes itself the engine of the next module)
    import sqlite3

    def run(case: Case) -> World | str:
        with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as directory:
            db = sqlite3.connect(Path(directory, "graph.db"), isolation_level=None)
            db.execute("PRAGMA foreign_keys = ON")
            db.execute("CREATE TABLE nodes (id TEXT PRIMARY KEY, size INT, rank INT)")
            db.execute(
                "CREATE TABLE edges (u TEXT REFERENCES nodes(id), v TEXT REFERENCES nodes(id), weight INT, "
                "PRIMARY KEY (u, v))"
            )

            def read() -> World:
                nodes = {n: {"size": s, "rank": r} for n, s, r in db.execute("SELECT id, size, rank FROM nodes")}
                return nodes, {(u, v): w for u, v, w in db.execute("SELECT u, v, weight FROM edges")}

            def write(world: World) -> None:
                before = read()
                for u, v in before[1].keys() - world[1].keys():
                    db.execute("DELETE FROM edges WHERE u = ? AND v = ?", (u, v))
                for n in before[0].keys() - world[0].keys():
                    db.execute("DELETE FROM nodes WHERE id = ?", (n,))
                for n, attrs in world[0].items():
                    if n not in before[0]:
                        db.execute("INSERT INTO nodes VALUES (?, ?, ?)", (n, attrs["size"], attrs["rank"]))
                    for key, value in attrs.items():
                        if before[0].get(n, attrs)[key] != value:
                            db.execute(f"UPDATE nodes SET {key} = ? WHERE id = ?", (value, n))
                for (u, v), w in world[1].items():
                    if (u, v) not in before[1]:
                        db.execute("INSERT INTO edges VALUES (?, ?, ?)", (u, v, w))
                    elif before[1][u, v] != w:
                        db.execute("UPDATE edges SET weight = ? WHERE u = ? AND v = ?", (w, u, v))

            write(small_world())
            db.execute("SELECT dolt_commit('-A', '-m', 'start')")
            db.execute("SELECT dolt_branch('-m', 'main', 'ours')")
            db.execute("SELECT dolt_branch('theirs')")
            for i, (branch, step) in enumerate(case.steps):
                if step == "merge":
                    for side in ("ours", "theirs"):
                        db.execute(f"SELECT dolt_branch('before-{i}-{side}', '{side}')")
                    for mine, other in (("ours", "theirs"), ("theirs", "ours")):
                        if branch in (mine, "both"):
                            db.execute(f"SELECT dolt_checkout('{mine}')")
                            try:
                                db.execute(f"SELECT dolt_merge('before-{i}-{other}')").fetchall()
                            except sqlite3.Error as error:  # the merge has been rolled back
                                if "conflict" in str(error) or "constraint violation" in str(error):
                                    return CONFLICT
                                raise
                else:
                    db.execute(f"SELECT dolt_checkout('{branch}')")
                    write(altered(read(), **step))  # type: ignore[arg-type]
                    db.execute(f"SELECT dolt_commit('-A', '-m', 'step {i}')")
            db.execute("SELECT dolt_checkout('ours')")
            return read()

    return outcomes(run)


# --- versions on disk -----------------------------------------------------------------------------------


def on_disk(directory: str) -> int:
    return sum(file.stat().st_size for file in Path(directory).rglob("*") if file.is_file())


def stored(
    size: Size,
    directory: str,
    store: Callable[[list[Edit]], None],
    load: Callable[[int], Any],
    arcs: Callable[[Any], dict[Arc, int]] = dict,
) -> Result:
    """Stores one version after the other, each made of the one before, and then loads the first and the last. What
    ``load`` returns is what the tool computes with, and ``arcs`` are its arcs."""
    clock, start = Clock(), on_disk(directory)
    changes = chained(size, size.versions)
    for edits in changes:
        with clock("a version"):
            store(edits)
    bytes_each = (on_disk(directory) - start) / len(changes) / 1024
    out = []
    for i in (0, len(changes) - 1):
        with clock("loading one"):
            found = load(i)
        out.append(sorted([u, v, w] for (u, v), w in arcs(found).items()))
    return out, {**clock.milliseconds(), "a version on disk, KiB": bytes_each}


@functools.cache
def chained(size: Size, count: int) -> list[list[Edit]]:
    """Lists of ten edits, each for the network that the ones before have left."""
    rng, arcs = random.Random(17), dict(network(size))
    keys, out = list(arcs), []
    for _ in range(count):
        edits = []
        for _ in range(10):
            kind, u, v, w = edit = random_edit(rng, arcs, keys, size.nodes)
            if kind == "remove":
                del arcs[u, v]
            else:
                arcs[u, v] = w
                keys += [(u, v)] if kind == "add" else []
            edits.append(edit)
        out.append(edits)
    return out


@way("shared", "**Chronograph**: `publish` to a repository", CHRONOGRAPH)
def _(size: Size) -> Result:
    import chronograph as cg

    with tempfile.TemporaryDirectory() as directory:
        repo = cg.Repository.init(directory)
        tip, commits = repo.publish("main", chronograph_network(size), base=None), []

        def store(edits: list[Edit]) -> None:
            nonlocal tip
            work = tip.branch()
            edit_chronograph(work, edits)
            tip = repo.publish("main", work.commit(), base=tip.commit_id)
            commits.append(tip.commit_id)

        def arcs(version: Any) -> dict[Arc, int]:
            return {(int(u[1:]), int(v[1:])): w for u, v, w in version.edges()}

        return stored(size, directory, store, lambda i: cg.Repository(directory).load(commits[i]), arcs)


@way("shared", "Git: a file with a line for each edge, and `git commit`")
def _(size: Size) -> Result:
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as directory:

        def git(*args: str) -> str:
            env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
            command = ["git", "-c", "user.name=a", "-c", "user.email=a@example.org", "-c", "core.autocrlf=false", *args]
            done = subprocess.run(command, cwd=directory, env=env, capture_output=True, check=True, text=True)
            return done.stdout

        arcs, commits = dict(network(size)), []

        def write() -> None:
            lines = "".join(f"{u},{v},{w}\n" for (u, v), w in sorted(arcs.items()))
            Path(directory, "edges.csv").write_text(lines, newline="\n")
            git("add", "edges.csv")
            git("commit", "-q", "-m", "version")

        git("init", "-q")
        write()

        def store(edits: list[Edit]) -> None:
            for kind, u, v, w in edits:
                if kind == "remove":
                    del arcs[u, v]
                else:
                    arcs[u, v] = w
            write()
            commits.append(git("rev-parse", "HEAD").strip())

        def load(i: int) -> dict[Arc, int]:
            rows = (line.split(",") for line in git("show", f"{commits[i]}:edges.csv").splitlines())
            return {(int(u), int(v)): int(w) for u, v, w in rows}

        return stored(size, directory, store, load)


@way("shared", "NetworkX: a pickle for each version", "networkx")
def _(size: Size) -> Result:
    with tempfile.TemporaryDirectory() as directory:
        g, files = networkx_network(size), []

        def store(edits: list[Edit]) -> None:
            edit_networkx(g, edits)
            files.append(Path(directory, f"{len(files)}.pickle"))
            with files[-1].open("wb") as file:
                pickle.dump(g, file, pickle.HIGHEST_PROTOCOL)
                file.flush()
                os.fsync(file.fileno())

        def arcs(version: Any) -> dict[Arc, int]:
            return {(u, v): w for u, v, w in version.edges(data="weight")}

        return stored(size, directory, store, lambda i: pickle.loads(files[i].read_bytes()), arcs)


@way("shared", "DoltLite: a table of edges, and `dolt_commit`", "doltlite")
def _(size: Size) -> Result:
    import doltlite  # noqa: F401, I001 (it makes itself the engine of the next module)
    import sqlite3

    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as directory:
        db = sqlite3.connect(Path(directory, "graph.db"), isolation_level=None)
        db.execute("CREATE TABLE edges (u INT, v INT, weight INT, PRIMARY KEY (u, v))")
        db.execute("BEGIN")
        db.executemany("INSERT INTO edges VALUES (?, ?, ?)", edges(size))
        db.execute("COMMIT")
        db.execute("SELECT dolt_commit('-A', '-m', 'network')").fetchall()
        commits: list[str] = []

        def store(edits: list[Edit]) -> None:
            db.execute("BEGIN")
            for kind, u, v, w in edits:
                if kind == "remove":
                    db.execute("DELETE FROM edges WHERE u = ? AND v = ?", (u, v))
                else:
                    db.execute("INSERT OR REPLACE INTO edges VALUES (?, ?, ?)", (u, v, w))
            db.execute("COMMIT")
            [(commit,)] = db.execute("SELECT dolt_commit('-A', '-m', 'version')").fetchall()
            commits.append(commit)

        def load(i: int) -> dict[Arc, int]:
            rows = db.execute("SELECT u, v, weight FROM dolt_at_edges(?)", (commits[i],))
            return {(u, v): w for u, v, w in rows}

        return stored(size, directory, store, load)


# --- knowledge graphs -----------------------------------------------------------------------------------

EX = "http://example.org/"
ONTOLOGY = """@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix : <http://example.org/> .
:Person a owl:Class . :Employee a owl:Class ; rdfs:subClassOf :Person .
:Manager a owl:Class ; rdfs:subClassOf :Employee .
:manages a owl:ObjectProperty ; rdfs:domain :Manager ; rdfs:range :Employee ; owl:inverseOf :managedBy .
:managedBy a owl:ObjectProperty . :partOf a owl:ObjectProperty , owl:TransitiveProperty .
:knows a owl:ObjectProperty , owl:SymmetricProperty . :age a owl:DatatypeProperty . :name a owl:DatatypeProperty .
"""
SHAPES = """@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix : <http://example.org/> .
:PersonShape a sh:NodeShape ; sh:targetSubjectsOf :age ;
    sh:property [ sh:path :age ; sh:maxCount 1 ; sh:minInclusive 18 ] ;
    sh:property [ sh:path [ sh:inversePath :manages ] ; sh:maxCount 1 ] ;
    sh:property [ sh:path :knows ; sh:nodeKind sh:IRI ] .
"""
TEAMS = f"""PREFIX : <{EX}>
SELECT ?boss (COUNT(?who) AS ?n) {{ ?boss :manages ?who . ?who :age ?age FILTER(?age > 40) }}
GROUP BY ?boss ORDER BY DESC(?n) ?boss LIMIT 10"""
CIRCLES = f"PREFIX : <{EX}> SELECT ?a ?b ?c {{ ?a :knows ?b . ?b :knows ?c . ?c :knows ?a }}"


@functools.cache
def people(size: Size) -> list[tuple[int, int, int | None, int]]:
    """``(person, age, boss, somebody they know)``."""
    rng = random.Random(4)
    n = size.people
    return [(i, rng.randrange(18, 70), i - i % 20 if i % 20 else None, rng.randrange(n)) for i in range(n)]


def company(size: Size) -> str:
    """The people as Turtle, and units that are parts of units."""
    lines = [ONTOLOGY]
    for i, age, boss, known in people(size):
        lines.append(f':p{i} :name "P{i}" ; :age {age} ; :knows :p{known} .')
        if boss is not None:
            lines.append(f":p{boss} :manages :p{i} .")
    lines += [f":u{i} :partOf :u{(i - 1) // 4} ." for i in range(1, size.people // 10)]
    return "\n".join(lines) + "\n"


def move(person: int, old: int, new: int, before: int, after: int) -> tuple[str, str]:
    """A person gets another boss and another age: the triples that go and those that come."""
    return (
        f":p{old} :manages :p{person} . :p{person} :age {before} .",
        f":p{new} :manages :p{person} . :p{person} :age {after} .",
    )


@functools.cache
def moves(size: Size, count: int, *, ages: tuple[int, int] = (18, 70)) -> list[tuple[str, str]]:
    rng = random.Random(5)
    state = {i: (age, boss) for i, age, boss, _ in people(size) if boss is not None}
    out = []
    for _ in range(count):
        person = rng.choice([*state])
        age, boss = state[person]
        new, older = rng.randrange(size.people // 20) * 20, rng.randrange(*ages)
        if new == boss or older == age:
            new, older = (boss + 20) % (size.people // 20 * 20), age + 1
        out.append(move(person, boss, new, age, older))
        state[person] = (older, new)
    return out


def sparql_update(gone: str, new: str) -> str:
    return f"PREFIX : <{EX}> DELETE DATA {{ {gone} }} ; INSERT DATA {{ {new} }}"


def shape(rows: Any) -> list[list[str]]:
    """Rows of any tool as short texts."""

    def text(term: Any) -> str:
        value = str(term).removeprefix("<").removesuffix(">").removeprefix(EX)
        return value.partition("^^")[0].strip('"')

    return [[text(term) for term in row] for row in rows]


@way("rdf", "**Chronograph**", CHRONOGRAPH)
def _(size: Size) -> Result:
    from chronograph import rdf, sparql

    text, clock = company(size), Clock()
    for _ in range(3):
        with clock("reading Turtle"):
            graph = rdf.parse(text, "turtle")
        with clock("groups"):
            teams = sparql.query(graph, TEAMS)
        with clock("triangles"):
            circles = sparql.query(graph, CIRCLES)
        with clock("writing N-Triples"):
            written = rdf.serialize(graph, "ntriples")
    return [shape(teams.rows), sorted(shape(circles.rows)), written.count("\n")], clock.milliseconds()  # type: ignore[union-attr]


@way("rdf", "Oxigraph (pyoxigraph), in memory", "pyoxigraph")
def _(size: Size) -> Result:
    import pyoxigraph as ox

    text, clock = company(size).encode(), Clock()
    for _ in range(3):
        with clock("reading Turtle"):
            store = ox.Store()
            store.load(text, format=ox.RdfFormat.TURTLE)
        with clock("groups"):
            teams = [[*row] for row in store.query(TEAMS)]
        with clock("triangles"):
            circles = [[*row] for row in store.query(CIRCLES)]
        with clock("writing N-Triples"):
            written = store.dump(format=ox.RdfFormat.N_TRIPLES, from_graph=ox.DefaultGraph())
    return [shape(teams), sorted(shape(circles)), written.count(b"\n")], clock.milliseconds()


@way("rdf", "rdflib", "rdflib")
def _(size: Size) -> Result:
    import rdflib

    text, clock = company(size), Clock()
    with clock("reading Turtle"):
        graph = rdflib.Graph()
        graph.parse(data=text, format="turtle")
    with clock("groups"):
        teams = [*graph.query(TEAMS)]
    with clock("triangles"):
        circles = [*graph.query(CIRCLES)]
    with clock("writing N-Triples"):
        written = graph.serialize(format="nt")
    return [shape(teams), sorted(shape(circles)), written.strip().count("\n") + 1], clock.milliseconds()


@way("answers", "**Chronograph**: a standing query", CHRONOGRAPH)
def _(size: Size) -> Result:
    from chronograph import rdf, sparql

    graph, clock, out = rdf.parse(company(size), "turtle"), Clock(), []
    index = sparql.standing_query(graph, TEAMS, policy="dynamic")
    for gone, new in moves(size, size.versions):
        with clock("the change"):
            work = graph.branch()
            sparql.update(work, sparql_update(gone, new))
            graph = work.commit()
        with clock("the answer after it"):
            index = index.at(graph)
            rows = index.result.rows  # type: ignore[union-attr]
        out.append(shape(rows))
    return out, clock.milliseconds()


@way("answers", "Chronograph: the query, asked again", CHRONOGRAPH)
def _(size: Size) -> Result:
    from chronograph import rdf, sparql

    graph, clock, out = rdf.parse(company(size), "turtle"), Clock(), []
    for gone, new in moves(size, size.versions):
        with clock("the change"):
            work = graph.branch()
            sparql.update(work, sparql_update(gone, new))
            graph = work.commit()
        with clock("the answer after it"):
            rows = sparql.query(graph, TEAMS).rows  # type: ignore[union-attr]
        out.append(shape(rows))
    return out, clock.milliseconds()


@way("answers", "Oxigraph (pyoxigraph): the query, asked again", "pyoxigraph")
def _(size: Size) -> Result:
    import pyoxigraph as ox

    store, clock, out = ox.Store(), Clock(), []
    store.load(company(size).encode(), format=ox.RdfFormat.TURTLE)
    for gone, new in moves(size, size.versions):
        with clock("the change"):
            store.update(sparql_update(gone, new))
        with clock("the answer after it"):
            rows = [[*row] for row in store.query(TEAMS)]
        out.append(shape(rows))
    return out, clock.milliseconds()


@way("answers", "rdflib: the query, asked again", "rdflib")
def _(size: Size) -> Result:
    import rdflib

    graph, clock, out = rdflib.Graph(), Clock(), []
    graph.parse(data=company(size), format="turtle")
    for gone, new in moves(size, size.versions):
        with clock("the change"):
            graph.update(sparql_update(gone, new))
        with clock("the answer after it"):
            rows = [*graph.query(TEAMS)]
        out.append(shape(rows))
    return out, clock.milliseconds()


CYPHER = """MATCH (boss:Person)-[:MANAGES]->(who:Person) WHERE who.age > 40
RETURN boss.id AS boss, count(*) AS n ORDER BY n DESC, boss LIMIT 10"""
TRANSFER = """MATCH (:Person {id: $old})-[m:MANAGES]->(p:Person {id: $who}), (b:Person {id: $new})
DELETE m CREATE (b)-[:MANAGES]->(p) SET p.age = $age"""


@functools.cache
def transfers(size: Size, count: int) -> list[tuple[int, int, int, int]]:
    """``(person, old boss, new boss, new age)``, one after the other."""
    rng = random.Random(6)
    state = {i: boss for i, _, boss, _ in people(size) if boss is not None}
    out = []
    for _ in range(count):
        person = rng.choice([*state])
        new = (state[person] + 20 * rng.randrange(1, size.people // 20)) % (size.people // 20 * 20)
        out.append((person, state[person], new, rng.randrange(18, 70)))
        state[person] = new
    return out


def chronograph_company(size: Size) -> Any:
    import chronograph as cg

    g = cg.Graph(directed=True)
    for i, age, _, _ in people(size):
        g.add_node(f"p{i:05}", {"label": "Person", "id": f"p{i:05}", "age": age})
    for i, _, boss, _ in people(size):
        if boss is not None:
            g.add_edge(f"p{boss:05}", f"p{i:05}", 1, {"type": "MANAGES"})
    return g.commit("company")


def values(person: int, old: int, new: int, age: int) -> dict[str, Any]:
    """What a transfer has in place of the parameters."""
    return {"who": f"p{person:05}", "old": f"p{old:05}", "new": f"p{new:05}", "age": age}


@way("patterns", "**Chronograph**: a standing query", CHRONOGRAPH)
def _(size: Size) -> Result:
    import chronograph as cg

    graph, clock, out = chronograph_company(size), Clock(), []
    index = cg.standing_query(graph, CYPHER, policy="dynamic")
    for change in transfers(size, size.versions):
        with clock("the change"):
            work = graph.branch()
            cg.execute(work, TRANSFER, values(*change))
            graph = work.commit()
        with clock("the answer after it"):
            index = index.at(graph)
            rows = index.result.rows
        out.append([[*row] for row in rows])
    return out, clock.milliseconds()


@way("patterns", "Chronograph: the query, asked again", CHRONOGRAPH)
def _(size: Size) -> Result:
    import chronograph as cg

    graph, clock, out = chronograph_company(size), Clock(), []
    for change in transfers(size, size.versions):
        with clock("the change"):
            work = graph.branch()
            cg.execute(work, TRANSFER, values(*change))
            graph = work.commit()
        with clock("the answer after it"):
            rows = cg.query(graph, CYPHER).rows
        out.append([[*row] for row in rows])
    return out, clock.milliseconds()


@way("patterns", "Ladybug (successor of Kùzu): the query, asked again", "ladybug")
def _(size: Size) -> Result:
    import ladybug as lb

    clock, out = Clock(), []
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as directory:
        nodes, links = Path(directory, "people.csv"), Path(directory, "manages.csv")
        nodes.write_text("".join(f"p{i:05},{age}\n" for i, age, _, _ in people(size)))
        links.write_text("".join(f"p{b:05},p{i:05}\n" for i, _, b, _ in people(size) if b is not None))
        db = lb.Connection(lb.Database(":memory:"))
        db.execute("CREATE NODE TABLE Person(id STRING PRIMARY KEY, age INT64)")
        db.execute("CREATE REL TABLE MANAGES(FROM Person TO Person)")
        db.execute(f'COPY Person FROM "{nodes.as_posix()}"')
        db.execute(f'COPY MANAGES FROM "{links.as_posix()}"')
        for change in transfers(size, size.versions):
            with clock("the change"):
                db.execute(TRANSFER, values(*change))
            with clock("the answer after it"):
                rows = [[*row] for row in db.execute(CYPHER)]
            out.append(rows)
    return out, clock.milliseconds()


def entailed(triples: Any) -> list[str]:
    """The triples about people and units that a reasoner knows, without those about classes and literals."""
    rdf_type = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type"
    out = set()
    for s, p, o in triples:
        s, p, o = (str(term).removeprefix("<").removesuffix(">") for term in (s, p, o))
        if p == rdf_type and s.startswith(f"{EX}p") and o.startswith(EX):
            out.add(f"{s.removeprefix(EX)} a {o.removeprefix(EX)}")
        elif p.startswith(EX) and o.startswith(EX) and s.startswith((f"{EX}p", f"{EX}u")):
            out.add(f"{s.removeprefix(EX)} {p.removeprefix(EX)} {o.removeprefix(EX)}")
    return sorted(out)


@way("reasoning", "**Chronograph**: `reasoner.at`", CHRONOGRAPH)
def _(size: Size) -> Result:
    from chronograph import ontology, rdf, sparql

    graph, clock, out = rdf.parse(company(size), "turtle"), Clock(), []
    with clock("the first time"):
        index = ontology.reasoner(graph, policy="dynamic")
    for gone, new in moves(size, size.changes):
        with clock("the change"):
            work = graph.branch()
            sparql.update(work, sparql_update(gone, new))
            graph = work.commit()
        with clock("the answer after it"):
            index = index.at(graph)
        out.append(entailed(index.triples()))
    return out, clock.milliseconds()


@way("reasoning", "reasonable: `update_graph` and `reason`", "reasonable", "rdflib")
def _(size: Size) -> Result:
    import rdflib
    from reasonable import PyReasoner

    graph, clock, out = rdflib.Graph(), Clock(), []
    graph.parse(data=company(size), format="turtle")
    index = PyReasoner()
    with clock("the first time"):
        index.from_graph(graph)
        index.reason()
    for gone, new in moves(size, size.changes):
        with clock("the change"):
            graph.update(sparql_update(gone, new))
        with clock("the answer after it"):
            index.update_graph(graph)
            found = index.reason()
        out.append(entailed(found))
    return out, clock.milliseconds()


@way("reasoning", "owlrl: the closure again", "owlrl", "rdflib")
def _(size: Size) -> Result:
    import owlrl
    import rdflib

    graph, clock, out = rdflib.Graph(), Clock(), []
    graph.parse(data=company(size), format="turtle")

    def closure() -> Any:
        copy = rdflib.Graph()
        copy += graph
        owlrl.DeductiveClosure(owlrl.OWLRL_Semantics).expand(copy)
        return copy

    with clock("the first time"):
        closure()
    for gone, new in moves(size, size.changes):
        with clock("the change"):
            graph.update(sparql_update(gone, new))
        with clock("the answer after it"):
            found = closure()
        out.append(entailed(found))
    return out, clock.milliseconds()


@way("validation", "**Chronograph**: `validator.at`", CHRONOGRAPH)
def _(size: Size) -> Result:
    from chronograph import rdf, shacl, sparql

    graph, clock, out = rdf.parse(company(size), "turtle"), Clock(), []
    with clock("the first time"):
        index = shacl.validator(graph, shacl.Shapes(SHAPES), policy="dynamic")
    for gone, new in moves(size, size.changes, ages=(10, 40)):
        with clock("the change"):
            work = graph.branch()
            sparql.update(work, sparql_update(gone, new))
            graph = work.commit()
        with clock("the answer after it"):
            index = index.at(graph)
        out.append(sorted(r.focus_node.removeprefix(EX) for r in index.results))
    return out, clock.milliseconds()


@way("validation", "pySHACL: the validation again", "pyshacl", "rdflib")
def _(size: Size) -> Result:
    import pyshacl
    import rdflib

    graph, shapes, clock, out = rdflib.Graph(), rdflib.Graph(), Clock(), []
    graph.parse(data=company(size), format="turtle")
    shapes.parse(data=SHAPES, format="turtle")

    def validate() -> Any:
        return pyshacl.validate(graph, shacl_graph=shapes)[1]

    with clock("the first time"):
        validate()
    for gone, new in moves(size, size.changes, ages=(10, 40)):
        with clock("the change"):
            graph.update(sparql_update(gone, new))
        with clock("the answer after it"):
            report = validate()
        focus = report.objects(None, rdflib.URIRef("http://www.w3.org/ns/shacl#focusNode"))
        out.append(sorted(str(node).removeprefix(EX) for node in focus))
    return out, clock.milliseconds()


@functools.cache
def birthdays(size: Size) -> list[str]:
    """Updates for branches: each gives ten people of its own another age."""
    rng, count = random.Random(8), max(2, size.people // 100)
    out = []
    for branch in range(min(count, 20)):
        ages = " ".join(f"(:p{who} {rng.randrange(18, 70)})" for who in range(branch, size.people, count)[:10])
        out.append(
            f"PREFIX : <{EX}> DELETE {{ ?who :age ?age }} INSERT {{ ?who :age ?new }} "
            f"WHERE {{ VALUES (?who ?new) {{ {ages} }} ?who :age ?age }}"
        )
    return out


@way("branches", "**Chronograph**", CHRONOGRAPH)
def _(size: Size) -> Result:
    import chronograph as cg
    from chronograph import rdf, sparql

    base, clock, out, tips = rdf.parse(company(size), "turtle"), Clock(), [], []
    for update in birthdays(size):
        with clock("a branch"):
            work = base.branch()
        with clock("its updates"):
            sparql.update(work, update)
            tips.append(work.commit())
        with clock("a query"):
            rows = sparql.query(tips[-1], TEAMS).rows  # type: ignore[union-attr]
        out.append(shape(rows))
    tip = base
    for branch in tips:
        with clock("a merge"):
            tip = cg.merge(tip, branch, implied_nodes=True)
    out.append(shape(sparql.query(tip, TEAMS).rows))  # type: ignore[union-attr]
    return out, clock.milliseconds()


@way("branches", "Fluree, in memory", "fluree")
def _(size: Size) -> Result:
    import fluree

    clock, out, names = Clock(), [], []
    with fluree.connect(":memory:") as connection:
        main = connection.create("company")
        main.insert(company(size))
        for i, update in enumerate(birthdays(size)):
            with clock("a branch"):
                branch = main.branch(f"b{i}")
            with clock("its updates"):
                branch.update(update)
            with clock("a query"):
                rows = [[*row] for row in branch.select(TEAMS)]
            names.append(f"b{i}")
            out.append(shape(rows))
        for branch_name in names:
            with clock("a merge"):
                main.merge(branch_name, strategy="abort")
        out.append(shape([[*row] for row in main.select(TEAMS)]))
    return out, clock.milliseconds()


# --- a computation that takes too long ------------------------------------------------------------------

#: Another process, which does what the terminal does when somebody presses Ctrl+C, and says when.
CTRL_C = """import os, signal, sys, time
print(flush=True)
input()
time.sleep(float(sys.argv[2]))
print(time.monotonic(), flush=True)
os.kill(int(sys.argv[1]), signal.SIGINT)
"""
AFTER_CTRL_C, AFTER_THE_LIMIT = "it ends after Ctrl+C, ms", "it ends after its time limit, ms"


def lasting(size: Size) -> Size:
    """A size with which the computations below last for seconds, or for tenths of them in the small size."""
    return dataclasses.replace(
        size, nodes=max(size.nodes, 3_000), arcs=max(size.arcs, 18_000), people=max(2 * size.people, 600)
    )


def patience(size: Size) -> float:
    """After how many seconds it is too long."""
    return 0.5 if size.nodes >= 20_000 else 0.02


def interrupted(size: Size, compute: Callable[[], object]) -> float | None:
    """The milliseconds from Ctrl+C until the program goes on, or None if ``compute`` was over before."""
    if sys.platform == "win32":  # where a process cannot press it for another one
        return None
    command = [sys.executable, "-I", "-c", CTRL_C, str(os.getpid()), str(patience(size))]
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as other:
        assert other.stdin and other.stdout
        other.stdout.readline()
        over = False
        try:
            other.stdin.write("\n")
            other.stdin.flush()
            compute()
            over = True
            time.sleep(60)
        except KeyboardInterrupt:
            end = time.monotonic()
        except RuntimeError as error:  # what NetworKit makes of it
            end = time.monotonic()
            print(f"{type(error).__name__}: {error}", flush=True)
        sent = float(other.stdout.readline())
    return None if over else (end - sent) * 1e3


def stopped(
    size: Size, compute: Callable[[], object], limited: Callable[[float], object] | None, after: Callable[[], object]
) -> Result:
    """The answer is that of ``after``: the graph can be used as before."""
    measures: Measures = {AFTER_CTRL_C: interrupted(size, compute), AFTER_THE_LIMIT: None}
    if limited:
        start = time.perf_counter()
        try:
            limited(patience(size))
        except Exception as error:  # each tool has its own
            print(f"{type(error).__name__}: {error}", flush=True)
            measures[AFTER_THE_LIMIT] = max(0.0, time.perf_counter() - start - patience(size)) * 1e3
        else:
            assert size.nodes < 20_000, "it was over before the limit"
    return after(), measures


@way("stop", "**Chronograph**: the betweenness of all nodes", CHRONOGRAPH)
def _(size: Size) -> Result:
    import chronograph as cg
    from chronograph import algorithms

    size = lasting(size)
    graph = chronograph_network(size)

    def limited(seconds: float) -> object:
        with cg.cancellation(timeout=seconds):
            return algorithms.betweenness_centrality(graph)

    return stopped(
        size,
        lambda: algorithms.betweenness_centrality(graph),
        limited,
        lambda: {"distance": cg.sssp(graph, "n0").distance_to(name(size.nodes // 2))},
    )


@way("stop", "igraph: the same", "igraph")
def _(size: Size) -> Result:
    size = lasting(size)
    g = igraph_network(size)
    return stopped(
        size,
        lambda: g.betweenness(),
        None,
        lambda: {"distance": round(g.distances(0, size.nodes // 2, weights="weight")[0][0])},
    )


@way("stop", "NetworKit: the same", "networkit")
def _(size: Size) -> Result:
    import networkit as nk

    size = lasting(size)
    g = networkit_network(size)
    plain = nk.graph.Graph(g, weighted=False, directed=True)

    def distance() -> object:
        search = nk.distance.Dijkstra(g, 0, storePaths=False)
        search.run()
        return {"distance": round(search.distance(size.nodes // 2))}

    return stopped(size, lambda: nk.centrality.Betweenness(plain).run(), None, distance)


@way("stop", "NetworkX: the same", "networkx")
def _(size: Size) -> Result:
    import networkx as nx

    size = lasting(size)
    g = networkx_network(size)
    return stopped(
        size,
        lambda: nx.betweenness_centrality(g),
        None,
        lambda: {"distance": nx.single_source_dijkstra_path_length(g, 0)[size.nodes // 2]},
    )


@way("stop", "rustworkx: the same", "rustworkx")
def _(size: Size) -> Result:
    import rustworkx as rx

    size = lasting(size)
    g = rustworkx_network(size)
    return stopped(
        size,
        lambda: rx.digraph_betweenness_centrality(g),
        None,
        lambda: {"distance": round(rx.dijkstra_shortest_path_lengths(g, 0, float)[size.nodes // 2])},
    )


@way("stop", "SciPy: Dijkstra from a thousand nodes", "scipy", "numpy")
def _(size: Size) -> Result:
    from scipy.sparse.csgraph import dijkstra

    size = lasting(size)
    matrix = Matrix(size).base
    return stopped(
        size,
        lambda: dijkstra(matrix, indices=range(1_000)),
        None,
        lambda: {"distance": round(dijkstra(matrix, indices=0)[size.nodes // 2])},
    )


#: Every pair of two acquaintances: some millions.
PAIRS = f"PREFIX : <{EX}> SELECT (COUNT(*) AS ?n) {{ ?a :knows ?b . ?c :knows ?d FILTER(?a != ?d) }}"
PERSONS = f"PREFIX : <{EX}> SELECT (COUNT(?age) AS ?n) {{ ?a :age ?age }}"


@way("stop", "**Chronograph**: a SPARQL query with millions of rows", CHRONOGRAPH)
def _(size: Size) -> Result:
    import chronograph as cg
    from chronograph import rdf, sparql

    size = lasting(size)
    graph = rdf.parse(company(size), "turtle")

    def limited(seconds: float) -> object:
        with cg.cancellation(timeout=seconds):
            return sparql.query(graph, PAIRS)

    return stopped(
        size,
        lambda: sparql.query(graph, PAIRS),
        limited,
        lambda: {"persons": int(sparql.query(graph, PERSONS).rows[0][0].split('"')[1])},
    )


@way("stop", "Oxigraph (pyoxigraph): the same", "pyoxigraph")
def _(size: Size) -> Result:
    import pyoxigraph as ox

    size = lasting(size)
    store = ox.Store()
    store.load(company(size).encode(), ox.RdfFormat.TURTLE)
    return stopped(
        size,
        lambda: [*store.query(PAIRS)],
        None,
        lambda: {"persons": int(next(iter(store.query(PERSONS)))[0].value)},
    )


@way("stop", "rdflib: the same", "rdflib")
def _(size: Size) -> Result:
    import rdflib

    size = lasting(size)
    graph = rdflib.Graph()
    graph.parse(data=company(size), format="turtle")
    return stopped(
        size,
        lambda: [*graph.query(PAIRS)],
        None,
        lambda: {"persons": int(next(iter(graph.query(PERSONS)))[0])},
    )


# --- one graph that does not change ---------------------------------------------------------------------

Tasks = dict[str, tuple[Callable[[], Any], Callable[[Any], object]]]
"""What is computed, and how its result becomes the answer."""


def undirected(size: Size) -> dict[Arc, int]:
    pairs: dict[Arc, int] = {}
    for (u, v), w in network(size).items():
        pairs.setdefault((min(u, v), max(u, v)), w)
    return pairs


def measured(tasks: Tasks) -> Result:
    """The best of three runs of each task."""
    answers, measures = {}, {}
    for what, (run, answer) in tasks.items():
        times = []
        for _ in range(3):
            start = time.perf_counter()
            found = run()
            times.append(time.perf_counter() - start)
        answers[what] = answer(found)
        measures[what] = min(times) * 1e3
    return answers, dict(measures)


def networkx_calls(size: Size, backend: str | None = None, *, kept: bool = False, only: int | None = None) -> Result:
    """What a program for NetworkX calls. With `kept`, the graph has been converted by an earlier call. `only` so many
    of the calls have an implementation in the backend."""
    import networkx as nx

    nx.config.warnings_to_ignore.add("cache")
    g = networkx_network(size)

    def call(function: Any, **arguments: Any) -> Callable[[], Any]:
        def run() -> Any:
            if not kept:
                g.__networkx_cache__.clear()
            return function(g, backend=backend, **arguments)

        return run

    tasks: Tasks = {
        "betweenness from 100 nodes, ms": (
            call(nx.betweenness_centrality, k=min(100, size.nodes), seed=1),
            lambda x: top(x.values()),
        ),
        "PageRank, ms": (call(nx.pagerank), lambda x: top(x.values())),
        "all distances from a node, ms": (
            call(nx.single_source_dijkstra_path_length, source=0),
            lambda x: reached(x.values()),
        ),
    }
    offered = dict(itertools.islice(tasks.items(), only))
    if kept:
        for run, _ in offered.values():
            run()
    answers, measures = measured(offered)
    return answers, {what: measures.get(what) for what in tasks}


@way("networkx", '**Chronograph**: `backend="chronograph"`, the first call', CHRONOGRAPH, "networkx")
def _(size: Size) -> Result:
    return networkx_calls(size, "chronograph")


@way("networkx", "Chronograph: the same call again, for the same graph", CHRONOGRAPH, "networkx")
def _(size: Size) -> Result:
    return networkx_calls(size, "chronograph", kept=True)


@way("networkx", 'nx-parallel: `backend="parallel"`, a process for each processor', "nx-parallel", "networkx")
def _(size: Size) -> Result:
    return networkx_calls(size, "parallel", only=1)


@way("networkx", "NetworkX by itself", "networkx")
def _(size: Size) -> Result:
    return networkx_calls(size)


def reached(values: Any) -> list[int]:
    """How many nodes have been reached, and the sum of their distances."""
    found = [int(d) for d in values if d < 1e300]
    return [len(found), sum(found)]


def by_layer(layers: Any) -> list[int]:
    """The same, where the nodes come by their distances."""
    return [sum(map(len, layers)), sum(i * len(layer) for i, layer in enumerate(layers))]


def groups(found: Any) -> list[int]:
    return sorted((len(group) for group in found), reverse=True)[:20]


def counted(labels: Any) -> list[int]:
    count: defaultdict[int, int] = defaultdict(int)
    for label in labels:
        count[label] += 1
    return sorted(count.values(), reverse=True)[:20]


def top(scores: Any) -> list[float]:
    return sorted((round(float(x), 5) for x in scores), reverse=True)[:5]


STATIC = {
    "BFS": "breadth-first search, all levels",
    "Dijkstra": "Dijkstra, all distances",
    "SCC": "strongly connected components",
    "PageRank": "PageRank to 10⁻⁹",
    "CC": "connected components",
    "cores": "core numbers",
    "triangles": "number of triangles",
    "MST": "minimum spanning tree",
    "bridges": "bridges",
    "flow": "maximum flow between two nodes",
}


@way("static", "**Chronograph**", CHRONOGRAPH)
def _(size: Size) -> Result:
    import chronograph as cg
    from chronograph import algorithms

    d = chronograph_network(size)
    u = cg.from_edges(
        ((name(a), name(b), w) for (a, b), w in undirected(size).items()),
        directed=False,
        nodes=map(name, range(size.nodes)),
    )
    far = name(size.nodes // 2)
    # The functions of the library. The indexes, which are made to move to other versions, take somewhat longer.
    return measured(
        {
            "BFS": (
                lambda: algorithms.single_source_shortest_path_length(d, "n0", weighted=False),
                lambda x: reached(x.values()),
            ),
            "Dijkstra": (
                lambda: algorithms.single_source_shortest_path_length(d, "n0"),
                lambda x: reached(x.values()),
            ),
            "SCC": (lambda: algorithms.strongly_connected_components(d), groups),
            "PageRank": (lambda: cg.pagerank(d, tolerance=1e-9).scores, lambda x: top(x.values())),
            "CC": (lambda: algorithms.connected_components(u), groups),
            "cores": (lambda: algorithms.core_number(u), lambda x: counted(x.values())),
            "triangles": (lambda: algorithms.triangles(u), lambda x: sum(x.values()) // 3),
            "MST": (lambda: algorithms.minimum_spanning_forest(u), lambda x: sum(w for _, _, w in x)),
            "bridges": (lambda: algorithms.bridges(u), len),
            "flow": (lambda: algorithms.maximum_flow_value(d, "n0", far), int),
        }
    )


@way("static", "rustworkx", "rustworkx")
def _(size: Size) -> Result:
    import rustworkx as rx

    d = rustworkx_network(size)
    u = rx.PyGraph(multigraph=False)
    u.add_nodes_from(range(size.nodes))
    u.add_edges_from([(a, b, w) for (a, b), w in undirected(size).items()])

    def three(u: Any) -> int:
        return int(sum(rx.core_number(u).values()) and rx.transitivity(u) * _open(size) / 3 + 0.5)

    return measured(
        {
            "BFS": (lambda: rx.digraph_bfs_layers(d, [0]), by_layer),
            "Dijkstra": (
                lambda: rx.digraph_dijkstra_shortest_path_lengths(d, 0, float),
                # (It leaves out the node itself, or a way back to it is the distance.)
                lambda x: reached([v for k, v in x.items() if k] + [0]),
            ),
            "SCC": (lambda: rx.strongly_connected_components(d), groups),
            "PageRank": (lambda: rx.pagerank(d, tol=1e-9), lambda x: top(x.values())),
            "CC": (lambda: rx.connected_components(u), groups),
            "cores": (lambda: rx.core_number(u), lambda x: counted(x.values())),
            "triangles": (lambda: rx.transitivity(u), lambda x: round(x * _open(size) / 3)),
            "MST": (
                lambda: rx.minimum_spanning_edges(u, weight_fn=float),
                lambda x: int(sum(w for _, _, w in x)),
            ),
            "bridges": (lambda: rx.bridges(u), len),
        }
    )


def _open(size: Size) -> int:
    """The pairs of neighbours of every node, of which the transitivity is the closed part."""
    degree: defaultdict[int, int] = defaultdict(int)
    for a, b in undirected(size):
        degree[a] += 1
        degree[b] += 1
    return sum(n * (n - 1) // 2 for n in degree.values())


@way("static", "igraph", "igraph")
def _(size: Size) -> Result:
    import igraph as ig

    d = igraph_network(size)
    u = ig.Graph(size.nodes, list(undirected(size)))
    u.es["weight"] = list(undirected(size).values())
    far = size.nodes // 2
    return measured(
        {
            "BFS": (lambda: d.distances(0)[0], reached),
            "Dijkstra": (lambda: d.distances(0, weights="weight")[0], reached),
            "SCC": (lambda: d.connected_components(mode="strong"), groups),
            "PageRank": (lambda: d.pagerank(), top),
            "CC": (lambda: u.connected_components(), groups),
            "cores": (lambda: u.coreness(), counted),
            "triangles": (lambda: u.transitivity_undirected(), lambda x: round(x * _open(size) / 3)),
            "MST": (lambda: u.spanning_tree(weights="weight"), lambda x: int(sum(x.es["weight"]))),
            "bridges": (lambda: u.bridges(), len),
            "flow": (lambda: d.maxflow_value(0, far, capacity="weight"), round),
        }
    )


@way("static", "NetworKit", "networkit")
def _(size: Size) -> Result:
    import networkit as nk

    d = networkit_network(size)
    plain = nk.graph.Graph(d, weighted=False, directed=True)
    u = nk.Graph(size.nodes, weighted=True)
    for (a, b), w in undirected(size).items():
        u.addEdge(a, b, w)
    unweighted = nk.graph.Graph(u, weighted=False, directed=False)
    # (The flow and the triangles need numbers for the edges.)
    d.indexEdges()
    unweighted.indexEdges()

    def done(algorithm: Any) -> Any:
        algorithm.run()
        return algorithm

    return measured(
        {
            "BFS": (lambda: done(nk.distance.BFS(plain, 0, storePaths=False)).getDistances(asarray=True), reached),
            "Dijkstra": (
                lambda: done(nk.distance.Dijkstra(d, 0, storePaths=False)).getDistances(asarray=True),
                reached,
            ),
            "SCC": (lambda: done(nk.components.StronglyConnectedComponents(d)).getComponents(), groups),
            "PageRank": (lambda: done(nk.centrality.PageRank(plain, 0.85, 1e-9)).scores(asarray=True), top),
            "CC": (lambda: done(nk.components.ConnectedComponents(u)).getComponents(), groups),
            "cores": (lambda: done(nk.centrality.CoreDecomposition(u)).scores(asarray=True), counted),
            "triangles": (
                lambda: done(nk.sparsification.TriangleEdgeScore(unweighted)).scores(),
                lambda x: int(sum(x)) // 3,
            ),
            "MST": (lambda: done(nk.graph.KruskalMSF(u)).getTotalWeight(), round),
            "bridges": (
                lambda: done(nk.components.BiconnectedComponents(u)).getComponents(),
                lambda x: sum(len(component) == 2 for component in x),
            ),
            "flow": (lambda: done(nk.flow.EdmondsKarp(d, 0, size.nodes // 2)).getMaxFlow(), round),
        }
    )


# --- running and comparing ------------------------------------------------------------------------------


def agree(a: object, b: object) -> bool:
    """Whether two answers are the same, floats up to rounding."""
    if isinstance(a, dict) and isinstance(b, dict):
        return a.keys() == b.keys() and all(agree(a[key], b[key]) for key in a)
    if isinstance(a, list) and isinstance(b, list):
        return len(a) == len(b) and all(map(agree, a, b))
    if isinstance(a, float) or isinstance(b, float):
        return (
            isinstance(a, int | float) and isinstance(b, int | float) and math.isclose(a, b, rel_tol=1e-3, abs_tol=2e-5)
        )
    return a == b


def tasks(answer: object) -> dict[str, object]:
    """The answers of a way by their tasks. One that is a dict has several: not every tool can do all of them."""
    return answer if isinstance(answer, dict) else {"": answer}


def installed(distribution: str) -> str | None:
    try:
        return importlib.metadata.version(distribution)
    except importlib.metadata.PackageNotFoundError:
        if distribution == CHRONOGRAPH and importlib.util.find_spec("chronograph"):
            # A build that is only on the path (scripts/dev_python.py).
            return str(importlib.import_module("chronograph").__version__)
        return None


def git_version() -> str:
    git = shutil.which("git")
    return subprocess.run([git, "--version"], capture_output=True, text=True).stdout.split()[2] if git else "none"


def measure(chosen: Way, size: str) -> dict[str, Any]:
    """Runs a way in a process of its own."""
    command = [sys.executable, "-X", "utf8", str(Path(__file__).resolve()), "--size", size]
    with tempfile.TemporaryDirectory() as directory:
        out = Path(directory, "result.json")
        done = subprocess.run([*command, "--worker", str(WAYS.index(chosen)), "--out", str(out)])
        if done.returncode:
            raise SystemExit(f"{chosen.job}: {chosen.label} failed with status {done.returncode}")
        found: dict[str, Any] = json.loads(out.read_text(encoding="utf-8"))
        return found


def machine() -> dict[str, str]:
    cpu = platform.processor() or platform.machine()
    if sys.platform == "linux":
        lines = Path("/proc/cpuinfo").read_text().splitlines()
        cpu = next((line.partition(":")[2].strip() for line in lines if line.startswith("model name")), cpu)
    return {
        "date": datetime.date.today().isoformat(),
        "system": f"{platform.system()} {platform.machine()}",
        "cpu": f"{cpu}, {os.cpu_count()} logical processors",
        "python": platform.python_version(),
        "commit": os.environ.get("GITHUB_SHA", "")[:8],
    }


def run(args: argparse.Namespace) -> int:
    chosen = [w for w in WAYS if not args.jobs or w.job in args.jobs]
    tools = {tool: installed(tool) for tool in sorted({tool for w in WAYS for tool in w.needs})}
    missing = sorted({tool for w in chosen for tool in w.needs if tools[tool] is None})
    if missing and (args.require or CHRONOGRAPH in missing):
        print(f"not installed: {', '.join(missing)}", file=sys.stderr)
        return 1
    if missing:
        print(f"left out, not installed: {', '.join(missing)}")
    chosen = [w for w in chosen if not set(w.needs) & set(missing)]
    found: dict[Way, list[Measures]] = defaultdict(list)
    answers: dict[tuple[str, str], tuple[str, object]] = {}
    for turn in range(args.runs):
        for w in chosen if turn % 2 == 0 else reversed(chosen):
            result = measure(w, args.size)
            found[w].append(result["measures"])
            for task, answer in tasks(result["answer"]).items():
                label, expected = answers.setdefault((w.job, task), (w.label, answer))
                if not agree(expected, answer):
                    print(f"{w.job}: {w.label!r} and {label!r} give different answers {task}", file=sys.stderr)
                    return 1
            wrong = [case for case, word in result["measures"].items() if word not in ("right", "reported")]
            if w.job == "merges" and CHRONOGRAPH in w.needs and wrong:
                print(f"{w.job}: {w.label!r} gets this wrong: {'; '.join(wrong)}", file=sys.stderr)
                return 1
            shown = ", ".join(
                f"{k}: {v if isinstance(v, str) or v is None else round(v, 4)}" for k, v in found[w][-1].items()
            )
            print(f"[{turn + 1}/{args.runs}] {w.job}: {w.label}: {shown}", flush=True)

    def middle(values: list[float | str | None]) -> float | str | None:
        numbers = [v for v in values if isinstance(v, int | float)]
        return statistics.median(numbers) if numbers else values[0]

    results = [
        {"job": w.job, "way": w.label, "measures": {key: middle([m[key] for m in runs]) for key in runs[0]}}
        for w, runs in ((w, found[w]) for w in chosen)
    ]
    directory = ROOT / "build" / "bench" / (args.run_id or f"alternatives-{args.size}")
    directory.mkdir(parents=True, exist_ok=True)
    tools["git"] = git_version()
    record = {
        "size": args.size,
        "sizes": vars(SIZES[args.size]),
        "runs": args.runs,
        "machine": machine(),
        "tools": tools,
        "results": results,
    }
    (directory / "results.json").write_text(json.dumps(record, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    parts = [f"### {JOBS[job]}\n\n{table}" for job, table in all_tables(record).items()]
    tables = "\n\n".join([summary(record), *parts])
    (directory / "tables.md").write_text(tables + "\n", encoding="utf-8")
    print(f"\n{tables}\n\nwritten to {directory}")
    return 0


# --- the page ---------------------------------------------------------------------------------------------


def shown(value: float | str | None) -> str:
    if value is None:
        return "\N{EN DASH}"
    if isinstance(value, str):
        return value
    if value >= 99.95:
        return f"{value:,.0f}"
    return f"{value:.{max(0, 1 - math.floor(math.log10(value)))}f}" if value > 0 else "0"


def all_tables(record: dict[str, Any]) -> dict[str, str]:
    """A table for each job: a row per way, or for the outcomes of merges and the many static algorithms a column."""
    out = {}
    for job in JOBS:
        rows = [r for r in record["results"] if r["job"] == job]
        if not rows:
            continue
        columns = list(dict.fromkeys(key for r in rows for key in r["measures"]))
        if job in ("merges", "static"):
            head = ["The two branches" if job == "merges" else "ms", *(r["way"] for r in rows)]
            titles = STATIC if job == "static" else {}
            body = [[titles.get(key, key), *(shown(r["measures"].get(key)) for r in rows)] for key in columns]
        else:
            head = ["", *columns]
            body = [[r["way"], *(shown(r["measures"].get(key)) for key in columns)] for r in rows]
        lines = [head, ["---", *["---:" if job != "merges" else "---"] * (len(head) - 1)], *body]
        out[job] = "\n".join("| " + " | ".join(line) + " |" for line in lines)
    return out


#: What the summary shows: a job, one of its measures, and what that is in words.
SUMMARY = (
    ("scenarios", "a scenario, ms", "A what-if scenario: ten changes to a network, and which distances they change"),
    ("stream", "a change, µs", "One change of a stream, and a distance after it"),
    ("versions", "a version, KiB", "Memory for one more version"),
    ("versions", "a diff, ms", "What has changed between two versions"),
    ("shared", "a version, ms", "Another version in a repository on disk"),
    ("networkx", "betweenness from 100 nodes, ms", "Code for NetworkX as it is: betweenness from 100 nodes"),
    ("answers", "the answer after it, ms", "The answer of a SPARQL query after a change"),
    ("patterns", "the answer after it, ms", "The answer of a Cypher query after a change"),
    ("reasoning", "the answer after it, ms", "All inferences (OWL 2 RL) after a change"),
    ("validation", "the answer after it, ms", "A SHACL report after a change"),
    ("rdf", "reading Turtle, ms", "Reading a Turtle file"),
    ("static", "Dijkstra", "All distances in a graph that does not change"),
    ("static", "PageRank", "PageRank of a graph that does not change"),
)


def rounded(ratio: float) -> float:
    """Two significant digits: a ratio of two times does not say more."""
    return float(f"{ratio:.2g}")


def summary(record: dict[str, Any]) -> str:
    """Chronograph beside the best of the others, also where that is the better one."""
    lines = ["| | Chronograph | The best of the others | |", "| --- | ---: | ---: | --- |"]
    for job, key, title in SUMMARY:
        rows = [(r["way"], r["measures"][key]) for r in record["results"] if r["job"] == job and key in r["measures"]]
        own = [value for label, value in rows if label.startswith("**Chronograph**")]
        others = [(value, label) for label, value in rows if "Chronograph" not in label]
        if not own or not others:
            continue
        value, label = min(others)
        ratio, unit = value / own[0], "ms" if job == "static" else key.rpartition(", ")[2]
        better = f"**{shown(rounded(ratio))} times** less" if ratio >= 1 else f"{shown(rounded(1 / ratio))} times more"
        tool = re.split(r"[:,(]", label)[0].strip()
        lines.append(f"| {title} | {shown(own[0])} {unit} | {tool}: {shown(value)} {unit} | {better} |")
    return "\n".join(lines)


def environment(record: dict[str, Any]) -> str:
    m = record["machine"]
    tools = ", ".join(f"{tool} {version}" for tool, version in record["tools"].items() if version)
    commit = f" at commit `{m['commit']}`" if m["commit"] else ""
    return (
        f"Measured on {m['date']}{commit}: {m['system']}, {m['cpu']}, CPython {m['python']}; medians of "
        f"{record['runs']} processes. Versions: {tools}."
    )


def update_docs(directory: Path) -> int:
    record = json.loads((directory / "results.json").read_text(encoding="utf-8"))
    parts = {**all_tables(record), "summary": summary(record), "environment": environment(record)}
    for page, names in {DOC: parts.keys(), ROOT / "README.md": ["summary"]}.items():
        text = page.read_text(encoding="utf-8")
        for part in names:
            start, end = f"<!-- ALTERNATIVES {part}:START -->", f"<!-- ALTERNATIVES {part}:END -->"
            if text.count(start) != 1 or text.count(end) != 1:
                print(f"{page.name} has no place for {part}", file=sys.stderr)
                return 1
            head, rest = text.split(start)
            text = f"{head}{start}\n{parts[part]}\n{end}{rest.split(end)[1]}"
        page.write_text(text, encoding="utf-8", newline="\n")
    return 0


def positive(text: str) -> int:
    if (number := int(text)) < 1:
        raise argparse.ArgumentTypeError("at least 1")
    return number


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--size", choices=SIZES, default="full")
    parser.add_argument("--runs", type=positive, default=1, help="processes for each way (default: 1)")
    parser.add_argument("--jobs", nargs="*", choices=JOBS, help="only these")
    parser.add_argument("--require", action="store_true", help="fail if a tool is not installed")
    parser.add_argument("--run-id", help="name of the directory under build/bench")
    parser.add_argument("--update-docs", type=Path, metavar="RUN", help="put the tables of a run into the page")
    parser.add_argument("--worker", type=int, help=argparse.SUPPRESS)
    parser.add_argument("--out", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    if args.update_docs:
        return update_docs(args.update_docs)
    if args.worker is not None:
        answer, measures = WAYS[args.worker].run(SIZES[args.size])
        args.out.write_text(json.dumps({"answer": answer, "measures": measures}), encoding="utf-8")
        return 0
    return run(args)


if __name__ == "__main__":
    sys.exit(main())
