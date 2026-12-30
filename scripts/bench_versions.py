#!/usr/bin/env python3
"""Two builds of the package beside each other: what has become slower, and what faster?

``OLD`` and ``NEW`` are Python interpreters, each of an environment in which one build is installed. About a hundred
operations from every part of the library run in new processes of both in turn. In a process an operation is repeated
for at least ``--time`` seconds and counts with its fastest repetition, with the garbage collector off. The table has
the median over the rounds, and the ratio of the two builds in each round from the smallest to the largest: a build
is slower or faster only where all rounds say so. An operation that one of the builds does not have is left out.

    uv venv old && uv pip install --python old --no-cache OLD.whl          # and the same for new and NEW.whl
    python scripts/bench_versions.py old/bin/python new/bin/python
    python scripts/bench_versions.py old/bin/python new/bin/python --only sparql --rounds 9

The answers are not compared: the tests do that. ``--rounds 1 --time 0 --require`` runs everything once and fails if a
build lacks an operation, which shows whether they all still work.
"""

from __future__ import annotations

import argparse
import atexit
import functools
import gc
import json
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

#: What is run, by its name: a function that makes the input and returns what is timed. If each repetition needs a
#: fresh argument, it returns a pair: what makes the argument, and what is timed with it.
Timed = Callable[..., object]
CASES: dict[str, Callable[[], Timed | tuple[Callable[[], object], Timed]]] = {}


def case(name: str) -> Callable[[Any], Any]:
    def add(make: Any) -> Any:
        assert name not in CASES
        CASES[name] = make
        return make

    return add


# --- graphs, versions and files ------------------------------------------------------------------------

NODES, EDGES = 5_000, 20_000


@functools.cache
def edges() -> list[tuple[str, str, int]]:
    """Random edges between all of the nodes, no two between the same ones."""
    rng = random.Random(7)
    found: dict[tuple[int, int], int] = {(i, (i + 1) % NODES): rng.randrange(1, 1000) for i in range(NODES)}
    while len(found) < EDGES:
        u, v = rng.randrange(NODES), rng.randrange(NODES)
        if u != v and (v, u) not in found:
            found.setdefault((u, v), rng.randrange(1, 1000))
    return [(f"n{u}", f"n{v}", w) for (u, v), w in found.items()]


@functools.cache
def network(directed: bool) -> Any:
    import chronograph as cg

    return cg.from_edges(edges(), directed=directed)


def nodes_only() -> Any:
    import chronograph as cg

    g = cg.Graph()
    g.add_nodes(f"n{i}" for i in range(NODES))
    return g


@functools.cache
def changed(directed: bool = True, count: int = 10, remove: bool = True) -> Any:
    """A version after so many changes of the network, half of them removals if there are any."""
    rng = random.Random(count)
    work, old = network(directed).branch(), rng.sample(edges(), count)
    have = {frozenset(e[:2]) for e in edges()}
    for i, (u, v, w) in enumerate(old):
        if remove and i % 2:
            work.remove_edge(u, v)
            continue
        while True:
            a, b = f"n{rng.randrange(NODES)}", f"n{rng.randrange(NODES)}"
            if a != b and frozenset((a, b)) not in have:
                have.add(frozenset((a, b)))
                work.add_edge(a, b, w)
                break
    return work.commit()


@case("graph: from_edges, 20,000")
def _() -> Any:
    import chronograph as cg

    given = edges()
    return lambda: cg.from_edges(given)


@case("graph: add_edges, 20,000")
def _() -> Any:
    given = edges()
    return nodes_only, lambda g: g.add_edges(given)


@case("graph: add_edge, one by one, 20,000")
def _() -> Any:
    given = edges()

    def run(g: Any) -> None:
        for u, v, w in given:
            g.add_edge(u, v, w)

    return nodes_only, run


@case("graph: remove_edges, 2,000")
def _() -> Any:
    base, given = network(True), [e[:2] for e in edges()[::10]]
    return base.branch, lambda g: g.remove_edges(given)


@case("graph: set_weights, 2,000")
def _() -> Any:
    base, given = network(True), [(u, v, w + 1) for u, v, w in edges()[::10]]
    return base.branch, lambda g: g.set_weights(given)


@case("graph: set_node_attr, 5,000")
def _() -> Any:
    base = network(True)

    def run(g: Any) -> None:
        for i in range(NODES):
            g.set_node_attr(f"n{i}", "x", i)

    return base.branch, run


