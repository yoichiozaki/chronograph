"""Black-box tests of the installed ``chronograph`` package: core API (stdlib only)."""

from __future__ import annotations

import copy
import dataclasses
import gc
import inspect
import os
import subprocess
import sys
import threading
import time
import typing
import unittest
import weakref
from collections.abc import Callable, Iterator
from typing import Any, assert_type

import chronograph as cg
from _interpreter import others_run_during
from chronograph import algorithms, generators, ontology, rdf, shacl, sparql


def tokyo() -> cg.Snapshot:
    g = cg.Graph(directed=True)
    g.add_nodes(["Tokyo", "Nagoya", "Osaka", "Fukuoka"])
    g.add_edges([("Tokyo", "Nagoya", 3), ("Nagoya", "Osaka", 2), ("Tokyo", "Osaka", 9), ("Osaka", "Fukuoka", 4)])
    return g.commit("baseline")


class Provenance(unittest.TestCase):
    def test_native_module_belongs_to_this_interpreter(self) -> None:
        import importlib.metadata

        import chronograph._native as native

        self.assertTrue(native.__file__.startswith(sys.prefix), (native.__file__, sys.prefix))
        self.assertEqual(cg.__version__, importlib.metadata.version("chronograph-vg"))
        self.assertIsNotNone(cg.__doc__)
        self.assertEqual(sorted(cg.__all__), sorted(set(cg.__all__)))
        for name in cg.__all__:
            self.assertTrue(hasattr(cg, name), name)


