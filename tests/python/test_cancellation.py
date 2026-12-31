"""Stopping native calls: Ctrl+C, and the timeouts and tokens of ``chronograph.cancellation``.

The calls that these tests stop would take many seconds or minutes, so that a test cannot pass by
waiting for their end. How soon they stop is only checked roughly, for busy machines;
``scripts/bench_cancellation.py`` measures it.
"""

from __future__ import annotations

import _thread
import asyncio
import contextlib
import contextvars
import copy
import functools
import inspect
import itertools
import pickle
import random
import signal
import subprocess
import sys
import tempfile
import textwrap
import threading
import time
import unittest
from collections.abc import Callable, Generator, Iterator
from pathlib import Path
from typing import Any, Literal
from unittest import mock

import chronograph as cg
from chronograph import algorithms as alg
from chronograph import generators, ontology, rdf, shacl, sparql

SOON = 3.0
"""Seconds within which a call that is asked to stop does so, however busy the machine is."""

Call = Callable[[], object]


def random_graph(nodes: int, edges: int, *, directed: bool = False, seed: int = 1) -> cg.Snapshot:
    """A graph with random weights."""
    rng = random.Random(seed)
    shape = generators.gnm_random_graph(nodes, edges, seed=seed, directed=directed)
    weighted = [(u, v, rng.randint(1, 100)) for u, v, _ in shape.edges()]
    return cg.from_edges(weighted, directed=directed, nodes=shape.nodes())


def triples(count: int) -> str:
    """A chain of subclasses with an instance of the first, in N-Triples."""
    ex, sub = "http://example.org/", "<http://www.w3.org/2000/01/rdf-schema#subClassOf>"
    chain = (f"<{ex}C{i}> {sub} <{ex}C{i + 1}> .\n" for i in range(count))
    return f"<{ex}x> <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> <{ex}C0> .\n" + "".join(chain)


def long_calls() -> dict[str, Call]:
    """One call of every family of functions, on inputs that take it a long time but little memory: none asks
    for more than a few hundred megabytes, so that a small machine can run the tests."""
    path = generators.path_graph(30_000)
    dense = generators.gnp_random_graph(300, 0.5, seed=1)
    clique = generators.complete_graph(150)
    sparse = random_graph(20_000, 80_000)
    small = random_graph(3_000, 12_000)
    factor = random_graph(1_000, 4_000)
    arcs = random_graph(20_000, 80_000, directed=True)
    chain = generators.path_graph(5_000, directed=True)
    reach = "reach(X, Y) :- edge(X, Y). reach(X, Z) :- reach(X, Y), edge(Y, Z)."
    everything = "SELECT (COUNT(*) AS ?n) WHERE { ?a ?p ?b . ?c ?q ?d . ?e ?r ?f }"
    classes = rdf.parse(triples(2_000), "ntriples")
    shapes = shacl.Shapes(
        """
        @prefix sh: <http://www.w3.org/ns/shacl#> .
        @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
        [] a sh:NodeShape ; sh:targetSubjectsOf rdfs:subClassOf ;
            sh:property [ sh:path [ sh:oneOrMorePath rdfs:subClassOf ] ; sh:nodeKind sh:IRI ] .
        """
    )
    rng = random.Random(4)
    plants, shops = range(100), range(1_000)
    limits: list[tuple[dict[int, int], Literal["<=", ">="], int]]
    limits = [({1_000 * i + j: 1 for j in shops}, "<=", 55) for i in plants]
    limits += [({1_000 * i + j: 1 for i in plants}, ">=", rng.randint(1, 9)) for j in shops]
    prices = [rng.randint(1, 40) for _ in range(100_000)]
    return {
        "centrality": lambda: alg.betweenness_centrality(path),
        "all pairs": lambda: alg.global_efficiency(sparse),
        "shortest paths to rows of Python objects": lambda: alg.all_pairs_shortest_path_length(small),
        "cliques": lambda: alg.find_cliques(dense),
        "colors": lambda: alg.chromatic_number(dense),
        "cycles": lambda: alg.simple_cycles(clique),
        "isomorphisms": lambda: alg.all_isomorphisms(clique, clique),
        "matching": lambda: alg.max_weight_matching(sparse),
        "flows": lambda: alg.gomory_hu_tree(sparse),
        "communities": lambda: alg.girvan_newman(sparse),
        "layout": lambda: alg.spring_layout(small, iterations=10_000, threshold=0.0),
        "spectrum": lambda: alg.laplacian_spectrum(random_graph(2_500, 10_000)),
        "walks": lambda: alg.node2vec_walks(sparse, 200, walks_per_node=100, p=0.5),
        "generator": lambda: generators.gnp_random_graph(8_000, 0.5),
        "operator": lambda: alg.cartesian_product(factor, factor),
        "temporal": lambda: cg.local_index(sparse, lambda s, node: len(alg.ego_graph(s, node, 2))),
        "index": lambda: [cg.sssp(arcs, v, policy="dynamic") for v in arcs.nodes()],
        "query": lambda: cg.query(clique, "MATCH (a), (b), (c), (d) RETURN count(*)"),
        "standing query": lambda: cg.standing_query(clique, "MATCH (a)--(b)--(c)--(d)--(e) RETURN count(*)"),
        "statement": lambda: cg.execute(clique.branch(), "MATCH (a), (b), (c), (d) SET a.x = d.x"),
        "SPARQL query": lambda: sparql.query(classes, everything),
        "standing SPARQL": lambda: sparql.standing_query(classes, everything),
        "SPARQL update": lambda: sparql.update(
            classes.branch(), f"INSERT {{ ?a ?p ?n }} WHERE {{ ?a ?p ?b {{ {everything} }} }}"
        ),
        "Datalog": lambda: cg.datalog(chain, reach, max_facts=10**9, max_work=10**12),
        "reasoner": lambda: ontology.reasoner(classes, "rdfs"),
        "SHACL": lambda: shacl.validator(classes, shapes),
        "linear program": lambda: alg.linear_program(prices, limits, float_guidance=False),
        "RDF document": lambda: [rdf.parse(triples(50_000), "turtle") for _ in range(100)],
        "changes": lambda: [cg.diff_by_content(arcs, random_graph(20_000, 80_000, directed=True)) for _ in range(100)],
    }