@case("graph: branch, ten changes, commit")
def _() -> Any:
    base, given = network(True), edges()[::2000]

    def run() -> object:
        g = base.branch()
        for u, v, w in given:
            g.set_weight(u, v, w + 1)
        return g.commit()

    return run


@case("graph: neighbors of all nodes")
def _() -> Any:
    s = network(True)

    def run() -> int:
        return sum(len(s.neighbors(f"n{i}")) for i in range(NODES))

    return run


@case("graph: edges()")
def _() -> Any:
    return network(True).edges


@case("graph: diff after 100 changes")
def _() -> Any:
    import chronograph as cg

    a, b = network(True), changed(count=100)
    return lambda: cg.diff(a, b)


@case("graph: diff_by_content")
def _() -> Any:
    import chronograph as cg

    a, b = network(True), cg.from_edges(edges()[:-100])
    return lambda: cg.diff_by_content(a, b)


@case("graph: merge of 100 and 60 changes")
def _() -> Any:
    import chronograph as cg

    a, b = changed(count=100), changed(count=60, remove=False)
    return lambda: cg.merge(a, b)


@case("graph: content_digest")
def _() -> Any:
    from_bytes, data = type(network(True)).from_bytes, network(True).to_bytes()
    return lambda: from_bytes(data), lambda s: s.content_digest()


@functools.cache
def scratch() -> Path:
    directory = tempfile.TemporaryDirectory(prefix="chronograph bench ")
    atexit.register(directory.cleanup)
    return Path(directory.name)


@case("files: to_bytes")
def _() -> Any:
    return network(True).to_bytes


@case("files: from_bytes")
def _() -> Any:
    from_bytes, data = type(network(True)).from_bytes, network(True).to_bytes()
    return lambda: from_bytes(data)


@case("files: a repository stores 50 commits")
def _() -> Any:
    import chronograph as cg

    s = network(True)
    for i in range(50):
        g = s.branch()
        g.set_weight(*edges()[i])
        s = g.commit(str(i))
    where, number = scratch() / "stores", iter(range(10**9))

    def make() -> Any:
        shutil.rmtree(where, ignore_errors=True)
        return cg.Repository.init(where / str(next(number)))

    return make, lambda repository: repository.store(s)


@case("files: a repository loads 50 commits")
def _() -> Any:
    import chronograph as cg

    s = network(True)
    for i in range(50):
        g = s.branch()
        g.set_weight(*edges()[i])
        s = g.commit(str(i))
    where = scratch() / "repository"
    commit = cg.Repository.init(where).store(s)
    return lambda: cg.Repository(where), lambda repository: repository.load(commit)


# --- indexes -------------------------------------------------------------------------------------------

INDEXES: dict[str, tuple[bool, Callable[[Any, Any], Any]]] = {
    "sssp": (True, lambda cg, s: cg.sssp(s, "n0", policy="dynamic")),
    "connectivity": (False, lambda cg, s: cg.connectivity(s, policy="dynamic")),
    "strong_components": (True, lambda cg, s: cg.strong_components(s, policy="dynamic")),
    "triangles": (False, lambda cg, s: cg.triangles(s, policy="dynamic")),
    "core_numbers": (False, lambda cg, s: cg.core_numbers(s, policy="dynamic")),
    "max_flow": (True, lambda cg, s: cg.max_flow(s, "n0", "n2500", policy="dynamic")),
    "spanning_forest": (False, lambda cg, s: cg.spanning_forest(s, policy="dynamic")),
    "dominators": (True, lambda cg, s: cg.dominators(s, "n0", policy="dynamic")),
    "pagerank_index": (True, lambda cg, s: cg.pagerank_index(s)),
    "local_index": (True, lambda cg, s: cg.local_index(s, lambda s, n: len(s.neighbors(n)))),
}


def add_index(name: str, directed: bool, make: Callable[[Any, Any], Any]) -> None:
    def build() -> Any:
        import chronograph as cg

        s = network(directed)
        return lambda: make(cg, s)

    def follow(remove: bool) -> Callable[[], Any]:
        def make_case() -> Any:
            import chronograph as cg

            index, after = make(cg, network(directed)), changed(directed, remove=remove)
            return lambda: index.at(after)

        return make_case

    case(f"indexes: {name}, build")(build)
    case(f"indexes: {name}, ten insertions")(follow(False))
    case(f"indexes: {name}, removals too")(follow(True))


