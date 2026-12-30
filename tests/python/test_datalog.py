"""Black-box tests of the incremental Datalog engine (``cg.datalog``) of the installed package.

Random version histories (insertions, deletions, attribute changes, branches) compare every
index version, advanced under both policies and evaluated fresh, with pure-Python oracles:
transitive closure by breadth-first search (and with ``cg.algorithms.transitive_closure`` and,
when installed, NetworkX), same generation by enumerating walks, a negation and an aggregate
evaluated from their definitions. The change feeds between any two of the versions are compared
with the differences of the oracles' relations. Explanations are checked step by step: every step
is a fact that holds and every rule step an instance of its rule whose premises hold, without
cycles.
"""

from __future__ import annotations

import copy
import math
import pickle
import random
import re
import threading
import unittest
from collections import Counter
from collections.abc import Callable
from typing import Any, assert_type

import chronograph as cg
from chronograph import rdf, sparql
from chronograph.typing import DatalogStep

try:
    import networkx as nx
except ImportError:  # pragma: no cover - depends on the environment
    nx = None

TC = "tc(X, Y) :- edge(X, Y).\ntc(X, Z) :- tc(X, Y), edge(Y, Z)."

PROGRAM = """
tc(X, Y) :- edge(X, Y).
tc(X, Z) :- tc(X, Y), edge(Y, Z).
sink(X) :- node(X), !edge(X, _).
deg(X, N) :- node(X), N = count : { edge(X, _) }.
heavy(X, S) :- node(X), S = sum W : { edge(X, _, W) }, S >= 4.
tagged(X, K) :- attr(X, "k", K), K > 0.
"""

Pairs = set[tuple[str, str]]


def model_edges(s: cg.Snapshot) -> list[tuple[str, str, int]]:
    out = []
    for u, v, w in s.edges():
        out.append((u, v, w))
        if not s.directed and u != v:
            out.append((v, u, w))
    return out


def closure(s: cg.Snapshot) -> Pairs:
    succ: dict[str, set[str]] = {n: set() for n in s.nodes()}
    for u, v, _ in model_edges(s):
        succ[u].add(v)
    out: Pairs = set()
    for start in s.nodes():
        seen: set[str] = set()
        todo = list(succ[start])
        while todo:
            x = todo.pop()
            if x in seen:
                continue
            seen.add(x)
            todo.extend(succ[x])
        out |= {(start, x) for x in seen}
    return out


def expected(s: cg.Snapshot) -> dict[str, set[tuple[object, ...]]]:
    """The relations of PROGRAM, from their definitions."""
    edges = model_edges(s)
    nodes = s.nodes()
    outs: dict[str, list[tuple[str, int]]] = {n: [] for n in nodes}
    for u, v, w in edges:
        outs[u].append((v, w))
    sums = {n: sum(w for _, w in outs[n]) for n in nodes}
    tagged: set[tuple[object, ...]] = set()
    for n in nodes:
        k = s.node_attr(n, "k")
        if isinstance(k, int) and not isinstance(k, bool) and k > 0:
            tagged.add((n, k))
    return {
        "tc": set(closure(s)),
        "sink": {(n,) for n in nodes if not outs[n]},
        "deg": {(n, len({v for v, _ in outs[n]})) for n in nodes},
        "heavy": {(n, sums[n]) for n in nodes if sums[n] >= 4},
        "tagged": tagged,
    }


def as_sets(d: cg.Datalog) -> dict[str, set[tuple[object, ...]]]:
    return {name: set(d.relation(name)) for name in d.relations()}


Relations = dict[str, set[tuple[object, ...]]]


def check_changes(test: unittest.TestCase, old: tuple[cg.Datalog, Relations], new: tuple[cg.Datalog, Relations]) -> int:
    """The feed from one version to another lists the facts that only one of their models has, in
    the order of ``relation``. Returns how many there are."""
    (a, before), (b, after) = old, new
    found = a.changes(b)
    test.assertEqual(found.version_id, b.version_id)
    test.assertEqual(found.added, {name: [f for f in b.relation(name) if f not in before[name]] for name in after})
    test.assertEqual(found.removed, {name: [f for f in a.relation(name) if f not in after[name]] for name in after})
    return sum(len(facts) for side in (found.added, found.removed) for facts in side.values())