class Validation(unittest.TestCase):
    def test_mutators_return_none(self) -> None:
        g = cg.Graph()
        self.assertIsNone(g.add_node("a"))  # type: ignore[func-returns-value]
        self.assertIsNone(g.add_nodes(["b", "c"]))  # type: ignore[func-returns-value]
        self.assertIsNone(g.add_edge("a", "b"))  # type: ignore[func-returns-value]
        self.assertIsNone(g.add_edges([("b", "c", 2)]))  # type: ignore[func-returns-value]
        self.assertIsNone(g.set_weight("a", "b", 5))  # type: ignore[func-returns-value]
        self.assertIsNone(g.remove_edge("a", "b"))  # type: ignore[func-returns-value]
        self.assertIsNone(g.remove_node("c"))  # type: ignore[func-returns-value]
        self.assertEqual(g.commit().edge_count, 0)

    def test_id_types(self) -> None:
        g = cg.Graph()
        for bad in (1, None, b"a", True, 1.5, ("a",)):
            with self.assertRaises(TypeError):
                g.add_node(bad)  # type: ignore[arg-type]
        with self.assertRaises(ValueError):
            g.add_node("")
        g.add_node("a")
        with self.assertRaises(TypeError):
            g.add_edge("a", 1, 1)  # type: ignore[arg-type]
        self.assertFalse(g.commit().has_node(""))

    def test_weight_validation_order_and_bounds(self) -> None:
        g = cg.Graph()
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b", 0)
        for bad, exc in (
            (True, TypeError),
            (False, TypeError),
            (1.0, TypeError),
            ("3", TypeError),
            (None, TypeError),
            (-1, ValueError),
            (2**64, OverflowError),
            (10**30, OverflowError),
        ):
            with self.subTest(bad=bad), self.assertRaises(exc):
                g.set_weight("a", "b", bad)  # type: ignore[arg-type]
        g.set_weight("a", "b", 2**64 - 1)
        s = g.commit()
        self.assertEqual(s.weight("a", "b"), 2**64 - 1)

        class MyInt(int):
            pass

        g.set_weight("a", "b", MyInt(7))
        self.assertEqual(g.weight("a", "b"), 7)

    def test_duplicates_missing_and_key_errors(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b", 1)
        with self.assertRaises(ValueError):
            g.add_edge("b", "a", 1)
        with self.assertRaises(ValueError):
            g.add_node("a")
        with self.assertRaises(KeyError) as ctx:
            g.add_edge("a", "zz", 1)
        self.assertEqual(ctx.exception.args[0], "zz")
        with self.assertRaises(KeyError):
            g.remove_node("zz")
        g.add_node("c")
        with self.assertRaises(KeyError) as ctx2:
            g.remove_edge("a", "c")
        self.assertEqual(ctx2.exception.args[0], ("a", "c"))
        with self.assertRaises(KeyError):
            g.set_weight("c", "a", 3)
        s = g.commit()
        with self.assertRaises(KeyError):
            s.weight("a", "c")
        with self.assertRaises(KeyError):
            s.neighbors("missing")

    def test_failed_edits_leave_state_and_pending_changes_untouched(self) -> None:
        base = tokyo()
        g = base.branch()
        g.set_weight("Tokyo", "Osaka", 7)
        failures: list[Callable[[], object]] = [
            lambda: g.add_node("Tokyo"),
            lambda: g.add_edge("Tokyo", "Kyoto", 1),
            lambda: g.remove_edge("Osaka", "Tokyo"),
            lambda: g.add_edge("Tokyo", "Nagoya", -5),
            lambda: g.add_nodes(["Kyoto", "Nara", "Kyoto"]),
            lambda: g.add_edges([("Tokyo", "Fukuoka", 1), ("Nagoya", "Kyoto", 2)]),
        ]
        for f in failures:
            with self.assertRaises((ValueError, KeyError)):
                f()
        d = cg.diff(base, g.commit())
        self.assertEqual(len(d), 1)
        self.assertEqual(d.weight_changes, [("Tokyo", "Osaka", 9, 7)])


class Batches(unittest.TestCase):
    def test_generator_error_mid_batch_is_atomic(self) -> None:
        g = cg.Graph()

        def nodes() -> Iterator[str]:
            yield "a"
            yield "b"
            raise RuntimeError("boom")

        with self.assertRaises(RuntimeError):
            g.add_nodes(nodes())
        self.assertEqual(g.node_count, 0)
        g.add_nodes(["a", "b", "c"])

        def edges() -> Iterator[tuple[str, str, int]]:
            yield ("a", "b", 1)
            raise KeyError("from generator")

        with self.assertRaises(KeyError):
            g.add_edges(edges())
        self.assertEqual(g.edge_count, 0)
        with self.assertRaises(TypeError):
            g.add_edges([("a", "b", 1), ("a", "c")])  # type: ignore[list-item]
        with self.assertRaises(TypeError):
            g.add_edges([("a", "b", 1), ("a", "c", 1.5)])  # type: ignore[list-item]
        with self.assertRaises(TypeError):
            g.add_nodes(["x", 3])  # type: ignore[list-item]
        self.assertEqual((g.node_count, g.edge_count), (3, 0))
        self.assertFalse(g.has_node("x"))

    def test_duplicate_undirected_pairs_in_one_batch(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b", "c"])
        with self.assertRaises(ValueError):
            g.add_edges([("a", "b", 1), ("c", "a", 1), ("b", "a", 2)])
        self.assertEqual(g.edge_count, 0)
        g.add_edges([["a", "b", 1], ("c", "a", 1)])
        self.assertEqual(g.commit().edges(), [("a", "b", 1), ("a", "c", 1)])

    def test_reentrant_generator_reads_the_graph(self) -> None:
        g = cg.Graph()
        g.add_nodes(["a", "b", "c"])

        def edges() -> Iterator[tuple[str, str, int]]:
            for v in ("b", "c"):
                assert g.has_node(v)
                yield ("a", v, g.node_count)

        g.add_edges(edges())
        self.assertEqual(g.commit().neighbors("a"), [("b", 3), ("c", 3)])

    def test_conversion_failures_do_not_hide_earlier_errors(self) -> None:
        # The first problem in input order is reported, whether it is a conversion error or a
        # graph error, and nothing changes.
        base = cg.from_edges([("a", "b")])
        g = base.branch()
        g.set_weight("a", "b", 2)

        def reading() -> Iterator[tuple[str, str, int]]:
            yield ("a", "b", g.node_count)  # the iterable may read the graph
            raise RuntimeError("late")

        def late_failure() -> Iterator[str]:
            yield "a"
            raise RuntimeError("late")

        cases: list[tuple[str, Any, type[BaseException], object]] = [
            ("add_edges", [("a", "b", 1), ("a", "b", -1)], cg.EdgeExistsError, ("a", "b")),
            ("add_edges", [("a", "b", -1), ("a", "b", 1)], cg.InvalidWeightError, None),
            ("add_edges", [("a", "zz", 1), ("b", "a", 2**64)], cg.NodeNotFoundError, "zz"),
            ("add_edges", [("b", "a", 1), ("b", "a", 1), ("x",)], cg.DuplicateEdgeError, ("b", "a")),
            ("add_edges", [("a", "", 1), ("b", "a", -1)], cg.NodeNotFoundError, ""),
            ("add_edges", [("b", "a", 1), ("b", "a", -1)], cg.InvalidWeightError, None),
            ("add_edges", reading(), cg.EdgeExistsError, ("a", "b")),
            ("remove_edges", [("b", "a"), ("a",)], cg.EdgeNotFoundError, ("b", "a")),
            ("remove_edges", [("a",), ("b", "a")], TypeError, None),
            ("remove_edges", [("a", "b"), ("a", "b"), 7], cg.DuplicateEdgeError, ("a", "b")),
            ("remove_nodes", ["zz", 1], cg.NodeNotFoundError, "zz"),
            ("remove_nodes", ["a", "a", 1], cg.DuplicateNodeError, "a"),
            ("set_weights", [("b", "a", 1), ("a", "b", "x")], cg.EdgeNotFoundError, ("b", "a")),
            ("add_nodes", ["a", 1], cg.NodeExistsError, "a"),
            ("add_nodes", ["c", "c", 1], cg.DuplicateNodeError, "c"),
            ("add_nodes", ["c", "", 1], cg.InvalidNodeIdError, None),
            ("add_nodes", [1, "a"], TypeError, None),
            ("add_nodes", late_failure(), cg.NodeExistsError, "a"),
        ]
        for method, batch, cls, detail in cases:
            with self.subTest(method=method, batch=batch):
                with self.assertRaises(cls) as caught:
                    getattr(g, method)(batch)
                self.assertIs(type(caught.exception), cls)
                if detail is not None:
                    self.assertEqual(getattr(caught.exception, "edge" if isinstance(detail, tuple) else "node"), detail)
        # A late conversion error wins over the graph kind, as without earlier items.
        multi = cg.Graph(multigraph=True)
        multi.add_nodes(["a", "b"])
        with self.assertRaises(cg.InvalidWeightError):
            multi.add_edges([("a", "b", 1), ("a", "b", -1)])
        with self.assertRaises(cg.GraphKindError):
            multi.add_edges([("a", "b", 1)])
        self.assertTrue(g.uncommitted)
        self.assertEqual(cg.diff(base, g.commit()).weight_changes, [("a", "b", 1, 2)])

    def test_large_bulk_import(self) -> None:
        n = 50_000
        g = cg.Graph()
        g.add_nodes(f"n{i:05}" for i in range(n))
        g.add_edges((f"n{i:05}", f"n{(i * 7 + 1) % n:05}", i % 11) for i in range(n))
        s = g.commit("bulk")
        self.assertEqual((s.node_count, s.edge_count), (n, n))
        self.assertEqual(s.weight("n00010", "n00071"), 10)


class Versions(unittest.TestCase):
    def test_ids_parents_and_empty_commits(self) -> None:
        g = cg.Graph()
        self.assertIsNone(g.parent_id)
        root = g.commit("root")
        self.assertIsNone(root.parent_id)
        e1, e2 = g.commit(), g.commit("")
        self.assertEqual(len({root.version_id, e1.version_id, e2.version_id}), 3)
        self.assertEqual((e1.parent_id, e2.parent_id), (root.version_id, e1.version_id))
        self.assertEqual(g.parent_id, e2.version_id)
        self.assertEqual(e2.depth, 2)
        self.assertTrue(cg.diff(root, e2).is_empty)
        self.assertEqual(e1, e1)
        self.assertNotEqual(e1, e2)
        self.assertEqual(len({e1, e1, e2}), 2)

    def test_branch_isolation_and_read_api(self) -> None:
        base = tokyo()
        left, right = base.branch(), base.branch()
        left.add_node("Sendai")
        right.remove_node("Osaka")
        self.assertFalse(right.has_node("Sendai"))
        self.assertTrue(left.uncommitted)
        lsnap, rsnap = left.commit("l"), right.commit("r")
        self.assertFalse(left.uncommitted)
        self.assertEqual(base.nodes(), ["Fukuoka", "Nagoya", "Osaka", "Tokyo"])
        self.assertEqual(base.edges()[0], ("Nagoya", "Osaka", 2))
        self.assertEqual(base.neighbors("Tokyo"), [("Nagoya", 3), ("Osaka", 9)])
        self.assertEqual(base.predecessors("Osaka"), [("Nagoya", 2), ("Tokyo", 9)])
        self.assertEqual((lsnap.node_count, rsnap.node_count, base.node_count), (5, 3, 4))
        self.assertTrue(base.directed)
        self.assertEqual(base.message, "baseline")

    def test_unicode_and_utf8_order(self) -> None:
        ids = ["東京", "e\u0301", "\u00e9", "🚄", "Z", "a"]
        g = cg.Graph()
        g.add_nodes(ids)
        s = g.commit("ユニコード")
        self.assertEqual(s.nodes(), sorted(ids, key=lambda x: x.encode("utf-8")))
        self.assertEqual(s.message, "ユニコード")

    def test_reject_graph_where_snapshot_required_and_foreign_lineages(self) -> None:
        base = tokyo()
        g = base.branch()
        for call in (
            lambda: cg.sssp(g, "Tokyo"),  # type: ignore[arg-type]
            lambda: cg.diff(g, base),  # type: ignore[arg-type]
            lambda: cg.bfs(g, "Tokyo"),  # type: ignore[arg-type]
            lambda: cg.sssp(base, "Tokyo").at(g),  # type: ignore[arg-type]
            lambda: cg.connectivity(g),  # type: ignore[arg-type]
        ):
            with self.assertRaises(TypeError):
                call()
        other = tokyo()
        with self.assertRaises(ValueError):
            cg.diff(base, other)
        with self.assertRaises(ValueError):
            cg.sssp(base, "Tokyo").at(other)
        with self.assertRaises(ValueError):
            cg.sssp(base, "Tokyo").diff(cg.sssp(other, "Tokyo"))
        with self.assertRaises(ValueError):
            cg.sssp(base, "Tokyo").diff(cg.sssp(base, "Osaka"))


class Algorithms(unittest.TestCase):
    def test_traversals_and_shortest_path(self) -> None:
        s = tokyo()
        self.assertEqual(cg.bfs(s, "Tokyo"), ["Tokyo", "Nagoya", "Osaka", "Fukuoka"])
        self.assertEqual(cg.dfs(s, "Tokyo"), ["Tokyo", "Nagoya", "Osaka", "Fukuoka"])
        self.assertEqual(cg.shortest_path(s, "Tokyo", "Fukuoka"), ["Tokyo", "Nagoya", "Osaka", "Fukuoka"])
        self.assertEqual(cg.shortest_path(s, "Tokyo", "Tokyo"), ["Tokyo"])
        self.assertIsNone(cg.shortest_path(s, "Fukuoka", "Tokyo"))
        with self.assertRaises(KeyError):
            cg.bfs(s, "Kyoto")

    def test_paths_modes_stats_and_diffs(self) -> None:
        base = tokyo()
        paths = cg.sssp(base, "Tokyo")
        self.assertEqual((paths.mode, paths.source, paths.version_id), ("build", "Tokyo", base.version_id))
        self.assertEqual(paths.at(base).mode, "build")
        stats = paths.stats
        stats["mode"] = "tampered"  # type: ignore[typeddict-item]
        self.assertEqual(paths.stats["mode"], "build")
        self.assertEqual(
            set(paths.stats),
            {
                "mode",
                "reason",
                "version_steps",
                "changed_edges",
                "scanned_edges",
                "successful_relaxations",
                "changed_labels",
                "seed_checks",
                "heap_pushes",
                "heap_pops",
                "copied_blocks",
                "invalidated_labels",
                "densified",
            },
        )
        empty = base.branch()
        same = paths.at(empty.commit("nothing"))
        self.assertEqual(same.mode, "incremental")
        self.assertEqual(same.stats["scanned_edges"], 0)
        g = base.branch()
        g.remove_node("Tokyo")
        with self.assertRaises(ValueError):
            paths.at(g.commit("no source"))
        self.assertEqual(paths.distance_to("Fukuoka"), 9)
        d = paths.diff(paths.at(base.branch().commit()))
        self.assertEqual(d, {})

    def test_connectivity(self) -> None:
        g = cg.Graph(directed=False)
        g.add_nodes(["a", "b", "c"])
        c = cg.connectivity(g.commit())
        self.assertEqual((c.component_count, c.mode), (3, "build"))
        self.assertTrue(c.connected("a", "a"))
        g.add_edge("a", "c", 0)
        c2 = c.at(g.commit())
        self.assertEqual((c2.component_count, c2.mode, c2.stats["unions"]), (2, "incremental", 1))
        with self.assertRaises(KeyError):
            c2.connected("a", "zz")
        with self.assertRaises(ValueError):
            c2.at(c.snapshot)
        with self.assertRaises(ValueError):
            cg.connectivity(tokyo())

    def test_huge_distances_are_exact_python_ints(self) -> None:
        g = cg.Graph()
        g.add_nodes(["a", "b", "c", "d"])
        w = 2**64 - 1
        g.add_edges([("a", "b", w), ("b", "c", w), ("c", "d", w)])
        p = cg.sssp(g.commit(), "a")
        self.assertEqual(p.distance_to("d"), 3 * w)
        self.assertIsInstance(p.distance_to("d"), int)


class Lifetimes(unittest.TestCase):
    def test_objects_outlive_their_owners(self) -> None:
        g = cg.Graph()
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b", 4)
        snap = g.commit()
        paths = cg.sssp(snap, "a")
        wg, ws = weakref.ref(g), weakref.ref(snap)
        del g, snap
        gc.collect()
        self.assertIsNone(wg())
        self.assertIsNone(ws())
        self.assertEqual(paths.path_to("b"), ["a", "b"])
        self.assertEqual(paths.snapshot.edge_count, 1)
        child = paths.snapshot.branch()
        child.add_edge("b", "a", 1)
        nxt = paths.at(child.commit())
        wp = weakref.ref(paths)
        del paths, child
        gc.collect()
        self.assertIsNone(wp())
        self.assertEqual(nxt.distance_to("b"), 4)

    def test_repr(self) -> None:
        g = cg.Graph(directed=False)
        g.add_node("x")
        self.assertEqual(repr(g), "Graph(directed=False, nodes=1, edges=0, parent_id=None, uncommitted=True)")
        s = g.commit("m")
        self.assertIn("Snapshot(version_id=", repr(s))
        self.assertIn('message="m"', repr(s))
        self.assertIn("mode='build'", repr(cg.sssp(s, "x")))
        self.assertIn("component_count=1", repr(cg.connectivity(s)))
        expected = (
            "Diff(added_nodes=0, removed_nodes=0, added_edges=0, removed_edges=0, weight_changes=0, "
            "node_attr_changes=0, edge_attr_changes=0)"
        )
        self.assertEqual(repr(cg.diff(s, s)), expected)

    def test_threads_share_snapshots(self) -> None:
        n = 20_000
        g = cg.Graph()
        g.add_nodes(f"v{i:05}" for i in range(n))
        g.add_edges((f"v{i - 1:05}", f"v{i:05}", 1) for i in range(1, n))
        base = g.commit()
        results: list[int | None] = []
        lock = threading.Lock()

        def work(k: int) -> None:
            w = base.branch()
            w.add_edge("v00000", f"v{n - 1 - k:05}", k)
            p = cg.sssp(w.commit(), "v00000")
            with lock:
                results.append(p.distance_to(f"v{n - 1 - k:05}"))

        threads = [threading.Thread(target=work, args=(k,)) for k in range(6)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(sorted(r for r in results if r is not None), list(range(6)))
        self.assertEqual(cg.sssp(base, "v00000").distance_to(f"v{n - 1:05}"), n - 1)


def containers(value: object) -> list[Any]:
    """Every list and dict in ``value``, at any depth."""
    if isinstance(value, list | tuple):
        inside: list[object] = list(value)
    elif isinstance(value, dict):
        inside = list(value.values())
    elif dataclasses.is_dataclass(value):
        inside = [getattr(value, field.name) for field in dataclasses.fields(value) if field.name[0] != "_"]
    else:
        return []
    own = [value] if isinstance(value, list | dict) else []
    return own + [found for item in inside for found in containers(item)]


class Ownership(unittest.TestCase):
    """Lists and dicts belong to whoever asked for them: changing one changes neither the object it
    came from nor what the next reader gets."""

    def setUp(self) -> None:
        g = cg.Graph(directed=True)
        g.add_node("a", {"tags": ["x", {"deep": [1]}], "label": "N"})
        g.add_nodes(["b", "c"])
        g.add_edges([("a", "b", 3), ("b", "c", 2)])
        g.set_edge_attr("a", "b", "log", [{"n": 1}])
        self.old = g.commit("old", timestamp=1)
        g.set_node_attr("a", "tags", ["y", {"deep": [2]}])
        g.add_edge("c", "a", 1)
        self.new = g.commit("new", timestamp=2)
        g.set_node_attr("a", "tags", [])
        self.later = g.commit("later", timestamp=3)
        m = cg.Graph(directed=True, multigraph=True)
        m.add_nodes(["a", "b"])
        m.add_parallel_edge("a", "b", 3, {"log": [1]}, key="tags")
        self.multi = m.commit("parallel")
        self.ring = cg.from_edges([("a", "b", 1), ("b", "c", 2), ("a", "c", 3)], directed=False)
        self.zoo = rdf.parse(
            """@prefix : <http://ex/> . @prefix owl: <http://www.w3.org/2002/07/owl#> .
            @prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
            :Cat rdfs:subClassOf :Pet . :Pet rdfs:subClassOf :Cat . :Cat owl:disjointWith :Dog .
            :Mule rdfs:subClassOf :Cat, :Dog . :tom a :Cat, :Dog .""",
            "turtle",
        )
        self.shapes = shacl.Shapes(
            """@prefix sh: <http://www.w3.org/ns/shacl#> .
            <http://ex/S> sh:targetNode <http://ex/tom> ; sh:property [ sh:path <http://ex/name> ; sh:minCount 1 ] ."""
        )
        # One with an optimum, and one without a bound.
        self.programs = [
            algorithms.LinearProgram([1, 2], [([1, 1], ">=", 3)]),
            algorithms.LinearProgram([-1, 0], [([1, -1], "<=", 1)]),
        ]

    def failure(self, call: Callable[[], object]) -> cg.ChronographError:
        with self.assertRaises(cg.ChronographError) as caught:
            call()
        return caught.exception

    def merge(self) -> cg.Snapshot:
        """Fails with a conflict of lists: both sides changed ``tags``."""
        other = self.old.branch()
        other.set_node_attr("a", "tags", ["z"])
        return cg.merge(self.new, other.commit())

    def objects(self) -> list[object]:
        """One object of every public class that reads its own state again."""
        s, u = self.new, self.ring
        read = "MATCH (n)-[r]->(m) RETURN n.tags, r, properties(n), collect(m)"
        rules = 'tagged(X, V) :- attr(X, "tags", V).'
        debt = cg.from_edges([("a", "b", 1, {"weight": -1.0}), ("b", "a", 1, {"weight": -1.0})])
        return [
            *(s, self.multi, cg.diff(self.old, s)),
            *(cg.sssp(s, "a"), cg.strong_components(s), cg.max_flow(s, "a", "c"), cg.dominators(s, "a")),
            *(cg.connectivity(u), cg.triangles(u), cg.core_numbers(u), cg.spanning_forest(u)),
            *(cg.pagerank_index(s), cg.local_index(s, lambda snapshot, node: [node, {"k": [node]}])),
            *(cg.datalog(s, rules), cg.standing_query(s, read, {"unused": [1]})),
            sparql.standing_query(self.zoo, "SELECT * { ?s ?p ?o }", {"unused": 1}),
            cg.datalog(self.old, rules).changes(cg.datalog(s, rules)),
            *(ontology.reasoner(self.zoo), self.shapes, shacl.validator(self.zoo, self.shapes)),
            *(program.solve() for program in self.programs),
            algorithms.multicommodity_flow(s, [("a", "c")]),
            self.failure(self.merge),
            self.failure(lambda: cg.topological_sort(s)),
            self.failure(lambda: algorithms.johnson(debt)),
            self.failure(lambda: algorithms.linear_program([1], [([2], ">=", 1)], integers=[0], max_nodes=1)),
            self.failure(lambda: algorithms.louvain_communities(u, max_moves=0)),
        ]

    def data(self) -> list[Callable[[], object]]:
        """Calls that return plain data (dataclasses and named tuples)."""
        s, zoo, axiom = self.new, self.zoo, ontology.Correspondence("http://ex/Cat", "http://ex/Dog")
        read = "MATCH (n)-[r]->(m) RETURN n.tags AS tags, r"
        standing = cg.standing_query(self.old, read)
        conflict = self.failure(self.merge)
        assert isinstance(conflict, cg.MergeConflictError)
        return [
            lambda: cg.query(s, read),
            lambda: cg.execute(s.branch(), "MATCH (n)-[r]->(m) SET m.seen = 1 RETURN r"),
            lambda: standing.changes(standing.at(s)),
            lambda: cg.query_history(s, read),
            lambda: cg.query_history(s, read).spans[0],
            lambda: cg.pagerank(s),
            lambda: cg.label_propagation(s),
            lambda: ontology.integrate(zoo, zoo, [axiom]),
            lambda: ontology.generate_pair(classes=3, properties=1),
            lambda: conflict.conflicts[0],
        ]

    def test_what_an_object_returns_can_be_changed_without_changing_the_object(self) -> None:
        # Arguments for the required parameters of the members, by name.
        arguments: dict[str, object] = {
            **{"id": "a", "u": "a", "v": "b", "node": "a", "a": "a", "b": "b", "key": "tags", "k": 1, "timestamp": 1},
            **{"policy": "dynamic", "name": "tagged", "fact": ("a", ["y", {"deep": [2]}]), "directed": True},
            **{"cls": "http://ex/Mule", "triple": ("http://ex/tom", rdf.RDF + "type", "http://ex/Pet")},
            "inconsistency": ontology.reasoner(self.zoo).inconsistencies()[0],
        }
        found: dict[str, set[str]] = {}

        def read(obj: object, name: str) -> object:
            value = getattr(obj, name)
            if not callable(value) or inspect.isfunction(value):
                return value
            its = {"target": getattr(obj, "snapshot", obj), "other": obj, "versions": [self.new]}
            its["version_id"] = getattr(obj, "version_id", None)
            if isinstance(obj, cg.StandingQuery):
                its["other"] = obj.at(self.later)
            elif isinstance(obj, (sparql.StandingQuery, ontology.Reasoner)):
                its["versions"] = [obj.snapshot]
            elif isinstance(obj, cg.Diff):
                its["other"] = obj.inverse()
            elif isinstance(obj, shacl.Validator):
                its |= {"node": "http://ex/tom", "shape": "http://ex/S", "result": obj.results[0]}
                its["versions"] = [obj.snapshot]
            elif isinstance(obj, algorithms.LinearProgramResult):
                its |= {"program": self.programs[obj.status != "optimal"], "variable": 0, "constraint": 0}
            elif isinstance(obj, algorithms.MulticommodityFlowResult):
                its |= {"snapshot": self.new, "commodities": [("a", "c")]}
            required = [p for p in inspect.signature(value).parameters.values() if p.default is p.empty]
            named = {p.name: its.get(p.name, arguments.get(p.name)) for p in required}
            keywords = {p.name: named.pop(p.name) for p in required if p.kind is p.KEYWORD_ONLY}
            return value(*named.values(), **keywords)

        for obj in self.objects():
            kind = type(obj).__name__
            inherited = {*dir(Exception)} if isinstance(obj, Exception) else {"from_bytes"}
            for name in dir(obj):
                if name.startswith("_") or name in inherited:
                    continue
                if name in ("cost_range", "rhs_range") and getattr(obj, "status", "optimal") != "optimal":
                    continue  # there is no basis whose range it could be
                with self.subTest(kind=kind, member=name):
                    try:
                        first = read(obj, name)
                    except cg.GraphKindError:  # the members of multigraphs, on a simple graph
                        continue
                    if not (reached := containers(first)):
                        continue
                    found.setdefault(kind, set()).add(name)
                    expected = copy.deepcopy(first)
                    for container in reached:
                        if isinstance(container, list):
                            container.append("changed by a caller")
                        else:
                            container.clear()
                    self.assertEqual(read(obj, name), expected)
        # What the sweep must have reached.
        for kind, names in {
            "Snapshot": {"node_attrs", "edges", "parallel_edges", "parallel_edge_history", "timeline"},
            "Diff": {"added_edges", "node_attr_changes"},
            "StandingQuery": {"result", "params", "stats", "changes", "timeline"},
            "LinearProgramResult": {"x", "duals", "reduced_costs", "ray", "stats"},
            "MulticommodityFlowResult": {"routed", "flows", "lengths", "potentials", "stats"},
            "Datalog": {"relation", "relations", "explain", "stats", "timeline"},
            "DatalogChanges": {"added", "removed"},
            "LocalIndex": {"value", "values", "stats"},
            "Reasoner": {
                *("triples", "equivalent_classes", "explain", "explain_unsatisfiable", "explain_inconsistency"),
                "timeline",
            },
            "Validator": {"results", "stats", "timeline", "focus_node_counts", "severity_counts"},
            "MergeConflictError": {"conflicts"},
            "ConvergenceError": {"best_x", "best_communities"},
        }.items():
            self.assertLessEqual(names, found[kind], kind)

    def test_plain_data_is_made_for_each_call(self) -> None:
        for make in self.data():
            one, two = make(), make()
            with self.subTest(kind=type(one).__name__):
                self.assertTrue(containers(one))
                self.assertFalse({id(c) for c in containers(one)} & {id(c) for c in containers(two)})

    def test_every_public_class_with_lists_or_dicts_is_covered(self) -> None:
        covered = {type(obj) for obj in self.objects()} | {type(make()) for make in self.data()}
        covered |= {cg.ReplayConflictError}  # a MergeConflictError
        # Not values: a workspace, repositories and what belongs to them.
        covered |= {cg.Graph, cg.Repository, cg.RemoteRepository, cg.RepositoryServer, cg.Transaction, cg.CommitInfo}
        covered |= {cg.Push}
        for module in (cg, algorithms, rdf, sparql, shacl, ontology):
            for name in module.__all__:
                cls = getattr(module, name)
                if not inspect.isclass(cls) or cls in covered or typing.is_typeddict(cls):
                    continue
                with self.subTest(module=module.__name__, name=name):
                    hints: dict[str, object] = dict(typing.get_type_hints(cls))
                    for key, member in vars(cls).items():
                        if isinstance(member, property):
                            hints[key] = typing.get_type_hints(member.fget)
                    self.assertNotRegex(str(hints), r"\b(list|dict)\[")

    def test_results_without_lists_and_dicts_are_shared(self) -> None:
        names = cg.standing_query(self.new, "MATCH (n) RETURN n")
        self.assertIs(names.result, names.result)
        with self.assertRaises(TypeError):
            rdf.PREFIXES["ex"] = "http://ex/"  # type: ignore[index]


class Annotations(unittest.TestCase):
    """``typing.get_type_hints`` resolves the annotations of everything public, for the tools that make
    schemas and documentation from them. (Functions and methods of the native module have none.)"""

    def annotated(self) -> Iterator[tuple[str, Any]]:
        """Every public function, class, method and property getter that is written in Python."""
        for module in (cg, algorithms, generators, rdf, sparql, shacl, ontology):
            for name in module.__all__:
                shown = getattr(module, name)
                if inspect.isfunction(shown):
                    yield f"{module.__name__}.{name}", shown
                elif inspect.isclass(shown):
                    yield f"{module.__name__}.{name}", shown
                    for owner in (c for c in shown.__mro__ if c.__module__.startswith("chronograph")):
                        for key, member in vars(owner).items():
                            function = member.fget if isinstance(member, property) else member
                            function = getattr(function, "__func__", function)
                            # The methods that NamedTuple writes belong to a module of their own.
                            if inspect.isfunction(function) and function.__module__ == owner.__module__:
                                yield f"{module.__name__}.{name}.{key}", function

    def test_every_annotation_resolves(self) -> None:
        resolved = 0
        for label, obj in self.annotated():
            with self.subTest(label):
                hints = typing.get_type_hints(obj)
                resolved += len(hints)
                if inspect.isfunction(obj):
                    signature = inspect.signature(obj)
                    names = {n for n, p in signature.parameters.items() if p.annotation is not p.empty}
                    if signature.return_annotation is not signature.empty:
                        names.add("return")
                    self.assertEqual(names, set(hints))
        self.assertGreater(resolved, 500)

    def test_annotations_name_what_they_describe(self) -> None:
        document = str | bytes | bytearray | memoryview | os.PathLike[str]
        self.assertEqual(typing.get_type_hints(rdf.parse)["source"], document)
        self.assertEqual(typing.get_type_hints(rdf.canonicalize)["source"], cg.Snapshot | document)
        self.assertEqual(typing.get_type_hints(sparql.query)["return"], sparql.Solutions | bool | sparql.Triples)
        s = cg.from_edges([("a", "b")])
        zoo = rdf.parse("", "nt")
        checks: list[tuple[Any, dict[str, Any]]] = [
            (cg.StandingQuery, dict(cg.standing_query(s, "MATCH (n) RETURN n").stats)),
            (sparql.StandingQuery, dict(sparql.standing_query(zoo, "ASK {}").stats)),
            (ontology.Reasoner, dict(ontology.reasoner(zoo).stats)),
            (shacl.Validator, dict(shacl.validator(zoo, shacl.Shapes("")).stats)),
        ]
        for cls, stats in checks:
            with self.subTest(cls=cls.__name__):
                described = typing.get_type_hints(typing.get_type_hints(cls.stats.fget)["return"])
                self.assertEqual(set(described), set(stats))
                for key, value in stats.items():
                    kinds = typing.get_args(described[key]) or (described[key],)
                    self.assertIn(value if key == "mode" else type(value), kinds, key)

    def test_networkx_pyarrow_and_rdflib_stay_optional(self) -> None:
        code = """
import collections.abc, sys, typing
sys.modules["networkx"] = sys.modules["pyarrow"] = sys.modules["rdflib"] = None  # importing them would raise
import chronograph as cg
from chronograph import rdf
from chronograph.typing import ArrowStream
graph = typing.get_type_hints(cg.from_networkx)["graph"]
assert isinstance(typing.get_type_hints(cg.to_networkx)["return"], type(graph))
assert not isinstance(cg.Graph(), typing.get_origin(graph))
assert typing.get_type_hints(cg.from_arrow)["edges"] is ArrowStream
assert typing.get_type_hints(cg.ArrowTables) == {"edges": ArrowStream, "nodes": ArrowStream}
assert typing.get_type_hints(rdf.from_rdflib)["graph"] is collections.abc.Iterable
assert typing.get_type_hints(rdf.to_rdflib)["return"] is collections.abc.Iterable
"""
        run = subprocess.run([sys.executable, "-I", "-X", "utf8", "-c", code], capture_output=True, encoding="utf-8")
        self.assertEqual((run.returncode, run.stderr), (0, ""))


class Interpreter(unittest.TestCase):
    def test_returned_classes_cannot_be_constructed(self) -> None:
        # Snapshots, indexes and repository records come from functions and methods only; the
        # stubs reject direct construction too (strict mypy reports an unused ignore otherwise).
        calls: list[Callable[[], object]] = [
            lambda: cg.Snapshot(),  # type: ignore[call-arg]
            lambda: cg.Paths(),  # type: ignore[call-arg]
            lambda: cg.Components(),  # type: ignore[call-arg]
            lambda: cg.StrongComponents(),  # type: ignore[call-arg]
            lambda: cg.Triangles(),  # type: ignore[call-arg]
            lambda: cg.CoreNumbers(),  # type: ignore[call-arg]
            lambda: cg.MaxFlow(),  # type: ignore[call-arg]
            lambda: cg.PageRankIndex(),  # type: ignore[call-arg]
            lambda: cg.LocalIndex(),  # type: ignore[call-arg]
            lambda: cg.DatalogChanges(),  # type: ignore[call-arg]
            lambda: cg.CommitInfo(),  # type: ignore[call-arg]
            lambda: cg.GcReport(),  # type: ignore[call-arg]
            lambda: cg.PackReport(),  # type: ignore[call-arg]
            lambda: cg.VerifyReport(),  # type: ignore[call-arg]
            lambda: cg.RepairReport(),  # type: ignore[call-arg]
            lambda: cg.RepositoryServer(),  # type: ignore[call-arg]
            lambda: cg.Push(),  # type: ignore[call-arg]
            lambda: cg.Transaction(),  # type: ignore[call-arg]
        ]
        for call in calls:
            with self.assertRaisesRegex(TypeError, "cannot create"):
                call()
        for cls, name in (
            (cg.StandingQuery, "chronograph.standing_query"),
            (sparql.StandingQuery, "chronograph.sparql.standing_query"),
            (ontology.Reasoner, "chronograph.ontology.reasoner"),
            (shacl.Validator, "chronograph.shacl.validator"),
        ):
            for wrong in (None, "MATCH (n) RETURN n", cg.Graph().commit()):
                with self.assertRaisesRegex(TypeError, rf"^create .* with {name}\(\)$"):
                    cls(wrong)  # type: ignore[arg-type]
        s = cg.from_edges([("a", "b")], directed=False)
        assert_type(s, cg.Snapshot)
        assert_type(cg.sssp(s, "a"), cg.Paths)
        assert_type(cg.connectivity(s), cg.Components)
        assert_type(cg.strong_components(cg.from_edges([("a", "b")])), cg.StrongComponents)
        assert_type(cg.triangles(s), cg.Triangles)
        assert_type(cg.core_numbers(s), cg.CoreNumbers)
        assert_type(cg.max_flow(s, "a", "b"), cg.MaxFlow)
        assert_type(cg.pagerank_index(s), cg.PageRankIndex)
        assert_type(cg.local_index(s, lambda snapshot, node: 1), cg.LocalIndex)
        assert_type(cg.Graph(), cg.Graph)
        assert_type(cg.Diff(), cg.Diff)

    def test_keyword_arguments_and_signatures(self) -> None:
        import inspect

        g = cg.Graph(directed=False)
        g.add_nodes(ids=["a", "b"])
        g.add_edge(u="a", v="b", weight=3)
        g.set_weight("a", "b", weight=4)
        s = g.commit(message="kw")
        self.assertEqual((s.message, s.weight("b", "a")), ("kw", 4))
        p = cg.sssp(snapshot=s, source="a")
        self.assertEqual(p.distance_to(node="b"), 4)
        params = list(inspect.signature(cg.Graph.add_edge).parameters)
        self.assertEqual(params, ["self", "u", "v", "weight", "attrs"])
        sig = inspect.signature(cg.shortest_path)
        self.assertEqual(list(sig.parameters), ["snapshot", "source", "target", "weighted"])
        self.assertEqual(sig.parameters["weighted"].kind, inspect.Parameter.KEYWORD_ONLY)
        self.assertIs(sig.parameters["weighted"].default, True)
        self.assertIn("weight", (cg.Graph.add_edge.__doc__ or "") + str(inspect.signature(cg.Graph.add_edge)))

    def test_native_work_releases_the_interpreter(self) -> None:
        n = 300_000
        g = cg.Graph()
        g.add_nodes(f"c{i:06}" for i in range(n))
        g.add_edges((f"c{i - 1:06}", f"c{i:06}", 1) for i in range(1, n))
        snap = g.commit()
        self.assertTrue(others_run_during(lambda: cg.sssp(snap, "c000000")))

    def test_interpreter_probe_fails_promptly_with_the_error_of_the_call(self) -> None:
        def broken() -> None:
            raise RuntimeError("injected")

        before, started = threading.active_count(), time.monotonic()
        with self.assertRaisesRegex(RuntimeError, "injected"):
            others_run_during(broken, within=60)
        self.assertLess(time.monotonic() - started, 60)
        self.assertEqual(threading.active_count(), before)


if __name__ == "__main__":
    unittest.main()