for _name, (_directed, _make) in INDEXES.items():
    add_index(_name, _directed, _make)


# --- queries -------------------------------------------------------------------------------------------


@functools.cache
def company() -> Any:
    """People with a name, an age and a city, who know and lead each other."""
    import chronograph as cg

    rng = random.Random(3)
    g = cg.Graph()
    for i in range(2_000):
        attrs = {"labels": ["Person"], "name": f"P{i}", "age": rng.randrange(18, 80), "city": f"C{rng.randrange(40)}"}
        g.add_node(f"p{i}", attrs)
    for i in range(1, 2_000):
        g.add_edge(f"p{i}", f"p{rng.randrange(i)}", 1, {"type": "REPORTS_TO"})
    for _ in range(6_000):
        u, v = rng.sample(range(2_000), 2)
        if not g.has_edge(f"p{u}", f"p{v}"):
            g.add_edge(f"p{u}", f"p{v}", 1, {"type": "KNOWS"})
    return g.commit()


QUERIES = {
    "two steps": "MATCH (a:Person {name: 'P7'})-[:KNOWS]->(b)-[:KNOWS]->(c) RETURN c.name ORDER BY c.name",
    "a filter": "MATCH (a:Person) WHERE a.age > 60 AND a.city = 'C3' RETURN a.name",
    "a join over all": "MATCH (a:Person)-[:KNOWS]->(b)-[:KNOWS]->(a) RETURN count(*) AS n",
    "groups": "MATCH (a:Person) RETURN a.city AS city, count(*) AS n, avg(a.age) AS age ORDER BY city",
    "a chain": "MATCH (a:Person {name: 'P1999'})-[:REPORTS_TO*]->(b) RETURN count(b) AS n",
}
for _name, _text in QUERIES.items():

    def _query(text: str = _text) -> Any:
        import chronograph as cg

        s = company()
        return lambda: cg.query(s, text)

    case(f"cypher: {_name}")(_query)


@case("cypher: a standing query follows")
def _() -> Any:
    import chronograph as cg

    s = company()
    standing = cg.standing_query(s, QUERIES["groups"], policy="dynamic")
    g = s.branch()
    g.set_node_attr("p5", "age", 33)
    after = g.commit()
    return lambda: standing.at(after)


@case("cypher: MERGE and SET, 100 rows")
def _() -> Any:
    import chronograph as cg

    s = company()
    text = "UNWIND range(1, 100) AS i MERGE (a {id: 'new' + toString(i)}) SET a.size = i"
    return s.branch, lambda g: cg.execute(g, text)


# --- RDF, SPARQL, reasoning and shapes -----------------------------------------------------------------


@functools.cache
def triples(count: int = 1_000) -> str:
    """People, their names, ages and friends, in N-Triples."""
    rng, ex, xsd = random.Random(5), "http://ex/", "http://www.w3.org/2001/XMLSchema#"
    rdf_type = "<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>"
    out = []
    for i in range(count):
        p = f"<{ex}p{i}>"
        out.append(f"{p} {rdf_type} <{ex}{rng.choice(('Person', 'Employee', 'Boss'))}> .")
        out.append(f'{p} <{ex}name> "Name {i}" .')
        out.append(f'{p} <{ex}age> "{rng.randrange(18, 80)}"^^<{xsd}integer> .')
        out.append(f'{p} <{ex}note> "about {i}"@en .')
        out += [f"{p} <{ex}knows> <{ex}p{rng.randrange(count)}> ." for _ in range(3)]
        out.append(f"{p} <{ex}address> _:a{i} .")
        out.append(f'_:a{i} <{ex}city> "City {rng.randrange(50)}" .')
    return "\n".join(dict.fromkeys(out)) + "\n"


ONTOLOGY = """
@prefix : <http://ex/> . @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
:Boss rdfs:subClassOf :Employee . :Employee rdfs:subClassOf :Person . :Person rdfs:subClassOf :Agent .
:knows a owl:SymmetricProperty ; rdfs:domain :Person ; rdfs:range :Person . :address rdfs:range :Place .
"""
SHAPES = """
@prefix : <http://ex/> . @prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
:S sh:targetClass :Person ;
  sh:property [ sh:path :name ; sh:minCount 1 ; sh:pattern "^Name [0-9]+$" ] ;
  sh:property [ sh:path :age ; sh:datatype xsd:integer ; sh:minInclusive 20 ] ;
  sh:property [ sh:path :knows ; sh:minCount 2 ; sh:nodeKind sh:IRI ] ;
  sh:property [ sh:path ( :address :city ) ; sh:minCount 1 ] .
"""