def random_edit(g: cg.Graph, rng: random.Random, n: int) -> None:
    u, v = f"n{rng.randrange(n)}", f"n{rng.randrange(n)}"
    choice = rng.randrange(6)
    if choice <= 1 and g.has_node(u) and g.has_node(v) and not g.has_edge(u, v):
        g.add_edge(u, v, rng.randrange(1, 4))
    elif choice == 2 and g.has_edge(u, v):
        g.remove_edge(u, v)
    elif choice == 3 and g.has_edge(u, v):
        g.set_weight(u, v, rng.randrange(1, 4))
    elif choice == 4 and g.has_node(u):
        g.set_node_attr(u, "k", rng.randrange(-1, 3))
    elif choice == 5:
        if g.has_node(u):
            g.remove_node(u)
        else:
            g.add_node(u)


def check_explanation(d: cg.Datalog, s: cg.Snapshot, steps: list[DatalogStep]) -> None:
    """Every step holds; every rule step of TC is an instance of its clause; no cycles."""
    edges = {(u, v) for u, v, _ in model_edges(s)}
    for i, st in enumerate(steps):
        fact = st["fact"]
        if st["kind"] == "snapshot":
            assert st["relation"] == "edge" and fact in edges, (i, st)
            continue
        assert st["kind"] == "rule" and d.contains(st["relation"], fact), (i, st)
        b = st["bindings"]
        prem = [steps[p] for p in st["premises"]]
        if st["clause"] == 0:
            assert fact == (b["X"], b["Y"]) and prem[0]["fact"] == (b["X"], b["Y"]), st
            assert prem[0]["relation"] == "edge"
        else:
            assert st["clause"] == 1 and fact == (b["X"], b["Z"]), st
            assert [p["relation"] for p in prem] == ["tc", "edge"], st
            assert prem[0]["fact"] == (b["X"], b["Y"]) and prem[1]["fact"] == (b["Y"], b["Z"])
    # Acyclic: depth-first search over premise edges.
    state = [0] * len(steps)

    def visit(i: int) -> None:
        state[i] = 1
        for p in steps[i]["premises"]:
            assert state[p] != 1, "cyclic derivation"
            if state[p] == 0:
                visit(p)
        state[i] = 2

    for i in range(len(steps)):
        if state[i] == 0:
            visit(i)