class Timeouts(unittest.TestCase):
    calls: dict[str, Call]

    def test_datalog_polls_inside_one_list_of_labels(self) -> None:
        g = cg.Graph()
        g.add_node("a", {"labels": list(map(str, range(60_000)))})
        snapshot = g.commit()
        begin = time.monotonic()
        with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0.1):
            while True:
                cg.datalog(snapshot, "has(L) :- label(_, L).")
        self.assertLess(time.monotonic() - begin, 0.1 + SOON)

    @classmethod
    def setUpClass(cls) -> None:
        cls.calls = long_calls()

    @classmethod
    def tearDownClass(cls) -> None:
        cls.calls = {}

    def test_a_call_of_every_family_ends_when_its_time_is_up(self) -> None:
        for family, call in self.calls.items():
            with self.subTest(family=family):
                begin = time.monotonic()
                with self.assertRaises(cg.ComputationTimeoutError) as caught, cg.cancellation(timeout=0.1) as token:
                    call()
                self.assertLess(time.monotonic() - begin, 0.1 + SOON)
                self.assertTrue(caught.exception.timed_out and token.timed_out and token.cancelled)

    def test_alignment_stops_during_one_name_comparison(self) -> None:
        def labelled(side: str, label: str) -> cg.Snapshot:
            return rdf.parse(f'<http://{side}/x> a <{rdf.OWL}Class> ; <{rdf.RDFS}label> "{label}" .', "turtle")

        def words(prefix: str) -> str:
            return " ".join(prefix + "".join(w) for w in itertools.product("abcdefghijklmnop", repeat=3)) + " z"

        repeated = "a" * 20000
        for a, b in [(repeated, repeated + "b"), (words("k"), words("m"))]:
            with self.subTest(length=len(a)):
                left, right = labelled("a", a), labelled("b", b)
                start = time.monotonic()
                with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0.1):
                    ontology.align(left, right)
                self.assertLess(time.monotonic() - start, 1.0)

    def test_one_token_stops_calls_in_any_number_of_threads(self) -> None:
        token = cg.CancellationToken()
        ends: dict[str, BaseException | None] = {}

        def work(family: str) -> None:
            try:
                with cg.cancellation(token):
                    self.calls[family]()
                ends[family] = None
            except BaseException as e:
                ends[family] = e

        families = ["centrality", "cliques", "flows", "layout", "query", "statement", "Datalog"]
        threads = [threading.Thread(target=work, args=(family,)) for family in families]
        for thread in threads:
            thread.start()
        time.sleep(0.3)
        self.assertEqual(ends, {})
        begin = time.monotonic()
        token.cancel()
        for thread in threads:
            thread.join()
        self.assertLess(time.monotonic() - begin, SOON)
        for family in families:
            with self.subTest(family=family):
                self.assertIs(type(ends[family]), cg.ComputationCancelledError)
        self.assertEqual((token.cancelled, token.timed_out), (True, False))
        # What starts under the token now does not run at all.
        with self.assertRaises(cg.ComputationCancelledError), cg.cancellation(token):
            alg.density(generators.empty_graph(0))

    def test_results_after_a_stopped_call_are_those_of_a_call_that_was_not(self) -> None:
        """What a version computes once and keeps is stopped at many points and computed again."""
        rng = random.Random(3)
        reach = "reach(X, Y) :- edge(X, Y). reach(X, Z) :- reach(X, Y), edge(Y, Z)."
        functions: list[Callable[[cg.Snapshot], object]] = [
            alg.closeness_centrality,
            alg.connected_components,
            lambda s: alg.max_weight_matching(alg.ego_graph(s, "0", 1)),
            lambda s: alg.weisfeiler_lehman_graph_hash(s),
            lambda s: alg.leiden_communities(s, seed=4),
            lambda s: [cg.triangles(s).triangles(node) for node in ("0", "1", "2")],
            lambda s: cg.sssp(s, "0").distances(),
            lambda s: cg.pagerank(s).scores,
            lambda s: cg.query(s, "MATCH (a)-[e]-(b) WHERE e.weight > 90 RETURN a, b ORDER BY a, b").rows,
            lambda s: cg.datalog(alg.ego_graph(alg.to_directed(s), "0", 1), reach).relation("reach"),
            lambda s: s.to_bytes(),
        ]
        expected = [f(random_graph(400, 1_600)) for f in functions]
        stopped = 0
        for _ in range(12):
            version = random_graph(400, 1_600)
            for f in rng.sample(functions, len(functions)):
                for timeout in (0.0, rng.uniform(0.0, 0.001), rng.uniform(0.0, 0.01)):
                    try:
                        with cg.cancellation(timeout=timeout):
                            f(version)
                    except cg.ComputationTimeoutError:
                        stopped += 1
            self.assertEqual([f(version) for f in functions], expected)
        self.assertGreater(stopped, 12 * len(functions))

    def test_a_stopped_call_leaves_the_view_of_a_version_to_a_second_thread(self) -> None:
        """The first call on a version makes the view that all threads share."""
        data = random_graph(3_000, 12_000).to_bytes()
        expected = alg.connected_components(cg.Snapshot.from_bytes(data))
        for round_ in range(16):
            version = cg.Snapshot.from_bytes(data)
            start = threading.Barrier(2)
            ends: list[object] = []

            def stopped(
                version: cg.Snapshot = version,
                start: threading.Barrier = start,
                ends: list[object] = ends,
                timeout: float = 0.00005 * 2 ** (round_ % 8),
            ) -> None:
                start.wait()
                try:
                    with cg.cancellation(timeout=timeout):
                        while True:
                            alg.connected_components(version)
                except cg.ComputationTimeoutError as e:
                    ends.append(e)

            thread = threading.Thread(target=stopped)
            thread.start()
            start.wait()
            self.assertEqual(alg.connected_components(version), expected)
            thread.join()
            self.assertEqual(len(ends), 1)
            self.assertEqual(alg.connected_components(version), expected)

    def test_an_index_is_as_good_after_a_stopped_update(self) -> None:
        base = random_graph(2_000, 8_000, directed=True)
        workspace = base.branch()
        for u, v, weight in base.edges()[::7]:
            workspace.set_weight(u, v, 101 - weight)
        target = workspace.commit("other weights")
        expected = cg.sssp(target, "0").distances()
        index = cg.sssp(base, "0", policy="dynamic")
        before = index.distances()
        rng = random.Random(5)
        for _ in range(60):
            try:
                with cg.cancellation(timeout=rng.uniform(0.0, 0.004)):
                    index.at(target)
            except cg.ComputationTimeoutError:
                pass
        self.assertEqual(index.at(target).distances(), expected)
        self.assertEqual(index.distances(), before)

    def test_a_stopped_statement_is_undone(self) -> None:
        base = rdf.parse(triples(200), "ntriples")
        statements: dict[str, Callable[[cg.Graph], object]] = {
            "Cypher": lambda g: cg.execute(
                g, "UNWIND range(1, 10000) AS i UNWIND range(1, 10000) AS j CREATE (:New {i: i, j: j})"
            ),
            "SPARQL": lambda g: sparql.update(
                g, "INSERT { ?a ?q ?f . ?c ?r ?b } WHERE { ?a ?p ?b . ?c ?q ?d . ?e ?r ?f }"
            ),
            "RDF": lambda g: rdf.append_into(g, triples(300_000).replace("#sub", "#other"), "ntriples"),
        }
        for language, statement in statements.items():
            with self.subTest(language=language):
                workspace, untouched = base.branch(), base.branch()
                for g in (workspace, untouched):
                    g.add_node("staged before")
                begin = time.monotonic()
                with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0.2):
                    statement(workspace)
                self.assertLess(time.monotonic() - begin, 0.2 + SOON)
                self.assertEqual(workspace.node_count, untouched.node_count)
                kept = workspace.commit("after", timestamp=1)
                self.assertEqual(kept.to_bytes(), untouched.commit("after", timestamp=1).to_bytes())

    def test_a_statement_can_be_stopped_until_its_result_is_there(self) -> None:
        """Its rows become objects, which can take long, before the graph changes."""
        base = generators.path_graph(3)
        token = cg.CancellationToken()

        def interrupted(*_: object) -> object:
            raise KeyboardInterrupt

        def cancelled(*_: object) -> object:
            token.cancel()
            return alg.density(base)

        ends: list[tuple[Callable[..., object], type[BaseException]]]
        ends = [(interrupted, KeyboardInterrupt), (cancelled, cg.ComputationCancelledError)]
        for late, error in ends:
            with self.subTest(error=error.__name__):
                g = base.branch()
                g.add_node("staged")
                with (
                    mock.patch("chronograph._execute._result", late),
                    self.assertRaises(error),
                    cg.cancellation(token),
                ):
                    cg.execute(g, "CREATE (n:New) RETURN n.x")
                self.assertEqual((g.node_count, g.uncommitted), (4, True))
        counts = set()
        for i in range(20):
            g = base.branch()
            try:
                with cg.cancellation(timeout=0.01 * i):
                    cg.execute(g, "CREATE (n:New) WITH n UNWIND range(1, 200000) AS i RETURN i, [i, i] AS pair")
                expected = 4
            except cg.ComputationTimeoutError:
                expected = 3
            self.assertEqual(g.node_count, expected)
            counts.add(expected)
        self.assertIn(3, counts)

    def test_calls_that_only_read_can_be_stopped(self) -> None:
        many = 20_000  # lookups that find little just answer
        star = generators.star_graph(many)
        g = cg.Graph(directed=True, multigraph=True)
        g.add_nodes(["a", "b"])
        g.add_parallel_edges([("a", "b", f"k{i}", 1, None) for i in range(many)])
        first = g.commit()
        g.set_parallel_edge("a", "b", "k1", weight=2)
        second = g.commit()
        program = alg.LinearProgram([1] * many, [([1] * many, "<=", 1)])
        no_values = """
            @prefix sh: <http://www.w3.org/ns/shacl#> .
            [] a sh:NodeShape ; sh:targetNode <x:a> ; sh:property [ sh:path <x:p> ; sh:nodeKind sh:IRI ] .
        """
        values = "".join(f'<x:a> <x:p> "{i}" .\n' for i in range(many))
        validator = shacl.validator(rdf.parse(values, "nt"), shacl.Shapes(no_values))
        found = [ontology.Correspondence("x:a", "x:b")]
        paths = cg.sssp(generators.path_graph(many), "0")
        cores = cg.core_numbers(star)
        calls: dict[str, Call] = {
            "path": lambda: paths.path_to(str(many - 1)),
            "core": lambda: cores.k_core(1),
            "history of an attribute": lambda: star.node_attr_history("0", "x"),
            "neighbors": lambda: star.neighbors("0"),
            "predecessors": lambda: star.predecessors("0"),
            "parallel edges": lambda: second.parallel_edges(),
            "parallel edges of a pair": lambda: second.parallel_edges("a", "b"),
            "history of a parallel edge": lambda: second.parallel_edge_history("a", "b", "k1"),
            "common ancestor": lambda: cg.common_ancestor(first, second),
            "constraint": lambda: program.constraint(0),
            "results for a node": lambda: validator.results_for("x:a"),
            "alignment": lambda: ontology.evaluate(found, found),
        }
        for name, call in calls.items():
            with self.subTest(name):
                call()
                with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0):
                    call()

    def test_methods_that_read_a_whole_index_can_be_stopped(self) -> None:
        """Every method without arguments, so that a new one is noticed."""
        star, arcs = generators.star_graph(20_000), generators.path_graph(20_000, directed=True)
        indexes = [
            cg.triangles(star),
            cg.core_numbers(star),
            cg.max_flow(star, "0", "1"),
            cg.sssp(star, "0"),
            cg.connectivity(star),
            cg.spanning_forest(star),
            cg.pagerank_index(arcs),
            cg.strong_components(arcs),
            cg.dominators(arcs, "0"),
        ]
        few = {"is_acyclic"}  # Reads no more than a few items.
        stopped = set()
        for index in indexes:
            for name in dir(index):
                method = getattr(index, name)
                if name.startswith("_") or name in few or not callable(method):
                    continue
                if any(p.default is p.empty for p in inspect.signature(method).parameters.values()):
                    continue
                with self.subTest(index=type(index).__name__, method=name):
                    with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0):
                        method()
                    stopped.add(name)
        self.assertLessEqual({"average_clustering", "transitivity", "source_side", "cut_edges"}, stopped)

    def test_the_lists_of_reports_can_be_stopped(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            origin = cg.Repository.init(Path(directory, "origin"))
            g = cg.Graph()
            for i in range(40):
                g.add_node(str(i))
                origin.publish(f"at-{i}", g.commit(str(i)), base=None)
            broken = origin.clone_to(Path(directory, "broken"))
            loose = {file: file.read_bytes() for file in broken.path.glob("objects/??/*")}
            for file in loose:
                file.unlink()
            missing = broken.verify()
            mended = broken.repair(origin)
            broken.pack(min_age_seconds=0)
            for file, data in loose.items():  # Damaged copies of what is in the pack.
                file.parent.mkdir(exist_ok=True)
                file.write_bytes(data[:-1])
            replaced = broken.repair(origin)
            for name, commit_id in broken.refs().items():
                broken.update_ref(name, None, expected=commit_id)
            removed = broken.gc(min_age_seconds=0)
        lists: dict[str, Call] = {
            "missing": lambda: missing.missing,
            "mended": lambda: mended.mended,
            "files": lambda: replaced.files,
            "removed": lambda: removed.removed,
        }
        for name, read in lists.items():
            with self.subTest(name):
                self.assertEqual(len(read()), 40)  # type: ignore[arg-type]
                with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0):
                    read()

    def test_an_edit_that_has_to_wait_gives_up_when_its_time_is_up(self) -> None:
        g, token, busy = generators.path_graph(30_000).branch(), cg.CancellationToken(), threading.Event()

        def statement() -> None:
            with contextlib.suppress(cg.ComputationCancelledError), cg.cancellation(token):
                cg.execute(g, "MATCH (a), (b), (c) SET a.x = 1")
            busy.clear()

        with cg.cancellation(timeout=0):
            g.add_node("nobody else uses the graph")
        worker = threading.Thread(target=statement)
        busy.set()
        worker.start()
        try:
            with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0):
                while busy.is_set():
                    g.set_node_attr("0", "edit", 1)
        finally:
            token.cancel()
            worker.join()
        with cg.cancellation(timeout=0):
            g.add_node("free again")

    def test_an_alignment_is_not_read_when_it_is_too_late(self) -> None:
        pair, taken = ontology.generate_pair(seed=1, classes=5), 0

        def correspondences() -> Iterator[ontology.Correspondence]:
            nonlocal taken
            for _ in range(2_000_000):
                taken += 1
                yield ontology.Correspondence("x:a", "x:b")

        for use in (ontology.repair, ontology.integrate):
            for limit, most in ((0.0, 1), (0.05, 1_900_000)):
                with self.subTest(use=use.__name__, limit=limit):
                    begin, taken = time.monotonic(), 0
                    with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=limit):
                        use(pair.a, pair.b, correspondences())
                    self.assertLess(time.monotonic() - begin, limit + SOON)
                    self.assertLessEqual(taken, most)

    def test_no_server_starts_or_waits_when_it_is_too_late(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = cg.Repository.init(tmp)
            with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0):
                repo.serve()
            with repo.serve() as server:
                for timeout in (0.0, 1.0, None):
                    late = self.assertRaises(cg.ComputationTimeoutError)
                    with self.subTest(timeout), late, cg.cancellation(timeout=0):
                        server.wait(timeout)
            with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0):
                server.wait()
            self.assertTrue(server.wait())

    def test_edits_and_commits_finish(self) -> None:
        token = cg.CancellationToken()
        g, multi = cg.Graph(), cg.Graph(multigraph=True)
        many = [str(i) for i in range(3_000)]
        pairs = list(itertools.pairwise(many))
        with cg.cancellation(token):
            token.cancel()
            g.add_node("a", {"long": many})
            g.add_nodes(["b", "c"])
            g.add_edges([("a", "b", 1)])
            # Reading the arguments belongs to the edit, however many they are.
            g.add_nodes(iter(many))
            g.add_edges((u, v, 1) for u, v in pairs)
            g.set_weights((u, v, 2) for u, v in pairs)
            g.set_node_attributes({node: {"x": list(range(20))} for node in many})
            g.set_edge_attributes({pair: {"x": {str(i): i for i in range(20)}} for pair in pairs})
            g.update_node_attrs("a", dict.fromkeys(many, 1))
            g.update_edge_attrs("a", "b", dict.fromkeys(many, 1))
            g.set_node_attr("b", "long", many)
            g.set_edge_attr("a", "b", "long", many)
            g.remove_edges(iter(pairs[1_000:]))
            g.remove_nodes(iter(many[2_000:]))
            multi.add_nodes(many)
            multi.add_parallel_edges((u, v, None, 1, {"x": list(range(20))}) for u, v in pairs)
            version = g.commit("done")
            with self.assertRaises(cg.ComputationCancelledError):
                alg.density(version)
        self.assertEqual((version.node_count, version.edge_count), (2_003, 1_001))
        self.assertEqual(version.node_attr("b", "long"), many)
        self.assertEqual(multi.edge_count, len(pairs))
        self.assertGreater(alg.density(version), 0)

    def test_the_edits_of_an_import_can_be_stopped(self) -> None:
        """Nobody else has the workspace that it fills."""
        for multigraph in (False, True):
            token = cg.CancellationToken()

            def rows(token: cg.CancellationToken = token) -> Iterator[tuple[str, str]]:
                yield "a", "b"
                token.cancel()

            with (
                self.subTest(multigraph=multigraph),
                self.assertRaises(cg.ComputationCancelledError),
                cg.cancellation(token),
            ):
                cg.from_edges(rows(), multigraph=multigraph)

    def test_an_import_reads_nothing_more_once_it_has_to_stop(self) -> None:
        """What an iterator has given cannot be read again."""
        for multigraph in (False, True):
            nodes, edges = iter(["a", "b"]), iter([("a", "b"), ("b", "c")])
            with (
                self.subTest(multigraph=multigraph),
                self.assertRaises(cg.ComputationTimeoutError),
                cg.cancellation(timeout=0),
            ):
                cg.from_edges(edges, nodes=nodes, multigraph=multigraph)
            self.assertEqual((list(nodes), list(edges)), (["a", "b"], [("a", "b"), ("b", "c")]))
        with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0):
            cg.from_edges([])
        token = cg.CancellationToken()
        read = 0

        def repeated() -> Iterator[str]:
            nonlocal read
            for read in range(1_000_000):
                if read == 100:
                    token.cancel()
                yield "the same"

        with self.assertRaises(cg.ComputationCancelledError), cg.cancellation(token):
            cg.from_edges([], nodes=repeated())
        self.assertLess(read, 5_000)

    def test_no_item_is_asked_for_once_a_call_has_to_stop(self) -> None:
        version = cg.from_edges([("a", "b")])
        calls: dict[str, Callable[[Iterator[Any]], object]] = {
            "subgraph": lambda items: alg.subgraph(version, items),
            "path_weight": lambda items: alg.path_weight(version, items),
            "bfs_layers": lambda items: alg.bfs_layers(version, items),
            "multi_source": lambda items: alg.multi_source_shortest_path_length(version, items),
            "from_edges": lambda items: cg.from_edges([], nodes=items),
        }
        for name, call in calls.items():
            token = cg.CancellationToken()
            read: list[int] = []

            def selected(token: cg.CancellationToken = token, read: list[int] = read) -> Iterator[str]:
                for i in range(21):
                    read.append(i)
                    token.cancel()
                    yield "a"

            def broken() -> Iterator[str]:
                raise RuntimeError("asked for an item")
                yield

            with self.subTest(name):
                with self.assertRaises(cg.ComputationCancelledError), cg.cancellation(token):
                    call(selected())
                self.assertEqual(read, [0])
                with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0):
                    call(broken())
                self.assertRaisesRegex(RuntimeError, "asked for an item", call, broken())
        # An edit is not refused, whatever block it stands in.
        g = cg.Graph()
        with cg.cancellation(timeout=0):
            g.add_nodes(iter("ab"))
        self.assertEqual(g.commit().nodes(), ["a", "b"])

    def test_reading_a_large_attribute_can_be_stopped(self) -> None:
        g = cg.Graph(multigraph=True)
        g.add_nodes(["a", "b"])
        long = {"x": list(range(1_000))}
        g.update_node_attrs("a", long)
        g.add_parallel_edge("a", "b", key="k", attrs=long)
        version = g.commit()
        index = cg.local_index(version, lambda s, node: long["x"])
        reads: dict[str, Call] = {
            "node_attr": lambda: version.node_attr("a", "x"),
            "node_attrs": lambda: version.node_attrs("a"),
            "Graph.node_attrs": lambda: g.node_attrs("a"),
            "history": lambda: version.node_attr_history("a", "x"),
            "parallel_edge": lambda: version.parallel_edge("a", "b", "k"),
            "parallel_edges": lambda: version.parallel_edges("a", "b", data=True),
            "Graph.parallel_edges": lambda: g.parallel_edges("a", "b", data=True),
            "local index": lambda: index.value("a"),
        }
        for name, read in reads.items():
            with self.subTest(read=name):
                expected = read()
                with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0):
                    read()
                self.assertEqual(read(), expected)

    def test_a_transaction_that_is_not_published_leaves_its_graph_uncommitted(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            repo = cg.Repository.init(Path(directory) / "repo", lock_timeout=60)
            with repo.transaction("main") as g:
                g.add_node("a", {"x": 1})
            tip = repo.checkout("main")
            lock = repo.path / "refs" / "main.lock"
            lock.write_text("somebody else")
            with (
                self.assertRaises(cg.ComputationTimeoutError),
                cg.cancellation(timeout=0.1),
                repo.transaction("main") as g,
            ):
                g.add_node("b")
                parent = g.parent_id
            lock.unlink()
            self.assertEqual((g.uncommitted, g.parent_id), (True, parent))
            self.assertEqual(repo.get_ref("main"), tip.commit_id)
            untouched = tip.branch()
            untouched.add_node("b")
            again, wanted = (w.commit("again", timestamp=1) for w in (g, untouched))
            self.assertEqual(again.commit_id, wanted.commit_id)
            # The same after a conflict.
            with self.assertRaises(cg.ReplayConflictError), repo.transaction("main") as g:
                g.set_node_attr("a", "x", 2)
                with repo.transaction("main") as other:
                    other.set_node_attr("a", "x", 3)
            self.assertTrue(g.uncommitted)

    def test_functions_written_in_python_are_never_cut_off(self) -> None:
        """The library stops between its calls of them, and in the calls that they make."""
        grid = generators.grid_2d_graph(40, 40)
        source, target = grid.nodes()[0], grid.nodes()[-1]
        begun: list[str] = []
        ended: list[str] = []

        def slow(node: str, _: str) -> int:
            begun.append(node)
            time.sleep(0.002)
            ended.append(node)
            return 0

        with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0.1):
            alg.astar_path(grid, source, target, slow)
        self.assertEqual(begun, ended)
        self.assertLess(len(begun), grid.node_count)

        path = generators.path_graph(30_000)
        with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0.1):
            alg.astar_path(grid, source, target, lambda *_: len(alg.betweenness_centrality(path)))

        # What they return can compute something when it is read.
        class Late:
            def __index__(self) -> int:
                return len(alg.betweenness_centrality(path))

        class Rows(list[int]):
            def __iter__(self) -> Iterator[int]:
                return iter([len(alg.betweenness_centrality(path))])

        with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0.1):
            alg.astar_path(grid, source, target, lambda *_: Late())
        with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0.1):
            cg.local_index(grid, lambda *_: Rows([1]))

        def broken(node: str, _: str) -> int:
            raise LookupError(node)

        with self.assertRaises(LookupError), cg.cancellation(timeout=60):
            alg.astar_path(grid, source, target, broken)

    def test_a_repository_is_whole_after_stopped_operations(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            origin = cg.Repository.init(root / "origin")
            g = cg.Graph()
            versions = []
            for i in range(30):
                g.add_nodes(f"{i}-{j}" for j in range(300))
                versions.append(g.commit(f"version {i}", timestamp=i))
            origin.publish("main", versions[-1], base=None)
            rng = random.Random(9)
            with origin.serve() as server:
                remote = cg.RemoteRepository(server.url)
                copies = 0
                for i in range(12):
                    copied = root / f"copy {i}"
                    try:
                        with cg.cancellation(timeout=rng.uniform(0.0, 0.2)):
                            cg.Repository.clone_from(remote if i % 2 else origin, copied)
                        copies += 1
                    except cg.ComputationTimeoutError:
                        pass
                    if not copied.exists():
                        continue
                    # What is there is right, and the rest can be fetched.
                    clone = cg.Repository(copied)
                    clone.pull(remote, "main")
                    self.assertEqual(clone.get_ref("main"), origin.get_ref("main"))
                    self.assertEqual(clone.checkout("main").to_bytes(), versions[-1].to_bytes())
                    clone.gc()
                self.assertLess(copies, 12)
            # A writer whose lock is held for good.
            (origin.path / "refs" / "main.lock").write_text("somebody else")
            patient = cg.Repository(origin.path, lock_timeout=60)
            begin = time.monotonic()
            with self.assertRaises(cg.ComputationTimeoutError), cg.cancellation(timeout=0.1):
                patient.publish("main", versions[-1], base=origin.get_ref("main"))
            self.assertLess(time.monotonic() - begin, 0.1 + SOON)


class TooLateError(Exception):
    """On a busy machine something has happened after a time limit that the test needs before it."""


def patiently(test: Callable[[Blocks, float], None]) -> Callable[[Blocks], None]:
    """A test with a time limit, before which something has to be done. If that was too late, it runs again with more
    time."""

    @functools.wraps(test)
    def run(self: Blocks) -> None:
        for limit in (0.2, 1.0, 5.0):
            try:
                return test(self, limit)
            except TooLateError as e:
                late = e
        raise late

    return run


class Blocks(unittest.TestCase):
    """For which code a block holds, and for how long."""

    long: Call
    short: Call

    @classmethod
    def setUpClass(cls) -> None:
        path, small = generators.path_graph(30_000), generators.path_graph(10)
        cls.long = staticmethod(lambda: alg.betweenness_centrality(path))
        cls.short = staticmethod(lambda: alg.betweenness_centrality(small))

    def stops(self, error: type[cg.ComputationCancelledError] = cg.ComputationTimeoutError) -> None:
        """Checks that the block around the caller stops a call that takes long."""
        with self.assertRaises(error) as caught:
            self.long()
        self.assertIs(type(caught.exception), error)

    def test_blocks_nest(self) -> None:
        with cg.cancellation(timeout=0.1) as outer, cg.cancellation(timeout=60) as inner:
            self.stops()
            self.assertTrue(inner.timed_out and outer.timed_out)
        # A block stops with those around it, but not the other way round.
        with cg.cancellation(timeout=60) as outer:
            with cg.cancellation(timeout=0.05):
                self.stops()
            self.short()
            with cg.cancellation() as inner:
                inner.cancel()
                self.stops(cg.ComputationCancelledError)
            self.assertFalse(outer.cancelled)
            self.short()
        self.short()

    def in_time(self) -> object:
        """What a short call gives before the time of the block around the caller is up."""
        try:
            return self.short()
        except cg.ComputationTimeoutError as e:
            raise TooLateError from e

    @patiently
    def test_the_time_of_a_block_ends_with_it(self, limit: float) -> None:
        block = cg.cancellation(timeout=limit)
        with block as token:
            self.in_time()
        time.sleep(limit + 0.05)
        self.assertFalse(token.cancelled)
        with cg.cancellation(token):
            self.short()
        # Every entry counts from its own beginning, and gives a token of its own.
        with block as another:
            self.in_time()
            with self.assertRaisesRegex(RuntimeError, "entered already"):
                block.__enter__()
            self.in_time()
            self.stops()
        self.assertTrue(another.timed_out)
        self.assertFalse(token.cancelled)
        token.cancel()
        self.assertEqual((token.cancelled, token.timed_out), (True, False))
        with self.assertRaises(ValueError), block:
            raise ValueError("passes")
        self.short()

    def test_the_time_of_a_token_starts_when_it_is_made(self) -> None:
        token = cg.CancellationToken(timeout=0.1)
        with cg.cancellation(token, timeout=60):
            self.stops()
        with cg.cancellation(token):
            self.stops()
        self.assertEqual(repr(token), "<CancellationToken: timed out>")
        # The token of a block and a token given to it are different switches.
        given = cg.CancellationToken()
        with cg.cancellation(given) as own:
            own.cancel()
            self.stops(cg.ComputationCancelledError)
        self.assertEqual((own.cancelled, given.cancelled), (True, False))
        with cg.cancellation(given) as own:
            given.cancel()
            self.assertTrue(own.cancelled)
            self.stops(cg.ComputationCancelledError)

    def test_a_block_holds_for_its_task_and_not_for_others(self) -> None:
        async def limited() -> object:
            with cg.cancellation(timeout=0.1):
                await asyncio.sleep(0.01)
                return await asyncio.to_thread(self.long)

        async def meanwhile() -> object:
            await asyncio.sleep(0.15)
            return self.short()

        async def both() -> tuple[object, object]:
            first, second = await asyncio.gather(limited(), meanwhile(), return_exceptions=True)
            return first, second

        first, second = asyncio.run(both())
        self.assertIs(type(first), cg.ComputationTimeoutError)
        self.assertIsInstance(second, dict)

    @patiently
    def test_a_task_that_outlives_the_block_it_was_started_in(self, limit: float) -> None:
        async def later(delay: float) -> object:
            await asyncio.sleep(delay)
            return self.short() if delay else self.in_time()

        async def main() -> list[object]:
            with cg.cancellation(timeout=limit) as token:
                tasks = [asyncio.create_task(later(delay)) for delay in (0.0, 2 * limit)]
                await asyncio.sleep(0.02)
            if token.cancelled:
                raise TooLateError
            time.sleep(limit + 0.05)
            results = [await task for task in tasks]
            token.cancel()
            return results

        self.assertEqual(asyncio.run(main()), [self.short()] * 2)

    def test_generators_can_leave_their_blocks_in_another_order(self) -> None:
        def rows() -> Generator[cg.CancellationToken, None, None]:
            with cg.cancellation() as token:
                yield token

        first, second = rows(), rows()
        a, b = next(first), next(second)
        first.close()
        a.cancel()
        self.assertFalse(b.cancelled)
        self.short()
        b.cancel()
        self.stops(cg.ComputationCancelledError)
        second.close()
        self.short()

    def test_other_threads_need_a_block_of_their_own(self) -> None:
        results: list[object] = []

        def work() -> None:
            try:
                results.append(self.short())
            except cg.ComputationCancelledError as e:
                results.append(type(e))

        with cg.cancellation() as token:
            token.cancel()
            thread = threading.Thread(target=work)
            thread.start()
            thread.join()
        # (Unless the interpreter gives a new thread the context of the one that starts it.)
        inherits = getattr(sys.flags, "thread_inherit_context", False)
        self.assertEqual(results, [cg.ComputationCancelledError if inherits else self.short()])

    def test_many_nested_blocks(self) -> None:
        blocks = [cg.cancellation() for _ in range(2_000)]
        tokens = [block.__enter__() for block in blocks]
        self.short()
        tokens[0].cancel()
        self.assertTrue(tokens[-1].cancelled)
        for block in reversed(blocks):
            block.__exit__(None, None, None)
        self.short()

    def test_a_token_that_is_handed_on_from_block_to_block(self) -> None:
        first = token = cg.CancellationToken()
        blocks = []
        for _ in range(2_000):
            blocks.append(cg.cancellation(token))
            token = blocks[-1].__enter__()
        self.short()
        self.assertFalse(token.cancelled)
        first.cancel()
        self.assertTrue(token.cancelled)
        self.stops(cg.ComputationCancelledError)
        for block in reversed(blocks):
            block.__exit__(None, None, None)
        self.short()
        # One after the other, as a program would do that runs for long.
        token = cg.CancellationToken()
        for _ in range(2_000):
            with cg.cancellation(token) as token:
                pass
        with cg.cancellation(token):
            self.short()

    @patiently
    def test_a_token_that_is_given_away_stands_for_its_block_alone_afterwards(self, limit: float) -> None:
        begun, go_on = threading.Event(), threading.Event()
        results: list[object] = []

        def work(token: cg.CancellationToken) -> None:
            with cg.cancellation(token):
                begun.set()
                go_on.wait()
                results.append(self.short())

        with cg.cancellation(timeout=limit) as outer:
            with cg.cancellation() as inner:
                # In no block but its own, also where new threads inherit those around them. (It does not keep the
                # process alive if this test fails.)
                thread = threading.Thread(target=contextvars.Context().run, args=(work, inner), daemon=True)
                thread.start()
                begun.wait()
            if outer.cancelled:
                raise TooLateError
            time.sleep(limit + 0.05)
            self.assertEqual((outer.cancelled, inner.cancelled), (True, False))
            go_on.set()
            thread.join()
        self.assertEqual(results, [self.short()])

    def test_arguments(self) -> None:
        for bad in (-1, -0.001, float("nan"), float("inf")):
            with self.subTest(timeout=bad):
                with self.assertRaises(cg.InvalidValueError):
                    cg.cancellation(timeout=bad)
                with self.assertRaises(cg.InvalidValueError):
                    cg.CancellationToken(bad)
        for wrong in ("1", True, [1]):
            with self.subTest(timeout=wrong), self.assertRaises(TypeError):
                cg.cancellation(timeout=wrong)  # type: ignore[arg-type]
        with self.assertRaises(TypeError):
            cg.cancellation(2.0)  # type: ignore[arg-type]
        with cg.cancellation(timeout=1e9):
            self.short()
        with cg.cancellation(timeout=0):
            self.stops()

    def test_errors_say_what_happened(self) -> None:
        with self.assertRaises(cg.ComputationTimeoutError) as caught, cg.cancellation(timeout=0):
            self.short()
        timed_out = caught.exception
        with self.assertRaises(cg.ComputationCancelledError) as other, cg.cancellation() as token:
            token.cancel()
            self.short()
        cancelled = other.exception
        self.assertIsInstance(timed_out, TimeoutError)
        self.assertNotIsInstance(cancelled, TimeoutError)
        for error, word in ((timed_out, "time"), (cancelled, "cancelled")):
            self.assertIsInstance(error, cg.ChronographError)
            self.assertIn(word, str(error))
            for copied in (pickle.loads(pickle.dumps(error)), copy.copy(error)):
                self.assertEqual((type(copied), copied.args), (type(error), error.args))
                self.assertEqual(copied.timed_out, error is timed_out)


INTERRUPTED = """
import ctypes, itertools, signal, sys, tempfile, threading, time

import chronograph as cg
from chronograph import algorithms as alg, generators


def press_later(delay):
    '''Ctrl+C from outside of the interpreter: a thread of Python would wait for the GIL.'''
    if sys.platform != "win32":
        signal.signal(signal.SIGALRM, signal.default_int_handler)
        signal.setitimer(signal.ITIMER_REAL, delay)
        return
    create = ctypes.WinDLL("kernel32").CreateTimerQueueTimer
    pointer, number = ctypes.c_void_p, ctypes.c_ulong
    create.argtypes = [pointer, pointer, pointer, pointer, number, number, number]
    press = ctypes.cast(ctypes.CDLL("ucrtbase")["raise"], pointer)
    once = 8
    assert create(ctypes.byref(pointer()), None, press, signal.SIGINT, int(1000 * delay), 0, once)


def lateness(call, delay=0.2):
    '''How long after Ctrl+C `call` raises KeyboardInterrupt.'''
    begin = time.perf_counter()
    press_later(delay)
    try:
        call()
        while True:  # it was too fast
            pass
    except KeyboardInterrupt:
        return time.perf_counter() - begin - delay


path = generators.path_graph(30_000)
"""


class Untouched(unittest.TestCase):
    """Ctrl+C in calls that are shorter than the time between two looks for signals."""

    def setUp(self) -> None:
        self.addCleanup(signal.signal, signal.SIGINT, signal.getsignal(signal.SIGINT))
        signal.signal(signal.SIGINT, signal.default_int_handler)

    def interrupted(self, call: Call) -> tuple[bool, float, float]:
        """Runs ``call`` and presses Ctrl+C 5 ms after its start. Whether ``KeyboardInterrupt`` came out of it, and
        after how many seconds Ctrl+C was pressed and the call was over."""
        pressed, over, begin = 0.0, 0.0, time.perf_counter()

        def press() -> None:
            nonlocal pressed
            time.sleep(0.005)
            pressed = time.perf_counter() - begin
            _thread.interrupt_main()

        thread, came = threading.Thread(target=press), False
        try:
            try:
                thread.start()
                begin = time.perf_counter()
                call()
                over = time.perf_counter() - begin
            finally:
                thread.join()
        except KeyboardInterrupt:
            came = over == 0.0
        return came, pressed, over

    def check(self, start: Callable[[int], tuple[Call, Callable[[], object]]], *, repeats: bool = True) -> None:
        """``start(size)`` gives a call and what must be the same after it if it is interrupted in time, or what a whole
        call leaves, where that ``repeats``."""

        def whole() -> tuple[float, object]:
            call, state = start(size)
            begin = time.perf_counter()
            call()
            return time.perf_counter() - begin, state()

        # Not much more than 30 ms: after 50 ms there is a look for signals in any case.
        size = 500
        while (seconds := min(whole()[0], (done := whole())[0])) < 0.03:
            size = size * 5 // 4
        seen = 0
        for _ in range(100):
            call, state = start(size)
            before = state()
            came, pressed, _ = self.interrupted(call)
            if not came or pressed >= seconds / 2:
                continue
            if state() == before:
                seen += 1
                if seen == 5:
                    return
            elif repeats:
                # On a busy machine it can be pressed when the change is being made already: then all of it is made.
                self.assertEqual(state(), done[1])
        self.fail("no call was interrupted")

    def test_what_changes_a_graph(self) -> None:
        def document(size: int, name: str = "s") -> str:
            return "".join(f"<x:{name}{i}> <x:p> <x:o{i % 97}> .\n" for i in range(size))

        def loaded(size: int) -> tuple[cg.Graph, Call]:
            g, text = rdf.parse(document(1), "turtle").branch(), document(size)
            return g, lambda: rdf.load_into(g, text, "turtle")

        def appended(size: int) -> tuple[cg.Graph, Call]:
            g, text = rdf.parse(document(1), "turtle").branch(), document(size, "new")
            return g, lambda: rdf.append_into(g, text, "turtle")

        def updated(size: int) -> tuple[cg.Graph, Call]:
            g = rdf.parse(document(size), "turtle").branch()
            return g, lambda: sparql.update(g, "INSERT { ?s <x:q> ?o } WHERE { ?s <x:p> ?o }")

        def executed(size: int) -> tuple[cg.Graph, Call]:
            g = generators.empty_graph(size).branch()
            return g, lambda: cg.execute(g, "MATCH (n) SET n.x = 1")

        def replayed(size: int) -> tuple[cg.Graph, Call]:
            base = generators.empty_graph(size)
            work = base.branch()
            work.add_edges([(str(i), str(i + 1), 1) for i in range(size - 1)])
            changes, g = cg.diff(base, work.commit()), base.branch()
            return g, lambda: g.apply_diff(changes)

        for make in (loaded, appended, updated, executed, replayed):

            def start(size: int, make: Callable[[int], tuple[cg.Graph, Call]] = make) -> tuple[Call, Call]:
                g, call = make(size)
                return call, lambda: (g.uncommitted, g.node_count, g.edge_count)

            with self.subTest(make.__name__):
                self.check(start)

    def test_a_transaction(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            repo = cg.Repository.init(directory)
            repo.publish("main", generators.path_graph(2), base=None)
            names = itertools.count()

            def start(size: int) -> tuple[Call, Call]:
                transaction, name = repo.transaction("main"), next(names)
                transaction.__enter__().add_nodes(f"{name}-{i}" for i in range(size))
                return lambda: transaction.__exit__(None, None, None), lambda: repo.get_ref("main")

            self.check(start, repeats=False)


class Signals(unittest.TestCase):
    """Ctrl+C, in processes of their own."""

    def run_script(self, script: str) -> list[str]:
        child = subprocess.run(
            [sys.executable, "-X", "utf8", "-I", "-c", INTERRUPTED + textwrap.dedent(script)],
            capture_output=True,
            encoding="utf-8",
            timeout=300,
            check=False,
        )
        self.assertEqual(child.returncode, 0, f"stdout: {child.stdout!r}\nstderr: {child.stderr}")
        return child.stdout.splitlines()

    def check_lateness(self, lines: list[str]) -> None:
        self.assertGreater(len(lines), 0)
        for line in lines:
            name, late = line.split(": ")
            with self.subTest(call=name):
                self.assertLess(float(late), SOON)

    def test_ctrl_c_ends_a_native_call(self) -> None:
        lines = self.run_script(
            """
            g = cg.Graph()
            clique = generators.complete_graph(150)
            tokens = cg.CancellationToken()

            def rows():
                with cg.cancellation(timeout=600), cg.cancellation(tokens):
                    alg.simple_cycles(clique)

            calls = {
                "a computation": lambda: alg.betweenness_centrality(path),
                "a query": lambda: cg.query(clique, "MATCH (a), (b), (c), (d) RETURN count(*)"),
                "a statement": lambda: cg.execute(
                    g, "UNWIND range(1, 10000) AS i UNWIND range(1, 10000) AS j CREATE ()"),
                "in blocks": rows,
                "reading arguments": lambda: alg.is_partition(clique, [itertools.repeat("0")]),
                "reading a batch": lambda: g.add_nodes(itertools.repeat("a")),
                "building the result": lambda: alg.non_edges(generators.empty_graph(4_000)),
                "a generator of the program": lambda: g.add_nodes(str(i) for i in iter(int, 1)),
            }
            for name, call in calls.items():
                print(f"{name}: {lateness(call)}")
            assert g.node_count == 0 and not tokens.cancelled
            # The library works on.
            assert alg.betweenness_centrality(generators.path_graph(3))["1"] == 1.0
            """
        )
        self.assertEqual(len(lines), 8)
        self.check_lateness(lines)

    def test_ctrl_c_ends_waiting(self) -> None:
        lines = self.run_script(
            """
            g = path.branch()
            token, begun = cg.CancellationToken(), threading.Event()
            ends = []

            def statement():
                try:
                    with cg.cancellation(token):
                        begun.set()
                        cg.execute(g, "MATCH (a), (b), (c) SET a.x = 1")
                except cg.ComputationCancelledError as e:
                    ends.append(e)

            # For a graph that another thread is changing.
            worker = threading.Thread(target=statement)
            worker.start()
            begun.wait()
            time.sleep(0.1)
            print("a graph:", lateness(lambda: g.add_node("new")))
            print("a graph (batch):", lateness(lambda: g.add_nodes(["new"])))
            assert ends == []
            token.cancel()
            worker.join()
            assert len(ends) == 1 and cg.diff(path, g.commit("same")).is_empty
            g.add_node("new")
            with tempfile.TemporaryDirectory() as directory:
                repo = cg.Repository.init(directory, lock_timeout=600)
                small = generators.path_graph(3)
                repo.publish("main", small, base=None)
                lock = repo.path / "refs" / "main.lock"
                lock.write_text("another writer")
                print("a lock:", lateness(lambda: repo.publish("main", path, base=None)))
                lock.unlink()
                server = repo.serve()
                print("a server:", lateness(server.wait))
                server.stop()
            """
        )
        self.assertEqual(len(lines), 4)
        self.check_lateness(lines)

    def test_a_signal_handler_can_use_the_library(self) -> None:
        lines = self.run_script(
            """
            version = generators.path_graph(2_000)
            g = version.branch()
            answers, busy, handled = [], False, threading.Event()

            def handler(number, frame):
                if busy:  # otherwise it comes between two calls
                    answer()
                handled.set()

            def answer():
                # A version, a block of its own, the graph in use.
                answers.append(len(alg.connected_components(version)))
                with cg.cancellation(timeout=0):
                    try:
                        alg.closeness_centrality(version)
                    except cg.ComputationTimeoutError:
                        answers.append("timed out")
                try:
                    answers.append(len(g))
                except RuntimeError as e:
                    answers.append("in use" in str(e))

            signal.signal(signal.SIGINT, handler)

            def during(call):
                "The result of `call`, with Ctrl+C every 0.1 seconds, but not faster than somebody answers."
                global busy
                stop = threading.Event()

                def press():
                    while not stop.wait(0.1):
                        handled.clear()
                        signal.raise_signal(signal.SIGINT)
                        while not handled.wait(0.1) and not stop.is_set():
                            pass

                presser = threading.Thread(target=press)
                presser.start()
                busy = True
                try:
                    return call()
                finally:
                    busy = False
                    stop.set()
                    presser.join()

            # The calls get longer until one is still running when a signal comes.
            nodes = 2_000
            while not answers:
                nodes *= 2
                longer = generators.path_graph(nodes)
                scores = during(lambda: alg.betweenness_centrality(longer))
            assert scores == alg.betweenness_centrality(longer)
            assert answers[:3] == [1, "timed out", 2_000], answers
            answers.clear()
            rows, text = 100_000, "UNWIND range(1, $rows) AS i WITH max(i) AS last MATCH (a) SET a.x = last"
            while True not in answers:
                rows *= 2
                assert during(lambda: cg.execute(g, text, {"rows": rows})).rows == ()
            assert set(answers) <= {1, "timed out", True, 2_000}, answers
            print(len(g))

            # Its exceptions end the computation.
            def failing(number, frame):
                raise LookupError("from the handler")

            signal.signal(signal.SIGINT, failing)
            try:
                during(lambda: alg.betweenness_centrality(path))
            except LookupError as e:
                print(e)
            """
        )
        self.assertEqual(lines, ["2000", "from the handler"])

    def test_only_the_main_thread_handles_signals(self) -> None:
        lines = self.run_script(
            """
            token = cg.CancellationToken()
            ends = []

            def work():
                try:
                    with cg.cancellation(token):
                        alg.betweenness_centrality(path)
                except BaseException as e:
                    ends.append(type(e).__name__)

            worker = threading.Thread(target=work)
            worker.start()
            print("waiting in Python:", lateness(lambda: time.sleep(60) if sys.platform != "win32" else [
                time.sleep(0.01) for _ in range(6000)]))
            assert worker.is_alive() and ends == []
            token.cancel()
            worker.join()
            assert ends == ["ComputationCancelledError"]
            """
        )
        self.check_lateness(lines)


if __name__ == "__main__":
    unittest.main()