@functools.cache
def people() -> Any:
    from chronograph import rdf

    g = rdf.parse(triples(), "ntriples").branch()
    rdf.append_into(g, ONTOLOGY, "turtle")
    return g.commit()


@functools.cache
def later() -> Any:
    from chronograph import sparql

    g = people().branch()
    sparql.update(
        g, "PREFIX : <http://ex/> DELETE DATA { :p1 a :Boss, :Employee, :Person } ; INSERT DATA { :p1 a :Boss }"
    )
    sparql.update(g, "PREFIX : <http://ex/> DELETE WHERE { :p2 :name ?n } ; INSERT DATA { :p3 :knows :p4, :p5 }")
    return g.commit()


FORMATS = ("ntriples", "turtle", "rdfxml", "jsonld")
for _format in FORMATS:

    def _parse(format: str = _format) -> Any:
        from chronograph import rdf

        text = rdf.serialize(people(), format)
        return lambda: rdf.parse(text, format)

    def _write(format: str = _format) -> Any:
        from chronograph import rdf

        s = people()
        return lambda: rdf.serialize(s, format)

    case(f"rdf: read {_format}")(_parse)
    case(f"rdf: write {_format}")(_write)


@case("rdf: canonicalize")
def _() -> Any:
    from chronograph import rdf

    text = triples()
    return lambda: rdf.canonicalize(text, "ntriples")


SPARQL = {
    "a star": 'SELECT ?n ?a { ?p a :Employee ; :name ?n ; :age ?a ; :address/:city "City 7" }',
    "a filter": "SELECT ?p { ?p :age ?a ; :name ?n FILTER(?a > 70 && REGEX(?n, '9$')) }",
    "OPTIONAL and ORDER BY": "SELECT ?p ?c { ?p a :Boss OPTIONAL { ?p :address [ :city ?c ] } } ORDER BY ?c ?p",
    "groups": "SELECT ?c (COUNT(?p) AS ?n) (AVG(?a) AS ?m) { ?p :age ?a ; :address/:city ?c } GROUP BY ?c",
    "a path": "SELECT (COUNT(?x) AS ?n) { :p1 :knows+ ?x }",
}
for _name, _text in SPARQL.items():

    def _sparql(text: str = "PREFIX : <http://ex/> " + _text) -> Any:
        from chronograph import sparql

        s = people()
        return lambda: sparql.query(s, text)

    case(f"sparql: {_name}")(_sparql)


@case("sparql: a standing query follows")
def _() -> Any:
    from chronograph import sparql

    standing = sparql.standing_query(people(), "PREFIX : <http://ex/> " + SPARQL["groups"], policy="dynamic")
    after = later()
    return lambda: standing.at(after)


@case("sparql: update, 1,000 rows")
def _() -> Any:
    from chronograph import sparql

    s = people()
    text = "PREFIX : <http://ex/> DELETE { ?p :name ?n } INSERT { ?p :label ?n } WHERE { ?p :name ?n }"
    return s.branch, lambda g: sparql.update(g, text)


REACH = """
reach(X, Y) :- edge(X, Y).
reach(X, Z) :- reach(X, Y), edge(Y, Z).
far(X, N) :- node(X), N = count : { reach(X, _) }.
"""


@functools.cache
def tree() -> tuple[Any, Any]:
    from chronograph import generators

    s = generators.gnm_random_graph(300, 330, seed=4, directed=True)
    g = s.branch()
    g.remove_edge(*next(iter(s.edges()))[:2])
    return s, g.commit()


@case("datalog: reachability")
def _() -> Any:
    import chronograph as cg

    s, _after = tree()
    return lambda: cg.datalog(s, REACH)


@case("datalog: reachability after a removal")
def _() -> Any:
    import chronograph as cg

    s, after = tree()
    index = cg.datalog(s, REACH, policy="dynamic")
    return lambda: index.at(after)


@case("ontology: reasoner")
def _() -> Any:
    from chronograph import ontology

    s = people()
    return lambda: ontology.reasoner(s)


@case("ontology: the reasoner follows")
def _() -> Any:
    from chronograph import ontology

    reasoner, after = ontology.reasoner(people(), policy="dynamic"), later()
    return lambda: reasoner.at(after)