class DatalogTest(unittest.TestCase):
    def test_fact_limit_stops_collection_before_the_work_limit(self) -> None:
        g = cg.Graph()
        empty = g.commit()
        g.add_nodes(map(str, range(2000)))
        s = g.commit()
        pair = "pair(X, Y) :- node(X), node(Y)."
        for p in (
            pair,
            pair + " pair(X, Y) :- pair(Y, X).",
            "r(X, Y, N) :- node(X), node(Y), N = count : { node(X), node(Y) }.",
        ):
            with self.subTest(program=p):
                with self.assertRaisesRegex(cg.LimitExceededError, "max_facts"):
                    cg.datalog(s, p, max_facts=100, max_work=10_000)
                d = cg.datalog(empty, p, policy="dynamic", max_facts=100, max_work=10_000)
                with self.assertRaisesRegex(cg.LimitExceededError, "max_facts"):
                    d.at(s)
        # Facts of the program count in the same way, each once.
        for p in ("p(1). p(2). p(2).", "p(1). p(2). p(2) :- p(1).", "p(1). p(2). p(2) :- node(_)."):
            with self.subTest(program=p):
                for limit in (0, 1):
                    with self.assertRaisesRegex(cg.LimitExceededError, "max_facts"):
                        cg.datalog(empty, p, max_facts=limit, max_work=limit)
                self.assertEqual(cg.datalog(empty, p, max_facts=2).relation("p"), [(1,), (2,)])

    def test_history_cut_is_not_an_empty_commit(self) -> None:
        g = cg.Graph()
        p = 'r(X) :- node(X), !node("z").'
        d = cg.datalog(g.commit(), p, policy="dynamic", max_work=5)
        for x in "ab":
            g.add_node(x)
            d = d.at(g.commit())
        cut = d.snapshot.without_history()
        empty = cut.branch().commit()
        for index in (d, d.with_policy("conservative")):
            moved = index.at(cut)
            self.assertEqual(moved.relation("r"), [("a",), ("b",)])
            self.assertEqual(moved.mode, "incremental")
            self.assertEqual(moved.stats["work"], 0)
            self.assertEqual(moved.stats["version_steps"], 0)
            self.assertEqual(moved.stats["copied_blocks"], 0)
        step = cg.datalog(cut, p, policy="conservative").at(empty)
        self.assertEqual((step.mode, step.stats["version_steps"]), ("rebuild", 1))

    def test_aggregate_work_counts_the_probe_and_both_writes(self) -> None:
        g = cg.Graph()
        g.add_node("a")
        s = g.commit()
        g.add_nodes(["b", "c"])
        t = g.commit()
        p = "r(N) :- N = min 1 : { node(_) }."
        with self.assertRaises(cg.LimitExceededError):
            cg.datalog(s, p, policy="dynamic", max_work=5).at(t)
        same = cg.datalog(s, p, policy="dynamic", max_work=6).at(t)
        self.assertEqual(same.stats["work"], 2 + 3 + 1)
        changed = cg.datalog(s, p.replace("min 1", "count"), policy="dynamic").at(t)
        self.assertEqual(changed.relation("r"), [(3,)])
        # Two writes in the group and two in r, with two probes of the changed group.
        self.assertEqual(changed.stats["work"], 6 + 2 + 2 + 2)

    def test_conservative_rebuild_names_the_smallest_removed_label(self) -> None:
        for labels in (["Zed", "Alpha"], ["Alpha", "Zed"]):
            g = cg.Graph()
            g.add_node("a", {"labels": labels})
            d = cg.datalog(g.commit("v1"), "has_label(X, L) :- label(X, L).", policy="conservative")
            g.del_node_attr("a", "labels")
            reason = d.at(g.commit("v2")).stats["reason"]
            self.assertIn('label "Alpha" of node "a" removed', reason or "")

    def test_relations_and_members(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes(["a", "b", "c"])
        g.add_edges([("a", "b", 1), ("b", "c", 2)])
        s = g.commit("v1")
        d = cg.datalog(s, TC, policy="dynamic")
        assert_type(d, cg.Datalog)
        self.assertEqual(d.relation("tc"), [("a", "b"), ("a", "c"), ("b", "c")])
        self.assertEqual((d.count("tc"), d.fact_count), (3, 3))
        self.assertEqual(d.relations(), {"tc": 2})
        self.assertTrue(d.contains("tc", ("a", "c")))
        self.assertTrue(d.contains("tc", ["a", "c"]))
        self.assertFalse(d.contains("tc", ("c", "a")))
        self.assertEqual((d.mode, d.policy, d.version_id), ("build", "dynamic", s.version_id))
        self.assertEqual(d.snapshot.version_id, s.version_id)
        self.assertEqual(d.program, TC)
        self.assertEqual(d.stats["inserted_facts"], 3)
        self.assertIs(copy.deepcopy(d), d)
        self.assertIn("Datalog(", repr(d))
        self.assertEqual(d.with_policy("conservative").policy, "conservative")

    def test_patterns_read_a_part_of_a_relation(self) -> None:
        rng = random.Random(5)
        g = cg.Graph(directed=True)
        g.add_nodes([f"n{i}" for i in range(8)])
        for _ in range(20):
            random_edit(g, rng, 8)
        d = cg.datalog(g.commit(), PROGRAM)
        values = [f"n{i}" for i in range(8)] + ["other"]
        found = 0
        for name, arity in d.relations().items():
            whole = d.relation(name)
            for _ in range(30):
                pattern = tuple(rng.choice([None, rng.choice(values)]) for _ in range(arity))
                want = [f for f in whole if all(p is None or p == x for p, x in zip(pattern, f, strict=True))]
                self.assertEqual(d.relation(name, pattern), want, (name, pattern))
                self.assertEqual(d.count(name, pattern=list(pattern)), len(want))
                found += bool(want)
            self.assertEqual(d.relation(name, None), whole)
        self.assertGreater(found, 20)
        for read in (d.relation, d.count):
            with self.assertRaises(cg.InvalidValueError) as wrong:
                read("tc", (None,))
            with self.assertRaises(cg.InvalidValueError) as same:
                d.contains("tc", ("n1",))
            self.assertEqual(str(wrong.exception), str(same.exception))
            with self.assertRaises(TypeError):
                read("tc", "ab")

    def test_values_are_exact(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes(["a", "b"])
        g.add_edge("a", "b", 2**64 - 1)
        g.set_node_attr("a", "tags", ["x", 1.5, None])
        g.set_node_attr("b", "flag", True)
        s = g.commit("")
        d = cg.datalog(
            s,
            'w(X, W, V) :- edge(X, _, W), V = W + 1.\nt(X, T) :- attr(X, "tags", T).\nf(X, F) :- attr(X, "flag", F).',
        )
        self.assertEqual(d.relation("w"), [("a", 2**64 - 1, 2**64)])
        self.assertEqual(d.relation("t"), [("a", ["x", 1.5, None])])
        self.assertEqual(d.relation("f"), [("b", True)])
        self.assertTrue(d.contains("w", ("a", 2**64 - 1, 2**64)))
        self.assertFalse(d.contains("f", ("b", 1)))
        self.assertTrue(d.contains("t", ("a", ["x", 1.5, None])))

    def test_nans_come_after_every_other_number(self) -> None:
        negative, positive = math.copysign(math.nan, -1.0), math.copysign(math.nan, 1.0)
        g = cg.Graph()
        g.add_node("a", {"p": positive, "n": negative, "i": 0, "low": -math.inf, "high": math.inf})
        g.add_node("b", {"p": positive, "n": negative})
        d = cg.datalog(
            g.commit(),
            "r(X) :- attr(_, _, X). low(N, M) :- node(N), M = min V : { attr(N, _, V) }."
            " high(M) :- M = max V : { r(V) }.",
        )

        def shown(x: object) -> object:
            return math.copysign(1.0, x) if isinstance(x, float) and math.isnan(x) else str(x)

        self.assertEqual([shown(x) for (x,) in d.relation("r")], ["-inf", "0", "inf", -1.0, 1.0])
        self.assertEqual([(n, shown(x)) for n, x in d.relation("low")], [("a", "-inf"), ("b", -1.0)])
        self.assertEqual([shown(x) for (x,) in d.relation("high")], [1.0])

    def test_facts_that_are_asked_for_have_the_values_of_attributes(self) -> None:
        g = cg.Graph()
        nan = math.copysign(math.nan, 1.0)
        asked: dict[str, Any] = {"z": 0.0, "m": -0.0, "n": nan, "i": 0, "b": False, "s": "0", "l": [0]}
        for node, value in asked.items():
            g.add_node(node, {"p": value})
        d = cg.datalog(g.commit(), "r(N, X) :- attr(N, _, X).")
        # Floats are equal if their bits are, and values of two types never are.
        for node, value in asked.items():
            for other in asked:
                self.assertEqual(d.contains("r", (other, value)), node == other, (other, value))
            self.assertEqual([n for n, _ in d.relation("r", (None, value))], [node])
        self.assertTrue(d.contains("r", ("l", (0,))))
        self.assertFalse(d.contains("r", ("n", -nan)))
        self.assertFalse(d.contains("r", ("i", 2**127 - 1)))
        with self.assertRaisesRegex(cg.LimitExceededError, "^Datalog integers must fit in 128 bits$"):
            d.contains("r", ("i", 2**127))
        with self.assertRaisesRegex(cg.LimitExceededError, "between -2\\*\\*63 and"):
            d.contains("r", ("i", [2**63]))
        with self.assertRaisesRegex(TypeError, "^facts do not contain None$"):
            d.contains("r", ("i", None))  # type: ignore[arg-type]
        with self.assertRaisesRegex(TypeError, "^attribute values must be .* not bytes$"):
            d.contains("r", ("i", b"0"))

    def test_random_histories_match_the_definitions(self) -> None:
        listed = 0
        for seed in range(6):
            rng = random.Random(seed)
            directed = seed % 2 == 0
            g = cg.Graph(directed=directed)
            g.add_nodes([f"n{i}" for i in range(7)])
            for _ in range(8):
                random_edit(g, rng, 7)
            base = g.commit("base")
            dyn = cg.datalog(base, PROGRAM, policy="dynamic")
            con = cg.datalog(base, PROGRAM)
            self.assertEqual(as_sets(dyn), expected(base))
            versions = [(base, dyn, con)]
            models = [expected(base)]
            for step in range(12):
                parent = versions[rng.randrange(len(versions))]
                w = parent[0].branch()
                for _ in range(rng.randrange(1, 4)):
                    random_edit(w, rng, 7)
                s = w.commit(f"step {step}")
                d, c = parent[1].at(s), parent[2].at(s)
                want = expected(s)
                self.assertEqual(as_sets(d), want, (seed, step))
                self.assertEqual(as_sets(c), want, (seed, step))
                self.assertEqual(d.mode, "incremental")
                # The program has negation and aggregates: the conservative policy rebuilds.
                self.assertEqual(c.mode, "rebuild")
                self.assertIn("negation", c.stats["reason"] or "")
                for fact in d.relation("tc")[:4]:
                    steps = d.explain("tc", fact)
                    assert steps is not None
                    self.assertEqual(steps[0]["fact"], fact)
                    check_explanation(d, s, steps)
                versions.append((s, d, c))
                models.append(want)
                # To and from the parent, and any other version: an ancestor or on another branch.
                for i in (versions.index(parent), rng.randrange(len(versions))):
                    old, new = (rng.choice(versions[i][1:]), models[i]), (rng.choice((d, c)), want)
                    listed += check_changes(self, old, new)
                    check_changes(self, new, old)
        self.assertGreater(listed, 500)

    def test_transitive_closure_matches_other_implementations(self) -> None:
        rng = random.Random(7)
        g = cg.Graph(directed=True)
        g.add_nodes([f"n{i:02}" for i in range(30)])
        for _ in range(45):
            u, v = f"n{rng.randrange(30):02}", f"n{rng.randrange(30):02}"
            if not g.has_edge(u, v):
                g.add_edge(u, v)
        s = g.commit("")
        d = cg.datalog(s, TC)
        got = set(d.relation("tc"))
        library = {(u, v) for u, v, _ in cg.algorithms.transitive_closure(s, False).edges()}
        self.assertEqual(got, library)
        if nx is not None:
            graph = nx.DiGraph()
            graph.add_nodes_from(s.nodes())
            graph.add_edges_from((u, v) for u, v, _ in s.edges())
            self.assertEqual(got, set(nx.transitive_closure(graph, reflexive=False).edges()))

    def test_same_generation_on_a_tree(self) -> None:
        g = cg.Graph(directed=True)
        nodes = ["r", "a", "b", "a1", "a2", "b1", "a11"]
        g.add_nodes(nodes)
        g.add_edges([("r", "a", 1), ("r", "b", 1), ("a", "a1", 1), ("a", "a2", 1), ("b", "b1", 1), ("a1", "a11", 1)])
        s = g.commit("")
        sg = "sg(X, Y) :- edge(P, X), edge(P, Y), X != Y.\nsg(X, Y) :- edge(A, X), sg(A, B), edge(B, Y)."
        d = cg.datalog(s, sg)
        depth = {"r": 0, "a": 1, "b": 1, "a1": 2, "a2": 2, "b1": 2, "a11": 3}
        want = {(x, y) for x in nodes for y in nodes if x != y and depth[x] == depth[y] and depth[x] > 0}
        self.assertEqual(set(d.relation("sg")), want)

    def test_policies(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes(["a", "b", "c"])
        g.add_edges([("a", "b", 1), ("b", "c", 1)])
        base = g.commit("")
        d = cg.datalog(base, TC)
        g.add_node("d")
        g.add_edge("c", "d", 1)
        grown = d.at(g.commit("insert"))
        self.assertEqual((grown.mode, grown.count("tc")), ("incremental", 6))
        g.remove_edge("a", "b")
        shrunk = grown.at(g.commit("delete"))
        self.assertEqual(shrunk.mode, "rebuild")
        self.assertIn('"a"', shrunk.stats["reason"] or "")
        dyn = grown.with_policy("dynamic").at(shrunk.snapshot)
        self.assertEqual((dyn.mode, dyn.relation("tc")), ("incremental", shrunk.relation("tc")))
        self.assertGreater(dyn.stats["overdeleted_facts"], 0)

    def test_rdf_view_of_a_multigraph(self) -> None:
        g = cg.Graph(directed=True, multigraph=True)
        rdfs = "http://www.w3.org/2000/01/rdf-schema#"
        rdf = "http://www.w3.org/1999/02/22-rdf-syntax-ns#"
        g.add_nodes(["ex:Cat", "ex:Animal", "ex:tom"])
        g.add_parallel_edge("ex:Cat", "ex:Animal", key=rdfs + "subClassOf")
        g.add_parallel_edge("ex:tom", "ex:Cat", key=rdf + "type")
        s = g.commit("")
        program = "t(S, P, O) :- triple(S, P, O).\nt(X, rdf:type, D) :- t(X, rdf:type, C), t(C, rdfs:subClassOf, D)."
        d = cg.datalog(s, program)
        self.assertTrue(d.contains("t", ("ex:tom", rdf + "type", "ex:Animal")))
        steps = d.explain("t", ("ex:tom", rdf + "type", "ex:Animal"))
        assert steps is not None
        self.assertEqual({st["relation"] for st in steps}, {"t", "triple"})

    def test_quads_are_maintained_per_graph(self) -> None:
        """Totals, sizes, closures and gaps per named graph, against SPARQL's GRAPH on every version,
        through additions, deletions, moves between graphs, merges and history cuts."""
        program = """
        value(G, S, N) :- quad(S, <urn:value>, O, G), E = concat("\\"^^<", xsd:integer, ">"), ends_with(O, E),
            N = to_int(substr(O, 1, strlen(O) - strlen(E) - 1)).
        total(G, T) :- quad(_, _, _, G), T = sum N : { value(G, _, N) }.
        size(G, N) :- quad(_, _, _, G), N = count : { quad(_, _, _, G) }.
        linked(G, X, Y) :- quad(X, <urn:link>, Y, G).
        linked(G, X, Z) :- linked(G, X, Y), quad(Y, <urn:link>, Z, G).
        lone(G, S) :- quad(S, <urn:value>, _, G), !quad(S, <urn:link>, _, G).
        """

        def number(term: str) -> int:
            return int(term.split('"')[1])

        def per_graph(s: cg.Snapshot, variables: str, where: str, group: str = "") -> list[tuple[str, ...]]:
            """The solutions of a pattern in the default graph (named "") and in every named graph."""
            default = sparql.query(s, f"SELECT {variables} {{ {where} }}")
            named = sparql.query(s, f"SELECT ?g {variables} {{ GRAPH ?g {{ {where} }} }} {group}")
            assert isinstance(default, sparql.Solutions) and isinstance(named, sparql.Solutions)
            rows = [("", *row) for row in default.rows] + list(named.rows)
            return [tuple(str(x) for x in row) for row in rows]

        def expected(s: cg.Snapshot) -> dict[str, set[tuple[object, ...]]]:
            sizes = {g: number(n) for g, n in per_graph(s, "(COUNT(*) AS ?n)", "?s ?p ?o", "GROUP BY ?g")}
            sizes = {g: n for g, n in sizes.items() if n}
            values = per_graph(s, "?s ?n", "?s <urn:value> ?n")
            totals = {g: number(t) for g, t in per_graph(s, "(SUM(?n) AS ?t)", "?s <urn:value> ?n", "GROUP BY ?g")}
            gaps = per_graph(s, "?s", "?s <urn:value> ?n FILTER NOT EXISTS { ?s <urn:link> ?o }")
            return {
                "value": {(g, x, number(n)) for g, x, n in values},
                "total": {(g, totals.get(g, 0)) for g in sizes},
                "size": set(sizes.items()),
                "linked": set(per_graph(s, "?x ?y", "?x <urn:link>+ ?y")),
                "lone": set(gaps),
            }

        nodes = [f"<urn:n{i}>" for i in range(5)]
        numbers = [f'"{i}"^^<http://www.w3.org/2001/XMLSchema#integer>' for i in (-2, 0, 3)]
        graphs = ["", "<urn:g1>", "<urn:g2>"]
        # Every term stays in use, so that branches never disagree about the nodes. The graph is named
        # by a blank node, whose label follows from the graph's (constant) triples.
        anchors = {(a, "<urn:anchor>", b, "_:b") for a in nodes for b in nodes + numbers}
        Quads = set[tuple[str, str, str, str]]

        def load(g: cg.Graph, quads: Quads) -> cg.Snapshot:
            rdf.load_into(g, "".join(" ".join(filter(None, q)) + " .\n" for q in sorted(quads | anchors)), "nquads")
            return g.commit("")

        def edited(quads: Quads, rng: random.Random) -> Quads:
            out = set(quads)
            for _ in range(rng.randrange(1, 4)):
                if out and rng.random() < 0.5:
                    s, p, o, _ = q = rng.choice(sorted(out))
                    out.remove(q)
                    if rng.random() < 0.6:
                        out.add((s, p, o, rng.choice(graphs)))
                else:
                    p, objects = rng.choice([("<urn:value>", numbers), ("<urn:link>", nodes)])
                    out.add((rng.choice(nodes), p, rng.choice(objects), rng.choice(graphs)))
            return out

        for seed in range(6):
            rng = random.Random(seed)
            quads: Quads = {
                (rng.choice(nodes), p, rng.choice(objects), rng.choice(graphs))
                for p, objects in [("<urn:value>", numbers), ("<urn:link>", nodes)]
                for _ in range(12)
            }
            s = load(cg.Graph(directed=True, multigraph=True), quads)
            d = cg.datalog(s, program, policy="dynamic")
            seen = [(d, expected(s))]
            for step in range(20):
                ours = edited(quads, rng)
                target = load(s.branch(), ours)
                if step % 4 == 3:
                    theirs = edited(quads, rng)
                    target = cg.merge(target, load(s.branch(), theirs))
                    ours = (ours & theirs) | (ours - quads) | (theirs - quads)
                quads = ours
                s = target
                d = d.at(s)
                if step % 5 == 4:
                    s = s.without_history()
                    d = d.at(s)
                want = expected(s)
                sizes = Counter(g.strip("<>") for *_, g in quads | anchors)
                self.assertEqual({(re.sub("^_:.*", "_:b", str(g)), n) for g, n in want["size"]}, set(sizes.items()))
                self.assertEqual(as_sets(d), want, (seed, step))
                self.assertEqual(as_sets(cg.datalog(s, program)), want, (seed, step))
                self.assertEqual(d.mode, "incremental", (seed, step, d.stats["reason"]))
                for old in (seen[-1], rng.choice(seen)):
                    check_changes(self, old, (d, want))
                    check_changes(self, (d, want), old)
                seen.append((d, want))

    def test_changes_between_versions(self) -> None:
        program = 'tag(X, T) :- attr(X, "tag", T).\nlone(X) :- node(X), !edge(_, X), !edge(X, _).\norigin("home").'
        g = cg.Graph(directed=True)
        g.add_node("a", {"tag": ["x", {"deep": 1}]})
        g.add_nodes(["b", "c"])
        base = g.commit("base")
        g.set_node_attr("a", "tag", ["x", {"deep": 2}])
        g.add_edge("a", "b", 1)
        left = cg.datalog(g.commit("left"), program)
        other = base.branch()
        other.set_node_attr("b", "tag", 2**63 - 1)
        old = cg.datalog(base, program, policy="dynamic")
        right = old.at(other.commit("right"))
        found = old.changes(left)
        assert_type(found, cg.DatalogChanges)
        self.assertEqual(found.version_id, left.version_id)
        self.assertEqual(found.added, {"lone": [], "origin": [], "tag": [("a", ["x", {"deep": 2}])]})
        self.assertEqual(found.removed, {"lone": [("a",), ("b",)], "origin": [], "tag": [("a", ["x", {"deep": 1}])]})
        self.assertEqual(repr(found), f"DatalogChanges(version_id='{left.version_id}', added=1, removed=3)")
        self.assertEqual(found, old.with_policy("conservative").changes(left))
        self.assertNotEqual(found, left.changes(old))
        # Two versions on different branches; and from a version to itself.
        self.assertEqual(right.changes(left).removed["tag"], [("a", ["x", {"deep": 1}]), ("b", 2**63 - 1)])
        nothing = left.changes(left)
        self.assertEqual((nothing.added, nothing.removed), ({"lone": [], "origin": [], "tag": []},) * 2)
        with self.assertRaisesRegex(cg.IndexMismatchError, "different programs"):
            old.changes(cg.datalog(base, program + " "))
        with self.assertRaises(cg.LineageError):
            old.changes(cg.datalog(cg.Graph(directed=True).commit(), program))
        with self.assertRaises(TypeError):
            old.changes(base)  # type: ignore[arg-type]

    def test_explain_shows_the_plan_of_every_rule(self) -> None:
        g = cg.Graph()
        for i in range(31):
            g.add_node(f"n{i}")
        for i in range(30):
            g.add_edge(f"n{i}", f"n{i + 1}", 1)
        s = g.commit("")
        program = TC + '\nfew(X) :- tc(X, Y), Y = "n3", not edge(Y, X).'
        plan = cg.datalog_explain(s, program)
        self.assertEqual((plan.facts, plan.work, plan.rounds), (None, None, None))
        self.assertEqual([rule.matches for rule in plan.rules], [None] * 3)
        plan = cg.datalog_explain(s, program, run=True)
        d = cg.datalog(s, program)
        stats = d.stats
        self.assertEqual((plan.facts, plan.work, plan.rounds), (d.fact_count, stats["work"], stats["iterations"]))
        base, step, few = plan.rules
        self.assertEqual((base.relation, base.recursive, base.matches), ("tc", False, 30))
        self.assertEqual((step.recursive, step.matches, step.facts), (True, 435, 465))
        self.assertEqual([(s.kind, s.access) for s in step.steps], [("new", "new")])
        self.assertEqual([s.part for s in step.steps[0].steps], ["edge(Y, Z)"])
        self.assertEqual((few.clause, few.facts), (2, 3))
        self.assertIn("negation", [s.kind for s in few.steps])
        self.assertIn(few.text, str(plan))
        self.assertEqual(plan, pickle.loads(pickle.dumps(plan)))
        with self.assertRaises(cg.LimitExceededError):
            cg.datalog_explain(s, program, run=True, max_facts=100)
        with self.assertRaises(cg.QuerySyntaxError) as e:
            cg.datalog_explain(s, "p(X) :- q(X).")
        self.assertIsNotNone(e.exception.position)

    def test_errors(self) -> None:
        g = cg.Graph(directed=True)
        g.add_node("a")
        s = g.commit("")
        with self.assertRaises(cg.QuerySyntaxError) as ctx:
            cg.datalog(s, "p(X) :- node(X), !q(Y).\nq(X) :- node(X).")
        self.assertEqual(ctx.exception.position, 18)
        self.assertIn("Datalog syntax error", str(ctx.exception))
        # Positions index the program's characters, not its UTF-8 bytes.
        text = 'p(X) :- node(X), X != "é", !q(Y).\nq(X) :- node(X).'
        with self.assertRaises(cg.QuerySyntaxError) as ctx:
            cg.datalog(s, text)
        self.assertEqual((ctx.exception.position, text[ctx.exception.position]), (28, "q"))
        with self.assertRaises(cg.QuerySyntaxError):
            cg.datalog(s, "p(X) :- node(X), !p(X).")
        chain = cg.Graph(directed=True)
        chain.add_nodes([f"v{i}" for i in range(30)])
        chain.add_edges([(f"v{i}", f"v{i + 1}", 1) for i in range(29)])
        big = chain.commit("")
        with self.assertRaises(cg.LimitExceededError):
            cg.datalog(big, TC, max_facts=100)
        with self.assertRaises(cg.LimitExceededError):
            cg.datalog(big, TC, max_work=50)
        d = cg.datalog(s, TC)
        with self.assertRaises(cg.InvalidValueError):
            d.relation("edge")
        with self.assertRaises(cg.InvalidValueError):
            d.count("nope")
        with self.assertRaises(cg.InvalidValueError):
            d.contains("tc", ("a",))
        with self.assertRaises(TypeError):
            d.contains("tc", "ab")
        with self.assertRaises(TypeError):
            d.contains("tc", ("a", object()))  # type: ignore[arg-type]
        with self.assertRaises(cg.InvalidValueError):
            cg.datalog(s, TC, policy="eager")  # type: ignore[arg-type]
        with self.assertRaises(cg.LineageError):
            d.at(cg.Graph(directed=True).commit(""))
        self.assertIsNone(d.explain("tc", ("a", "a")))

    def test_threads_share_an_index(self) -> None:
        g = cg.Graph(directed=True)
        g.add_nodes([f"n{i}" for i in range(40)])
        g.add_edges([(f"n{i}", f"n{i + 1}", 1) for i in range(39)])
        base = g.commit("")
        d = cg.datalog(base, TC, policy="dynamic")
        results: list[int] = []
        errors: list[BaseException] = []

        def work(k: int) -> Callable[[], None]:
            def run() -> None:
                try:
                    w = base.branch()
                    w.remove_edge(f"n{k}", f"n{k + 1}")
                    results.append(d.at(w.commit("")).count("tc"))
                except BaseException as e:  # pragma: no cover - reported below
                    errors.append(e)

            return run

        threads = [threading.Thread(target=work(k)) for k in range(8)]
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        self.assertEqual(errors, [])
        # Cutting edge k of a 40-node chain leaves (k+1 choose 2) + (39-k choose 2) pairs.
        want = sorted((k + 1) * k // 2 + (39 - k) * (38 - k) // 2 for k in range(8))
        self.assertEqual(sorted(results), want)
        self.assertEqual(d.count("tc"), 40 * 39 // 2)


if __name__ == "__main__":
    unittest.main()