@case("ontology: align two ontologies")
def _() -> Any:
    from chronograph import ontology

    pair = ontology.generate_pair(3, classes=200)
    return lambda: ontology.align(pair.a, pair.b)


@case("shacl: validate")
def _() -> Any:
    from chronograph import shacl

    s, shapes = people(), shacl.Shapes(SHAPES)
    return lambda: shacl.validator(s, shapes)


@case("shacl: the validator follows")
def _() -> Any:
    from chronograph import shacl

    validator, after = shacl.validator(people(), shacl.Shapes(SHAPES), policy="dynamic"), later()
    return lambda: validator.at(after)


# --- algorithms ----------------------------------------------------------------------------------------


def algorithm(name: str, make: Callable[[Any, Any], Any], title: str | None = None) -> None:
    """``make(algorithms, generators)`` returns what is timed."""

    def run() -> Any:
        from chronograph import algorithms, generators

        return make(algorithms, generators) if hasattr(algorithms, name) else None

    case(f"algorithms: {title or name}")(run)


def on(name: str, *args: Any, graph: str = "undirected", **options: Any) -> None:
    def make(a: Any, g: Any) -> Any:
        s = {
            "directed": lambda: network(True),
            "undirected": lambda: network(False),
            "small": lambda: g.gnm_random_graph(300, 1_200, seed=2),
            "one way": lambda: g.gnm_random_graph(300, 3_000, seed=2, directed=True),
            "communities": lambda: g.planted_partition_graph(8, 40, 0.3, 0.01, seed=5),
            "grid": lambda: g.grid_2d_graph(40, 40),
        }[graph]()
        f = getattr(a, name)

        def run() -> object:
            found = f(s, *args, **options)
            return list(found) if hasattr(found, "__next__") else found

        return run

    algorithm(name, make)


def large_flow(algorithms: Any, _: Any) -> Any:
    import chronograph as cg

    rng = random.Random(4)
    arcs = {(rng.randrange(20_000), rng.randrange(20_000)): rng.randint(1, 999) for _ in range(120_000)}
    s = cg.from_edges([(f"n{u}", f"n{v}", w) for (u, v), w in arcs.items() if u != v], directed=True)
    return lambda: algorithms.maximum_flow_value(s, "n0", "n10000")


def large_forest(algorithms: Any, _: Any) -> Any:
    import chronograph as cg

    rng = random.Random(4)
    weights = {tuple(sorted(rng.sample(range(20_000), 2))): rng.randint(1, 999) for _ in range(120_000)}
    g = cg.Graph(directed=False)
    g.add_edges([(f"n{u}", f"n{v}", w) for (u, v), w in weights.items()])
    s = g.commit()
    return lambda: algorithms.minimum_spanning_forest(s)


on("single_source_dijkstra", "n0", graph="directed")
on("all_pairs_shortest_path_length", graph="small")
on("betweenness_centrality", graph="small")
on("closeness_centrality", graph="small")
on("eigenvector_centrality")
on("clustering")
on("k_truss", 3)
on("louvain_communities", graph="communities")
on("leiden_communities", graph="communities")
on("connected_components")
on("biconnected_components")
on("greedy_color")
on("find_cliques", graph="communities")
on("maximal_matching")
on("edge_connectivity", graph="one way")
on("gomory_hu_tree", graph="small")
on("max_weight_matching", graph="small")
on("minimum_cut", "n0", "n2500", graph="directed")
on("minimum_spanning_edges")
algorithm("minimum_spanning_forest", large_forest, "minimum_spanning_forest, 120,000 edges")
algorithm("maximum_flow_value", large_flow, "maximum_flow_value, 120,000 edges")
on("spring_layout", graph="small")
on("weisfeiler_lehman_graph_hash")
on("check_planarity", graph="grid")
on("condensation", graph="directed")
on("pagerank", graph="directed")


@case("programs: transport from 20 to 30")
def _() -> Any:
    from chronograph import algorithms

    rng = random.Random(1)
    costs = [rng.randrange(1, 50) for _ in range(600)]
    rows: list[Any] = [({i * 30 + j: 1 for j in range(30)}, "<=", 60) for i in range(20)]
    rows += [({i * 30 + j: 1 for i in range(20)}, ">=", rng.randrange(10, 40)) for j in range(30)]
    return lambda: algorithms.linear_program(costs, rows)


@case("programs: flows of ten commodities")
def _() -> Any:
    from chronograph import algorithms, generators

    s = generators.grid_2d_graph(8, 8)
    nodes, rng = sorted(s.nodes()), random.Random(6)
    pairs = [(*rng.sample(nodes, 2), 1) for _ in range(10)]
    return lambda: algorithms.multicommodity_flow(s, pairs)


# --- measuring -----------------------------------------------------------------------------------------


def measure(only: str, seconds: float) -> dict[str, float | None]:
    """The fastest repetition of each operation in seconds, ``None`` if this build does not have it."""
    out: dict[str, float | None] = {}
    clock = time.perf_counter
    for name, make in CASES.items():
        if only not in name:
            continue
        try:
            made = make()
            if made is None:
                raise AttributeError(name)
            fresh, run = made if isinstance(made, tuple) else (None, made)
            best, spent, count = float("inf"), 0.0, 0
            gc.collect()
            gc.disable()
            while count < 1 or (spent < seconds and count < 10_000) or (seconds and count < 3):
                given = () if fresh is None else (fresh(),)
                start = clock()
                run(*given)
                took = clock() - start
                best, spent, count = min(best, took), spent + took, count + 1
            out[name] = best
        except (AttributeError, TypeError) as exc:
            print(f"{name}: {type(exc).__name__}: {exc}", file=sys.stderr)
            out[name] = None
        finally:
            gc.enable()
    return out


def compare(old: list[dict[str, float | None]], new: list[dict[str, float | None]], margin: float) -> str:
    """The table, the slowest first."""
    rows = []
    for name in old[0]:
        a, b = [r[name] for r in old], [r[name] for r in new]
        if None in a or None in b:
            continue
        before, after = [x for x in a if x is not None], [x for x in b if x is not None]
        ratios = sorted(y / x for x, y in zip(before, after, strict=True))
        verdict = "slower" if ratios[0] > 1 + margin else "faster" if ratios[-1] < 1 / (1 + margin) else ""
        rows.append((statistics.median(ratios), name, before, after, ratios, verdict))
    rows.sort(key=lambda row: -row[0])
    lines = [
        "| Operation | Old, ms | New, ms | New / old | Rounds | |",
        "|---|---:|---:|---:|---:|---|",
    ]
    for ratio, name, before, after, ratios, verdict in rows:
        times = " | ".join(f"{statistics.median(x) * 1e3:,.3g}" for x in (before, after))
        lines.append(f"| {name} | {times} | {ratio:.2f} | {ratios[0]:.2f} to {ratios[-1]:.2f} | {verdict} |")
    counts = {word: sum(row[5] == word for row in rows) for word in ("slower", "faster")}
    missing = len(old[0]) - len(rows)
    lines += ["", f"{len(rows)} operations: {counts['slower']} slower, {counts['faster']} faster, by more than "]
    lines[-1] += f"{margin:.0%} in every round." + (f" {missing} are not in both builds." if missing else "")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("old", nargs="?")
    parser.add_argument("new", nargs="?")
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument(
        "--time", type=float, default=0.05, help="seconds for each operation in a process (default: 0.05)"
    )
    parser.add_argument("--only", default="", metavar="TEXT", help="only the operations whose names have this text")
    parser.add_argument("--margin", type=float, default=0.05, help="a difference that does not count (default: 0.05)")
    parser.add_argument("--require", action="store_true", help="fail if a build lacks an operation")
    parser.add_argument("--measure", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.measure:
        json.dump(measure(args.only, args.time), sys.stdout)
        return 0
    if args.old is None or args.new is None or args.rounds < 1:
        parser.error("give two interpreters, and at least one round")
    sides = [("old", args.old), ("new", args.new)]
    found: dict[str, list[dict[str, float | None]]] = {"old": [], "new": []}
    for number in range(args.rounds):
        for side, python in sides if number % 2 == 0 else sides[::-1]:
            # -P: the directory of this file is no place to import from.
            command = [python, "-P", __file__, "--measure", "--only", args.only, "--time", str(args.time)]
            done = subprocess.run(command, stdout=subprocess.PIPE, text=True, check=True)
            found[side].append(json.loads(done.stdout))
            print(f"round {number + 1} of {args.rounds}: {side}", file=sys.stderr)
    if not found["old"][0]:
        parser.error(f"no operation has {args.only!r} in its name")
    print(compare(found["old"], found["new"], args.margin))
    return int(args.require and any(seconds is None for side in found.values() for seconds in side[0].values()))


if __name__ == "__main__":
    sys.exit(main())
